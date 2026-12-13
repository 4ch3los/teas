//! Recorded server sessions, replayed through the same code as live connections.
//!
//! A recording is a text file with one TeamSpeak command per line, as it went over the wire:
//!
//! ```text
//! # comment
//! < initserver virtualserver_name=Teas\stest ...       received from the server
//! <L notifytextmessage targetmode=2 msg=hi ...          received, low-priority packet
//! >L sendtextmessage targetmode=2 msg=hi return_code=3  sent by us; only the name and
//!                                                       return_code matter for replay
//! ```
//!
//! TeamSpeak sends some commands (text messages, pokes) as low-priority packets, and the
//! parser checks the packet type, so the recording keeps it (`L`).
//!
//! `teas-cli connect --record <file>` writes them; tests replay them with
//! [`Client::replay`](crate::Client::replay). Lines before `initserver` (the handshake) are
//! ignored; a later `initserver` starts a new session, as after a reconnect. Incoming commands go through `tsclientlib`'s book exactly as on a live
//! connection, and the resulting events through the same handling as a live session, so
//! state snapshots, chat buffers, history and notifications can be checked without a server.

use std::collections::HashMap;
use std::fmt;
use std::sync::RwLock;

use tsclientlib::InMessage;
use tsclientlib::events::{Event, PropertyId, PropertyValue};
use tsproto_packets::packets::{Direction, Flags, OutPacket, PacketType};

use crate::client::Inner;
use crate::connection::{
	Removal, Shared, apply_book_events, publish_state, session_started, set_status,
};
use crate::notify::Notification;
use crate::state::{ConnectionId, ConnectionStatus};

/// One command of a recording.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordedLine {
	/// Sent by the server (`<`) rather than by us (`>`).
	pub incoming: bool,
	/// Sent as a low-priority command packet (`L`).
	pub low: bool,
	pub command: String,
	/// Line in the file it was parsed from, for error messages; 0 if not parsed.
	pub source_line: usize,
}

impl RecordedLine {
	/// The line as written in a recording, without a newline.
	pub fn format(incoming: bool, low: bool, command: &str) -> String {
		let dir = if incoming { '<' } else { '>' };
		let low = if low { "L" } else { "" };
		format!("{dir}{low} {command}")
	}
}

/// A parsed recording.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Recording {
	pub lines: Vec<RecordedLine>,
}

#[derive(Debug, thiserror::Error)]
pub enum ReplayError {
	#[error("line {line}: expected `<`, `<L`, `>` or `>L` and a command, or `# comment`")]
	Syntax { line: usize },
	#[error("line {line}: {error}")]
	Parse { line: usize, error: String },
	#[error("the recording has no initserver")]
	NoInitServer,
}

impl Recording {
	pub fn parse(text: &str) -> Result<Self, ReplayError> {
		let mut lines = Vec::new();
		for (i, raw) in text.lines().enumerate() {
			let line = raw.trim_end();
			if line.is_empty() || line.starts_with('#') {
				continue;
			}
			let syntax = || ReplayError::Syntax { line: i + 1 };
			let (prefix, command) = line.split_once(' ').ok_or_else(syntax)?;
			let (incoming, low) = match prefix {
				"<" => (true, false),
				"<L" => (true, true),
				">" => (false, false),
				">L" => (false, true),
				_ => return Err(syntax()),
			};
			lines.push(RecordedLine {
				incoming,
				low,
				command: command.to_owned(),
				source_line: i + 1,
			});
		}
		Ok(Self { lines })
	}
}

impl fmt::Display for Recording {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		for l in &self.lines {
			writeln!(f, "{}", RecordedLine::format(l.incoming, l.low, &l.command))?;
		}
		Ok(())
	}
}

