//! Find things in the chat history of the server on screen (⌘⇧F, the chat header's search
//! button, or the command palette): the links people posted in any of its chats (server,
//! channels, private), or any message by full-text search. Both read the stored history
//! (`teas_store::Database::links` and `find_messages`), not just what is loaded.
//!
//! A row opens its link, copies it (in Slint), or shows the message in its chat: the chat
//! is opened with its history loaded from that message on, so the message is at the top.

use std::collections::HashMap;
use std::rc::Rc;

use slint::{ComponentHandle, SharedString, StyledText, VecModel};
use teas_client::ChatKey;
use teas_store::{ChatKind, Database, MessageRecord, NewMessage};

use crate::chat_model::{self, RawMessage};
use crate::{AppWindow, Backend, FinderItem, FinderState, HistoryView, Ui, bbcode, fake};

/// Rows shown at most; the newest come first.
const MAX_ROWS: usize = 300;
/// Messages loaded from a found one on when showing it in its chat.
const JUMP_LIMIT: usize = 5000;
/// The demo's generated history belongs to this server.
const DEMO_SERVER: &str = "teas-demo";

/// The finder's rows, for its callbacks.
#[derive(Default)]
pub(crate) struct Finder {
	hits: Vec<MessageRecord>,
	urls: Vec<String>,
	/// Demo mode: generated history to search, made when the finder first opens.
	demo_db: Option<Database>,
}

/// Where a stored message was written.
fn chat_key(kind: ChatKind, target: &str) -> Option<ChatKey> {
	Some(match kind {
		ChatKind::Server => ChatKey::Server,
		ChatKind::Channel => ChatKey::Channel(target.parse().ok()?),
		ChatKind::Private => ChatKey::Private { uid: target.to_string() },
	})
}

/// A full-text snippet (matches between `\u{2}` and `\u{3}`, BBCode in the rest) as
/// Markdown with the matches in bold, and as plain text.
pub(crate) fn snippet_text(snippet: &str) -> (String, String) {
	let flat = bbcode::plain(snippet).split_whitespace().collect::<Vec<_>>().join(" ");
	let plain: String = flat.chars().filter(|c| !matches!(c, '\u{2}' | '\u{3}')).collect();
	let markdown = bbcode::escape(&flat).replace(['\u{2}', '\u{3}'], "**").replace("****", "");
	(markdown, plain)
}

fn styled(markdown: &str, plain: &str) -> StyledText {
	StyledText::from_markdown(markdown).unwrap_or_else(|_| StyledText::from_plain_text(plain))
}

impl Ui {
	pub(crate) fn connect_finder_callbacks(self: &Rc<Self>, w: &AppWindow) {
		let finder = w.global::<FinderState>();
		let weak = Rc::downgrade(self);
		finder.on_open(move |tab| {
			if let Some(ui) = weak.upgrade() {
				ui.open_finder(tab);
			}
		});
		let weak = Rc::downgrade(self);
		finder.on_filter(move |query| {
			if let Some(ui) = weak.upgrade() {
				ui.finder_filter(&query);
			}
		});
		let weak = Rc::downgrade(self);
		finder.on_switch_tab(move |tab| {
			if let Some(ui) = weak.upgrade() {
				ui.finder_switch_tab(tab);
			}
		});
		let weak = Rc::downgrade(self);
		finder.on_open_link(move |row| {
			if let Some(ui) = weak.upgrade() {
				ui.finder_open_link(row);
			}
		});
		let weak = Rc::downgrade(self);
		finder.on_jump(move |row| {
			if let Some(ui) = weak.upgrade() {
				ui.finder_jump(row);
			}
		});
	}

	/// Show the finder on a tab (0 links, 1 messages; -1 the last one), keeping the query.
	pub(crate) fn open_finder(&self, tab: i32) {
		let Some(w) = self.window() else { return };
		let finder = w.global::<FinderState>();
		if tab >= 0 {
			finder.set_tab(tab);
		}
		if let Backend::Demo { next_id, .. } = &*self.backend.borrow() {
			let mut f = self.finder.borrow_mut();
			if f.demo_db.is_none() {
				let channel = self.state.borrow().own_channel().unwrap_or(0);
				f.demo_db = Some(demo_history(*next_id as usize, channel));
			}
		}
		w.set_showing_palette(false);
		finder.set_showing(true);
		self.finder_filter(&finder.get_query());
	}

	fn finder_switch_tab(&self, tab: i32) {
		let Some(w) = self.window() else { return };
		let finder = w.global::<FinderState>();
		finder.set_tab(tab);
		self.finder_filter(&finder.get_query());
	}

