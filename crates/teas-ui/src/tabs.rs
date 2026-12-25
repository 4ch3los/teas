//! Server tabs and the chats of each server.
//!
//! The server tab on screen keeps its state in the `Ui` fields the views read from
//! (`state`, `view`, `history`, the status bar). Switching tabs parks those fields in a
//! [`Parked`] and restores the other tab's; notifications for parked tabs update them in
//! place. The chats of a tab (server, channel, private) come from the client's chat
//! buffers, which also count unread messages.

use std::collections::HashSet;
use std::sync::Arc;

use slint::{ModelRc, SharedString, VecModel};
use teas_client::{Action, ChatKey, ConnectParams, ConnectionId, MessageTarget, ServerState};
use teas_store::IdentityId;

use crate::chat_model::{self, RawMessage};
use crate::settings_ui::Notify;
use crate::tree::TreeViewState;
use crate::{
	Backend, ChatTab, ChatTabKind, HistoryView, LinkState, Screen, ServerTab, StatusInfo, Ui,
};

/// Stands for "the channel we are in" before the server has told us which one that is.
const CHANNEL_UNKNOWN: ChatKey = ChatKey::Channel(u64::MAX);

/// An open server.
pub struct TabMeta {
	pub id: ConnectionId,
	/// Bookmark name or address, until the server tells us its name.
	pub label: String,
	/// The server address (`ConnectParams.address`), used as the stable CallKit handle.
	#[cfg_attr(not(target_os = "ios"), allow(dead_code))]
	pub address: String,
	/// The identity this connection uses, to save a raised security level.
	pub identity: Option<IdentityId>,
}

/// A server tab that is not on screen.
pub struct Parked {
	pub(crate) state: Arc<ServerState>,
	pub(crate) view: TreeViewState,
	pub(crate) status: StatusInfo,
	history: HistoryView,
	chats: ChatList,
	last_failure: Option<String>,
	pending_join: Option<(u64, String)>,
	/// Pokes and errors that arrived while parked; shown in its chat when it comes back.
	notes: Vec<(String, String)>,
}

/// The chats of the tab on screen.
pub struct ChatList {
	/// The chat shown in the message list.
	pub active: ChatKey,
	/// The chat tabs, in order; indexes are what the view's callbacks pass.
	pub keys: Vec<ChatKey>,
	/// Private chats opened from the UI that have no messages yet.
	opened: Vec<(String, String)>,
	/// Private chats the user closed; a new message reopens them.
	closed: HashSet<String>,
}

impl Default for ChatList {
	fn default() -> Self {
		Self {
			active: CHANNEL_UNKNOWN,
			keys: Vec::new(),
			opened: Vec::new(),
			closed: HashSet::new(),
		}
	}
}

impl Ui {
	pub(crate) fn active_tab(&self) -> Option<ConnectionId> {
		match &*self.backend.borrow() {
			Backend::Live { connection, .. } => *connection,
			Backend::Demo { .. } => None,
		}
	}

	fn set_active_tab(&self, id: Option<ConnectionId>) {
		if let Backend::Live { connection, .. } = &mut *self.backend.borrow_mut() {
			*connection = id;
		}
	}

	/// The identity a connection uses.
	pub(crate) fn tab_identity(&self, id: ConnectionId) -> Option<IdentityId> {
		self.tabs.borrow().iter().find(|t| t.id == id).and_then(|t| t.identity)
	}

	pub(crate) fn set_tab_identity(&self, id: ConnectionId, identity: IdentityId) {
		if let Some(t) = self.tabs.borrow_mut().iter_mut().find(|t| t.id == id) {
			t.identity = Some(identity);
		}
	}

	/// The unique id of the server a tab is on, on screen or parked.
	pub(crate) fn server_uid(&self, id: ConnectionId) -> Option<String> {
		if self.active_tab() == Some(id) {
			return Some(self.state.borrow().uid.clone()).filter(|u| !u.is_empty());
		}
		self.parked.borrow().get(&id).map(|p| p.state.uid.clone()).filter(|u| !u.is_empty())
	}

