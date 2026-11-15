//! Identities: the key pairs a client is known by on servers (plan, section 5, "Connecting").
//!
//! The name and public uid live in the database, the private key in the keychain under
//! [`SecretKey::Identity`]. Keys are kept in TeamSpeak's `<counter>V<key>` format, where
//! the counter is the proof of work behind the security level.

use std::sync::{Arc, Mutex};

use teas_store::{Database, IdentityId, SecretKey, SecretStore};

use crate::teamspeak::{self, FoundIdentity};

/// The level `tsclientlib` gives new identities, and what most servers ask for.
pub const DEFAULT_LEVEL: u8 = 8;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IdentityInfo {
	pub id: IdentityId,
	pub name: String,
	/// Public unique id, as servers show it.
	pub uid: String,
	/// Hash cash security level; servers can require a minimum. `None` until known: older
	/// rows get it from [`Identities::fill_levels`].
	pub level: Option<u8>,
	/// Nickname to use with this identity when a bookmark does not set one; may be empty.
	pub nickname: String,
	pub created_at: i64,
	/// Item uuid in the myTeamSpeak account it is synced with; `None` for local ones.
	pub sync_uuid: Option<String>,
}

/// An identity read from TeamSpeak data or pasted text, checked but not saved yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportCandidate {
	/// Suggested name: the official client's, else the nickname, else "Imported".
	pub name: String,
	pub nickname: String,
	pub uid: String,
	pub level: u8,
	/// The official client's default identity.
	pub default: bool,
	/// The saved identity with the same key, if any; such a candidate cannot be added.
	pub existing: Option<String>,
	/// In `<counter>V<key>` format.
	key: String,
}

#[derive(Debug, thiserror::Error)]
pub enum IdentityError {
	#[error(transparent)]
	Store(#[from] teas_store::Error),
	#[error("not an identity: {0}")]
	Invalid(String),
	#[error("identity {0:?} does not exist")]
	NotFound(IdentityId),
	#[error("the key of identity {0:?} is missing from the keychain")]
	MissingKey(IdentityId),
	#[error("this identity is already saved as \"{0}\"")]
	Duplicate(String),
}

pub type Result<T> = std::result::Result<T, IdentityError>;

/// Create, import, export, rename, delete and upgrade identities.
///
/// Creating and raising the level are CPU work (a new identity takes a moment, each extra
/// level about twice as long as the one before); run them off the UI thread.
#[derive(Clone)]
pub struct Identities {
	db: Arc<Mutex<Database>>,
	secrets: Arc<dyn SecretStore>,
}

impl Identities {
	pub fn new(db: Arc<Mutex<Database>>, secrets: Arc<dyn SecretStore>) -> Self {
		Self { db, secrets }
	}

	/// All identities, oldest first. Reads the database only: the keychain may ask the user
	/// for each key, so listing must not touch it.
	pub fn list(&self) -> Result<Vec<IdentityInfo>> {
		let records = self.db.lock().unwrap().identities()?;
		Ok(records
			.into_iter()
			.map(|r| IdentityInfo {
				id: r.id,
				name: r.name,
				uid: r.uid,
				level: r.level,
				nickname: r.nickname,
				created_at: r.created_at,
				sync_uuid: r.sync_uuid,
			})
			.collect())
	}

	/// Store the level of identities saved before it was kept in the database, reading
	/// their keys. The keychain may ask the user for each, so run it off the UI thread.
	/// Returns how many were filled in; ones whose key is missing stay unknown.
	pub fn fill_levels(&self) -> Result<usize> {
		let mut filled = 0;
		for info in self.list()?.into_iter().filter(|i| i.level.is_none()) {
			match self.load(info.id) {
				Ok(identity) => {
					self.db.lock().unwrap().set_identity_level(info.id, identity.level())?;
					filled += 1;
				}
				Err(IdentityError::MissingKey(_) | IdentityError::Invalid(_)) => {}
				Err(e) => return Err(e),
			}
		}
		Ok(filled)
	}

