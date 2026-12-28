//! The Slint front end of Teas.
//!
//! Rust glue maps `teas-client` state into Slint models and UI callbacks into
//! [`teas_client::Action`]s. Updates from the client's background threads are posted to the
//! UI thread with [`slint::invoke_from_event_loop`].
//!
//! Two modes: live (the start screen with bookmarks, then a real server) and a demo with
//! generated data (10 000 messages, a 500-row channel tree) to judge the toolkit.

mod account_ui;
mod actions;
mod audio;
mod bans_ui;
pub mod bbcode;
#[cfg(target_os = "ios")]
mod callkit;
mod channel_ui;
pub mod chat_model;
mod chat_ui;
#[cfg(all(
	feature = "desktop",
	any(target_os = "macos", target_os = "windows", target_os = "linux")
))]
mod desktop;
mod details;
pub mod fake;
mod files_ui;
mod finder;
mod groups_ui;
pub mod highlight;
mod icons;
mod identities_ui;
#[cfg(target_os = "ios")]
mod ios;
mod move_ui;
mod palette;
mod prefs;
mod scot_ui;
mod settings_ui;
mod share_ui;
mod sound_packs;
mod sounds_ui;
mod start;
mod tabs;
mod text_edit;
#[cfg(all(
	feature = "desktop",
	any(target_os = "macos", target_os = "windows", target_os = "linux")
))]
mod tray;
pub mod tree;
mod update_ui;
mod user_audio;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use slint::{
	ComponentHandle, DataTransfer, Model, ModelRc, SharedString, Timer, TimerMode, VecModel,
};
use teas_client::{
	Action, ChannelKind, ChatKey, Client, ClientConfig, ConnectParams, ConnectionId,
	ConnectionStatus, Notification, ServerState, TreeRow,
};

use teas_store::{Database, IdentityId};

use crate::chat_model::{ChatModel, RawMessage};
use crate::fake::Rng;
use crate::tree::{TreeViewState, tree_items};

slint::include_modules!();

/// "0.1.0", or "0.1.0-preview.412-1a2b3c4d" for builds the packaging scripts make from a
/// commit without a release tag (they set `TEAS_BUILD_LABEL`).
pub const VERSION: &str = match option_env!("TEAS_BUILD_LABEL") {
	Some(label) => label,
	None => env!("CARGO_PKG_VERSION"),
};

/// Full git commit SHA embedded by packaging scripts (`TEAS_BUILD_COMMIT`), or empty for
/// local development builds.
pub const COMMIT: &str = match option_env!("TEAS_BUILD_COMMIT") {
	Some(sha) => sha,
	None => "",
};

/// GitHub repository (`owner/name`) checked for desktop updates (`TEAS_UPDATE_REPO`).
pub const UPDATE_REPO: &str = match option_env!("TEAS_UPDATE_REPO") {
	Some(repo) => repo,
	None => teas_client::update::DEFAULT_REPO,
};

/// How to start the UI.
#[derive(Clone, Debug, Default)]
pub struct RunOptions {
	/// Show generated data instead of the start screen.
	pub demo: bool,
	/// Connect to this server right away instead of showing the start screen.
	pub connect: Option<ConnectParams>,
	/// Open the microphone and speakers in live mode.
	pub audio: bool,
	/// Force the single-pane mobile layout on desktop, for testing.
	pub compact: bool,
	/// Show the iOS look in the mobile layout on other systems, for testing.
	pub ios_design: bool,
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
		/// The server tab on screen; `None` on the start screen.
		connection: Option<ConnectionId>,
		store: start::Store,
		_runtime: Arc<tokio::runtime::Runtime>,
	},
}

/// What the chat list shows of the stored history (live mode).
#[derive(Default)]
struct HistoryView {
	/// The chat whose history is loaded.
	chat: Option<ChatKey>,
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
	/// Why the last connection failed, for the start screen.
	last_failure: RefCell<Option<String>>,
	/// A password-protected channel we asked to join, to reopen the prompt if refused.
	pending_join: RefCell<Option<(u64, String)>>,
	/// Open servers in tab order. The one on screen keeps its state in the fields above;
	/// the others are parked.
	tabs: RefCell<Vec<tabs::TabMeta>>,
	parked: RefCell<HashMap<ConnectionId, tabs::Parked>>,
	/// The chats of the tab on screen.
	chats: RefCell<tabs::ChatList>,
	/// Voice (live mode); `None` in the demo.
	audio: RefCell<Option<audio::Audio>>,
	/// The server tab whose whisper list is in use; only one whispers at a time.
	whisper_tab: std::cell::Cell<Option<ConnectionId>>,
	/// Its whisper list for the status bar, shown on every tab.
	whisper_label: RefCell<String>,
	/// The connection that carries our voice, as the client last reported it.
	voice_connection: std::cell::Cell<Option<ConnectionId>>,
	/// The microphone's own mute, which the status bar does not show while the sound is muted.
	mic_muted: std::cell::Cell<bool>,
	settings: RefCell<teas_store::Settings>,
	/// Identities whose security level is being raised, with the target.
	raising: RefCell<HashMap<teas_store::IdentityId, u8>>,
	/// Identity work running on worker threads (see `Ui::in_background`).
	identity_jobs: std::cell::Cell<u32>,
	/// A connection is being prepared on a worker thread (see `Ui::start_connecting`).
	preparing: std::cell::Cell<bool>,
	/// The myTeamSpeak account's sign-in and sync state.
	account_view: RefCell<account_ui::AccountView>,
	/// scot image upload state and in-flight uploads.
	scot: RefCell<scot_ui::ScotView>,
	/// Desktop auto-updater state.
	update: RefCell<update_ui::UpdateView>,
	/// What the import sheet offers, and its rows (with the selection).
	import: RefCell<(Vec<teas_client::ImportCandidate>, Rc<VecModel<ImportItem>>)>,
	/// The sound pack in use, the packs to choose from, and the speech voice.
	sounds: RefCell<sounds_ui::Sounds>,
	/// The palette's commands and the rows shown (indexes into them).
	palette: RefCell<(Vec<palette::Entry>, Vec<usize>)>,
	/// The history finder's rows.
	finder: RefCell<finder::Finder>,
	/// Our screen shares, per server tab.
	sharing: RefCell<HashMap<ConnectionId, share_ui::OwnShare>>,
	/// The screen viewer, while open.
	watching: RefCell<Option<share_ui::Watching>>,
	watch_generation: std::cell::Cell<u64>,
	/// What the share chooser offers, by its index, for the chooser opened as generation .0.
	/// `None` is the main screen, offered when nothing could be listed.
	share_sources: RefCell<(u64, Vec<Option<teas_screen::Target>>)>,
	/// For the viewer in demo mode, which has no runtime otherwise.
	screen_runtime: std::cell::OnceCell<tokio::runtime::Runtime>,
	/// The file browser and the transfers of all tabs.
	files: RefCell<files_ui::Files>,
	/// The channel open in the channel editor; 0 for none or a new one.
	channel_editing: std::cell::Cell<u64>,
	/// The groups and permission sheets.
	groups: RefCell<groups_ui::Groups>,
	/// The ban list sheet.
	bans: RefCell<bans_ui::Bans>,
	/// The channel or user in the details panel; `none` for the server overview.
	details_selection: std::cell::Cell<(DetailsKind, i32)>,
	details_shown: RefCell<Option<details::Shown>>,
	/// Avatars, icons and banners, for all tabs.
	media: RefCell<details::Media>,
	/// A redraw for arrived pictures is scheduled.
	redraw_pending: std::cell::Cell<bool>,
	/// Users' own volumes and mutes, saved by unique id.
	user_audio: RefCell<user_audio::UserAudio>,
	#[cfg(all(
		feature = "desktop",
		any(target_os = "macos", target_os = "windows", target_os = "linux")
	))]
	hotkeys: RefCell<Option<desktop::Hotkeys>>,
	_timers: RefCell<Vec<Timer>>,
	#[cfg(all(
		feature = "desktop",
		any(target_os = "macos", target_os = "windows", target_os = "linux")
	))]
	tray: RefCell<Option<tray::Tray>>,
	#[cfg(target_os = "ios")]
	callkit: RefCell<Option<callkit::CallKit>>,
	/// Client IDs currently speaking on the active CallKit voice connection, newest first.
	#[cfg(target_os = "ios")]
	callkit_talkers: RefCell<Vec<u16>>,
	/// Delays reverting the CarPlay call title after the last talker goes quiet.
	#[cfg(target_os = "ios")]
	callkit_revert_timer: RefCell<Timer>,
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

