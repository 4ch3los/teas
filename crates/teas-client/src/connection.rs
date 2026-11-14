//! One server connection: a task that owns the `tsclientlib` connection, applies actions,
//! turns events into notifications and reconnects when the connection drops.

use std::collections::{HashMap, HashSet};
use std::iter;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use futures::StreamExt;
use teas_audio::{OutPacket, TalkerId};
use tokio::sync::mpsc;
use tokio::time::{Instant, sleep_until};
use tracing::{debug, info, warn};
use tsclientlib::Reason;
use tsclientlib::events::Event;
use tsclientlib::messages::c2s;
use tsclientlib::prelude::*;
use tsclientlib::{
	ChannelId, ClientId, DisconnectOptions, Identity, MessageHandle, MessageTarget as TsTarget,
	StreamItem,
};
use tsproto_packets::packets::AudioData;

use crate::action::{ConnectParams, MessageTarget};
use crate::chat::{ChatBuffers, ChatKey, ChatMessage};
use crate::client::Inner;
use crate::notify::Notification;
use crate::state::{ConnectionId, ConnectionStatus, ServerState};

/// Give up after this many reconnect attempts in a row.
const MAX_ATTEMPTS: u32 = 8;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

/// Commands for one connection task.
#[derive(Debug)]
pub(crate) enum Command {
	Disconnect(Option<String>),
	Reconnect,
	/// Drop the current connection and connect again, e.g. after a network change.
	ForceReconnect,
	SwitchChannel {
		channel: u64,
		password: Option<String>,
	},
	MoveClient {
		client: u16,
		channel: u64,
	},
	SendMessage {
		target: MessageTarget,
		text: String,
	},
	Poke {
		client: u16,
		text: String,
	},
	Kick {
		client: u16,
		from_server: bool,
		reason: Option<String>,
	},
	Ban {
		client: u16,
		duration: Option<Duration>,
		reason: Option<String>,
	},
	SetAway(Option<String>),
	SetMuted {
		input: bool,
		output: bool,
	},
	Audio(OutPacket),
}

/// Data of one connection that front ends can read at any time.
#[derive(Debug, Default)]
pub(crate) struct Shared {
	pub status: Option<ConnectionStatus>,
	pub state: Arc<ServerState>,
	pub chats: ChatBuffers,
	pub params: ConnectParams,
}

/// How a session with the server ended.
enum Ended {
	/// The user closed the tab.
	ByUser,
	/// Retrying makes sense.
	Retry(String),
	/// Retrying would fail the same way (wrong password, banned, kicked).
	Fatal(String),
}

pub(crate) async fn run(
	id: ConnectionId,
	mut rx: mpsc::UnboundedReceiver<Command>,
	shared: Arc<RwLock<Shared>>,
	ctx: Arc<Inner>,
) {
	let mut attempt = 0u32;
	let mut identity = None;
	loop {
		let status = if attempt == 0 {
			ConnectionStatus::Connecting
		} else {
			let reason = match &shared.read().unwrap().status {
				Some(ConnectionStatus::Reconnecting { reason, .. }) => reason.clone(),
				_ => String::new(),
			};
			ConnectionStatus::Reconnecting { attempt, reason }
		};
		set_status(id, &shared, &ctx, status);

		let params = shared.read().unwrap().params.clone();
		let ended = session(id, &params, &mut identity, &mut rx, &shared, &ctx).await;
		if let Some(audio) = &ctx.audio {
			audio.remove_connection(id.0);
		}

		let failure = match ended {
			Ended::ByUser => {
				set_status(id, &shared, &ctx, ConnectionStatus::Disconnected);
				break;
			}
			Ended::Retry(reason) if attempt < MAX_ATTEMPTS => {
				attempt += 1;
				warn!(?id, %reason, attempt, "connection lost, retrying");
				set_status(
					id,
					&shared,
					&ctx,
					ConnectionStatus::Reconnecting { attempt, reason: reason.clone() },
				);
				let delay = Duration::from_secs((1u64 << (attempt - 1).min(5)).min(30));
				match wait_or_command(&mut rx, delay).await {
					Some(Command::Disconnect(_)) | None => {
						set_status(id, &shared, &ctx, ConnectionStatus::Disconnected);
						break;
					}
					_ => continue,
				}
			}
			Ended::Retry(reason) | Ended::Fatal(reason) => reason,
		};

		// Failed: wait for the user to retry or close the tab.
		set_status(id, &shared, &ctx, ConnectionStatus::Failed { reason: failure });
		loop {
			match rx.recv().await {
				Some(Command::Reconnect | Command::ForceReconnect) => {
					attempt = 0;
					break;
				}
				Some(Command::Disconnect(_)) | None => {
					set_status(id, &shared, &ctx, ConnectionStatus::Disconnected);
					ctx.connection_closed(id);
					return;
				}
				Some(other) => ctx.publish(Notification::CommandFailed {
					connection: id,
					what: command_name(&other).into(),
					error: "not connected".into(),
				}),
			}
		}
	}
	ctx.connection_closed(id);
}