	/// Run `f` on the history of the server on screen, with its unique id; or say why
	/// there is none.
	fn with_history<R>(&self, f: impl FnOnce(&Database, &str) -> R) -> Result<R, &'static str> {
		match &*self.backend.borrow() {
			Backend::Demo { .. } => {
				let finder = self.finder.borrow();
				let db = finder.demo_db.as_ref().ok_or("No history yet.")?;
				Ok(f(db, DEMO_SERVER))
			}
			Backend::Live { store, .. } => {
				if !self.settings.borrow().privacy.store_history {
					return Err("Chat history is not kept. Turn it on in Settings, Privacy.");
				}
				let server = self.state.borrow().uid.clone();
				if server.is_empty() {
					return Err("Not connected to a server.");
				}
				let db = store.db.lock().unwrap();
				Ok(f(&db, &server))
			}
		}
	}

	/// Our unique id on the server on screen ("Kai" in the demo, whose senders are names).
	fn own_uid(&self) -> Option<String> {
		if matches!(*self.backend.borrow(), Backend::Demo { .. }) {
			return Some("Kai".into());
		}
		let state = self.state.borrow();
		state.clients.get(&state.own_client).map(|c| c.uid.clone())
	}

	/// Where a message was written, for people, and whether it can be shown there.
	fn chat_label(
		&self,
		m: &MessageRecord,
		names: &mut HashMap<String, String>,
		db: &Database,
	) -> (String, bool) {
		let state = self.state.borrow();
		let live = matches!(*self.backend.borrow(), Backend::Live { .. });
		match chat_key(m.kind, &m.target) {
			Some(ChatKey::Server) => ("Server".into(), live),
			Some(ChatKey::Channel(id)) => {
				let name = state
					.channels
					.get(&id)
					.map_or_else(|| format!("Channel {id}"), |c| c.name.clone());
				(name, state.own_channel() == Some(id))
			}
			Some(ChatKey::Private { uid }) => {
				let name = names
					.entry(uid.clone())
					.or_insert_with(|| {
						state
							.clients
							.values()
							.find(|c| c.uid == uid)
							.map(|c| c.name.clone())
							.or_else(|| db.private_chat_name(&m.server_uid, &uid).ok().flatten())
							.unwrap_or_else(|| "someone".into())
					})
					.clone();
				(format!("Private: {name}"), live)
			}
			None => ("Unknown chat".into(), false),
		}
	}

	pub(crate) fn finder_filter(&self, query: &str) {
		let Some(w) = self.window() else { return };
		let finder = w.global::<FinderState>();
		let links = finder.get_tab() == 0;
		let result = self.with_history(|db, server| {
			let mut names = HashMap::new();
			let mut items = Vec::new();
			let mut hits = Vec::new();
			let mut urls = Vec::new();
			let found: Vec<(MessageRecord, String, Option<String>)> = if links {
				db.links(server, query, MAX_ROWS)
					.map(|v| v.into_iter().map(|l| (l.message, l.url, None)).collect())
			} else {
				db.find_messages(server, query, MAX_ROWS).map(|v| {
					v.into_iter().map(|h| (h.message, String::new(), Some(h.snippet))).collect()
				})
			}
			.unwrap_or_else(|e| {
				tracing::warn!(%e, "could not search the message history");
				Vec::new()
			});
			for (m, url, snippet) in found {
				let (chat, can_jump) = self.chat_label(&m, &mut names, db);
				let (markdown, plain) = match snippet {
					Some(s) => snippet_text(&s),
					None => {
						let title = self.chat.preview_title(&url).unwrap_or_else(|| url.clone());
						(bbcode::escape(&title), title)
					}
				};
				items.push(FinderItem {
					title: styled(&markdown, &plain),
					plain: plain.into(),
					url: url.as_str().into(),
					sender: m.sender_name.as_str().into(),
					chat: chat.into(),
					time: chat_model::format_time(m.sent_at).into(),
					can_jump,
				});
				hits.push(m);
				urls.push(url);
			}
			(items, hits, urls)
		});
		let (items, summary) = match result {
			Ok((items, hits, urls)) => {
				let n = items.len();
				let what = if links { "link" } else { "message" };
				let summary = match n {
					0 if !links && query.trim().is_empty() => {
						"Type to search the messages of all chats on this server.".to_string()
					}
					0 if query.trim().is_empty() => "No links posted here yet.".to_string(),
					0 => format!("No {what}s match."),
					1 => format!("1 {what}"),
					MAX_ROWS => format!("The newest {MAX_ROWS} {what}s; type to narrow"),
					n => format!("{n} {what}s"),
				};
				let mut f = self.finder.borrow_mut();
				f.hits = hits;
				f.urls = urls;
				(items, summary)
			}
			Err(why) => {
				let mut f = self.finder.borrow_mut();
				f.hits.clear();
				f.urls.clear();
				(Vec::new(), why.to_string())
			}
		};
		finder.set_items(Rc::new(VecModel::from(items)).into());
		finder.set_summary(SharedString::from(summary));
		finder.set_index(0);
	}

	fn finder_open_link(&self, row: i32) {
		let url = self.finder.borrow().urls.get(row.max(0) as usize).cloned();
		if let Some(url) = url.filter(|u| !u.is_empty()) {
			self.link_clicked(&url);
		}
	}

	/// Show a found message in its chat: open the chat and load its history from that
	/// message on, so it is at the top.
	fn finder_jump(&self, row: i32) {
		let Some(w) = self.window() else { return };
		let Some(m) = self.finder.borrow().hits.get(row.max(0) as usize).cloned() else { return };
		let Some(key) = chat_key(m.kind, &m.target) else { return };
		let live = matches!(*self.backend.borrow(), Backend::Live { .. });
		let reachable = match &key {
			ChatKey::Channel(c) => self.state.borrow().own_channel() == Some(*c),
			_ => live,
		};
		if !reachable {
			return;
		}
		w.global::<FinderState>().set_showing(false);
		match key.clone() {
			ChatKey::Private { uid } => {
				let name = self
					.with_history(|db, server| db.private_chat_name(server, &uid).ok().flatten())
					.ok()
					.flatten()
					.unwrap_or_else(|| m.sender_name.clone());
				self.open_private_chat(uid, name);
			}
			key => self.show_chat(key),
		}
		let own = self.own_uid();
		let rows = self
			.with_history(|db, server| {
				db.messages_from(server, m.kind, &m.target, m.id, JUMP_LIMIT)
			})
			.ok()
			.and_then(Result::ok)
			.unwrap_or_default();
		if rows.is_empty() {
			return;
		}
		let page: Vec<RawMessage> = rows
			.into_iter()
			.map(|r| RawMessage {
				id: r.id,
				own: own.as_deref() == Some(r.sender_uid.as_str()),
				sender: r.sender_name,
				sender_uid: r.sender_uid,
				body: r.body,
				sent_at: r.sent_at,
				event: r.event,
			})
			.collect();
		if live {
			let newest = page.last().map_or(0, |m| m.id);
			*self.history.borrow_mut() = HistoryView { chat: Some(key), newest, exhausted: false };
		}
		self.chat.replace(page);
		let finder = w.global::<FinderState>();
		finder.set_jump_revision(finder.get_jump_revision() + 1);
		w.set_page(1);
	}
}

