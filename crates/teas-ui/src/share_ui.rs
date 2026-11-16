//! Screen sharing through a Screego server (see `teas_client::screen_share`): share the
//! screen from Teas into the channel's room (`teas_screen::share_screen`), announce it in the
//! channel, and send the link to people who come into the channel while we share. Links to
//! such rooms open the viewer, which watches the room inside Teas.

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use slint::{Model, SharedString, VecModel};
use teas_client::screen_share::{self, Sharing, SharingUpdate};
use teas_client::{Action, ConnectionId, MessageTarget, ServerState};
use teas_screen::{HostEvent, ViewerEvent};

use crate::{Backend, ScreenStream, ShareSource, Ui, open_url, with_ui};

/// How long a preview may take before its card stays without one.
const THUMBNAIL_LIMIT: Duration = Duration::from_secs(2);
/// How long the list may take before the chooser offers just the main screen.
const LIST_LIMIT: Duration = Duration::from_secs(10);

/// Our screen share on one server.
pub(crate) struct OwnShare {
	/// Who to send the link to as they come into the channel.
	invites: Sharing,
	/// Capturing and sending; dropping it stops both.
	_host: teas_screen::Host,
	/// Tells events of this share from those of one stopped before.
	generation: u64,
	viewers: usize,
}

impl Ui {
	/// The Screego server from the settings, as a base address.
	fn screen_share_base(&self) -> Option<String> {
		screen_share::server_base(&self.settings.borrow().screen_share.server)
	}

	fn own_name(&self) -> String {
		let nickname = self.window().map(|w| w.get_status().nickname.to_string());
		nickname.filter(|n| !n.is_empty()).unwrap_or_else(|| "Teas".into())
	}

	/// "Share screen", or stop sharing while we share on the server on screen. Starting
	/// opens the chooser; sharing begins once something is chosen (`share_source`).
	pub(crate) fn toggle_screen_share(&self) {
		let connection = self.connection();
		if self.sharing.borrow_mut().remove(&connection).is_some() {
			self.push_local("Teas", "You stopped sharing your screen.".into());
			self.refresh_share_status();
			return;
		}
		if self.screen_share_base().is_none() {
			// Nothing to share with yet: show where the server is set.
			self.open_settings();
			if let Some(w) = self.window() {
				w.set_settings_page(0);
			}
			return;
		}
		if self.state.borrow().own_channel().is_none() {
			return;
		}
		if matches!(*self.backend.borrow(), Backend::Demo { .. }) {
			// Demo mode: show the announcement, share nothing.
			self.start_screen_share(None);
			return;
		}
		self.open_share_chooser();
	}

	/// Show the chooser and list what can be shared off the UI thread: the list first, then
	/// a preview for each entry as it comes (they take a capture each, and the system may
	/// not answer for some windows).
	fn open_share_chooser(&self) {
		let Some(w) = self.window() else { return };
		let generation = self.watch_generation.get() + 1;
		self.watch_generation.set(generation);
		self.share_sources.replace((generation, Vec::new()));
		let empty = || Rc::new(VecModel::from(Vec::<ShareSource>::new()));
		w.set_share_screens(empty().into());
		w.set_share_windows(empty().into());
		w.set_share_selected(-1);
		w.set_share_sources_error(SharedString::new());
		w.set_share_sources_loading(true);
		w.set_showing_share_chooser(true);
		std::thread::spawn(move || {
			let found = teas_screen::sources().map_err(|e| e.to_string());
			let targets: Vec<_> = found.iter().flatten().map(|s| s.target).collect();
			let _ = slint::invoke_from_event_loop(move || {
				with_ui(|ui| ui.share_sources_found(generation, found));
			});
			let each = |target, frame: teas_screen::Frame| {
				let _ = slint::invoke_from_event_loop(move || {
					with_ui(|ui| ui.share_thumbnail(generation, target, frame));
				});
			};
			if let Err(e) = teas_screen::thumbnails(&targets, THUMBNAIL_LIMIT, each) {
				tracing::debug!(%e, "no previews");
			}
		});
		slint::Timer::single_shot(LIST_LIMIT, move || {
			with_ui(|ui| ui.share_sources_late(generation));
		});
	}