/// Sleep, but return early with any command that arrives.
async fn wait_or_command(
	rx: &mut mpsc::UnboundedReceiver<Command>,
	delay: Duration,
) -> Option<Command> {
	let deadline = Instant::now() + delay;
	loop {
		tokio::select! {
			_ = sleep_until(deadline) => return Some(Command::Reconnect),
			cmd = rx.recv() => match cmd {
				Some(Command::Audio(_)) => continue,
				other => return other,
			},
		}
	}
}

/// Record and publish a status change. Setting the same status again publishes nothing.
pub(crate) fn set_status(
	id: ConnectionId,
	shared: &RwLock<Shared>,
	ctx: &Inner,
	status: ConnectionStatus,
) {
	{
		let mut shared = shared.write().unwrap();
		if shared.status.as_ref() == Some(&status) {
			return;
		}
		shared.status = Some(status.clone());
	}
	ctx.publish(Notification::Status { connection: id, status });
}

fn command_name(c: &Command) -> &'static str {
	match c {
		Command::Disconnect(_) => "disconnect",
		Command::Reconnect | Command::ForceReconnect => "reconnect",
		Command::SwitchChannel { .. } => "switch channel",
		Command::MoveClient { .. } => "move user",
		Command::SendMessage { .. } => "send message",
		Command::Poke { .. } => "poke",
		Command::Kick { from_server: false, .. } => "kick from channel",
		Command::Kick { from_server: true, .. } => "kick from server",
		Command::Ban { .. } => "ban",
		Command::SetAway(_) => "set away",
		Command::SetMuted { .. } => "set mute",
		Command::Audio(_) => "audio",
	}
}

pub(crate) fn export_identity(identity: &Identity) -> String {
	format!("{}V{}", identity.counter(), identity.key().to_ts())
}

