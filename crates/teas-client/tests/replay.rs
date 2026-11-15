//! Tests driven by sessions recorded against the local test server (plan, section 10).
//!
//! The recordings in `tests/recordings` were made with `teas-cli connect --record`; each file
//! starts with a description of the scenario. They go through `tsclientlib`'s book and the
//! same event handling as a live connection.

use std::sync::{Arc, Mutex};

use teas_client::{
	ChannelKind, ChatKey, Client, ClientConfig, ClientInfo, ConnectionId, ConnectionStatus,
	Notification, Recording, ServerState, SpacerAlign,
};
use teas_store::{ChatKind, Database};
use tokio::runtime::Handle;
use tokio::sync::broadcast;

const CHAT: &str = include_str!("recordings/chat.tsrec");
const KICKED: &str = include_str!("recordings/kicked.tsrec");
const BANNED: &str = include_str!("recordings/banned.tsrec");
const SHUTDOWN: &str = include_str!("recordings/shutdown.tsrec");
const ADMIN: &str = include_str!("recordings/admin.tsrec");

struct Replayed {
	client: Client,
	id: ConnectionId,
	store: Arc<Mutex<Database>>,
	notifications: Vec<Notification>,
}

fn replay(text: &str) -> Replayed {
	let store = Arc::new(Mutex::new(Database::open_in_memory().unwrap()));
	let client = Client::new(
		Handle::current(),
		ClientConfig { store: Some(store.clone()), ..Default::default() },
	);
	let mut rx = client.subscribe();
	let id = client.replay(&Recording::parse(text).unwrap()).unwrap();
	let mut notifications = Vec::new();
	loop {
		match rx.try_recv() {
			Ok(n) => notifications.push(n),
			Err(broadcast::error::TryRecvError::Empty) => break,
			Err(e) => panic!("{e}"),
		}
	}
	Replayed { client, id, store, notifications }
}

impl Replayed {
	fn statuses(&self) -> Vec<ConnectionStatus> {
		self.notifications
			.iter()
			.filter_map(|n| match n {
				Notification::Status { status, .. } => Some(status.clone()),
				_ => None,
			})
			.collect()
	}

	fn states(&self) -> impl Iterator<Item = &ServerState> {
		self.notifications.iter().filter_map(|n| match n {
			Notification::State { state, .. } => Some(&**state),
			_ => None,
		})
	}

	/// The first published state for which `f` holds.
	fn state_where(&self, f: impl Fn(&ServerState) -> bool) -> &ServerState {
		self.states().find(|s| f(s)).expect("no matching state")
	}

	/// Bob as first seen. Ids and uids differ between recordings, so tests go by nickname.
	fn bob(&self) -> ClientInfo {
		self.states().find_map(|s| by_name(s, "Bob")).expect("Bob never appeared").clone()
	}
}

fn by_name<'a>(s: &'a ServerState, name: &str) -> Option<&'a ClientInfo> {
	s.clients.values().find(|c| c.name == name)
}

#[tokio::test]
async fn chat_session_status() {
	let r = replay(CHAT);
	assert_eq!(
		r.statuses(),
		[ConnectionStatus::Connecting, ConnectionStatus::Connected, ConnectionStatus::Disconnected]
	);
	assert_eq!(r.client.status(r.id), Some(ConnectionStatus::Disconnected));
	assert!(r.notifications.iter().all(|n| n.connection() == Some(r.id)));
}

