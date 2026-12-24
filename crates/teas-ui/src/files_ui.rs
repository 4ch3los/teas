//! The file browser of a channel and the transfer list.
//!
//! One folder of one channel is open at a time. Downloads go to the user's Downloads
//! folder under a free name; uploads into the open folder (or, dropped on the chat, into
//! the top of our own channel) under a free name, so nothing is overwritten.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use slint::{ModelRc, SharedString, VecModel};
use teas_client::files::{FileEntry, invalid_name, join};
use teas_client::{Action, ConnectionId, TransferId, TransferInfo, TransferKind, TransferState};

use crate::{Backend, FileItem, PromptInfo, TransferItem, Ui, UserAction};

/// The folder shown in the browser.
#[derive(Default)]
pub(crate) struct FilesView {
	connection: Option<ConnectionId>,
	channel: u64,
	path: String,
	entries: Vec<FileEntry>,
	/// The entry a rename or delete prompt is about.
	target: Option<FileEntry>,
}

/// Transfers of all tabs, and the models of the sheet.
pub(crate) struct Files {
	view: FilesView,
	/// Channel passwords that worked, for this run of the app.
	passwords: HashMap<(ConnectionId, u64), String>,
	transfers: BTreeMap<TransferId, TransferInfo>,
	files_model: Rc<VecModel<FileItem>>,
	transfers_model: Rc<VecModel<TransferItem>>,
}

impl Default for Files {
	fn default() -> Self {
		Self {
			view: FilesView::default(),
			passwords: HashMap::new(),
			transfers: BTreeMap::new(),
			files_model: Rc::new(VecModel::default()),
			transfers_model: Rc::new(VecModel::default()),
		}
	}
}

/// "1.2 MB".
pub(crate) fn size_text(bytes: u64) -> String {
	const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
	if bytes < 1000 {
		return format!("{bytes} B");
	}
	let mut value = bytes as f64 / 1000.0;
	let mut unit = 0;
	while value >= 1000.0 && unit < UNITS.len() - 1 {
		value /= 1000.0;
		unit += 1;
	}
	if value < 10.0 {
		format!("{value:.1} {}", UNITS[unit])
	} else {
		format!("{value:.0} {}", UNITS[unit])
	}
}

/// "12 Nov 2026, 14:03" in local time.
pub(crate) fn date_time(unix: i64) -> String {
	use time::{OffsetDateTime, UtcOffset};
	let Ok(t) = OffsetDateTime::from_unix_timestamp(unix) else { return String::new() };
	let t = t.to_offset(UtcOffset::current_local_offset().unwrap_or(UtcOffset::UTC));
	let month = t.month().to_string();
	format!("{} {} {}, {:02}:{:02}", t.day(), &month[..3], t.year(), t.hour(), t.minute())
}

/// `name`, or `name (2)`, `name (3)` … before the extension, whichever `taken` says is free.
pub(crate) fn free_name(name: &str, taken: impl Fn(&str) -> bool) -> String {
	if !taken(name) {
		return name.to_string();
	}
	let (stem, ext) = match name.rsplit_once('.') {
		Some((stem, ext)) if !stem.is_empty() => (stem, format!(".{ext}")),
		_ => (name, String::new()),
	};
	(2..)
		.map(|n| format!("{stem} ({n}){ext}"))
		.find(|candidate| !taken(candidate))
		.expect("some number is free")
}

/// Where downloads go: the user's Downloads folder, else the home folder's Documents
/// (iOS hands each app its own).
fn downloads_dir() -> PathBuf {
	directories::UserDirs::new()
		.and_then(|d| d.download_dir().map(Path::to_path_buf))
		.or_else(|| directories::BaseDirs::new().map(|d| d.home_dir().join("Documents")))
		.unwrap_or_else(std::env::temp_dir)
}

