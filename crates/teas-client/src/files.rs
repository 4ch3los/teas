//! Channel files: listing, and transfers with progress, pause, resume and cancel.
//!
//! A transfer is asked for on the connection (`ftinitdownload` / `ftinitupload`); the server
//! answers with a TCP stream to its file transfer port, which a task here copies from or to
//! the local file. Transfers outlive reconnects: a stream that is already open keeps going,
//! and one that failed can be resumed.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Duration;

use std::collections::HashMap;

use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::sync::{broadcast, mpsc};
use tracing::debug;
use tsclientlib::messages::c2s;
use tsclientlib::prelude::*;
use tsclientlib::{ChannelId, FiletransferHandle, InMessage, MessageHandle, TsError};

use crate::client::Inner;
use crate::notify::Notification;
use crate::state::ConnectionId;

/// One entry of a channel's file list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileEntry {
	pub name: String,
	/// Bytes; 0 for folders.
	pub size: u64,
	/// Unix seconds.
	pub modified: i64,
	pub is_dir: bool,
}

/// Our id for a transfer, from [`crate::Client::new_transfer_id`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TransferId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransferKind {
	Download,
	Upload,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TransferState {
	/// Asked the server; no data yet.
	Waiting,
	Running,
	/// Stopped by the user; can be resumed.
	Paused,
	Done,
	/// Can be resumed.
	Failed(String),
	Cancelled,
}

impl TransferState {
	pub fn is_active(&self) -> bool {
		matches!(self, Self::Waiting | Self::Running)
	}

	pub fn can_resume(&self) -> bool {
		matches!(self, Self::Paused | Self::Failed(_))
	}
}

/// A transfer as front ends see it, published as [`Notification::Transfer`] whenever it
/// moves on (progress at most a few times a second).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransferInfo {
	pub id: TransferId,
	pub connection: ConnectionId,
	pub kind: TransferKind,
	pub channel: u64,
	/// Path on the server, like `/docs/a.txt`.
	pub remote: String,
	/// The file on this device. Downloads are written next to it as `<name>.part` until
	/// they are done.
	pub local: PathBuf,
	/// Total bytes; 0 until the server tells for downloads.
	pub size: u64,
	pub done: u64,
	pub state: TransferState,
	/// Recent speed while running.
	pub bytes_per_second: u64,
}

impl TransferInfo {
	/// The file's name, for lists.
	pub fn name(&self) -> &str {
		file_name(&self.remote)
	}
}

/// `dir` and `name` as one server path: `join("/", "a")` is `/a`, `join("/x", "a")` is
/// `/x/a`.
pub fn join(dir: &str, name: &str) -> String {
	let dir = dir.trim_end_matches('/');
	format!("{dir}/{name}")
}

/// The folder a server path is in: `/x/a` is in `/x`, `/a` in `/`.
pub fn parent(path: &str) -> String {
	match path.trim_end_matches('/').rsplit_once('/') {
		Some(("", _)) | None => "/".into(),
		Some((dir, _)) => dir.into(),
	}
}

pub fn file_name(path: &str) -> &str {
	path.trim_end_matches('/').rsplit('/').next().unwrap_or(path)
}

/// Why a file or folder name cannot be used, if it cannot.
pub fn invalid_name(name: &str) -> Option<&'static str> {
	if name.trim().is_empty() {
		Some("A name is needed.")
	} else if name.contains('/') || name.contains('\\') {
		Some("Names cannot contain / or \\.")
	} else if name == "." || name == ".." {
		Some("That name is taken by the system.")
	} else {
		None
	}
}

/// Where a download is written while it runs.
pub(crate) fn part_path(local: &Path) -> PathBuf {
	let mut name = local.file_name().unwrap_or_default().to_os_string();
	name.push(".part");
	local.with_file_name(name)
}

const RUN: u8 = 0;
const PAUSE: u8 = 1;
const CANCEL: u8 = 2;

/// Lets the session pause or cancel a running copy.
#[derive(Clone, Debug, Default)]
pub(crate) struct Control(Arc<AtomicU8>);

impl Control {
	pub fn pause(&self) {
		self.0.store(PAUSE, Ordering::Relaxed);
	}
	pub fn cancel(&self) {
		self.0.store(CANCEL, Ordering::Relaxed);
	}
	pub fn resume(&self) {
		self.0.store(RUN, Ordering::Relaxed);
	}
	fn get(&self) -> u8 {
		self.0.load(Ordering::Relaxed)
	}
	pub fn is_stopped(&self) -> bool {
		self.get() != RUN
	}
}

