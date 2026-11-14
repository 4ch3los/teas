//! The start screen's data: bookmarks, recent servers, the default nickname and the
//! identity to connect with.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::Context;
use slint::SharedString;
use teas_client::{Bookmarks, ConnectParams, Identities, PasswordChange};
use teas_store::{
	Bookmark, BookmarkId, Database, IdentityId, MemorySecrets, Paths, SecretStore, Settings,
};

use crate::chat_model::{avatar_color, initial};
use crate::{BookmarkDraft, BookmarkItem};

/// How many recent servers the start screen lists.
const RECENT: usize = 5;

pub struct Store {
	pub db: Arc<Mutex<Database>>,
	pub bookmarks: Bookmarks,
	pub identities: Identities,
	settings_file: Option<PathBuf>,
}

impl Store {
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
		let bookmarks = Bookmarks::new(db.clone(), secrets, identities.clone());
		Self { db, bookmarks, identities, settings_file }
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
					has_password: self.bookmarks.has_password(id).unwrap_or(false),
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
				has_password: b.id.is_some_and(|i| self.bookmarks.has_password(i).unwrap_or(false)),
				name: b.name.into(),
				address: b.address.into(),
				nickname: b.nickname.into(),
				channel: b.default_channel.into(),
				..Default::default()
			},
			None => BookmarkDraft {
				id: -1,
				address: address.into(),
				nickname: self.nickname().into(),
				..Default::default()
			},
		}
	}

	pub fn save(&self, d: &BookmarkDraft) -> anyhow::Result<()> {
		let id = (d.id >= 0).then_some(BookmarkId(i64::from(d.id)));
		// Keep the identity an existing bookmark already uses.
		let identity = match id {
			Some(id) => self
				.bookmarks
				.list()?
				.into_iter()
				.find(|b| b.id == Some(id))
				.and_then(|b| b.identity),
			None => None,
		};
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
		};
		let password = if !d.password.is_empty() {
			PasswordChange::Set(&d.password)
		} else if d.clear_password {
			PasswordChange::Clear
		} else {
			PasswordChange::Keep
		};
		self.bookmarks.save(&bookmark, password)?;
		Ok(())
	}

	pub fn delete(&self, id: i64) -> anyhow::Result<()> {
		self.bookmarks.delete(BookmarkId(id))?;
		Ok(())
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
			params.nickname = self.nickname();
		}
		Ok((params, identity, display_name(&b)))
	}

	/// Quick connect with the default identity; remembers the nickname for next time.
	pub fn quick_params(
		&self,
		address: &str,
		nickname: &str,
		password: &str,
	) -> anyhow::Result<(ConnectParams, IdentityId)> {
		let nickname = match nickname.trim() {
			"" => self.nickname(),
			n => {
				self.remember_nickname(n);
				n.to_string()
			}
		};
		let (key, identity) = self.default_identity()?;
		let params = ConnectParams {
			address: address.trim().to_string(),
			nickname,
			identity: Some(key),
			server_password: (!password.is_empty()).then(|| password.to_string()),
			..Default::default()
		};
		Ok((params, identity))
	}

	/// The first saved identity, or a new one called "Default".
	pub fn default_identity(&self) -> anyhow::Result<(String, IdentityId)> {
		let info = match self.identities.list()?.into_iter().next() {
			Some(i) => i,
			None => self.identities.create("Default")?,
		};
		Ok((self.identities.export(info.id)?, info.id))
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
	fn new_draft_takes_the_address() {
		let (_dir, s) = store();
		let d = s.draft(None, "203.0.113.4");
		assert_eq!(d.id, -1);
		assert_eq!(d.address, "203.0.113.4");
		assert_eq!(d.nickname, "Teas user");
	}
}