fn transfer_item(t: &TransferInfo) -> TransferItem {
	let progress = if t.size > 0 { t.done as f32 / t.size as f32 } else { 0.0 };
	let percent = (progress * 100.0).round() as i32;
	let of = |done: u64| format!("{} of {}", size_text(done), size_text(t.size));
	let detail = match &t.state {
		TransferState::Waiting => "Waiting for the server…".to_string(),
		TransferState::Running if t.bytes_per_second > 0 => {
			format!("{} · {}/s", of(t.done), size_text(t.bytes_per_second))
		}
		TransferState::Running => of(t.done),
		TransferState::Paused => format!("Paused at {percent} %"),
		TransferState::Done => match t.kind {
			TransferKind::Download => format!("{} · in {}", size_text(t.size), t.local.display()),
			TransferKind::Upload => format!("{} · uploaded", size_text(t.size)),
		},
		TransferState::Failed(e) => format!("Failed: {}", friendly_error(e)),
		TransferState::Cancelled => "Cancelled".to_string(),
	};
	TransferItem {
		id: t.id.0 as i32,
		name: t.name().into(),
		upload: t.kind == TransferKind::Upload,
		progress,
		detail: detail.into(),
		active: t.state.is_active(),
		can_pause: t.state == TransferState::Running,
		can_resume: t.state.can_resume(),
		done: t.state == TransferState::Done,
		failed: matches!(t.state, TransferState::Failed(_)),
	}
}

/// The server's error names, in words.
fn friendly_error(e: &str) -> String {
	match e {
		"FileNotFound" => "the file is not there any more".into(),
		"FileAlreadyExists" => "a file of that name exists".into(),
		"FileInvalidName" => "the server does not take that name".into(),
		"ChannelInvalidPassword" => "wrong channel password".into(),
		"FileTransferServerQuotaExceeded" | "FileTransferClientQuotaExceeded" => {
			"the server's transfer quota is used up".into()
		}
		e if e.contains("Permission") => "you do not have the permission on this server".into(),
		e => e.to_string(),
	}
}