	pub fn get(&self, id: IdentityId) -> Result<IdentityInfo> {
		self.list()?.into_iter().find(|i| i.id == id).ok_or(IdentityError::NotFound(id))
	}

	pub fn find_by_name(&self, name: &str) -> Result<Option<IdentityInfo>> {
		Ok(self.list()?.into_iter().find(|i| i.name == name))
	}

	/// Create a new identity at [`DEFAULT_LEVEL`].
	pub fn create(&self, name: &str) -> Result<IdentityInfo> {
		self.save(name, "", tsclientlib::Identity::create())
	}

	/// Import the first identity in `text`: TeamSpeak's `<counter>V<key>` format (also with
	/// the obfuscated key of the official client's settings and export files), a bare key,
	/// or an exported `.ini` file. Keeps the nickname an export carries.
	pub fn import(&self, name: &str, text: &str) -> Result<IdentityInfo> {
		let found = teamspeak::parse_text(text);
		let first = found.first().ok_or_else(|| IdentityError::Invalid("no key found".into()))?;
		let identity = parse_key(&first.key)?;
		self.save(name, &first.nickname, identity)
	}

	/// Check identities found in TeamSpeak data (see [`crate::teamspeak`]): which are valid,
	/// their uid and level, and which are already saved. Invalid keys are counted, not
	/// listed; a key found twice is listed once.
	pub fn candidates(&self, found: &[FoundIdentity]) -> Result<(Vec<ImportCandidate>, usize)> {
		let saved = self.list()?;
		let mut out: Vec<ImportCandidate> = Vec::new();
		let mut invalid = 0;
		for f in found {
			let Ok(identity) = parse_key(&f.key) else {
				invalid += 1;
				continue;
			};
			let uid = uid_of(&identity);
			if out.iter().any(|c| c.uid == uid) {
				continue;
			}
			let name = [f.name.trim(), f.nickname.trim()]
				.into_iter()
				.find(|n| !n.is_empty())
				.unwrap_or("Imported")
				.to_string();
			out.push(ImportCandidate {
				name,
				nickname: f.nickname.trim().to_string(),
				existing: saved.iter().find(|s| s.uid == uid).map(|s| s.name.clone()),
				uid,
				level: identity.level(),
				default: f.default,
				key: crate::connection::export_identity(&identity),
			});
		}
		Ok((out, invalid))
	}

	/// Save a candidate from [`Identities::candidates`]. Its name gets a number if another
	/// identity has it already.
	pub fn add(&self, candidate: &ImportCandidate) -> Result<IdentityInfo> {
		let taken: Vec<String> = self.list()?.into_iter().map(|i| i.name).collect();
		let mut name = candidate.name.clone();
		let mut n = 2;
		while taken.contains(&name) {
			name = format!("{} ({n})", candidate.name);
			n += 1;
		}
		self.save(&name, &candidate.nickname, parse_key(&candidate.key)?)
	}

	/// Save an identity from a myTeamSpeak account, linked to its item. Its name gets a
	/// number if another identity has it already.
	pub(crate) fn add_synced(
		&self,
		name: &str,
		nickname: &str,
		key: &str,
		sync_uuid: &str,
	) -> Result<IdentityInfo> {
		let identity = parse_key(key)?;
		let taken: Vec<String> = self.list()?.into_iter().map(|i| i.name).collect();
		let base = if name.trim().is_empty() { "myTeamSpeak" } else { name.trim() };
		let mut name = base.to_string();
		let mut n = 2;
		while taken.contains(&name) {
			name = format!("{base} ({n})");
			n += 1;
		}
		let info = self.save(&name, nickname, identity)?;
		self.db.lock().unwrap().set_identity_sync_uuid(info.id, Some(sync_uuid))?;
		self.get(info.id)
	}

	/// The uid of a key in any form [`Identities::import`] reads.
	pub(crate) fn uid_of_key(key: &str) -> Result<String> {
		Ok(uid_of(&parse_key(key)?))
	}

