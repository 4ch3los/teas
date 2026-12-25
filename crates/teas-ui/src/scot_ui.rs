//! Image sharing through a scot server (<https://gitlab.com/4ch3los/scot>).
//!
//! When a scot server URL and API token are configured in Settings → General, dropping
//! images onto the chat uploads them to scot in the background and sends the resulting link
//! to the active chat. Other dropped files keep uploading to the channel's TeamSpeak files.
//! Images and videos pasted into the message field (or picked via `+` on iOS) are shared
//! the same way.
//!
//! The token comes from signing in with the browser, or is pasted.

use std::io::Cursor;
use std::path::PathBuf;

use slint::{DataTransfer, SharedString};
use teas_client::scot::{self, DeviceLogin, ScotError, UploadOptions};
use teas_client::{Action, MessageTarget};

use crate::{AppWindow, Backend, Ui, bbcode, open_url, with_ui};

/// A temporary file that removes itself from disk when dropped.
#[cfg_attr(not(target_os = "ios"), allow(dead_code))]
pub(crate) struct TempMediaFile(PathBuf);

#[cfg_attr(not(target_os = "ios"), allow(dead_code))]
impl TempMediaFile {
	pub(crate) fn new(path: PathBuf) -> Self {
		Self(path)
	}

	fn path(&self) -> &std::path::Path {
		&self.0
	}
}

impl Drop for TempMediaFile {
	fn drop(&mut self) {
		let _ = std::fs::remove_file(&self.0);
	}
}

/// Media picked or pasted on iOS, ready to upload to scot.
#[cfg_attr(not(target_os = "ios"), allow(dead_code))]
pub(crate) enum PickedMedia {
	TempFile { name: String, file: TempMediaFile },
	Bytes { name: String, data: Vec<u8> },
}

/// Replace a filename's extension with `.jpg` (used when transcoding HEIC/TIFF photos).
#[cfg_attr(not(target_os = "ios"), allow(dead_code))]
pub(crate) fn jpg_filename(name: &str) -> String {
	let trimmed = name.trim();
	if trimmed.is_empty() {
		return "image.jpg".into();
	}
	match trimmed.rsplit_once('.') {
		Some((stem, _)) if !stem.is_empty() => format!("{stem}.jpg"),
		_ => format!("{trimmed}.jpg"),
	}
}

/// UI state for the scot integration.
#[derive(Default)]
pub(crate) struct ScotView {
	pub has_token: bool,
	pub busy: bool,
	pub status: String,
	pub failed: bool,
	/// The browser sign-in in progress; `busy` is set meanwhile.
	sign_in: Option<SignIn>,
	next_sign_in_id: u64,
	next_upload_id: u64,
	/// In-flight uploads: `(id, display_name)`.
	active_uploads: Vec<(u64, String)>,
	/// Paths accumulated from consecutive `winit::event::WindowEvent::DroppedFile` events
	/// in a single OS drop before flushing on the event loop.
	#[cfg(all(
		feature = "desktop",
		any(target_os = "macos", target_os = "windows", target_os = "linux")
	))]
	pending_drop: Vec<PathBuf>,
}

/// A sign-in waiting for the user to approve it in the browser.
struct SignIn {
	id: u64,
	/// Set once the server has answered.
	login: Option<DeviceLogin>,
	task: tokio::task::AbortHandle,
}

/// How this device appears on scot's approval page and in its list of API tokens.
fn device_name() -> String {
	#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
	let host = gethostname::gethostname().to_string_lossy().into_owned();
	// Without the domain a router may have added, like `.fritz.box`.
	#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
	let device = host.split('.').next().unwrap_or_default().to_owned();
	#[cfg(target_os = "ios")]
	let device = crate::ios::device_model();
	#[cfg(not(any(
		target_os = "macos",
		target_os = "windows",
		target_os = "linux",
		target_os = "ios"
	)))]
	let device = String::new();
	if device.is_empty() { "Teas".into() } else { format!("Teas on {device}") }
}

enum ScotSource {
	File {
		id: u64,
		name: String,
		path: PathBuf,
	},
	#[cfg_attr(not(target_os = "ios"), allow(dead_code))]
	TempFile {
		id: u64,
		name: String,
		file: TempMediaFile,
	},
	Bytes {
		id: u64,
		name: String,
		data: Vec<u8>,
	},
	/// A picture from the clipboard, encoded as PNG off the UI thread.
	#[cfg_attr(
		not(all(
			feature = "desktop",
			any(target_os = "macos", target_os = "windows", target_os = "linux")
		)),
		allow(dead_code)
	)]
	Pixels {
		id: u64,
		name: String,
		width: u32,
		height: u32,
		rgba: Vec<u8>,
	},
}

