//! The Slint front end of Teas.
//!
//! Rust glue maps `teas-client` state into Slint models and UI callbacks into
//! [`teas_client::Action`]s. Updates from the client's background threads are posted to the
//! UI thread with [`slint::invoke_from_event_loop`].
//!
//! Phase 0 ships two modes: a demo with generated data (10 000 messages, a 500-row channel
//! tree) to judge the toolkit, and a live mode that connects to a real server.

pub mod bbcode;
pub mod chat_model;
pub mod fake;
pub mod highlight;
#[cfg(all(
	feature = "desktop",
	any(target_os = "macos", target_os = "windows", target_os = "linux")
))]
mod tray;
pub mod tree;

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use slint::{
	ComponentHandle, DataTransfer, Model, ModelRc, SharedString, StyledText, Timer, TimerMode,
	VecModel,
};
use teas_client::{
	Action, ChannelKind, ChatKey, Client, ClientConfig, ConnectParams, ConnectionId,
	ConnectionStatus, MessageTarget, Notification, ServerState, TreeRow, VoiceIo,
};

use teas_store::{Database, Paths};

use crate::chat_model::{ChatModel, RawMessage};
use crate::fake::Rng;
use crate::tree::{TreeViewState, tree_items};

slint::include_modules!();

/// How to start the UI.
#[derive(Clone, Debug, Default)]
pub struct RunOptions {
	/// Connect to this server instead of showing demo data.
	pub connect: Option<ConnectParams>,
	/// Open audio devices in live mode.
	pub audio: bool,
	/// Force the single-pane mobile layout on desktop, for testing.
	pub compact: bool,
	/// Demo sizes.
	pub demo_messages: usize,
	pub demo_tree_rows: usize,
	/// Keep the database below this directory instead of the per-user default.
	pub data_dir: Option<std::path::PathBuf>,
}

/// Messages per history page.
const HISTORY_PAGE: usize = 200;

enum Backend {
	Demo {
		rng: Rng,
		next_id: i64,
		oldest_allowed: i64,
	},
	Live {
		client: Client,
		connection: ConnectionId,
		history: Arc<Mutex<Database>>,
		_runtime: Arc<tokio::runtime::Runtime>,
		_audio: Option<Arc<dyn VoiceIo>>,
	},
}

/// What the chat list shows of the stored history (live mode).
#[derive(Default)]
struct HistoryView {
	/// The channel whose history is loaded.
	channel: Option<u64>,
	/// Newest row loaded from the database; live messages up to it are already shown.
	newest: i64,
	/// No older messages are left.
	exhausted: bool,
}

struct Ui {
	window: slint::Weak<AppWindow>,
	chat: Rc<ChatModel>,
	tree_model: Rc<VecModel<TreeItem>>,
	rows: RefCell<Vec<TreeRow>>,
	view: RefCell<TreeViewState>,
	state: RefCell<Arc<ServerState>>,
	backend: RefCell<Backend>,
	live_ids: std::cell::Cell<i64>,
	history: RefCell<HistoryView>,
	_timers: RefCell<Vec<Timer>>,
	#[cfg(all(
		feature = "desktop",
		any(target_os = "macos", target_os = "windows", target_os = "linux")
	))]
	tray: RefCell<Option<tray::Tray>>,
}

thread_local! {
	static UI: RefCell<Option<Rc<Ui>>> = const { RefCell::new(None) };
}

fn with_ui(f: impl FnOnce(&Rc<Ui>)) {
	UI.with(|u| {
		if let Some(ui) = u.borrow().as_ref() {
			f(ui)
		}
	})
}