	/// The list has not come: offer the main screen, which needs no list.
	fn share_sources_late(&self, generation: u64) {
		let Some(w) = self.window() else { return };
		if self.share_sources.borrow().0 != generation
			|| !w.get_showing_share_chooser()
			|| !w.get_share_sources_loading()
		{
			return;
		}
		w.set_share_sources_loading(false);
		w.set_share_sources_error(
			"Your screens and windows could not be listed: the system is not answering. You \
			 can still share the main screen."
				.into(),
		);
		let main = ShareSource {
			index: 0,
			name: "Main screen".into(),
			detail: SharedString::new(),
			has_thumbnail: false,
			thumbnail: slint::Image::default(),
		};
		w.set_share_screens(Rc::new(VecModel::from(vec![main])).into());
		w.set_share_selected(0);
		self.share_sources.replace((generation, vec![None]));
	}

	fn share_sources_found(
		&self,
		generation: u64,
		found: Result<Vec<teas_screen::SourceInfo>, String>,
	) {
		let Some(w) = self.window() else { return };
		if self.share_sources.borrow().0 != generation || !w.get_showing_share_chooser() {
			return;
		}
		w.set_share_sources_loading(false);
		w.set_share_sources_error(SharedString::new());
		let sources = match found {
			Ok(s) => s,
			Err(e) => {
				w.set_share_sources_error(e.into());
				return;
			}
		};
		let (mut screens, mut windows) = (Vec::new(), Vec::new());
		for (index, source) in sources.iter().enumerate() {
			let window = matches!(source.target, teas_screen::Target::Window(_));
			let item = ShareSource {
				index: index as i32,
				name: source.name.as_str().into(),
				detail: if window {
					source.app.as_str().into()
				} else {
					format!("{} × {}", source.width, source.height).into()
				},
				has_thumbnail: false,
				thumbnail: slint::Image::default(),
			};
			if window { windows.push(item) } else { screens.push(item) }
		}
		// The main screen is chosen unless something else is.
		if !screens.is_empty() && w.get_share_selected() < 0 {
			w.set_share_selected(0);
		}
		w.set_share_screens(Rc::new(VecModel::from(screens)).into());
		w.set_share_windows(Rc::new(VecModel::from(windows)).into());
		self.share_sources
			.replace((generation, sources.into_iter().map(|s| Some(s.target)).collect()));
	}

	/// A preview arrived: put it on its card.
	fn share_thumbnail(
		&self,
		generation: u64,
		target: teas_screen::Target,
		frame: teas_screen::Frame,
	) {
		let Some(w) = self.window() else { return };
		let index = {
			let sources = self.share_sources.borrow();
			if sources.0 != generation {
				return;
			}
			let Some(i) = sources.1.iter().position(|t| *t == Some(target)) else { return };
			i as i32
		};
		let buffer = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(
			&frame.rgba,
			frame.width,
			frame.height,
		);
		let image = slint::Image::from_rgba8(buffer);
		for model in [w.get_share_screens(), w.get_share_windows()] {
			for row in 0..model.row_count() {
				if let Some(mut item) = model.row_data(row).filter(|item| item.index == index) {
					item.thumbnail = image.clone();
					item.has_thumbnail = true;
					model.set_row_data(row, item);
				}
			}
		}
	}

