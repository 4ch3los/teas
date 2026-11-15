//! Short sounds for notifications: decoding (WAV, Ogg Vorbis), conversion to the output
//! format and a few tones Teas makes itself.

use std::sync::Arc;

use crate::SAMPLE_RATE;

/// A decoded sound, interleaved stereo at the output rate. Cheap to clone.
#[derive(Clone, Debug, PartialEq)]
pub struct Cue(pub Arc<[f32]>);

impl Cue {
	/// Length in seconds.
	pub fn seconds(&self) -> f32 {
		self.0.len() as f32 / 2.0 / SAMPLE_RATE as f32
	}
}

/// Sounds longer than this are cut: a notification is not a song.
const MAX_SECONDS: usize = 12;

#[derive(Debug, thiserror::Error)]
pub enum CueError {
	#[error("not a WAV or Ogg Vorbis file")]
	UnknownFormat,
	#[error("cannot read the sound: {0}")]
	Decode(String),
}

/// Decode a WAV or Ogg Vorbis file.
pub fn decode(data: &[u8]) -> Result<Cue, CueError> {
	let (samples, channels, rate) = if data.starts_with(b"RIFF") {
		decode_wav(data)?
	} else if data.starts_with(b"OggS") {
		decode_ogg(data)?
	} else {
		return Err(CueError::UnknownFormat);
	};
	Ok(convert(&samples, channels, rate))
}

fn decode_wav(data: &[u8]) -> Result<(Vec<f32>, usize, u32), CueError> {
	let err = |e: hound::Error| CueError::Decode(e.to_string());
	let mut reader = hound::WavReader::new(std::io::Cursor::new(data)).map_err(err)?;
	let spec = reader.spec();
	let limit = spec.sample_rate as usize * spec.channels as usize * MAX_SECONDS;
	let samples: Vec<f32> = match spec.sample_format {
		hound::SampleFormat::Float => {
			reader.samples::<f32>().take(limit).collect::<Result<_, _>>().map_err(err)?
		}
		hound::SampleFormat::Int => {
			let scale = 1.0 / (1u64 << (spec.bits_per_sample.max(1) - 1)) as f32;
			reader
				.samples::<i32>()
				.take(limit)
				.map(|s| s.map(|s| s as f32 * scale))
				.collect::<Result<_, _>>()
				.map_err(err)?
		}
	};
	Ok((samples, spec.channels.max(1) as usize, spec.sample_rate))
}

fn decode_ogg(data: &[u8]) -> Result<(Vec<f32>, usize, u32), CueError> {
	let err = |e: lewton::VorbisError| CueError::Decode(e.to_string());
	let mut reader =
		lewton::inside_ogg::OggStreamReader::new(std::io::Cursor::new(data)).map_err(err)?;
	let channels = reader.ident_hdr.audio_channels.max(1) as usize;
	let rate = reader.ident_hdr.audio_sample_rate;
	let limit = rate as usize * channels * MAX_SECONDS;
	let mut samples = Vec::new();
	while let Some(packet) = reader.read_dec_packet_itl().map_err(err)? {
		samples.extend(packet.iter().map(|s| *s as f32 / 32768.0));
		if samples.len() >= limit {
			samples.truncate(limit);
			break;
		}
	}
	Ok((samples, channels, rate))
}

/// Interleaved samples of any channel count and rate → stereo at the output rate. Mono is
/// played on both sides; more channels than two are mixed down. Resampled linearly, which
/// is plenty for notification sounds.
fn convert(samples: &[f32], channels: usize, rate: u32) -> Cue {
	let frames = samples.len() / channels;
	let stereo: Vec<[f32; 2]> = (0..frames)
		.map(|f| {
			let frame = &samples[f * channels..(f + 1) * channels];
			match channels {
				1 => [frame[0], frame[0]],
				2 => [frame[0], frame[1]],
				_ => {
					let left =
						frame.iter().step_by(2).sum::<f32>() / frame.len().div_ceil(2) as f32;
					let right =
						frame.iter().skip(1).step_by(2).sum::<f32>() / (frame.len() / 2) as f32;
					[left, right]
				}
			}
		})
		.collect();
	let out_rate = SAMPLE_RATE as f64;
	let step = rate.max(1) as f64 / out_rate;
	let out_frames = if frames == 0 { 0 } else { ((frames as f64) / step) as usize };
	let mut out = Vec::with_capacity(out_frames * 2);
	for i in 0..out_frames {
		let pos = i as f64 * step;
		let a = pos as usize;
		let t = (pos - a as f64) as f32;
		let (x, y) = (stereo[a], stereo[(a + 1).min(frames - 1)]);
		out.push((x[0] + (y[0] - x[0]) * t).clamp(-1.0, 1.0));
		out.push((x[1] + (y[1] - x[1]) * t).clamp(-1.0, 1.0));
	}
	Cue(out.into())
}

