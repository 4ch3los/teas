//! The start screen's data: bookmarks, recent servers, the default nickname and the
//! identity to connect with.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::Context;
use slint::SharedString;
use teas_client::{Account, Bookmarks, ConnectParams, Identities, IdentityInfo, PasswordChange};
use teas_store::{
	Bookmark, BookmarkId, Database, IdentityId, MemorySecrets, Paths, SecretKey, SecretStore,
	Settings,
};

use crate::chat_model::{avatar_color, initial};
use crate::{BookmarkDraft, BookmarkItem, BookmarkSection, IdentityItem};

/// How many recent servers the start screen lists.
const RECENT: usize = 5;

/// The start screen's data. Cheap to clone, so work that may wait on the keychain can take
/// a copy to a worker thread (see `Ui::store_in_background`). Of the methods here, the ones
/// that read or write keys are `default_identity`, `quick_params`, `bookmark_params`, `save`,
/// `delete` and `load_password_flags`; never call them on the UI thread.
#[derive(Clone)]
pub struct Store {
	pub db: Arc<Mutex<Database>>,
	pub bookmarks: Bookmarks,
	pub identities: Identities,
	/// The myTeamSpeak account; signing in and syncing use the network and the keychain.
	pub account: Arc<Account>,
	/// OS keychain or encrypted secrets file; access only off the UI thread.
	pub secrets: Arc<dyn SecretStore>,
	settings_file: Option<PathBuf>,
	/// Which bookmarks have a saved server password, as far as known: kept up to date by
	/// `save` and `delete`, filled from the keychain by `load_password_flags`.
	passwords: Arc<Mutex<HashMap<BookmarkId, bool>>>,
}

impl Store {
	/// Where the user may put sound packs by hand: `sounds` next to the settings file.
	pub fn sounds_dir(&self) -> Option<PathBuf> {
		Some(self.settings_file.as_ref()?.parent()?.join("sounds"))
	}

	/// Open the database, keychain and settings below `data_dir` (or the per-user default).
	/// Falls back to memory, so the UI still starts when the disk is not usable.
	pub fn open(data_dir: Option<&Path>) -> Self {
		let paths = match data_dir {
			Some(d) => Ok(Paths::under(d)),
			None => Paths::desktop(),
		}
		.and_then(|p| p.create_all().map(|()| p));
		let (db, secrets, settings_file) = match paths {
			Ok(paths) => {
				let db = Database::open(&paths.database_file()).unwrap_or_else(|e| {
					tracing::warn!(%e, "no database on disk, keeping it in memory");
					Database::open_in_memory().expect("in-memory database")
				});
				// A custom data directory gets its own keychain namespace, like the CLI.
				let namespace = data_dir.map(|d| d.canonicalize().unwrap_or_else(|_| d.to_owned()));
				let secrets: Arc<dyn SecretStore> = Arc::from(teas_store::secret_store(
					&paths.data_dir,
					namespace.as_ref().and_then(|p| p.to_str()),
				));
				(db, secrets, Some(paths.settings_file()))
			}
			Err(e) => {
				tracing::warn!(%e, "no data directory, keeping everything in memory");
				let db = Database::open_in_memory().expect("in-memory database");
				let secrets: Arc<dyn SecretStore> = Arc::new(MemorySecrets::default());
				(db, secrets, None)
			}
		};
		Self::new(db, secrets, settings_file)
	}

	pub fn new(
		db: Database,
		secrets: Arc<dyn SecretStore>,
		settings_file: Option<PathBuf>,
	) -> Self {
		let db = Arc::new(Mutex::new(db));
		let identities = Identities::new(db.clone(), secrets.clone());
		let bookmarks = Bookmarks::new(db.clone(), secrets.clone(), identities.clone());
		let account = Arc::new(Account::new(
			db.clone(),
			secrets.clone(),
			identities.clone(),
			bookmarks.clone(),
		));
		Self {
			db,
			bookmarks,
			identities,
			account,
			secrets,
			settings_file,
			passwords: Arc::default(),
		}
	}