	/// The chooser with made-up screens and windows (snapshot aid), without listing the
	/// real ones.
	pub(crate) fn demo_share_chooser(&self) {
		let Some(w) = self.window() else { return };
		let generation = self.watch_generation.get() + 1;
		self.watch_generation.set(generation);
		self.share_sources.replace((generation, Vec::new()));
		w.set_share_selected(-1);
		w.set_showing_share_chooser(true);
		let picture = |hue: u8, w: u32, h: u32| {
			let mut rgba = Vec::with_capacity((w * h * 4) as usize);
			for y in 0..h {
				for x in 0..w {
					let bar = y < h / 8;
					let shade = (x * 255 / w) as u8;
					rgba.extend(if bar {
						[40, 40, 48, 255]
					} else {
						[hue, shade / 2 + 60, 255 - hue / 2, 255]
					});
				}
			}
			teas_screen::Frame { width: w, height: h, rgba }
		};
		let entries: [(u32, &str, &str, bool, u8); 7] = [
			(1, "Screen 1", "", false, 30),
			(2, "Screen 2", "", false, 200),
			(11, "Teas — README.md", "Code", true, 90),
			(12, "Project plan", "Notes", true, 150),
			(13, "Mail", "Mail", true, 230),
			(14, "Zwölferl", "Firefox", true, 10),
			(15, "Terminal — zsh", "Terminal", true, 120),
		];
		let target = |id: u32, window: bool| {
			if window { teas_screen::Target::Window(id) } else { teas_screen::Target::Display(id) }
		};
		let sources = entries
			.iter()
			.map(|&(id, name, app, window, _)| teas_screen::SourceInfo {
				target: target(id, window),
				name: name.into(),
				app: app.into(),
				width: 1710,
				height: 1107,
			})
			.collect();
		self.share_sources_found(generation, Ok(sources));
		// One window shows how a card looks before its preview comes.
		for &(id, _, _, window, hue) in entries.iter().filter(|e| e.0 != 15) {
			self.share_thumbnail(
				generation,
				target(id, window),
				picture(hue, 320, if window { 200 } else { 207 }),
			);
		}
	}

	/// A screen or window was chosen in the chooser.
	pub(crate) fn share_source(&self, index: i32) {
		let chosen = self.share_sources.borrow().1.get(index.max(0) as usize).copied();
		self.share_sources.replace((0, Vec::new()));
		// `Some(None)`: the main screen, offered when nothing could be listed.
		if let Some(target) = chosen {
			self.start_screen_share(target);
		}
	}

	pub(crate) fn share_chooser_closed(&self) {
		self.share_sources.replace((0, Vec::new()));
	}

	fn start_screen_share(&self, target: Option<teas_screen::Target>) {
		let connection = self.connection();
		let Some(base) = self.screen_share_base() else { return };
		let state: Arc<ServerState> = self.state.borrow().clone();
		let Some(channel) = state.own_channel() else { return };
		let room = screen_share::room_id(&state.uid, channel);
		let watch = screen_share::watch_url(&base, &room);
		let text = screen_share::announcement(&watch);
		if matches!(*self.backend.borrow(), Backend::Demo { .. }) {
			self.send(text);
			return;
		}
		let Some(runtime) = self.screen_runtime() else { return };
		let generation = self.watch_generation.get() + 1;
		self.watch_generation.set(generation);
		let on_event = move |event: HostEvent| {
			let _ = slint::invoke_from_event_loop(move || {
				with_ui(|ui| ui.screen_host_event(connection, generation, event));
			});
		};
		// The room is created as it is opened (`share_url`); viewers get `watch`.
		let link = screen_share::share_url(&base, &room);
		let host =
			match teas_screen::share_screen(&runtime, &link, &self.own_name(), target, on_event) {
				Ok(h) => h,
				Err(e) => {
					self.push_local("Teas", format!("Could not share your screen. {e}"));
					return;
				}
			};
		self.dispatch(Action::SendMessage { connection, target: MessageTarget::Channel, text });
		let share = OwnShare {
			invites: Sharing::new(&state, channel, watch),
			_host: host,
			generation,
			viewers: 0,
		};
		self.sharing.borrow_mut().insert(connection, share);
		self.refresh_share_status();
	}

