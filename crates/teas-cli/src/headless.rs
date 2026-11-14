//! Audio without devices, for automated tests against a server.
//!
//! - `--tone HZ` sends a generated sine wave through the normal capture chain
//!   (gain, voice activation, Opus) instead of the microphone.
//! - `--listen` decodes and mixes received voice exactly like playback would, but measures
//!   the result instead of sending it to the speakers.
//! - `--bursts` (with `--tone`) sends 0.5 s of tone every 2 s and logs `[tone] onset <ms>`
//!   (Unix time) when each burst is captured; `--listen` logs `[audio] onset <ms>` when sound
//!   arrives after silence. On one machine the difference is the latency from capture to
//!   playback, without the audio devices.
//! - `--listen` also counts dropouts: silence shorter than 1 s between received sound, which
//!   in a continuous tone means lost or late packets. `--report SECS` prints the counters of
//!   each window (see `scripts/soak.sh`).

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
	/// Gaps of silence shorter than 1 s between received sound.
	pub dropouts: u64,
	/// 20 ms frames in those gaps.
	pub dropout_frames: u64,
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

	/// The counters since `earlier`, for one report window. The peak is not windowed.
	pub fn since(&self, earlier: &Stats) -> Stats {
		Stats {
			voiced_frames: self.voiced_frames - earlier.voiced_frames,
			peak_db: self.peak_db,
			sum_db: self.sum_db - earlier.sum_db,
			crossings: self.crossings - earlier.crossings,
			samples: self.samples - earlier.samples,
			sent_packets: self.sent_packets - earlier.sent_packets,
			dropouts: self.dropouts - earlier.dropouts,
			dropout_frames: self.dropout_frames - earlier.dropout_frames,
		}
	}
}

impl HeadlessAudio {
	/// Start the 20 ms clock. Packets produced by `tone` go to the returned receiver.
	pub fn start(
		tone: Option<f32>,
		bursts: bool,
	) -> anyhow::Result<(Arc<Self>, mpsc::Receiver<OutPacket>)> {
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
			// Frames since start, for bursts; silent frames in a row, for onsets.
			let mut frame_no = 0u64;
			let mut silent = u32::MAX;
			loop {
				tick.tick().await;
				if let Some(hz) = tone {
					// Bursts: 25 frames (0.5 s) on, 75 off.
					let on = !bursts || frame_no % 100 < 25;
					if bursts && frame_no.is_multiple_of(100) {
						eprintln!("[tone] onset {}", unix_ms());
					}
					frame_no += 1;
					let step = hz * std::f32::consts::TAU / teas_audio::SAMPLE_RATE as f32;
					let amplitude = if on { 0.3 } else { 0.0 };
					let frame: Vec<f32> = (0..FRAME_SAMPLES)
						.map(|_| {
							phase = (phase + step) % std::f32::consts::TAU;
							amplitude * phase.sin()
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
				if db <= -60.0 {
					silent = silent.saturating_add(1);
				} else {
					// Sound after at least 0.2 s of silence.
					if silent >= 10 {
						eprintln!("[audio] onset {}", unix_ms());
					}
					let mut s = clock.stats.lock().unwrap();
					// Shorter than 1 s: a dropout inside a stretch of sound, not a pause.
					if (1..50).contains(&silent) {
						s.dropouts += 1;
						s.dropout_frames += u64::from(silent);
					}
					silent = 0;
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

pub fn unix_ms() -> u128 {
	std::time::SystemTime::now()
		.duration_since(std::time::UNIX_EPOCH)
		.map(|d| d.as_millis())
		.unwrap_or(0)
}