/// Start the UI and run the event loop until the window closes.
pub fn run(opts: RunOptions) -> anyhow::Result<()> {
	let window = AppWindow::new()?;
	window.set_force_compact(opts.compact);

	let chat = ChatModel::new(Box::new(fake::demo_image));
	let tree_model = Rc::new(VecModel::default());
	window.set_messages(ModelRc::from(chat.clone() as Rc<dyn Model<Data = MessageItem>>));
	window.set_tree_items(ModelRc::from(tree_model.clone()));

	let mut initial_state = Arc::new(ServerState::default());
	let backend = match &opts.connect {
		None => {
			let mut rng = Rng::new(42);
			let n = opts.demo_messages.max(1) as i64;
			// Start with the newest 2000; older pages load as the user scrolls up.
			let first_page = n.min(2000);
			let state = fake::server(opts.demo_tree_rows, &mut rng);
			chat.replace(fake::messages(first_page as usize, n, &mut rng));
			window.set_chat_title("Lobby".into());
			initial_state = Arc::new(state);
			Backend::Demo { rng, next_id: n, oldest_allowed: 0 }
		}
		Some(params) => {
			let runtime = Arc::new(tokio::runtime::Runtime::new()?);
			let history = open_history(opts.data_dir.as_deref());
			let mut config = ClientConfig { store: Some(history.clone()), ..Default::default() };
			let audio = if opts.audio {
				let (tx, rx) = tokio::sync::mpsc::channel(64);
				match teas_audio::AudioEngine::start(
					teas_audio::EngineConfig { capture: true, ..Default::default() },
					Box::new(teas_audio::NoopSession),
					tx,
				) {
					Ok(engine) => {
						let engine: Arc<dyn VoiceIo> = Arc::new(engine);
						config.audio = Some(engine.clone());
						config.audio_packets = Some(rx);
						Some(engine)
					}
					Err(e) => {
						tracing::warn!(%e, "audio unavailable, continuing without");
						None
					}
				}
			} else {
				None
			};
			let client = Client::new(runtime.handle().clone(), config);
			let mut notifications = client.subscribe();
			let connection = client.connect(params.clone());
			runtime.spawn(async move {
				loop {
					match notifications.recv().await {
						Ok(n) => {
							let _ = slint::invoke_from_event_loop(move || {
								with_ui(|ui| ui.on_notification(n));
							});
						}
						Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
						Err(_) => break,
					}
				}
			});
			window.set_chat_title("Connecting…".into());
			Backend::Live { client, connection, history, _runtime: runtime, _audio: audio }
		}
	};

	let ui = Rc::new(Ui {
		window: window.as_weak(),
		chat,
		tree_model,
		rows: RefCell::new(Vec::new()),
		view: RefCell::new(TreeViewState::default()),
		state: RefCell::new(initial_state),
		backend: RefCell::new(backend),
		live_ids: std::cell::Cell::new(1 << 40),
		history: RefCell::new(HistoryView::default()),
		_timers: RefCell::new(Vec::new()),
		#[cfg(all(
			feature = "desktop",
			any(target_os = "macos", target_os = "windows", target_os = "linux")
		))]
		tray: RefCell::new(None),
	});
	UI.with(|u| *u.borrow_mut() = Some(ui.clone()));

	ui.connect_callbacks(&window);
	ui.refresh_tree();
	ui.set_status(|s| {
		if matches!(*ui.backend.borrow(), Backend::Demo { .. }) {
			s.link = LinkState::Connected;
			s.link_text = "Demo".into();
			s.server = ui.state.borrow().name.as_str().into();
			s.channel = "Lobby".into();
			s.ping = 23;
		} else {
			s.link = LinkState::Connecting;
			s.link_text = "Connecting".into();
			s.ping = -1;
		}
	});
	ui.start_timers();
	window.set_details(empty_details());

	// Start at the newest message once the first layout pass has happened.
	let weak = window.as_weak();
	Timer::single_shot(Duration::from_millis(50), move || {
		if let Some(w) = weak.upgrade() {
			w.set_chat_revision(w.get_chat_revision() + 1);
		}
	});

	#[cfg(all(
		feature = "desktop",
		any(target_os = "macos", target_os = "windows", target_os = "linux")
	))]
	{
		let ui2 = ui.clone();
		Timer::single_shot(Duration::from_millis(100), move || match tray::Tray::install() {
			Ok(t) => *ui2.tray.borrow_mut() = Some(t),
			Err(e) => tracing::warn!(%e, "no tray icon"),
		});
	}

	// Development aid: TEAS_SNAPSHOT=path.bmp saves a picture of the window and quits.
	if let Ok(path) = std::env::var("TEAS_SNAPSHOT") {
		let weak = window.as_weak();
		let delay = std::env::var("TEAS_SNAPSHOT_DELAY_MS")
			.ok()
			.and_then(|v| v.parse().ok())
			.unwrap_or(2000);
		Timer::single_shot(Duration::from_millis(delay), move || {
			if let Some(w) = weak.upgrade() {
				match w.window().take_snapshot() {
					Ok(buf) => {
						if let Err(e) = write_bmp(&path, &buf) {
							tracing::error!(%e, "snapshot failed");
						}
					}
					Err(e) => tracing::error!(%e, "snapshot failed"),
				}
			}
			let _ = slint::quit_event_loop();
		});
	}

	window.run()?;
	UI.with(|u| u.borrow_mut().take());
	Ok(())
}