	/// Something happened to our share on `connection`.
	fn screen_host_event(&self, connection: ConnectionId, generation: u64, event: HostEvent) {
		let closed = {
			let mut sharing = self.sharing.borrow_mut();
			let Some(share) = sharing.get_mut(&connection).filter(|s| s.generation == generation)
			else {
				return;
			};
			match event {
				HostEvent::ViewerJoined { .. } => {
					share.viewers += 1;
					None
				}
				HostEvent::ViewerLeft { .. } => {
					share.viewers = share.viewers.saturating_sub(1);
					None
				}
				HostEvent::Room(_) => None,
				HostEvent::Closed(reason) => {
					sharing.remove(&connection);
					Some(reason)
				}
			}
		};
		if let Some(reason) = closed
			&& self.active_tab() == Some(connection)
		{
			self.push_local("Teas", format!("Screen sharing stopped. {reason}"));
		}
		self.refresh_share_status();
	}

	/// A server's state changed, on screen or in a background tab: send the link to people
	/// who came into the channel, or stop sharing when we left it.
	pub(crate) fn screen_share_state(&self, connection: ConnectionId, state: &ServerState) {
		let update = match self.sharing.borrow_mut().get_mut(&connection) {
			Some(share) => (share.invites.update(state), share.invites.watch_url.clone()),
			None => return,
		};
		match update {
			(SharingUpdate::Invite(clients), watch) => {
				for client in clients {
					self.dispatch(Action::SendMessage {
						connection,
						target: MessageTarget::Client(client),
						text: screen_share::invitation(&watch),
					});
				}
			}
			(SharingUpdate::Left, _) => {
				self.sharing.borrow_mut().remove(&connection);
				if self.active_tab() == Some(connection) {
					self.push_local(
						"Teas",
						"You left the channel, so Teas stopped sharing your screen.".into(),
					);
				}
				self.refresh_share_status();
			}
		}
	}

	/// The tab was closed or the connection gave up.
	pub(crate) fn screen_share_closed(&self, connection: ConnectionId) {
		if self.sharing.borrow_mut().remove(&connection).is_some() {
			self.refresh_share_status();
		}
	}

	/// The status bar's share button: shown when a Screego server is set and we are in a
	/// channel; on while we share on the server on screen, with how many watch.
	pub(crate) fn refresh_share_status(&self) {
		let can_share = teas_screen::CAN_SHARE
			&& self.screen_share_base().is_some()
			&& self.state.borrow().own_channel().is_some();
		let viewers = self.sharing.borrow().get(&self.connection()).map(|s| s.viewers);
		self.set_status(|s| {
			s.can_share = can_share;
			s.sharing = viewers.is_some();
			s.share_viewers = viewers.unwrap_or(0) as i32;
		});
	}
}

/// The screen viewer: a Screego room watched inside Teas.
pub(crate) struct Watching {
	/// Dropping it leaves the room; `None` once it stopped by itself.
	viewer: Option<teas_screen::Viewer>,
	link: String,
	host: String,
	/// Tells events of this viewer from those of one closed before.
	generation: u64,
	users: Vec<teas_screen::RoomUser>,
	/// Shared screens: Screego session and the user id of who shares it.
	streams: Vec<(String, String)>,
	selected: Option<String>,
	/// The latest picture of each screen, so switching shows one at once (a still screen
	/// sends few pictures).
	pictures: HashMap<String, slint::Image>,
	/// Pictures decoded since the UI last looked, newest per screen.
	incoming: Arc<Mutex<HashMap<String, teas_screen::Frame>>>,
	/// A wake-up for `incoming` is on its way to the UI thread.
	pending: Arc<AtomicBool>,
	status: String,
}

/// How long to wait for a first picture before suggesting the browser.
const NO_PICTURE_HINT: Duration = Duration::from_secs(12);

impl Ui {
	/// A link was clicked: Teas rooms open in the viewer, everything else in the browser.
	pub(crate) fn link_clicked(&self, url: &str) {
		if screen_share::parse_stream_link(url).is_some() {
			self.watch_screen(url);
		} else {
			open_url(url);
		}
	}

