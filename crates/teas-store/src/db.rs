use std::path::Path;

use rusqlite::{Connection, OptionalExtension, params};

use crate::{Error, Result};

/// Schema version this build writes. Bump it and append to [`MIGRATIONS`] for every change.
pub const SCHEMA_VERSION: u32 = MIGRATIONS.len() as u32;

/// Migration `i` takes the schema from version `i` to `i + 1`. Never edit an entry once it
/// has shipped; append a new one instead.
const MIGRATIONS: &[&str] = &[
	// 0 -> 1: initial schema
	r#"
	CREATE TABLE identities (
		id          INTEGER PRIMARY KEY,
		name        TEXT NOT NULL,
		-- Public unique id, for display. The private key lives in the keychain.
		uid         TEXT NOT NULL DEFAULT '',
		created_at  INTEGER NOT NULL
	);

	CREATE TABLE bookmarks (
		id               INTEGER PRIMARY KEY,
		name             TEXT NOT NULL,
		address          TEXT NOT NULL,
		nickname         TEXT NOT NULL DEFAULT '',
		identity_id      INTEGER REFERENCES identities(id) ON DELETE SET NULL,
		default_channel  TEXT NOT NULL DEFAULT '',
		position         INTEGER NOT NULL DEFAULT 0
	);

	CREATE TABLE recent_servers (
		address        TEXT PRIMARY KEY,
		last_connected INTEGER NOT NULL
	);

	CREATE TABLE messages (
		id          INTEGER PRIMARY KEY,
		server_uid  TEXT NOT NULL,
		-- 0 = server, 1 = channel, 2 = private
		kind        INTEGER NOT NULL,
		-- Channel id for channel chats, other client's uid for private chats, '' for server.
		target      TEXT NOT NULL,
		sender_uid  TEXT NOT NULL,
		sender_name TEXT NOT NULL,
		body        TEXT NOT NULL,
		sent_at     INTEGER NOT NULL
	);
	CREATE INDEX messages_by_chat ON messages(server_uid, kind, target, sent_at);

	CREATE VIRTUAL TABLE messages_fts USING fts5(
		body, sender_name, content='messages', content_rowid='id'
	);
	CREATE TRIGGER messages_ai AFTER INSERT ON messages BEGIN
		INSERT INTO messages_fts(rowid, body, sender_name)
		VALUES (new.id, new.body, new.sender_name);
	END;
	CREATE TRIGGER messages_ad AFTER DELETE ON messages BEGIN
		INSERT INTO messages_fts(messages_fts, rowid, body, sender_name)
		VALUES ('delete', old.id, old.body, old.sender_name);
	END;

	CREATE TABLE user_volume (
		client_uid TEXT PRIMARY KEY,
		volume     REAL NOT NULL,
		muted      INTEGER NOT NULL DEFAULT 0
	);
	"#,
	// 1 -> 2: the nickname an identity suggests, as in the official client's identities
	r#"
	ALTER TABLE identities ADD COLUMN nickname TEXT NOT NULL DEFAULT '';
	"#,
	// 2 -> 3: the security level, so listing identities needs no keychain access
	r#"
	ALTER TABLE identities ADD COLUMN level INTEGER;
	"#,
	// 3 -> 4: myTeamSpeak sync. `sync_uuid` is the item uuid of an identity or bookmark that
	// came from the account (NULL for local ones); `folder` the bookmark folder it is in.
	r#"
	ALTER TABLE identities ADD COLUMN sync_uuid TEXT;
	ALTER TABLE bookmarks ADD COLUMN sync_uuid TEXT;
	ALTER TABLE bookmarks ADD COLUMN folder TEXT NOT NULL DEFAULT '';
	"#,
	// 4 -> 5: server chat events (joins, leaves, channel switches). They are listed with the
	// messages of their chat but left out of search.
	r#"
	ALTER TABLE messages ADD COLUMN event INTEGER NOT NULL DEFAULT 0;
	"#,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct BookmarkId(pub i64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct IdentityId(pub i64);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bookmark {
	pub id: Option<BookmarkId>,
	pub name: String,
	pub address: String,
	pub nickname: String,
	pub identity: Option<IdentityId>,
	pub default_channel: String,
	/// Folder on the start screen, like `Friends` or `Games / Clan`; empty for none.
	pub folder: String,
	/// Item uuid in the myTeamSpeak account this bookmark mirrors; `None` for local ones.
	pub sync_uuid: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IdentityRecord {
	pub id: IdentityId,
	pub name: String,
	pub uid: String,
	/// Nickname to use with this identity when a bookmark does not set one; may be empty.
	pub nickname: String,
	/// Hash cash security level as last stored; `None` until known (older rows).
	pub level: Option<u8>,
	pub created_at: i64,
	/// Item uuid in the myTeamSpeak account this identity came from; `None` for local ones.
	pub sync_uuid: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChatKind {
	Server = 0,
	Channel = 1,
	Private = 2,
}

impl ChatKind {
	fn from_i64(v: i64) -> Self {
		match v {
			1 => ChatKind::Channel,
			2 => ChatKind::Private,
			_ => ChatKind::Server,
		}
	}
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewMessage<'a> {
	pub server_uid: &'a str,
	pub kind: ChatKind,
	pub target: &'a str,
	pub sender_uid: &'a str,
	pub sender_name: &'a str,
	pub body: &'a str,
	/// Unix time in milliseconds.
	pub sent_at: i64,
	/// Something that happened rather than something someone wrote; `body` describes it.
	pub event: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MessageRecord {
	pub id: i64,
	pub server_uid: String,
	pub kind: ChatKind,
	pub target: String,
	pub sender_uid: String,
	pub sender_name: String,
	pub body: String,
	pub sent_at: i64,
	pub event: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchHit {
	pub message: MessageRecord,
	/// Body with matches wrapped in `[` `]`.
	pub snippet: String,
}

/// The SQLite database.
pub struct Database {
	conn: Connection,
}

impl Database {
	pub fn open(path: &Path) -> Result<Self> {
		if let Some(parent) = path.parent() {
			std::fs::create_dir_all(parent)?;
		}
		Self::init(Connection::open(path)?)
	}

	pub fn open_in_memory() -> Result<Self> {
		Self::init(Connection::open_in_memory()?)
	}

	fn init(conn: Connection) -> Result<Self> {
		conn.pragma_update(None, "foreign_keys", true)?;
		conn.pragma_update(None, "journal_mode", "WAL")?;
		let mut db = Self { conn };
		db.migrate()?;
		Ok(db)
	}

	pub fn schema_version(&self) -> Result<u32> {
		Ok(self.conn.pragma_query_value(None, "user_version", |r| r.get(0))?)
	}

	fn migrate(&mut self) -> Result<()> {
		let current = self.schema_version()?;
		if current > SCHEMA_VERSION {
			return Err(Error::SchemaTooNew { found: current, supported: SCHEMA_VERSION });
		}
		for (i, sql) in MIGRATIONS.iter().enumerate().skip(current as usize) {
			let tx = self.conn.transaction()?;
			tx.execute_batch(sql)?;
			tx.pragma_update(None, "user_version", (i + 1) as u32)?;
			tx.commit()?;
			tracing::info!(version = i + 1, "applied database migration");
		}
		Ok(())
	}

	// ---- Bookmarks ---------------------------------------------------------------

	pub fn save_bookmark(&self, b: &Bookmark) -> Result<BookmarkId> {
		match b.id {
			Some(id) => {
				self.conn.execute(
					"UPDATE bookmarks SET name=?1, address=?2, nickname=?3, identity_id=?4,
					 default_channel=?5, folder=?6, sync_uuid=?7 WHERE id=?8",
					params![
						b.name,
						b.address,
						b.nickname,
						b.identity.map(|i| i.0),
						b.default_channel,
						b.folder,
						b.sync_uuid,
						id.0
					],
				)?;
				Ok(id)
			}
			None => {
				self.conn.execute(
					"INSERT INTO bookmarks (name, address, nickname, identity_id, default_channel,
					 folder, sync_uuid, position) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7,
					 (SELECT COALESCE(MAX(position), -1) + 1 FROM bookmarks))",
					params![
						b.name,
						b.address,
						b.nickname,
						b.identity.map(|i| i.0),
						b.default_channel,
						b.folder,
						b.sync_uuid
					],
				)?;
				Ok(BookmarkId(self.conn.last_insert_rowid()))
			}
		}
	}

	pub fn bookmarks(&self) -> Result<Vec<Bookmark>> {
		let mut stmt = self.conn.prepare(
			"SELECT id, name, address, nickname, identity_id, default_channel, folder, sync_uuid
			 FROM bookmarks ORDER BY position, id",
		)?;
		let rows = stmt.query_map([], |r| {
			Ok(Bookmark {
				id: Some(BookmarkId(r.get(0)?)),
				name: r.get(1)?,
				address: r.get(2)?,
				nickname: r.get(3)?,
				identity: r.get::<_, Option<i64>>(4)?.map(IdentityId),
				default_channel: r.get(5)?,
				folder: r.get(6)?,
				sync_uuid: r.get(7)?,
			})
		})?;
		Ok(rows.collect::<Result<_, _>>()?)
	}

	/// Put the bookmarks in this order; ones not listed keep their place after them.
	pub fn order_bookmarks(&self, ids: &[BookmarkId]) -> Result<()> {
		let tx = self.conn.unchecked_transaction()?;
		let offset = ids.len() as i64;
		tx.execute("UPDATE bookmarks SET position = position + ?1", [offset])?;
		for (i, id) in ids.iter().enumerate() {
			tx.execute("UPDATE bookmarks SET position=?1 WHERE id=?2", params![i as i64, id.0])?;
		}
		tx.commit()?;
		Ok(())
	}

	pub fn delete_bookmark(&self, id: BookmarkId) -> Result<()> {
		self.conn.execute("DELETE FROM bookmarks WHERE id=?1", [id.0])?;
		Ok(())
	}

	pub fn touch_recent_server(&self, address: &str, now_ms: i64) -> Result<()> {
		self.conn.execute(
			"INSERT INTO recent_servers (address, last_connected) VALUES (?1, ?2)
			 ON CONFLICT(address) DO UPDATE SET last_connected = excluded.last_connected",
			params![address, now_ms],
		)?;
		Ok(())
	}

	pub fn recent_servers(&self, limit: usize) -> Result<Vec<String>> {
		let mut stmt = self
			.conn
			.prepare("SELECT address FROM recent_servers ORDER BY last_connected DESC LIMIT ?1")?;
		let rows = stmt.query_map([limit as i64], |r| r.get(0))?;
		Ok(rows.collect::<Result<_, _>>()?)
	}

	// ---- Identities --------------------------------------------------------------

	pub fn create_identity(&self, name: &str, uid: &str, now_ms: i64) -> Result<IdentityId> {
		self.conn.execute(
			"INSERT INTO identities (name, uid, created_at) VALUES (?1, ?2, ?3)",
			params![name, uid, now_ms],
		)?;
		Ok(IdentityId(self.conn.last_insert_rowid()))
	}

	pub fn identities(&self) -> Result<Vec<IdentityRecord>> {
		let mut stmt = self.conn.prepare(
			"SELECT id, name, uid, nickname, level, created_at, sync_uuid FROM identities
			 ORDER BY id",
		)?;
		let rows = stmt.query_map([], |r| {
			Ok(IdentityRecord {
				id: IdentityId(r.get(0)?),
				name: r.get(1)?,
				uid: r.get(2)?,
				nickname: r.get(3)?,
				level: r.get(4)?,
				created_at: r.get(5)?,
				sync_uuid: r.get(6)?,
			})
		})?;
		Ok(rows.collect::<Result<_, _>>()?)
	}

	pub fn rename_identity(&self, id: IdentityId, name: &str) -> Result<()> {
		self.conn.execute("UPDATE identities SET name=?1 WHERE id=?2", params![name, id.0])?;
		Ok(())
	}

	pub fn set_identity_nickname(&self, id: IdentityId, nickname: &str) -> Result<()> {
		self.conn
			.execute("UPDATE identities SET nickname=?1 WHERE id=?2", params![nickname, id.0])?;
		Ok(())
	}

	pub fn set_identity_level(&self, id: IdentityId, level: u8) -> Result<()> {
		self.conn.execute("UPDATE identities SET level=?1 WHERE id=?2", params![level, id.0])?;
		Ok(())
	}

	/// Link an identity to a myTeamSpeak item, or unlink it with `None`.
	pub fn set_identity_sync_uuid(&self, id: IdentityId, sync_uuid: Option<&str>) -> Result<()> {
		self.conn
			.execute("UPDATE identities SET sync_uuid=?1 WHERE id=?2", params![sync_uuid, id.0])?;
		Ok(())
	}

	/// Forget every link to myTeamSpeak items (signing out). Returns how many rows had one.
	pub fn clear_sync_links(&self) -> Result<usize> {
		let a = self
			.conn
			.execute("UPDATE identities SET sync_uuid=NULL WHERE sync_uuid IS NOT NULL", [])?;
		let b = self
			.conn
			.execute("UPDATE bookmarks SET sync_uuid=NULL WHERE sync_uuid IS NOT NULL", [])?;
		Ok(a + b)
	}

	pub fn delete_identity(&self, id: IdentityId) -> Result<()> {
		self.conn.execute("DELETE FROM identities WHERE id=?1", [id.0])?;
		Ok(())
	}

	// ---- Message history ---------------------------------------------------------

	pub fn insert_message(&self, m: &NewMessage<'_>) -> Result<i64> {
		self.conn.execute(
			"INSERT INTO messages
			   (server_uid, kind, target, sender_uid, sender_name, body, sent_at, event)
			 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
			params![
				m.server_uid,
				m.kind as i64,
				m.target,
				m.sender_uid,
				m.sender_name,
				m.body,
				m.sent_at,
				m.event
			],
		)?;
		Ok(self.conn.last_insert_rowid())
	}

	/// Delete the whole message history, with its search index. Returns how many messages
	/// went.
	pub fn delete_all_messages(&self) -> Result<usize> {
		let n = self.conn.execute("DELETE FROM messages", [])?;
		// Rebuild the external-content index from the now empty table and give the space back.
		self.conn.execute("INSERT INTO messages_fts(messages_fts) VALUES ('rebuild')", [])?;
		self.conn.execute_batch("VACUUM")?;
		Ok(n)
	}

	/// The newest `limit` messages of a chat older than `before_id` (all if `None`),
	/// returned oldest first. Used to load older history on demand while scrolling up.
	pub fn messages(
		&self,
		server_uid: &str,
		kind: ChatKind,
		target: &str,
		before_id: Option<i64>,
		limit: usize,
	) -> Result<Vec<MessageRecord>> {
		let mut stmt = self.conn.prepare(
			"SELECT id, server_uid, kind, target, sender_uid, sender_name, body, sent_at, event
			 FROM messages
			 WHERE server_uid=?1 AND kind=?2 AND target=?3 AND id < ?4
			 ORDER BY id DESC LIMIT ?5",
		)?;
		let rows = stmt.query_map(
			params![server_uid, kind as i64, target, before_id.unwrap_or(i64::MAX), limit as i64],
			message_from_row,
		)?;
		let mut out: Vec<_> = rows.collect::<Result<_, _>>()?;
		out.reverse();
		Ok(out)
	}

	/// Full-text search over all stored messages, best matches first.
	///
	/// `query` is plain user text; it is quoted so FTS5 operators in it are not interpreted.
	pub fn search_messages(&self, query: &str, limit: usize) -> Result<Vec<SearchHit>> {
		let fts_query = query
			.split_whitespace()
			.map(|w| format!("\"{}\"*", w.replace('"', "\"\"")))
			.collect::<Vec<_>>()
			.join(" ");
		if fts_query.is_empty() {
			return Ok(Vec::new());
		}
		let mut stmt = self.conn.prepare(
			"SELECT m.id, m.server_uid, m.kind, m.target, m.sender_uid, m.sender_name, m.body,
			        m.sent_at, m.event, snippet(messages_fts, 0, '[', ']', '…', 12)
			 FROM messages_fts JOIN messages m ON m.id = messages_fts.rowid
			 WHERE messages_fts MATCH ?1 AND m.event = 0
			 ORDER BY rank LIMIT ?2",
		)?;
		let rows = stmt.query_map(params![fts_query, limit as i64], |r| {
			Ok(SearchHit { message: message_from_row(r)?, snippet: r.get(9)? })
		})?;
		Ok(rows.collect::<Result<_, _>>()?)
	}

	// ---- Per-user volume ---------------------------------------------------------

	pub fn set_user_volume(&self, client_uid: &str, volume: f32, muted: bool) -> Result<()> {
		self.conn.execute(
			"INSERT INTO user_volume (client_uid, volume, muted) VALUES (?1, ?2, ?3)
			 ON CONFLICT(client_uid) DO UPDATE SET volume=excluded.volume, muted=excluded.muted",
			params![client_uid, volume as f64, muted],
		)?;
		Ok(())
	}

	pub fn user_volume(&self, client_uid: &str) -> Result<Option<(f32, bool)>> {
		Ok(self
			.conn
			.query_row(
				"SELECT volume, muted FROM user_volume WHERE client_uid=?1",
				[client_uid],
				|r| Ok((r.get::<_, f64>(0)? as f32, r.get(1)?)),
			)
			.optional()?)
	}
}

fn message_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<MessageRecord> {
	Ok(MessageRecord {
		id: r.get(0)?,
		server_uid: r.get(1)?,
		kind: ChatKind::from_i64(r.get(2)?),
		target: r.get(3)?,
		sender_uid: r.get(4)?,
		sender_name: r.get(5)?,
		body: r.get(6)?,
		sent_at: r.get(7)?,
		event: r.get(8)?,
	})
}

#[cfg(test)]
mod tests {
	use super::*;

	fn msg<'a>(target: &'a str, body: &'a str, t: i64) -> NewMessage<'a> {
		NewMessage {
			server_uid: "srv",
			kind: ChatKind::Channel,
			target,
			sender_uid: "u1",
			sender_name: "Alice",
			body,
			sent_at: t,
			event: false,
		}
	}

	#[test]
	fn migrates_to_current_version() {
		let db = Database::open_in_memory().unwrap();
		assert_eq!(db.schema_version().unwrap(), SCHEMA_VERSION);
	}

	#[test]
	fn reopen_keeps_data_and_version() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("db.sqlite3");
		{
			let db = Database::open(&path).unwrap();
			db.save_bookmark(&Bookmark {
				id: None,
				name: "Home".into(),
				address: "localhost".into(),
				nickname: "me".into(),
				identity: None,
				default_channel: String::new(),
				folder: String::new(),
				sync_uuid: None,
			})
			.unwrap();
		}
		let db = Database::open(&path).unwrap();
		assert_eq!(db.schema_version().unwrap(), SCHEMA_VERSION);
		assert_eq!(db.bookmarks().unwrap().len(), 1);
	}

	#[test]
	fn upgrades_version_1_identities() {
		let conn = Connection::open_in_memory().unwrap();
		conn.execute_batch(MIGRATIONS[0]).unwrap();
		conn.pragma_update(None, "user_version", 1).unwrap();
		conn.execute("INSERT INTO identities (name, uid, created_at) VALUES ('Old', 'u=', 1)", [])
			.unwrap();
		let db = Database::init(conn).unwrap();
		let ids = db.identities().unwrap();
		assert_eq!(ids[0].name, "Old");
		assert_eq!(ids[0].nickname, "");
		assert_eq!(ids[0].level, None);
		db.set_identity_nickname(ids[0].id, "Kai").unwrap();
		db.set_identity_level(ids[0].id, 21).unwrap();
		let ids = db.identities().unwrap();
		assert_eq!((ids[0].nickname.as_str(), ids[0].level), ("Kai", Some(21)));
	}

	#[test]
	fn refuses_newer_schema() {
		let conn = Connection::open_in_memory().unwrap();
		conn.pragma_update(None, "user_version", SCHEMA_VERSION + 1).unwrap();
		assert!(matches!(Database::init(conn), Err(Error::SchemaTooNew { .. })));
	}

	#[test]
	fn bookmarks_crud() {
		let db = Database::open_in_memory().unwrap();
		let ident = db.create_identity("Main", "uid=", 1).unwrap();
		let mut b = Bookmark {
			id: None,
			name: "A".into(),
			address: "a.example".into(),
			nickname: "n".into(),
			identity: Some(ident),
			default_channel: "Lobby".into(),
			folder: "Friends".into(),
			sync_uuid: Some("u-1".into()),
		};
		let id = db.save_bookmark(&b).unwrap();
		b.id = Some(id);
		b.name = "A2".into();
		db.save_bookmark(&b).unwrap();
		assert_eq!(db.bookmarks().unwrap(), vec![b.clone()]);

		// Deleting the identity keeps the bookmark but clears the reference.
		db.delete_identity(ident).unwrap();
		assert_eq!(db.bookmarks().unwrap()[0].identity, None);

		db.delete_bookmark(id).unwrap();
		assert!(db.bookmarks().unwrap().is_empty());
	}

	#[test]
	fn bookmark_order_and_sync_links() {
		let db = Database::open_in_memory().unwrap();
		let new = |name: &str, sync: Option<&str>| Bookmark {
			id: None,
			name: name.into(),
			address: format!("{name}.example"),
			nickname: String::new(),
			identity: None,
			default_channel: String::new(),
			folder: String::new(),
			sync_uuid: sync.map(Into::into),
		};
		let a = db.save_bookmark(&new("a", None)).unwrap();
		let b = db.save_bookmark(&new("b", Some("x"))).unwrap();
		let c = db.save_bookmark(&new("c", Some("y"))).unwrap();
		db.order_bookmarks(&[c, b]).unwrap();
		let names: Vec<_> = db.bookmarks().unwrap().into_iter().map(|b| b.name).collect();
		assert_eq!(names, ["c", "b", "a"]);

		let i = db.create_identity("Main", "uid=", 1).unwrap();
		db.set_identity_sync_uuid(i, Some("z")).unwrap();
		assert_eq!(db.identities().unwrap()[0].sync_uuid.as_deref(), Some("z"));
		assert_eq!(db.clear_sync_links().unwrap(), 3);
		assert!(db.bookmarks().unwrap().iter().all(|b| b.sync_uuid.is_none()));
		assert_eq!(db.identities().unwrap()[0].sync_uuid, None);
		let _ = a;
	}

	#[test]
	fn recent_servers_order() {
		let db = Database::open_in_memory().unwrap();
		db.touch_recent_server("a", 1).unwrap();
		db.touch_recent_server("b", 2).unwrap();
		db.touch_recent_server("a", 3).unwrap();
		assert_eq!(db.recent_servers(10).unwrap(), vec!["a", "b"]);
	}

	#[test]
	fn history_paging() {
		let db = Database::open_in_memory().unwrap();
		for i in 0..10 {
			db.insert_message(&msg("1", &format!("m{i}"), i)).unwrap();
		}
		db.insert_message(&msg("2", "other channel", 99)).unwrap();

		let newest = db.messages("srv", ChatKind::Channel, "1", None, 4).unwrap();
		let bodies: Vec<_> = newest.iter().map(|m| m.body.as_str()).collect();
		assert_eq!(bodies, ["m6", "m7", "m8", "m9"]);

		let older = db.messages("srv", ChatKind::Channel, "1", Some(newest[0].id), 4).unwrap();
		let bodies: Vec<_> = older.iter().map(|m| m.body.as_str()).collect();
		assert_eq!(bodies, ["m2", "m3", "m4", "m5"]);
	}

	#[test]
	fn full_text_search() {
		let db = Database::open_in_memory().unwrap();
		db.insert_message(&msg("1", "the quick brown fox", 1)).unwrap();
		db.insert_message(&msg("1", "lazy dog", 2)).unwrap();
		db.insert_message(&msg("1", "quickly now", 3)).unwrap();

		db.insert_message(&NewMessage { event: true, ..msg("1", "Quick Bob connected", 4) })
			.unwrap();

		let hits = db.search_messages("quick", 10).unwrap();
		assert_eq!(hits.len(), 2, "events are not searched");
		assert!(hits.iter().any(|h| h.snippet.contains("[quick]")));
		let listed = db.messages("srv", ChatKind::Channel, "1", None, 10).unwrap();
		assert!(listed.last().unwrap().event, "but they are listed with their chat");

		// FTS operators in user input must not break the query.
		assert!(db.search_messages("\"AND OR (", 10).is_ok());
		assert!(db.search_messages("   ", 10).unwrap().is_empty());

		assert_eq!(db.delete_all_messages().unwrap(), 4);
		assert!(db.search_messages("quick", 10).unwrap().is_empty());
		assert!(db.messages("srv", ChatKind::Channel, "1", None, 10).unwrap().is_empty());
	}

	#[test]
	fn user_volume() {
		let db = Database::open_in_memory().unwrap();
		assert_eq!(db.user_volume("x").unwrap(), None);
		db.set_user_volume("x", 0.5, true).unwrap();
		assert_eq!(db.user_volume("x").unwrap(), Some((0.5, true)));
	}
}