/// One connected session, from connect until it ends.
async fn session(
	id: ConnectionId,
	params: &ConnectParams,
	identity: &mut Option<Identity>,
	rx: &mut mpsc::UnboundedReceiver<Command>,
	shared: &RwLock<Shared>,
	ctx: &Inner,
) -> Ended {
	// Identity: imported, reused from an earlier attempt, or freshly created.
	let ident = match (identity.as_ref(), &params.identity) {
		(Some(i), _) => i.clone(),
		(None, Some(s)) => match Identity::new_from_str(s) {
			Ok(i) => i,
			Err(e) => return Ended::Fatal(format!("invalid identity: {e}")),
		},
		(None, None) => {
			let i = tokio::task::spawn_blocking(Identity::create).await.expect("identity task");
			ctx.publish(Notification::IdentityCreated {
				connection: id,
				export: export_identity(&i),
				uid: i.key().to_pub().get_uid(),
			});
			i
		}
	};
	*identity = Some(ident.clone());

	let voice = ctx.voice();
	let mut options = tsclientlib::Connection::build(params.address.clone())
		.identity(ident)
		.name(if params.nickname.is_empty() {
			"Teas user".to_string()
		} else {
			params.nickname.clone()
		})
		.input_muted(voice.input_muted)
		.output_muted(voice.output_muted)
		.log_commands(params.verbose >= 1)
		.log_packets(params.verbose >= 2)
		.log_udp_packets(params.verbose >= 3);
	if let Some(pw) = &params.server_password {
		options = options.password(pw.clone());
	}
	if let Some(ch) = &params.default_channel {
		options = options.channel(ch.clone());
		if let Some(pw) = &params.default_channel_password {
			options = options.channel_password(pw.clone());
		}
	}

	let mut con = match options.connect() {
		Ok(c) => c,
		Err(e) => return classify(&e),
	};

	// Wait for the initial book, still honouring a Disconnect.
	let deadline = Instant::now() + CONNECT_TIMEOUT;
	loop {
		let step = {
			let mut events = con.events();
			tokio::select! {
				_ = sleep_until(deadline) => return Ended::Retry("timed out while connecting".into()),
				cmd = rx.recv() => Err(cmd),
				ev = events.next() => Ok(ev),
			}
		};
		match step {
			Ok(Some(Ok(StreamItem::BookEvents(_)))) => break,
			Ok(Some(Ok(StreamItem::IdentityLevelIncreasing(level)))) => {
				info!(?id, level, "server requires a higher identity level, computing");
			}
			Ok(Some(Ok(StreamItem::IdentityLevelIncreased))) => {
				if let Some(upgraded) = con.get_options().get_identity() {
					info!(?id, level = upgraded.level(), "identity level increased");
					*identity = Some(upgraded.clone());
					ctx.publish(Notification::IdentityUpgraded {
						connection: id,
						export: export_identity(upgraded),
						level: upgraded.level(),
					});
				}
			}
			Ok(Some(Ok(_))) => {}
			Ok(Some(Err(e))) => return classify(&e),
			Ok(None) => return Ended::Retry("connection closed while connecting".into()),
			Err(Some(Command::Disconnect(_))) | Err(None) => return Ended::ByUser,
			Err(Some(_)) => {} // ignore other commands until connected
		}
	}

	set_status(id, shared, ctx, ConnectionStatus::Connected);
	if let Ok(book) = con.get_state() {
		publish_state(id, book, shared, ctx);
		if let Some(store) = &ctx.store {
			let _ = store.lock().unwrap().touch_recent_server(&params.address, now_ms());
		}
		debug!(server = %book.server.name, "connected");
	}

	let mut talking: HashSet<u16> = HashSet::new();
	let mut own_talking = false;
	let mut talk_tick = tokio::time::interval(Duration::from_millis(100));
	let mut pending: HashMap<MessageHandle, &'static str> = HashMap::new();
	let mut removed_by_server: Option<Removal> = None;

	loop {
		enum Step {
			Cmd(Option<Command>),
			Event(Option<Result<StreamItem, tsclientlib::Error>>),
			Tick,
		}
		let step = {
			let mut events = con.events();
			tokio::select! {
				cmd = rx.recv() => Step::Cmd(cmd),
				ev = events.next() => Step::Event(ev),
				_ = talk_tick.tick() => Step::Tick,
			}
		};

		match step {
			Step::Cmd(None) | Step::Cmd(Some(Command::Disconnect(None))) => {
				let _ = con.disconnect(DisconnectOptions::new());
				drain(&mut con).await;
				return Ended::ByUser;
			}
			Step::Cmd(Some(Command::Disconnect(Some(msg)))) => {
				let _ = con.disconnect(DisconnectOptions::new().message(msg));
				drain(&mut con).await;
				return Ended::ByUser;
			}
			Step::Cmd(Some(Command::ForceReconnect)) => {
				let _ = con.disconnect(DisconnectOptions::new());
				return Ended::Retry("network changed".into());
			}
			Step::Cmd(Some(Command::Reconnect)) => {}
			Step::Cmd(Some(Command::Audio(packet))) => {
				if let Err(e) = con.send_audio(packet) {
					debug!(%e, "failed to send audio");
				}
			}
			Step::Cmd(Some(cmd)) => {
				let name = command_name(&cmd);
				match apply_command(&mut con, cmd) {
					Ok(Some(handle)) => {
						pending.insert(handle, name);
					}
					Ok(None) => {}
					Err(e) => ctx.publish(Notification::CommandFailed {
						connection: id,
						what: name.into(),
						error: e.to_string(),
					}),
				}
			}
			Step::Tick => {
				if let Some(audio) = &ctx.audio {
					let now: HashSet<u16> = audio
						.talkers()
						.into_iter()
						.filter(|t| t.connection == id.0)
						.map(|t| t.client)
						.collect();
					for c in now.difference(&talking) {
						ctx.publish(Notification::Talking {
							connection: id,
							client: *c,
							talking: true,
						});
					}
					for c in talking.difference(&now) {
						ctx.publish(Notification::Talking {
							connection: id,
							client: *c,
							talking: false,
						});
					}
					talking = now;
					let own = audio.is_transmitting() && ctx.voice().sends_to(id);
					if own != own_talking {
						own_talking = own;
						ctx.publish(Notification::OwnTalking { talking: own });
					}
				}
			}
			Step::Event(None) => {
				return match removed_by_server {
					Some(Removal { reason, fatal: true }) => Ended::Fatal(reason),
					Some(Removal { reason, fatal: false }) => Ended::Retry(reason),
					None => Ended::Retry("connection closed by server".into()),
				};
			}
			Step::Event(Some(Err(e))) => return classify(&e),
			Step::Event(Some(Ok(item))) => match item {
				StreamItem::BookEvents(events) => {
					if let Ok(book) = con.get_state()
						&& let Some(removal) = apply_book_events(id, book, &events, shared, ctx)
					{
						removed_by_server = Some(removal);
					}
				}
				StreamItem::Audio(packet) => {
					if ctx.voice().plays_from(id)
						&& let Some(audio) = &ctx.audio
					{
						let from = match packet.data().data() {
							AudioData::S2C { from, .. } | AudioData::S2CWhisper { from, .. } => {
								*from
							}
							_ => continue,
						};
						audio.play(TalkerId { connection: id.0, client: from }, packet);
					}
				}
				StreamItem::DisconnectedTemporarily(reason) => {
					info!(?id, ?reason, "temporarily disconnected, tsclientlib reconnects");
					set_status(
						id,
						shared,
						ctx,
						ConnectionStatus::Reconnecting {
							attempt: 1,
							reason: format!("{reason:?}"),
						},
					);
				}
				StreamItem::MessageResult(handle, result) => {
					if let Some(what) = pending.remove(&handle)
						&& let Err(e) = result
					{
						ctx.publish(Notification::CommandFailed {
							connection: id,
							what: what.into(),
							error: e.to_string(),
						});
					}
				}
				_ => {}
			},
		}

		// Recover the "Connected" status after a temporary disconnect.
		if matches!(shared.read().unwrap().status, Some(ConnectionStatus::Reconnecting { .. }))
			&& con.get_state().is_ok()
			&& con.can_send_audio() | con.can_receive_audio()
		{
			set_status(id, shared, ctx, ConnectionStatus::Connected);
		}
	}
}