impl ScotSource {
	fn id(&self) -> u64 {
		match self {
			ScotSource::File { id, .. }
			| ScotSource::TempFile { id, .. }
			| ScotSource::Bytes { id, .. }
			| ScotSource::Pixels { id, .. } => *id,
		}
	}

	fn name(&self) -> &str {
		match self {
			ScotSource::File { name, .. }
			| ScotSource::TempFile { name, .. }
			| ScotSource::Bytes { name, .. }
			| ScotSource::Pixels { name, .. } => name,
		}
	}
}

impl Ui {
	pub(crate) fn connect_scot_callbacks(&self, w: &AppWindow) {
		w.set_scot_can_pick(cfg!(target_os = "ios"));
		w.on_scot_save_token(|token| {
			with_ui(|ui| ui.scot_save_token(token.to_string()));
		});
		w.on_scot_clear_token(|| {
			with_ui(|ui| ui.scot_clear_token());
		});
		w.on_scot_test(|pending| {
			with_ui(|ui| ui.scot_test(pending.to_string()));
		});
		w.on_scot_sign_in(|| {
			with_ui(|ui| ui.scot_sign_in());
		});
		w.on_scot_sign_in_open(|| {
			with_ui(|ui| ui.scot_sign_in_open());
		});
		w.on_scot_sign_in_cancel(|| {
			with_ui(|ui| {
				ui.scot_sign_in_cancel();
				ui.refresh_scot();
			});
		});
		w.on_scot_pick_media(|| {
			with_ui(|ui| ui.scot_pick_media());
		});
	}

	/// Live mode start-up: check in the background whether an API token is in the keychain.
	pub(crate) fn init_scot(&self) {
		self.refresh_scot();
		self.store_in_background(
			|s| s.scot_token().map(|t| t.is_some()),
			|ui, result| {
				match result {
					Ok(has) => ui.scot.borrow_mut().has_token = has,
					Err(e) => tracing::warn!(%e, "cannot read the scot API token"),
				}
				ui.refresh_scot();
			},
		);
	}

	/// Whether scot image sharing is ready to use (valid server URL + saved token).
	pub(crate) fn scot_enabled(&self) -> bool {
		self.scot.borrow().has_token
			&& scot::server_base(&self.settings.borrow().scot.server).is_some()
	}

	/// Clear stale connection test output when the server address changes, and stop a sign-in
	/// at the old address: its token must not go to the new one.
	pub(crate) fn scot_server_changed(&self) {
		self.scot_sign_in_cancel();
		{
			let mut v = self.scot.borrow_mut();
			if !v.busy {
				v.status.clear();
				v.failed = false;
			}
		}
		self.refresh_scot();
	}

	/// Push the current scot state to the window.
	pub(crate) fn refresh_scot(&self) {
		let Some(w) = self.window() else { return };
		let enabled = self.scot_enabled();
		let v = self.scot.borrow();
		let uploading = match v.active_uploads.as_slice() {
			[] => String::new(),
			[(_, name)] => format!("Uploading {name} to scot…"),
			many => format!("Uploading {} files to scot…", many.len()),
		};
		w.set_scot_has_token(v.has_token);
		w.set_scot_busy(v.busy);
		w.set_scot_status(v.status.as_str().into());
		w.set_scot_failed(v.failed);
		w.set_scot_enabled(enabled);
		w.set_scot_uploading(SharedString::from(uploading));
		let login = v.sign_in.as_ref().and_then(|s| s.login.as_ref());
		w.set_scot_sign_in_code(login.map(|l| l.user_code.as_str().into()).unwrap_or_default());
		w.set_scot_sign_in_page(
			login.map(|l| l.verification_uri.as_str().into()).unwrap_or_default(),
		);
	}

	fn scot_runtime(&self) -> Option<tokio::runtime::Handle> {
		match &*self.backend.borrow() {
			Backend::Live { _runtime, .. } => Some(_runtime.handle().clone()),
			Backend::Demo { .. } => None,
		}
	}