	pub(crate) fn is_parked(&self, id: ConnectionId) -> bool {
		self.parked.borrow().contains_key(&id)
	}

	/// Show a local note on `connection` (now if on screen, or when its tab returns).
	pub(crate) fn push_connection_note(
		&self,
		connection: ConnectionId,
		sender: &str,
		body: String,
	) {
		if self.active_tab() == Some(connection) {
			self.push_local(sender, body);
		} else if let Some(p) = self.parked.borrow_mut().get_mut(&connection) {
			p.notes.push((sender.into(), body));
		}
	}

	/// Move the tab on screen out of the `Ui` fields. Leaves them blank.
	fn park_active(&self) {
		let Some(id) = self.active_tab() else { return };
		let status = self.window().map(|w| w.get_status()).unwrap_or_default();
		let parked = Parked {
			state: std::mem::take(&mut *self.state.borrow_mut()),
			view: std::mem::take(&mut *self.view.borrow_mut()),
			status,
			history: std::mem::take(&mut *self.history.borrow_mut()),
			chats: std::mem::take(&mut *self.chats.borrow_mut()),
			last_failure: self.last_failure.borrow_mut().take(),
			pending_join: self.pending_join.borrow_mut().take(),
			notes: Vec::new(),
		};
		self.parked.borrow_mut().insert(id, parked);
		// Messages for a parked tab count as unread.
		self.focus_chat(id, None);
		self.set_active_tab(None);
	}

	/// Clear what the views show, for a new tab or the start screen.
	fn blank_views(&self) {
		let Some(w) = self.window() else { return };
		self.refresh_tree();
		self.chat.replace(Vec::new());
		self.clear_details();
		w.set_selected_tree_index(-1);
		w.set_asking_password(false);
		w.set_chat_tabs(ModelRc::default());
		w.set_chats_unread(0);
	}

	/// Show the start screen, keeping open servers in their tabs.
	pub(crate) fn show_start(&self, notice: Option<String>) {
		let Some(w) = self.window() else { return };
		let Some(nickname) = self.with_store(|s| s.nickname()) else {
			return;
		};
		self.park_active();
		self.refresh_start();
		if w.get_quick_nickname().is_empty() {
			w.set_quick_nickname(nickname.into());
		}
		w.set_start_notice(notice.unwrap_or_default().into());
		w.set_screen(Screen::Start);
		self.blank_views();
		self.set_status(|s| {
			*s = StatusInfo {
				link: LinkState::Offline,
				link_text: "Not connected".into(),
				ping: -1,
				whisper: self.whisper_label.borrow().as_str().into(),
				..Default::default()
			};
		});
		self.refresh_tabs();
	}

	/// Open a server in a new tab and show it.
	pub(crate) fn open_connection(
		&self,
		mut params: ConnectParams,
		identity: Option<IdentityId>,
		label: String,
	) {
		let Some(w) = self.window() else { return };
		self.park_active();
		let id = {
			let backend = self.backend.borrow();
			let Backend::Live { client, store, .. } = &*backend else { return };
			if params.nickname.is_empty() {
				params.nickname = store.nickname();
			}
			// Callers fill in the identity on a worker thread (`start_connecting`): reading the
			// key may wait on the keychain. Without one the client creates an identity and
			// `Notification::IdentityCreated` saves it.
			let id = client.connect(params.clone());
			self.tabs.borrow_mut().push(TabMeta {
				id,
				label: label.clone(),
				address: params.address.clone(),
				identity,
			});
			id
		};
		self.set_active_tab(Some(id));
		self.blank_views();
		w.set_chat_title(label.as_str().into());
		w.set_self_initial(chat_model::initial(&params.nickname));
		w.set_self_color(chat_model::avatar_color(&params.nickname));
		w.set_page(0);
		w.set_screen(Screen::Server);
		self.set_status(|s| {
			*s = StatusInfo {
				link: LinkState::Connecting,
				link_text: "Connecting".into(),
				server: label.into(),
				nickname: params.nickname.into(),
				ping: -1,
				whisper: self.whisper_label.borrow().as_str().into(),
				..Default::default()
			};
		});
		self.refresh_chat_tabs();
		self.refresh_tabs();
	}

