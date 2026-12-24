//! The command palette (⌘K / Ctrl+K): every action, channel, user, chat, tab and bookmark
//! in one list that narrows as you type.

use std::rc::Rc;

use slint::{Model, SharedString, VecModel};
use teas_client::{ChannelKind, ConnectionId};

use crate::{PaletteItem, Screen, Ui, UserAction};

/// Rows shown at most.
const MAX_ROWS: usize = 60;

/// What a row does.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Run {
	ToggleMic,
	ToggleSpeakers,
	ToggleAway,
	Settings(i32),
	NewTab,
	Disconnect,
	StopWhisper,
	ShowTransfers,
	BrowseFiles(u64),
	CreateChannel,
	EditDescription,
	ManageGroups,
	ManageBans,
	ToggleScreenShare,
	CheckForUpdates,
	/// The history finder on a tab: 0 links, 1 messages.
	Find(i32),
	Join(u64),
	Message(u16),
	Tab(ConnectionId),
	Chat(i32),
	Bookmark(i32),
}

/// One command before filtering.
#[derive(Clone, Debug)]
pub(crate) struct Entry {
	pub title: String,
	/// "Action", "Channel", "User" …, shown on the right.
	pub kind: &'static str,
	/// More words that match, not shown.
	pub keywords: String,
	pub shortcut: &'static str,
	/// 0 action, 1 channel, 2 user, 3 chat, 4 server tab, 5 bookmark, 6 settings.
	pub icon: i32,
	pub run: Run,
}

/// How well `query` matches `text`; `None` when it does not. Every typed character must
/// either follow the previous match directly or start a word, so `jo ar` finds "Join Area"
/// and `mm` "Mute microphone", but `mute` does not find letters strewn over "Message Uma".
/// Higher is better: runs, word starts and an early first match count most.
pub(crate) fn score(query: &str, text: &str) -> Option<i32> {
	let query: Vec<char> = query.to_lowercase().chars().filter(|c| !c.is_whitespace()).collect();
	if query.is_empty() {
		return Some(0);
	}
	let original: Vec<char> = text.chars().collect();
	let text: Vec<char> = text.to_lowercase().chars().collect();
	if text.len() != original.len() {
		return None; // case mapping changed the length; rare enough to skip
	}
	let word_start: Vec<bool> = (0..text.len())
		.map(|i| {
			i == 0 || {
				let (p, c) = (original[i - 1], original[i]);
				!p.is_alphanumeric()
					|| (p.is_lowercase() && c.is_uppercase())
					|| (p.is_alphabetic() != c.is_alphabetic())
			}
		})
		.collect();
	// best[qi][ti]: the best score for query[qi..] when query[qi] matches text[ti].
	let (n, m) = (query.len(), text.len());
	let mut best = vec![vec![None::<i32>; m + 1]; n + 1];
	best[n].fill(Some(0));
	for qi in (0..n).rev() {
		for ti in (0..m).rev() {
			if text[ti] != query[qi] {
				continue;
			}
			let here = 1 + if word_start[ti] { 6 } else { 0 };
			let rest = if qi + 1 == n {
				Some(0)
			} else {
				// The next character: right after this one (a run), or at a later word start.
				let run = (ti + 1 < m)
					.then(|| best[qi + 1][ti + 1])
					.flatten()
					.filter(|_| text[ti + 1] == query[qi + 1])
					.map(|s| s + 8);
				let jump = (ti + 2..m)
					.filter(|&t| word_start[t])
					.filter_map(|t| best[qi + 1][t].map(|s| s - (t - ti).min(5) as i32))
					.max();
				run.max(jump)
			};
			best[qi][ti] = rest.map(|r| here + r);
		}
	}
	// The first character may sit inside a word ("phone" finds "microphone"), for less.
	(0..m)
		.filter_map(|t| {
			let inside = if word_start[t] { 0 } else { 4 };
			best[0][t].map(|s| s - t.min(10) as i32 - inside)
		})
		.max()
}

/// The entries matching `query`, best first; with no query, in their own order.
pub(crate) fn filter(entries: &[Entry], query: &str) -> Vec<usize> {
	let mut hits: Vec<(i32, usize)> = entries
		.iter()
		.enumerate()
		.filter_map(|(i, e)| {
			let title = score(query, &e.title);
			let words = score(query, &format!("{} {}", e.title, e.keywords)).map(|s| s - 3);
			title.max(words).map(|s| (s, i))
		})
		.collect();
	// Stable: equal scores keep the list order (actions before channels before users).
	hits.sort_by_key(|h| std::cmp::Reverse(h.0));
	hits.into_iter().map(|(_, i)| i).take(MAX_ROWS).collect()
}