	/// Get an API token by having the user approve Teas in the browser.
	fn scot_sign_in(&self) {
		if self.scot.borrow().busy {
			return;
		}
		let server = self.settings.borrow().scot.server.clone();
		if scot::server_base(&server).is_none() {
			let mut v = self.scot.borrow_mut();
			v.failed = true;
			v.status = "Enter a valid scot server address.".into();
			drop(v);
			self.refresh_scot();
			return;
		}
		let Some(runtime) = self.scot_runtime() else { return };
		{
			let mut v = self.scot.borrow_mut();
			let id = v.next_sign_in_id;
			v.next_sign_in_id += 1;
			let task = runtime.spawn(async move {
				let result = async {
					let login = scot::start_device_login(&server, &device_name()).await?;
					let shown = login.clone();
					let _ = slint::invoke_from_event_loop(move || {
						with_ui(|ui| ui.scot_sign_in_started(id, shown));
					});
					scot::wait_for_device_token(&server, &login).await
				}
				.await;
				let _ = slint::invoke_from_event_loop(move || {
					with_ui(|ui| ui.scot_sign_in_done(id, result));
				});
			});
			v.sign_in = Some(SignIn { id, login: None, task: task.abort_handle() });
			v.busy = true;
			v.failed = false;
			v.status = "Contacting the server…".into();
		}
		self.refresh_scot();
	}

	/// The server handed out a code: show it and open the approval page.
	fn scot_sign_in_started(&self, id: u64, login: DeviceLogin) {
		{
			let mut v = self.scot.borrow_mut();
			let Some(sign_in) = v.sign_in.as_mut().filter(|s| s.id == id) else { return };
			sign_in.login = Some(login);
			v.status = "Waiting for you to approve Teas in the browser…".into();
		}
		self.refresh_scot();
		self.scot_sign_in_open();
	}

	/// Open the approval page of the sign-in in progress.
	fn scot_sign_in_open(&self) {
		let url = self
			.scot
			.borrow()
			.sign_in
			.as_ref()
			.and_then(|s| Some(s.login.as_ref()?.verification_uri_complete.clone()));
		if let Some(url) = url {
			open_url(&url);
		}
	}

	fn scot_sign_in_done(&self, id: u64, result: Result<String, ScotError>) {
		{
			let mut v = self.scot.borrow_mut();
			// Cancelled, or replaced by a newer one, while this was on its way.
			if v.sign_in.as_ref().is_none_or(|s| s.id != id) {
				return;
			}
			v.sign_in = None;
			v.busy = false;
			v.status.clear();
			if let Err(e) = &result {
				v.failed = true;
				v.status = format!("Could not sign in: {e}");
			}
		}
		self.refresh_scot();
		if let Ok(token) = result {
			self.scot_save_token(token);
		}
	}

	/// Stop waiting for the browser, if a sign-in is in progress.
	fn scot_sign_in_cancel(&self) {
		let mut v = self.scot.borrow_mut();
		if let Some(sign_in) = v.sign_in.take() {
			sign_in.task.abort();
			v.busy = false;
			v.failed = false;
			v.status.clear();
		}
	}

	fn scot_save_token(&self, token: String) {
		let token = token.trim().to_string();
		if token.is_empty() || self.scot.borrow().busy {
			return;
		}
		{
			let mut v = self.scot.borrow_mut();
			v.busy = true;
			v.failed = false;
			v.status = "Saving token…".into();
		}
		self.refresh_scot();
		self.store_in_background(
			move |s| s.set_scot_token(&token),
			|ui, result| match result {
				Ok(()) => {
					let has_server = scot::server_base(&ui.settings.borrow().scot.server).is_some();
					{
						let mut v = ui.scot.borrow_mut();
						v.has_token = true;
						v.busy = false;
						v.failed = false;
						v.status = if has_server {
							String::new()
						} else {
							"Token saved. Enter a scot server address above.".into()
						};
					}
					ui.refresh_scot();
					if has_server {
						ui.scot_test(String::new());
					}
				}
				Err(e) => {
					tracing::warn!(%e, "cannot save the scot API token");
					let mut v = ui.scot.borrow_mut();
					v.busy = false;
					v.failed = true;
					v.status = format!("Could not save the token: {e}");
					drop(v);
					ui.refresh_scot();
				}
			},
		);
	}