	/// Bring a server tab on screen.
	pub(crate) fn activate(&self, id: ConnectionId) {
		let Some(w) = self.window() else { return };
		if self.active_tab() == Some(id) {
			w.set_screen(Screen::Server);
			self.refresh_tabs();
			return;
		}
		if !self.is_parked(id) {
			return;
		}
		self.park_active();
		let Some(p) = self.parked.borrow_mut().remove(&id) else { return };
		*self.state.borrow_mut() = p.state;
		*self.view.borrow_mut() = p.view;
		*self.history.borrow_mut() = p.history;
		*self.chats.borrow_mut() = p.chats;
		*self.last_failure.borrow_mut() = p.last_failure;
		*self.pending_join.borrow_mut() = p.pending_join;
		self.set_active_tab(Some(id));
		let nickname = p.status.nickname.clone();
		self.set_status(|s| {
			// Muting is for all tabs; it may have changed since this one was parked.
			let muted = (s.input_muted, s.output_muted);
			*s = p.status;
			(s.input_muted, s.output_muted) = muted;
		});
		self.show_whisper_label();
		w.set_self_initial(chat_model::initial(&nickname));
		w.set_self_color(chat_model::avatar_color(&nickname));
		self.clear_details();
		w.set_selected_tree_index(-1);
		w.set_asking_password(false);
		w.set_page(0);
		w.set_screen(Screen::Server);
		self.refresh_tree();
		self.update_channel_title();
		let active = self.chats.borrow().active.clone();
		self.show_chat(active);
		for (sender, body) in p.notes {
			self.push_local(&sender, body);
		}
		self.refresh_tabs();
	}

	/// Close a server tab. `disconnect` is false when the server is already gone.
	pub(crate) fn close_tab(&self, id: ConnectionId, disconnect: bool) {
		if disconnect && let Backend::Live { client, .. } = &*self.backend.borrow() {
			client.dispatch(Action::Disconnect { connection: id, message: None });
		}
		self.forget_whisper(id);
		self.screen_share_closed(id);
		self.forget_user_audio(id);
		self.tabs.borrow_mut().retain(|t| t.id != id);
		self.parked.borrow_mut().remove(&id);
		if self.active_tab() != Some(id) {
			self.refresh_tabs();
			return;
		}
		let notice = self.last_failure.borrow_mut().take();
		*self.state.borrow_mut() = Arc::new(ServerState::default());
		*self.view.borrow_mut() = TreeViewState::default();
		*self.history.borrow_mut() = HistoryView::default();
		*self.chats.borrow_mut() = ChatList::default();
		*self.pending_join.borrow_mut() = None;
		self.set_active_tab(None);
		let next = self.tabs.borrow().first().map(|t| t.id);
		match next {
			Some(next) if notice.is_none() => self.activate(next),
			_ => self.show_start(notice),
		}
	}

	/// Close the tab on screen (toolbar Disconnect, ⌘W).
	pub(crate) fn leave_server(&self) {
		if let Some(id) = self.active_tab() {
			self.close_tab(id, true);
		}
	}