#[tokio::test]
async fn channel_tree() {
	let r = replay(CHAT);
	let s = r.client.state(r.id).unwrap();
	assert_eq!(s.name, "TeamSpeak ]I[ Server");
	assert_eq!(s.clients[&s.own_client].name, "Alice");

	let root: Vec<_> = s.children(0).iter().map(|c| c.name.as_str()).collect();
	assert_eq!(root, ["Default Channel", "Talk", "Secret", "[cspacer]Games"]);
	let [lobby, talk, secret, games] = [0, 1, 2, 3].map(|i| s.children(0)[i].clone());
	let sub: Vec<_> = s.children(talk.id).iter().map(|c| c.name.as_str()).collect();
	assert_eq!(sub, ["Corner"]);

	assert!(lobby.is_default);
	assert!(secret.has_password);
	assert!(!talk.has_password);
	assert_eq!(talk.topic, "Just talk");
	assert_eq!(
		games.kind,
		ChannelKind::Spacer { align: SpacerAlign::Center, text: "Games".into() }
	);
}

#[tokio::test]
async fn clients_join_move_and_leave() {
	let r = replay(CHAT);
	let last = r.client.state(r.id).unwrap();
	let channel = |name: &str| last.channels.values().find(|c| c.name == name).unwrap().id;
	let (lobby, talk, secret) = (channel("Default Channel"), channel("Talk"), channel("Secret"));

	// Alice starts in the default channel; Bob joins her there.
	let first = r.state_where(|s| s.clients.contains_key(&s.own_client));
	assert_eq!(first.own_channel(), Some(lobby));
	let bob = r.bob();
	assert_eq!(bob.channel, lobby);
	assert!(!bob.uid.is_empty());

	// Alice's own away status applies at once; it is not taken from the server's echo.
	let own_away =
		|s: &ServerState| s.clients.get(&s.own_client).and_then(|c| c.away_message.clone());
	let away_at = r.states().position(|s| own_away(s).is_some()).expect("Alice never away");
	assert_eq!(own_away(r.states().nth(away_at).unwrap()).as_deref(), Some("making tea"));
	assert!(r.states().skip(away_at).any(|s| own_away(s).is_none()), "Alice never back");

	// Bob's away message reaches Alice.
	let away = r.state_where(|s| by_name(s, "Bob").is_some_and(|c| c.away_message.is_some()));
	assert_eq!(away.clients[&bob.id].away_message.as_deref(), Some("lunch"));

	// While Alice is in Secret, Bob moves to Talk and drops out of her view (she is not
	// subscribed there). When she follows him, he is back.
	r.state_where(|s| s.own_channel() == Some(secret));
	r.state_where(|s| s.own_channel() == Some(secret) && !s.clients.contains_key(&bob.id));
	let in_talk =
		r.state_where(|s| s.own_channel() == Some(talk) && s.clients.contains_key(&bob.id));
	assert_eq!(
		in_talk.clients_in(talk).iter().map(|c| c.name.as_str()).collect::<Vec<_>>(),
		["Alice", "Bob"]
	);

	// Bob quit before Alice disconnected.
	assert!(!last.clients.contains_key(&bob.id));
	assert_eq!(last.own_channel(), Some(talk));
}

#[tokio::test]
async fn messages_reach_the_right_chats() {
	let r = replay(CHAT);
	let s = r.client.state(r.id).unwrap();
	let channel = |name: &str| s.channels.values().find(|c| c.name == name).unwrap().id;
	let (lobby, talk) = (channel("Default Channel"), channel("Talk"));
	let messages: Vec<_> = r
		.notifications
		.iter()
		.filter_map(|n| match n {
			Notification::Message { chat, message, .. } if !message.event => Some((
				chat.clone(),
				message.sender_name.as_str(),
				message.body.as_str(),
				message.own,
			)),
			_ => None,
		})
		.collect();
	let bob = ChatKey::Private { uid: r.bob().uid };
	assert_eq!(
		messages,
		[
			(
				ChatKey::Channel(lobby),
				"Bob",
				"Hi Alice, this is [b]bold[/b] and [url=https://example.com]a link[/url]",
				false
			),
			(bob.clone(), "Bob", "psst, private", false),
			(ChatKey::Channel(lobby), "Alice", "Hello Bob", true),
			(ChatKey::Server, "Alice", "hello everyone", true),
			(bob.clone(), "Alice", "private reply", true),
			(ChatKey::Channel(talk), "Alice", "in talk now", true),
		]
	);

	// Only Bob's messages count as unread; the private chat is titled after him.
	r.client
		.chats(r.id, |c| {
			assert_eq!(c.unread(&ChatKey::Channel(lobby)), 1);
			assert_eq!(c.unread(&bob), 1);
			assert_eq!(c.unread(&ChatKey::Channel(talk)), 0);
			assert_eq!(c.total_unread(), 2);
			assert_eq!(c.private_chats(), [(bob.clone(), "Bob".to_string())]);
			assert_eq!(c.messages(&bob).count(), 2);
		})
		.unwrap();
}