	fn screen_runtime(&self) -> Option<tokio::runtime::Handle> {
		if let Backend::Live { _runtime, .. } = &*self.backend.borrow() {
			return Some(_runtime.handle().clone());
		}
		// Demo mode has no runtime of its own.
		if self.screen_runtime.get().is_none() {
			let runtime = tokio::runtime::Runtime::new().ok()?;
			let _ = self.screen_runtime.set(runtime);
		}
		self.screen_runtime.get().map(|r| r.handle().clone())
	}

	pub(crate) fn watch_screen(&self, link: &str) {
		self.close_screen();
		let Some(stream) = screen_share::parse_stream_link(link) else { return };
		let Some(runtime) = self.screen_runtime() else { return };
		let generation = self.watch_generation.get() + 1;
		self.watch_generation.set(generation);
		let incoming = Arc::new(Mutex::new(HashMap::new()));
		let pending = Arc::new(AtomicBool::new(false));
		let name = self.own_name();
		let sink = {
			let incoming = incoming.clone();
			let pending = pending.clone();
			move |event: ViewerEvent| match event {
				ViewerEvent::Frame { session, frame } => {
					incoming.lock().unwrap_or_else(|e| e.into_inner()).insert(session, frame);
					if !pending.swap(true, Ordering::AcqRel) {
						let _ = slint::invoke_from_event_loop(move || {
							with_ui(|ui| ui.screen_pictures(generation));
						});
					}
				}
				event => {
					let _ = slint::invoke_from_event_loop(move || {
						with_ui(|ui| ui.screen_event(generation, event));
					});
				}
			}
		};
		let viewer = match teas_screen::watch(&runtime, link, &name, sink) {
			Ok(v) => Some(v),
			Err(e) => {
				tracing::warn!(%e, "could not watch");
				None
			}
		};
		*self.watching.borrow_mut() = Some(Watching {
			status: if viewer.is_some() {
				format!("Connecting to {}…", stream.host)
			} else {
				"This link cannot be watched in Teas.".into()
			},
			viewer,
			link: link.to_string(),
			host: stream.host,
			generation,
			users: Vec::new(),
			streams: Vec::new(),
			selected: None,
			pictures: HashMap::new(),
			incoming,
			pending,
		});
		if let Some(w) = self.window() {
			w.set_showing_screen(true);
		}
		self.refresh_screen_view();
		slint::Timer::single_shot(NO_PICTURE_HINT, move || {
			with_ui(|ui| ui.screen_hint(generation));
		});
	}

	pub(crate) fn close_screen(&self) {
		// Dropping the viewer leaves the room.
		self.watching.borrow_mut().take();
		if let Some(w) = self.window() {
			w.set_showing_screen(false);
			w.set_screen_frame(slint::Image::default());
			w.set_screen_streams(Rc::new(VecModel::from(Vec::<ScreenStream>::new())).into());
		}
	}

	pub(crate) fn screen_open_browser(&self) {
		let link = self.watching.borrow().as_ref().map(|w| w.link.clone());
		self.close_screen();
		if let Some(link) = link {
			open_url(&link);
		}
	}

	pub(crate) fn screen_select(&self, session: &str) {
		if let Some(w) = self.watching.borrow_mut().as_mut() {
			w.selected = Some(session.to_string());
		}
		self.refresh_screen_view();
	}

	/// New pictures were decoded.
	fn screen_pictures(&self, generation: u64) {
		let shown = {
			let mut guard = self.watching.borrow_mut();
			let Some(w) = guard.as_mut().filter(|w| w.generation == generation) else { return };
			w.pending.store(false, Ordering::Release);
			let frames: Vec<_> =
				w.incoming.lock().unwrap_or_else(|e| e.into_inner()).drain().collect();
			for (session, frame) in frames {
				if !w.streams.iter().any(|(s, _)| *s == session) {
					continue;
				}
				let buffer = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(
					&frame.rgba,
					frame.width,
					frame.height,
				);
				w.pictures.insert(session, slint::Image::from_rgba8(buffer));
			}
			w.selected.as_ref().and_then(|s| w.pictures.get(s)).cloned()
		};
		if let (Some(window), Some(picture)) = (self.window(), shown) {
			window.set_screen_frame(picture);
			window.set_screen_has_frame(true);
		}
	}