	/// Update the tab strip: names, connection state and unread counts.
	pub(crate) fn refresh_tabs(&self) {
		let Some(w) = self.window() else { return };
		let active = self.active_tab();
		let on_screen = w.get_status();
		let parked = self.parked.borrow();
		let tabs: Vec<ServerTab> = self
			.tabs
			.borrow()
			.iter()
			.map(|t| {
				let (link, server) = if Some(t.id) == active {
					(on_screen.link, on_screen.server.to_string())
				} else {
					parked.get(&t.id).map_or((LinkState::Offline, String::new()), |p| {
						(p.status.link, p.status.server.to_string())
					})
				};
				let label = if server.is_empty() { t.label.clone() } else { server };
				ServerTab {
					id: t.id.0 as i32,
					label: label.into(),
					link,
					unread: self.unread_total(t.id) as i32,
					active: Some(t.id) == active && w.get_screen() == Screen::Server,
				}
			})
			.collect();
		w.set_server_tabs(ModelRc::new(VecModel::from(tabs)));
		drop(parked);
		self.refresh_share_status();
	}

	fn unread_total(&self, id: ConnectionId) -> u32 {
		match &*self.backend.borrow() {
			Backend::Live { client, .. } => client.chats(id, |c| c.total_unread()).unwrap_or(0),
			Backend::Demo { .. } => 0,
		}
	}

	fn focus_chat(&self, id: ConnectionId, chat: Option<ChatKey>) {
		if let Backend::Live { client, .. } = &*self.backend.borrow() {
			client.focus_chat(id, chat);
		}
	}

	/// Rebuild the chat tabs of the server on screen.
	pub(crate) fn refresh_chat_tabs(&self) {
		let Some(w) = self.window() else { return };
		let state = self.state.borrow();
		let own_channel = state.own_channel();
		let live = matches!(*self.backend.borrow(), Backend::Live { .. });

		// The chats, in tab order: server (not in the demo), channel, then private ones.
		let mut keys = Vec::new();
		let mut titles = Vec::new();
		if live {
			keys.push(ChatKey::Server);
			titles.push("Server".to_string());
		}
		keys.push(own_channel.map_or(CHANNEL_UNKNOWN, ChatKey::Channel));
		titles.push(
			own_channel
				.and_then(|c| state.channels.get(&c))
				.map_or_else(|| "Channel".to_string(), |c| c.name.clone()),
		);
		let with_messages = self.with_chats(|c| c.private_chats()).unwrap_or_default();
		let mut chats = self.chats.borrow_mut();
		let private = with_messages
			.into_iter()
			.filter_map(|(k, title)| match k {
				ChatKey::Private { uid } => Some((uid, title)),
				_ => None,
			})
			.chain(chats.opened.iter().cloned())
			.filter(|(uid, _)| !chats.closed.contains(uid));
		for (uid, title) in private {
			let key = ChatKey::Private { uid };
			if !keys.contains(&key) {
				keys.push(key);
				titles.push(title);
			}
		}
		let unread: Vec<u32> = self
			.with_chats(|c| keys.iter().map(|k| c.unread(k)).collect())
			.unwrap_or_else(|| vec![0; keys.len()]);

		let tabs: Vec<ChatTab> = keys
			.iter()
			.zip(titles)
			.zip(unread)
			.enumerate()
			.map(|(i, ((key, title), unread))| {
				let (kind, offline) = match key {
					ChatKey::Server => (ChatTabKind::Server, false),
					ChatKey::Channel(_) => (ChatTabKind::Channel, false),
					ChatKey::Private { uid } => {
						(ChatTabKind::Private, !state.clients.values().any(|c| &c.uid == uid))
					}
				};
				ChatTab {
					index: i as i32,
					kind,
					initial: chat_model::initial(&title),
					avatar_color: chat_model::avatar_color(&title),
					title: title.into(),
					unread: unread as i32,
					active: *key == chats.active,
					closable: kind == ChatTabKind::Private,
					offline,
				}
			})
			.collect();
		let active = tabs.iter().find(|t| t.active);
		let title = active.map_or_else(SharedString::new, |t| t.title.clone());
		let can_send = active.is_none_or(|t| !t.offline);
		chats.keys = keys;
		drop(chats);
		drop(state);
		w.set_chat_title(title);
		w.set_can_send(can_send);
		w.set_chats_unread(tabs.iter().map(|t| t.unread).sum());
		w.set_chat_tabs(ModelRc::new(VecModel::from(tabs)));
	}

