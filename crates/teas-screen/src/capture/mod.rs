//! Capturing a screen as pictures for the encoder.
//!
//! macOS uses ScreenCaptureKit (`macos.rs`): the system scales the picture and hands over
//! NV12. Windows and Linux use xcap (`desktop.rs`): Windows.Graphics.Capture, PipeWire on
//! Wayland, XCB on X11; full-size RGBA that we scale down ourselves.
//!
//! Each capture runs on a thread of its own and delivers the newest pictures on a channel;
//! when the encoder falls behind, pictures are dropped rather than queued.

use std::sync::mpsc::{Receiver, Sender, sync_channel};

use crate::picture::YuvFrame;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
use macos as backend;

#[cfg(any(target_os = "windows", all(target_os = "linux", feature = "capture-linux")))]
mod desktop;
#[cfg(any(target_os = "windows", all(target_os = "linux", feature = "capture-linux")))]
use desktop as backend;

#[cfg(not(any(
	target_os = "macos",
	target_os = "windows",
	all(target_os = "linux", feature = "capture-linux")
)))]
mod unavailable;
#[cfg(not(any(
	target_os = "macos",
	target_os = "windows",
	all(target_os = "linux", feature = "capture-linux")
)))]
use unavailable as backend;

/// Whether this build can capture the screen (not Linux builds without `capture-linux`).
pub const AVAILABLE: bool = cfg!(any(
	target_os = "macos",
	target_os = "windows",
	all(target_os = "linux", feature = "capture-linux")
));

/// What to capture, by the system's own id (as [`sources`] lists them).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Target {
	Display(u32),
	Window(u32),
}

/// Something that can be shared, for a chooser.
#[derive(Clone, Debug)]
pub struct SourceInfo {
	pub target: Target,
	/// "Display 1", or the window's title.
	pub name: String,
	/// The window's application; empty for displays.
	pub app: String,
	pub width: u32,
	pub height: u32,
}

/// Previews fit in this.
pub const THUMBNAIL: (usize, usize) = (320, 200);

/// Displays (the main one first), then windows worth sharing (on screen, with a title, not
/// tiny). Quick, but asks the system: call it off the UI thread.
pub fn sources() -> anyhow::Result<Vec<SourceInfo>> {
	backend::sources()
}

/// A preview to take: what of, a name for the log, and the capture.
type ThumbnailJob = (Target, String, Box<dyn FnOnce() -> Option<crate::Frame> + Send>);

/// Small pictures of `targets` (macOS 14 and later; Windows and Linux), one after the
/// other, each given at most `limit`: a window the system does not answer for (it can take
/// half a minute to give up) costs no more than that. `each` gets every picture that comes.
/// Takes a capture per target: call it off the UI thread.
pub fn thumbnails(
	targets: &[Target],
	limit: std::time::Duration,
	mut each: impl FnMut(Target, crate::Frame),
) -> anyhow::Result<()> {
	for (target, label, job) in backend::thumbnail_jobs(targets)? {
		let (done, result) = sync_channel(1);
		let begun = std::time::Instant::now();
		std::thread::Builder::new().name("screen-thumbnail".into()).spawn(move || {
			let _ = done.send(job());
		})?;
		match result.recv_timeout(limit) {
			Ok(Some(frame)) => each(target, frame),
			Ok(None) => tracing::debug!(%label, "no preview"),
			Err(_) => {
				tracing::warn!(%label, ?limit, "no preview in time; the system did not answer");
				continue;
			}
		}
		tracing::debug!(%label, elapsed = ?begun.elapsed(), "preview");
	}
	Ok(())
}

#[derive(Clone, Copy, Debug)]
pub struct CaptureOptions {
	/// What to capture; `None` for the main display. A window or display that is gone
	/// fails the start.
	pub target: Option<Target>,
	/// The picture is scaled down to fit in this, keeping its shape.
	pub max_size: (usize, usize),
	pub fps: u32,
}

impl Default for CaptureOptions {
	fn default() -> Self {
		Self { target: None, max_size: (1920, 1080), fps: 15 }
	}
}

/// A running capture. Dropping it stops it.
pub struct Capture {
	stop: Option<Sender<()>>,
}

impl Drop for Capture {
	fn drop(&mut self) {
		if let Some(stop) = self.stop.take() {
			let _ = stop.send(());
		}
	}
}

/// Start capturing. Fails at once when the screen may not be recorded (macOS asks the user
/// the first time and fails until they allow it in System Settings).
pub fn start(options: CaptureOptions) -> anyhow::Result<(Capture, Receiver<YuvFrame>)> {
	let (frames_tx, frames) = sync_channel(2);
	let (started_tx, started) = sync_channel(1);
	let (stop, stopped) = std::sync::mpsc::channel();
	std::thread::Builder::new()
		.name("screen-capture".into())
		.spawn(move || backend::run(options, frames_tx, started_tx, stopped))?;
	match started.recv() {
		Ok(Ok(())) => Ok((Capture { stop: Some(stop) }, frames)),
		Ok(Err(e)) => Err(e),
		Err(_) => anyhow::bail!("screen capture stopped before it started"),
	}
}