	fn screen_event(&self, generation: u64, event: ViewerEvent) {
		{
			let mut guard = self.watching.borrow_mut();
			let Some(w) = guard.as_mut().filter(|w| w.generation == generation) else { return };
			match event {
				ViewerEvent::Room(users) => {
					w.users = users;
					if w.streams.is_empty() {
						w.status = if w.users.iter().any(|u| u.streaming && !u.you) {
							"Connecting to the shared screen…".into()
						} else {
							"Nobody is sharing in this room right now. Pictures appear here as \
							 soon as someone does."
								.into()
						};
					}
				}
				ViewerEvent::StreamStarted { session, peer } => {
					w.streams.push((session.clone(), peer));
					w.selected.get_or_insert(session);
					w.status = "Waiting for the first picture…".into();
				}
				ViewerEvent::StreamEnded { session, reason } => {
					let name = w
						.streams
						.iter()
						.find(|(s, _)| *s == session)
						.map(|(_, peer)| user_name(&w.users, peer));
					w.streams.retain(|(s, _)| *s != session);
					w.pictures.remove(&session);
					if w.selected.as_deref() == Some(session.as_str()) {
						w.selected = w.streams.first().map(|(s, _)| s.clone());
					}
					if w.streams.is_empty() {
						w.status = reason.unwrap_or_else(|| {
							format!("{} stopped sharing.", name.unwrap_or_else(|| "They".into()))
						});
					}
				}
				ViewerEvent::Closed(reason) => {
					w.viewer = None;
					w.streams.clear();
					w.pictures.clear();
					w.selected = None;
					w.status = reason;
				}
				ViewerEvent::Frame { .. } => {}
			}
		}
		self.refresh_screen_view();
	}

	/// Still no picture: say why that may be.
	fn screen_hint(&self, generation: u64) {
		{
			let mut guard = self.watching.borrow_mut();
			let Some(w) = guard.as_mut().filter(|w| w.generation == generation) else { return };
			let someone_shares = w.users.iter().any(|u| u.streaming && !u.you);
			if !w.pictures.is_empty() || !someone_shares || w.viewer.is_none() {
				return;
			}
			w.status = "No picture yet. Teas shows screens sent as H.264, which browsers \
			            normally use; if nothing arrives, open the share in the browser."
				.into();
		}
		self.refresh_screen_view();
	}

	fn refresh_screen_view(&self) {
		let Some(window) = self.window() else { return };
		let guard = self.watching.borrow();
		let Some(w) = guard.as_ref() else { return };
		let streams: Vec<ScreenStream> = w
			.streams
			.iter()
			.map(|(session, peer)| ScreenStream {
				session: session.as_str().into(),
				name: user_name(&w.users, peer).into(),
			})
			.collect();
		let selected = w.selected.clone().unwrap_or_default();
		let picture = w.selected.as_ref().and_then(|s| w.pictures.get(s)).cloned();
		let title = match w.selected.as_ref().and_then(|s| w.streams.iter().find(|(x, _)| x == s)) {
			Some((_, peer)) => format!("{}'s screen", user_name(&w.users, peer)),
			None => format!("Screen share on {}", w.host),
		};
		window.set_screen_title(title.into());
		window.set_screen_streams(Rc::new(VecModel::from(streams)).into());
		window.set_screen_selected(selected.into());
		window.set_screen_status(w.status.as_str().into());
		window.set_screen_has_frame(picture.is_some());
		window.set_screen_frame(picture.unwrap_or_default());
	}
}

fn user_name(users: &[teas_screen::RoomUser], id: &str) -> String {
	users.iter().find(|u| u.id == id).map_or_else(|| "Someone".into(), |u| u.name.clone())
}