impl Replayed {
	/// The server chat lines about what happened, as BBCode.
	fn server_log(&self) -> Vec<String> {
		self.notifications
			.iter()
			.filter_map(|n| match n {
				Notification::Message { chat: ChatKey::Server, message, .. } if message.event => {
					Some(message.body.clone())
				}
				_ => None,
			})
			.collect()
	}
}

#[tokio::test]
async fn server_chat_logs_what_happens() {
	let b = |s: &str| format!("[b][noparse]{s}[/noparse][/b]");
	let connected = format!("Connected to {}", b("TeamSpeak ]I[ Server"));

	// Bob connects; Alice switches channels; Bob leaves her view and comes back into it
	// because she follows him (not a new connection), then disconnects.
	assert_eq!(
		replay(CHAT).server_log(),
		[
			connected.clone(),
			format!("{} connected", b("Bob")),
			format!("You switched to {}", b("Secret")),
			format!("{} switched to a channel you cannot see", b("Bob")),
			format!("You switched to {}", b("Talk")),
			format!("{} disconnected", b("Bob")),
		]
	);
	// ServerQuery logins are not worth a line; being moved is.
	assert_eq!(
		replay(ADMIN).server_log(),
		[connected.clone(), format!("You were moved to {} by {}", b("Talk"), b("serveradmin")),]
	);
	// Our own kick shows as the connection status, not here. A reconnect starts a new
	// session, and the log says so.
	assert_eq!(replay(KICKED).server_log(), std::slice::from_ref(&connected));
	assert_eq!(replay(SHUTDOWN).server_log(), [connected.clone(), connected]);

	// Events are stored with the server chat, so its history shows them too.
	let r = replay(CHAT);
	let db = r.store.lock().unwrap();
	let uid = r.client.state(r.id).unwrap().uid.clone();
	let stored = db.messages(&uid, ChatKind::Server, "", None, 100).unwrap();
	assert_eq!(stored.iter().filter(|m| m.event).count(), 6);
	assert_eq!(stored.iter().filter(|m| !m.event).count(), 1, "Alice's server message");
	// And they never count as unread.
	r.client.chats(r.id, |c| assert_eq!(c.unread(&ChatKey::Server), 0)).unwrap();
}

impl Replayed {
	/// The sound events, by their TeamSpeak 3 sound pack names.
	fn sounds(&self) -> Vec<&'static str> {
		self.notifications
			.iter()
			.filter_map(|n| match n {
				Notification::Sound(e) => Some(e.name),
				_ => None,
			})
			.collect()
	}
}

