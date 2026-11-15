//! Things that happen, named like the events of TeamSpeak 3 sound packs, so a pack's
//! `settings.ini` can say what each one sounds like.
//!
//! The names are TeamSpeak's (`CLIENT_SWITCHED_TO_CURRENT_CHANNEL_APPEARS` and so on):
//! "current channel" is ours; "appears" means the client came from a channel we could not
//! see, "disappears" that it went to one, "stays" that it stays in view.

use tsclientlib::Reason;
use tsclientlib::data::Connection as Book;
use tsclientlib::events::{Event, PropertyId, PropertyValue};

use crate::server_log::OutOfView;
use crate::state::ConnectionId;

/// Something worth a sound or a spoken line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SoundEvent {
	pub connection: Option<ConnectionId>,
	/// The TeamSpeak 3 sound pack name, like `OTHER_RECEIVED_POKE`.
	pub name: &'static str,
	/// For `${clientname}`, `${channelname}` and `${servername}` in spoken lines.
	pub client: String,
	pub channel: String,
	pub server: String,
}

impl SoundEvent {
	pub fn new(name: &'static str) -> Self {
		Self {
			connection: None,
			name,
			client: String::new(),
			channel: String::new(),
			server: String::new(),
		}
	}
}

/// Where a client is, seen from our channel.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Place {
	Ours,
	Other,
}

fn event(book: &Book, name: &'static str, client: &str, channel: u64) -> SoundEvent {
	SoundEvent {
		connection: None,
		name,
		client: client.to_owned(),
		channel: book
			.channels
			.get(&tsclientlib::ChannelId(channel))
			.map(|c| c.name.clone())
			.unwrap_or_default(),
		server: book.server.name.clone(),
	}
}

fn is_query(t: &tsclientlib::ClientType) -> bool {
	matches!(t, tsclientlib::ClientType::Query { .. })
}