impl Ui {
	fn window(&self) -> Option<AppWindow> {
		self.window.upgrade()
	}

	fn set_status(&self, f: impl FnOnce(&mut StatusInfo)) {
		if let Some(w) = self.window() {
			let mut s = w.get_status();
			f(&mut s);
			w.set_status(s);
		}
	}

	fn refresh_tree(&self) {
		let (items, rows) = tree_items(&self.state.borrow(), &self.view.borrow());
		self.tree_model.set_vec(items);
		*self.rows.borrow_mut() = rows;

		let (online, me) = {
			let state = self.state.borrow();
			let me = state
				.clients
				.get(&state.own_client)
				.map(|c| (c.name.clone(), c.away_message.is_some()));
			(state.clients.len(), me)
		};
		if let Some(w) = self.window() {
			w.set_server_meta(if online > 0 {
				format!("{online} online").into()
			} else {
				SharedString::new()
			});
			if let Some((name, _)) = &me {
				w.set_self_initial(chat_model::initial(name));
				w.set_self_color(chat_model::avatar_color(name));
			}
		}
		if let Some((name, away)) = me {
			self.set_status(|s| {
				s.nickname = name.into();
				s.away = away;
			});
		}
		self.refresh_details();
	}

	fn dispatch(&self, action: Action) {
		if let Backend::Live { client, .. } = &*self.backend.borrow() {
			client.dispatch(action);
		}
	}

	fn connection(&self) -> ConnectionId {
		match &*self.backend.borrow() {
			Backend::Live { connection, .. } => *connection,
			Backend::Demo { .. } => ConnectionId(0),
		}
	}

	fn connect_callbacks(self: &Rc<Self>, w: &AppWindow) {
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

		w.on_toggle_channel(cb!(|ui, id| {
			ui.view.borrow_mut().toggle(id as u64);
			ui.refresh_tree();
		}));
		w.on_tree_select(cb!(|ui, index| ui.show_details(index)));
		w.on_join_channel(cb!(|ui, id| ui.join(id as u64)));
		w.on_client_drag_data(|id| {
			DataTransfer::from(SharedString::from(format!("teas-client:{id}")))
		});
		w.on_client_dropped(cb!(|ui, data, channel| {
			let Ok(text) = data.plain_text() else { return };
			let Some(client) =
				text.strip_prefix("teas-client:").and_then(|s| s.parse::<u16>().ok())
			else {
				return;
			};
			ui.move_client(client, channel as u64);
		}));
		w.on_send_message(cb!(|ui, text| ui.send(text.to_string())));
		w.on_load_older(cb!(|ui| ui.load_older()));
		w.on_link_clicked(|url| open_url(&url));
		w.on_files_dropped(cb!(|ui, data| {
			let names: Vec<String> = data
				.file_paths()
				.map(|paths| paths.map(|p| p.display().to_string()).collect())
				.unwrap_or_default();
			let body = if names.is_empty() {
				"Dropped something that is not a file.".to_string()
			} else {
				format!("[i]File upload arrives in phase 4. Dropped:[/i]\n{}", names.join("\n"))
			};
			ui.push_local("Teas", body);
		}));
		w.on_toggle_mic(cb!(|ui| {
			let muted = !ui.window().map(|w| w.get_status().input_muted).unwrap_or(false);
			ui.set_status(|s| s.input_muted = muted);
			ui.dispatch(Action::SetInputMuted(muted));
			ui.sync_tray();
		}));
		w.on_toggle_speakers(cb!(|ui| {
			let muted = !ui.window().map(|w| w.get_status().output_muted).unwrap_or(false);
			ui.set_status(|s| s.output_muted = muted);
			ui.dispatch(Action::SetOutputMuted(muted));
		}));
		w.on_toggle_away(cb!(|ui| {
			let away = !ui.window().map(|w| w.get_status().away).unwrap_or(false);
			ui.set_away(away);
		}));
		w.on_disconnect(cb!(|ui| {
			ui.dispatch(Action::Disconnect { connection: ui.connection(), message: None });
		}));
		w.on_user_volume(cb!(|ui, id, percent| {
			let client = id as u16;
			ui.view.borrow_mut().volumes.insert(client, percent);
			ui.dispatch(Action::SetUserVolume {
				connection: ui.connection(),
				client,
				volume: percent / 100.0,
			});
		}));
		w.on_push_to_talk(cb!(|ui, pressed| {
			ui.set_status(|s| s.talking = pressed);
			ui.dispatch(Action::SetPushToTalk(pressed));
		}));
		w.on_tree_context_menu(|_, _| {
			// Context menus arrive in phase 3.
		});
		w.on_panes_resized(|_, _| {});
	}