	/// The identity as the official client exports it (an `.ini` with an obfuscated key),
	/// so it and Teas can import it. It contains the private key.
	pub fn export_teamspeak(&self, id: IdentityId) -> Result<String> {
		let info = self.get(id)?;
		Ok(teamspeak::to_ini(&info.name, &info.nickname, &self.load(id)?))
	}

	/// The identity in `<counter>V<key>` format, for [`ConnectParams::identity`] and for
	/// backups. It contains the private key.
	///
	/// [`ConnectParams::identity`]: crate::ConnectParams::identity
	pub fn export(&self, id: IdentityId) -> Result<String> {
		self.secrets.get(&SecretKey::Identity(id.0))?.ok_or(IdentityError::MissingKey(id))
	}

	pub fn rename(&self, id: IdentityId, name: &str) -> Result<()> {
		self.get(id)?;
		self.db.lock().unwrap().rename_identity(id, name)?;
		Ok(())
	}

	pub fn set_nickname(&self, id: IdentityId, nickname: &str) -> Result<()> {
		self.get(id)?;
		self.db.lock().unwrap().set_identity_nickname(id, nickname.trim())?;
		Ok(())
	}

	/// Delete the identity and its key. Bookmarks that used it fall back to none.
	pub fn delete(&self, id: IdentityId) -> Result<()> {
		self.get(id)?;
		self.db.lock().unwrap().delete_identity(id)?;
		self.secrets.delete(&SecretKey::Identity(id.0))?;
		Ok(())
	}

	/// Raise the security level to at least `target`. Blocks until done; returns the level.
	pub fn raise_level(&self, id: IdentityId, target: u8) -> Result<u8> {
		let mut identity = self.load(id)?;
		if identity.level() < target {
			identity.upgrade_level(target);
			self.store_key(id, &identity)?;
		}
		Ok(identity.level())
	}

	/// Store an identity a connection upgraded (see [`Notification::IdentityUpgraded`]),
	/// if it is the same key and a higher level than the saved one.
	///
	/// [`Notification::IdentityUpgraded`]: crate::Notification::IdentityUpgraded
	pub fn update_from_connection(&self, id: IdentityId, export: &str) -> Result<()> {
		let new = parse_key(export)?;
		let old = self.load(id)?;
		if uid_of(&new) == uid_of(&old) && new.level() > old.level() {
			self.store_key(id, &new)?;
		}
		Ok(())
	}

	fn save(
		&self,
		name: &str,
		nickname: &str,
		identity: tsclientlib::Identity,
	) -> Result<IdentityInfo> {
		let uid = uid_of(&identity);
		if let Some(existing) = self.list()?.into_iter().find(|i| i.uid == uid) {
			return Err(IdentityError::Duplicate(existing.name));
		}
		let id = {
			let db = self.db.lock().unwrap();
			let id = db.create_identity(name, &uid, crate::connection::now_ms())?;
			if !nickname.trim().is_empty() {
				db.set_identity_nickname(id, nickname.trim())?;
			}
			id
		};
		if let Err(e) = self.store_key(id, &identity) {
			let _ = self.db.lock().unwrap().delete_identity(id);
			return Err(e);
		}
		self.get(id)
	}

	fn load(&self, id: IdentityId) -> Result<tsclientlib::Identity> {
		parse_key(&self.export(id)?)
	}

	fn store_key(&self, id: IdentityId, identity: &tsclientlib::Identity) -> Result<()> {
		let export = crate::connection::export_identity(identity);
		self.secrets.set(&SecretKey::Identity(id.0), &export)?;
		self.db.lock().unwrap().set_identity_level(id, identity.level())?;
		Ok(())
	}
}

fn parse_key(key: &str) -> Result<tsclientlib::Identity> {
	let key = key.trim().trim_matches('"');
	tsclientlib::Identity::new_from_str(key).map_err(|e| IdentityError::Invalid(e.to_string()))
}

fn uid_of(identity: &tsclientlib::Identity) -> String {
	identity.key().to_pub().get_uid()
}

#[cfg(test)]
mod tests {
	use teas_store::MemorySecrets;