	fn scot_clear_token(&self) {
		if self.scot.borrow().busy {
			return;
		}
		{
			let mut v = self.scot.borrow_mut();
			v.busy = true;
			v.failed = false;
			v.status = "Removing token…".into();
		}
		self.refresh_scot();
		self.store_in_background(
			|s| s.clear_scot_token(),
			|ui, result| {
				let mut v = ui.scot.borrow_mut();
				v.busy = false;
				match result {
					Ok(()) => {
						v.has_token = false;
						v.failed = false;
						v.status = "Token removed.".into();
					}
					Err(e) => {
						tracing::warn!(%e, "cannot remove the scot API token");
						v.failed = true;
						v.status = format!("Could not remove the token: {e}");
					}
				}
				drop(v);
				ui.refresh_scot();
			},
		);
	}

	fn scot_test(&self, pending_token: String) {
		if self.scot.borrow().busy {
			return;
		}
		let server = self.settings.borrow().scot.server.clone();
		if scot::server_base(&server).is_none() {
			let mut v = self.scot.borrow_mut();
			v.failed = true;
			v.status = "Enter a valid scot server address.".into();
			drop(v);
			self.refresh_scot();
			return;
		}
		let Some(runtime) = self.scot_runtime() else { return };
		{
			let mut v = self.scot.borrow_mut();
			v.busy = true;
			v.failed = false;
			v.status = "Checking connection…".into();
		}
		self.refresh_scot();
		let pending = pending_token.trim().to_string();
		self.store_in_background(
			move |s| {
				if !pending.is_empty() { Ok(Some(pending)) } else { s.scot_token() }
			},
			move |ui, token_result| match token_result {
				Ok(Some(token)) => {
					runtime.spawn(async move {
						let res = scot::test_connection(&server, &token).await;
						let _ = slint::invoke_from_event_loop(move || {
							with_ui(|ui| {
								let mut v = ui.scot.borrow_mut();
								v.busy = false;
								match res {
									Ok(user) => {
										v.failed = false;
										v.status = if user.username.is_empty() {
											"Connected to scot.".into()
										} else {
											format!("Connected as {}.", user.username)
										};
									}
									Err(e) => {
										v.failed = true;
										v.status = format!("Connection failed: {e}");
									}
								}
								drop(v);
								ui.refresh_scot();
							});
						});
					});
				}
				Ok(None) => {
					let mut v = ui.scot.borrow_mut();
					v.busy = false;
					v.has_token = false;
					v.failed = true;
					v.status = "No API token saved.".into();
					drop(v);
					ui.refresh_scot();
				}
				Err(e) => {
					let mut v = ui.scot.borrow_mut();
					v.busy = false;
					v.failed = true;
					v.status = format!("Could not read the token: {e}");
					drop(v);
					ui.refresh_scot();
				}
			},
		);
	}

