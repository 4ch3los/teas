//! The server's ban list: who is banned, why, by whom and until when, with a search and a
//! way to lift a ban after asking.
//!
//! Teas cannot tell beforehand whether the server lets us see bans, so the sheet is always
//! offered and says plainly when the permission is missing. The demo keeps its own bans.

use slint::{ModelRc, SharedString, VecModel};
use teas_client::{Action, Ban, BanListError, ConnectionId};

use crate::{BanItem, PromptInfo, Ui, UserAction};

#[derive(Default)]
pub(crate) struct Bans {
	/// The tab the sheet shows; `None` while closed.
	connection: Option<ConnectionId>,
	/// The last answer; `None` while loading.
	list: Option<Result<Vec<Ban>, BanListError>>,
}

fn now() -> i64 {
	std::time::SystemTime::now()
		.duration_since(std::time::UNIX_EPOCH)
		.map_or(0, |d| d.as_secs() as i64)
}

/// The short tag for the time a ban has left: "5 minutes left", "3 days left", "Ended".
fn left(secs: u64) -> String {
	let unit = |n: u64, one: &str| format!("{n} {one}{} left", if n == 1 { "" } else { "s" });
	match secs {
		0 => "Ended".into(),
		s if s < 60 => "Less than a minute left".into(),
		s if s < 3600 => unit(s / 60, "minute"),
		s if s < 86_400 => unit(s / 3600, "hour"),
		s => unit(s / 86_400, "day"),
	}
}

/// Whether every word of `query` is somewhere in the ban.
pub(crate) fn matches(ban: &Ban, query: &str) -> bool {
	let haystack = [
		&ban.last_nickname,
		&ban.name,
		&ban.uid,
		&ban.ip,
		&ban.mytsid,
		&ban.reason,
		&ban.invoker_name,
		&ban.invoker_uid,
	]
	.iter()
	.map(|s| s.to_lowercase())
	.collect::<Vec<_>>()
	.join("\n");
	query
		.to_lowercase()
		.split_whitespace()
		.all(|word| haystack.contains(word) || word.trim_start_matches('#') == ban.id.to_string())
}

/// One row of the list, as of `now` (seconds since 1970).
pub(crate) fn ban_item(ban: &Ban, now: i64) -> BanItem {
	let mut targets = Vec::new();
	if !ban.uid.is_empty() {
		targets.push(format!("Unique id {}", ban.uid));
	}
	if !ban.ip.is_empty() {
		targets.push(format!("Address {}", ban.ip));
	}
	if !ban.name.is_empty() {
		targets.push(format!("Name {}", ban.name));
	}
	if !ban.mytsid.is_empty() {
		targets.push(format!("myTeamSpeak id {}", ban.mytsid));
	}

	let created = crate::files_ui::date_time(ban.created);
	let mut by = match (ban.invoker_name.is_empty(), created.is_empty()) {
		(false, false) => format!("Banned by {} on {created}", ban.invoker_name),
		(false, true) => format!("Banned by {}", ban.invoker_name),
		(true, false) => format!("Banned on {created}"),
		(true, true) => "Banned".into(),
	};
	if let Some(end) = ban.expires() {
		let end = crate::files_ui::date_time(end);
		if !end.is_empty() {
			let ended = ban.remaining(now) == Some(0);
			by.push_str(&format!(" · {} {end}", if ended { "ended" } else { "ends" }));
		}
	}
	if ban.enforcements > 0 {
		let n = ban.enforcements;
		by.push_str(&format!(" · kept them out {n} time{}", if n == 1 { "" } else { "s" }));
	}

	let label = ban.label();
	BanItem {
		id: ban.id as i32,
		title: if label.is_empty() { format!("Ban #{}", ban.id) } else { label.to_string() }.into(),
		targets: targets.join(" · ").into(),
		reason: ban.reason.as_str().into(),
		banned_by: by.into(),
		expires: match ban.remaining(now) {
			None => "Permanent".into(),
			Some(secs) => left(secs).into(),
		},
		permanent: ban.is_permanent(),
	}
}