	use super::*;

	/// From tsproto's tests: a known key with counter 2792354, level 21.
	const KEY: &str = "MG8DAgeAAgEgAiEA6rtKxDn/o/Bo50rNtAE5Ph3h2RKLHQ0gbFkvm2yA79kCIQCrfzAZts/\
		vHP+3MOetKLjNnpZXt4c6U3UB4gWLKR4H9AIgYTyJofmztcTBjq3KZcDdxu+G4RPVwE5vg8VaN2jbQao=";
	const UID: &str = "test/9PZ9vww/Bpf5vJxtJhpz80=";

	fn identities() -> Identities {
		Identities::new(
			Arc::new(Mutex::new(Database::open_in_memory().unwrap())),
			Arc::new(MemorySecrets::default()),
		)
	}

	#[test]
	fn import_export_round_trip() {
		let ids = identities();
		let info = ids.import("Main", &format!("2792354V{KEY}")).unwrap();
		assert_eq!(info.uid, UID);
		assert_eq!(info.level, Some(21));
		let export = ids.export(info.id).unwrap();
		assert!(export.starts_with("2792354V"));

		// The export imports to the same identity elsewhere.
		let other = identities();
		assert_eq!(other.import("Copy", &export).unwrap().uid, UID);
	}

	#[test]
	fn import_from_ini_and_rejects_garbage() {
		let ids = identities();
		let ini = format!("[Identity]\nid=Main\nidentity=\"2792354V{KEY}\"\nnickname=me\n");
		assert_eq!(ids.import("Main", &ini).unwrap().level, Some(21));
		assert!(matches!(ids.import("Bad", "hello"), Err(IdentityError::Invalid(_))));
	}

	#[test]
	fn import_keeps_the_export_nickname() {
		let ids = identities();
		let ini = format!("[Identity]\nid=Main\nidentity=\"2792354V{KEY}\"\nnickname=Kai\n");
		let info = ids.import("Main", &ini).unwrap();
		assert_eq!(info.nickname, "Kai");
		ids.set_nickname(info.id, " Other ").unwrap();
		assert_eq!(ids.get(info.id).unwrap().nickname, "Other");
	}

	#[test]
	fn candidates_mark_saved_and_invalid_keys() {
		let ids = identities();
		ids.import("Main", &format!("2792354V{KEY}")).unwrap();
		let fresh = tsclientlib::Identity::create();
		let found = [
			FoundIdentity {
				name: "Old".into(),
				key: format!("2792354V{KEY}"),
				..Default::default()
			},
			FoundIdentity { key: "garbage".into(), ..Default::default() },
			FoundIdentity {
				nickname: "Kai".into(),
				key: crate::connection::export_identity(&fresh),
				default: true,
				..Default::default()
			},
			// The same key again, from another file.
			FoundIdentity { name: "Dup".into(), key: KEY.into(), ..Default::default() },
		];
		let (c, invalid) = ids.candidates(&found).unwrap();
		assert_eq!(invalid, 1);
		assert_eq!(c.len(), 2);
		assert_eq!(c[0].existing.as_deref(), Some("Main"));
		assert_eq!(c[0].level, 21);
		assert_eq!((c[1].name.as_str(), c[1].existing.as_ref(), c[1].default), ("Kai", None, true));

		// Adding gives a free name and keeps the nickname.
		ids.create("Kai").unwrap();
		let added = ids.add(&c[1]).unwrap();
		assert_eq!(added.name, "Kai (2)");
		assert_eq!(added.nickname, "Kai");
		assert_eq!(added.uid, uid_of(&fresh));
		assert!(matches!(ids.add(&c[0]), Err(IdentityError::Duplicate(_))));
	}

