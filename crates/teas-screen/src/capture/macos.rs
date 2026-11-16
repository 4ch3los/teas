//! macOS: ScreenCaptureKit.

use std::sync::mpsc::{Receiver, SyncSender};

use screencapturekit::cm::CMSampleBufferExt;
use screencapturekit::cv::CVPixelBufferLockFlags;
use screencapturekit::prelude::*;
use screencapturekit::screenshot_manager::SCScreenshotManager;

use super::{CaptureOptions, SourceInfo, THUMBNAIL, Target};
use crate::Frame;
use crate::picture::{self, YuvFrame};

/// What to tell the user when macOS does not let us record. The first attempt shows the
/// system's own prompt; after that, only System Settings can change it.
const NOT_ALLOWED: &str = "Teas may not record the screen. Allow it in System Settings → \
	Privacy & Security → Screen & System Audio Recording, then try again (macOS may ask you \
	to restart Teas).";

fn shareable() -> anyhow::Result<SCShareableContent> {
	SCShareableContent::get().map_err(|e| anyhow::anyhow!("{NOT_ALLOWED} ({e})"))
}

/// Sizes are in points; Retina screens have twice that in pixels. Asking for twice the
/// points, scaled down to fit, gives the most detail that fits.
fn pixels(width: f64, height: f64) -> (usize, usize) {
	((width.max(1.0) * 2.0) as usize, (height.max(1.0) * 2.0) as usize)
}

/// Windows worth offering: normal ones (layer 0) on screen, with a title, not tiny, and not
/// our own.
fn worth_sharing(window: &SCWindow) -> bool {
	let size = window.frame().size;
	let own =
		window.owning_application().is_some_and(|a| a.process_id() == std::process::id() as i32);
	window.is_on_screen()
		&& window.window_layer() == 0
		&& window.title().is_some_and(|t| !t.trim().is_empty())
		&& size.width >= 120.0
		&& size.height >= 80.0
		&& !own
}

pub(super) fn sources() -> anyhow::Result<Vec<SourceInfo>> {
	let content = shareable()?;
	let displays = content.displays();
	let mut out = Vec::new();
	for (i, display) in displays.iter().enumerate() {
		let name = if displays.len() == 1 {
			"Entire screen".to_string()
		} else {
			format!("Screen {}", i + 1)
		};
		out.push(SourceInfo {
			target: Target::Display(display.display_id()),
			name,
			app: String::new(),
			width: display.width(),
			height: display.height(),
		});
	}
	for window in content.windows().iter().filter(|w| worth_sharing(w)) {
		let size = window.frame().size;
		out.push(SourceInfo {
			target: Target::Window(window.window_id()),
			name: window.title().unwrap_or_default(),
			app: window.owning_application().map(|a| a.application_name()).unwrap_or_default(),
			width: size.width as u32,
			height: size.height as u32,
		});
	}
	Ok(out)
}

pub(super) fn thumbnail_jobs(targets: &[Target]) -> anyhow::Result<Vec<super::ThumbnailJob>> {
	let content = shareable()?;
	let (displays, windows) = (content.displays(), content.windows());
	let mut jobs: Vec<super::ThumbnailJob> = Vec::new();
	for &target in targets {
		let (label, filter, size) = match target {
			Target::Display(id) => {
				let Some(d) = displays.iter().find(|d| d.display_id() == id) else { continue };
				let Ok(filter) =
					SCContentFilter::create().with_display(d).with_excluding_windows(&[]).build()
				else {
					continue;
				};
				(
					format!("display {id}"),
					filter,
					pixels(f64::from(d.width()), f64::from(d.height())),
				)
			}
			Target::Window(id) => {
				let Some(w) = windows.iter().find(|w| w.window_id() == id) else { continue };
				let Ok(filter) = SCContentFilter::create().with_window(w).build() else { continue };
				let app = w.owning_application().map(|a| a.application_name()).unwrap_or_default();
				let size = w.frame().size;
				(format!("window {id} ({app})"), filter, pixels(size.width, size.height))
			}
		};
		jobs.push((target, label, Box::new(move || thumbnail(&filter, size))));
	}
	Ok(jobs)
}

