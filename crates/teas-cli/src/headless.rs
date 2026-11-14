//! Audio without devices, for automated tests against a server.
//!
//! - `--tone HZ` sends a generated sine wave through the normal capture chain
//!   (gain, voice activation, Opus) instead of the microphone.
//! - `--listen` decodes and mixes received voice exactly like playback would, but measures
//!   the result instead of sending it to the speakers.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use teas_audio::{
	CaptureProcessor, FRAME_SAMPLES, InAudioBuf, Mixer, OutPacket, TalkerId, TransmitMode,
	WhisperTarget,
};
use teas_client::VoiceIo;
use tokio::sync::mpsc;

pub struct HeadlessAudio {
	mixer: Mutex<Mixer>,
	capture: Mutex<CaptureProcessor>,
	stats: Mutex<Stats>,
}

/// What `--listen` heard.
#[derive(Clone, Copy, Debug, Default)]
pub struct Stats {
	/// 20 ms frames with any received audio.
	pub voiced_frames: u64,
	/// Loudest frame, dBFS.
	pub peak_db: f32,
	/// Sum of per-frame levels of voiced frames, for the average.
	sum_db: f64,
	/// Zero crossings counted in voiced frames, to estimate the received pitch.
	crossings: u64,
	/// Mono samples looked at for the crossing count.
	samples: u64,
	/// Packets sent with `--tone`.
	pub sent_packets: u64,
}

impl Stats {
	pub fn average_db(&self) -> f32 {
		if self.voiced_frames == 0 {
			-100.0
		} else {
			(self.sum_db / self.voiced_frames as f64) as f32
		}
	}

	/// Frequency estimated from zero crossings of the received signal.
	pub fn estimated_hz(&self) -> f32 {
		if self.samples == 0 {
			return 0.0;
		}
		self.crossings as f32 / 2.0 / (self.samples as f32 / teas_audio::SAMPLE_RATE as f32)
	}
}

impl HeadlessAudio {
	/// Start the 20 ms clock. Packets produced by `tone` go to the returned receiver.
	pub fn start(tone: Option<f32>) -> anyhow::Result<(Arc<Self>, mpsc::Receiver<OutPacket>)> {
		let mut capture = CaptureProcessor::new()?;
		capture.set_mode(TransmitMode::Continuous);
		let this = Arc::new(Self {
			mixer: Mutex::new(Mixer::new()),
			capture: Mutex::new(capture),
			stats: Mutex::new(Stats { peak_db: -100.0, ..Default::default() }),
		});
		let (tx, rx) = mpsc::channel(64);
		let clock = this.clone();
		tokio::spawn(async move {
			let mut tick = tokio::time::interval(Duration::from_millis(20));
			tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Burst);
			let mut phase = 0.0f32;
			let mut out = vec![0.0f32; FRAME_SAMPLES * 2];
			loop {
				tick.tick().await;
				if let Some(hz) = tone {
					let step = hz * std::f32::consts::TAU / teas_audio::SAMPLE_RATE as f32;
					let frame: Vec<f32> = (0..FRAME_SAMPLES)
						.map(|_| {
							phase = (phase + step) % std::f32::consts::TAU;
							0.3 * phase.sin()
						})
						.collect();
					let mut sent = 0;
					clock.capture.lock().unwrap().push(&frame, |p| {
						if tx.try_send(p).is_ok() {
							sent += 1;
						}
					});
					clock.stats.lock().unwrap().sent_packets += sent;
				}
				// Pull one frame out of the jitter buffers, as the output device would.
				clock.mixer.lock().unwrap().fill(&mut out);
				let mono: Vec<f32> = out.chunks(2).map(|c| c[0]).collect();
				let mean_sq = mono.iter().map(|s| s * s).sum::<f32>() / mono.len() as f32;
				let db = (10.0 * mean_sq.max(1e-10).log10()).max(-100.0);
				if db > -60.0 {
					let mut s = clock.stats.lock().unwrap();
					s.voiced_frames += 1;
					s.sum_db += f64::from(db);
					s.peak_db = s.peak_db.max(db);
					s.crossings +=
						mono.windows(2).filter(|w| (w[0] < 0.0) != (w[1] < 0.0)).count() as u64;
					s.samples += mono.len() as u64;
				}
			}
		});
		Ok((this, rx))
	}

	pub fn stats(&self) -> Stats {
		*self.stats.lock().unwrap()
	}
}

impl VoiceIo for HeadlessAudio {
	fn play(&self, id: TalkerId, packet: InAudioBuf) -> bool {
		self.mixer.lock().unwrap().push(id, packet)
	}

	fn talkers(&self) -> Vec<TalkerId> {
		self.mixer.lock().unwrap().talkers()
	}

	fn remove_connection(&self, connection: u64) {
		self.mixer.lock().unwrap().remove_connection(connection)
	}

	fn set_capture_muted(&self, muted: bool) {
		self.capture.lock().unwrap().set_muted(muted)
	}

	fn set_output_muted(&self, muted: bool) {
		self.mixer.lock().unwrap().set_output_muted(muted)
	}

	fn set_push_to_talk(&self, pressed: bool) {
		self.capture.lock().unwrap().set_push_to_talk(pressed)
	}

	fn set_user_volume(&self, id: TalkerId, volume: f32) {
		self.mixer.lock().unwrap().set_user_volume(id, volume)
	}

	fn set_user_muted(&self, id: TalkerId, muted: bool) {
		self.mixer.lock().unwrap().set_user_muted(id, muted)
	}

	fn set_whisper(&self, target: Option<WhisperTarget>) {
		self.capture.lock().unwrap().set_whisper(target)
	}

	fn is_transmitting(&self) -> bool {
		self.capture.lock().unwrap().is_transmitting()
	}
}