/// How a copy ended, sent back to the connection.
#[derive(Debug)]
pub(crate) enum Outcome {
	Done,
	Paused { done: u64 },
	Cancelled,
	Failed { done: u64, error: String },
}

/// A transfer the connection keeps.
#[derive(Debug)]
pub(crate) struct Job {
	pub info: TransferInfo,
	pub password: Option<String>,
	pub overwrite: bool,
	pub control: Control,
	/// The request in flight, until the server answers it.
	pub handle: Option<tsclientlib::FiletransferHandle>,
}

/// Copies report here; the session applies the outcome to its jobs.
pub(crate) type Done = mpsc::UnboundedSender<(TransferId, Outcome)>;

/// Progress reports, at most every `REPORT` while running.
const REPORT: Duration = Duration::from_millis(250);
const BUFFER: usize = 64 * 1024;
/// A stalled stream fails after this.
const STALL: Duration = Duration::from_secs(30);

struct Reporter {
	info: TransferInfo,
	notify: broadcast::Sender<Notification>,
	last: tokio::time::Instant,
	last_done: u64,
}

impl Reporter {
	fn new(info: TransferInfo, notify: broadcast::Sender<Notification>) -> Self {
		let last_done = info.done;
		let r = Self { info, notify, last: tokio::time::Instant::now(), last_done };
		r.send();
		r
	}

	fn send(&self) {
		let _ = self.notify.send(Notification::Transfer(self.info.clone()));
	}

	fn progress(&mut self, done: u64) {
		self.info.done = done;
		let elapsed = self.last.elapsed();
		if elapsed >= REPORT {
			let bytes = done.saturating_sub(self.last_done);
			self.info.bytes_per_second = (bytes as f64 / elapsed.as_secs_f64()) as u64;
			self.last = tokio::time::Instant::now();
			self.last_done = done;
			self.send();
		}
	}
}

/// Copy a download stream into `<local>.part` from `start` on, then rename it to `local`.
pub(crate) async fn download(
	mut stream: tokio::net::TcpStream,
	mut info: TransferInfo,
	start: u64,
	control: Control,
	notify: broadcast::Sender<Notification>,
	done: Done,
) {
	let id = info.id;
	let part = part_path(&info.local);
	info.state = TransferState::Running;
	info.done = start;
	let mut reporter = Reporter::new(info, notify);
	let result: std::io::Result<Outcome> = async {
		let mut file = tokio::fs::OpenOptions::new()
			.create(true)
			.write(true)
			.truncate(start == 0)
			.open(&part)
			.await?;
		file.set_len(start).await?;
		file.seek(std::io::SeekFrom::Start(start)).await?;
		let size = reporter.info.size;
		let mut pos = start;
		let mut buf = vec![0; BUFFER];
		while pos < size {
			match control.get() {
				PAUSE => {
					file.flush().await?;
					return Ok(Outcome::Paused { done: pos });
				}
				CANCEL => return Ok(Outcome::Cancelled),
				_ => {}
			}
			let want = BUFFER.min((size - pos) as usize);
			let n = tokio::time::timeout(STALL, stream.read(&mut buf[..want]))
				.await
				.map_err(|_| std::io::Error::other("the server stopped sending"))??;
			if n == 0 {
				file.flush().await?;
				return Ok(Outcome::Failed {
					done: pos,
					error: "the server closed the transfer".into(),
				});
			}
			file.write_all(&buf[..n]).await?;
			pos += n as u64;
			reporter.progress(pos);
		}
		file.flush().await?;
		file.sync_all().await?;
		drop(file);
		tokio::fs::rename(&part, &reporter.info.local).await?;
		Ok(Outcome::Done)
	}
	.await;
	let outcome = match result {
		Ok(Outcome::Cancelled) => {
			let _ = tokio::fs::remove_file(&part).await;
			Outcome::Cancelled
		}
		Ok(o) => o,
		Err(e) => Outcome::Failed { done: reporter.info.done, error: e.to_string() },
	};
	let _ = done.send((id, outcome));
}