async fn drain(con: &mut tsclientlib::Connection) {
	let _ = tokio::time::timeout(
		Duration::from_secs(3),
		con.events().for_each(|_| futures::future::ready(())),
	)
	.await;
}

fn classify(e: &tsclientlib::Error) -> Ended {
	use tsclientlib::{Error as E, TsError};
	match e {
		// After a long network outage the server still holds our old client until it times
		// out, and refuses the new one as a clone. Retrying gets in once the old one is gone.
		E::ConnectTs(TsError::ClientTooManyClonesConnected) => Ended::Retry(e.to_string()),
		E::ConnectTs(_) | E::IdentityLevel(_) | E::ServerUidMismatch(_) => {
			Ended::Fatal(e.to_string())
		}
		_ => Ended::Retry(e.to_string()),
	}
}

// The error type is tsclientlib's; boxing it here would only move the allocation.
#[allow(clippy::result_large_err)]
fn apply_command(
	con: &mut tsclientlib::Connection,
	cmd: Command,
) -> Result<Option<MessageHandle>, tsclientlib::Error> {
	match cmd {
		Command::SwitchChannel { channel, password } => {
			let state = con.get_state()?;
			let own =
				state.clients.get(&state.own_client).ok_or(tsclientlib::Error::NotConnected)?;
			let mut part = own.client_move(ChannelId(channel));
			if let Some(pw) = &password {
				part = part.set_password(pw);
			}
			let msg = c2s::OutClientMoveMessage::new(&mut iter::once(part));
			Ok(Some(msg.send_with_result(con)?))
		}
		Command::MoveClient { client, channel } => {
			let state = con.get_state()?;
			let c = state.clients.get(&ClientId(client)).ok_or(tsclientlib::Error::NotConnected)?;
			let part = c.client_move(ChannelId(channel));
			let msg = c2s::OutClientMoveMessage::new(&mut iter::once(part));
			Ok(Some(msg.send_with_result(con)?))
		}
		Command::SendMessage { target, text } => {
			let target = match target {
				MessageTarget::Server => TsTarget::Server,
				MessageTarget::Channel => TsTarget::Channel,
				MessageTarget::Client(c) => TsTarget::Client(ClientId(c)),
			};
			let msg = con.get_state()?.send_message(target, &text);
			Ok(Some(msg.send_with_result(con)?))
		}
		Command::Poke { client, text } => {
			let msg = con.get_state()?.send_message(TsTarget::Poke(ClientId(client)), &text);
			Ok(Some(msg.send_with_result(con)?))
		}
		// Kick and ban are built directly: the target may sit in a channel we are not
		// subscribed to, so it need not be in our book.
		Command::Kick { client, from_server, reason } => {
			let part = c2s::OutClientKickPart {
				client_id: ClientId(client),
				reason: if from_server { Reason::KickServer } else { Reason::KickChannel },
				reason_message: reason.filter(|r| !r.is_empty()).map(Into::into),
			};
			let msg = c2s::OutClientKickMessage::new(&mut iter::once(part));
			Ok(Some(msg.send_with_result(con)?))
		}
		Command::Ban { client, duration, reason } => {
			let part = c2s::OutBanClientPart {
				client_id: ClientId(client),
				// TeamSpeak reads a missing time as permanent.
				time: duration.map(|d| time::Duration::seconds(d.as_secs() as i64)),
				ban_reason: reason.filter(|r| !r.is_empty()).map(Into::into),
			};
			let msg = c2s::OutBanClientMessage::new(&mut iter::once(part));
			Ok(Some(msg.send_with_result(con)?))
		}
		Command::SetAway(message) => {
			let msg = con.get_state()?.client_update().set_away(message.as_deref());
			msg.send(con)?;
			Ok(None)
		}
		Command::SetMuted { input, output } => {
			let msg =
				con.get_state()?.client_update().set_input_muted(input).set_output_muted(output);
			msg.send(con)?;
			Ok(None)
		}
		Command::Disconnect(_)
		| Command::Reconnect
		| Command::ForceReconnect
		| Command::Audio(_) => Ok(None),
	}
}