impl Ui {
	fn files(&self) -> std::cell::RefMut<'_, Files> {
		self.files.borrow_mut()
	}

	pub(crate) fn init_files(&self) {
		let Some(w) = self.window() else { return };
		let files = self.files.borrow();
		w.set_files(ModelRc::from(files.files_model.clone()));
		w.set_transfers(ModelRc::from(files.transfers_model.clone()));
	}

	fn known_password(&self, connection: ConnectionId, channel: u64) -> Option<String> {
		self.files.borrow().passwords.get(&(connection, channel)).cloned()
	}

	/// Open the browser at the top of a channel's files.
	pub(crate) fn browse_files(&self, channel: u64) {
		let Some(w) = self.window() else { return };
		let connection = self.connection();
		let (name, locked) = {
			let state = self.state.borrow();
			let Some(c) = state.channels.get(&channel) else { return };
			(c.name.clone(), c.has_password)
		};
		{
			let mut f = self.files();
			f.view = FilesView {
				connection: Some(connection),
				channel,
				path: "/".into(),
				..Default::default()
			};
		}
		w.set_files_title(format!("Files in {name}").into());
		w.set_files_tab(0);
		w.set_files_error(SharedString::new());
		let needs = locked && self.known_password(connection, channel).is_none() && self.is_live();
		w.set_files_needs_password(needs);
		w.set_showing_files(true);
		if needs {
			self.show_folder(Vec::new(), false);
		} else {
			self.list_folder("/");
		}
	}

	fn list_folder(&self, path: &str) {
		let Some(w) = self.window() else { return };
		let (connection, channel) = {
			let mut f = self.files();
			f.view.path = path.to_string();
			(f.view.connection, f.view.channel)
		};
		let Some(connection) = connection else { return };
		let crumbs: Vec<SharedString> = std::iter::once("Files".into())
			.chain(path.split('/').filter(|s| !s.is_empty()).map(SharedString::from))
			.collect();
		w.set_files_crumbs(ModelRc::new(VecModel::from(crumbs)));
		w.set_files_error(SharedString::new());
		if self.is_live() {
			self.show_folder(Vec::new(), true);
			self.dispatch(Action::ListFiles {
				connection,
				channel,
				path: path.to_string(),
				password: self.known_password(connection, channel),
			});
		} else {
			self.show_folder(crate::fake::files(path), false);
		}
	}

	fn show_folder(&self, entries: Vec<FileEntry>, loading: bool) {
		let items: Vec<FileItem> = {
			let f = self.files.borrow();
			entries
				.iter()
				.map(|e| FileItem {
					name: e.name.as_str().into(),
					path: join(&f.view.path, &e.name).into(),
					is_dir: e.is_dir,
					size: if e.is_dir { SharedString::new() } else { size_text(e.size).into() },
					modified: if e.modified > 0 {
						date_time(e.modified).into()
					} else {
						SharedString::new()
					},
				})
				.collect()
		};
		{
			let mut f = self.files();
			f.files_model.set_vec(items);
			f.view.entries = entries;
		}
		if let Some(w) = self.window() {
			w.set_files_loading(loading);
		}
	}

	/// File lists, folder changes and transfers, whichever tab they belong to. Returns
	/// false for other notifications.
	pub(crate) fn on_files_notification(&self, n: &teas_client::Notification) -> bool {
		use teas_client::Notification as N;
		match n {
			N::FileList { connection, channel, path, files } => {
				let shown = {
					let f = self.files.borrow();
					f.view.connection == Some(*connection)
						&& f.view.channel == *channel
						&& f.view.path == *path
				};
				if !shown {
					return true;
				}
				match files {
					Ok(files) => self.show_folder(files.clone(), false),
					Err(e) => {
						self.show_folder(Vec::new(), false);
						if let Some(w) = self.window() {
							if e.contains("InvalidPassword") {
								self.files().passwords.remove(&(*connection, *channel));
								w.set_files_needs_password(true);
								w.set_files_error("Wrong password. Try again.".into());
							} else {
								w.set_files_error(
									format!("Cannot list the files: {}.", friendly_error(e)).into(),
								);
							}
						}
					}
				}
				true
			}
			N::FilesChanged { connection, channel, path } => {
				let shown = {
					let f = self.files.borrow();
					f.view.connection == Some(*connection)
						&& f.view.channel == *channel
						&& f.view.path == *path
				};
				if shown && self.window().is_some_and(|w| w.get_showing_files()) {
					self.list_folder(path);
				}
				true
			}
			N::Transfer(info) => {
				let finished_download = info.kind == TransferKind::Download
					&& info.state == TransferState::Done
					&& self
						.files
						.borrow()
						.transfers
						.get(&info.id)
						.is_some_and(|t| t.state != TransferState::Done);
				let ended = self
					.files
					.borrow()
					.transfers
					.get(&info.id)
					.is_some_and(|t| t.state != info.state)
					|| !self.files.borrow().transfers.contains_key(&info.id);
				if ended {
					match info.state {
						TransferState::Done => self.local_sound("OTHER_FILETRANSFER_COMPLETE"),
						TransferState::Failed(_) => self.local_sound("OTHER_FILETRANSFER_FAILED"),
						_ => {}
					}
				}
				self.files().transfers.insert(info.id, info.clone());
				self.refresh_transfers();
				if finished_download {
					self.notify(
						crate::settings_ui::Notify::Transfer,
						"Download finished".into(),
						format!(
							"{} is in {}",
							info.name(),
							info.local.parent().unwrap_or(Path::new("")).display()
						),
					);
				}
				true
			}
			_ => false,
		}
	}

	fn refresh_transfers(&self) {
		let (items, finished, summary) = {
			let f = self.files.borrow();
			// Newest first.
			let items: Vec<TransferItem> = f.transfers.values().rev().map(transfer_item).collect();
			let finished =
				f.transfers.values().any(|t| !t.state.is_active() && !t.state.can_resume());
			let active: Vec<&TransferInfo> =
				f.transfers.values().filter(|t| t.state.is_active()).collect();
			let summary = if active.is_empty() {
				String::new()
			} else {
				let (done, size) =
					active.iter().fold((0u64, 0u64), |(d, s), t| (d + t.done, s + t.size));
				let percent = (done * 100).checked_div(size).unwrap_or(0);
				match active.len() {
					1 => format!("{} · {percent} %", active[0].name()),
					n => format!("{n} transfers · {percent} %"),
				}
			};
			(items, finished, summary)
		};
		self.files().transfers_model.set_vec(items);
		if let Some(w) = self.window() {
			w.set_transfers_finished(finished);
			w.set_transfers_summary(summary.into());
		}
	}

	pub(crate) fn connect_files_callbacks(self: &Rc<Self>, w: &crate::AppWindow) {
		let ui = Rc::downgrade(self);
		macro_rules! cb {
			(|$ui:ident $(, $arg:ident)*| $body:expr) => {{
				let weak = ui.clone();
				move |$($arg),*| {
					if let Some($ui) = weak.upgrade() {
						$body
					}
				}
			}};
		}
		w.on_files_open(cb!(|ui, item| {
			if item.is_dir {
				ui.list_folder(&item.path);
			} else {
				ui.download(&item);
			}
		}));
		w.on_files_crumb(cb!(|ui, index| {
			let path = ui.files.borrow().view.path.clone();
			let parts: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
			let keep = (index.max(0) as usize).min(parts.len());
			ui.list_folder(&format!("/{}", parts[..keep].join("/")));
		}));
		w.on_files_refresh(cb!(|ui| {
			let path = ui.files.borrow().view.path.clone();
			ui.list_folder(&path);
		}));
		w.on_files_upload(cb!(|ui| ui.pick_uploads()));
		w.on_files_download(cb!(|ui, item| ui.download(&item)));
		w.on_files_rename(cb!(|ui, item| ui.file_prompt(UserAction::RenameFile, &item)));
		w.on_files_delete(cb!(|ui, item| ui.file_prompt(UserAction::DeleteFile, &item)));
		w.on_files_password(cb!(|ui, password| {
			let (connection, channel) = {
				let f = ui.files.borrow();
				(f.view.connection, f.view.channel)
			};
			let Some(connection) = connection else { return };
			ui.files().passwords.insert((connection, channel), password.to_string());
			if let Some(w) = ui.window() {
				w.set_files_needs_password(false);
			}
			ui.list_folder("/");
		}));
		w.on_files_dropped_here(cb!(|ui, data| {
			if let Ok(paths) = data.file_paths() {
				for path in paths {
					ui.upload_into_view(path);
				}
			}
		}));
		w.on_files_closed(cb!(|ui| ui.files().view.target = None));
		w.on_transfer_pause(cb!(|ui, id| ui
			.transfer_action(id, |connection, id| { Action::PauseTransfer { connection, id } })));
		w.on_transfer_resume(cb!(|ui, id| ui
			.transfer_action(id, |connection, id| { Action::ResumeTransfer { connection, id } })));
		w.on_transfer_cancel(cb!(|ui, id| ui
			.transfer_action(id, |connection, id| { Action::CancelTransfer { connection, id } })));
		w.on_transfers_clear(cb!(|ui| {
			ui.files().transfers.retain(|_, t| t.state.is_active() || t.state.can_resume());
			ui.refresh_transfers();
		}));
	}

	/// Demo and pictures: a few transfers in every state, and the list on screen.
	pub(crate) fn demo_transfers(&self) {
		let t = |id: u64, kind, name: &str, size: u64, done: u64, state, speed| TransferInfo {
			id: TransferId(id),
			connection: self.connection(),
			kind,
			channel: 1,
			remote: format!("/{name}"),
			local: downloads_dir().join(name),
			size,
			done,
			state,
			bytes_per_second: speed,
		};
		let list = [
			t(
				1,
				TransferKind::Download,
				"map-pack-v3.zip",
				48_211_968,
				17_301_504,
				TransferState::Running,
				6_400_000,
			),
			t(
				2,
				TransferKind::Upload,
				"raid-night.png",
				1_258_291,
				412_000,
				TransferState::Paused,
				0,
			),
			t(
				3,
				TransferKind::Download,
				"old-setup.exe",
				9_000_000,
				2_500_000,
				TransferState::Failed("FileNotFound".into()),
				0,
			),
			t(
				4,
				TransferKind::Download,
				"clan-rules.pdf",
				184_320,
				184_320,
				TransferState::Done,
				0,
			),
		];
		for info in list {
			self.files().transfers.insert(info.id, info);
		}
		self.refresh_transfers();
		if let Some(w) = self.window() {
			w.set_files_tab(1);
		}
	}

	fn transfer_action(&self, id: i32, make: impl FnOnce(ConnectionId, TransferId) -> Action) {
		let id = TransferId(id as u64);
		let connection = self.files.borrow().transfers.get(&id).map(|t| t.connection);
		if let Some(connection) = connection {
			self.dispatch(make(connection, id));
		}
	}

	fn new_transfer_id(&self) -> Option<TransferId> {
		match &*self.backend.borrow() {
			Backend::Live { client, .. } => Some(client.new_transfer_id()),
			Backend::Demo { .. } => None,
		}
	}

	fn download(&self, item: &FileItem) {
		let Some(id) = self.new_transfer_id() else { return };
		let (connection, channel, size) = {
			let f = self.files.borrow();
			let size =
				f.view.entries.iter().find(|e| e.name == item.name.as_str()).map_or(0, |e| e.size);
			(f.view.connection, f.view.channel, size)
		};
		let Some(connection) = connection else { return };
		let dir = downloads_dir();
		let _ = std::fs::create_dir_all(&dir);
		let name = free_name(&item.name, |n| {
			dir.join(n).exists()
				|| part_path(&dir.join(n)).exists()
				|| self.downloading_to(&dir.join(n))
		});
		self.dispatch(Action::Download {
			connection,
			id,
			channel,
			path: item.path.to_string(),
			password: self.known_password(connection, channel),
			to: dir.join(name),
			size,
		});
	}

	/// Another download in this run already writes there.
	fn downloading_to(&self, path: &Path) -> bool {
		self.files.borrow().transfers.values().any(|t| {
			t.kind == TransferKind::Download
				&& t.local == path
				&& t.state != TransferState::Cancelled
		})
	}

	/// Upload into the folder shown in the browser.
	pub(crate) fn upload_into_view(&self, local: &Path) {
		let (connection, channel, dir, taken) = {
			let f = self.files.borrow();
			let taken: Vec<String> = f.view.entries.iter().map(|e| e.name.clone()).collect();
			(f.view.connection, f.view.channel, f.view.path.clone(), taken)
		};
		let Some(connection) = connection else { return };
		self.upload(connection, channel, &dir, local, &taken);
	}

	/// Files dropped on the chat: into the top of our own channel.
	pub(crate) fn upload_to_own_channel(&self, paths: Vec<PathBuf>) {
		let channel = self.state.borrow().own_channel();
		let (Some(channel), true) = (channel, self.is_live()) else {
			self.push_local("Teas", "[i]Uploading needs a server connection.[/i]".into());
			return;
		};
		let connection = self.connection();
		for path in paths {
			self.upload(connection, channel, "/", &path, &[]);
		}
		self.push_local(
			"Teas",
			"[i]Uploading to this channel's files; see Transfers in the status bar.[/i]".into(),
		);
	}

	fn upload(
		&self,
		connection: ConnectionId,
		channel: u64,
		dir: &str,
		local: &Path,
		taken: &[String],
	) {
		if local.is_dir() {
			self.push_local(
				"Teas",
				crate::bbcode::escape(&format!(
					"Folders cannot be uploaded yet: {}",
					local.display()
				)),
			);
			return;
		}
		let Some(id) = self.new_transfer_id() else { return };
		let name = local.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
		let name = free_name(&name, |n| taken.iter().any(|t| t == n));
		self.dispatch(Action::Upload {
			connection,
			id,
			channel,
			path: join(dir, &name),
			password: self.known_password(connection, channel),
			from: local.to_path_buf(),
			overwrite: false,
		});
		if let Some(w) = self.window() {
			w.set_transfers_summary(format!("{name} · 0 %").into());
		}
	}

	#[cfg(all(
		feature = "desktop",
		any(target_os = "macos", target_os = "windows", target_os = "linux")
	))]
	fn pick_uploads(&self) {
		let Some(paths) = rfd::FileDialog::new().set_title("Upload files").pick_files() else {
			return;
		};
		for path in paths {
			self.upload_into_view(&path);
		}
	}

	#[cfg(not(all(
		feature = "desktop",
		any(target_os = "macos", target_os = "windows", target_os = "linux")
	)))]
	fn pick_uploads(&self) {}

	/// Ask for a new folder's name, a new name, or whether to delete.
	pub(crate) fn file_prompt(&self, action: UserAction, item: &FileItem) {
		let Some(w) = self.window() else { return };
		let entry =
			self.files.borrow().view.entries.iter().find(|e| e.name == item.name.as_str()).cloned();
		self.files().view.target = entry;
		let name = item.name.to_string();
		let prompt = match action {
			UserAction::RenameFile => PromptInfo {
				action,
				title: format!("Rename {name}").into(),
				field_label: "New name".into(),
				text: name.into(),
				confirm: "Rename".into(),
				..Default::default()
			},
			UserAction::DeleteFile => PromptInfo {
				action,
				title: format!("Delete {name}?").into(),
				message: if item.is_dir {
					"The folder and everything in it are deleted for everyone. This cannot be undone."
				} else {
					"It is deleted for everyone. This cannot be undone."
				}
				.into(),
				no_field: true,
				confirm: "Delete".into(),
				danger: true,
				..Default::default()
			},
			_ => PromptInfo {
				action: UserAction::NewFolder,
				title: "New folder".into(),
				field_label: "Name".into(),
				placeholder: "Like Screenshots".into(),
				confirm: "Create".into(),
				..Default::default()
			},
		};
		w.set_prompt(prompt);
		w.set_prompting(true);
	}

	pub(crate) fn file_prompt_confirmed(&self, action: UserAction, text: &str) {
		let text = text.trim();
		let (connection, channel, dir, target) = {
			let f = self.files.borrow();
			(f.view.connection, f.view.channel, f.view.path.clone(), f.view.target.clone())
		};
		let Some(connection) = connection else { return };
		if action != UserAction::DeleteFile
			&& let Some(problem) = invalid_name(text)
		{
			if let Some(w) = self.window() {
				w.set_files_error(problem.into());
			}
			return;
		}
		let password = self.known_password(connection, channel);
		let action = match action {
			UserAction::NewFolder => {
				Action::CreateFolder { connection, channel, path: join(&dir, text), password }
			}
			UserAction::RenameFile => {
				let Some(t) = target.filter(|t| t.name != text) else { return };
				Action::RenameFile {
					connection,
					channel,
					from: join(&dir, &t.name),
					to: join(&dir, text),
					password,
				}
			}
			UserAction::DeleteFile => {
				let Some(t) = target else { return };
				Action::DeleteFile { connection, channel, path: join(&dir, &t.name), password }
			}
			_ => return,
		};
		if self.is_live() {
			self.dispatch(action);
		}
	}
}

