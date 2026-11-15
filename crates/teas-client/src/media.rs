//! Avatars and icons from the server's file store, a few at a time.
//!
//! A tree of a few hundred users can ask for as many avatars at once; servers limit the
//! transfers of one client, so requests wait in a queue and at most [`MAX_RUNNING`] run.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc;
use tracing::debug;
use tsclientlib::{ChannelId, FiletransferHandle};

use crate::client::Inner;
use crate::notify::Notification;
use crate::state::ConnectionId;

const MAX_RUNNING: usize = 3;
/// Pictures bigger than this are not read.
const MAX_BYTES: u64 = 4 << 20;

/// Icon ids below this are drawn by clients themselves and are not on the server.
pub const FIRST_SERVER_ICON: u32 = 1000;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Wanted {
	/// A client's avatar: their uid and avatar hash.
	Avatar {
		uid: String,
		hash: String,
	},
	Icon(u32),
}

impl Wanted {
	fn path(&self) -> Option<String> {
		match self {
			Wanted::Avatar { uid, hash } if !hash.is_empty() => crate::connection::avatar_path(uid),
			Wanted::Avatar { .. } => None,
			Wanted::Icon(id) if *id >= FIRST_SERVER_ICON => Some(format!("/icon_{id}")),
			Wanted::Icon(_) => None,
		}
	}
}

pub(crate) struct MediaQueue {
	id: ConnectionId,
	queue: VecDeque<Wanted>,
	/// Asked for this session, to ask once.
	seen: HashSet<Wanted>,
	waiting: HashMap<FiletransferHandle, Wanted>,
	running: usize,
	freed_tx: mpsc::UnboundedSender<()>,
	pub freed_rx: mpsc::UnboundedReceiver<()>,
}

impl MediaQueue {
	pub fn new(id: ConnectionId) -> Self {
		let (freed_tx, freed_rx) = mpsc::unbounded_channel();
		Self {
			id,
			queue: VecDeque::new(),
			seen: HashSet::new(),
			waiting: HashMap::new(),
			running: 0,
			freed_tx,
			freed_rx,
		}
	}

	/// Queue a download unless it was asked for already, and start what fits.
	pub fn want(&mut self, wanted: Wanted, con: &mut tsclientlib::Connection) {
		if wanted.path().is_some() && self.seen.insert(wanted.clone()) {
			self.queue.push_back(wanted);
		}
		self.pump(con);
	}

	/// A download finished or failed: start the next one.
	pub fn freed(&mut self, con: &mut tsclientlib::Connection) {
		self.running = self.running.saturating_sub(1);
		self.pump(con);
	}

	fn pump(&mut self, con: &mut tsclientlib::Connection) {
		while self.running < MAX_RUNNING {
			let Some(wanted) = self.queue.pop_front() else { break };
			let Some(path) = wanted.path() else { continue };
			match con.download_file(ChannelId(0), &path, None, None) {
				Ok(handle) => {
					self.running += 1;
					self.waiting.insert(handle, wanted);
				}
				Err(e) => debug!(%e, path, "cannot request the file"),
			}
		}
	}

	/// The server opened a stream. Returns it back when it is not ours.
	pub fn ready(
		&mut self,
		handle: FiletransferHandle,
		download: tsclientlib::FileDownloadResult,
		ctx: &Inner,
	) -> Option<tsclientlib::FileDownloadResult> {
		let Some(wanted) = self.waiting.remove(&handle) else { return Some(download) };
		let (notify, freed, connection) = (ctx.notifier(), self.freed_tx.clone(), self.id);
		tokio::spawn(async move {
			match read(download).await {
				Ok(data) => {
					let data: Arc<[u8]> = data.into();
					let n = match wanted {
						Wanted::Avatar { uid, hash } => {
							Notification::Avatar { connection, uid, hash, data }
						}
						Wanted::Icon(icon) => Notification::Icon { connection, icon, data },
					};
					let _ = notify.send(n);
				}
				Err(e) => debug!(%e, "picture download failed"),
			}
			let _ = freed.send(());
		});
		None
	}

	/// The server refused. Returns false when it was not ours.
	pub fn failed(
		&mut self,
		handle: FiletransferHandle,
		con: &mut tsclientlib::Connection,
	) -> bool {
		match self.waiting.remove(&handle) {
			Some(wanted) => {
				debug!(?wanted, "the server refused the picture");
				self.freed(con);
				true
			}
			None => false,
		}
	}
}

async fn read(download: tsclientlib::FileDownloadResult) -> std::io::Result<Vec<u8>> {
	use tokio::io::AsyncReadExt;
	if download.size > MAX_BYTES {
		return Err(std::io::Error::other("file too large"));
	}
	let mut data = Vec::with_capacity(download.size as usize);
	let read = tokio::time::timeout(
		Duration::from_secs(20),
		download.stream.take(download.size).read_to_end(&mut data),
	)
	.await
	.map_err(|_| std::io::Error::other("timed out"))?;
	read?;
	Ok(data)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn paths() {
		assert_eq!(Wanted::Icon(3_000_000_000).path().as_deref(), Some("/icon_3000000000"));
		// Built-in icons are not on the server.
		assert_eq!(Wanted::Icon(500).path(), None);
		assert_eq!(Wanted::Icon(0).path(), None);
		let none = Wanted::Avatar { uid: "AP8a".into(), hash: String::new() };
		assert_eq!(none.path(), None);
		let some = Wanted::Avatar { uid: "AP8a".into(), hash: "x".into() };
		assert_eq!(some.path().as_deref(), Some("/avatar_aappbk"));
	}
}