/// Turn one batch of book events into chat messages, pokes and a new state snapshot.
///
/// Shared by live connections and [`crate::replay`], so recorded sessions exercise the same
/// code. Returns why, if the batch removed our own client from the server.
pub(crate) fn apply_book_events(
	id: ConnectionId,
	book: &tsclientlib::data::Connection,
	events: &[Event],
	shared: &RwLock<Shared>,
	ctx: &Inner,
) -> Option<Removal> {
	let mut removed = None;
	for ev in events {
		match ev {
			Event::Message { target, invoker, message } => {
				handle_message(id, book, target, invoker, message, shared, ctx);
			}
			Event::PropertyRemoved {
				id: tsclientlib::events::PropertyId::Client(c),
				invoker,
				extra,
				..
			} if *c == book.own_client => {
				removed = Some(Removal::new(
					invoker.as_ref().map(|i| i.name.as_str()),
					extra.reason,
					extra.message.as_deref(),
				));
			}
			_ => {}
		}
	}
	publish_state(id, book, shared, ctx);
	removed
}

/// Why the server removed our own client, and whether reconnecting can help.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Removal {
	pub reason: String,
	/// Kicks and bans: connecting again would be rude or fail the same way.
	pub fatal: bool,
}

impl Removal {
	/// `by` is the invoker's name, `message` the free-text reason given with a kick or ban.
	pub fn new(
		by: Option<&str>,
		reason: Option<tsclientlib::Reason>,
		message: Option<&str>,
	) -> Self {
		use tsclientlib::Reason as R;
		let by = |what: &str| match by {
			Some(name) => format!("{what} by {name}"),
			None => what.to_owned(),
		};
		let (reason, fatal) = match reason {
			Some(R::KickServer) => (by("kicked from the server"), true),
			Some(R::KickServerBan) => (by("banned from the server"), true),
			Some(R::Serverstop | R::ClientdisconnectServerShutdown) => {
				("the server shut down".to_owned(), false)
			}
			Some(R::LostConnection) => ("the server lost the connection".to_owned(), false),
			_ => (by("removed from the server"), true),
		};
		let reason = match message.map(str::trim).filter(|m| !m.is_empty()) {
			Some(m) if fatal => format!("{reason}: {m}"),
			_ => reason,
		};
		Self { reason, fatal }
	}
}