	pub fn items(&self) -> Vec<BookmarkItem> {
		let list = self.bookmarks.list().unwrap_or_else(|e| {
			tracing::warn!(%e, "cannot read bookmarks");
			Vec::new()
		});
		list.into_iter()
			.filter_map(|b| {
				let id = b.id?;
				let name = display_name(&b);
				Some(BookmarkItem {
					id: id.0 as i32,
					initial: initial(&name),
					color: avatar_color(&name),
					name: name.into(),
					address: b.address.as_str().into(),
					nickname: b.nickname.as_str().into(),
					channel: b.default_channel.as_str().into(),
					has_password: self.has_password(id),
					synced: b.sync_uuid.is_some(),
					folder: b.folder.as_str().into(),
				})
			})
			.collect()
	}

	pub fn recent(&self) -> Vec<SharedString> {
		self.bookmarks
			.recent(RECENT)
			.unwrap_or_default()
			.into_iter()
			.map(SharedString::from)
			.collect()
	}

	/// The editor's fields for a bookmark, or an empty one (`id` -1) for `address`.
	pub fn draft(&self, id: Option<i64>, address: &str) -> BookmarkDraft {
		let found = id.and_then(|id| {
			self.bookmarks.list().ok()?.into_iter().find(|b| b.id == Some(BookmarkId(id)))
		});
		match found {
			Some(b) => BookmarkDraft {
				id: b.id.map_or(-1, |i| i.0 as i32),
				has_password: b.id.is_some_and(|i| self.has_password(i)),
				name: b.name.into(),
				address: b.address.into(),
				nickname: b.nickname.into(),
				channel: b.default_channel.into(),
				identity_id: b.identity.map_or(-1, |i| i.0 as i32),
				synced: b.sync_uuid.is_some(),
				..Default::default()
			},
			None => BookmarkDraft {
				id: -1,
				address: address.into(),
				nickname: self.nickname().into(),
				identity_id: -1,
				..Default::default()
			},
		}
	}

	pub fn save(&self, d: &BookmarkDraft) -> anyhow::Result<()> {
		let id = (d.id >= 0).then_some(BookmarkId(i64::from(d.id)));
		// Folder and link to the account are not edited here; keep them.
		let existing =
			id.and_then(|id| self.bookmarks.list().ok()?.into_iter().find(|b| b.id == Some(id)));
		// Database ids start at 1; -1 (and a zeroed draft) mean the default identity.
		let identity = (d.identity_id > 0).then_some(IdentityId(i64::from(d.identity_id)));
		let address = d.address.trim().to_string();
		let name = match d.name.trim() {
			"" => address.clone(),
			n => n.to_string(),
		};
		let bookmark = Bookmark {
			id,
			name,
			address,
			nickname: d.nickname.trim().to_string(),
			identity,
			default_channel: d.channel.trim().to_string(),
			folder: existing.as_ref().map(|b| b.folder.clone()).unwrap_or_default(),
			sync_uuid: existing.and_then(|b| b.sync_uuid),
		};
		let password = if !d.password.is_empty() {
			PasswordChange::Set(&d.password)
		} else if d.clear_password {
			PasswordChange::Clear
		} else {
			PasswordChange::Keep
		};
		let id = self.bookmarks.save(&bookmark, password)?;
		let mut passwords = self.passwords.lock().unwrap();
		match password {
			PasswordChange::Set(_) => drop(passwords.insert(id, true)),
			PasswordChange::Clear => drop(passwords.insert(id, false)),
			PasswordChange::Keep => {}
		}
		Ok(())
	}

	pub fn delete(&self, id: i64) -> anyhow::Result<()> {
		self.bookmarks.delete(BookmarkId(id))?;
		self.passwords.lock().unwrap().remove(&BookmarkId(id));
		Ok(())
	}