/// Remove secrets from a command before it is written to a recording: passwords (but not
/// flags like `channel_flag_password`), channel password hashes (`cpw`) and the hardware id.
pub fn redact_command(cmd: &str) -> String {
	cmd.split(' ')
		.map(|part| match part.split_once('=') {
			Some((key, value)) if !value.is_empty() && is_secret(key) => {
				format!("{key}=redacted")
			}
			_ => part.to_owned(),
		})
		.collect::<Vec<_>>()
		.join(" ")
}

fn is_secret(key: &str) -> bool {
	(key.contains("password") && !key.contains("flag")) || key == "cpw" || key == "hwid"
}

/// Fixed server key for replays. The real one comes from the crypto handshake, which is not
/// part of a recording; only the derived server uid depends on it.
const REPLAY_SERVER_IDENTITY: &str = "MG0DAgeAAgEgAiAIXJBlj1hQbaH0Eq0DuLlCmH8bl+veTAO2+\
	k9EQjEYSgIgNnImcmKo7ls5mExb6skfK2Tw+u54aeDr0OP1ITs\
	C/50CIA8M5nmDBnmDM/gZ//4AAAAAAAAAAAAAAAAAAAAZRzOI";

/// Feed a recording into a connection's shared data, publishing notifications on `ctx`.
pub(crate) fn run(
	id: ConnectionId,
	recording: &Recording,
	shared: &RwLock<Shared>,
	ctx: &Inner,
) -> Result<(), ReplayError> {
	let header = |low: bool| {
		let p_type = if low { PacketType::CommandLow } else { PacketType::Command };
		OutPacket::new_with_dir(Direction::S2C, Flags::empty(), p_type)
	};
	let server_key = tsclientlib::Identity::new_from_str(REPLAY_SERVER_IDENTITY)
		.expect("valid replay identity")
		.key()
		.to_pub();

	set_status(id, shared, ctx, ConnectionStatus::Connecting);
	let mut book: Option<tsclientlib::data::Connection> = None;
	// return_code -> what the command was, for reporting errors like a live session.
	let mut pending: HashMap<String, &'static str> = HashMap::new();
	let mut removed = None;
	// After our own `clientdisconnect` a live session stops reading events.
	let mut by_user = false;

	for line in &recording.lines {
		let (line_no, cmd) = (line.source_line, &line.command);
		if !line.incoming {
			if cmd == "clientdisconnect" || cmd.starts_with("clientdisconnect ") {
				by_user = true;
				break;
			}
			if let Some((code, what)) = outgoing_command(cmd, book.as_ref()) {
				pending.insert(code, what);
			}
			if let Some(book) = book.as_mut() {
				let events = apply_own_update(book, cmd);
				if !events.is_empty() {
					apply_book_events(id, book, &events, shared, ctx);
				}
			}
			continue;
		}
		// Read raw by `bans`, which a replay does not ask; tsclientlib cannot parse it.
		if cmd.starts_with("notifybanlist") {
			continue;
		}
		let msg = match InMessage::new(&header(line.low).header(), cmd.as_bytes()) {
			Ok(m) => m,
			// Handshake commands like initivexpand2 are not part of the book.
			Err(_) if book.is_none() => continue,
			Err(e) => return Err(ReplayError::Parse { line: line_no, error: e.to_string() }),
		};

		if let InMessage::InitServer(init) = &msg {
			// A new session: the first, or a reconnect after the server dropped us.
			if book.is_some() {
				match removed.take() {
					Some(Removal { reason, fatal: false }) => set_status(
						id,
						shared,
						ctx,
						ConnectionStatus::Reconnecting { attempt: 1, reason },
					),
					Some(Removal { reason, fatal: true }) => {
						return Err(ReplayError::Parse {
							line: line_no,
							error: format!("reconnect after a fatal removal ({reason})"),
						});
					}
					None => {}
				}
			}
			let b = tsclientlib::data::Connection::new(server_key.clone(), init);
			set_status(id, shared, ctx, ConnectionStatus::Connected);
			session_started(id, &b, shared, ctx);
			publish_state(id, &b, shared, ctx);
			book = Some(b);
			pending.clear();
			continue;
		}
		let Some(book) = book.as_mut() else { continue };

		if let InMessage::CommandError(errors) = &msg {
			for e in errors.iter() {
				let Some(code) = &e.return_code else { continue };
				if let Some(what) = pending.remove::<str>(code.as_ref())
					&& e.id != tsclientlib::TsError::Ok
				{
					let error = tsclientlib::CommandError {
						error: e.id,
						missing_permission: e.missing_permission_id,
					};
					ctx.publish(Notification::CommandFailed {
						connection: id,
						what: what.into(),
						error: error.to_string(),
					});
				}
			}
			continue;
		}

		let mut events = match book.handle_command(&msg) {
			Ok((events, _)) => events,
			Err(e) => return Err(ReplayError::Parse { line: line_no, error: e.to_string() }),
		};
		keep_own_client_settings(book, &mut events);
		if !events.is_empty()
			&& let Some(removal) = apply_book_events(id, book, &events, shared, ctx)
		{
			removed = Some(removal);
		}
	}

	if book.is_none() {
		return Err(ReplayError::NoInitServer);
	}
	if by_user {
		set_status(id, shared, ctx, ConnectionStatus::Disconnected);
	} else if let Some(Removal { reason, fatal }) = removed {
		// A live session gives up on kicks and bans and retries otherwise.
		let status = if fatal {
			ConnectionStatus::Failed { reason }
		} else {
			ConnectionStatus::Reconnecting { attempt: 1, reason }
		};
		set_status(id, shared, ctx, status);
	}
	Ok(())
}