	fn show_details(&self, index: i32) {
		let Some(w) = self.window() else { return };
		let Some(row) = self.rows.borrow().get(index as usize).cloned() else { return };
		let state = self.state.borrow();
		let view = self.view.borrow();
		let details = match row {
			TreeRow::Channel { id, .. } => channel_details(&state, id),
			TreeRow::Client { id, .. } => client_details(&state, &view, id),
		};
		w.set_details(details.unwrap_or_else(empty_details));
	}

	/// Keep the details panel in step with the tree (talking, away, gone).
	fn refresh_details(&self) {
		let Some(w) = self.window() else { return };
		let current = w.get_details();
		let state = self.state.borrow();
		let fresh = match current.kind {
			DetailsKind::None => return,
			DetailsKind::Channel => channel_details(&state, current.id as u64),
			DetailsKind::Client => client_details(&state, &self.view.borrow(), current.id as u16),
		};
		let fresh = fresh.unwrap_or_else(empty_details);
		if fresh != current {
			w.set_details(fresh);
		}
	}

	fn set_away(&self, away: bool) {
		let message = away.then(String::new);
		if matches!(*self.backend.borrow(), Backend::Live { .. }) {
			self.dispatch(Action::SetAway { connection: self.connection(), message });
		} else {
			{
				let mut state = self.state.borrow_mut();
				let s = Arc::make_mut(&mut state);
				let own = s.own_client;
				if let Some(c) = s.clients.get_mut(&own) {
					c.away_message = message;
				}
			}
			self.refresh_tree();
		}
		self.set_status(|s| s.away = away);
	}

	fn join(&self, channel: u64) {
		if matches!(*self.backend.borrow(), Backend::Live { .. }) {
			let password = None; // Password prompt arrives in phase 3.
			self.dispatch(Action::SwitchChannel {
				connection: self.connection(),
				channel,
				password,
			});
			return;
		}
		let own = self.state.borrow().own_client;
		self.move_local(own, channel);
	}

	fn move_client(&self, client: u16, channel: u64) {
		if matches!(*self.backend.borrow(), Backend::Live { .. }) {
			self.dispatch(Action::MoveClient { connection: self.connection(), client, channel });
		} else {
			self.move_local(client, channel);
		}
	}

	/// Demo mode: apply a move locally.
	fn move_local(&self, client: u16, channel: u64) {
		{
			let mut state = self.state.borrow_mut();
			let s = Arc::make_mut(&mut state);
			if !s.channels.contains_key(&channel) {
				return;
			}
			if let Some(c) = s.clients.get_mut(&client) {
				c.channel = channel;
			}
		}
		self.refresh_tree();
		self.update_channel_title();
	}

	fn update_channel_title(&self) {
		let state = self.state.borrow();
		let name = state
			.own_channel()
			.and_then(|c| state.channels.get(&c))
			.map(|c| c.name.clone())
			.unwrap_or_default();
		if let Some(w) = self.window() {
			w.set_chat_title(name.as_str().into());
		}
		let server = state.name.clone();
		drop(state);
		self.set_status(|s| {
			s.channel = name.into();
			s.server = server.into();
		});
	}

	fn send(&self, text: String) {
		if let Backend::Live { client, connection, .. } = &*self.backend.borrow() {
			client.dispatch(Action::SendMessage {
				connection: *connection,
				target: MessageTarget::Channel,
				text,
			});
			return;
		}
		{
			let id = self.next_demo_id();
			self.chat.push(RawMessage {
				id,
				sender: "You".into(),
				body: text,
				sent_at: now_ms(),
				own: true,
			});
			self.bump_chat();
		}
	}

	fn push_local(&self, sender: &str, body: String) {
		let id = match &mut *self.backend.borrow_mut() {
			Backend::Demo { next_id, .. } => {
				*next_id += 1;
				*next_id
			}
			Backend::Live { .. } => {
				self.live_ids.set(self.live_ids.get() + 1);
				self.live_ids.get()
			}
		};
		self.chat.push(RawMessage {
			id,
			sender: sender.into(),
			body,
			sent_at: now_ms(),
			own: false,
		});
		self.bump_chat();
	}