#[tokio::test]
async fn sound_events_match_teamspeak_packs() {
	let sounds = replay(CHAT).sounds();
	// Same story as the server chat above, plus the chat messages and the poke.
	for expected in [
		"CONNECTION_CONNECTED",
		"CLIENT_CONNECTION_CONNECTED_CURRENT_CHANNEL",
		"YOU_SWITCHED_CHANNEL",
		// Alice had already left Bob's channel when he went out of view.
		"CLIENT_SWITCHED_TO_OTHER_CHANNEL_DISAPPEARS",
		"CHAT_RECEIVED_MESSAGE_CHANNEL",
		"OTHER_RECEIVED_POKE",
	] {
		assert!(sounds.contains(&expected), "{expected} missing from {sounds:?}");
	}
	let r = replay(CHAT);
	let joined = r
		.notifications
		.iter()
		.find_map(|n| match n {
			Notification::Sound(e) if e.name == "CLIENT_CONNECTION_CONNECTED_CURRENT_CHANNEL" => {
				Some(e.clone())
			}
			_ => None,
		})
		.unwrap();
	assert_eq!((joined.client.as_str(), joined.server.as_str()), ("Bob", "TeamSpeak ]I[ Server"));
	assert_eq!(joined.connection, Some(r.id));
	assert!(
		!sounds.contains(&"CHANNEL_CREATED_BY_OTHER"),
		"channels listed at connect were not created"
	);

	assert!(replay(ADMIN).sounds().contains(&"YOU_WERE_MOVED_TO_DIFFERENT_CHANNEL"));
	assert!(replay(KICKED).sounds().contains(&"YOU_WERE_KICKED_FROM_SERVER"));
	assert!(replay(BANNED).sounds().contains(&"YOU_WERE_BANNED"));
	assert!(replay(SHUTDOWN).sounds().contains(&"CONNECTION_LOST_CONNECTION"));
}

#[tokio::test]
async fn poke_and_rejected_password() {
	let r = replay(CHAT);
	let pokes: Vec<_> = r
		.notifications
		.iter()
		.filter_map(|n| match n {
			Notification::Poke { from, from_name, text, .. } => {
				Some((*from, from_name.as_str(), text.as_str()))
			}
			_ => None,
		})
		.collect();
	assert_eq!(pokes, [(r.bob().id, "Bob", "wake up")]);

	let failures: Vec<_> = r
		.notifications
		.iter()
		.filter_map(|n| match n {
			Notification::CommandFailed { what, error, .. } => {
				Some((what.as_str(), error.as_str()))
			}
			_ => None,
		})
		.collect();
	assert_eq!(failures, [("switch channel", "ChannelInvalidPassword")]);
}

#[tokio::test]
async fn history_is_stored_and_searchable() {
	let r = replay(CHAT);
	let state = r.client.state(r.id).unwrap();
	let db = r.store.lock().unwrap();

	let lobby = state.channels.values().find(|c| c.is_default).unwrap().id;
	let channel = db.messages(&state.uid, ChatKind::Channel, &lobby.to_string(), None, 10).unwrap();
	let bodies: Vec<_> = channel.iter().map(|m| m.body.as_str()).collect();
	assert_eq!(
		bodies,
		["Hi Alice, this is [b]bold[/b] and [url=https://example.com]a link[/url]", "Hello Bob"]
	);
	let private = db.messages(&state.uid, ChatKind::Private, &r.bob().uid, None, 10).unwrap();
	assert_eq!(private.len(), 2);

	// Notifications carry the history row, so front ends can page older messages.
	let ids: Vec<_> = r
		.notifications
		.iter()
		.filter_map(|n| match n {
			Notification::Message { chat: ChatKey::Channel(c), message, .. } if *c == lobby => {
				message.history_id
			}
			_ => None,
		})
		.collect();
	assert_eq!(ids, channel.iter().map(|m| m.id).collect::<Vec<_>>());

	let hits = db.search_messages("private", 10).unwrap();
	assert_eq!(hits.len(), 2);
	assert!(db.search_messages("poke", 10).unwrap().is_empty(), "pokes are not chat history");
}

#[tokio::test]
async fn kicked_session_fails() {
	let r = replay(KICKED);
	assert_eq!(
		r.statuses(),
		[
			ConnectionStatus::Connecting,
			ConnectionStatus::Connected,
			ConnectionStatus::Failed {
				reason: "kicked from the server by serveradmin: Testing kicks".into()
			},
		]
	);
	let s = r.client.state(r.id).unwrap();
	assert!(!s.clients.contains_key(&s.own_client));
}