/// Bridge OS file drag-and-drop events (and right clicks) from winit to Slint.
///
/// Slint's winit backend does not forward `WindowEvent::HoveredFile`,
/// `HoveredFileCancelled` or `DroppedFile` to `DropArea` items yet, so intercept them
/// directly on the window.
#[cfg(all(
	feature = "desktop",
	any(target_os = "macos", target_os = "windows", target_os = "linux")
))]
fn install_winit_event_handler(window: &AppWindow) {
	use slint::winit_030::{
		EventResult, WinitWindowAccessor,
		winit::event::{ElementState, MouseButton, WindowEvent},
	};

	let weak = window.as_weak();
	window.window().on_winit_window_event(move |_slint_window, event| {
		match event {
			WindowEvent::HoveredFile(path) => {
				tracing::debug!(path = %path.display(), "OS file drag hover");
				with_ui(|ui| ui.set_file_drag_hover(true));
			}
			WindowEvent::HoveredFileCancelled => {
				tracing::debug!("OS file drag cancelled");
				with_ui(|ui| ui.set_file_drag_hover(false));
			}
			WindowEvent::DroppedFile(path) => {
				tracing::debug!(path = %path.display(), "OS file dropped");
				with_ui(|ui| ui.queue_os_file_drop(path.clone()));
			}
			// Slint's formatted text swallows right clicks, so the chat has to know about one
			// before Slint handles it (see `ChatActions.right-down`).
			WindowEvent::MouseInput { button: MouseButton::Right, state, .. } => match state {
				ElementState::Pressed => {
					if let Some(w) = weak.upgrade() {
						w.global::<ChatActions>().set_right_down(true);
					}
				}
				ElementState::Released => {
					let _ = weak.upgrade_in_event_loop(|w| {
						w.global::<ChatActions>().set_right_down(false);
					});
				}
			},
			_ => {}
		}
		EventResult::Propagate
	});
}

