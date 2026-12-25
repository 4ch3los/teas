use audiopus::coder::Encoder;
use audiopus::{Application, Bitrate, Channels, SampleRate};
use nnnoiseless::DenoiseState;
use tsproto_packets::packets::{AudioData, CodecType, OutAudio, OutPacket};

use crate::{FRAME_SAMPLES, MAX_OPUS_FRAME, Result};

/// When to send audio.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TransmitMode {
	/// Always send while not muted.
	Continuous,
	/// Send while the push-to-talk key is held.
	PushToTalk,
	/// Send while the input is louder than the threshold (dBFS).
	VoiceActivation { threshold_db: f32 },
}

/// Whisper instead of talking to the current channel.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WhisperTarget {
	pub channels: Vec<u64>,
	pub clients: Vec<u16>,
}

/// Input level of the last frame, for the level meter.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Level {
	/// RMS loudness in dBFS, clamped to -100.
	pub db: f32,
	/// Whether this frame was sent.
	pub transmitting: bool,
}

/// Keep transmitting this many frames after the voice dropped below the threshold, so word
/// endings are not cut off (300 ms).
const VAD_HANG_FRAMES: u32 = 15;
const DENOISE_FRAME: usize = DenoiseState::FRAME_SIZE;

/// Turns raw microphone samples (mono, 48 kHz, any chunk size) into voice packets.
///
/// Chain per 20 ms frame: gain → noise suppression → loudness → transmit decision → Opus.
pub struct CaptureProcessor {
	encoder: Encoder,
	denoise: Option<Box<DenoiseState<'static>>>,
	pending: Vec<f32>,
	frame: Vec<f32>,
	scratch: Vec<f32>,
	opus_out: Vec<u8>,
	gain: f32,
	mode: TransmitMode,
	ptt_pressed: bool,
	muted: bool,
	whisper: Option<WhisperTarget>,
	transmitting: bool,
	hang_left: u32,
	level: Level,
}

impl CaptureProcessor {
	pub fn new() -> Result<Self> {
		let mut encoder = Encoder::new(SampleRate::Hz48000, Channels::Mono, Application::Voip)?;
		// Same as the official client's default "Opus Voice" quality.
		encoder.set_bitrate(Bitrate::BitsPerSecond(48_000))?;
		Ok(Self {
			encoder,
			denoise: None,
			pending: Vec::with_capacity(FRAME_SAMPLES * 2),
			frame: vec![0.0; FRAME_SAMPLES],
			scratch: vec![0.0; DENOISE_FRAME],
			opus_out: vec![0; MAX_OPUS_FRAME],
			gain: 1.0,
			mode: TransmitMode::VoiceActivation { threshold_db: -45.0 },
			ptt_pressed: false,
			muted: false,
			whisper: None,
			transmitting: false,
			hang_left: 0,
			level: Level { db: -100.0, transmitting: false },
		})
	}

	pub fn set_gain(&mut self, gain: f32) {
		self.gain = gain.clamp(0.0, 4.0);
	}

	pub fn set_mode(&mut self, mode: TransmitMode) {
		self.mode = mode;
	}

	pub fn mode(&self) -> TransmitMode {
		self.mode
	}

	pub fn set_push_to_talk(&mut self, pressed: bool) {
		self.ptt_pressed = pressed;
	}

	pub fn set_muted(&mut self, muted: bool) {
		self.muted = muted;
	}

	pub fn set_whisper(&mut self, target: Option<WhisperTarget>) {
		self.whisper = target;
	}

	pub fn set_noise_suppression(&mut self, on: bool) {
		match (on, self.denoise.is_some()) {
			(true, false) => self.denoise = Some(DenoiseState::new()),
			(false, true) => self.denoise = None,
			_ => {}
		}
	}

	pub fn noise_suppression(&self) -> bool {
		self.denoise.is_some()
	}

	pub fn level(&self) -> Level {
		self.level
	}

	pub fn is_transmitting(&self) -> bool {
		self.transmitting
	}