pub(crate) fn publish_state(
	id: ConnectionId,
	book: &tsclientlib::data::Connection,
	shared: &RwLock<Shared>,
	ctx: &Inner,
) {
	let state = Arc::new(ServerState::from_book(book));
	shared.write().unwrap().state = state.clone();
	ctx.publish(Notification::State { connection: id, state });
}

/// Decide which chat a message belongs to.
///
/// For private messages the "other side" is the sender, unless we sent it, in which case it
/// is the target.
pub(crate) fn chat_for(
	state: &ServerState,
	target: &TsTarget,
	invoker_id: u16,
) -> Option<(ChatKey, u16)> {
	match target {
		TsTarget::Server => Some((ChatKey::Server, invoker_id)),
		TsTarget::Channel => Some((ChatKey::Channel(state.own_channel()?), invoker_id)),
		TsTarget::Client(to) => {
			let other = if invoker_id == state.own_client { to.0 } else { invoker_id };
			let uid = state
				.clients
				.get(&other)
				.map(|c| c.uid.clone())
				.filter(|u| !u.is_empty())
				.unwrap_or_else(|| format!("client:{other}"));
			Some((ChatKey::Private { uid }, invoker_id))
		}
		TsTarget::Poke(_) => None,
	}
}

fn handle_message(
	id: ConnectionId,
	book: &tsclientlib::data::Connection,
	target: &TsTarget,
	invoker: &tsclientlib::Invoker,
	text: &str,
	shared: &RwLock<Shared>,
	ctx: &Inner,
) {
	if let TsTarget::Poke(_) = target {
		ctx.publish(Notification::Poke {
			connection: id,
			from: invoker.id.0,
			from_name: invoker.name.clone(),
			text: text.to_owned(),
		});
		return;
	}
	let state = ServerState::from_book(book);
	let Some((chat, _)) = chat_for(&state, target, invoker.id.0) else { return };
	let mut message = ChatMessage {
		sender_id: invoker.id.0,
		sender_uid: invoker.uid.as_ref().map(|u| u.as_ref().to_string()).unwrap_or_default(),
		sender_name: invoker.name.clone(),
		body: text.to_owned(),
		sent_at: now_ms(),
		own: invoker.id.0 == state.own_client,
		history_id: None,
	};

	if let Some(store) = &ctx.store {
		let (kind, target_key) = match &chat {
			ChatKey::Server => (teas_store::ChatKind::Server, String::new()),
			ChatKey::Channel(c) => (teas_store::ChatKind::Channel, c.to_string()),
			ChatKey::Private { uid } => (teas_store::ChatKind::Private, uid.clone()),
		};
		let res = store.lock().unwrap().insert_message(&teas_store::NewMessage {
			server_uid: &state.uid,
			kind,
			target: &target_key,
			sender_uid: &message.sender_uid,
			sender_name: &message.sender_name,
			body: &message.body,
			sent_at: message.sent_at,
		});
		match res {
			Ok(row) => message.history_id = Some(row),
			Err(e) => warn!(%e, "could not store message"),
		}
	}

	shared.write().unwrap().chats.push(chat.clone(), message.clone());
	ctx.publish(Notification::Message { connection: id, chat, message });
}