/// Start the UI and run the event loop until the window closes.
pub fn run(opts: RunOptions) -> anyhow::Result<()> {
	#[cfg(target_os = "ios")]
	callkit::register_scene_delegate();
	let window = AppWindow::new()?;
	window.set_force_compact(opts.compact);
	window.set_ios_design(cfg!(target_os = "ios") || opts.ios_design);
	window.set_app_version(VERSION.into());

	let chat = ChatModel::new(Box::new(fake::demo_image));
	let tree_model = Rc::new(VecModel::default());
	window.set_messages(ModelRc::from(chat.clone() as Rc<dyn Model<Data = MessageItem>>));
	window.set_tree_items(ModelRc::from(tree_model.clone()));

	let mut initial_state = Arc::new(ServerState::default());
	let mut settings = teas_store::Settings::default();
	let mut audio = None;
	let backend = match opts.demo {
		true => {
			let mut rng = Rng::new(42);
			let n = opts.demo_messages.max(1) as i64;
			// Start with the newest 2000; older pages load as the user scrolls up.
			let first_page = n.min(2000);
			let state = fake::server(opts.demo_tree_rows, &mut rng);
			chat.replace(fake::messages(first_page as usize, n, &mut rng));
			initial_state = Arc::new(state);
			// So the share button and stream cards can be tried.
			settings.screen_share.server = "screen.example.org".into();
			Backend::Demo { rng, next_id: n, oldest_allowed: 0 }
		}
		false => {
			let runtime = Arc::new(tokio::runtime::Runtime::new()?);
			let store = start::Store::open(opts.data_dir.as_deref());
			settings = store.load_settings();
			let history = settings.privacy.store_history.then(|| store.db.clone());
			let (voice, voice_io, packets) = audio::Audio::new();
			let config = ClientConfig {
				store: history,
				audio: Some(voice_io),
				audio_packets: Some(packets),
			};
			audio = Some(voice);
			let client = Client::new(runtime.handle().clone(), config);
			let mut notifications = client.subscribe();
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
			Backend::Live { client, connection: None, store, _runtime: runtime }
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
		last_failure: RefCell::new(None),
		pending_join: RefCell::new(None),
		tabs: RefCell::new(Vec::new()),
		parked: RefCell::new(HashMap::new()),
		chats: RefCell::new(tabs::ChatList::default()),
		audio: RefCell::new(audio),
		whisper_tab: std::cell::Cell::new(None),
		whisper_label: RefCell::default(),
		voice_connection: std::cell::Cell::new(None),
		mic_muted: std::cell::Cell::new(false),
		settings: RefCell::new(settings),
		raising: RefCell::default(),
		identity_jobs: std::cell::Cell::new(0),
		preparing: std::cell::Cell::new(false),
		account_view: RefCell::default(),
		scot: RefCell::default(),
		update: RefCell::default(),
		import: RefCell::new((Vec::new(), Rc::new(VecModel::default()))),
		sounds: RefCell::default(),
		palette: RefCell::default(),
		finder: RefCell::default(),
		sharing: RefCell::default(),
		watching: RefCell::default(),
		watch_generation: std::cell::Cell::new(0),
		share_sources: RefCell::default(),
		screen_runtime: std::cell::OnceCell::new(),
		files: RefCell::default(),
		channel_editing: std::cell::Cell::new(0),
		groups: RefCell::new(groups_ui::Groups::default()),
		bans: RefCell::default(),
		details_selection: std::cell::Cell::new((DetailsKind::None, 0)),
		details_shown: RefCell::default(),
		media: RefCell::default(),
		redraw_pending: std::cell::Cell::new(false),
		user_audio: RefCell::default(),
		#[cfg(all(
			feature = "desktop",
			any(target_os = "macos", target_os = "windows", target_os = "linux")
		))]
		hotkeys: RefCell::new(None),
		_timers: RefCell::new(Vec::new()),
		#[cfg(all(
			feature = "desktop",
			any(target_os = "macos", target_os = "windows", target_os = "linux")
		))]
		tray: RefCell::new(None),
		#[cfg(target_os = "ios")]
		callkit: RefCell::new(if opts.demo { None } else { callkit::CallKit::new() }),
		#[cfg(target_os = "ios")]
		callkit_talkers: RefCell::new(Vec::new()),
		#[cfg(target_os = "ios")]
		callkit_revert_timer: RefCell::new(Timer::default()),
	});
	UI.with(|u| *u.borrow_mut() = Some(ui.clone()));

	ui.connect_callbacks(&window);
	ui.connect_identity_callbacks(&window);
	ui.connect_account_callbacks(&window);
	ui.connect_scot_callbacks(&window);
	ui.connect_update_callbacks(&window);
	ui.connect_files_callbacks(&window);
	ui.connect_finder_callbacks(&window);
	ui.connect_chat_callbacks(&window);
	ui.connect_text_edit_callbacks(&window);
	#[cfg(all(
		feature = "desktop",
		any(target_os = "macos", target_os = "windows", target_os = "linux")
	))]
	install_winit_event_handler(&window);
	#[cfg(target_os = "ios")]
	ios::install_ios_event_handler(&window);
	ui.chat.set_preview_requester(Box::new(|url| {
		// Rows render while the model is borrowed: ask from the event loop.
		let url = url.to_string();
		Timer::single_shot(Duration::ZERO, move || with_ui(|ui| ui.request_preview(url)));
	}));
	if opts.demo {
		ui.chat.set_previews_enabled(true);
	}
	ui.init_files();
	ui.refresh_tree();
	ui.set_status(|s| {
		if matches!(*ui.backend.borrow(), Backend::Demo { .. }) {
			s.link = LinkState::Connected;
			s.link_text = "Demo".into();
			s.server = ui.state.borrow().name.as_str().into();
			s.channel = "Lobby".into();
			s.ping = 23;
		}
	});
	if !opts.demo {
		ui.init_settings(opts.audio, opts.connect.is_none());
		ui.refresh_identities();
		ui.fill_identity_levels();
		ui.init_account();
		ui.init_scot();
		ui.init_updates();
		ui.init_sounds();
		ui.refresh_sound_events();
	}
	if opts.demo {
		let own = ui.state.borrow().own_channel();
		if let Some(own) = own {
			ui.show_chat(ChatKey::Channel(own));
		}
	} else {
		match opts.connect.clone() {
			Some(mut params) => {
				ui.start_connecting(move |s| {
					let (key, identity) = s.default_identity()?;
					params.identity = Some(key);
					if params.nickname.is_empty() {
						params.nickname = s.nickname_for(identity);
					}
					let label = params.address.clone();
					Ok((params, identity, label))
				});
			}
			None => ui.show_start(None),
		}
		ui.load_password_flags();
	}
	ui.start_timers();
	ui.clear_details();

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
		// TEAS_SNAPSHOT_SIZE=390x844 pictures the window at that size, such as a phone's.
		if let Some((w, h)) = std::env::var("TEAS_SNAPSHOT_SIZE").ok().and_then(|s| {
			let (w, h) = s.split_once('x')?;
			Some((w.parse::<f32>().ok()?, h.parse::<f32>().ok()?))
		}) {
			window.window().set_size(slint::LogicalSize::new(w, h));
		}
		let delay = std::env::var("TEAS_SNAPSHOT_DELAY_MS")
			.ok()
			.and_then(|v| v.parse().ok())
			.unwrap_or(2000);
		// TEAS_SNAPSHOT_SELECT=client (or self, channel) selects the first other user (or
		// ourselves, the first channel) first; TEAS_SNAPSHOT_ACTIONS=whisper,mute then applies
		// those actions to it, to picture the details panel, the markers and the sheets
		// (edit, delete, subchannel, files, transfers for channels; description for ourselves).
		if let Ok(select) = std::env::var("TEAS_SNAPSHOT_SELECT") {
			let actions = std::env::var("TEAS_SNAPSHOT_ACTIONS").unwrap_or_default();
			Timer::single_shot(Duration::from_millis(delay / 2), move || {
				with_ui(|ui| {
					let found = {
						let state = ui.state.borrow();
						ui.rows.borrow().iter().enumerate().find_map(|(i, row)| match *row {
							TreeRow::Client { id, .. }
								if (select == "client" && id != state.own_client)
									|| (select == "self" && id == state.own_client) =>
							{
								Some((i, i32::from(id)))
							}
							TreeRow::Channel { id, .. }
								if select == "channel"
									&& state.channels[&id].kind == ChannelKind::Normal =>
							{
								Some((i, id as i32))
							}
							_ => None,
						})
					};
					let Some((index, id)) = found else { return };
					let channel = select == "channel";
					for action in actions.split(',').filter(|a| !a.is_empty()) {
						let action = match (action, channel) {
							("whisper", false) => UserAction::Whisper,
							("whisper", true) => UserAction::WhisperChannel,
							("mute", _) => UserAction::MuteLocal,
							("poke", _) => UserAction::Poke,
							("ban", _) => UserAction::Ban,
							("edit", true) => UserAction::EditChannel,
							("delete", true) => UserAction::DeleteChannel,
							("subchannel", true) => UserAction::CreateChannel,
							("description", false) => UserAction::EditDescription,
							("other-description", false) => UserAction::EditClientDescription,
							("groups", false) => UserAction::ClientGroups,
							("permissions", false) => UserAction::ClientPermissions,
							("permissions", true) => UserAction::ChannelPermissions,
							("files", true) => UserAction::BrowseFiles,
							("transfers", true) => {
								ui.user_action(UserAction::BrowseFiles, id);
								ui.demo_transfers();
								continue;
							}
							_ => continue,
						};
						ui.user_action(action, id);
					}
					// Actions may have changed the rows; find the target again.
					let index = ui
						.rows
						.borrow()
						.iter()
						.position(|r| match *r {
							TreeRow::Client { id: c, .. } => !channel && i32::from(c) == id,
							TreeRow::Channel { id: c, .. } => channel && c as i32 == id,
						})
						.unwrap_or(index) as i32;
					if let Some(w) = ui.window() {
						w.set_selected_tree_index(index);
					}
					ui.show_details(index);
				});
			});
		}
		// TEAS_SNAPSHOT_PAGE=2 shows that page of the phone layout (see `AppWindow.page`).
		if let Some(page) = std::env::var("TEAS_SNAPSHOT_PAGE").ok().and_then(|v| v.parse().ok()) {
			let weak = window.as_weak();
			Timer::single_shot(Duration::from_millis(delay / 2), move || {
				if let Some(w) = weak.upgrade() {
					w.set_page(page);
				}
			});
		}
		// TEAS_SNAPSHOT_OPEN=identities (or import, export, share, palette:query) opens that
		// part of settings or shows it.
		if let Ok(what) = std::env::var("TEAS_SNAPSHOT_OPEN") {
			Timer::single_shot(Duration::from_millis(delay / 2), move || {
				with_ui(|ui| ui.snapshot_open(&what));
			});
		}
		// TEAS_SNAPSHOT_DRAG=x1,y1,x2,y2 drags the mouse from one point to the other, to
		// picture selected text; TEAS_SNAPSHOT_CLICK=x,y then right-clicks there, for menus.
		let points = |name| -> Vec<f32> {
			let v = std::env::var(name).unwrap_or_default();
			v.split(',').filter_map(|n| n.parse().ok()).collect()
		};
		let (drag, click) = (points("TEAS_SNAPSHOT_DRAG"), points("TEAS_SNAPSHOT_CLICK"));
		let pointer = window.as_weak();
		Timer::single_shot(Duration::from_millis(delay / 2), move || {
			use slint::platform::{PointerEventButton as Button, WindowEvent as Event};
			let Some(w) = pointer.upgrade() else { return };
			let at = |x, y| slint::LogicalPosition::new(x, y);
			if let [x1, y1, x2, y2] = drag[..] {
				let (from, to) = (at(x1, y1), at(x2, y2));
				w.window().dispatch_event(Event::PointerMoved { position: from });
				w.window()
					.dispatch_event(Event::PointerPressed { position: from, button: Button::Left });
				w.window().dispatch_event(Event::PointerMoved { position: to });
				w.window()
					.dispatch_event(Event::PointerReleased { position: to, button: Button::Left });
			}
			if let [x, y] = click[..] {
				let position = at(x, y);
				// As the winit hook does for real clicks.
				w.global::<ChatActions>().set_right_down(true);
				w.window().dispatch_event(Event::PointerMoved { position });
				w.window()
					.dispatch_event(Event::PointerPressed { position, button: Button::Right });
				w.window()
					.dispatch_event(Event::PointerReleased { position, button: Button::Right });
			}
		});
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
	with_ui(|ui| ui.flush_user_audio());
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
		self.sync_tray();
	}

	/// Show whether the microphone and the sound are muted. The microphone is also off
	/// while the sound is (see `VoiceState::mic_off`), and returns to its own setting after.
	fn show_muted(&self, mic: bool, sound: bool) {
		self.mic_muted.set(mic);
		self.set_status(|s| {
			s.input_muted = mic || sound;
			s.output_muted = sound;
		});
	}

	fn refresh_tree(&self) {
		self.refresh_move_hint();
		let (items, rows) = {
			let state = self.state.borrow();
			let media = self.media.borrow();
			tree_items(&state, &self.view.borrow(), &media.for_server(&state.uid))
		};
		// While a user is dragged, rows coming or going would rebuild the list and with it
		// the row the drag started on; hold such changes back until the drop.
		let dragging = self.view.borrow().moving.as_ref().is_some_and(|m| m.dragging);
		if !dragging || items.len() == self.tree_model.row_count() {
			tree::update_model(&self.tree_model, items);
			*self.rows.borrow_mut() = rows;
		}
		self.want_pictures();

		let (online, me) = {
			let state = self.state.borrow();
			let me = state
				.clients
				.get(&state.own_client)
				.map(|c| (c.name.clone(), c.away_message.is_some()));
			(state.clients.len(), me)
		};
		self.prune_whisper();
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
		self.refresh_channel_editor();
	}

	fn request_preview(&self, url: String) {
		tracing::debug!(%url, "link preview requested");
		if self.is_live() {
			self.dispatch(Action::FetchLinkPreview { url });
		} else {
			let preview = fake::preview(&url);
			self.chat.preview_ready(&url, preview);
		}
	}

	fn dispatch(&self, action: Action) {
		if let Backend::Live { client, .. } = &*self.backend.borrow() {
			client.dispatch(action);
		}
	}

	fn connection(&self) -> ConnectionId {
		match &*self.backend.borrow() {
			// Actions for a connection that does not exist are ignored by the client.
			Backend::Live { connection, .. } => connection.unwrap_or(ConnectionId(u64::MAX)),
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
		w.on_tree_select(cb!(|ui, index| ui.tree_clicked(index)));
		w.on_details_clear(cb!(|ui| ui.clear_details()));
		w.on_details_select_client(cb!(|ui, id| ui.select_member(id)));
		w.on_join_channel(cb!(|ui, id| ui.join(id as u64)));
		w.on_client_drag_data(|id| {
			DataTransfer::from(SharedString::from(format!("teas-client:{id}")))
		});
		w.on_client_dropped(cb!(|ui, data, channel| ui.dropped_on_channel(&data, channel as u64)));
		w.on_send_message(cb!(|ui, text| ui.send(text.to_string())));
		w.on_load_older(cb!(|ui| ui.load_older()));
		w.on_link_clicked(cb!(|ui, url| ui.link_clicked(&url)));
		w.on_screen_close(cb!(|ui| ui.close_screen()));
		w.on_screen_select(cb!(|ui, session| ui.screen_select(&session)));
		w.on_screen_open_browser(cb!(|ui| ui.screen_open_browser()));
		w.on_share_source(cb!(|ui, index| ui.share_source(index)));
		w.on_share_chooser_closed(cb!(|ui| ui.share_chooser_closed()));
		w.on_files_dropped(cb!(|ui, data| ui.handle_chat_drop(data)));
		w.on_toggle_mic(cb!(|ui| {
			let status = ui.window().map(|w| w.get_status()).unwrap_or_default();
			let muted = !status.input_muted;
			if status.output_muted {
				// The microphone is off because the sound is: talking needs both.
				ui.dispatch(Action::SetOutputMuted(false));
			}
			ui.show_muted(muted, false);
			ui.dispatch(Action::SetInputMuted(muted));
			ui.local_sound(if muted { "SOUND_CAPTURE_MUTED" } else { "SOUND_CAPTURE_UNMUTED" });
			ui.sync_tray();
		}));
		w.on_toggle_speakers(cb!(|ui| {
			let muted = !ui.window().map(|w| w.get_status().output_muted).unwrap_or(false);
			ui.show_muted(ui.mic_muted.get(), muted);
			ui.dispatch(Action::SetOutputMuted(muted));
			ui.local_sound(if muted { "SOUND_PLAYBACK_MUTED" } else { "SOUND_PLAYBACK_UNMUTED" });
		}));
		w.on_toggle_away(cb!(|ui| {
			let away = !ui.window().map(|w| w.get_status().away).unwrap_or(false);
			ui.set_away(away);
		}));
		w.on_disconnect(cb!(|ui| ui.leave_server()));
		w.on_back_to_start(cb!(|ui| ui.leave_server()));
		w.on_close_active_tab(cb!(|ui| ui.leave_server()));
		w.on_select_tab(cb!(|ui, id| ui.activate(ConnectionId(id as u64))));
		w.on_close_tab(cb!(|ui, id| ui.close_tab(ConnectionId(id as u64), true)));
		w.on_new_tab(cb!(|ui| ui.show_start(None)));
		w.on_select_chat(cb!(|ui, index| ui.select_chat(index)));
		w.on_close_chat(cb!(|ui, index| ui.close_chat(index)));
		w.on_message_client(cb!(|ui, id| ui.message_client(id as u16)));
		w.on_reconnect(cb!(|ui| {
			ui.dispatch(Action::Reconnect { connection: ui.connection() });
		}));
		w.on_quick_connect(cb!(|ui, address, nickname, password| {
			let (address, nickname, password) =
				(address.to_string(), nickname.to_string(), password.to_string());
			ui.start_connecting(move |s| {
				let (params, identity) = s.quick_params(&address, &nickname, &password)?;
				Ok((params, identity, address))
			});
		}));
		w.on_connect_recent(cb!(|ui, address| {
			let nickname = ui.window().map(|w| w.get_quick_nickname()).unwrap_or_default();
			let (address, nickname) = (address.to_string(), nickname.to_string());
			ui.start_connecting(move |s| {
				let (params, identity) = s.quick_params(&address, &nickname, "")?;
				Ok((params, identity, address))
			});
		}));
		w.on_connect_bookmark(cb!(|ui, id| {
			ui.start_connecting(move |s| s.bookmark_params(i64::from(id)));
		}));
		w.on_new_bookmark(cb!(|ui, address| {
			if let (Some(draft), Some(w)) =
				(ui.with_store(|s| s.draft(None, &address)), ui.window())
			{
				ui.refresh_identities();
				ui.select_draft_identity(draft.identity_id);
				w.set_draft(draft);
				w.set_editing(true);
			}
		}));
		w.on_edit_bookmark(cb!(|ui, id| {
			let draft = ui.with_store(|s| s.draft(Some(i64::from(id)), ""));
			if let (Some(draft), Some(w)) = (draft, ui.window()) {
				ui.refresh_identities();
				ui.select_draft_identity(draft.identity_id);
				w.set_draft(draft);
				w.set_editing(true);
			}
		}));
		// Saving and deleting may write the server password to the keychain.
		w.on_save_bookmark(cb!(|ui, draft| {
			if let Some(w) = ui.window() {
				w.set_editing(false);
			}
			ui.store_in_background(
				move |s| s.save(&draft),
				|ui, result| {
					if let Err(e) = result {
						tracing::warn!(%e, "cannot save the bookmark");
						if let Some(w) = ui.window() {
							w.set_start_notice(format!("Cannot save the bookmark: {e:#}").into());
						}
					}
					ui.refresh_start();
				},
			);
		}));
		w.on_delete_bookmark(cb!(|ui, id| {
			if let Some(w) = ui.window() {
				w.set_editing(false);
			}
			ui.store_in_background(
				move |s| s.delete(i64::from(id)),
				|ui, result| {
					if let Err(e) = result {
						tracing::warn!(%e, "cannot delete the bookmark");
					}
					ui.refresh_start();
				},
			);
		}));
		w.on_join_with_password(cb!(|ui, channel, password| {
			if password.is_empty() {
				if let Some(w) = ui.window() {
					w.set_password_error("Enter the password, or cancel.".into());
				}
				return;
			}
			if let Some(w) = ui.window() {
				w.set_asking_password(false);
				*ui.pending_join.borrow_mut() =
					Some((channel as u64, w.get_password_channel().into()));
			}
			ui.switch_channel(channel as u64, Some(password.to_string()));
		}));
		w.on_user_volume(cb!(|ui, id, percent| {
			let client = id as u16;
			ui.view.borrow_mut().volumes.insert(client, percent);
			ui.dispatch(Action::SetUserVolume {
				connection: ui.connection(),
				client,
				volume: percent / 100.0,
			});
			ui.save_user_audio(client, false);
			ui.refresh_details();
		}));
		w.on_push_to_talk(cb!(|ui, pressed| ui.push_to_talk(pressed)));
		w.on_settings_changed(cb!(|ui| ui.on_settings_changed()));
		w.on_open_settings(cb!(|ui| ui.open_settings()));
		w.on_first_run_done(cb!(|ui| ui.finish_first_run()));
		w.on_describe_key(|text, ctrl, alt, shift, meta| {
			prefs::describe_key(&text, ctrl, alt, shift, meta).into()
		});
		w.on_user_action(cb!(|ui, action, id| ui.user_action(action, id)));
		w.on_save_channel(cb!(|ui, draft| ui.save_channel(draft)));
		w.on_client_server_group_toggled(cb!(|ui, id, on| ui.client_server_group_toggled(id, on)));
		w.on_client_channel_group_chosen(cb!(|ui, id| ui.client_channel_group_chosen(id)));
		w.on_groups_tab_changed(cb!(|ui, tab| ui.groups_tab_changed(tab)));
		w.on_group_select(cb!(|ui, id| ui.group_select(id)));
		w.on_group_remove_member(cb!(|ui, member| ui.group_remove_member(member)));
		w.on_groups_closed(cb!(|ui| ui.groups_closed()));
		w.on_bans_refresh(cb!(|ui| ui.bans_refresh()));
		w.on_bans_filter(cb!(|ui| ui.render_bans()));
		w.on_bans_unban(cb!(|ui, item| ui.bans_unban(item)));
		w.on_bans_closed(cb!(|ui| ui.bans_closed()));
		w.on_perm_scope_changed(cb!(|ui, scope| ui.perm_scope_changed(scope)));
		w.on_perm_filter(cb!(|ui| ui.refresh_permissions()));
		w.on_perm_set_value(cb!(|ui, id, text| ui.perm_set_value(id, &text)));
		w.on_perm_set_flag(cb!(|ui, id, flag, on| ui.perm_set_flag(id, flag, on)));
		w.on_perm_set_grant(cb!(|ui, id, text| ui.perm_set_grant(id, &text)));
		w.on_perm_remove(cb!(|ui, id| ui.perm_remove(id)));
		w.on_permissions_closed(cb!(|ui| ui.permissions_closed()));
		w.on_open_palette(cb!(|ui| ui.open_palette()));
		w.on_toggle_screen_share(cb!(|ui| ui.toggle_screen_share()));
		w.on_sound_test(cb!(|ui| ui.sound_test()));
		w.on_sound_add_pack(cb!(|ui| ui.add_sound_pack()));
		w.on_sound_event_toggled(cb!(|ui, name, on| ui.set_sound_event_muted(&name, !on)));
		w.on_palette_filter(cb!(|ui, query| ui.palette_filter(&query)));
		w.on_palette_run(cb!(|ui, row| ui.palette_run(row)));
		w.on_prompt_confirmed(cb!(|ui, action, id, text, choice| {
			ui.prompt_confirmed(action, id, &text, choice)
		}));
		w.on_panes_resized(|_, _| {});
	}

	fn set_away(&self, away: bool) {
		self.local_sound(if away { "STATUS_SET_AWAY" } else { "STATUS_SET_PRESENT" });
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

	/// Join a channel, asking for its password first if it has one.
	fn join(&self, channel: u64) {
		let (locked, name, here) = {
			let state = self.state.borrow();
			let Some(ch) = state.channels.get(&channel) else { return };
			(ch.has_password, ch.name.clone(), state.own_channel() == Some(channel))
		};
		if here {
			return;
		}
		if locked {
			if let Some(w) = self.window() {
				w.set_password_channel_id(channel as i32);
				w.set_password_channel(name.into());
				w.set_password_error(SharedString::new());
				w.set_asking_password(true);
			}
			return;
		}
		self.switch_channel(channel, None);
	}

	fn switch_channel(&self, channel: u64, password: Option<String>) {
		if matches!(*self.backend.borrow(), Backend::Live { .. }) {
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

	/// Run `work` with the store on a worker thread, then `done` on the UI thread. Use it for
	/// everything that reads or writes the keychain: macOS may wait there for the user (a
	/// permission prompt, a locked keychain), and the window must not freeze meanwhile.
	/// Nothing happens in the demo.
	fn store_in_background<T: Send + 'static>(
		&self,
		work: impl FnOnce(&start::Store) -> T + Send + 'static,
		done: impl FnOnce(&Ui, T) + Send + 'static,
	) {
		let Some(store) = self.with_store(|s| s.clone()) else { return };
		std::thread::Builder::new()
			.name("store".into())
			.spawn(move || {
				let result = work(&store);
				let _ = slint::invoke_from_event_loop(move || with_ui(|ui| done(ui, result)));
			})
			.expect("spawn a thread");
	}

	/// Gather what a connection needs (its identity's key, a saved password) on a worker
	/// thread, then open it in a new tab. Clicks while one is being prepared are ignored.
	fn start_connecting(
		&self,
		prepare: impl FnOnce(&start::Store) -> anyhow::Result<(ConnectParams, IdentityId, String)>
		+ Send
		+ 'static,
	) {
		if self.preparing.replace(true) {
			return;
		}
		self.store_in_background(prepare, |ui, result| {
			ui.preparing.set(false);
			match result {
				Ok((params, identity, label)) => ui.open_connection(params, Some(identity), label),
				Err(e) => ui.show_start(Some(format!("Cannot connect: {e:#}"))),
			}
		});
	}

	/// Find out which bookmarks have a saved password (keychain, so on a worker thread).
	fn load_password_flags(&self) {
		self.store_in_background(
			|s| s.load_password_flags(),
			|ui, changed| {
				if changed {
					ui.refresh_start();
				}
			},
		);
	}

	fn with_store<R>(&self, f: impl FnOnce(&start::Store) -> R) -> Option<R> {
		match &*self.backend.borrow() {
			Backend::Live { store, .. } => Some(f(store)),
			Backend::Demo { .. } => None,
		}
	}

	/// Refresh the start screen's lists after a bookmark change.
	fn refresh_start(&self) {
		let Some(w) = self.window() else { return };
		if let Some((sections, count, recent)) = self.with_store(|s| {
			let items = s.items();
			(start::sections(&items), items.len(), s.recent())
		}) {
			w.set_bookmark_sections(ModelRc::new(VecModel::from(sections)));
			w.set_bookmark_count(count as i32);
			w.set_recent_servers(ModelRc::new(VecModel::from(recent)));
		}
		self.refresh_account();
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
		let own = self.state.borrow().own_channel();
		self.on_own_channel(own);
	}

	fn update_channel_title(&self) {
		let state = self.state.borrow();
		let name = state
			.own_channel()
			.and_then(|c| state.channels.get(&c))
			.map(|c| c.name.clone())
			.unwrap_or_default();
		let server = state.name.clone();
		drop(state);
		self.set_status(|s| {
			s.channel = name.into();
			s.server = server.into();
		});
	}

	fn send(&self, text: String) {
		if matches!(*self.backend.borrow(), Backend::Live { .. }) {
			match self.message_target() {
				Ok(target) => self.dispatch(Action::SendMessage {
					connection: self.connection(),
					target,
					text,
				}),
				Err(why) => self.push_local("Teas", why),
			}
			return;
		}
		{
			let id = self.next_demo_id();
			self.chat.push(RawMessage {
				id,
				sender: "You".into(),
				sender_uid: String::new(),
				body: text,
				sent_at: now_ms(),
				own: true,
				event: false,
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
			sender_uid: String::new(),
			body,
			sent_at: now_ms(),
			own: false,
			event: false,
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

	/// Live mode: replace the chat with the newest page of a chat's stored history.
	fn show_history(&self, chat: Option<ChatKey>) {
		*self.history.borrow_mut() = HistoryView { chat, ..Default::default() };
		let page = self.history_page(None);
		self.history.borrow_mut().newest = page.last().map_or(0, |m| m.id);
		self.chat.replace(page);
		self.bump_chat();
	}

	/// Up to [`HISTORY_PAGE`] stored messages of the shown channel older than `before`,
	/// oldest first. Marks the history exhausted when fewer come back.
	fn history_page(&self, before: Option<i64>) -> Vec<RawMessage> {
		let Backend::Live { store, .. } = &*self.backend.borrow() else { return Vec::new() };
		let mut view = self.history.borrow_mut();
		let Some(chat) = view.chat.clone() else { return Vec::new() };
		if view.exhausted {
			return Vec::new();
		}
		let state = self.state.borrow();
		let own_uid = state.clients.get(&state.own_client).map(|c| c.uid.clone());
		let (page, exhausted) =
			history_page(&store.db.lock().unwrap(), &state.uid, &chat, before, own_uid.as_deref());
		view.exhausted = exhausted;
		page
	}

	fn start_timers(self: &Rc<Self>) {
		let mut timers = self._timers.borrow_mut();

		// Level meters in settings and first-run setup.
		let weak = Rc::downgrade(self);
		let t = Timer::default();
		t.start(TimerMode::Repeated, Duration::from_millis(50), move || {
			if let Some(ui) = weak.upgrade() {
				ui.poll_level();
			}
		});
		timers.push(t);

		// Global shortcuts; push to talk needs a short delay.
		#[cfg(all(
			feature = "desktop",
			any(target_os = "macos", target_os = "windows", target_os = "linux")
		))]
		{
			let weak = Rc::downgrade(self);
			let t = Timer::default();
			t.start(TimerMode::Repeated, Duration::from_millis(15), move || {
				if let Some(ui) = weak.upgrade() {
					ui.poll_hotkeys();
				}
			});
			timers.push(t);
		}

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
			tray::TrayCommand::ToggleSpeakers => w.invoke_toggle_speakers(),
			tray::TrayCommand::SetAway(away) => self.set_away(away),
			tray::TrayCommand::Show => {
				let _ = w.show();
			}
			tray::TrayCommand::Settings => {
				let _ = w.show();
				self.open_settings();
			}
			tray::TrayCommand::Quit => {
				if let Backend::Live { client, .. } = &*self.backend.borrow() {
					for tab in self.tabs.borrow().iter() {
						client.dispatch(Action::Disconnect { connection: tab.id, message: None });
					}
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
			let s = w.get_status();
			let status = match (s.server.is_empty(), s.channel.is_empty()) {
				(true, _) => s.link_text.to_string(),
				(false, true) => format!("{} · {}", s.server, s.link_text),
				(false, false) => format!("{} › {}", s.server, s.channel),
			};
			t.sync(tray::TrayState {
				status,
				mic_muted: s.input_muted,
				speakers_muted: s.output_muted,
				away: s.away,
			});
		}
	}

	fn on_notification(&self, n: Notification) {
		// Identities belong to the tab whatever is on screen.
		match &n {
			Notification::IdentityCreated { connection, export, .. } => {
				// Only when connecting without an identity (not done from the UI): keep it.
				if self.tab_identity(*connection).is_none() {
					let (connection, export) = (*connection, export.clone());
					self.store_in_background(
						move |s| s.identities.import("Default", &export),
						move |ui, result| {
							match result {
								Ok(info) => ui.set_tab_identity(connection, info.id),
								Err(e) => tracing::warn!(%e, "cannot save the new identity"),
							}
							ui.refresh_identities();
						},
					);
				}
				return;
			}
			Notification::IdentityUpgraded { connection, export, .. } => {
				if let Some(id) = self.tab_identity(*connection) {
					let export = export.clone();
					self.store_in_background(
						move |s| s.identities.update_from_connection(id, &export),
						|ui, result| {
							if let Err(e) = result {
								tracing::warn!(%e, "cannot save the raised security level");
							}
							ui.refresh_identities();
						},
					);
				}
				return;
			}
			_ => {}
		}
		// Sounds are for every tab.
		if let Notification::Sound(event) = &n {
			self.sound(event);
			return;
		}
		// File lists and transfers know their tab themselves.
		if self.on_files_notification(&n) {
			return;
		}
		// So do permission and member lists.
		match n {
			Notification::PermissionDefinitions { connection, list } => {
				return self.on_permission_definitions(connection, list);
			}
			Notification::Permissions { connection, target, values } => {
				return self.on_permissions(connection, target, values);
			}
			Notification::GroupMembers { connection, kind, group, members } => {
				if self.active_tab() == Some(connection) {
					self.show_members(kind, group, members);
				}
				return;
			}
			Notification::Bans { connection, bans } => return self.on_bans(connection, bans),
			_ => {}
		}
		if let Notification::CommandFailed { connection, what, error } = &n
			&& what == "remove the ban"
		{
			self.on_unban_failed(*connection, error);
		}
		// Pictures are cached for all tabs.
		if let Notification::Avatar { hash, data, .. } = &n {
			self.on_avatar(hash.clone(), data.clone());
			return;
		}
		if let Notification::Icon { connection, icon, data } = &n {
			if let Some(server) = self.server_uid(*connection) {
				self.on_icon(server, *icon, data.clone());
			}
			return;
		}
		if let Notification::State { connection, state } = &n {
			self.screen_share_state(*connection, state);
			self.restore_user_audio(*connection, state);
			#[cfg(target_os = "ios")]
			self.callkit_on_state(*connection, state);
		}
		#[cfg(target_os = "ios")]
		if let Notification::Talking { connection, client, talking } = &n {
			self.callkit_on_talking(*connection, *client, *talking);
		}
		#[cfg(target_os = "ios")]
		if let Notification::Status { connection, status } = &n
			&& let Some(ck) = self.callkit.borrow().as_ref()
		{
			ck.on_status(*connection, status);
		}
		// A new session forgets everyone's volume in the mixer; apply the saved ones again.
		if let Notification::Status {
			connection,
			status: ConnectionStatus::Connecting | ConnectionStatus::Reconnecting { .. },
		} = &n
		{
			self.forget_user_audio(*connection);
		}
		// Notifications for other tabs update their parked state; closed tabs are ignored.
		if let Some(c) = n.connection()
			&& let Backend::Live { connection, .. } = &*self.backend.borrow()
			&& *connection != Some(c)
		{
			if self.is_parked(c) {
				self.on_parked(c, n);
			}
			return;
		}
		match n {
			Notification::Status { connection, status } => {
				if status == ConnectionStatus::Disconnected {
					self.close_tab(connection, false);
					return;
				}
				if let ConnectionStatus::Failed { reason } = &status {
					*self.last_failure.borrow_mut() = Some(reason.clone());
				}
				let (link, text) = link_text(&status);
				self.set_status(|s| {
					s.link = link;
					s.link_text = text.into();
				});
				self.refresh_tabs();
			}
			Notification::State { state, .. } => {
				let channel = state.own_channel();
				let joined =
					matches!(&*self.pending_join.borrow(), Some((c, _)) if Some(*c) == channel);
				if joined {
					*self.pending_join.borrow_mut() = None;
				}
				*self.state.borrow_mut() = state;
				self.refresh_tree();
				self.refresh_groups_ui();
				self.update_channel_title();
				self.on_own_channel(channel);
				self.refresh_tabs();
			}
			Notification::Message { chat, message, .. } => self.on_message(chat, message),
			Notification::Talking { client, talking, .. } => {
				let changed = {
					let mut v = self.view.borrow_mut();
					if talking { v.talking.insert(client) } else { v.talking.remove(&client) }
				};
				if changed {
					self.refresh_tree();
				}
			}
			Notification::OwnTalking { talking } => {
				self.set_status(|s| s.talking = talking);
				let changed =
					std::mem::replace(&mut self.view.borrow_mut().own_talking, talking) != talking;
				if changed {
					self.refresh_tree();
				}
			}
			Notification::Poke { from_name, text, .. } => {
				self.push_local("Poke", format!("[b]{from_name}[/b] poked you: {text}"));
				self.notify(settings_ui::Notify::Poke, format!("{from_name} poked you"), text);
			}
			Notification::CommandFailed { what, error, .. }
				if what == "switch channel" && self.pending_join.borrow().is_some() =>
			{
				// Most likely the wrong password: ask again, with the server's answer.
				let (channel, name) = self.pending_join.borrow_mut().take().unwrap_or_default();
				if let Some(w) = self.window() {
					w.set_password_channel_id(channel as i32);
					w.set_password_channel(name.into());
					let text = if error.contains("InvalidPassword") {
						"Wrong password. Try again, or ask the channel admin.".to_string()
					} else {
						format!("The server refused: {error}")
					};
					w.set_password_error(text.into());
					w.set_asking_password(true);
				}
			}
			Notification::CommandFailed { what, error, .. } => {
				self.local_sound(if error.contains("Permission") {
					"SERVER_INSUFFICIENT_PERMISSIONS"
				} else {
					"SERVER_ERROR"
				});
				let text = if error.contains("Permission") {
					format!("Could not {what}: you do not have the permission on this server.")
				} else {
					format!("{what} failed: {error}")
				};
				self.push_local(
					"Teas",
					format!("[color=#d63939]{}[/color]", bbcode::escape(&text)),
				);
			}
			Notification::Voice(v) => {
				#[cfg(target_os = "ios")]
				let prev_conn = self.voice_connection.get();
				self.voice_connection.set(v.connection);
				self.show_muted(v.input_muted, v.output_muted);
				#[cfg(target_os = "ios")]
				{
					if v.connection != prev_conn || v.phase == teas_client::VoicePhase::Idle {
						self.callkit_talkers.borrow_mut().clear();
						self.callkit_revert_timer.borrow().stop();
					}
					if let Some(ck) = self.callkit.borrow().as_ref() {
						let (handle, label, server_name, connected) = v
							.connection
							.map(|c| {
								let (label, server) = self.callkit_display(c);
								(self.callkit_handle(c), label, server, self.callkit_connected(c))
							})
							.unwrap_or_default();
						ck.sync_voice(&v, handle, label, server_name, connected);
					}
					if (v.connection.is_none() || v.phase == teas_client::VoicePhase::Idle)
						&& let Some(audio) = self.audio.borrow().as_ref()
					{
						audio.stop();
					}
				}
			}
			Notification::Image { url, data } => self.on_image(url, data),
			Notification::LinkPreview { url, preview } => {
				tracing::debug!(%url, ok = preview.is_ok(), "link preview arrived");
				let preview = preview.ok().map(|p| chat_model::Preview {
					title: p.title,
					description: p.description,
					site: p.site,
					image: p.image.as_deref().and_then(details::decode),
					is_image: p.is_image,
				});
				// A picture that cannot be read shows nothing rather than an empty card.
				let preview = preview.filter(|p| !p.is_image || p.image.is_some());
				self.chat.preview_ready(&url, preview);
			}
			Notification::IdentityCreated { .. }
			| Notification::IdentityUpgraded { .. }
			| Notification::Avatar { .. }
			| Notification::Icon { .. }
			| Notification::FileList { .. }
			| Notification::FilesChanged { .. }
			| Notification::Transfer(_)
			| Notification::PermissionDefinitions { .. }
			| Notification::Permissions { .. }
			| Notification::GroupMembers { .. }
			| Notification::Bans { .. }
			| Notification::Sound(_) => {}
		}
	}

	#[cfg(target_os = "ios")]
	fn callkit_handle(&self, conn: ConnectionId) -> String {
		self.tabs
			.borrow()
			.iter()
			.find(|t| t.id == conn)
			.map(|t| if t.address.is_empty() { t.label.clone() } else { t.address.clone() })
			.unwrap_or_default()
	}

	#[cfg(target_os = "ios")]
	fn callkit_display(&self, conn: ConnectionId) -> (String, String) {
		let talkers = self.callkit_talkers.borrow();
		let state_result = if self.active_tab() == Some(conn) {
			Some(format_callkit_label(&self.state.borrow(), &talkers))
		} else {
			self.parked.borrow().get(&conn).map(|p| format_callkit_label(&p.state, &talkers))
		};
		if let Some((label, server)) = state_result
			&& !label.is_empty()
		{
			return (label, server);
		}
		let tab_label = self
			.tabs
			.borrow()
			.iter()
			.find(|t| t.id == conn)
			.map(|t| t.label.clone())
			.unwrap_or_default();
		(tab_label.clone(), tab_label)
	}

	#[cfg(target_os = "ios")]
	fn callkit_on_state(&self, connection: ConnectionId, state: &ServerState) {
		if self.voice_connection.get() == Some(connection) {
			// Drop talkers that left our channel (or after we switched channels).
			let own = state.own_channel();
			self.callkit_talkers.borrow_mut().retain(|id| {
				state.clients.get(id).is_some_and(|c| own.is_some_and(|ch| c.channel == ch))
			});
		}
		if let Some(ck) = self.callkit.borrow().as_ref() {
			let talkers = if self.voice_connection.get() == Some(connection) {
				self.callkit_talkers.borrow().clone()
			} else {
				Vec::new()
			};
			let (label, server) = format_callkit_label(state, &talkers);
			ck.on_metadata(connection, label, (!server.is_empty()).then_some(server));
		}
	}

	#[cfg(target_os = "ios")]
	fn callkit_on_talking(&self, connection: ConnectionId, client: u16, talking: bool) {
		if self.voice_connection.get() != Some(connection) {
			return;
		}
		let changed = {
			let mut talkers = self.callkit_talkers.borrow_mut();
			if talking {
				let had = talkers.first() == Some(&client);
				talkers.retain(|&id| id != client);
				talkers.insert(0, client);
				!had
			} else {
				let before = talkers.len();
				talkers.retain(|&id| id != client);
				talkers.len() != before
			}
		};
		if !changed {
			return;
		}
		if !self.callkit_talkers.borrow().is_empty() {
			self.callkit_revert_timer.borrow().stop();
			self.refresh_callkit_label(connection);
		} else {
			// Hold the last speaker briefly so natural pauses don't flicker the CarPlay title.
			self.callkit_revert_timer.borrow().start(
				TimerMode::SingleShot,
				Duration::from_millis(1200),
				move || {
					with_ui(|ui| {
						if ui.voice_connection.get() == Some(connection) {
							ui.refresh_callkit_label(connection);
						}
					});
				},
			);
		}
	}

	#[cfg(target_os = "ios")]
	fn refresh_callkit_label(&self, conn: ConnectionId) {
		if let Some(ck) = self.callkit.borrow().as_ref() {
			let (label, server) = self.callkit_display(conn);
			ck.on_metadata(conn, label, (!server.is_empty()).then_some(server));
		}
	}

	#[cfg(target_os = "ios")]
	fn callkit_connected(&self, conn: ConnectionId) -> bool {
		if self.active_tab() == Some(conn) {
			self.window().is_some_and(|w| w.get_status().link == LinkState::Connected)
		} else {
			self.parked.borrow().get(&conn).is_some_and(|p| p.status.link == LinkState::Connected)
		}
	}

	#[cfg(target_os = "ios")]
	pub(crate) fn callkit_set_muted(&self, muted: bool) {
		let status = self.window().map(|w| w.get_status()).unwrap_or_default();
		if !muted && status.output_muted {
			self.dispatch(Action::SetOutputMuted(false));
		}
		self.show_muted(muted, if !muted { false } else { status.output_muted });
		self.dispatch(Action::SetInputMuted(muted));
		self.local_sound(if muted { "SOUND_CAPTURE_MUTED" } else { "SOUND_CAPTURE_UNMUTED" });
	}

	#[cfg(target_os = "ios")]
	pub(crate) fn callkit_set_held(&self, held: bool) {
		self.dispatch(if held { Action::HoldVoice } else { Action::ResumeVoice });
	}

	#[cfg(target_os = "ios")]
	pub(crate) fn callkit_end_call(&self, conn: ConnectionId) {
		self.close_tab(conn, true);
	}

	#[cfg(target_os = "ios")]
	pub(crate) fn callkit_audio_activated(&self) {
		let running = self.audio.borrow().as_ref().is_some_and(|a| a.is_running());
		if running {
			if let Some(audio) = self.audio.borrow().as_ref() {
				audio.reopen();
			}
		} else {
			self.start_audio();
		}
	}

	#[cfg(target_os = "ios")]
	pub(crate) fn callkit_audio_deactivated(&self) {
		if let Some(audio) = self.audio.borrow().as_ref() {
			audio.stop();
		}
	}

	#[cfg(target_os = "ios")]
	pub(crate) fn callkit_start_failed(&self) {
		// Fall back to direct audio if CallKit is unavailable (e.g. simulator or region block).
		if self.voice_connection.get().is_some()
			&& !self.audio.borrow().as_ref().is_some_and(|a| a.is_running())
		{
			self.start_audio();
		}
	}

	#[cfg(target_os = "ios")]
	pub(crate) fn callkit_push_mute(&self, muted: bool) {
		if let Some(ck) = self.callkit.borrow().as_ref() {
			ck.push_mute(muted);
		}
	}

	#[cfg(target_os = "ios")]
	pub(crate) fn callkit_end_fallback(&self, uuid_str: &str) {
		if let Some(ck) = self.callkit.borrow().as_ref() {
			ck.report_ended_fallback(uuid_str);
		}
	}

	#[cfg(target_os = "ios")]
	pub(crate) fn callkit_reset(&self) {
		self.dispatch(Action::HoldVoice);
		if let Some(audio) = self.audio.borrow().as_ref() {
			audio.stop();
		}
	}

	/// Reconnect to a server launched from iOS / CarPlay Phone Recents (`INStartCallIntent`).
	#[cfg(target_os = "ios")]
	pub(crate) fn connect_from_callkit(&self, address: String) {
		let wanted = address.trim();
		if wanted.is_empty() {
			return;
		}
		if let Some(existing) = self
			.tabs
			.borrow()
			.iter()
			.find(|t| t.address.trim().eq_ignore_ascii_case(wanted))
			.map(|t| t.id)
		{
			self.activate(existing);
			if self.voice_connection.get() != Some(existing) {
				self.dispatch(Action::StartVoice { connection: existing });
			}
			return;
		}
		let addr = wanted.to_string();
		self.start_connecting(move |s| s.params_for_address(&addr));
	}
}

#[cfg(any(target_os = "ios", test))]
fn clean_channel_name(name: &str) -> &str {
	match teas_client::parse_spacer(name) {
		ChannelKind::Spacer { .. } => {
			// Extract the visible portion after the `[...spacer...]` tag.
			name.split_once(']').map_or(name.trim(), |(_, rest)| rest.trim())
		}
		ChannelKind::Normal => name.trim(),
	}
}

#[cfg(any(target_os = "ios", test))]
fn format_callkit_label(state: &ServerState, talkers: &[u16]) -> (String, String) {
	let channel = state
		.own_channel()
		.and_then(|id| state.channels.get(&id))
		.map(|c| clean_channel_name(&c.name))
		.filter(|s| !s.is_empty());
	let server = state.name.trim();
	let names: Vec<&str> = talkers
		.iter()
		.filter_map(|id| state.clients.get(id))
		.map(|c| c.name.trim())
		.filter(|s| !s.is_empty())
		.collect();

	let display = if !names.is_empty() {
		let speakers = match names.as_slice() {
			[a] => (*a).to_string(),
			[a, b] => format!("{a}, {b}"),
			[a, b, rest @ ..] => format!("{a}, {b} +{}", rest.len()),
			[] => unreachable!(),
		};
		let place = channel.or((!server.is_empty()).then_some(server));
		match place {
			Some(p) => format!("{speakers} · {p}"),
			None => speakers,
		}
	} else {
		match (channel, server.is_empty()) {
			(Some(ch), false) => format!("{ch} — {server}"),
			(Some(ch), true) => ch.to_string(),
			(None, false) => server.to_string(),
			(None, true) => String::new(),
		}
	};
	(display, server.to_string())
}

/// The status bar's state and text for a connection status.
fn link_text(status: &ConnectionStatus) -> (LinkState, String) {
	match status {
		ConnectionStatus::Connecting => (LinkState::Connecting, "Connecting".into()),
		ConnectionStatus::Connected => (LinkState::Connected, "Connected".into()),
		ConnectionStatus::Reconnecting { attempt, .. } => {
			(LinkState::Reconnecting, format!("Reconnecting (try {attempt})"))
		}
		ConnectionStatus::Failed { reason } => {
			(LinkState::Failed, format!("Could not connect: {reason}"))
		}
		ConnectionStatus::Disconnected => (LinkState::Offline, "Disconnected".into()),
	}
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
	let web = url.starts_with("https://") || url.starts_with("http://");
	#[cfg(target_os = "macos")]
	let command = ["open"];
	// Not `explorer`: it opens a folder instead of the browser for many links with a query.
	#[cfg(target_os = "windows")]
	let command = ["rundll32.exe", "url.dll,FileProtocolHandler"];
	#[cfg(target_os = "linux")]
	let command = ["xdg-open"];
	#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
	if web
		&& let Err(e) = std::process::Command::new(command[0]).args(&command[1..]).arg(url).spawn()
	{
		tracing::warn!(%e, "could not open link");
	}
	#[cfg(target_os = "ios")]
	if web {
		ios::open_url(url);
	}
	// Android does not open links yet.
	#[cfg(not(any(
		target_os = "macos",
		target_os = "windows",
		target_os = "linux",
		target_os = "ios"
	)))]
	let _ = web;
}