	/// Feed captured samples. `emit` is called for every packet that should be sent.
	pub fn push(&mut self, samples: &[f32], mut emit: impl FnMut(OutPacket)) {
		// A single NaN from a driver would stay in the noise suppression's state and keep the
		// voice activation shut for good.
		self.pending.extend(samples.iter().map(|s| if s.is_finite() { *s } else { 0.0 }));
		while self.pending.len() >= FRAME_SAMPLES {
			self.frame.copy_from_slice(&self.pending[..FRAME_SAMPLES]);
			self.pending.drain(..FRAME_SAMPLES);
			self.process_frame(&mut emit);
		}
	}

	fn process_frame(&mut self, emit: &mut impl FnMut(OutPacket)) {
		if self.gain != 1.0 {
			for s in &mut self.frame {
				*s *= self.gain;
			}
		}

		if let Some(denoise) = &mut self.denoise {
			// nnnoiseless works on 10 ms frames in 16-bit sample range.
			for chunk in self.frame.chunks_mut(DENOISE_FRAME) {
				for (dst, src) in self.scratch.iter_mut().zip(chunk.iter()) {
					*dst = *src * 32767.0;
				}
				let mut out = [0.0f32; DENOISE_FRAME];
				denoise.process_frame(&mut out, &self.scratch);
				for (dst, src) in chunk.iter_mut().zip(out.iter()) {
					*dst = *src / 32767.0;
				}
			}
		}

		let db = rms_db(&self.frame);
		let wants = !self.muted
			&& match self.mode {
				TransmitMode::Continuous => true,
				TransmitMode::PushToTalk => self.ptt_pressed,
				TransmitMode::VoiceActivation { threshold_db } => {
					if db >= threshold_db {
						self.hang_left = VAD_HANG_FRAMES;
						true
					} else if self.hang_left > 0 {
						self.hang_left -= 1;
						true
					} else {
						false
					}
				}
			};

		self.level = Level { db, transmitting: wants };

		if wants {
			for s in &mut self.frame {
				*s = s.clamp(-1.0, 1.0);
			}
			match self.encoder.encode_float(&self.frame, &mut self.opus_out) {
				Ok(len) => emit(self.packet(len)),
				Err(error) => tracing::warn!(%error, "opus encode failed"),
			}
		} else if self.transmitting {
			// An empty packet tells the server and the other clients that we stopped talking.
			emit(self.packet(0));
		}
		self.transmitting = wants;
	}

	fn packet(&self, len: usize) -> OutPacket {
		let data = &self.opus_out[..len];
		let codec = CodecType::OpusVoice;
		match &self.whisper {
			None => OutAudio::new(&AudioData::C2S { id: 0, codec, data }),
			Some(w) => OutAudio::new(&AudioData::C2SWhisper {
				id: 0,
				codec,
				channels: w.channels.clone(),
				clients: w.clients.clone(),
				data,
			}),
		}
	}
}

/// RMS loudness of a frame in dBFS.
pub(crate) fn rms_db(frame: &[f32]) -> f32 {
	if frame.is_empty() {
		return -100.0;
	}
	let mean_sq = frame.iter().map(|s| s * s).sum::<f32>() / frame.len() as f32;
	(10.0 * mean_sq.log10()).max(-100.0)
}

#[cfg(test)]
mod tests {
	use super::*;