	/// Whether the bookmark has a saved server password, from what is known so far.
	fn has_password(&self, id: BookmarkId) -> bool {
		self.passwords.lock().unwrap().get(&id).copied().unwrap_or(false)
	}

	/// Look up in the keychain which bookmarks have a saved server password. Returns whether
	/// that changed what the start screen shows. May wait on the keychain.
	pub fn load_password_flags(&self) -> bool {
		let Ok(list) = self.bookmarks.list() else { return false };
		let mut changed = false;
		for id in list.into_iter().filter_map(|b| b.id) {
			let has = match self.bookmarks.has_password(id) {
				Ok(h) => h,
				Err(e) => {
					tracing::warn!(%e, "cannot read a saved server password");
					continue;
				}
			};
			changed |= self.passwords.lock().unwrap().insert(id, has) != Some(has);
		}
		changed
	}

	/// Everything to connect to a bookmark, and the identity it uses.
	pub fn bookmark_params(&self, id: i64) -> anyhow::Result<(ConnectParams, IdentityId, String)> {
		let b = self
			.bookmarks
			.list()?
			.into_iter()
			.find(|b| b.id == Some(BookmarkId(id)))
			.context("the bookmark no longer exists")?;
		let mut params = self.bookmarks.connect_params(&b)?;
		let identity = match b.identity {
			Some(i) => i,
			None => {
				let (key, i) = self.default_identity()?;
				params.identity = Some(key);
				i
			}
		};
		if params.nickname.is_empty() {
			params.nickname = self.nickname_for(identity);
		}
		Ok((params, identity, display_name(&b)))
	}

	/// Connect to `address`, reusing a matching bookmark's password, identity and channel
	/// when one exists (used when redialing from iOS / CarPlay Recents).
	#[cfg(target_os = "ios")]
	pub fn params_for_address(
		&self,
		address: &str,
	) -> anyhow::Result<(ConnectParams, IdentityId, String)> {
		let wanted = address.trim();
		if let Ok(list) = self.bookmarks.list()
			&& let Some(id) = list
				.into_iter()
				.find(|b| b.address.trim().eq_ignore_ascii_case(wanted))
				.and_then(|b| b.id)
		{
			return self.bookmark_params(id.0);
		}
		let (params, identity) = self.quick_params(wanted, "", "")?;
		Ok((params, identity, wanted.to_string()))
	}

	/// Quick connect with the default identity; remembers the nickname for next time.
	pub fn quick_params(
		&self,
		address: &str,
		nickname: &str,
		password: &str,
	) -> anyhow::Result<(ConnectParams, IdentityId)> {
		let (key, identity) = self.default_identity()?;
		let nickname = match nickname.trim() {
			"" => self.nickname_for(identity),
			n => {
				self.remember_nickname(n);
				n.to_string()
			}
		};
		let params = ConnectParams {
			address: address.trim().to_string(),
			nickname,
			identity: Some(key),
			server_password: (!password.is_empty()).then(|| password.to_string()),
			..Default::default()
		};
		Ok((params, identity))
	}

	/// The identity chosen as default in settings, else the oldest saved one, else a new one
	/// called "Default".
	pub fn default_identity(&self) -> anyhow::Result<(String, IdentityId)> {
		let list = self.identities.list()?;
		let chosen = self.settings().and_then(|s| s.default_identity);
		let info = match pick_default(&list, chosen) {
			Some(i) => i.clone(),
			None => self.identities.create("Default")?,
		};
		Ok((self.identities.export(info.id)?, info.id))
	}