#[tokio::test]
async fn banned_session_fails() {
	let r = replay(BANNED);
	assert_eq!(
		r.statuses().last(),
		Some(&ConnectionStatus::Failed {
			reason: "banned from the server by serveradmin: Testing bans".into()
		})
	);
}

#[tokio::test]
async fn server_shutdown_reconnects() {
	let r = replay(SHUTDOWN);
	assert_eq!(
		r.statuses(),
		[
			ConnectionStatus::Connecting,
			ConnectionStatus::Connected,
			ConnectionStatus::Reconnecting { attempt: 1, reason: "the server shut down".into() },
			ConnectionStatus::Connected,
			ConnectionStatus::Disconnected,
		]
	);
	// The second session has its own client id; the state follows it.
	let s = r.client.state(r.id).unwrap();
	assert_eq!(s.clients[&s.own_client].name, "Erin");
	let root: Vec<_> = s.children(0).iter().map(|c| c.name.as_str()).collect();
	assert_eq!(root, ["Default Channel", "Talk", "Secret", "[cspacer]Games"]);
}

#[tokio::test]
async fn admin_changes_show_up() {
	let r = replay(ADMIN);
	let named = |s: &ServerState, name: &str| s.channels.values().find(|c| c.name == name).cloned();
	let talk = named(&r.client.state(r.id).unwrap(), "Talk").unwrap().id;

	// A channel is created, then renamed with a new topic; it keeps its id.
	let created = r.state_where(|s| named(s, "Temp").is_some());
	let temp = named(created, "Temp").unwrap();
	assert_eq!(temp.topic, "before");
	let edited = r.state_where(|s| named(s, "Temp renamed").is_some());
	let renamed = named(edited, "Temp renamed").unwrap();
	assert_eq!((renamed.id, renamed.topic.as_str()), (temp.id, "after"));
	assert!(named(edited, "Temp").is_none());

	// A sub-channel appears under Talk and goes away again.
	let inner = r.state_where(|s| named(s, "Inner").is_some());
	assert_eq!(named(inner, "Inner").unwrap().parent, talk);
	let inner_id = named(inner, "Inner").unwrap().id;
	assert!(
		r.states()
			.skip_while(|s| named(s, "Inner").is_none())
			.any(|s| !s.channels.contains_key(&inner_id))
	);

	// Hank joins a server group and leaves it again.
	let groups = |s: &ServerState| s.clients.get(&s.own_client).map(|c| c.server_groups.clone());
	let first = r.state_where(|s| groups(s).is_some_and(|g| !g.is_empty()));
	let initial = groups(first).unwrap();
	let with_group = r.state_where(|s| groups(s).is_some_and(|g| g.len() > initial.len()));
	let added: Vec<_> =
		groups(with_group).unwrap().into_iter().filter(|g| !initial.contains(g)).collect();
	assert_eq!(added.len(), 1);
	assert!(
		r.states()
			.skip_while(|s| groups(s).is_none_or(|g| !g.contains(&added[0])))
			.any(|s| groups(s).is_some_and(|g| !g.contains(&added[0])))
	);

	// Moved to Talk by the admin; the renamed channel is gone at the end.
	let last = r.client.state(r.id).unwrap();
	assert_eq!(last.own_channel(), Some(talk));
	assert!(named(&last, "Temp renamed").is_none());
	assert_eq!(r.client.status(r.id), Some(ConnectionStatus::Disconnected));
}

#[tokio::test]
async fn broken_recordings_are_rejected() {
	let client = Client::new(Handle::current(), ClientConfig::default());
	let no_init = Recording::parse("< notifyclientleftview cfid=1 ctid=0 clid=3\n").unwrap();
	assert!(client.replay(&no_init).is_err());
	assert!(client.connections().is_empty());
}