/// Teas's own sounds: soft sine chimes, made here, so they carry no one else's licence.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Tone {
	/// Rising two notes: connected, someone joined.
	Up,
	/// Falling two notes: disconnected, someone left.
	Down,
	/// A short single note: a message.
	Pop,
	/// Three quick bright notes: a poke.
	Poke,
	/// A low double note: connection lost, kicked, an error.
	Alert,
	/// A tiny click: muting, unmuting.
	Click,
	/// Three rising notes: a transfer finished.
	Done,
	/// A soft high note: someone whispers.
	Whisper,
}

impl Tone {
	pub fn cue(self) -> Cue {
		// (frequency in Hz, start in s, length in s, loudness)
		let notes: &[(f32, f32, f32, f32)] = match self {
			Tone::Up => &[(660.0, 0.0, 0.16, 0.5), (880.0, 0.11, 0.22, 0.5)],
			Tone::Down => &[(880.0, 0.0, 0.16, 0.5), (587.0, 0.11, 0.26, 0.5)],
			Tone::Pop => &[(988.0, 0.0, 0.14, 0.45)],
			Tone::Poke => {
				&[(1175.0, 0.0, 0.1, 0.5), (1175.0, 0.12, 0.1, 0.5), (1568.0, 0.24, 0.2, 0.5)]
			}
			Tone::Alert => &[(330.0, 0.0, 0.18, 0.55), (262.0, 0.2, 0.3, 0.55)],
			Tone::Click => &[(1400.0, 0.0, 0.035, 0.35)],
			Tone::Done => {
				&[(784.0, 0.0, 0.12, 0.45), (988.0, 0.1, 0.12, 0.45), (1319.0, 0.2, 0.25, 0.45)]
			}
			Tone::Whisper => &[(1319.0, 0.0, 0.3, 0.25)],
		};
		let rate = SAMPLE_RATE as f32;
		let end = notes.iter().map(|(_, s, l, _)| s + l).fold(0.0, f32::max);
		let frames = (end * rate) as usize + 1;
		let mut out = vec![0.0f32; frames * 2];
		for &(freq, start, len, gain) in notes {
			let first = (start * rate) as usize;
			let count = (len * rate) as usize;
			for i in 0..count {
				let t = i as f32 / rate;
				// Quick attack, exponential decay: a bell, not a beep.
				let env = (t / 0.004).min(1.0) * (-t * 5.0 / len).exp();
				let s = (std::f32::consts::TAU * freq * t).sin()
					+ 0.25 * (std::f32::consts::TAU * freq * 2.0 * t).sin();
				let v = s * env * gain * 0.6;
				let f = first + i;
				if f < frames {
					out[f * 2] += v;
					out[f * 2 + 1] += v;
				}
			}
		}
		for s in &mut out {
			*s = s.clamp(-1.0, 1.0);
		}
		Cue(out.into())
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn wav(channels: u16, rate: u32, frames: usize) -> Vec<u8> {
		let spec = hound::WavSpec {
			channels,
			sample_rate: rate,
			bits_per_sample: 16,
			sample_format: hound::SampleFormat::Int,
		};
		let mut out = std::io::Cursor::new(Vec::new());
		let mut w = hound::WavWriter::new(&mut out, spec).unwrap();
		for i in 0..frames * channels as usize {
			w.write_sample(if i % 2 == 0 { 16384i16 } else { -16384 }).unwrap();
		}
		w.finalize().unwrap();
		out.into_inner()
	}

	#[test]
	fn mono_44k_becomes_stereo_48k() {
		let cue = decode(&wav(1, 44_100, 44_100)).unwrap();
		// One second stays one second.
		assert!((cue.seconds() - 1.0).abs() < 0.01, "{}", cue.seconds());
		// Both sides carry the same sample.
		assert_eq!(cue.0[0], cue.0[1]);
		assert!((cue.0[0] - 0.5).abs() < 0.01);
	}

	#[test]
	fn stereo_keeps_its_sides() {
		let cue = decode(&wav(2, 48_000, 100)).unwrap();
		assert_eq!(cue.0.len(), 200);
		assert!(cue.0[0] > 0.0 && cue.0[1] < 0.0);
	}

	#[test]
	fn other_data_is_refused() {
		assert!(matches!(decode(b"GIF89a"), Err(CueError::UnknownFormat)));
		assert!(decode(b"RIFF....WAVE").is_err());
	}

	#[test]
	fn tones_are_short_and_not_clipped() {
		for tone in [
			Tone::Up,
			Tone::Down,
			Tone::Pop,
			Tone::Poke,
			Tone::Alert,
			Tone::Click,
			Tone::Done,
			Tone::Whisper,
		] {
			let cue = tone.cue();
			assert!(cue.seconds() > 0.02 && cue.seconds() < 0.6, "{tone:?}");
			assert!(cue.0.iter().all(|s| s.abs() <= 1.0));
			assert!(cue.0.iter().any(|s| s.abs() > 0.1), "{tone:?} is audible");
		}
	}
}