impl Ui {
	/// Everything the palette can do right now.
	fn palette_entries(&self) -> Vec<Entry> {
		let Some(w) = self.window() else { return Vec::new() };
		let on_server = w.get_screen() == Screen::Server;
		let status = w.get_status();
		let mut out = Vec::new();
		let mut action = |title: &str, keywords: &str, shortcut: &'static str, run: Run| {
			out.push(Entry {
				title: title.into(),
				kind: "Action",
				keywords: keywords.into(),
				shortcut,
				icon: 0,
				run,
			});
		};
		action(
			if status.input_muted { "Unmute microphone" } else { "Mute microphone" },
			"mic voice",
			"⌘⇧M",
			Run::ToggleMic,
		);
		action(
			if status.output_muted { "Turn sound on" } else { "Turn sound off" },
			"speakers headphones deafen",
			"⌘⇧D",
			Run::ToggleSpeakers,
		);
		if on_server {
			action(
				if status.away { "Back" } else { "Set away" },
				"status afk",
				"⌘⇧A",
				Run::ToggleAway,
			);
			if !status.whisper.is_empty() {
				action("Stop whispering", "whisper talk channel", "", Run::StopWhisper);
			}
			if let Some(own) = self.state.borrow().own_channel() {
				action(
					"Browse files of this channel",
					"upload download",
					"",
					Run::BrowseFiles(own),
				);
			}
			if status.can_share {
				action(
					if status.sharing { "Stop sharing screen" } else { "Share screen" },
					"screego stream screen share present",
					"",
					Run::ToggleScreenShare,
				);
			}
			action(
				"Find links in chat history",
				"urls links addresses posted collection search",
				"⌘⇧F",
				Run::Find(0),
			);
			action("Search chat history", "find messages text search old", "", Run::Find(1));
			action("Create channel", "new room", "", Run::CreateChannel);
			action("Edit my description", "profile about", "", Run::EditDescription);
			action(
				"Groups and permissions",
				"server groups channel groups members rights admin",
				"",
				Run::ManageGroups,
			);
			action("Bans", "banned unban ban list admin", "", Run::ManageBans);
			action("Disconnect", "leave quit close", "", Run::Disconnect);
		}
		action("Show transfers", "downloads uploads files", "", Run::ShowTransfers);
		if teas_client::update::is_supported() && cfg!(feature = "desktop") {
			action(
				"Check for updates",
				"upgrade version release preview",
				"",
				Run::CheckForUpdates,
			);
		}
		action("Connect to a server", "new tab bookmark address", "⌘T", Run::NewTab);
		for (i, page) in
			["General", "Audio", "Hotkeys", "Notifications", "Identities", "Account", "Privacy"]
				.iter()
				.enumerate()
		{
			out.push(Entry {
				title: format!("Settings: {page}"),
				kind: "Settings",
				keywords: if i == 0 {
					"preferences options scot image upload screen share".into()
				} else {
					"preferences options".into()
				},
				shortcut: if i == 0 { "⌘," } else { "" },
				icon: 6,
				run: Run::Settings(i as i32),
			});
		}

