//! The server's ban list: asking for it and removing bans.
//!
//! `tsclientlib` declares `notifybanlist` with a typed `ip`, but servers send it empty for
//! bans by unique id or name, and as a pattern for address bans, so its parser drops the
//! whole list. The list is therefore read from the raw command, through a listener on the
//! received commands of the protocol connection, and parsed here.

use std::collections::HashMap;
use std::iter;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use tokio::sync::mpsc;
use tracing::debug;
use tsclientlib::messages::c2s;
use tsclientlib::prelude::*;
use tsclientlib::{MessageHandle, TsError};
use tsproto_packets::commands::{CommandItem, CommandParser};
use tsproto_packets::packets::PacketType;

use crate::client::Inner;
use crate::notify::Notification;
use crate::state::ConnectionId;

/// One ban. A ban matches a connecting user by any of `ip`, `name` and `uid` that is set
/// (the first two are regular expressions on the server).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Ban {
	pub id: u32,
	/// Address or address pattern; empty when the ban does not cover addresses.
	pub ip: String,
	/// Nickname pattern; empty when the ban does not cover names.
	pub name: String,
	/// Unique id; empty when the ban does not cover one.
	pub uid: String,
	/// myTeamSpeak id; empty when the ban does not cover one.
	pub mytsid: String,
	/// The nickname the banned user had when banned, if the server knows it.
	pub last_nickname: String,
	/// When the ban was made, in seconds since 1970.
	pub created: i64,
	/// How long it lasts in seconds; 0 is permanent.
	pub duration: u64,
	pub invoker_name: String,
	pub invoker_database_id: u64,
	pub invoker_uid: String,
	pub reason: String,
	/// How often the ban kept someone out.
	pub enforcements: u32,
}

impl Ban {
	pub fn is_permanent(&self) -> bool {
		self.duration == 0
	}

	/// When the ban ends, in seconds since 1970; `None` for permanent bans.
	pub fn expires(&self) -> Option<i64> {
		(!self.is_permanent())
			.then(|| self.created.saturating_add(i64::try_from(self.duration).unwrap_or(i64::MAX)))
	}

	/// Seconds left at `now` (seconds since 1970): `None` for permanent bans, 0 once over.
	/// Servers remove ended bans by themselves, but a list may be older than that.
	pub fn remaining(&self, now: i64) -> Option<u64> {
		self.expires().map(|end| u64::try_from(end.saturating_sub(now)).unwrap_or(0))
	}

	/// Who or what is banned, for a list: the last nickname, else the name pattern, the
	/// unique id, the address or the myTeamSpeak id.
	pub fn label(&self) -> &str {
		[&self.last_nickname, &self.name, &self.uid, &self.ip, &self.mytsid]
			.into_iter()
			.find(|s| !s.is_empty())
			.map(String::as_str)
			.unwrap_or("")
	}
}

/// Why the ban list could not be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BanListError {
	/// The server's answer.
	pub message: String,
	/// We lack the permission to see bans (`b_client_ban_list`).
	pub permission_denied: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum BanCommand {
	List,
	Remove(u32),
	RemoveAll,
}

impl BanCommand {
	pub fn name(&self) -> &'static str {
		match self {
			BanCommand::List => "list bans",
			BanCommand::Remove(_) => "remove the ban",
			BanCommand::RemoveAll => "remove all bans",
		}
	}
}

/// The parts of `notifybanlist` commands, in the order received.
pub(crate) fn parse_ban_list(content: &[u8]) -> Option<Vec<Ban>> {
	let (name, args) = CommandParser::new(content);
	if name != b"notifybanlist" {
		return None;
	}
	let mut bans = Vec::new();
	let mut ban = Ban::default();
	let mut any = false;
	for item in args.chain(iter::once(CommandItem::NextCommand)) {
		match item {
			CommandItem::NextCommand => {
				if std::mem::take(&mut any) {
					bans.push(std::mem::take(&mut ban));
				}
			}
			CommandItem::Argument(arg) => {
				any = true;
				let value = arg.value().get_str().map(|v| v.into_owned()).unwrap_or_default();
				let number = || value.trim().parse::<i64>().unwrap_or(0);
				match arg.name() {
					b"banid" => ban.id = number().try_into().unwrap_or(0),
					b"ip" => ban.ip = value,
					b"name" => ban.name = value,
					b"uid" => ban.uid = value,
					b"mytsid" => ban.mytsid = value,
					b"lastnickname" => ban.last_nickname = value,
					b"created" => ban.created = number(),
					b"duration" => ban.duration = number().try_into().unwrap_or(0),
					b"invokername" => ban.invoker_name = value,
					b"invokercldbid" => ban.invoker_database_id = number().try_into().unwrap_or(0),
					b"invokeruid" => ban.invoker_uid = value,
					b"reason" => ban.reason = value,
					b"enforcements" => ban.enforcements = number().try_into().unwrap_or(0),
					_ => {}
				}
			}
		}
	}
	Some(bans)
}