/// For a command we sent with a `return_code`, the code and the name a live session would
/// report it under (see `connection::command_name`).
fn outgoing_command(
	cmd: &str,
	book: Option<&tsclientlib::data::Connection>,
) -> Option<(String, &'static str)> {
	let mut parts = cmd.split(' ');
	let name = parts.next()?;
	let args: HashMap<&str, &str> = parts.filter_map(|p| p.split_once('=')).collect();
	let code = args.get("return_code")?.to_string();
	let what = match name {
		"clientmove" => {
			let own = book.map(|b| b.own_client.0.to_string());
			if args.get("clid").copied() == own.as_deref() { "switch channel" } else { "move user" }
		}
		"sendtextmessage" => "send message",
		"clientpoke" => "poke",
		"clientupdate" => "set away",
		_ => return None,
	};
	Some((code, what))
}

/// Our own `clientupdate` (mute, away): `tsclientlib` applies it to the book as soon as it
/// is sent and emits the change, without waiting for the server.
fn apply_own_update(book: &mut tsclientlib::data::Connection, cmd: &str) -> Vec<Event> {
	use tsproto_packets::commands::{CommandItem, CommandParser};

	let (name, args) = CommandParser::new(cmd.as_bytes());
	let own_id = book.own_client;
	let Some(own) = book.clients.get_mut(&own_id) else { return Vec::new() };
	if name != b"clientupdate" {
		return Vec::new();
	}
	let changed =
		|id, old| Event::PropertyChanged { id, old, invoker: None, extra: Default::default() };
	let mut events = Vec::new();
	// None: not part of this update.
	let mut away: Option<Option<String>> = None;
	for item in args {
		let CommandItem::Argument(arg) = item else { continue };
		let flag = arg.value().get_raw() == b"1";
		match arg.name() {
			b"client_input_muted" if own.input_muted != flag => {
				events.push(changed(
					PropertyId::ClientInputMuted(own_id),
					PropertyValue::Bool(own.input_muted),
				));
				own.input_muted = flag;
			}
			b"client_output_muted" if own.output_muted != flag => {
				events.push(changed(
					PropertyId::ClientOutputMuted(own_id),
					PropertyValue::Bool(own.output_muted),
				));
				own.output_muted = flag;
			}
			b"client_away" => away = Some(flag.then(String::new)),
			b"client_away_message" => {
				if let Some(Some(message)) = &mut away {
					*message = arg.value().get_str().map(|s| s.into_owned()).unwrap_or_default();
				}
			}
			_ => {}
		}
	}
	if let Some(away) = away
		&& own.away_message != away
	{
		let old = std::mem::replace(&mut own.away_message, away);
		events
			.push(changed(PropertyId::ClientAwayMessage(own_id), PropertyValue::OptionString(old)));
	}
	events
}