/// Up to [`HISTORY_PAGE`] stored messages of a chat older than `before` (all if `None`),
/// oldest first, and whether that was the last of them.
fn history_page(
	db: &Database,
	server_uid: &str,
	chat: &ChatKey,
	before: Option<i64>,
	own_uid: Option<&str>,
) -> (Vec<RawMessage>, bool) {
	let (kind, target) = match chat {
		ChatKey::Server => (teas_store::ChatKind::Server, String::new()),
		ChatKey::Channel(c) => (teas_store::ChatKind::Channel, c.to_string()),
		ChatKey::Private { uid } => (teas_store::ChatKind::Private, uid.clone()),
	};
	let rows = db.messages(server_uid, kind, &target, before, HISTORY_PAGE).unwrap_or_else(|e| {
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
			sender_uid: m.sender_uid,
			body: m.body,
			sent_at: m.sent_at,
			event: m.event,
		})
		.collect();
	(page, exhausted)
}

/// The message history for live mode, in the per-user data directory (on iOS the app's
/// `Library/Application Support/Teas`). Falls back to an in-memory database, so history
/// lasts only for this run, if that cannot be opened.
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
			event: false,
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

		let (newest, done) = history_page(&db, "srv", &ChatKey::Channel(1), None, Some("me"));
		assert_eq!(newest.len(), HISTORY_PAGE);
		assert!(!done);
		assert_eq!(newest.last().unwrap().body, format!("m{}", total - 1));
		assert!(newest.windows(2).all(|w| w[0].id < w[1].id), "oldest first");
		assert!(newest.iter().all(|m| m.own == (m.sender == "me")));

		let (older, done) =
			history_page(&db, "srv", &ChatKey::Channel(1), Some(newest[0].id), Some("me"));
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
		let one = ChatKey::Channel(1);
		assert_eq!(history_page(&db, "other", &one, None, None), (Vec::new(), true));
		assert_eq!(history_page(&db, "srv", &ChatKey::Channel(9), None, None), (Vec::new(), true));
		assert_eq!(history_page(&db, "srv", &ChatKey::Server, None, None), (Vec::new(), true));
	}

	#[test]
	fn callkit_label_strips_spacer_and_formats_talkers() {
		assert_eq!(
			clean_channel_name("[cspacer10]Willkommenshalle & Regeln"),
			"Willkommenshalle & Regeln"
		);
		assert_eq!(clean_channel_name("[*spacer0]-"), "-");
		assert_eq!(clean_channel_name("Lobby"), "Lobby");

		let mut state =
			ServerState { name: "My Server".into(), own_client: 1, ..ServerState::default() };
		state.channels.insert(
			1,
			teas_client::ChannelInfo {
				id: 1,
				name: "[cspacer10]Lobby".into(),
				..teas_client::ChannelInfo::default()
			},
		);
		for (id, name) in [(1, "Me"), (2, "Alice"), (3, "Bob"), (4, "Carol")] {
			state.clients.insert(
				id,
				teas_client::ClientInfo {
					id,
					channel: 1,
					name: name.into(),
					..teas_client::ClientInfo::default()
				},
			);
		}

		assert_eq!(
			format_callkit_label(&state, &[]),
			("Lobby — My Server".into(), "My Server".into())
		);
		assert_eq!(
			format_callkit_label(&state, &[2]),
			("Alice · Lobby".into(), "My Server".into())
		);
		assert_eq!(
			format_callkit_label(&state, &[2, 3]),
			("Alice, Bob · Lobby".into(), "My Server".into())
		);
		assert_eq!(
			format_callkit_label(&state, &[2, 3, 4]),
			("Alice, Bob +1 · Lobby".into(), "My Server".into())
		);
	}
}