	#[test]
	fn teamspeak_export_imports_again() {
		let ids = identities();
		let info = ids.import("Main", &format!("2792354V{KEY}")).unwrap();
		ids.set_nickname(info.id, "Kai").unwrap();
		let ini = ids.export_teamspeak(info.id).unwrap();
		assert!(ini.starts_with("[Identity]\nid=Main\n"));
		// The key is obfuscated, as the official client writes it.
		assert!(!ini.contains(KEY));

		let other = identities();
		let back = other.import("Copy", &ini).unwrap();
		assert_eq!((back.uid.as_str(), back.level, back.nickname.as_str()), (UID, Some(21), "Kai"));
	}

	/// Listing never reads keys; levels of older rows are filled in separately.
	#[test]
	fn list_needs_no_keys_and_levels_fill_in() {
		let db = Arc::new(Mutex::new(Database::open_in_memory().unwrap()));
		let secrets = Arc::new(MemorySecrets::default());
		let ids = Identities::new(db.clone(), secrets.clone());
		// As saved before the level column existed.
		let old = db.lock().unwrap().create_identity("Old", UID, 1).unwrap();
		secrets.set(&SecretKey::Identity(old.0), &format!("2792354V{KEY}")).unwrap();
		let lost = db.lock().unwrap().create_identity("Lost", "x", 2).unwrap();

		let empty = Identities::new(db.clone(), Arc::new(MemorySecrets::default()));
		assert_eq!(empty.list().unwrap().len(), 2);
		assert_eq!(ids.get(old).unwrap().level, None);

		assert_eq!(ids.fill_levels().unwrap(), 1);
		assert_eq!(ids.get(old).unwrap().level, Some(21));
		assert_eq!(ids.get(lost).unwrap().level, None);
		assert_eq!(ids.fill_levels().unwrap(), 0);
	}

	#[test]
	fn duplicates_are_refused() {
		let ids = identities();
		ids.import("Main", &format!("2792354V{KEY}")).unwrap();
		match ids.import("Again", KEY) {
			Err(IdentityError::Duplicate(name)) => assert_eq!(name, "Main"),
			other => panic!("{other:?}"),
		}
	}

	#[test]
	fn rename_delete_and_missing_key() {
		let ids = identities();
		let a = ids.import("A", &format!("2792354V{KEY}")).unwrap();
		ids.rename(a.id, "Renamed").unwrap();
		assert_eq!(ids.find_by_name("Renamed").unwrap().unwrap().id, a.id);
		ids.delete(a.id).unwrap();
		assert!(ids.list().unwrap().is_empty());
		assert!(matches!(ids.export(a.id), Err(IdentityError::MissingKey(_))));
		assert!(matches!(ids.rename(a.id, "x"), Err(IdentityError::NotFound(_))));
	}

	#[test]
	fn create_and_raise_level() {
		let ids = identities();
		let info = ids.create("New").unwrap();
		assert!(info.level.unwrap() >= DEFAULT_LEVEL);
		let level = ids.raise_level(info.id, DEFAULT_LEVEL + 2).unwrap();
		assert!(level >= DEFAULT_LEVEL + 2);
		assert_eq!(ids.get(info.id).unwrap().level, Some(level));
		// Never lowers it.
		assert_eq!(ids.raise_level(info.id, 1).unwrap(), level);
	}

	#[test]
	fn connection_upgrades_only_raise() {
		let ids = identities();
		let info = ids.import("Main", &format!("100V{KEY}")).unwrap();
		let before = info.level.unwrap();
		ids.update_from_connection(info.id, &format!("2792354V{KEY}")).unwrap();
		assert_eq!(ids.get(info.id).unwrap().level, Some(21));
		ids.update_from_connection(info.id, &format!("100V{KEY}")).unwrap();
		assert_eq!(ids.get(info.id).unwrap().level, Some(21));
		assert!(before < 21);

		// Another key is never stored over this one.
		let other = tsclientlib::Identity::create();
		ids.update_from_connection(info.id, &crate::connection::export_identity(&other)).unwrap();
		assert_eq!(ids.get(info.id).unwrap().uid, UID);
	}
}