	fn next_demo_id(&self) -> i64 {
		match &mut *self.backend.borrow_mut() {
			Backend::Demo { next_id, .. } => {
				*next_id += 1;
				*next_id
			}
			Backend::Live { .. } => 0,
		}
	}

	fn bump_chat(&self) {
		if let Some(w) = self.window() {
			w.set_chat_revision(w.get_chat_revision() + 1);
		}
	}

	fn load_older(self: &Rc<Self>) {
		let Some(w) = self.window() else { return };
		if w.get_loading_older() {
			return;
		}
		let Some(oldest) = self.chat.oldest_id() else { return };
		let can_load = match &*self.backend.borrow() {
			Backend::Demo { oldest_allowed, .. } => oldest > *oldest_allowed,
			Backend::Live { .. } => {
				// The database answers in well under a frame; no need to go async.
				let page = self.history_page(Some(oldest));
				if !page.is_empty() {
					self.chat.prepend(page);
				}
				return;
			}
		};
		if !can_load {
			return;
		}
		w.set_loading_older(true);
		let weak = Rc::downgrade(self);
		// Simulate a database round trip.
		Timer::single_shot(Duration::from_millis(250), move || {
			let Some(ui) = weak.upgrade() else { return };
			let page = {
				let mut backend = ui.backend.borrow_mut();
				let Backend::Demo { rng, oldest_allowed, .. } = &mut *backend else { return };
				let count = (oldest - *oldest_allowed).min(500) as usize;
				fake::messages(count, oldest, rng)
			};
			ui.chat.prepend(page);
			if let Some(w) = ui.window() {
				w.set_loading_older(false);
			}
		});
	}

	/// Live mode: replace the chat with the newest page of a channel's stored history.
	fn show_channel_history(&self, channel: Option<u64>) {
		*self.history.borrow_mut() = HistoryView { channel, ..Default::default() };
		let page = self.history_page(None);
		self.history.borrow_mut().newest = page.last().map_or(0, |m| m.id);
		self.chat.replace(page);
		self.bump_chat();
	}

	/// Up to [`HISTORY_PAGE`] stored messages of the shown channel older than `before`,
	/// oldest first. Marks the history exhausted when fewer come back.
	fn history_page(&self, before: Option<i64>) -> Vec<RawMessage> {
		let Backend::Live { history, .. } = &*self.backend.borrow() else { return Vec::new() };
		let mut view = self.history.borrow_mut();
		let Some(channel) = view.channel else { return Vec::new() };
		if view.exhausted {
			return Vec::new();
		}
		let state = self.state.borrow();
		let own_uid = state.clients.get(&state.own_client).map(|c| c.uid.clone());
		let (page, exhausted) =
			history_page(&history.lock().unwrap(), &state.uid, channel, before, own_uid.as_deref());
		view.exhausted = exhausted;
		page
	}