/// The sound event for one book event. Call it before [`crate::server_log::describe`],
/// which updates `out_of_view`.
pub(crate) fn for_book_event(
	book: &Book,
	ev: &Event,
	out_of_view: &OutOfView,
) -> Option<SoundEvent> {
	let own = book.own_client;
	let own_channel = book.clients.get(&own).map(|c| c.channel.0);
	let place =
		|channel: u64| if Some(channel) == own_channel { Place::Ours } else { Place::Other };
	match ev {
		Event::PropertyAdded { id: PropertyId::Client(c), extra, .. } => {
			let client = book.clients.get(c)?;
			if *c == own || is_query(&client.client_type) {
				return None;
			}
			let to = place(client.channel.0);
			let returning = out_of_view.contains(&c.0);
			let name = match (extra.reason, to) {
				(Some(Reason::Subscription), _) => return None,
				(Some(Reason::Moved), Place::Ours) => "CLIENT_MOVED_TO_CURRENT_CHANNEL_APPEARS",
				(Some(Reason::Moved), _) => "CLIENT_MOVED_TO_OTHER_CHANNEL_APPEARS",
				(Some(Reason::KickChannel), Place::Ours) => {
					"CLIENT_WAS_KICKED_FROM_CHANNEL_TO_CURRENT_CHANNEL_APPEARS"
				}
				(Some(Reason::KickChannel), _) => {
					"CLIENT_WAS_KICKED_FROM_CHANNEL_TO_OTHER_CHANNEL_APPEARS"
				}
				(Some(Reason::None) | None, Place::Ours) if returning => {
					"CLIENT_SWITCHED_TO_CURRENT_CHANNEL_APPEARS"
				}
				(Some(Reason::None) | None, _) if returning => {
					"CLIENT_SWITCHED_TO_OTHER_CHANNEL_APPEARS"
				}
				(Some(Reason::None) | None, Place::Ours) => {
					"CLIENT_CONNECTION_CONNECTED_CURRENT_CHANNEL"
				}
				(Some(Reason::None) | None, _) => "CLIENT_CONNECTION_CONNECTED_SERVER",
				_ => return None,
			};
			Some(event(book, name, &client.name, client.channel.0))
		}
		Event::PropertyRemoved {
			id: PropertyId::Client(c),
			old: PropertyValue::Client(client),
			extra,
			..
		} => {
			if *c == own || is_query(&client.client_type) {
				return None;
			}
			let from = place(client.channel.0);
			let ours = from == Place::Ours;
			let pick =
				|current: &'static str, server: &'static str| if ours { current } else { server };
			let name = match extra.reason {
				Some(Reason::Subscription) => return None,
				Some(Reason::None) => pick(
					"CLIENT_SWITCHED_FROM_CURRENT_CHANNEL_DISAPPEARS",
					"CLIENT_SWITCHED_TO_OTHER_CHANNEL_DISAPPEARS",
				),
				Some(Reason::Moved) => pick(
					"CLIENT_MOVED_FROM_CURRENT_CHANNEL_DISAPPEARS",
					"CLIENT_MOVED_TO_OTHER_CHANNEL_DISAPPEARS",
				),
				Some(Reason::KickChannel) => pick(
					"CLIENT_WAS_KICKED_FROM_CHANNEL_FROM_CURRENT_CHANNEL_DISAPPEARS",
					"CLIENT_WAS_KICKED_FROM_CHANNEL_TO_OTHER_CHANNEL_DISAPPEARS",
				),
				Some(Reason::Clientdisconnect) | None => pick(
					"CLIENT_CONNECTION_DISCONNECTED_CURRENT_CHANNEL",
					"CLIENT_CONNECTION_DISCONNECTED_SERVER",
				),
				Some(Reason::LostConnection) => pick(
					"CLIENT_CONNECTION_LOST_CONNECTION_CURRENT_CHANNEL",
					"CLIENT_CONNECTION_LOST_CONNECTION_SERVER",
				),
				Some(Reason::KickServer) => pick(
					"CLIENT_WAS_KICKED_FROM_SERVER_CURRENT_CHANNEL",
					"CLIENT_WAS_KICKED_FROM_SERVER_SERVER",
				),
				Some(Reason::KickServerBan) => {
					pick("CLIENT_WAS_BANNED_CURRENT_CHANNEL", "CLIENT_WAS_BANNED_SERVER")
				}
				_ => return None,
			};
			Some(event(book, name, &client.name, client.channel.0))
		}
		Event::PropertyChanged {
			id: PropertyId::ClientChannel(c),
			old: PropertyValue::ChannelId(from),
			extra,
			..
		} => {
			let client = book.clients.get(c)?;
			if is_query(&client.client_type) {
				return None;
			}
			if *c == own {
				let name = match extra.reason {
					Some(Reason::Moved) => "YOU_WERE_MOVED_TO_DIFFERENT_CHANNEL",
					Some(Reason::KickChannel) => "YOU_WERE_KICKED_FROM_CHANNEL",
					_ => "YOU_SWITCHED_CHANNEL",
				};
				return Some(event(book, name, &client.name, client.channel.0));
			}
			let (from, to) = (place(from.0), place(client.channel.0));
			use Place::*;
			let name = match (extra.reason, from, to) {
				(Some(Reason::Moved), Ours, _) => "CLIENT_MOVED_FROM_CURRENT_CHANNEL_STAYS",
				(Some(Reason::Moved), _, Ours) => "CLIENT_MOVED_TO_CURRENT_CHANNEL_STAYS",
				(Some(Reason::Moved), _, _) => "CLIENT_MOVED_TO_OTHER_CHANNEL_STAYS",
				(Some(Reason::KickChannel), Ours, _) => {
					"CLIENT_WAS_KICKED_FROM_CHANNEL_FROM_CURRENT_CHANNEL_STAYS"
				}
				(Some(Reason::KickChannel), _, Ours) => {
					"CLIENT_WAS_KICKED_FROM_CHANNEL_TO_CURRENT_CHANNEL_STAYS"
				}
				(Some(Reason::KickChannel), _, _) => {
					"CLIENT_WAS_KICKED_FROM_CHANNEL_TO_OTHER_CHANNEL_STAYS"
				}
				(_, Ours, _) => "CLIENT_SWITCHED_FROM_CURRENT_CHANNEL_STAYS",
				(_, _, Ours) => "CLIENT_SWITCHED_TO_CURRENT_CHANNEL_STAYS",
				_ => "CLIENT_SWITCHED_TO_OTHER_CHANNEL_STAYS",
			};
			Some(event(book, name, &client.name, client.channel.0))
		}
		// Channels listed while connecting have no invoker; only created ones do.
		Event::PropertyAdded {
			id: PropertyId::Channel(ch), invoker: invoker @ Some(_), ..
		} => {
			let mine = invoker.as_ref().is_some_and(|i| i.id == own);
			let name = if mine { "CHANNEL_CREATED_BY_YOU" } else { "CHANNEL_CREATED_BY_OTHER" };
			let who = invoker.as_ref().map(|i| i.name.as_str()).unwrap_or_default();
			Some(event(book, name, who, ch.0))
		}
		Event::PropertyRemoved {
			id: PropertyId::Channel(_),
			old: PropertyValue::Channel(ch),
			invoker,
			..
		} => {
			let name = match invoker {
				Some(i) if i.id == own => "CHANNEL_DELETED_BY_YOU",
				Some(_) => "CHANNEL_DELETED_BY_OTHER",
				None => "CHANNEL_DELETED_BY_SERVER",
			};
			let who = invoker.as_ref().map(|i| i.name.as_str()).unwrap_or_default();
			let mut e = event(book, name, who, 0);
			e.channel = ch.name.clone();
			Some(e)
		}
		_ => None,
	}
}
