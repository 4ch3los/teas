//! Bookmarks and recent servers (plan, section 5, "Connecting").
//!
//! Bookmarks live in the database; their server passwords in the keychain under
//! [`SecretKey::ServerPassword`]. Recent servers are recorded by connections themselves.

use std::sync::{Arc, Mutex};

use teas_store::{Bookmark, BookmarkId, Database, SecretKey, SecretStore};

use crate::action::ConnectParams;
use crate::identity::{Identities, IdentityError};

#[derive(Debug, thiserror::Error)]
pub enum BookmarkError {
	#[error(transparent)]
	Store(#[from] teas_store::Error),
	#[error(transparent)]
	Identity(#[from] IdentityError),
	#[error("bookmark {0:?} does not exist")]
	NotFound(BookmarkId),
}

/// What to do with a bookmark's saved server password when saving it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PasswordChange<'a> {
	Keep,
	Set(&'a str),
	Clear,
}

#[derive(Clone)]
pub struct Bookmarks {
	db: Arc<Mutex<Database>>,
	secrets: Arc<dyn SecretStore>,
	identities: Identities,
}

impl Bookmarks {
	/// `db` and `secrets` must be the ones `identities` uses.
	pub fn new(
		db: Arc<Mutex<Database>>,
		secrets: Arc<dyn SecretStore>,
		identities: Identities,
	) -> Self {
		Self { db, secrets, identities }
	}

	/// All bookmarks in their saved order.
	pub fn list(&self) -> Result<Vec<Bookmark>, BookmarkError> {
		Ok(self.db.lock().unwrap().bookmarks()?)
	}

	pub fn find_by_name(&self, name: &str) -> Result<Option<Bookmark>, BookmarkError> {
		Ok(self.list()?.into_iter().find(|b| b.name == name))
	}

	/// Add (`id: None`) or update a bookmark. Returns its id.
	pub fn save(
		&self,
		bookmark: &Bookmark,
		password: PasswordChange<'_>,
	) -> Result<BookmarkId, BookmarkError> {
		if let Some(id) = bookmark.id {
			self.get(id)?;
		}
		let id = self.db.lock().unwrap().save_bookmark(bookmark)?;
		let key = SecretKey::ServerPassword(id.0);
		match password {
			PasswordChange::Keep => {}
			PasswordChange::Set(pw) => self.secrets.set(&key, pw)?,
			PasswordChange::Clear => self.secrets.delete(&key)?,
		}
		Ok(id)
	}

	pub fn has_password(&self, id: BookmarkId) -> Result<bool, BookmarkError> {
		Ok(self.secrets.get(&SecretKey::ServerPassword(id.0))?.is_some())
	}

	/// The saved server password. Reads the keychain.
	pub fn saved_password(&self, id: BookmarkId) -> Result<Option<String>, BookmarkError> {
		Ok(self.secrets.get(&SecretKey::ServerPassword(id.0))?)
	}

	/// Delete a bookmark and its saved password.
	pub fn delete(&self, id: BookmarkId) -> Result<(), BookmarkError> {
		self.get(id)?;
		self.db.lock().unwrap().delete_bookmark(id)?;
		self.secrets.delete(&SecretKey::ServerPassword(id.0))?;
		Ok(())
	}

	/// Everything needed to connect to a bookmark: its identity's key and saved password.
	/// Without an identity the connection creates one (see `Notification::IdentityCreated`).
	pub fn connect_params(&self, bookmark: &Bookmark) -> Result<ConnectParams, BookmarkError> {
		let identity = bookmark.identity.map(|id| self.identities.export(id)).transpose()?;
		let server_password = match bookmark.id {
			Some(id) => self.secrets.get(&SecretKey::ServerPassword(id.0))?,
			None => None,
		};
		Ok(ConnectParams {
			address: bookmark.address.clone(),
			nickname: bookmark.nickname.clone(),
			identity,
			server_password,
			default_channel: (!bookmark.default_channel.is_empty())
				.then(|| bookmark.default_channel.clone()),
			..Default::default()
		})
	}

	/// Addresses connected to most recently, newest first.
	pub fn recent(&self, limit: usize) -> Result<Vec<String>, BookmarkError> {
		Ok(self.db.lock().unwrap().recent_servers(limit)?)
	}

	fn get(&self, id: BookmarkId) -> Result<Bookmark, BookmarkError> {
		self.list()?.into_iter().find(|b| b.id == Some(id)).ok_or(BookmarkError::NotFound(id))
	}
}

#[cfg(test)]
mod tests {
	use teas_store::MemorySecrets;

	use super::*;

	fn setup() -> (Bookmarks, Identities) {
		let db = Arc::new(Mutex::new(Database::open_in_memory().unwrap()));
		let secrets: Arc<dyn SecretStore> = Arc::new(MemorySecrets::default());
		let ids = Identities::new(db.clone(), secrets.clone());
		(Bookmarks::new(db, secrets, ids.clone()), ids)
	}

	fn bookmark(name: &str) -> Bookmark {
		Bookmark {
			id: None,
			name: name.into(),
			address: "ts.example.com:9987".into(),
			nickname: "me".into(),
			identity: None,
			default_channel: String::new(),
			folder: String::new(),
			sync_uuid: None,
		}
	}

	#[test]
	fn connect_params_carry_identity_password_and_channel() {
		let (bm, ids) = setup();
		let ident = ids.create("Main").unwrap();
		let mut b = bookmark("Friends");
		b.identity = Some(ident.id);
		b.default_channel = "Lobby/Games".into();
		let id = bm.save(&b, PasswordChange::Set("secret")).unwrap();

		let b = bm.find_by_name("Friends").unwrap().unwrap();
		assert_eq!(b.id, Some(id));
		let p = bm.connect_params(&b).unwrap();
		assert_eq!(p.address, "ts.example.com:9987");
		assert_eq!(p.nickname, "me");
		assert_eq!(p.identity, Some(ids.export(ident.id).unwrap()));
		assert_eq!(p.server_password.as_deref(), Some("secret"));
		assert_eq!(p.default_channel.as_deref(), Some("Lobby/Games"));
	}

	#[test]
	fn password_keep_clear_and_delete() {
		let (bm, _) = setup();
		let id = bm.save(&bookmark("A"), PasswordChange::Set("pw")).unwrap();
		let mut b = bm.find_by_name("A").unwrap().unwrap();
		b.nickname = "renamed".into();
		bm.save(&b, PasswordChange::Keep).unwrap();
		assert!(bm.has_password(id).unwrap());
		bm.save(&b, PasswordChange::Clear).unwrap();
		assert!(!bm.has_password(id).unwrap());

		bm.save(&b, PasswordChange::Set("pw")).unwrap();
		bm.delete(id).unwrap();
		assert!(bm.list().unwrap().is_empty());
		assert!(!bm.has_password(id).unwrap());
		assert!(matches!(bm.delete(id), Err(BookmarkError::NotFound(_))));
	}

	#[test]
	fn empty_channel_and_no_identity() {
		let (bm, _) = setup();
		bm.save(&bookmark("A"), PasswordChange::Keep).unwrap();
		let p = bm.connect_params(&bm.find_by_name("A").unwrap().unwrap()).unwrap();
		assert_eq!((p.identity, p.server_password, p.default_channel), (None, None, None));
	}

	#[test]
	fn deleting_the_identity_clears_it() {
		let (bm, ids) = setup();
		let ident = ids.create("Main").unwrap();
		let mut b = bookmark("A");
		b.identity = Some(ident.id);
		bm.save(&b, PasswordChange::Keep).unwrap();
		ids.delete(ident.id).unwrap();
		// The database cleared the reference, so the bookmark falls back to no identity.
		let b = bm.find_by_name("A").unwrap().unwrap();
		assert_eq!(b.identity, None);
		assert!(bm.connect_params(&b).is_ok());
	}
}