/// The answer to `banlist`: an empty list is an error to TeamSpeak.
fn list_result(
	result: &Result<(), tsclientlib::CommandError>,
	bans: Vec<Ban>,
) -> Result<Vec<Ban>, BanListError> {
	match result {
		Ok(()) => Ok(bans),
		Err(e) if e.error == TsError::DatabaseEmptyResult => Ok(Vec::new()),
		Err(e) => Err(BanListError {
			message: e.to_string(),
			permission_denied: e.missing_permission.is_some()
				|| matches!(e.error, TsError::PermissionsClientInsufficient | TsError::Permissions),
		}),
	}
}

/// The ban list being collected and removals waiting for their answer, for one session.
pub(crate) struct BanState {
	id: ConnectionId,
	raw_tx: mpsc::UnboundedSender<Vec<u8>>,
	raw_rx: mpsc::UnboundedReceiver<Vec<u8>>,
	/// Listeners from earlier requests stay with the protocol connection; only the newest
	/// one forwards, so a list arrives once.
	generation: Arc<AtomicU64>,
	request: Option<MessageHandle>,
	ops: HashMap<MessageHandle, &'static str>,
}

impl BanState {
	pub fn new(id: ConnectionId) -> Self {
		let (raw_tx, raw_rx) = mpsc::unbounded_channel();
		Self {
			id,
			raw_tx,
			raw_rx,
			generation: Arc::new(AtomicU64::new(0)),
			request: None,
			ops: HashMap::new(),
		}
	}

	/// Forward received `notifybanlist` commands to us. Added before each request: the
	/// protocol connection, and its listeners, are replaced when `tsclientlib` reconnects.
	#[allow(clippy::result_large_err)] // tsclientlib's error type
	fn listen(&self, con: &mut tsclientlib::Connection) -> Result<(), tsclientlib::Error> {
		let client = con.get_tsproto_client_mut()?;
		let current = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
		let generation = self.generation.clone();
		let tx = self.raw_tx.clone();
		client.event_listeners.push(Box::new(move |event| {
			let tsproto::connection::Event::ReceivePacket(packet) = event else { return };
			if !matches!(
				packet.header().packet_type(),
				PacketType::Command | PacketType::CommandLow
			) || generation.load(Ordering::SeqCst) != current
			{
				return;
			}
			let content = packet.content();
			if content.starts_with(b"notifybanlist ") || content == b"notifybanlist" {
				let _ = tx.send(content.to_vec());
			}
		}));
		Ok(())
	}

	fn failed(&self, ctx: &Inner, what: &str, error: String) {
		ctx.publish(Notification::CommandFailed { connection: self.id, what: what.into(), error });
	}

	pub fn command(&mut self, con: &mut tsclientlib::Connection, cmd: BanCommand, ctx: &Inner) {
		let what = cmd.name();
		let sent = match cmd {
			BanCommand::List => self.list(con),
			BanCommand::Remove(ban) => {
				let part = c2s::OutBanDelPart { ban_id: ban };
				c2s::OutBanDelMessage::new(&mut iter::once(part)).send_with_result(con).map(|h| {
					self.ops.insert(h, what);
				})
			}
			BanCommand::RemoveAll => {
				c2s::OutBanDelAllMessage::new().send_with_result(con).map(|h| {
					self.ops.insert(h, what);
				})
			}
		};
		if let Err(e) = sent {
			match what {
				"list bans" => ctx.publish(Notification::Bans {
					connection: self.id,
					bans: Err(BanListError { message: e.to_string(), permission_denied: false }),
				}),
				_ => self.failed(ctx, what, e.to_string()),
			}
		}
	}

	#[allow(clippy::result_large_err)] // tsclientlib's error type
	fn list(&mut self, con: &mut tsclientlib::Connection) -> Result<(), tsclientlib::Error> {
		// One request at a time: the one under way answers this one too.
		if self.request.is_some() {
			return Ok(());
		}
		self.listen(con)?;
		while self.raw_rx.try_recv().is_ok() {}
		let h = c2s::OutBanListRequestMessage::new().send_with_result(con)?;
		self.request = Some(h);
		Ok(())
	}