/// Copy the local file into an upload stream, from where the server already has it.
pub(crate) async fn upload(
	mut stream: tokio::net::TcpStream,
	mut info: TransferInfo,
	start: u64,
	control: Control,
	notify: broadcast::Sender<Notification>,
	done: Done,
) {
	let id = info.id;
	info.state = TransferState::Running;
	info.done = start;
	let mut reporter = Reporter::new(info, notify);
	let result: std::io::Result<Outcome> = async {
		let mut file = tokio::fs::File::open(&reporter.info.local).await?;
		file.seek(std::io::SeekFrom::Start(start)).await?;
		let size = reporter.info.size;
		let mut pos = start;
		let mut buf = vec![0; BUFFER];
		while pos < size {
			match control.get() {
				PAUSE => return Ok(Outcome::Paused { done: pos }),
				CANCEL => return Ok(Outcome::Cancelled),
				_ => {}
			}
			let want = BUFFER.min((size - pos) as usize);
			let n = file.read(&mut buf[..want]).await?;
			if n == 0 {
				return Ok(Outcome::Failed { done: pos, error: "the file got shorter".into() });
			}
			tokio::time::timeout(STALL, stream.write_all(&buf[..n]))
				.await
				.map_err(|_| std::io::Error::other("the server stopped taking data"))??;
			pos += n as u64;
			reporter.progress(pos);
		}
		stream.flush().await?;
		stream.shutdown().await?;
		Ok(Outcome::Done)
	}
	.await;
	let outcome = result
		.unwrap_or_else(|e| Outcome::Failed { done: reporter.info.done, error: e.to_string() });
	let _ = done.send((id, outcome));
}

/// A command about files, routed from the connection.
#[derive(Debug)]
pub(crate) enum FileCommand {
	List {
		channel: u64,
		path: String,
		password: Option<String>,
	},
	CreateFolder {
		channel: u64,
		path: String,
		password: Option<String>,
	},
	Rename {
		channel: u64,
		from: String,
		to: String,
		password: Option<String>,
	},
	Delete {
		channel: u64,
		path: String,
		password: Option<String>,
	},
	Download {
		id: TransferId,
		channel: u64,
		path: String,
		password: Option<String>,
		to: PathBuf,
		size: u64,
	},
	Upload {
		id: TransferId,
		channel: u64,
		path: String,
		password: Option<String>,
		from: PathBuf,
		overwrite: bool,
	},
	Pause(TransferId),
	Resume(TransferId),
	Cancel(TransferId),
}

impl FileCommand {
	pub fn name(&self) -> &'static str {
		match self {
			Self::List { .. } => "list the files",
			Self::CreateFolder { .. } => "create the folder",
			Self::Rename { .. } => "rename the file",
			Self::Delete { .. } => "delete the file",
			Self::Download { .. } => "download the file",
			Self::Upload { .. } => "upload the file",
			Self::Pause(_) => "pause the transfer",
			Self::Resume(_) => "resume the transfer",
			Self::Cancel(_) => "cancel the transfer",
		}
	}
}

/// The channel password as the file commands want it.
fn hashed(password: &Option<String>) -> String {
	password
		.as_deref()
		.filter(|p| !p.is_empty())
		.map(crate::admin::hash_password)
		.unwrap_or_default()
}

/// Files and transfers of one connection. Lives across reconnects; message and transfer
/// handles do not, see [`FileState::session_ended`].
pub(crate) struct FileState {
	id: ConnectionId,
	jobs: HashMap<TransferId, Job>,
	/// Lists being received, by channel and folder.
	lists: HashMap<(u64, String), Vec<FileEntry>>,
	list_requests: HashMap<MessageHandle, (u64, String)>,
	/// Folder changes waiting for the server's answer: channel, folder, what.
	ops: HashMap<MessageHandle, (u64, String, &'static str)>,
	done_tx: Done,
	pub done_rx: mpsc::UnboundedReceiver<(TransferId, Outcome)>,
}

impl FileState {
	pub fn new(id: ConnectionId) -> Self {
		let (done_tx, done_rx) = mpsc::unbounded_channel();
		Self {
			id,
			jobs: HashMap::new(),
			lists: HashMap::new(),
			list_requests: HashMap::new(),
			ops: HashMap::new(),
			done_tx,
			done_rx,
		}
	}

	fn publish(&self, ctx: &Inner, job: &Job) {
		ctx.publish(Notification::Transfer(job.info.clone()));
	}