	/// Toggle the drop highlight when the OS drags files over or away from the window.
	#[cfg(all(
		feature = "desktop",
		any(target_os = "macos", target_os = "windows", target_os = "linux")
	))]
	pub(crate) fn set_file_drag_hover(&self, hovering: bool) {
		if let Some(w) = self.window() {
			w.set_file_drag_hover(hovering);
		}
	}

	/// Collect one `WindowEvent::DroppedFile` path and schedule a flush once all files from
	/// the drop gesture have arrived.
	#[cfg(all(
		feature = "desktop",
		any(target_os = "macos", target_os = "windows", target_os = "linux")
	))]
	pub(crate) fn queue_os_file_drop(&self, path: PathBuf) {
		let schedule = {
			let mut v = self.scot.borrow_mut();
			let first = v.pending_drop.is_empty();
			v.pending_drop.push(path);
			first
		};
		if schedule {
			let _ = slint::invoke_from_event_loop(|| {
				with_ui(|ui| {
					ui.set_file_drag_hover(false);
					let paths = std::mem::take(&mut ui.scot.borrow_mut().pending_drop);
					ui.handle_os_file_drop(paths);
				});
			});
		}
	}

	/// Route files dropped from the OS to the open Files sheet or the active chat.
	#[cfg(all(
		feature = "desktop",
		any(target_os = "macos", target_os = "windows", target_os = "linux")
	))]
	pub(crate) fn handle_os_file_drop(&self, paths: Vec<PathBuf>) {
		if paths.is_empty() {
			return;
		}
		let Some(w) = self.window() else { return };
		if w.get_files_accepts_file_drop() {
			for path in paths {
				self.upload_into_view(&path);
			}
			return;
		}
		if w.get_chat_accepts_file_drop() {
			self.handle_chat_dropped_paths(paths);
		}
	}

	/// Files or an image dropped onto the chat: images upload to scot (when configured) and
	/// share their link in the active chat; everything else uploads to the channel's files.
	pub(crate) fn handle_chat_drop(&self, data: DataTransfer) {
		let paths: Vec<PathBuf> =
			data.file_paths().map(|paths| paths.map(Into::into).collect()).unwrap_or_default();

		if paths.is_empty() {
			if let Ok(image) = data.image() {
				if !self.scot_enabled() {
					self.push_local(
						"Teas",
						"Configure a scot server and API token in Settings to share dropped images, or drop a file to upload to this channel.".into(),
					);
					return;
				}
				match encode_slint_image_png(&image) {
					Ok(png) => {
						let id = self.next_scot_upload_id();
						self.upload_images_to_scot(vec![ScotSource::Bytes {
							id,
							name: "image.png".into(),
							data: png,
						}]);
					}
					Err(why) => {
						self.push_local(
							"Teas",
							format!("[color=#d63939]{}[/color]", bbcode::escape(&why)),
						);
					}
				}
				return;
			}
			self.push_local("Teas", "Dropped something that is not a file.".into());
			return;
		}

		self.handle_chat_dropped_paths(paths);
	}

	/// Upload dropped image files to scot (when configured) and other files to the channel.
	pub(crate) fn handle_chat_dropped_paths(&self, paths: Vec<PathBuf>) {
		if paths.is_empty() {
			return;
		}

		if !self.scot_enabled() {
			self.upload_to_own_channel(paths);
			return;
		}

		let mut images = Vec::new();
		let mut other = Vec::new();
		for path in paths {
			if scot::is_image_file(&path) {
				images.push(self.scot_file(path));
			} else {
				other.push(path);
			}
		}

		if !images.is_empty() {
			self.upload_images_to_scot(images);
		}
		if !other.is_empty() {
			self.upload_to_own_channel(other);
		}
	}

	/// Share the picture, or the image and video files, on the clipboard. `false` if there
	/// are none; the text is pasted then.
	#[cfg(all(
		feature = "desktop",
		any(target_os = "macos", target_os = "windows", target_os = "linux")
	))]
	pub(crate) fn paste_media(&self) -> bool {
		let Some(media) = clipboard_media() else { return false };
		if !self.scot_enabled() {
			self.push_local(
				"Teas",
				"Configure a scot server and API token in Settings to share pasted images and videos.".into(),
			);
			return true;
		}
		match media {
			ClipboardMedia::Files { media, other } => {
				self.upload_images_to_scot(media.into_iter().map(|p| self.scot_file(p)).collect());
				if !other.is_empty() {
					self.upload_to_own_channel(other);
				}
			}
			ClipboardMedia::Picture { width, height, rgba } => {
				let id = self.next_scot_upload_id();
				let name = "image.png".into();
				let picture = ScotSource::Pixels { id, name, width, height, rgba };
				self.upload_images_to_scot(vec![picture]);
			}
		}
		true
	}

	/// Share a picture on the iOS pasteboard (`false` if there is none; text is pasted then).
	#[cfg(target_os = "ios")]
	pub(crate) fn paste_media(&self) -> bool {
		let Some((name, data)) = crate::ios::clipboard_image() else { return false };
		if !self.scot_enabled() {
			self.push_local(
				"Teas",
				"Configure a scot server and API token in Settings to share pasted images.".into(),
			);
			return true;
		}
		self.upload_picked_media(vec![PickedMedia::Bytes { name, data }]);
		true
	}

	/// Other non-desktop platforms paste text only.
	#[cfg(not(any(
		target_os = "ios",
		all(
			feature = "desktop",
			any(target_os = "macos", target_os = "windows", target_os = "linux")
		)
	)))]
	pub(crate) fn paste_media(&self) -> bool {
		false
	}

	/// Open the native media picker sheet on iOS to share photos, videos or files via scot.
	#[cfg(target_os = "ios")]
	fn scot_pick_media(&self) {
		if !self.scot_enabled() {
			return;
		}
		if let Err(why) = self.message_target() {
			self.push_local("Teas", why);
			return;
		}
		if let Some(w) = self.window() {
			crate::ios::present_scot_media_picker(&w);
		}
	}

	#[cfg(not(target_os = "ios"))]
	fn scot_pick_media(&self) {}

	/// Upload media selected from the iOS picker or pasteboard to scot.
	#[cfg_attr(not(target_os = "ios"), allow(dead_code))]
	pub(crate) fn upload_picked_media(&self, items: Vec<PickedMedia>) {
		if items.is_empty() {
			return;
		}
		if !self.scot_enabled() {
			return;
		}
		let sources = items
			.into_iter()
			.map(|item| match item {
				PickedMedia::TempFile { name, file } => {
					ScotSource::TempFile { id: self.next_scot_upload_id(), name, file }
				}
				PickedMedia::Bytes { name, data } => {
					ScotSource::Bytes { id: self.next_scot_upload_id(), name, data }
				}
			})
			.collect();
		self.upload_images_to_scot(sources);
	}

	/// Show an error from the iOS media picker in the current chat.
	#[cfg_attr(not(target_os = "ios"), allow(dead_code))]
	pub(crate) fn report_media_pick_error(&self, message: String) {
		self.push_local("Teas", format!("[color=#d63939]{}[/color]", bbcode::escape(&message)));
	}

	fn scot_file(&self, path: PathBuf) -> ScotSource {
		let name = path
			.file_name()
			.map(|n| n.to_string_lossy().into_owned())
			.filter(|n| !n.is_empty())
			.unwrap_or_else(|| "image".into());
		ScotSource::File { id: self.next_scot_upload_id(), name, path }
	}

	fn next_scot_upload_id(&self) -> u64 {
		let mut v = self.scot.borrow_mut();
		v.next_upload_id += 1;
		v.next_upload_id
	}

	fn finish_scot_upload(&self, id: u64) {
		self.scot.borrow_mut().active_uploads.retain(|(i, _)| *i != id);
		self.refresh_scot();
	}

	fn upload_images_to_scot(&self, items: Vec<ScotSource>) {
		let (Some(connection), Some(runtime)) = (self.active_tab(), self.scot_runtime()) else {
			self.push_local("Teas", "[i]Sharing images needs a server connection.[/i]".into());
			return;
		};
		let target: MessageTarget = match self.message_target() {
			Ok(t) => t,
			Err(why) => {
				self.push_local("Teas", why);
				return;
			}
		};
		let (server, encrypt) = {
			let s = self.settings.borrow();
			(s.scot.server.clone(), s.scot.encrypt)
		};
		let ids: Vec<u64> = items.iter().map(ScotSource::id).collect();
		{
			let mut v = self.scot.borrow_mut();
			for item in &items {
				v.active_uploads.push((item.id(), item.name().to_string()));
			}
		}
		self.refresh_scot();

		self.store_in_background(
			|s| s.scot_token(),
			move |ui, token_result| match token_result {
				Ok(Some(token)) => {
					let options = UploadOptions { encrypt };
					runtime.spawn(async move {
						for item in items {
							let id = item.id();
							let name = item.name().to_string();
							let result = match item {
								ScotSource::File { path, .. } => {
									scot::upload_file(&server, &token, &path, options)
										.await
										.map_err(|e| e.to_string())
								}
								ScotSource::TempFile { name, file, .. } => {
									let data = tokio::fs::read(file.path()).await;
									drop(file);
									match data {
										Ok(bytes) => scot::upload_bytes(
											&server, &token, &name, bytes, options,
										)
										.await
										.map_err(|e| e.to_string()),
										Err(e) => Err(format!("could not read the file: {e}")),
									}
								}
								ScotSource::Bytes { name, data, .. } => {
									scot::upload_bytes(&server, &token, &name, data, options)
										.await
										.map_err(|e| e.to_string())
								}
								ScotSource::Pixels { name, width, height, rgba, .. } => {
									let png = tokio::task::spawn_blocking(move || {
										encode_png(width, height, rgba)
									})
									.await
									.unwrap_or_else(|e| Err(e.to_string()));
									match png {
										Ok(data) => scot::upload_bytes(
											&server, &token, &name, data, options,
										)
										.await
										.map_err(|e| e.to_string()),
										Err(e) => Err(e),
									}
								}
							};
							let target = target.clone();
							let _ = slint::invoke_from_event_loop(move || {
								with_ui(|ui| {
									ui.finish_scot_upload(id);
									match result {
										Ok(file) => {
											ui.dispatch(Action::SendMessage {
												connection,
												target,
												text: scot::chat_message(&file.url),
											});
										}
										Err(e) => {
											tracing::warn!(%e, file = %name, "scot upload failed");
											let text =
												format!("Could not upload {name} to scot: {e}");
											ui.push_connection_note(
												connection,
												"Teas",
												format!(
													"[color=#d63939]{}[/color]",
													bbcode::escape(&text)
												),
											);
										}
									}
								});
							});
						}
					});
				}
				Ok(None) => {
					for id in ids {
						ui.finish_scot_upload(id);
					}
					ui.scot.borrow_mut().has_token = false;
					ui.refresh_scot();
					ui.push_connection_note(
						connection,
						"Teas",
						"[color=#d63939]No scot API token saved. Add one in Settings → General.[/color]".into(),
					);
				}
				Err(e) => {
					for id in ids {
						ui.finish_scot_upload(id);
					}
					let text = format!("Could not read the scot API token: {e}");
					ui.push_connection_note(
						connection,
						"Teas",
						format!("[color=#d63939]{}[/color]", bbcode::escape(&text)),
					);
				}
			},
		);
	}
}