	/// Read the chat buffers of the server on screen (live mode).
	fn with_chats<R>(&self, f: impl FnOnce(&teas_client::ChatBuffers) -> R) -> Option<R> {
		let id = self.active_tab()?;
		match &*self.backend.borrow() {
			Backend::Live { client, .. } => client.chats(id, f),
			Backend::Demo { .. } => None,
		}
	}

	/// Show a chat of the server on screen: load its history and clear its unread count.
	pub(crate) fn show_chat(&self, key: ChatKey) {
		self.chats.borrow_mut().active = key.clone();
		if let Some(id) = self.active_tab() {
			self.focus_chat(id, Some(key.clone()));
		}
		if matches!(*self.backend.borrow(), Backend::Live { .. }) && key != CHANNEL_UNKNOWN {
			self.show_history(Some(key));
		}
		self.refresh_chat_tabs();
		self.refresh_tabs();
	}

	pub(crate) fn select_chat(&self, index: i32) {
		let key = self.chats.borrow().keys.get(index as usize).cloned();
		if let Some(key) = key
			&& key != self.chats.borrow().active
		{
			self.show_chat(key);
		}
	}

	pub(crate) fn close_chat(&self, index: i32) {
		let key = self.chats.borrow().keys.get(index as usize).cloned();
		let Some(ChatKey::Private { uid }) = key else { return };
		let was_active = {
			let mut chats = self.chats.borrow_mut();
			chats.opened.retain(|(u, _)| *u != uid);
			chats.closed.insert(uid.clone());
			chats.active == (ChatKey::Private { uid })
		};
		if was_active {
			let channel =
				self.state.borrow().own_channel().map_or(CHANNEL_UNKNOWN, ChatKey::Channel);
			self.show_chat(channel);
		} else {
			self.refresh_chat_tabs();
		}
	}

	/// Open (or switch to) the private chat with a client of the server on screen.
	pub(crate) fn message_client(&self, client: u16) {
		if self.active_tab().is_none() {
			return;
		}
		let Some((uid, name)) =
			self.state.borrow().clients.get(&client).map(|c| (c.uid.clone(), c.name.clone()))
		else {
			return;
		};
		self.open_private_chat(uid, name);
		if let Some(w) = self.window() {
			w.set_page(1);
		}
	}

	/// Open (or switch to) the private chat with a client unique id, titled `name` until
	/// its messages say otherwise.
	pub(crate) fn open_private_chat(&self, uid: String, name: String) {
		{
			let mut chats = self.chats.borrow_mut();
			chats.closed.remove(&uid);
			if !chats.opened.iter().any(|(u, _)| *u == uid) {
				chats.opened.push((uid.clone(), name));
			}
		}
		self.show_chat(ChatKey::Private { uid });
	}

	/// Where the composer sends to, for the chat on screen.
	pub(crate) fn message_target(&self) -> Result<MessageTarget, String> {
		match &self.chats.borrow().active {
			ChatKey::Server => Ok(MessageTarget::Server),
			ChatKey::Channel(_) => Ok(MessageTarget::Channel),
			ChatKey::Private { uid } => self
				.state
				.borrow()
				.clients
				.values()
				.find(|c| &c.uid == uid)
				.map(|c| MessageTarget::Client(c.id))
				.ok_or_else(|| "They have left the server; the message was not sent.".into()),
		}
	}