	fn start_timers(self: &Rc<Self>) {
		let mut timers = self._timers.borrow_mut();

		// Follow the system light/dark switch for highlighted code.
		let weak = Rc::downgrade(self);
		let t = Timer::default();
		t.start(TimerMode::Repeated, Duration::from_millis(500), move || {
			if let Some(ui) = weak.upgrade()
				&& let Some(w) = ui.window()
			{
				ui.chat.set_dark(w.get_dark());
			}
		});
		timers.push(t);

		#[cfg(all(
			feature = "desktop",
			any(target_os = "macos", target_os = "windows", target_os = "linux")
		))]
		{
			let weak = Rc::downgrade(self);
			let t = Timer::default();
			t.start(TimerMode::Repeated, Duration::from_millis(150), move || {
				let Some(ui) = weak.upgrade() else { return };
				let cmds = ui.tray.borrow().as_ref().map(|t| t.poll()).unwrap_or_default();
				for cmd in cmds {
					ui.on_tray(cmd);
				}
			});
			timers.push(t);
		}

		if !matches!(*self.backend.borrow(), Backend::Demo { .. }) {
			return;
		}
		// Demo activity: new messages and talking indicators.
		let weak = Rc::downgrade(self);
		let t = Timer::default();
		t.start(TimerMode::Repeated, Duration::from_millis(2500), move || {
			let Some(ui) = weak.upgrade() else { return };
			let msg = {
				let mut backend = ui.backend.borrow_mut();
				let Backend::Demo { rng, next_id, .. } = &mut *backend else { return };
				*next_id += 1;
				fake::next_message(*next_id, rng)
			};
			ui.chat.push(msg);
			ui.bump_chat();
		});
		timers.push(t);

		let weak = Rc::downgrade(self);
		let t = Timer::default();
		t.start(TimerMode::Repeated, Duration::from_millis(600), move || {
			let Some(ui) = weak.upgrade() else { return };
			let talkers: HashSet<u16> = {
				let mut backend = ui.backend.borrow_mut();
				let Backend::Demo { rng, .. } = &mut *backend else { return };
				let state = ui.state.borrow();
				let ids: Vec<u16> = state.clients.keys().copied().collect();
				let mut talkers = HashSet::new();
				for _ in 0..4 {
					if rng.chance(70) {
						talkers.insert(*rng.pick(&ids));
					}
				}
				talkers
			};
			ui.view.borrow_mut().talking = talkers;
			ui.refresh_tree();
		});
		timers.push(t);
	}

	#[cfg(all(
		feature = "desktop",
		any(target_os = "macos", target_os = "windows", target_os = "linux")
	))]
	fn on_tray(&self, cmd: tray::TrayCommand) {
		let Some(w) = self.window() else { return };
		match cmd {
			tray::TrayCommand::ToggleMute => w.invoke_toggle_mic(),
			tray::TrayCommand::SetAway(away) => self.set_away(away),
			tray::TrayCommand::Show => {
				let _ = w.show();
			}
			tray::TrayCommand::Quit => {
				if let Backend::Live { client, connection, .. } = &*self.backend.borrow() {
					client.dispatch(Action::Disconnect { connection: *connection, message: None });
				}
				let _ = slint::quit_event_loop();
			}
		}
	}

	fn sync_tray(&self) {
		#[cfg(all(
			feature = "desktop",
			any(target_os = "macos", target_os = "windows", target_os = "linux")
		))]
		if let (Some(t), Some(w)) = (self.tray.borrow().as_ref(), self.window()) {
			t.set_muted(w.get_status().input_muted);
		}
	}

	fn on_notification(&self, n: Notification) {
		match n {
			Notification::Status { status, .. } => {
				let (link, text) = match &status {
					ConnectionStatus::Connecting => {
						(LinkState::Connecting, "Connecting".to_string())
					}
					ConnectionStatus::Connected => (LinkState::Connected, "Connected".to_string()),
					ConnectionStatus::Reconnecting { attempt, .. } => {
						(LinkState::Reconnecting, format!("Reconnecting (try {attempt})"))
					}
					ConnectionStatus::Failed { reason } => {
						(LinkState::Failed, format!("Failed: {reason}"))
					}
					ConnectionStatus::Disconnected => {
						(LinkState::Offline, "Disconnected".to_string())
					}
				};
				self.set_status(|s| {
					s.link = link;
					s.link_text = text.into();
				});
			}
			Notification::State { state, .. } => {
				let channel = state.own_channel();
				*self.state.borrow_mut() = state;
				self.refresh_tree();
				self.update_channel_title();
				if channel.is_some() && channel != self.history.borrow().channel {
					self.show_channel_history(channel);
				}
			}
			Notification::Message { chat, message, .. } => {
				let own_channel = self.state.borrow().own_channel();
				let shown = match &chat {
					ChatKey::Channel(c) => Some(*c) == own_channel,
					ChatKey::Server => true,
					ChatKey::Private { .. } => true,
				};
				if shown {
					let prefix = match chat {
						ChatKey::Server => "[server] ",
						ChatKey::Private { .. } => "[private] ",
						ChatKey::Channel(_) => "",
					};
					let id = match message.history_id {
						// Already shown by the page loaded when entering the channel.
						Some(row) if row <= self.history.borrow().newest => return,
						Some(row) => row,
						None => {
							self.live_ids.set(self.live_ids.get() + 1);
							self.live_ids.get()
						}
					};
					self.chat.push(RawMessage {
						id,
						sender: format!("{prefix}{}", message.sender_name),
						body: message.body,
						sent_at: message.sent_at,
						own: message.own,
					});
					self.bump_chat();
				}
			}
			Notification::Talking { client, talking, .. } => {
				let changed = {
					let mut v = self.view.borrow_mut();
					if talking { v.talking.insert(client) } else { v.talking.remove(&client) }
				};
				if changed {
					self.refresh_tree();
				}
			}
			Notification::OwnTalking { talking } => self.set_status(|s| s.talking = talking),
			Notification::Poke { from_name, text, .. } => {
				self.push_local("Poke", format!("[b]{from_name}[/b] poked you: {text}"));
			}
			Notification::CommandFailed { what, error, .. } => {
				self.push_local("Teas", format!("[color=#d63939]{what} failed: {error}[/color]"));
			}
			Notification::Voice(v) => self.set_status(|s| {
				s.input_muted = v.input_muted;
				s.output_muted = v.output_muted;
			}),
			// Identity management in the UI comes with phase 3.
			Notification::IdentityCreated { .. } | Notification::IdentityUpgraded { .. } => {}
		}
	}
}