/// Bans to try the sheet with in the demo.
fn demo_bans() -> Vec<Ban> {
	let now = now();
	vec![
		Ban {
			id: 3,
			uid: "b+P0CqXms5I0C+A66HZ4Sbu/PNw=".into(),
			last_nickname: "LoudLarry".into(),
			created: now - 3 * 86_400,
			duration: 7 * 86_400,
			invoker_name: "Mara".into(),
			reason: "Music in the channel, again".into(),
			enforcements: 4,
			..Default::default()
		},
		Ban {
			id: 7,
			ip: r"203\.0\.113\..*".into(),
			created: now - 40 * 86_400,
			invoker_name: "Admin".into(),
			reason: "Spam bots".into(),
			enforcements: 129,
			..Default::default()
		},
		Ban {
			id: 9,
			name: "troll.*".into(),
			uid: "uA0U7t4PBxdJ5TLnarsOHQh4/tY=".into(),
			last_nickname: "troll42".into(),
			created: now - 2 * 3600,
			duration: 3 * 3600,
			invoker_name: "Kai".into(),
			..Default::default()
		},
	]
}

impl Ui {
	pub(crate) fn open_bans(&self) {
		let Some(w) = self.window() else { return };
		let connection = self.connection();
		{
			let mut b = self.bans.borrow_mut();
			b.connection = Some(connection);
			b.list = None;
		}
		w.set_bans_query(SharedString::new());
		w.set_bans_notice(SharedString::new());
		w.set_showing_bans(true);
		self.bans_refresh();
	}

	pub(crate) fn bans_refresh(&self) {
		let Some(connection) = self.bans.borrow().connection else { return };
		if self.is_live() {
			self.bans.borrow_mut().list = None;
			self.dispatch(Action::ListBans { connection });
		} else if self.bans.borrow().list.is_none() {
			self.bans.borrow_mut().list = Some(Ok(demo_bans()));
		}
		self.render_bans();
	}

	pub(crate) fn bans_closed(&self) {
		*self.bans.borrow_mut() = Bans::default();
		if let Some(w) = self.window() {
			w.set_ban_items(ModelRc::default());
			w.set_ban_total(0);
		}
	}

	pub(crate) fn on_bans(&self, connection: ConnectionId, list: Result<Vec<Ban>, BanListError>) {
		let mut b = self.bans.borrow_mut();
		if b.connection != Some(connection) {
			return;
		}
		b.list = Some(list);
		drop(b);
		self.render_bans();
	}

	/// Removing a ban failed: say so in the sheet too, which may cover the chat.
	pub(crate) fn on_unban_failed(&self, connection: ConnectionId, error: &str) {
		if self.bans.borrow().connection != Some(connection) {
			return;
		}
		if let Some(w) = self.window() {
			let text = if error.contains("Permission") {
				"You do not have the permission to remove this ban.".to_string()
			} else {
				format!("The ban could not be removed: {error}.")
			};
			w.set_bans_notice(text.into());
		}
	}

	pub(crate) fn render_bans(&self) {
		let Some(w) = self.window() else { return };
		let query = w.get_bans_query().to_string();
		let b = self.bans.borrow();
		let now = now();
		match &b.list {
			None => {
				w.set_bans_loading(true);
				w.set_bans_error(SharedString::new());
				w.set_bans_denied(false);
				w.set_ban_items(ModelRc::default());
			}
			Some(Ok(list)) => {
				let items: Vec<BanItem> = list
					.iter()
					.filter(|ban| matches(ban, &query))
					.map(|ban| ban_item(ban, now))
					.collect();
				w.set_bans_loading(false);
				w.set_bans_error(SharedString::new());
				w.set_bans_denied(false);
				w.set_ban_total(list.len() as i32);
				w.set_ban_items(ModelRc::new(VecModel::from(items)));
			}
			Some(Err(e)) => {
				w.set_bans_loading(false);
				w.set_bans_denied(e.permission_denied);
				w.set_bans_error(format!("The server said: {}.", e.message).into());
				w.set_ban_total(0);
				w.set_ban_items(ModelRc::default());
			}
		}
	}

