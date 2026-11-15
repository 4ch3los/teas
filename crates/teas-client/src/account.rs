//! A myTeamSpeak account in Teas: signing in and out, and bringing over the identities and
//! bookmarks the official client keeps in it.
//!
//! Sync goes one way: the account is the source and Teas never uploads. Identities and
//! bookmarks that came from the account remember their item (`sync_uuid`); the next sync
//! updates them, adds new ones and removes bookmarks deleted in the account. Identities are
//! never deleted by a sync, since their keys may exist nowhere else: ones that left the
//! account are only unlinked. Local identities with the same key, and local bookmarks with
//! the same address, are linked instead of added twice.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use teas_store::{Bookmark, BookmarkId, Database, IdentityId, SecretKey, SecretStore};

use crate::bookmark::{BookmarkError, Bookmarks, PasswordChange};
use crate::identity::{Identities, IdentityError};
use crate::myteamspeak::{AccountInfo, CloudData, Credentials, MyTeamSpeak, MyTsError};

#[derive(Debug, thiserror::Error)]
pub enum AccountError {
	#[error(transparent)]
	MyTeamSpeak(#[from] MyTsError),
	#[error(transparent)]
	Store(#[from] teas_store::Error),
	#[error(transparent)]
	Identity(#[from] IdentityError),
	#[error(transparent)]
	Bookmark(#[from] BookmarkError),
	#[error("not signed in to myTeamSpeak")]
	NotSignedIn,
}

pub type Result<T> = std::result::Result<T, AccountError>;

/// What a sync changed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SyncReport {
	/// The account's user name, when myTeamSpeak sent it (it does when signing in).
	pub username: String,
	pub identities_added: usize,
	pub identities_updated: usize,
	/// Synced before, no longer in the account; kept in Teas.
	pub identities_unlinked: usize,
	/// Identities in the account, all told.
	pub identities_total: usize,
	pub bookmarks_added: usize,
	pub bookmarks_updated: usize,
	pub bookmarks_removed: usize,
	pub bookmarks_total: usize,
	/// Items that could not be read, or identities whose key is not valid.
	pub skipped: usize,
	/// The account's default identity, as saved in Teas.
	pub default_identity: Option<IdentityId>,
}

impl SyncReport {
	/// One line for the UI, like "3 identities and 12 bookmarks, 2 new".
	pub fn summary(&self) -> String {
		let plural =
			|n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
		let mut out = format!(
			"{} and {}",
			plural(self.identities_total, "identity", "identities"),
			plural(self.bookmarks_total, "bookmark", "bookmarks")
		);
		let mut changes = Vec::new();
		let new = self.identities_added + self.bookmarks_added;
		let changed = self.identities_updated + self.bookmarks_updated;
		if new > 0 {
			changes.push(format!("{new} new"));
		}
		if changed > 0 {
			changes.push(format!("{changed} changed"));
		}
		if self.bookmarks_removed > 0 {
			changes.push(format!("{} removed", self.bookmarks_removed));
		}
		if self.skipped > 0 {
			changes.push(format!("{} unreadable", self.skipped));
		}
		if !changes.is_empty() {
			out += &format!(" ({})", changes.join(", "));
		}
		out
	}
}

/// Sign in, sync and sign out. Cheap to clone. The keychain may wait for the user and the
/// network for the server: keep all of this off the UI thread.
#[derive(Clone)]
pub struct Account {
	db: Arc<Mutex<Database>>,
	secrets: Arc<dyn SecretStore>,
	identities: Identities,
	bookmarks: Bookmarks,
	api: MyTeamSpeak,
}

impl Account {
	/// `db` and `secrets` must be the ones `identities` and `bookmarks` use.
	pub fn new(
		db: Arc<Mutex<Database>>,
		secrets: Arc<dyn SecretStore>,
		identities: Identities,
		bookmarks: Bookmarks,
	) -> Self {
		Self { db, secrets, identities, bookmarks, api: MyTeamSpeak::new() }
	}

	/// Talk to another server (tests).
	pub fn with_api(mut self, api: MyTeamSpeak) -> Self {
		self.api = api;
		self
	}

	/// The e-mail address signed in with, from the keychain.
	pub fn signed_in_email(&self) -> Result<Option<String>> {
		Ok(self.credentials()?.map(|c| c.email))
	}

	/// Sign in and keep what is needed to sync later (never the password).
	pub async fn sign_in(&self, email: &str, password: &str) -> Result<AccountInfo> {
		let (creds, info) = self.api.sign_in(email, password).await?;
		self.secrets.set(&SecretKey::MyTeamSpeak, &creds.to_secret())?;
		Ok(info)
	}

	/// Bring the account's identities and bookmarks over.
	pub async fn sync(&self) -> Result<SyncReport> {
		let mut creds = self.credentials()?.ok_or(AccountError::NotSignedIn)?;
		let before = creds.clone();
		let (data, info) = self.api.fetch(&mut creds).await?;
		if creds != before {
			self.secrets.set(&SecretKey::MyTeamSpeak, &creds.to_secret())?;
		}
		let mut report = self.apply(&data)?;
		report.username = info.username;
		Ok(report)
	}

	/// Forget the account. Synced identities and bookmarks stay, as local ones.
	pub fn sign_out(&self) -> Result<()> {
		self.secrets.delete(&SecretKey::MyTeamSpeak)?;
		self.db.lock().unwrap().clear_sync_links()?;
		Ok(())
	}

	/// [`Account::sign_in`] for threads without a Tokio runtime.
	pub fn sign_in_blocking(&self, email: &str, password: &str) -> Result<AccountInfo> {
		block_on(self.sign_in(email, password))
	}

	/// [`Account::sync`] for threads without a Tokio runtime.
	pub fn sync_blocking(&self) -> Result<SyncReport> {
		block_on(self.sync())
	}

	fn credentials(&self) -> Result<Option<Credentials>> {
		Ok(self.secrets.get(&SecretKey::MyTeamSpeak)?.and_then(|s| Credentials::from_secret(&s)))
	}

	/// Apply what the account holds to the saved identities and bookmarks.
	pub fn apply(&self, data: &CloudData) -> Result<SyncReport> {
		let mut report = SyncReport { skipped: data.unreadable, ..Default::default() };

		// ---- Identities ---------------------------------------------------------------
		let local = self.identities.list()?;
		let mut by_item: HashMap<&str, IdentityId> = HashMap::new();
		let mut by_name: HashMap<&str, IdentityId> = HashMap::new();
		let mut kept: HashSet<IdentityId> = HashSet::new();
		for cloud in &data.identities {
			let Ok(uid) = Identities::uid_of_key(&cloud.key) else {
				report.skipped += 1;
				continue;
			};
			let existing = local
				.iter()
				.find(|l| l.sync_uuid.as_deref() == Some(cloud.uuid.as_str()))
				.or_else(|| local.iter().find(|l| l.uid == uid && !kept.contains(&l.id)));
			let id = match existing {
				Some(l) => {
					let mut changed = false;
					if l.sync_uuid.as_deref() != Some(cloud.uuid.as_str()) {
						self.db.lock().unwrap().set_identity_sync_uuid(l.id, Some(&cloud.uuid))?;
						changed = true;
					}
					let name = cloud.name.trim();
					if !name.is_empty() && l.name != name {
						self.identities.rename(l.id, name)?;
						changed = true;
					}
					if l.nickname != cloud.nickname.trim() {
						self.identities.set_nickname(l.id, &cloud.nickname)?;
						changed = true;
					}
					report.identities_updated += usize::from(changed);
					l.id
				}
				None => {
					let added = self.identities.add_synced(
						&cloud.name,
						&cloud.nickname,
						&cloud.key,
						&cloud.uuid,
					)?;
					report.identities_added += 1;
					added.id
				}
			};
			report.identities_total += 1;
			kept.insert(id);
			by_item.insert(&cloud.uuid, id);
			by_name.entry(cloud.name.trim()).or_insert(id);
			if cloud.default {
				report.default_identity = Some(id);
			}
		}
		for l in local.iter().filter(|l| l.sync_uuid.is_some() && !kept.contains(&l.id)) {
			self.db.lock().unwrap().set_identity_sync_uuid(l.id, None)?;
			report.identities_unlinked += 1;
		}

		// ---- Bookmarks ----------------------------------------------------------------
		let local = self.bookmarks.list()?;
		let mut order: Vec<BookmarkId> = Vec::new();
		for cloud in &data.bookmarks {
			let identity = match cloud.identity.trim() {
				"" => None,
				r => by_item.get(r).or_else(|| by_name.get(r)).copied(),
			};
			let existing = local
				.iter()
				.find(|b| b.sync_uuid.as_deref() == Some(cloud.uuid.as_str()))
				.or_else(|| {
					local.iter().find(|b| {
						b.sync_uuid.is_none()
							&& !b.id.is_some_and(|id| order.contains(&id))
							&& same_address(&b.address, &cloud.address)
					})
				});
			let wanted = Bookmark {
				id: existing.and_then(|b| b.id),
				name: if cloud.name.is_empty() {
					cloud.address.clone()
				} else {
					cloud.name.clone()
				},
				address: cloud.address.clone(),
				nickname: cloud.nickname.trim().to_string(),
				identity,
				default_channel: cloud.default_channel.clone(),
				folder: cloud.folder.clone(),
				sync_uuid: Some(cloud.uuid.clone()),
			};
			let password =
				(!cloud.server_password.is_empty()).then_some(cloud.server_password.as_str());
			let id = match existing.and_then(|b| b.id.map(|id| (b, id))) {
				Some((old, id)) => {
					let saved = self.bookmarks.saved_password(id)?;
					// A local bookmark being linked keeps its password unless the account
					// has one; a synced one follows the account.
					let change = match (password, saved.as_deref(), old.sync_uuid.is_some()) {
						(Some(p), s, _) if s != Some(p) => PasswordChange::Set(p),
						(None, Some(_), true) => PasswordChange::Clear,
						_ => PasswordChange::Keep,
					};
					if *old != wanted || change != PasswordChange::Keep {
						self.bookmarks.save(&wanted, change)?;
						report.bookmarks_updated += 1;
					}
					id
				}
				None => {
					let change = password.map_or(PasswordChange::Keep, PasswordChange::Set);
					report.bookmarks_added += 1;
					self.bookmarks.save(&wanted, change)?
				}
			};
			report.bookmarks_total += 1;
			order.push(id);
		}
		for b in local.iter().filter(|b| b.sync_uuid.is_some()) {
			if let Some(id) = b.id.filter(|id| !order.contains(id)) {
				self.bookmarks.delete(id)?;
				report.bookmarks_removed += 1;
			}
		}
		// The account's bookmarks first, in its order; local ones after them.
		self.db.lock().unwrap().order_bookmarks(&order)?;
		Ok(report)
	}
}

/// Whether two addresses name the same server: case aside, and with or without the default
/// port.
fn same_address(a: &str, b: &str) -> bool {
	let norm = |s: &str| {
		let s = s.trim().to_lowercase();
		s.strip_suffix(":9987").map(str::to_string).unwrap_or(s)
	};
	norm(a) == norm(b)
}

fn block_on<F: std::future::Future>(f: F) -> F::Output {
	tokio::runtime::Builder::new_current_thread()
		.enable_all()
		.build()
		.expect("a Tokio runtime")
		.block_on(f)
}

#[cfg(test)]
mod tests {
	use teas_store::MemorySecrets;

	use super::*;
	use crate::myteamspeak::{CloudBookmark, CloudIdentity};

	/// From tsproto's tests: a known key with counter 2792354, level 21.
	const KEY: &str = "2792354VMG8DAgeAAgEgAiEA6rtKxDn/o/Bo50rNtAE5Ph3h2RKLHQ0gbFkvm2yA79kCIQCrfzAZts/\
		vHP+3MOetKLjNnpZXt4c6U3UB4gWLKR4H9AIgYTyJofmztcTBjq3KZcDdxu+G4RPVwE5vg8VaN2jbQao=";

	fn setup() -> (Account, Identities, Bookmarks) {
		let db = Arc::new(Mutex::new(Database::open_in_memory().unwrap()));
		let secrets: Arc<dyn SecretStore> = Arc::new(MemorySecrets::default());
		let ids = Identities::new(db.clone(), secrets.clone());
		let bms = Bookmarks::new(db.clone(), secrets.clone(), ids.clone());
		(Account::new(db, secrets, ids.clone(), bms.clone()), ids, bms)
	}

	fn cloud_identity(uuid: &str, name: &str, key: &str, default: bool) -> CloudIdentity {
		CloudIdentity {
			uuid: uuid.into(),
			name: name.into(),
			nickname: format!("{name} nick"),
			key: key.into(),
			default,
		}
	}

	fn cloud_bookmark(uuid: &str, name: &str, address: &str) -> CloudBookmark {
		CloudBookmark {
			uuid: uuid.into(),
			name: name.into(),
			address: address.into(),
			nickname: "Kai".into(),
			identity: String::new(),
			server_password: String::new(),
			default_channel: String::new(),
			folder: String::new(),
		}
	}

	#[test]
	fn first_sync_adds_and_links() {
		let (account, ids, bms) = setup();
		// Already here: the same key under another name, and a bookmark to the same server.
		let local = ids.import("Mine", KEY).unwrap();
		bms.save(
			&Bookmark {
				id: None,
				name: "Local only".into(),
				address: "local.example".into(),
				nickname: String::new(),
				identity: None,
				default_channel: String::new(),
				folder: String::new(),
				sync_uuid: None,
			},
			PasswordChange::Set("localpw"),
		)
		.unwrap();
		bms.save(
			&Bookmark {
				id: None,
				name: "My home".into(),
				address: "HOME.example".into(),
				nickname: String::new(),
				identity: None,
				default_channel: String::new(),
				folder: String::new(),
				sync_uuid: None,
			},
			PasswordChange::Set("keep me"),
		)
		.unwrap();

		let (fresh_key, _) = crate::create_identity();
		let mut home = cloud_bookmark("b1", "Home", "home.example");
		home.identity = "i2".into();
		home.folder = "Friends".into();
		let mut games = cloud_bookmark("b2", "", "games.example:10000");
		games.server_password = "secret".into();
		games.identity = "Main".into();
		let data = CloudData {
			identities: vec![
				cloud_identity("i1", "Main", KEY, false),
				cloud_identity("i2", "Second", &fresh_key, true),
				cloud_identity("i3", "Broken", "not a key", false),
			],
			bookmarks: vec![home, games],
			unreadable: 1,
		};
		let report = account.apply(&data).unwrap();
		assert_eq!(
			(report.identities_added, report.identities_updated, report.identities_total),
			(1, 1, 2)
		);
		assert_eq!((report.bookmarks_added, report.bookmarks_updated), (1, 1));
		assert_eq!(report.skipped, 2);
		assert_eq!(
			report.summary(),
			"2 identities and 2 bookmarks (2 new, 2 changed, 2 unreadable)"
		);

		let list = ids.list().unwrap();
		assert_eq!(list.len(), 2);
		// The local identity with the same key is linked and takes the account's name.
		assert_eq!(list[0].id, local.id);
		assert_eq!((list[0].name.as_str(), list[0].sync_uuid.as_deref()), ("Main", Some("i1")));
		assert_eq!(list[0].nickname, "Main nick");
		assert_eq!((list[1].name.as_str(), list[1].sync_uuid.as_deref()), ("Second", Some("i2")));
		assert_eq!(report.default_identity, Some(list[1].id));

		let marks = bms.list().unwrap();
		let shown: Vec<_> = marks
			.iter()
			.map(|b| {
				(b.name.as_str(), b.address.as_str(), b.folder.as_str(), b.sync_uuid.as_deref())
			})
			.collect();
		assert_eq!(
			shown,
			[
				("Home", "home.example", "Friends", Some("b1")),
				("games.example:10000", "games.example:10000", "", Some("b2")),
				("Local only", "local.example", "", None),
			]
		);
		// Identities by item uuid and by name.
		assert_eq!(marks[0].identity, Some(list[1].id));
		assert_eq!(marks[1].identity, Some(list[0].id));
		// The linked bookmark kept its local password; the new one got the account's.
		assert_eq!(bms.saved_password(marks[0].id.unwrap()).unwrap().as_deref(), Some("keep me"));
		assert_eq!(bms.saved_password(marks[1].id.unwrap()).unwrap().as_deref(), Some("secret"));
	}

	#[test]
	fn later_syncs_update_remove_and_unlink() {
		let (account, ids, bms) = setup();
		let mut games = cloud_bookmark("b2", "Games", "games.example");
		games.server_password = "secret".into();
		let data = CloudData {
			identities: vec![cloud_identity("i1", "Main", KEY, true)],
			bookmarks: vec![cloud_bookmark("b1", "Home", "home.example"), games.clone()],
			unreadable: 0,
		};
		account.apply(&data).unwrap();
		// Nothing changed: nothing is written.
		let again = account.apply(&data).unwrap();
		assert_eq!(
			(
				again.identities_added,
				again.identities_updated,
				again.bookmarks_added,
				again.bookmarks_updated
			),
			(0, 0, 0, 0)
		);

		// Renamed in the account, one bookmark gone, the password removed, the identity gone.
		games.name = "Gaming".into();
		games.server_password = String::new();
		let data = CloudData { identities: vec![], bookmarks: vec![games], unreadable: 0 };
		let report = account.apply(&data).unwrap();
		assert_eq!((report.bookmarks_updated, report.bookmarks_removed), (1, 1));
		assert_eq!(report.identities_unlinked, 1);
		let marks = bms.list().unwrap();
		assert_eq!(marks.len(), 1);
		assert_eq!(marks[0].name, "Gaming");
		assert_eq!(bms.saved_password(marks[0].id.unwrap()).unwrap(), None);
		// The identity stays, unlinked.
		let list = ids.list().unwrap();
		assert_eq!((list.len(), list[0].sync_uuid.as_deref()), (1, None));
	}

	#[test]
	fn signing_out_keeps_everything_unlinked() {
		let (account, ids, bms) = setup();
		account
			.apply(&CloudData {
				identities: vec![cloud_identity("i1", "Main", KEY, true)],
				bookmarks: vec![cloud_bookmark("b1", "Home", "home.example")],
				unreadable: 0,
			})
			.unwrap();
		account
			.secrets
			.set(&SecretKey::MyTeamSpeak, &Credentials::derive("a@b.c", "pw").to_secret())
			.unwrap();
		assert_eq!(account.signed_in_email().unwrap().as_deref(), Some("a@b.c"));
		account.sign_out().unwrap();
		assert_eq!(account.signed_in_email().unwrap(), None);
		assert_eq!(ids.list().unwrap()[0].sync_uuid, None);
		assert_eq!(bms.list().unwrap()[0].sync_uuid, None);
		assert!(matches!(account.sync_blocking(), Err(AccountError::NotSignedIn)));
	}

	#[test]
	fn end_to_end_against_a_fake_account() {
		use crate::myteamspeak::tests::{bookmark_item, fake_account, folder_item, identity_item};
		let rt = tokio::runtime::Runtime::new().unwrap();
		let (api, _) = rt.block_on(fake_account(
			"kai@example.org",
			"pw",
			vec![
				(1, identity_item("i1", "Main", KEY, true)),
				(6, folder_item("f1", "Friends")),
				(0, bookmark_item("b1", "Home", "home.example", "f1", "i1")),
			],
		));
		let (account, ids, bms) = setup();
		let account = account.with_api(api);
		// From a plain thread, as the UI does.
		std::thread::spawn(move || {
			let info = account.sign_in_blocking("kai@example.org", "pw").unwrap();
			assert_eq!(info.username, "kai");
			let report = account.sync_blocking().unwrap();
			assert_eq!(report.summary(), "1 identity and 1 bookmark (2 new)");
		})
		.join()
		.unwrap();
		let marks = bms.list().unwrap();
		assert_eq!(
			(marks[0].folder.as_str(), marks[0].default_channel.as_str()),
			("Friends", "Lobby/Sub")
		);
		assert_eq!(marks[0].identity, Some(ids.list().unwrap()[0].id));
	}
}
