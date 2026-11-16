//! The encoder thread: pictures in, H.264 access units out.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use openh264::OpenH264API;
use openh264::encoder::{
	BitRate, Encoder, EncoderConfig, FrameRate, IntraFramePeriod, RateControlMode, UsageType,
	VuiConfig,
};

use crate::picture::YuvFrame;

/// A still screen sends no new pictures; the last one is sent again this often, so viewers
/// who join or lose a packet get a picture without waiting for the screen to change.
const IDLE_REPEAT: Duration = Duration::from_secs(1);
/// Encoded pictures waiting to be sent; more means the network is behind.
const QUEUE: usize = 8;

/// A running encoder. Dropping it stops the thread.
pub(crate) struct EncoderThread {
	pub units: tokio::sync::mpsc::Receiver<bytes::Bytes>,
	/// Set to make the next picture a key frame (a new viewer, a lost picture).
	pub want_key: Arc<AtomicBool>,
	stop: Arc<AtomicBool>,
}

impl Drop for EncoderThread {
	fn drop(&mut self) {
		self.stop.store(true, Ordering::Relaxed);
	}
}

pub(crate) fn spawn(
	frames: Receiver<YuvFrame>,
	fps: u32,
	bitrate: u32,
) -> anyhow::Result<EncoderThread> {
	let config = EncoderConfig::new()
		.usage_type(UsageType::ScreenContentRealTime)
		.bitrate(BitRate::from_bps(bitrate))
		.max_frame_rate(FrameRate::from_hz(fps as f32))
		.rate_control_mode(RateControlMode::Bitrate)
		// Key frames come when asked for; this is the fallback.
		.intra_frame_period(IntraFramePeriod::from_num_frames(fps * 10))
		.vui(VuiConfig::bt709());
	let mut encoder = Encoder::with_api_config(OpenH264API::from_source(), config)?;
	let (units_tx, units) = tokio::sync::mpsc::channel(QUEUE);
	let want_key = Arc::new(AtomicBool::new(true));
	let stop = Arc::new(AtomicBool::new(false));
	let (key, stopped) = (want_key.clone(), stop.clone());
	std::thread::Builder::new().name("screen-encode".into()).spawn(move || {
		let mut last: Option<YuvFrame> = None;
		let mut sent = Instant::now();
		while !stopped.load(Ordering::Relaxed) {
			let keyed = key.load(Ordering::Relaxed);
			let wait = if keyed && last.is_some() {
				Duration::ZERO
			} else {
				IDLE_REPEAT.saturating_sub(sent.elapsed()).max(Duration::from_millis(50))
			};
			match frames.recv_timeout(wait) {
				Ok(mut frame) => {
					// Only the newest picture matters.
					while let Ok(newer) = frames.try_recv() {
						frame = newer;
					}
					last = Some(frame);
				}
				Err(RecvTimeoutError::Timeout) => {
					if !keyed && sent.elapsed() < IDLE_REPEAT {
						continue;
					}
				}
				Err(RecvTimeoutError::Disconnected) => break,
			}
			let Some(frame) = &last else { continue };
			if key.swap(false, Ordering::Relaxed) {
				encoder.force_intra_frame();
			}
			let data = match encoder.encode(frame) {
				Ok(bits) => bits.to_vec(),
				Err(e) => {
					tracing::warn!(%e, "picture not encoded");
					continue;
				}
			};
			sent = Instant::now();
			// Empty when the rate control skipped the picture.
			if data.is_empty() {
				continue;
			}
			match units_tx.try_send(bytes::Bytes::from(data)) {
				Ok(()) => {}
				// Dropping a picture breaks the ones after it: start again from a key frame.
				Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {
					key.store(true, Ordering::Relaxed)
				}
				Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => break,
			}
		}
	})?;
	Ok(EncoderThread { units, want_key, stop })
}