/// The demo's history: `count` generated messages in the channel we are in, as stored.
fn demo_history(count: usize, channel: u64) -> Database {
	let db = Database::open_in_memory().expect("in-memory database");
	let start = std::time::Instant::now();
	let generated = fake::messages(count.max(1), count.max(1) as i64 + 1, &mut fake::Rng::new(7));
	let target = channel.to_string();
	let messages: Vec<NewMessage<'_>> = generated
		.iter()
		.map(|m| NewMessage {
			server_uid: DEMO_SERVER,
			kind: ChatKind::Channel,
			target: &target,
			sender_uid: &m.sender,
			sender_name: &m.sender,
			body: &m.body,
			sent_at: m.sent_at,
			event: false,
		})
		.collect();
	if let Err(e) = db.insert_messages(&messages) {
		tracing::warn!(%e, "could not fill the demo history");
	}
	tracing::debug!(count, elapsed = ?start.elapsed(), "demo history ready");
	db
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn snippets_bold_matches_and_drop_bbcode() {
		let (md, plain) = snippet_text("…[b]big \u{2}raid\u{3}[/b] at *8*\nsharp");
		assert_eq!(plain, "…big raid at *8* sharp");
		assert_eq!(md, "…big **raid** at \\*8\\* sharp");
		slint::StyledText::from_markdown(&md).unwrap();
		let (md, _) = snippet_text("no match markers");
		assert_eq!(md, "no match markers");
	}

	#[test]
	fn chat_keys_of_stored_messages() {
		assert_eq!(chat_key(ChatKind::Server, ""), Some(ChatKey::Server));
		assert_eq!(chat_key(ChatKind::Channel, "12"), Some(ChatKey::Channel(12)));
		assert_eq!(chat_key(ChatKind::Channel, "x"), None);
		assert_eq!(chat_key(ChatKind::Private, "u="), Some(ChatKey::Private { uid: "u=".into() }));
	}

	#[test]
	fn demo_history_has_links_and_is_quick() {
		let start = std::time::Instant::now();
		let db = demo_history(10_000, 3);
		let made = start.elapsed();
		let start = std::time::Instant::now();
		let links = db.links(DEMO_SERVER, "", MAX_ROWS).unwrap();
		let filtered = db.links(DEMO_SERVER, "example.com/patch", MAX_ROWS).unwrap();
		let found = db.find_messages(DEMO_SERVER, "guide", MAX_ROWS).unwrap();
		let queried = start.elapsed();
		eprintln!("demo history of 10 000 made in {made:?}, queried in {queried:?}");
		assert_eq!(links.len(), MAX_ROWS);
		assert!(links.iter().all(|l| l.message.target == "3"));
		assert!(
			!filtered.is_empty() && filtered.iter().all(|l| l.url.contains("example.com/patch"))
		);
		assert!(!found.is_empty());
		let first = &links[0].message;
		let from = db.messages_from(DEMO_SERVER, ChatKind::Channel, "3", first.id, 10).unwrap();
		assert_eq!(from[0].id, first.id);
	}
}
