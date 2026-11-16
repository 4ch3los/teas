//! Builds without screen capture (Linux without the `capture-linux` feature): watching
//! works, sharing says it is not available.

use std::sync::mpsc::{Receiver, SyncSender};

use super::{CaptureOptions, SourceInfo, Target};
use crate::picture::YuvFrame;

const NOT_AVAILABLE: &str = "Sharing the screen is not available in this build of Teas yet.";

pub(super) fn sources() -> anyhow::Result<Vec<SourceInfo>> {
	anyhow::bail!(NOT_AVAILABLE)
}

pub(super) fn thumbnail_jobs(_targets: &[Target]) -> anyhow::Result<Vec<super::ThumbnailJob>> {
	Ok(Vec::new())
}

pub(super) fn run(
	_options: CaptureOptions,
	_frames: SyncSender<YuvFrame>,
	started: SyncSender<anyhow::Result<()>>,
	_stop: Receiver<()>,
) {
	let _ = started.send(Err(anyhow::anyhow!(NOT_AVAILABLE)));
}