	/// The saved identities for settings, the default one marked.
	pub fn identity_items(&self, raising: &dyn Fn(IdentityId) -> Option<u8>) -> Vec<IdentityItem> {
		let list = self.identities.list().unwrap_or_else(|e| {
			tracing::warn!(%e, "cannot read identities");
			Vec::new()
		});
		let chosen = self.settings().and_then(|s| s.default_identity);
		let default = pick_default(&list, chosen).map(|i| i.id);
		list.iter()
			.map(|i| IdentityItem {
				id: i.id.0 as i32,
				name: i.name.as_str().into(),
				nickname: i.nickname.as_str().into(),
				uid: i.uid.as_str().into(),
				// 0 while not known yet.
				level: i.level.map_or(0, i32::from),
				is_default: Some(i.id) == default,
				raising: raising(i.id).is_some(),
				raising_to: raising(i.id).map_or(0, i32::from),
				initial: initial(&i.name),
				color: avatar_color(&i.name),
				synced: i.sync_uuid.is_some(),
			})
			.collect()
	}

	/// Nickname for a connection with `identity` when none is given: the identity's, else
	/// the one from settings.
	pub fn nickname_for(&self, identity: IdentityId) -> String {
		match self.identities.get(identity) {
			Ok(i) if !i.nickname.is_empty() => i.nickname,
			_ => self.nickname(),
		}
	}

	/// Nickname used when none is given: the saved one, else a neutral default.
	pub fn nickname(&self) -> String {
		let saved = self.settings().map(|s| s.nickname).unwrap_or_default();
		if saved.is_empty() { "Teas user".to_string() } else { saved }
	}

	fn remember_nickname(&self, nickname: &str) {
		let (Some(path), Some(mut settings)) = (&self.settings_file, self.settings()) else {
			return;
		};
		if settings.nickname != nickname {
			settings.nickname = nickname.to_string();
			if let Err(e) = settings.save(path) {
				tracing::warn!(%e, "cannot save the nickname");
			}
		}
	}

	fn settings(&self) -> Option<Settings> {
		Settings::load(self.settings_file.as_ref()?).ok()
	}

	/// The settings file, or defaults if there is none (or it cannot be read).
	pub fn load_settings(&self) -> Settings {
		let Some(path) = &self.settings_file else { return Settings::default() };
		Settings::load(path).unwrap_or_else(|e| {
			tracing::warn!(%e, "cannot read the settings, using defaults");
			Settings::default()
		})
	}

	pub fn save_settings(&self, settings: &Settings) {
		if let Some(path) = &self.settings_file
			&& let Err(e) = settings.save(path)
		{
			tracing::warn!(%e, "cannot save the settings");
		}
	}

	/// The saved scot API token, if any. May wait on the keychain.
	pub fn scot_token(&self) -> anyhow::Result<Option<String>> {
		Ok(self.secrets.get(&SecretKey::ScotToken)?.filter(|t| !t.trim().is_empty()))
	}

	/// Save the scot API token in the keychain. May wait on the keychain.
	pub fn set_scot_token(&self, token: &str) -> anyhow::Result<()> {
		self.secrets.set(&SecretKey::ScotToken, token.trim())?;
		Ok(())
	}

	/// Forget the saved scot API token. May wait on the keychain.
	pub fn clear_scot_token(&self) -> anyhow::Result<()> {
		self.secrets.delete(&SecretKey::ScotToken)?;
		Ok(())
	}
}

/// Bookmarks by folder for the start screen: those in no folder first, then the folders in
/// the order their first bookmark comes.
pub fn sections(items: &[BookmarkItem]) -> Vec<BookmarkSection> {
	let mut out: Vec<(SharedString, Vec<BookmarkItem>)> = vec![(SharedString::new(), Vec::new())];
	for item in items {
		match out.iter_mut().find(|(f, _)| *f == item.folder) {
			Some((_, list)) => list.push(item.clone()),
			None => out.push((item.folder.clone(), vec![item.clone()])),
		}
	}
	out.into_iter()
		.filter(|(_, list)| !list.is_empty())
		.map(|(folder, list)| BookmarkSection {
			folder,
			items: slint::ModelRc::new(slint::VecModel::from(list)),
		})
		.collect()
}