	fn failed(&self, ctx: &Inner, what: &str, error: String) {
		ctx.publish(Notification::CommandFailed { connection: self.id, what: what.into(), error });
	}

	/// A command while connected.
	pub fn command(&mut self, con: &mut tsclientlib::Connection, cmd: FileCommand, ctx: &Inner) {
		let what = cmd.name();
		if let Err(e) = self.try_command(con, cmd, ctx) {
			self.failed(ctx, what, e.to_string());
		}
	}

	// The error type is tsclientlib's; boxing it here would only move the allocation.
	#[allow(clippy::result_large_err)]
	fn try_command(
		&mut self,
		con: &mut tsclientlib::Connection,
		cmd: FileCommand,
		ctx: &Inner,
	) -> Result<(), tsclientlib::Error> {
		match cmd {
			FileCommand::List { channel, path, password } => {
				let part = c2s::OutFileListRequestPart {
					channel_id: ChannelId(channel),
					channel_password: hashed(&password).into(),
					path: path.as_str().into(),
				};
				let handle = part.to_packet().send_with_result(con)?;
				self.lists.insert((channel, path.clone()), Vec::new());
				self.list_requests.insert(handle, (channel, path));
			}
			FileCommand::CreateFolder { channel, path, password } => {
				let part = c2s::OutCreateDirectoryPart {
					channel_id: ChannelId(channel),
					channel_password: hashed(&password).into(),
					directory_name: path.as_str().into(),
				};
				let handle = part.to_packet().send_with_result(con)?;
				self.ops.insert(handle, (channel, parent(&path), "create the folder"));
			}
			FileCommand::Rename { channel, from, to, password } => {
				let part = c2s::OutRenameFilePart {
					channel_id: ChannelId(channel),
					channel_password: hashed(&password).into(),
					target_channel_id: None,
					target_channel_password: None,
					old_name: from.as_str().into(),
					new_name: to.as_str().into(),
				};
				let handle = part.to_packet().send_with_result(con)?;
				self.ops.insert(handle, (channel, parent(&from), "rename the file"));
			}
			FileCommand::Delete { channel, path, password } => {
				let part = c2s::OutDeleteFilePart {
					channel_id: ChannelId(channel),
					channel_password: hashed(&password).into(),
					name: path.as_str().into(),
				};
				let handle = part.to_packet().send_with_result(con)?;
				self.ops.insert(handle, (channel, parent(&path), "delete the file"));
			}
			FileCommand::Download { id, channel, path, password, to, size } => {
				let info = TransferInfo {
					id,
					connection: self.id,
					kind: TransferKind::Download,
					channel,
					remote: path,
					local: to,
					size,
					done: 0,
					state: TransferState::Waiting,
					bytes_per_second: 0,
				};
				let job = Job {
					info,
					password,
					overwrite: false,
					control: Control::default(),
					handle: None,
				};
				self.jobs.insert(id, job);
				self.request(con, id, ctx);
			}
			FileCommand::Upload { id, channel, path, password, from, overwrite } => {
				let size = std::fs::metadata(&from).map(|m| m.len());
				let info = TransferInfo {
					id,
					connection: self.id,
					kind: TransferKind::Upload,
					channel,
					remote: path,
					local: from,
					size: *size.as_ref().unwrap_or(&0),
					done: 0,
					state: TransferState::Waiting,
					bytes_per_second: 0,
				};
				let mut job =
					Job { info, password, overwrite, control: Control::default(), handle: None };
				if let Err(e) = size {
					job.info.state = TransferState::Failed(format!("cannot read the file: {e}"));
					self.publish(ctx, &job);
					self.jobs.insert(id, job);
					return Ok(());
				}
				self.jobs.insert(id, job);
				self.request(con, id, ctx);
			}
			FileCommand::Pause(id) => self.pause(id, ctx),
			FileCommand::Resume(id) => {
				let Some(job) = self.jobs.get_mut(&id) else { return Ok(()) };
				if job.info.state.can_resume() {
					job.control.resume();
					self.request(con, id, ctx);
				}
			}
			FileCommand::Cancel(id) => self.cancel(id, ctx),
		}
		Ok(())
	}