	/// A message for the server on screen: show it if its chat is open, else count it.
	pub(crate) fn on_message(&self, chat: ChatKey, message: teas_client::ChatMessage) {
		if let ChatKey::Private { uid } = &chat {
			self.chats.borrow_mut().closed.remove(uid);
		}
		let shown = chat == self.chats.borrow().active;
		if !message.own && !message.event && !shown {
			let nickname = self.window().map(|w| w.get_status().nickname).unwrap_or_default();
			match &chat {
				ChatKey::Private { .. } => self.notify(
					Notify::Private,
					format!("{} (private)", message.sender_name),
					message.body.clone(),
				),
				_ if self.mentions_me(&message.body, &nickname) => self.notify(
					Notify::Mention,
					format!("{} mentioned you", message.sender_name),
					message.body.clone(),
				),
				_ => {}
			}
		}
		if shown {
			let id = match message.history_id {
				// Already shown by the page loaded when the chat was opened.
				Some(row) if row <= self.history.borrow().newest => return,
				Some(row) => row,
				None => {
					self.live_ids.set(self.live_ids.get() + 1);
					self.live_ids.get()
				}
			};
			self.chat.push(RawMessage {
				id,
				sender: message.sender_name,
				sender_uid: message.sender_uid,
				body: message.body,
				sent_at: message.sent_at,
				own: message.own,
				event: message.event,
			});
			self.bump_chat();
		}
		self.refresh_chat_tabs();
		self.refresh_tabs();
	}

	/// We moved to another channel: the channel chat follows if it is the one shown.
	pub(crate) fn on_own_channel(&self, channel: Option<u64>) {
		let Some(channel) = channel else { return };
		let key = ChatKey::Channel(channel);
		let active = self.chats.borrow().active.clone();
		if matches!(active, ChatKey::Channel(c) if c != channel) {
			self.show_chat(key);
		} else {
			self.refresh_chat_tabs();
		}
	}

	/// A notification for a parked tab.
	pub(crate) fn on_parked(&self, id: ConnectionId, n: teas_client::Notification) {
		use teas_client::{ConnectionStatus, Notification};
		let mut close = false;
		let mut notify = None;
		{
			let mut parked = self.parked.borrow_mut();
			let Some(p) = parked.get_mut(&id) else { return };
			match n {
				Notification::Status { status, .. } => match status {
					ConnectionStatus::Disconnected => close = true,
					other => {
						let (link, text) = crate::link_text(&other);
						if let ConnectionStatus::Failed { reason } = other {
							p.last_failure = Some(reason);
						}
						p.status.link = link;
						p.status.link_text = text.into();
					}
				},
				Notification::State { state, .. } => {
					p.status.server = state.name.as_str().into();
					p.state = state;
				}
				Notification::Talking { client, talking, .. } => {
					if talking {
						p.view.talking.insert(client);
					} else {
						p.view.talking.remove(&client);
					}
					return;
				}
				Notification::Message { chat, message, .. } => {
					if let ChatKey::Private { uid } = &chat {
						p.chats.closed.remove(uid);
					}
					if !message.own && !message.event {
						notify = match &chat {
							ChatKey::Private { .. } => Some((
								Notify::Private,
								format!("{} (private)", message.sender_name),
								message.body,
							)),
							_ if self.mentions_me(&message.body, &p.status.nickname) => Some((
								Notify::Mention,
								format!("{} mentioned you", message.sender_name),
								message.body,
							)),
							_ => None,
						};
					}
				}
				Notification::Poke { from_name, text, .. } => {
					p.notes.push(("Poke".into(), format!("[b]{from_name}[/b] poked you: {text}")));
					notify = Some((Notify::Poke, format!("{from_name} poked you"), text));
				}
				Notification::CommandFailed { what, error, .. } => {
					p.notes.push((
						"Teas".into(),
						format!("[color=#d63939]{what} failed: {error}[/color]"),
					));
				}
				_ => {}
			}
		}
		if let Some((kind, title, body)) = notify {
			self.notify(kind, title, body);
		}
		if close {
			self.close_tab(id, false);
		} else {
			self.refresh_tabs();
		}
	}
}