pub(crate) fn now_ms() -> i64 {
	std::time::SystemTime::now()
		.duration_since(std::time::UNIX_EPOCH)
		.map(|d| d.as_millis() as i64)
		.unwrap_or(0)
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::state::tests::sample;

	#[test]
	fn clone_refusal_is_retried() {
		use tsclientlib::{Error as E, TsError};
		let clones = E::ConnectTs(TsError::ClientTooManyClonesConnected);
		assert!(matches!(classify(&clones), Ended::Retry(_)));
		let password = E::ConnectTs(TsError::ServerInvalidPassword);
		assert!(matches!(classify(&password), Ended::Fatal(_)));
	}

	#[test]
	fn removal_reasons() {
		use tsclientlib::Reason as R;
		let r = |by, reason| {
			let r = Removal::new(by, reason, None);
			(r.reason, r.fatal)
		};
		assert_eq!(
			r(Some("op"), Some(R::KickServer)),
			("kicked from the server by op".into(), true)
		);
		assert_eq!(
			r(Some("op"), Some(R::KickServerBan)),
			("banned from the server by op".into(), true)
		);
		assert_eq!(r(None, Some(R::Serverstop)), ("the server shut down".into(), false));
		assert_eq!(
			r(None, Some(R::ClientdisconnectServerShutdown)),
			("the server shut down".into(), false)
		);
		assert_eq!(r(None, None), ("removed from the server".into(), true));
		let with = |reason, message| Removal::new(Some("op"), Some(reason), message).reason;
		assert_eq!(with(R::KickServer, Some("spam")), "kicked from the server by op: spam");
		assert_eq!(with(R::KickServer, Some("  ")), "kicked from the server by op");
		// The server's own shutdown text adds nothing to the reconnect state.
		assert_eq!(with(R::Serverstop, Some("Server shutdown")), "the server shut down");
	}

	#[test]
	fn routes_messages_to_chats() {
		let s = sample(); // own client 1 in channel 10
		assert_eq!(chat_for(&s, &TsTarget::Server, 2).unwrap().0, ChatKey::Server);
		assert_eq!(chat_for(&s, &TsTarget::Channel, 2).unwrap().0, ChatKey::Channel(10));
		// Incoming private message: chat with the sender.
		assert_eq!(
			chat_for(&s, &TsTarget::Client(ClientId(1)), 3).unwrap().0,
			ChatKey::Private { uid: "uid3".into() }
		);
		// Our own echoed private message: chat with the recipient.
		assert_eq!(
			chat_for(&s, &TsTarget::Client(ClientId(3)), 1).unwrap().0,
			ChatKey::Private { uid: "uid3".into() }
		);
		assert!(chat_for(&s, &TsTarget::Poke(ClientId(1)), 2).is_none());
	}
}