	/// Ask the server for a transfer's stream, from where it stopped.
	fn request(&mut self, con: &mut tsclientlib::Connection, id: TransferId, ctx: &Inner) {
		let Some(job) = self.jobs.get_mut(&id) else { return };
		let info = &mut job.info;
		let password = job.password.as_deref().filter(|p| !p.is_empty());
		let resume = info.state.can_resume();
		let result = match info.kind {
			TransferKind::Download => {
				// What a paused or failed attempt left on disk.
				let start = if resume {
					std::fs::metadata(part_path(&info.local)).map_or(0, |m| m.len())
				} else {
					0
				};
				info.done = start;
				con.download_file(ChannelId(info.channel), &info.remote, password, Some(start))
			}
			TransferKind::Upload => {
				// The server tells how much it already has.
				let overwrite = job.overwrite && !resume;
				con.upload_file(
					ChannelId(info.channel),
					&info.remote,
					password,
					info.size,
					overwrite,
					resume,
				)
			}
		};
		match result {
			Ok(handle) => {
				job.handle = Some(handle);
				job.info.state = TransferState::Waiting;
			}
			Err(e) => job.info.state = TransferState::Failed(e.to_string()),
		}
		job.info.bytes_per_second = 0;
		self.publish(ctx, &self.jobs[&id]);
	}

	/// Pause and cancel also work while not connected.
	pub fn pause(&mut self, id: TransferId, ctx: &Inner) {
		let Some(job) = self.jobs.get_mut(&id) else { return };
		match job.info.state {
			// The copy reports back when it has stopped.
			TransferState::Running => job.control.pause(),
			TransferState::Waiting => {
				job.control.pause();
				job.handle = None;
				job.info.state = TransferState::Paused;
				self.publish(ctx, &self.jobs[&id]);
			}
			_ => {}
		}
	}

	pub fn cancel(&mut self, id: TransferId, ctx: &Inner) {
		let Some(job) = self.jobs.get_mut(&id) else { return };
		job.control.cancel();
		match job.info.state {
			TransferState::Running => {}
			TransferState::Waiting | TransferState::Paused | TransferState::Failed(_) => {
				job.handle = None;
				job.info.state = TransferState::Cancelled;
				if job.info.kind == TransferKind::Download {
					let _ = std::fs::remove_file(part_path(&job.info.local));
				}
				self.publish(ctx, &self.jobs[&id]);
			}
			TransferState::Done | TransferState::Cancelled => {}
		}
	}

	fn job_for(&mut self, handle: FiletransferHandle) -> Option<&mut Job> {
		self.jobs.values_mut().find(|j| j.handle == Some(handle))
	}

	/// The server opened a download stream. Returns false when it is not ours.
	pub fn download_ready(
		&mut self,
		handle: FiletransferHandle,
		result: tsclientlib::FileDownloadResult,
		ctx: &Inner,
	) -> bool {
		let done = self.done_tx.clone();
		let Some(job) = self.job_for(handle) else { return false };
		job.handle = None;
		if job.control.is_stopped() {
			return true;
		}
		let start = job.info.done;
		// The whole file's size, also when resuming from a seek position.
		job.info.size = result.size;
		job.info.state = TransferState::Running;
		tokio::spawn(download(
			result.stream,
			job.info.clone(),
			start,
			job.control.clone(),
			ctx.notifier(),
			done,
		));
		true
	}

	/// The server opened an upload stream. Returns false when it is not ours.
	pub fn upload_ready(
		&mut self,
		handle: FiletransferHandle,
		result: tsclientlib::FileUploadResult,
		ctx: &Inner,
	) -> bool {
		let done = self.done_tx.clone();
		let Some(job) = self.job_for(handle) else { return false };
		job.handle = None;
		if job.control.is_stopped() {
			return true;
		}
		job.info.state = TransferState::Running;
		tokio::spawn(upload(
			result.stream,
			job.info.clone(),
			result.seek_position,
			job.control.clone(),
			ctx.notifier(),
			done,
		));
		true
	}

	/// The server refused a transfer. Returns false when it is not ours.
	pub fn transfer_failed(
		&mut self,
		handle: FiletransferHandle,
		error: &tsclientlib::Error,
		ctx: &Inner,
	) -> bool {
		let Some(job) = self.job_for(handle) else { return false };
		job.handle = None;
		job.info.state = TransferState::Failed(error.to_string());
		let id = job.info.id;
		self.publish(ctx, &self.jobs[&id]);
		true
	}