/// A small picture of what `filter` shows; `None` before macOS 14, which has no screenshot
/// API for this.
fn thumbnail(filter: &SCContentFilter, size: (usize, usize)) -> Option<Frame> {
	let (width, height) = picture::fit(size, THUMBNAIL);
	let config = SCStreamConfiguration::new()
		.with_width(width as u32)
		.with_height(height as u32)
		.with_pixel_format(PixelFormat::YCbCr_420v)
		.with_shows_cursor(false);
	let sample = SCScreenshotManager::capture_sample_buffer(filter, &config).ok()?;
	let yuv = frame_from(&sample)?;
	Some(Frame { width: yuv.width as u32, height: yuv.height as u32, rgba: yuv.to_rgba() })
}

pub(super) fn run(
	options: CaptureOptions,
	frames: SyncSender<YuvFrame>,
	started: SyncSender<anyhow::Result<()>>,
	stop: Receiver<()>,
) {
	let stream = match open(options, frames) {
		Ok(s) => s,
		Err(e) => {
			let _ = started.send(Err(e));
			return;
		}
	};
	let _ = started.send(Ok(()));
	// Until told to stop, or until whoever started us is gone.
	let _ = stop.recv();
	if let Err(e) = stream.stop_capture() {
		tracing::debug!(%e, "stopping the screen capture");
	}
}

fn open(options: CaptureOptions, frames: SyncSender<YuvFrame>) -> anyhow::Result<SCStream> {
	let content = shareable()?;
	let (filter, native) = match options.target {
		Some(Target::Window(id)) => {
			let windows = content.windows();
			let window = windows
				.iter()
				.find(|w| w.window_id() == id)
				.ok_or_else(|| anyhow::anyhow!("That window is gone."))?;
			let size = window.frame().size;
			(
				SCContentFilter::create().with_window(window).build()?,
				pixels(size.width, size.height),
			)
		}
		target => {
			let displays = content.displays();
			let display = match target {
				Some(Target::Display(id)) => displays
					.iter()
					.find(|d| d.display_id() == id)
					.ok_or_else(|| anyhow::anyhow!("That screen is gone."))?,
				_ => displays
					.first()
					.ok_or_else(|| anyhow::anyhow!("There is no screen to share."))?,
			};
			let filter = SCContentFilter::create()
				.with_display(display)
				.with_excluding_windows(&[])
				.build()?;
			(filter, pixels(f64::from(display.width()), f64::from(display.height())))
		}
	};
	// The system scales to this, well and cheaply.
	let (width, height) = picture::fit(native, options.max_size);
	let config = SCStreamConfiguration::new()
		.with_width(width as u32)
		.with_height(height as u32)
		.with_pixel_format(PixelFormat::YCbCr_420v)
		.with_fps(options.fps)
		.with_shows_cursor(true)
		.with_queue_depth(4);
	let mut stream = SCStream::new(&filter, &config)?;
	stream.add_output_handler(
		move |sample: CMSampleBuffer, kind: SCStreamOutputType| {
			if kind == SCStreamOutputType::Screen
				&& let Some(frame) = frame_from(&sample)
			{
				// Full: the encoder is behind; this picture is dropped.
				let _ = frames.try_send(frame);
			}
		},
		SCStreamOutputType::Screen,
	)?;
	stream.start_capture().map_err(|e| anyhow::anyhow!("{NOT_ALLOWED} ({e})"))?;
	Ok(stream)
}

/// The picture in a sample, copied out. Samples without one (the screen did not change)
/// give `None`.
#[allow(unsafe_code)]
fn frame_from(sample: &CMSampleBuffer) -> Option<YuvFrame> {
	let buffer = sample.pixel_buffer()?;
	let guard = buffer.lock(CVPixelBufferLockFlags::READ_ONLY).ok()?;
	// SAFETY: `guard` keeps the buffer locked for reading while the plane slices live (they
	// are used only inside this function, before `guard` is dropped), and ScreenCaptureKit
	// does not write to a buffer once it has handed it to us.
	let (y, uv) = unsafe { (guard.plane_data(0)?, guard.plane_data(1)?) };
	YuvFrame::from_nv12(
		guard.width(),
		guard.height(),
		y,
		guard.bytes_per_row_of_plane(0),
		uv,
		guard.bytes_per_row_of_plane(1),
	)
}