/// What the clipboard holds that scot can share.
#[cfg(all(
	feature = "desktop",
	any(target_os = "macos", target_os = "windows", target_os = "linux")
))]
enum ClipboardMedia {
	/// Copied files with at least one image or video among them.
	Files {
		media: Vec<PathBuf>,
		other: Vec<PathBuf>,
	},
	Picture {
		width: u32,
		height: u32,
		rgba: Vec<u8>,
	},
}

#[cfg(all(
	feature = "desktop",
	any(target_os = "macos", target_os = "windows", target_os = "linux")
))]
fn clipboard_media() -> Option<ClipboardMedia> {
	let mut clipboard = arboard::Clipboard::new()
		.inspect_err(|e| tracing::warn!(%e, "cannot open the clipboard"))
		.ok()?;
	// Files first: file managers also put their names there as text.
	if let Ok(paths) = clipboard.get().file_list() {
		let (media, other): (Vec<_>, Vec<_>) =
			paths.into_iter().partition(|p| scot::is_media_file(p));
		if !media.is_empty() {
			return Some(ClipboardMedia::Files { media, other });
		}
	}
	// Office programs add a picture of copied text; the text is what is meant.
	if clipboard.get_text().is_ok_and(|t| !t.is_empty()) {
		return None;
	}
	let picture = clipboard.get_image().ok()?;
	Some(ClipboardMedia::Picture {
		width: u32::try_from(picture.width).ok()?,
		height: u32::try_from(picture.height).ok()?,
		rgba: picture.bytes.into_owned(),
	})
}