/// The details panel with nothing selected.
fn empty_details() -> DetailsInfo {
	DetailsInfo {
		kind: DetailsKind::None,
		heading: "Nothing selected".into(),
		body: StyledText::from_markdown(
			"Select a channel or user to see details\\.\n\nDouble\\-click a channel to join it, drag a user onto a channel to move them, drop files on the chat\\.",
		)
		.unwrap_or_default(),
		..Default::default()
	}
}

fn channel_details(state: &ServerState, id: u64) -> Option<DetailsInfo> {
	let ch = state.channels.get(&id)?;
	if matches!(ch.kind, ChannelKind::Spacer { .. }) {
		return None;
	}
	let users = state.clients_in(id).len();
	let mut subtitle = match users {
		0 => "Empty".to_string(),
		1 => "1 person inside".to_string(),
		n => format!("{n} people inside"),
	};
	if ch.has_password {
		subtitle.push_str(" · password");
	}
	if state.own_channel() == Some(id) {
		subtitle.push_str(" · you are here");
	}
	Some(DetailsInfo {
		kind: DetailsKind::Channel,
		id: id as i32,
		heading: ch.name.as_str().into(),
		subtitle: subtitle.into(),
		body: StyledText::from_markdown(&bbcode::escape(&ch.topic)).unwrap_or_default(),
		..Default::default()
	})
}

fn client_details(state: &ServerState, view: &TreeViewState, id: u16) -> Option<DetailsInfo> {
	let c = state.clients.get(&id)?;
	let channel = state.channels.get(&c.channel).map(|ch| ch.name.as_str()).unwrap_or_default();
	let talking = view.talking.contains(&id);
	let subtitle = match (&c.away_message, talking) {
		(_, true) => format!("Talking in {channel}"),
		(Some(m), _) if !m.is_empty() => format!("Away: {m}"),
		(Some(_), _) => "Away".to_string(),
		(None, false) => format!("In {channel}"),
	};
	let mut facts = vec![
		format!(
			"**Microphone:** {}",
			if c.input_muted || !c.input_hardware { "muted" } else { "on" }
		),
		format!("**Speakers:** {}", if c.output_muted { "muted" } else { "on" }),
	];
	if !c.country_code.is_empty() {
		facts.push(format!("**Country:** {}", bbcode::escape(&c.country_code)));
	}
	Some(DetailsInfo {
		kind: DetailsKind::Client,
		id: i32::from(id),
		heading: c.name.as_str().into(),
		subtitle: subtitle.into(),
		initial: chat_model::initial(&c.name),
		avatar_color: chat_model::avatar_color(&c.name),
		talking,
		away: c.away_message.is_some(),
		is_self: id == state.own_client,
		body: StyledText::from_markdown(&facts.join("\n\n")).unwrap_or_default(),
		volume: view.volumes.get(&id).copied().unwrap_or(100.0),
	})
}

fn write_bmp(path: &str, buf: &slint::SharedPixelBuffer<slint::Rgba8Pixel>) -> std::io::Result<()> {
	let (w, h) = (buf.width(), buf.height());
	let size = 54 + w * h * 4;
	let mut out = Vec::with_capacity(size as usize);
	out.extend_from_slice(b"BM");
	out.extend_from_slice(&size.to_le_bytes());
	out.extend_from_slice(&[0; 4]);
	out.extend_from_slice(&54u32.to_le_bytes());
	out.extend_from_slice(&40u32.to_le_bytes());
	out.extend_from_slice(&(w as i32).to_le_bytes());
	out.extend_from_slice(&(-(h as i32)).to_le_bytes());
	out.extend_from_slice(&1u16.to_le_bytes());
	out.extend_from_slice(&32u16.to_le_bytes());
	out.extend_from_slice(&[0; 24]);
	for px in buf.as_slice() {
		out.extend_from_slice(&[px.b, px.g, px.r, px.a]);
	}
	std::fs::write(path, out)
}

