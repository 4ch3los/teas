//! In-memory chat buffers with unread counts.

use std::collections::{HashMap, VecDeque};

/// Which conversation a message belongs to.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ChatKey {
	Server,
	/// The channel we were in when the message arrived.
	Channel(u64),
	/// Private chat, keyed by the other client's unique id so it survives reconnects.
	Private {
		uid: String,
	},
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChatMessage {
	pub sender_id: u16,
	pub sender_uid: String,
	pub sender_name: String,
	/// Raw text with TeamSpeak BBCode; the UI renders it.
	pub body: String,
	/// Unix time in milliseconds.
	pub sent_at: i64,
	pub own: bool,
	/// Row id in the message history, if it was stored. Ids grow with time, so front ends
	/// page older history with `Database::messages(.., before_id, ..)`.
	pub history_id: Option<i64>,
	/// A line about something that happened (a client connected, switched channels, ...)
	/// rather than something someone wrote. It has no sender and does not count as unread.
	pub event: bool,
}

#[derive(Debug, Default)]
struct Buffer {
	messages: VecDeque<ChatMessage>,
	unread: u32,
	/// Name of the other side for private chats.
	title: String,
}

/// All chats of one connection.
#[derive(Debug)]
pub struct ChatBuffers {
	buffers: HashMap<ChatKey, Buffer>,
	focused: Option<ChatKey>,
	/// Older messages are dropped from memory; they stay in the database.
	capacity: usize,
}

impl Default for ChatBuffers {
	fn default() -> Self {
		Self::with_capacity(2000)
	}
}

impl ChatBuffers {
	pub fn with_capacity(capacity: usize) -> Self {
		Self { buffers: HashMap::new(), focused: None, capacity }
	}

	/// Add a message. Counts as unread unless its chat is focused or it is our own.
	pub fn push(&mut self, key: ChatKey, msg: ChatMessage) {
		let focused = self.focused.as_ref() == Some(&key);
		let buf = self.buffers.entry(key).or_default();
		if !msg.own && !msg.event && !focused {
			buf.unread += 1;
		}
		if buf.title.is_empty() && !msg.own && !msg.event {
			buf.title = msg.sender_name.clone();
		}
		buf.messages.push_back(msg);
		while buf.messages.len() > self.capacity {
			buf.messages.pop_front();
		}
	}

	/// The chat the user is looking at. Clears its unread count.
	pub fn focus(&mut self, key: Option<ChatKey>) {
		if let Some(k) = &key
			&& let Some(b) = self.buffers.get_mut(k)
		{
			b.unread = 0;
		}
		self.focused = key;
	}

	pub fn focused(&self) -> Option<&ChatKey> {
		self.focused.as_ref()
	}

	pub fn messages(&self, key: &ChatKey) -> impl Iterator<Item = &ChatMessage> {
		self.buffers.get(key).into_iter().flat_map(|b| b.messages.iter())
	}

	pub fn unread(&self, key: &ChatKey) -> u32 {
		self.buffers.get(key).map_or(0, |b| b.unread)
	}

	pub fn total_unread(&self) -> u32 {
		self.buffers.values().map(|b| b.unread).sum()
	}

	/// Open private chats with their titles.
	pub fn private_chats(&self) -> Vec<(ChatKey, String)> {
		let mut v: Vec<_> = self
			.buffers
			.iter()
			.filter(|(k, _)| matches!(k, ChatKey::Private { .. }))
			.map(|(k, b)| (k.clone(), b.title.clone()))
			.collect();
		v.sort_by(|a, b| a.1.cmp(&b.1));
		v
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn m(name: &str, own: bool) -> ChatMessage {
		ChatMessage {
			sender_id: 1,
			sender_uid: format!("{name}-uid"),
			sender_name: name.into(),
			body: "hi".into(),
			sent_at: 0,
			own,
			history_id: None,
			event: false,
		}
	}

	#[test]
	fn unread_counts() {
		let mut c = ChatBuffers::default();
		c.push(ChatKey::Server, m("a", false));
		c.push(ChatKey::Server, m("b", false));
		c.push(ChatKey::Server, m("me", true));
		c.push(ChatKey::Server, ChatMessage { event: true, ..m("", false) });
		assert_eq!(c.unread(&ChatKey::Server), 2, "own messages and events are read");
		c.push(ChatKey::Channel(1), m("a", false));
		assert_eq!(c.total_unread(), 3);

		c.focus(Some(ChatKey::Server));
		assert_eq!(c.unread(&ChatKey::Server), 0);
		c.push(ChatKey::Server, m("a", false));
		assert_eq!(c.unread(&ChatKey::Server), 0, "focused chat stays read");
		assert_eq!(c.total_unread(), 1);
	}

	#[test]
	fn capacity_drops_oldest() {
		let mut c = ChatBuffers::with_capacity(2);
		for i in 0..5 {
			let mut msg = m("a", false);
			msg.body = i.to_string();
			c.push(ChatKey::Server, msg);
		}
		let bodies: Vec<_> = c.messages(&ChatKey::Server).map(|m| m.body.clone()).collect();
		assert_eq!(bodies, ["3", "4"]);
	}

	#[test]
	fn private_chat_titles() {
		let mut c = ChatBuffers::default();
		c.push(ChatKey::Private { uid: "x".into() }, m("Zed", false));
		c.push(ChatKey::Private { uid: "y".into() }, m("Amy", false));
		let titles: Vec<_> = c.private_chats().into_iter().map(|(_, t)| t).collect();
		assert_eq!(titles, ["Amy", "Zed"]);
	}
}