fn encode_slint_image_png(img: &slint::Image) -> Result<Vec<u8>, String> {
	let buf = img.to_rgba8().ok_or_else(|| "Could not read the image.".to_string())?;
	encode_png(buf.width(), buf.height(), buf.as_bytes().to_vec())
}

fn encode_png(width: u32, height: u32, rgba: Vec<u8>) -> Result<Vec<u8>, String> {
	let rgba = image::RgbaImage::from_raw(width, height, rgba)
		.ok_or_else(|| "Could not read the image.".to_string())?;
	let mut out = Cursor::new(Vec::new());
	rgba.write_to(&mut out, image::ImageFormat::Png)
		.map_err(|e| format!("Could not encode the image: {e}"))?;
	Ok(out.into_inner())
}

#[cfg(test)]
mod tests {
	use super::{TempMediaFile, jpg_filename};

	#[test]
	fn jpg_filename_replaces_or_appends_extension() {
		assert_eq!(jpg_filename("IMG_1234.HEIC"), "IMG_1234.jpg");
		assert_eq!(jpg_filename("photo.tar.heif"), "photo.tar.jpg");
		assert_eq!(jpg_filename("photo"), "photo.jpg");
		assert_eq!(jpg_filename(".hidden"), ".hidden.jpg");
		assert_eq!(jpg_filename("   "), "image.jpg");
	}

	#[test]
	fn temp_media_file_removes_on_drop() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("clip.mov");
		std::fs::write(&path, b"test").unwrap();
		assert!(path.exists());
		{
			let _guard = TempMediaFile::new(path.clone());
			assert!(path.exists());
		}
		assert!(!path.exists());
	}
}