	fn sine(amplitude: f32, len: usize) -> Vec<f32> {
		(0..len)
			.map(|i| amplitude * (i as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin())
			.collect()
	}

	fn run(p: &mut CaptureProcessor, samples: &[f32]) -> Vec<usize> {
		let mut sizes = Vec::new();
		p.push(samples, |pkt| sizes.push(pkt.data().len()));
		sizes
	}

	#[test]
	fn rms_levels() {
		assert_eq!(rms_db(&[0.0; 960]), -100.0);
		assert!((rms_db(&[1.0; 960]) - 0.0).abs() < 0.01);
		// A full-scale sine has an RMS of -3 dBFS.
		assert!((rms_db(&sine(1.0, 960)) + 3.01).abs() < 0.1);
	}

	#[test]
	fn frames_are_assembled_from_odd_chunks() {
		let mut p = CaptureProcessor::new().unwrap();
		p.set_mode(TransmitMode::Continuous);
		let s = sine(0.5, FRAME_SAMPLES * 3);
		let mut count = 0;
		for chunk in s.chunks(333) {
			count += run(&mut p, chunk).len();
		}
		assert_eq!(count, 3);
	}

	#[test]
	fn voice_activation_with_hang_time_and_end_packet() {
		let mut p = CaptureProcessor::new().unwrap();
		p.set_mode(TransmitMode::VoiceActivation { threshold_db: -30.0 });

		assert!(run(&mut p, &sine(0.001, FRAME_SAMPLES)).is_empty(), "quiet input is not sent");

		let loud = run(&mut p, &sine(0.5, FRAME_SAMPLES * 2));
		assert_eq!(loud.len(), 2);
		assert!(p.is_transmitting());

		// Hang time keeps sending, then one empty end-of-speech packet follows.
		let after = run(&mut p, &vec![0.0; FRAME_SAMPLES * (VAD_HANG_FRAMES as usize + 3)]);
		assert_eq!(after.len(), VAD_HANG_FRAMES as usize + 1);
		assert!(!p.is_transmitting());
		let header_only = after.last().copied().unwrap();
		assert!(header_only < loud[0], "end packet carries no Opus payload");
	}

	#[test]
	fn push_to_talk_and_mute() {
		let mut p = CaptureProcessor::new().unwrap();
		p.set_mode(TransmitMode::PushToTalk);
		let s = sine(0.5, FRAME_SAMPLES);
		assert!(run(&mut p, &s).is_empty());
		p.set_push_to_talk(true);
		assert_eq!(run(&mut p, &s).len(), 1);
		p.set_muted(true);
		assert_eq!(run(&mut p, &s).len(), 1, "only the end packet");
		assert!(run(&mut p, &s).is_empty());
	}

	#[test]
	fn opus_round_trip_preserves_signal() {
		let enc = Encoder::new(SampleRate::Hz48000, Channels::Mono, Application::Voip).unwrap();
		let mut dec = audiopus::coder::Decoder::new(SampleRate::Hz48000, Channels::Mono).unwrap();
		let input = sine(0.5, FRAME_SAMPLES * 10);
		let mut out = vec![0.0f32; FRAME_SAMPLES];
		let mut opus = vec![0u8; MAX_OPUS_FRAME];
		let mut decoded = Vec::new();
		for frame in input.chunks(FRAME_SAMPLES) {
			let len = enc.encode_float(frame, &mut opus).unwrap();
			let packet = audiopus::packet::Packet::try_from(&opus[..len]).unwrap();
			let signals = audiopus::MutSignals::try_from(&mut out[..]).unwrap();
			let n = dec.decode_float(Some(packet), signals, false).unwrap();
			decoded.extend_from_slice(&out[..n]);
		}
		assert_eq!(decoded.len(), input.len());
		// Skip the codec's start-up delay, then compare loudness.
		let tail = &decoded[FRAME_SAMPLES * 5..];
		assert!((rms_db(tail) - rms_db(&input)).abs() < 1.5);
	}

	#[test]
	fn broken_samples_do_not_stick() {
		let mut p = CaptureProcessor::new().unwrap();
		p.set_noise_suppression(true);
		run(&mut p, &[f32::NAN; FRAME_SAMPLES]);
		run(&mut p, &[f32::INFINITY; FRAME_SAMPLES]);
		run(&mut p, &sine(0.5, FRAME_SAMPLES * 10));
		assert!(p.level().db > -100.0, "{:?}", p.level());
	}

	#[test]
	fn noise_suppression_toggle() {
		let mut p = CaptureProcessor::new().unwrap();
		p.set_noise_suppression(true);
		assert!(p.noise_suppression());
		p.set_mode(TransmitMode::Continuous);
		assert_eq!(run(&mut p, &sine(0.3, FRAME_SAMPLES * 2)).len(), 2);
		p.set_noise_suppression(false);
		assert!(!p.noise_suppression());
	}
}