	/// Ask before lifting a ban.
	pub(crate) fn bans_unban(&self, item: BanItem) {
		let Some(w) = self.window() else { return };
		w.set_bans_notice(SharedString::new());
		let reason = if item.reason.is_empty() {
			String::new()
		} else {
			format!(" They were banned for: {}.", item.reason)
		};
		w.set_prompt(PromptInfo {
			action: UserAction::RemoveBan,
			id: item.id,
			title: format!("Unban {}?", item.title).into(),
			message: format!(
				"Whoever this ban matches can connect again right away.{reason} To keep them out later, they have to be banned again."
			)
			.into(),
			no_field: true,
			confirm: "Unban".into(),
			danger: true,
			..Default::default()
		});
		w.set_prompting(true);
	}

	pub(crate) fn remove_ban(&self, id: u32) {
		let Some(connection) = self.bans.borrow().connection else { return };
		if self.is_live() {
			// The list comes again once the server agreed.
			self.dispatch(Action::RemoveBan { connection, ban: id });
		} else {
			if let Some(Ok(list)) = &mut self.bans.borrow_mut().list {
				list.retain(|b| b.id != id);
			}
			self.render_bans();
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn rows() {
		let ban = Ban {
			id: 4,
			uid: "abc=".into(),
			ip: "1.2.3.4".into(),
			last_nickname: "Uma".into(),
			created: 1_000_000,
			duration: 2 * 86_400,
			invoker_name: "Kai".into(),
			reason: "spam".into(),
			enforcements: 1,
			..Default::default()
		};
		let item = ban_item(&ban, 1_000_000 + 3600);
		assert_eq!(item.id, 4);
		assert_eq!(item.title, "Uma");
		assert_eq!(item.targets, "Unique id abc= · Address 1.2.3.4");
		assert_eq!(item.reason, "spam");
		assert_eq!(item.expires, "1 day left");
		assert!(!item.permanent);
		assert!(item.banned_by.starts_with("Banned by Kai on "));
		assert!(item.banned_by.contains(" · ends "));
		assert!(item.banned_by.ends_with(" · kept them out 1 time"));

		assert_eq!(ban_item(&ban, 1_000_000 + 3 * 86_400).expires, "Ended");
		assert!(ban_item(&ban, 1_000_000 + 3 * 86_400).banned_by.contains(" · ended "));

		let permanent = Ban { id: 5, ..Default::default() };
		let item = ban_item(&permanent, 0);
		assert_eq!(item.title, "Ban #5");
		assert_eq!(item.expires, "Permanent");
		assert!(item.permanent);
	}

	#[test]
	fn time_left() {
		assert_eq!(left(0), "Ended");
		assert_eq!(left(59), "Less than a minute left");
		assert_eq!(left(60), "1 minute left");
		assert_eq!(left(7200), "2 hours left");
		assert_eq!(left(86_400 * 30), "30 days left");
	}

	#[test]
	fn search() {
		let ban = Ban {
			id: 12,
			uid: "AbC=".into(),
			last_nickname: "Uma".into(),
			invoker_name: "Kai".into(),
			reason: "Too loud".into(),
			..Default::default()
		};
		assert!(matches(&ban, ""));
		assert!(matches(&ban, "uma"));
		assert!(matches(&ban, "abc"));
		assert!(matches(&ban, "LOUD kai"));
		assert!(matches(&ban, "#12"));
		assert!(!matches(&ban, "uma quiet"));
		assert!(!matches(&ban, "13"));
	}
}
