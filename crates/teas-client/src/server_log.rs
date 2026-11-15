//! Lines for the server chat about what happens on the server: clients connecting and
//! leaving, switching channels, being moved, kicked or banned, renaming themselves.

use std::collections::HashSet;

use tsclientlib::Reason;
use tsclientlib::data::Connection as Book;
use tsclientlib::events::{Event, ExtraInfo, PropertyId, PropertyValue};

/// Clients that moved into channels we cannot see, by id. When one shows up again, it
/// switched back into view rather than connecting: the server tells both apart only by a
/// field the book does not keep. Forgotten with the session, since ids are per session.
pub(crate) type OutOfView = HashSet<u16>;

/// The server chat line for one book event, as BBCode, or `None` if it is not worth one.
pub(crate) fn describe(book: &Book, ev: &Event, out_of_view: &mut OutOfView) -> Option<String> {
	let own = book.own_client;
	match ev {
		Event::PropertyAdded { id: PropertyId::Client(c), invoker, extra } => {
			let client = book.clients.get(c)?;
			let returning = out_of_view.remove(&c.0);
			if *c == own || is_query(&client.client_type) {
				return None;
			}
			let name = bold(&client.name);
			let channel = channel(book, client.channel.0);
			match extra.reason {
				// We subscribed to its channel: it was there all along.
				Some(Reason::Subscription) => None,
				Some(Reason::Moved) => {
					Some(format!("{name} was moved to {channel}{}", by(invoker)))
				}
				Some(Reason::KickChannel) => {
					Some(format!("{name} was kicked to {channel}{}{}", by(invoker), because(extra)))
				}
				Some(Reason::None) | None if returning => {
					Some(format!("{name} switched to {channel}"))
				}
				Some(Reason::None) | None => Some(format!("{name} connected")),
				_ => None,
			}
		}
		Event::PropertyRemoved {
			id: PropertyId::Client(c),
			old: PropertyValue::Client(client),
			invoker,
			extra,
		} => {
			// Our own removal ends the session and shows as its status.
			if *c == own || is_query(&client.client_type) {
				return None;
			}
			let name = bold(&client.name);
			let hide = |out: &mut OutOfView| {
				out.insert(c.0);
			};
			match extra.reason {
				Some(Reason::Subscription) => {
					hide(out_of_view);
					None
				}
				Some(Reason::None) => {
					hide(out_of_view);
					Some(format!("{name} switched to a channel you cannot see"))
				}
				Some(Reason::Moved) => {
					hide(out_of_view);
					Some(format!("{name} was moved to a channel you cannot see{}", by(invoker)))
				}
				Some(Reason::KickChannel) => {
					hide(out_of_view);
					Some(format!(
						"{name} was kicked from {}{}{}",
						channel(book, client.channel.0),
						by(invoker),
						because(extra)
					))
				}
				Some(Reason::Clientdisconnect) | None => {
					Some(format!("{name} disconnected{}", because(extra)))
				}
				Some(Reason::LostConnection) => Some(format!("{name} lost the connection")),
				Some(Reason::KickServer) => Some(format!(
					"{name} was kicked from the server{}{}",
					by(invoker),
					because(extra)
				)),
				Some(Reason::KickServerBan) => {
					Some(format!("{name} was banned{}{}", by(invoker), because(extra)))
				}
				// The server going down takes us with it; that shows as our status.
				_ => None,
			}
		}
		Event::PropertyChanged {
			id: PropertyId::ClientChannel(c),
			old: PropertyValue::ChannelId(from),
			invoker,
			extra,
		} => {
			let client = book.clients.get(c)?;
			if is_query(&client.client_type) {
				return None;
			}
			let me = *c == own;
			let to = channel(book, client.channel.0);
			let who = if me { "You".to_owned() } else { bold(&client.name) };
			let was = if me { "were" } else { "was" };
			match extra.reason {
				Some(Reason::Moved) => Some(format!("{who} {was} moved to {to}{}", by(invoker))),
				Some(Reason::KickChannel) => Some(format!(
					"{who} {was} kicked from {} to {to}{}{}",
					channel(book, from.0),
					by(invoker),
					because(extra)
				)),
				_ => Some(format!("{who} switched to {to}")),
			}
		}
		Event::PropertyChanged {
			id: PropertyId::ClientName(c),
			old: PropertyValue::String(old),
			..
		} => {
			let client = book.clients.get(c)?;
			if is_query(&client.client_type) || client.name == *old {
				return None;
			}
			let new = bold(&client.name);
			if *c == own {
				Some(format!("You are now known as {new}"))
			} else {
				Some(format!("{} is now known as {new}", bold(old)))
			}
		}
		_ => None,
	}
}

/// The line logged when a session starts.
pub(crate) fn connected(book: &Book) -> String {
	format!("Connected to {}", bold(&book.server.name))
}

fn is_query(t: &tsclientlib::ClientType) -> bool {
	matches!(t, tsclientlib::ClientType::Query { .. })
}

fn channel(book: &Book, id: u64) -> String {
	match book.channels.get(&tsclientlib::ChannelId(id)) {
		Some(c) => bold(&c.name),
		None => "another channel".to_owned(),
	}
}

fn by(invoker: &Option<tsclientlib::Invoker>) -> String {
	match invoker {
		Some(i) if !i.name.is_empty() => format!(" by {}", bold(&i.name)),
		_ => String::new(),
	}
}

/// The free-text reason of a kick, ban or disconnect, if one was given.
fn because(extra: &ExtraInfo) -> String {
	match extra.message.as_deref().map(str::trim).filter(|m| !m.is_empty()) {
		Some(m) => format!(" ({})", literal(m)),
		None => String::new(),
	}
}

/// Names and reasons are user text: keep their brackets from being read as BBCode.
fn literal(text: &str) -> String {
	format!("[noparse]{}[/noparse]", text.replace("[/noparse]", ""))
}

fn bold(text: &str) -> String {
	format!("[b]{}[/b]", literal(text))
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn user_text_stays_literal() {
		assert_eq!(bold("[b]x[/noparse]"), "[b][noparse][b]x[/noparse][/b]");
	}
}