/// Where the client writes a download until it is done.
fn part_path(local: &Path) -> PathBuf {
	let mut name = local.file_name().unwrap_or_default().to_os_string();
	name.push(".part");
	local.with_file_name(name)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn sizes() {
		assert_eq!(size_text(999), "999 B");
		assert_eq!(size_text(1_500), "1.5 KB");
		assert_eq!(size_text(3_145_728), "3.1 MB");
		assert_eq!(size_text(250_000_000), "250 MB");
	}

	#[test]
	fn free_names() {
		let taken = ["a.txt", "a (2).txt", "notes"];
		let is_taken = |n: &str| taken.contains(&n);
		assert_eq!(free_name("b.txt", is_taken), "b.txt");
		assert_eq!(free_name("a.txt", is_taken), "a (3).txt");
		assert_eq!(free_name("notes", is_taken), "notes (2)");
		assert_eq!(free_name(".hidden", |n| n == ".hidden"), ".hidden (2)");
	}

	#[test]
	fn transfer_rows() {
		let mut t = TransferInfo {
			id: TransferId(3),
			connection: ConnectionId(1),
			kind: TransferKind::Download,
			channel: 1,
			remote: "/docs/a.bin".into(),
			local: "/tmp/a.bin".into(),
			size: 4_000_000,
			done: 1_000_000,
			state: TransferState::Running,
			bytes_per_second: 2_000_000,
		};
		let item = transfer_item(&t);
		assert_eq!(item.name.as_str(), "a.bin");
		assert_eq!(item.detail.as_str(), "1.0 MB of 4.0 MB · 2.0 MB/s");
		assert!(item.can_pause && item.active && !item.can_resume);
		t.state = TransferState::Failed("FileNotFound".into());
		let item = transfer_item(&t);
		assert_eq!(item.detail.as_str(), "Failed: the file is not there any more");
		assert!(item.can_resume && item.failed && !item.active);
	}
}