fn now_ms() -> i64 {
	std::time::SystemTime::now()
		.duration_since(std::time::UNIX_EPOCH)
		.map(|d| d.as_millis() as i64)
		.unwrap_or(0)
}

/// Open http(s) links in the default browser.
fn open_url(url: &str) {
	if !(url.starts_with("https://") || url.starts_with("http://")) {
		return;
	}
	#[cfg(target_os = "macos")]
	let r = std::process::Command::new("open").arg(url).spawn();
	#[cfg(target_os = "windows")]
	let r = std::process::Command::new("explorer").arg(url).spawn();
	#[cfg(target_os = "linux")]
	let r = std::process::Command::new("xdg-open").arg(url).spawn();
	#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
	if let Err(e) = r {
		tracing::warn!(%e, "could not open link");
	}
}

/// Up to [`HISTORY_PAGE`] stored messages of a channel older than `before` (all if `None`),
/// oldest first, and whether that was the last of them.
fn history_page(
	db: &Database,
	server_uid: &str,
	channel: u64,
	before: Option<i64>,
	own_uid: Option<&str>,
) -> (Vec<RawMessage>, bool) {
	let rows = db
		.messages(
			server_uid,
			teas_store::ChatKind::Channel,
			&channel.to_string(),
			before,
			HISTORY_PAGE,
		)
		.unwrap_or_else(|e| {
			tracing::warn!(%e, "could not read message history");
			Vec::new()
		});
	let exhausted = rows.len() < HISTORY_PAGE;
	let page = rows
		.into_iter()
		.map(|m| RawMessage {
			id: m.id,
			own: own_uid == Some(m.sender_uid.as_str()),
			sender: m.sender_name,
			body: m.body,
			sent_at: m.sent_at,
		})
		.collect();
	(page, exhausted)
}

/// The message history for live mode, in the per-user data directory (on iOS the app's
/// `Library/Application Support/Teas`). Falls back to an in-memory database, so history
/// lasts only for this run, if that cannot be opened.
fn open_history(data_dir: Option<&std::path::Path>) -> Arc<Mutex<Database>> {
	let opened = match data_dir {
		Some(d) => Ok(Paths::under(d)),
		None => Paths::desktop(),
	}
	.and_then(|paths| {
		paths.create_all()?;
		Database::open(&paths.database_file())
	});
	let db = opened.unwrap_or_else(|e| {
		tracing::warn!(%e, "no message history on disk, keeping it in memory");
		Database::open_in_memory().expect("in-memory database")
	});
	Arc::new(Mutex::new(db))
}

#[cfg(test)]
mod tests {
	use teas_store::{ChatKind, NewMessage};

	use super::*;

	fn insert(db: &Database, channel: &str, sender_uid: &str, body: &str) -> i64 {
		db.insert_message(&NewMessage {
			server_uid: "srv",
			kind: ChatKind::Channel,
			target: channel,
			sender_uid,
			sender_name: sender_uid,
			body,
			sent_at: 0,
		})
		.unwrap()
	}

	#[test]
	fn pages_back_through_one_channel() {
		let db = Database::open_in_memory().unwrap();
		let total = HISTORY_PAGE + 50;
		for i in 0..total {
			insert(&db, "1", if i % 2 == 0 { "me" } else { "bob" }, &format!("m{i}"));
			insert(&db, "2", "bob", "other channel");
		}

		let (newest, done) = history_page(&db, "srv", 1, None, Some("me"));
		assert_eq!(newest.len(), HISTORY_PAGE);
		assert!(!done);
		assert_eq!(newest.last().unwrap().body, format!("m{}", total - 1));
		assert!(newest.windows(2).all(|w| w[0].id < w[1].id), "oldest first");
		assert!(newest.iter().all(|m| m.own == (m.sender == "me")));

		let (older, done) = history_page(&db, "srv", 1, Some(newest[0].id), Some("me"));
		assert_eq!(older.len(), 50);
		assert!(done);
		assert_eq!(older[0].body, "m0");
		assert_eq!(older.last().unwrap().body, format!("m{}", 49));
		assert!(older.iter().all(|m| m.body.starts_with('m')), "only channel 1");
	}

	#[test]
	fn other_servers_and_empty_history() {
		let db = Database::open_in_memory().unwrap();
		insert(&db, "1", "me", "hi");
		assert_eq!(history_page(&db, "other", 1, None, None), (Vec::new(), true));
		assert_eq!(history_page(&db, "srv", 9, None, None), (Vec::new(), true));
	}
}