	/// A copy ended.
	pub fn ended(&mut self, id: TransferId, outcome: Outcome, ctx: &Inner) {
		let Some(job) = self.jobs.get_mut(&id) else { return };
		job.info.bytes_per_second = 0;
		job.info.state = match outcome {
			Outcome::Done => {
				job.info.done = job.info.size;
				TransferState::Done
			}
			Outcome::Paused { done } => {
				job.info.done = done;
				TransferState::Paused
			}
			Outcome::Cancelled => TransferState::Cancelled,
			Outcome::Failed { done, error } => {
				job.info.done = done;
				TransferState::Failed(error)
			}
		};
		let info = job.info.clone();
		ctx.publish(Notification::Transfer(info.clone()));
		if info.kind == TransferKind::Upload && info.state == TransferState::Done {
			ctx.publish(Notification::FilesChanged {
				connection: self.id,
				channel: info.channel,
				path: parent(&info.remote),
			});
		}
	}

	/// Messages that are not book events: file list parts.
	pub fn message(&mut self, msg: &InMessage, ctx: &Inner) {
		match msg {
			InMessage::FileList(list) => {
				for part in list.iter() {
					let entry = FileEntry {
						name: part.name.clone(),
						size: part.size,
						modified: part.date_time.unix_timestamp(),
						is_dir: !part.is_file,
					};
					self.lists
						.entry((part.channel_id.0, part.path.clone()))
						.or_default()
						.push(entry);
				}
			}
			InMessage::FileListFinished(done) => {
				for part in done.iter() {
					let key = (part.channel_id.0, part.path.clone());
					let mut files = self.lists.remove(&key).unwrap_or_default();
					sort(&mut files);
					self.list_requests.retain(|_, k| *k != key);
					ctx.publish(Notification::FileList {
						connection: self.id,
						channel: key.0,
						path: key.1,
						files: Ok(files),
					});
				}
			}
			_ => {}
		}
	}

	/// The answer to a command. Returns false when it is not ours.
	pub fn result(
		&mut self,
		handle: MessageHandle,
		result: &Result<(), tsclientlib::CommandError>,
		ctx: &Inner,
	) -> bool {
		if let Some((channel, path)) = self.list_requests.remove(&handle) {
			let files = match result {
				// The list itself ends with "finished".
				Ok(()) => return true,
				// An empty folder.
				Err(e) if e.error == TsError::DatabaseEmptyResult => Ok(Vec::new()),
				Err(e) => Err(e.to_string()),
			};
			self.lists.remove(&(channel, path.clone()));
			ctx.publish(Notification::FileList { connection: self.id, channel, path, files });
			return true;
		}
		if let Some((channel, path, what)) = self.ops.remove(&handle) {
			match result {
				Ok(()) => {
					ctx.publish(Notification::FilesChanged { connection: self.id, channel, path })
				}
				Err(e) => self.failed(ctx, what, e.to_string()),
			}
			return true;
		}
		false
	}