	/// The answer to a command. Returns false when it is not ours.
	pub fn result(
		&mut self,
		con: &mut tsclientlib::Connection,
		handle: MessageHandle,
		result: &Result<(), tsclientlib::CommandError>,
		ctx: &Inner,
	) -> bool {
		if self.request == Some(handle) {
			self.request = None;
			// The list came before the answer, and the listener ran as it arrived.
			let mut bans = Vec::new();
			while let Ok(raw) = self.raw_rx.try_recv() {
				bans.extend(parse_ban_list(&raw).unwrap_or_default());
			}
			let bans = list_result(result, bans);
			debug!(count = bans.as_ref().map(Vec::len).unwrap_or(0), "ban list");
			ctx.publish(Notification::Bans { connection: self.id, bans });
			return true;
		}
		if let Some(what) = self.ops.remove(&handle) {
			match result {
				Err(e) => self.failed(ctx, what, e.to_string()),
				Ok(()) => {
					if let Err(e) = self.list(con) {
						debug!(%e, "listing bans after a change failed");
					}
				}
			}
			return true;
		}
		false
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn parses_the_raw_list() {
		// As a TeamSpeak 3 server sends it: empty values without `=`, escaped text.
		let raw = b"notifybanlist banid=3 ip=42\\\\.42\\\\.42\\\\.42 name uid mytsid lastnickname \
			created=1538835372 duration=3600 invokername=Splamy invokercldbid=2 \
			invokeruid=uA0U7t4PBxdJ5TLnarsOHQh4\\/tY= reason=too\\sloud enforcements=1|\
			banid=4 ip name uid=b+P0CqXms5I0C+A66HZ4Sbu\\/PNw= mytsid= lastnickname=Uma \
			created=1538835400 duration=0 invokername=Splamy invokercldbid=2 invokeruid= \
			reason enforcements=0";
		let bans = parse_ban_list(raw).unwrap();
		assert_eq!(bans.len(), 2);
		assert_eq!(
			bans[0],
			Ban {
				id: 3,
				ip: r"42\.42\.42\.42".into(),
				created: 1_538_835_372,
				duration: 3600,
				invoker_name: "Splamy".into(),
				invoker_database_id: 2,
				invoker_uid: "uA0U7t4PBxdJ5TLnarsOHQh4/tY=".into(),
				reason: "too loud".into(),
				enforcements: 1,
				..Default::default()
			}
		);
		assert_eq!(bans[1].id, 4);
		assert_eq!(bans[1].uid, "b+P0CqXms5I0C+A66HZ4Sbu/PNw=");
		assert_eq!(bans[1].last_nickname, "Uma");
		assert!(bans[1].reason.is_empty());
		assert!(bans[1].is_permanent());

		assert_eq!(parse_ban_list(b"notifyclientlist clid=1"), None);
		assert_eq!(parse_ban_list(b"notifybanlist"), Some(Vec::new()));
	}

	#[test]
	fn expiry() {
		let ban = Ban { created: 1000, duration: 60, ..Default::default() };
		assert_eq!(ban.expires(), Some(1060));
		assert_eq!(ban.remaining(1000), Some(60));
		assert_eq!(ban.remaining(1059), Some(1));
		assert_eq!(ban.remaining(1060), Some(0));
		assert_eq!(ban.remaining(5000), Some(0));

		let permanent = Ban { created: 1000, ..Default::default() };
		assert_eq!(permanent.expires(), None);
		assert_eq!(permanent.remaining(5000), None);

		let huge = Ban { created: i64::MAX - 5, duration: u64::MAX, ..Default::default() };
		assert_eq!(huge.expires(), Some(i64::MAX));
	}

	#[test]
	fn labels() {
		let mut ban = Ban { ip: "1.2.3.4".into(), uid: "abc=".into(), ..Default::default() };
		assert_eq!(ban.label(), "abc=");
		ban.last_nickname = "Uma".into();
		assert_eq!(ban.label(), "Uma");
		assert_eq!(Ban::default().label(), "");
	}

	#[test]
	fn empty_and_refused_lists() {
		let err = |error, missing_permission| {
			Err(tsclientlib::CommandError { error, missing_permission })
		};
		assert_eq!(list_result(&err(TsError::DatabaseEmptyResult, None), Vec::new()), Ok(vec![]));
		let refused = list_result(&err(TsError::PermissionsClientInsufficient, None), Vec::new());
		assert!(refused.unwrap_err().permission_denied);
		let other = list_result(&err(TsError::DatabaseConstraint, None), Vec::new());
		assert!(!other.unwrap_err().permission_denied);
		let one = vec![Ban { id: 1, ..Default::default() }];
		assert_eq!(list_result(&Ok(()), one.clone()), Ok(one));
	}

	#[test]
	fn commands_on_the_wire() {
		let text = |cmd: tsproto_packets::packets::OutCommand| {
			String::from_utf8_lossy(cmd.into_packet().content()).to_string()
		};
		assert_eq!(text(c2s::OutBanListRequestMessage::new()), "banlist");
		assert_eq!(
			text(c2s::OutBanDelMessage::new(&mut iter::once(c2s::OutBanDelPart { ban_id: 7 }))),
			"bandel banid=7"
		);
		assert_eq!(text(c2s::OutBanDelAllMessage::new()), "bandelall");
	}
}