/// The identity settings chose if it still exists, else the oldest.
fn pick_default(list: &[IdentityInfo], chosen: Option<i64>) -> Option<&IdentityInfo> {
	chosen.and_then(|c| list.iter().find(|i| i.id.0 == c)).or_else(|| list.first())
}

/// `base`, or `base (2)`, `base (3)`, … if that name is taken.
pub fn unique_name(base: &str, taken: &[String]) -> String {
	let mut name = base.to_string();
	let mut n = 2;
	while taken.contains(&name) {
		name = format!("{base} ({n})");
		n += 1;
	}
	name
}

fn display_name(b: &Bookmark) -> String {
	if b.name.is_empty() { b.address.clone() } else { b.name.clone() }
}

#[cfg(test)]
mod tests {
	use super::*;

	/// In memory, apart from the settings file; never the real keychain.
	fn store() -> (tempdir::Dir, Store) {
		let dir = tempdir::Dir::new();
		let store = Store::new(
			Database::open_in_memory().unwrap(),
			Arc::new(MemorySecrets::default()),
			Some(dir.path().join("settings.toml")),
		);
		(dir, store)
	}

	/// A throwaway directory, removed on drop.
	mod tempdir {
		pub struct Dir(std::path::PathBuf);
		impl Dir {
			pub fn new() -> Self {
				use std::sync::atomic::{AtomicU32, Ordering};
				static N: AtomicU32 = AtomicU32::new(0);
				let p = std::env::temp_dir().join(format!(
					"teas-ui-start-{}-{}",
					std::process::id(),
					N.fetch_add(1, Ordering::Relaxed)
				));
				std::fs::create_dir_all(&p).unwrap();
				Self(p)
			}
			pub fn path(&self) -> &std::path::Path {
				&self.0
			}
		}
		impl Drop for Dir {
			fn drop(&mut self) {
				let _ = std::fs::remove_dir_all(&self.0);
			}
		}
	}

	fn draft(address: &str) -> BookmarkDraft {
		BookmarkDraft { id: -1, address: address.into(), ..Default::default() }
	}

	#[test]
	fn save_edit_and_delete_bookmarks() {
		let (_dir, s) = store();
		s.save(&BookmarkDraft { name: "  ".into(), ..draft(" ts.example.net ") }).unwrap();
		let items = s.items();
		assert_eq!(items.len(), 1);
		// An empty name falls back to the address; whitespace is trimmed.
		assert_eq!(items[0].name, "ts.example.net");
		assert_eq!(items[0].address, "ts.example.net");
		assert!(!items[0].has_password);

		let mut d = s.draft(Some(i64::from(items[0].id)), "");
		d.name = "Home".into();
		d.password = "secret".into();
		s.save(&d).unwrap();
		let items = s.items();
		assert_eq!(items.len(), 1);
		assert_eq!(items[0].name, "Home");
		assert!(items[0].has_password);

		// An empty password keeps the saved one; "forget" clears it.
		let mut d = s.draft(Some(i64::from(items[0].id)), "");
		assert!(d.has_password);
		s.save(&d).unwrap();
		assert!(s.items()[0].has_password);
		d.clear_password = true;
		s.save(&d).unwrap();
		assert!(!s.items()[0].has_password);

		s.delete(i64::from(items[0].id)).unwrap();
		assert!(s.items().is_empty());
	}