	/// The session ended: requests in flight will not be answered. Running copies go on.
	pub fn session_ended(&mut self, ctx: &Inner) {
		self.list_requests.clear();
		self.ops.clear();
		self.lists.clear();
		let waiting: Vec<TransferId> =
			self.jobs.values().filter(|j| j.handle.is_some()).map(|j| j.info.id).collect();
		for id in waiting {
			if let Some(job) = self.jobs.get_mut(&id) {
				job.handle = None;
				job.info.state = TransferState::Failed("the connection was lost".into());
				debug!(?id, "transfer request lost with the connection");
			}
			self.publish(ctx, &self.jobs[&id]);
		}
	}
}

/// Folders first, then by name, ignoring case.
fn sort(files: &mut [FileEntry]) {
	files.sort_by(|a, b| {
		b.is_dir.cmp(&a.is_dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
	});
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn folders_come_first() {
		let e = |name: &str, is_dir| FileEntry { name: name.into(), size: 0, modified: 0, is_dir };
		let mut v = vec![e("b.txt", false), e("Zeta", true), e("A.txt", false), e("alpha", true)];
		sort(&mut v);
		let names: Vec<_> = v.iter().map(|f| f.name.as_str()).collect();
		assert_eq!(names, ["alpha", "Zeta", "A.txt", "b.txt"]);
	}

	#[test]
	fn paths() {
		assert_eq!(join("/", "a"), "/a");
		assert_eq!(join("/x/", "a"), "/x/a");
		assert_eq!(join("/x", "a"), "/x/a");
		assert_eq!(parent("/x/a"), "/x");
		assert_eq!(parent("/a"), "/");
		assert_eq!(parent("/"), "/");
		assert_eq!(file_name("/x/a.txt"), "a.txt");
		assert_eq!(part_path(Path::new("/tmp/a.txt")), PathBuf::from("/tmp/a.txt.part"));
		assert!(invalid_name("a/b").is_some());
		assert!(invalid_name(" ").is_some());
		assert!(invalid_name("..").is_some());
		assert_eq!(invalid_name("notes.txt"), None);
	}

	fn info(local: PathBuf, size: u64) -> TransferInfo {
		TransferInfo {
			id: TransferId(1),
			connection: ConnectionId(1),
			kind: TransferKind::Download,
			channel: 1,
			remote: "/a.bin".into(),
			local,
			size,
			done: 0,
			state: TransferState::Waiting,
			bytes_per_second: 0,
		}
	}

	/// A server side that sends `data` from `from` on and a client stream connected to it.
	async fn pair() -> (tokio::net::TcpStream, tokio::net::TcpStream) {
		let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
		let addr = listener.local_addr().unwrap();
		let (client, server) =
			tokio::join!(tokio::net::TcpStream::connect(addr), listener.accept());
		(client.unwrap(), server.unwrap().0)
	}

	#[tokio::test]
	async fn download_resumes_and_renames() {
		let dir = tempfile::tempdir().unwrap();
		let local = dir.path().join("a.bin");
		let data: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
		// An earlier attempt left the first 70 000 bytes.
		std::fs::write(part_path(&local), &data[..70_000]).unwrap();

		let (client, mut server) = pair().await;
		let send = data[70_000..].to_vec();
		tokio::spawn(async move { server.write_all(&send).await.unwrap() });
		let (tx, mut rx) = mpsc::unbounded_channel();
		let (notify, mut seen) = broadcast::channel(64);
		let info = info(local.clone(), data.len() as u64);
		download(client, info, 70_000, Control::default(), notify, tx).await;
		assert!(matches!(rx.recv().await, Some((TransferId(1), Outcome::Done))));
		assert_eq!(std::fs::read(&local).unwrap(), data);
		assert!(!part_path(&local).exists());
		// The first report says it runs.
		let Ok(Notification::Transfer(first)) = seen.recv().await else { panic!() };
		assert_eq!((first.state, first.done), (TransferState::Running, 70_000));
	}

	#[tokio::test]
	async fn paused_download_keeps_the_part() {
		let dir = tempfile::tempdir().unwrap();
		let local = dir.path().join("b.bin");
		let (client, _server) = pair().await;
		let (tx, mut rx) = mpsc::unbounded_channel();
		let (notify, _) = broadcast::channel(64);
		let control = Control::default();
		control.pause();
		download(client, info(local.clone(), 10), 0, control, notify, tx).await;
		assert!(matches!(rx.recv().await, Some((_, Outcome::Paused { done: 0 }))));
		assert!(part_path(&local).exists());

		let (client, _server) = pair().await;
		let (tx, mut rx) = mpsc::unbounded_channel();
		let (notify, _) = broadcast::channel(64);
		let control = Control::default();
		control.cancel();
		download(client, info(local.clone(), 10), 0, control, notify, tx).await;
		assert!(matches!(rx.recv().await, Some((_, Outcome::Cancelled))));
		assert!(!part_path(&local).exists());
	}

	#[tokio::test]
	async fn upload_sends_the_rest() {
		let dir = tempfile::tempdir().unwrap();
		let local = dir.path().join("c.bin");
		let data: Vec<u8> = (0..150_000u32).map(|i| (i % 13) as u8).collect();
		std::fs::write(&local, &data).unwrap();
		let (client, mut server) = pair().await;
		let read = tokio::spawn(async move {
			let mut got = Vec::new();
			server.read_to_end(&mut got).await.unwrap();
			got
		});
		let (tx, mut rx) = mpsc::unbounded_channel();
		let (notify, _) = broadcast::channel(64);
		let mut i = info(local, data.len() as u64);
		i.kind = TransferKind::Upload;
		upload(client, i, 1000, Control::default(), notify, tx).await;
		assert!(matches!(rx.recv().await, Some((_, Outcome::Done))));
		assert_eq!(read.await.unwrap(), data[1000..]);
	}
}
