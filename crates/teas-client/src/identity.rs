//! Identities: the key pairs a client is known by on servers (plan, section 5, "Connecting").
//!
//! The name and public uid live in the database, the private key in the keychain under
//! [`SecretKey::Identity`]. Keys are kept in TeamSpeak's `<counter>V<key>` format, where
//! the counter is the proof of work behind the security level.

use std::sync::{Arc, Mutex};

use teas_store::{Database, IdentityId, SecretKey, SecretStore};

/// The level `tsclientlib` gives new identities, and what most servers ask for.
pub const DEFAULT_LEVEL: u8 = 8;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IdentityInfo {
	pub id: IdentityId,
	pub name: String,
	/// Public unique id, as servers show it.
	pub uid: String,
	/// Hash cash security level; servers can require a minimum.
	pub level: u8,
	pub created_at: i64,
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

	/// All identities, oldest first. Ones whose key is missing are listed with level 0.
	pub fn list(&self) -> Result<Vec<IdentityInfo>> {
		let records = self.db.lock().unwrap().identities()?;
		records
			.into_iter()
			.map(|r| {
				let level = match self.secrets.get(&SecretKey::Identity(r.id.0))? {
					Some(key) => tsclientlib::Identity::new_from_str(&key).map_or(0, |i| i.level()),
					None => 0,
				};
				Ok(IdentityInfo {
					id: r.id,
					name: r.name,
					uid: r.uid,
					level,
					created_at: r.created_at,
				})
			})
			.collect()
	}

	pub fn get(&self, id: IdentityId) -> Result<IdentityInfo> {
		self.list()?.into_iter().find(|i| i.id == id).ok_or(IdentityError::NotFound(id))
	}

	pub fn find_by_name(&self, name: &str) -> Result<Option<IdentityInfo>> {
		Ok(self.list()?.into_iter().find(|i| i.name == name))
	}

	/// Create a new identity at [`DEFAULT_LEVEL`].
	pub fn create(&self, name: &str) -> Result<IdentityInfo> {
		self.save(name, tsclientlib::Identity::create())
	}

	/// Import an identity from TeamSpeak's `<counter>V<key>` format (also with the
	/// obfuscated key of the official client's settings and export files), from a bare key,
	/// or from an exported `.ini` file containing an `identity="…"` line.
	pub fn import(&self, name: &str, text: &str) -> Result<IdentityInfo> {
		let value = text
			.lines()
			.find_map(|l| l.trim().strip_prefix("identity="))
			.unwrap_or(text)
			.trim()
			.trim_matches('"');
		let identity = tsclientlib::Identity::new_from_str(value)
			.map_err(|e| IdentityError::Invalid(e.to_string()))?;
		self.save(name, identity)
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
		let new = tsclientlib::Identity::new_from_str(export)
			.map_err(|e| IdentityError::Invalid(e.to_string()))?;
		let old = self.load(id)?;
		if uid_of(&new) == uid_of(&old) && new.level() > old.level() {
			self.store_key(id, &new)?;
		}
		Ok(())
	}

	fn save(&self, name: &str, identity: tsclientlib::Identity) -> Result<IdentityInfo> {
		let uid = uid_of(&identity);
		if let Some(existing) = self.list()?.into_iter().find(|i| i.uid == uid) {
			return Err(IdentityError::Duplicate(existing.name));
		}
		let id =
			self.db.lock().unwrap().create_identity(name, &uid, crate::connection::now_ms())?;
		if let Err(e) = self.store_key(id, &identity) {
			let _ = self.db.lock().unwrap().delete_identity(id);
			return Err(e);
		}
		self.get(id)
	}

	fn load(&self, id: IdentityId) -> Result<tsclientlib::Identity> {
		let key = self.export(id)?;
		tsclientlib::Identity::new_from_str(&key).map_err(|e| IdentityError::Invalid(e.to_string()))
	}

	fn store_key(&self, id: IdentityId, identity: &tsclientlib::Identity) -> Result<()> {
		let export = crate::connection::export_identity(identity);
		self.secrets.set(&SecretKey::Identity(id.0), &export)?;
		Ok(())
	}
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
		assert_eq!(info.level, 21);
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
		assert_eq!(ids.import("Main", &ini).unwrap().level, 21);
		assert!(matches!(ids.import("Bad", "hello"), Err(IdentityError::Invalid(_))));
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
		assert!(info.level >= DEFAULT_LEVEL);
		let level = ids.raise_level(info.id, DEFAULT_LEVEL + 2).unwrap();
		assert!(level >= DEFAULT_LEVEL + 2);
		assert_eq!(ids.get(info.id).unwrap().level, level);
		// Never lowers it.
		assert_eq!(ids.raise_level(info.id, 1).unwrap(), level);
	}

	#[test]
	fn connection_upgrades_only_raise() {
		let ids = identities();
		let info = ids.import("Main", &format!("100V{KEY}")).unwrap();
		let before = info.level;
		ids.update_from_connection(info.id, &format!("2792354V{KEY}")).unwrap();
		assert_eq!(ids.get(info.id).unwrap().level, 21);
		ids.update_from_connection(info.id, &format!("100V{KEY}")).unwrap();
		assert_eq!(ids.get(info.id).unwrap().level, 21);
		assert!(before < 21);

		// Another key is never stored over this one.
		let other = tsclientlib::Identity::create();
		ids.update_from_connection(info.id, &crate::connection::export_identity(&other)).unwrap();
		assert_eq!(ids.get(info.id).unwrap().uid, UID);
	}
}