/// `tsclientlib` keeps our own mute and away settings authoritative: server echoes of them
/// are reverted and dropped. Do the same here so replays see the book a live session sees.
fn keep_own_client_settings(book: &mut tsclientlib::data::Connection, events: &mut Vec<Event>) {
	let own_id = book.own_client;
	let Some(own) = book.clients.get_mut(&own_id) else { return };
	events.retain(|e| {
		let Event::PropertyChanged { id, old, .. } = e else { return true };
		match (id, old) {
			(PropertyId::ClientInputMuted(c), PropertyValue::Bool(b)) if *c == own_id => {
				own.input_muted = *b;
			}
			(PropertyId::ClientOutputMuted(c), PropertyValue::Bool(b)) if *c == own_id => {
				own.output_muted = *b;
			}
			(PropertyId::ClientInputHardwareEnabled(c), PropertyValue::Bool(b)) if *c == own_id => {
				own.input_hardware_enabled = *b;
			}
			(PropertyId::ClientOutputHardwareEnabled(c), PropertyValue::Bool(b))
				if *c == own_id =>
			{
				own.output_hardware_enabled = *b;
			}
			(PropertyId::ClientOutputOnlyMuted(c), PropertyValue::Bool(b)) if *c == own_id => {
				own.output_only_muted = *b;
			}
			(PropertyId::ClientAwayMessage(c), PropertyValue::OptionString(s)) if *c == own_id => {
				own.away_message = s.clone();
			}
			_ => return true,
		}
		false
	});
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn parses_and_prints() {
		let text = "# header\n< initserver a=1\n\n>L clientmove clid=1 cid=2 return_code=4\n";
		let rec = Recording::parse(text).unwrap();
		let line = |incoming, low, command: &str, source_line| RecordedLine {
			incoming,
			low,
			command: command.into(),
			source_line,
		};
		assert_eq!(
			rec.lines,
			[
				line(true, false, "initserver a=1", 2),
				line(false, true, "clientmove clid=1 cid=2 return_code=4", 4),
			]
		);
		assert_eq!(rec.to_string(), "< initserver a=1\n>L clientmove clid=1 cid=2 return_code=4\n");
		assert!(matches!(Recording::parse("oops"), Err(ReplayError::Syntax { line: 1 })));
		assert!(matches!(Recording::parse("<X a"), Err(ReplayError::Syntax { line: 1 })));
	}

	#[test]
	fn redacts_secrets() {
		assert_eq!(
			redact_command(
				"clientinit client_nickname=x client_server_password=abc hwid=123,456 client_default_channel_password"
			),
			"clientinit client_nickname=x client_server_password=redacted hwid=redacted client_default_channel_password"
		);
		assert_eq!(
			redact_command("clientmove clid=1 cid=3 cpw=abc= return_code=2"),
			"clientmove clid=1 cid=3 cpw=redacted return_code=2"
		);
		assert_eq!(
			redact_command("channellist channel_flag_password=1"),
			"channellist channel_flag_password=1"
		);
	}

	#[test]
	fn names_outgoing_commands() {
		assert_eq!(
			outgoing_command("sendtextmessage targetmode=2 msg=hi return_code=7", None),
			Some(("7".into(), "send message"))
		);
		assert_eq!(outgoing_command("sendtextmessage targetmode=2 msg=hi", None), None);
	}
}