		if on_server {
			let state = self.state.borrow();
			let own_channel = state.own_channel();
			let rows = state.tree_rows(|_| false);
			for row in &rows {
				if let teas_client::TreeRow::Channel { id, .. } = *row {
					let c = &state.channels[&id];
					if c.kind != ChannelKind::Normal || Some(id) == own_channel {
						continue;
					}
					let parent =
						state.channels.get(&c.parent).map(|p| p.name.clone()).unwrap_or_default();
					out.push(Entry {
						title: format!("Join {}", c.name),
						kind: "Channel",
						keywords: format!("{} {parent} {}", c.name, c.topic),
						shortcut: "",
						icon: 1,
						run: Run::Join(id),
					});
				}
			}
			for row in &rows {
				if let teas_client::TreeRow::Client { id, .. } = *row {
					if id == state.own_client {
						continue;
					}
					let c = &state.clients[&id];
					out.push(Entry {
						title: format!("Message {}", c.name),
						kind: "User",
						keywords: format!("{} chat private pm", c.name),
						shortcut: "",
						icon: 2,
						run: Run::Message(id),
					});
				}
			}
			for chat in w.get_chat_tabs().iter().filter(|c| !c.active) {
				out.push(Entry {
					title: format!("Open chat {}", chat.title),
					kind: "Chat",
					keywords: "conversation".into(),
					shortcut: "",
					icon: 3,
					run: Run::Chat(chat.index),
				});
			}
		}
		for tab in w.get_server_tabs().iter().filter(|t| !t.active) {
			out.push(Entry {
				title: format!("Go to {}", tab.label),
				kind: "Server",
				keywords: "tab switch".into(),
				shortcut: "",
				icon: 4,
				run: Run::Tab(ConnectionId(tab.id as u64)),
			});
		}
		for section in w.get_bookmark_sections().iter() {
			for b in section.items.iter() {
				out.push(Entry {
					title: format!("Connect to {}", b.name),
					kind: "Bookmark",
					keywords: format!("{} {} {}", b.address, b.folder, b.nickname),
					shortcut: "",
					icon: 5,
					run: Run::Bookmark(b.id),
				});
			}
		}
		out
	}

	pub(crate) fn open_palette(&self) {
		let Some(w) = self.window() else { return };
		*self.palette.borrow_mut() = (self.palette_entries(), Vec::new());
		w.set_palette_query(SharedString::new());
		self.palette_filter("");
		w.set_showing_palette(true);
	}

	pub(crate) fn palette_filter(&self, query: &str) {
		let Some(w) = self.window() else { return };
		let items: Vec<PaletteItem> = {
			let mut palette = self.palette.borrow_mut();
			let shown = filter(&palette.0, query);
			let items = shown
				.iter()
				.map(|&i| {
					let e = &palette.0[i];
					PaletteItem {
						title: e.title.as_str().into(),
						kind: e.kind.into(),
						shortcut: e.shortcut.into(),
						icon: e.icon,
					}
				})
				.collect();
			palette.1 = shown;
			items
		};
		w.set_palette_items(Rc::new(VecModel::from(items)).into());
		w.set_palette_index(0);
	}

	pub(crate) fn palette_run(&self, row: i32) {
		let Some(w) = self.window() else { return };
		let run = {
			let palette = self.palette.borrow();
			let Some(&i) = palette.1.get(row.max(0) as usize) else { return };
			palette.0[i].run.clone()
		};
		w.set_showing_palette(false);
		match run {
			Run::ToggleMic => w.invoke_toggle_mic(),
			Run::ToggleSpeakers => w.invoke_toggle_speakers(),
			Run::ToggleAway => w.invoke_toggle_away(),
			Run::Settings(page) => {
				self.open_settings();
				w.set_settings_page(page);
			}
			Run::NewTab => w.invoke_new_tab(),
			Run::Disconnect => w.invoke_disconnect(),
			Run::StopWhisper => self.user_action(UserAction::StopWhisper, 0),
			Run::ShowTransfers => {
				w.set_files_tab(1);
				w.set_showing_files(true);
			}
			Run::BrowseFiles(channel) => self.browse_files(channel),
			Run::CreateChannel => self.new_channel(0),
			Run::EditDescription => self.open_description_prompt(None),
			Run::ManageGroups => self.open_groups(),
			Run::ManageBans => self.open_bans(),
			Run::ToggleScreenShare => self.toggle_screen_share(),
			Run::CheckForUpdates => {
				self.open_settings();
				if let Some(w) = self.window() {
					w.set_settings_page(0);
				}
				self.check_for_updates(false);
			}
			Run::Find(tab) => self.open_finder(tab),
			Run::Join(channel) => self.join(channel),
			Run::Message(client) => self.message_client(client),
			Run::Tab(id) => self.activate(id),
			Run::Chat(index) => self.select_chat(index),
			Run::Bookmark(id) => w.invoke_connect_bookmark(id),
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn entry(title: &str, keywords: &str) -> Entry {
		Entry {
			title: title.into(),
			kind: "Action",
			keywords: keywords.into(),
			shortcut: "",
			icon: 0,
			run: Run::NewTab,
		}
	}

	#[test]
	fn letters_must_come_in_order() {
		assert!(score("mic", "Mute microphone").is_some());
		assert!(score("mm", "Mute microphone").is_some());
		assert!(score("jo ar", "Join Area 1").is_some());
		assert!(score("cim", "Mute microphone").is_none());
		assert!(score("mute", "Message Uma chat private").is_none());
		assert!(score("phone", "Mute microphone").is_some(), "a start inside a word is allowed");
		assert!(score("ph", "Photos") > score("ph", "microphone"), "but a word start is better");
		assert!(score("a1", "Join Area1").is_some(), "digits start a word");
		assert_eq!(score("", "anything"), Some(0));
		// Word starts beat letters in the middle.
		assert!(score("jl", "Join Lobby") > score("jl", "Jolly"));
		// Runs beat scattered letters.
		assert!(score("lob", "Join Lobby") > score("lob", "Leave old bookmarks"));
	}

	#[test]
	fn best_matches_first_and_keywords_count() {
		let entries = vec![
			entry("Mute microphone", "mic voice"),
			entry("Join Music", ""),
			entry("Message Mia", "chat"),
			entry("Turn sound off", "speakers deafen"),
		];
		let titles = |q: &str| -> Vec<String> {
			filter(&entries, q).into_iter().map(|i| entries[i].title.clone()).collect()
		};
		assert_eq!(titles("mu"), ["Mute microphone", "Join Music"]);
		assert_eq!(titles("mute"), ["Mute microphone"], "no letters strewn over other words");
		assert_eq!(titles("deafen"), ["Turn sound off"]);
		assert_eq!(titles("").len(), 4, "no query shows everything in order");
		assert!(titles("zzz").is_empty());
	}
}