	#[test]
	fn connecting_uses_one_default_identity() {
		let (_dir, s) = store();
		let (a, ida) = s.quick_params("one.example", "", "").unwrap();
		let (b, idb) = s.quick_params("two.example", "Kai", "pw").unwrap();
		assert_eq!(ida, idb);
		assert_eq!(a.identity, b.identity);
		assert_eq!(a.nickname, "Teas user");
		assert_eq!(b.server_password.as_deref(), Some("pw"));
		// The nickname is remembered for the next quick connect.
		assert_eq!(s.nickname(), "Kai");

		s.save(&draft("three.example")).unwrap();
		let id = s.items()[0].id;
		let (p, idc, name) = s.bookmark_params(i64::from(id)).unwrap();
		assert_eq!(idc, ida);
		assert_eq!(p.nickname, "Kai");
		assert_eq!(name, "three.example");
	}

	#[test]
	fn default_identity_follows_settings_and_bookmarks_keep_theirs() {
		let (_dir, s) = store();
		let a = s.identities.create("A").unwrap();
		let b = s.identities.create("B").unwrap();
		s.identities.set_nickname(b.id, "Bee").unwrap();
		assert_eq!(s.default_identity().unwrap().1, a.id);

		let mut settings = s.load_settings();
		settings.default_identity = Some(b.id.0);
		s.save_settings(&settings);
		assert_eq!(s.default_identity().unwrap().1, b.id);
		let items = s.identity_items(&|_| None);
		assert!(!items[0].is_default && items[1].is_default);
		// Quick connect without a nickname takes the identity's.
		assert_eq!(s.quick_params("x.example", "", "").unwrap().0.nickname, "Bee");

		// A bookmark with its own identity and no nickname.
		s.save(&BookmarkDraft { identity_id: a.id.0 as i32, ..draft("y.example") }).unwrap();
		let id = i64::from(s.items()[0].id);
		assert_eq!(s.draft(Some(id), "").identity_id, a.id.0 as i32);
		let (p, used, _) = s.bookmark_params(id).unwrap();
		assert_eq!(used, a.id);
		assert_eq!(p.nickname, "Teas user");

		// A deleted default falls back to the oldest; the bookmark to the default.
		s.identities.delete(a.id).unwrap();
		assert_eq!(s.draft(Some(id), "").identity_id, -1);
		assert_eq!(s.bookmark_params(id).unwrap().1, b.id);
		s.identities.delete(b.id).unwrap();
		let c = s.identities.create("C").unwrap();
		assert_eq!(s.default_identity().unwrap().1, c.id);
	}

	#[test]
	fn unique_names() {
		let taken = vec!["A".to_string(), "A (2)".to_string()];
		assert_eq!(unique_name("A", &taken), "A (3)");
		assert_eq!(unique_name("B", &taken), "B");
	}

	#[test]
	fn password_flags_come_from_the_keychain_once() {
		let (_dir, s) = store();
		s.save(&BookmarkDraft { password: "pw".into(), ..draft("a.example") }).unwrap();
		s.save(&draft("b.example")).unwrap();
		// Another Store on the same data knows nothing until it looks.
		let fresh = Store { passwords: Arc::default(), ..s.clone() };
		assert!(fresh.items().iter().all(|i| !i.has_password));
		assert!(fresh.load_password_flags());
		let items = fresh.items();
		assert_eq!(
			items.iter().map(|i| (i.address.as_str(), i.has_password)).collect::<Vec<_>>(),
			[("a.example", true), ("b.example", false)]
		);
		assert!(!fresh.load_password_flags());
	}

	#[test]
	fn new_draft_takes_the_address() {
		let (_dir, s) = store();
		let d = s.draft(None, "203.0.113.4");
		assert_eq!(d.id, -1);
		assert_eq!(d.address, "203.0.113.4");
		assert_eq!(d.nickname, "Teas user");
	}

	#[test]
	fn scot_token_round_trip() {
		let (_dir, s) = store();
		assert_eq!(s.scot_token().unwrap(), None);
		s.set_scot_token("  scot_abc123  ").unwrap();
		assert_eq!(s.scot_token().unwrap().as_deref(), Some("scot_abc123"));
		s.clear_scot_token().unwrap();
		assert_eq!(s.scot_token().unwrap(), None);
	}
}
