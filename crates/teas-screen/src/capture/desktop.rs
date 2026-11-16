//! Windows and Linux: xcap (Windows.Graphics.Capture or DXGI; PipeWire through the desktop
//! portal on Wayland, XCB on X11). Displays stream through xcap's recorder; windows have
//! none, so they are captured picture by picture at the frame rate. Wayland does not let
//! applications list windows: only screens are offered there. Not yet run on either system;
//! built in CI.

use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TryRecvError};
use std::time::{Duration, Instant};

use xcap::{Monitor, Window};

use super::{CaptureOptions, SourceInfo, THUMBNAIL, Target};
use crate::Frame;
use crate::picture::{self, YuvFrame};

fn monitors() -> anyhow::Result<Vec<Monitor>> {
	let mut all = Monitor::all()?;
	// The main display first, like macOS.
	all.sort_by_key(|m| !m.is_primary().unwrap_or(false));
	Ok(all)
}

fn shareable_windows() -> Vec<Window> {
	let own = std::process::id();
	Window::all()
		.unwrap_or_default()
		.into_iter()
		.filter(|w| {
			!w.is_minimized().unwrap_or(true)
				&& w.title().is_ok_and(|t| !t.trim().is_empty())
				&& w.width().unwrap_or(0) >= 120
				&& w.height().unwrap_or(0) >= 80
				&& w.pid().is_ok_and(|p| p != own)
		})
		.collect()
}

fn thumbnail(image: xcap::image::RgbaImage) -> Option<Frame> {
	let (w, h) = (image.width() as usize, image.height() as usize);
	let (width, height, rgba) = picture::shrink_rgba(w, h, image.as_raw(), w * 4, THUMBNAIL)?;
	Some(Frame { width: width as u32, height: height as u32, rgba })
}

pub(super) fn sources() -> anyhow::Result<Vec<SourceInfo>> {
	let all = monitors()?;
	let mut out = Vec::new();
	for (i, m) in all.iter().enumerate() {
		let name = if all.len() == 1 {
			"Entire screen".to_string()
		} else {
			m.friendly_name().or_else(|_| m.name()).unwrap_or_else(|_| format!("Screen {}", i + 1))
		};
		out.push(SourceInfo {
			target: Target::Display(m.id()?),
			name,
			app: String::new(),
			width: m.width().unwrap_or(0),
			height: m.height().unwrap_or(0),
		});
	}
	for w in shareable_windows() {
		out.push(SourceInfo {
			target: Target::Window(w.id()?),
			name: w.title().unwrap_or_default(),
			app: w.app_name().unwrap_or_default(),
			width: w.width().unwrap_or(0),
			height: w.height().unwrap_or(0),
		});
	}
	Ok(out)
}

/// Each job looks its display or window up again on its own thread: xcap's handles need
/// not be movable between threads.
pub(super) fn thumbnail_jobs(targets: &[Target]) -> anyhow::Result<Vec<super::ThumbnailJob>> {
	Ok(targets
		.iter()
		.map(|&target| {
			let job: Box<dyn FnOnce() -> Option<Frame> + Send> = match target {
				Target::Display(id) => Box::new(move || {
					let m =
						Monitor::all().ok()?.into_iter().find(|m| m.id().is_ok_and(|m| m == id))?;
					thumbnail(m.capture_image().ok()?)
				}),
				Target::Window(id) => Box::new(move || {
					let w =
						Window::all().ok()?.into_iter().find(|w| w.id().is_ok_and(|w| w == id))?;
					thumbnail(w.capture_image().ok()?)
				}),
			};
			(target, format!("{target:?}"), job)
		})
		.collect())
}

pub(super) fn run(
	options: CaptureOptions,
	frames: SyncSender<YuvFrame>,
	started: SyncSender<anyhow::Result<()>>,
	stop: Receiver<()>,
) {
	match options.target {
		Some(Target::Window(id)) => run_window(id, options, frames, started, stop),
		target => run_display(target, options, frames, started, stop),
	}
}

fn stopped(stop: &Receiver<()>) -> bool {
	matches!(stop.try_recv(), Ok(()) | Err(TryRecvError::Disconnected))
}

fn run_display(
	target: Option<Target>,
	options: CaptureOptions,
	frames: SyncSender<YuvFrame>,
	started: SyncSender<anyhow::Result<()>>,
	stop: Receiver<()>,
) {
	let opened = (|| -> anyhow::Result<_> {
		let all = monitors()?;
		let monitor = match target {
			Some(Target::Display(id)) => all
				.iter()
				.find(|m| m.id().is_ok_and(|m| m == id))
				.ok_or_else(|| anyhow::anyhow!("That screen is gone."))?,
			_ => all.first().ok_or_else(|| anyhow::anyhow!("There is no screen to share."))?,
		};
		let (recorder, raw) = monitor.video_recorder()?;
		recorder.start()?;
		Ok((recorder, raw))
	})();
	let (recorder, raw) = match opened {
		Ok(o) => o,
		Err(e) => {
			let _ = started.send(Err(anyhow::anyhow!("Could not record the screen: {e}")));
			return;
		}
	};
	let _ = started.send(Ok(()));
	let interval = Duration::from_secs(1) / options.fps.max(1);
	let mut last: Option<Instant> = None;
	while !stopped(&stop) {
		let frame = match raw.recv_timeout(Duration::from_millis(200)) {
			Ok(f) => f,
			Err(RecvTimeoutError::Timeout) => continue,
			Err(RecvTimeoutError::Disconnected) => break,
		};
		// xcap delivers as fast as it captures: keep to the frame rate.
		if last.is_some_and(|t| t.elapsed() < interval) {
			continue;
		}
		last = Some(Instant::now());
		let (w, h) = (frame.width as usize, frame.height as usize);
		if let Some(picture) = YuvFrame::from_rgba(w, h, &frame.raw, w * 4, options.max_size) {
			let _ = frames.try_send(picture);
		}
	}
	let _ = recorder.stop();
}

fn run_window(
	id: u32,
	options: CaptureOptions,
	frames: SyncSender<YuvFrame>,
	started: SyncSender<anyhow::Result<()>>,
	stop: Receiver<()>,
) {
	let window =
		Window::all().ok().and_then(|all| all.into_iter().find(|w| w.id().is_ok_and(|w| w == id)));
	let Some(window) = window else {
		let _ = started.send(Err(anyhow::anyhow!("That window is gone.")));
		return;
	};
	if let Err(e) = window.capture_image() {
		let _ = started.send(Err(anyhow::anyhow!("Could not record the window: {e}")));
		return;
	}
	let _ = started.send(Ok(()));
	let interval = Duration::from_secs(1) / options.fps.max(1);
	while !stopped(&stop) {
		let begun = Instant::now();
		match window.capture_image() {
			Ok(image) => {
				let (w, h) = (image.width() as usize, image.height() as usize);
				if let Some(picture) =
					YuvFrame::from_rgba(w, h, image.as_raw(), w * 4, options.max_size)
				{
					let _ = frames.try_send(picture);
				}
			}
			// Closed: nothing more to send.
			Err(e) => {
				tracing::debug!(%e, "window capture ended");
				break;
			}
		}
		std::thread::sleep(interval.saturating_sub(begun.elapsed()));
	}
}
