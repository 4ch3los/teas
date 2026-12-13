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
	// 5 -> 6: the web links of each message, for the link collection. Filled on insert;
	// `migrate` backfills the existing history (see `LINKS_VERSION`).
	r#"
	CREATE TABLE message_links (
		message_id INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
		position   INTEGER NOT NULL,
		url        TEXT NOT NULL,
		PRIMARY KEY (message_id, position)
	) WITHOUT ROWID;
	"#,
];

/// The schema version that added `message_links`; reaching it indexes the stored history.
const LINKS_VERSION: usize = 6;

/// Links indexed per message at most.
const LINKS_PER_MESSAGE: usize = 32;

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

/// A web link someone posted, with the message it is in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkHit {
	pub message: MessageRecord,
	pub url: String,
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
			if i + 1 == LINKS_VERSION {
				index_links(&tx)?;
			}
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
		// The message and its links together; inside a caller's transaction, as part of it.
		let tx =
			if self.conn.is_autocommit() { Some(self.conn.unchecked_transaction()?) } else { None };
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
		let id = self.conn.last_insert_rowid();
		if !m.event {
			insert_links(&self.conn, id, m.body)?;
		}
		if let Some(tx) = tx {
			tx.commit()?;
		}
		Ok(id)
	}

	/// Store many messages in one transaction (much faster than one by one). Returns their
	/// row ids.
	pub fn insert_messages(&self, messages: &[NewMessage<'_>]) -> Result<Vec<i64>> {
		let tx = self.conn.unchecked_transaction()?;
		let ids = messages.iter().map(|m| self.insert_message(m)).collect::<Result<_>>()?;
		tx.commit()?;
		Ok(ids)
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
		let Some(fts_query) = fts_query(query) else { return Ok(Vec::new()) };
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

	/// Full-text search over the messages of one server, newest first, for finding things
	/// in the history. Like [`Self::search_messages`], but the snippet marks matches with
	/// `\u{2}` and `\u{3}`, which cannot clash with BBCode brackets in the body.
	pub fn find_messages(
		&self,
		server_uid: &str,
		query: &str,
		limit: usize,
	) -> Result<Vec<SearchHit>> {
		let Some(fts_query) = fts_query(query) else { return Ok(Vec::new()) };
		let mut stmt = self.conn.prepare(
			"SELECT m.id, m.server_uid, m.kind, m.target, m.sender_uid, m.sender_name, m.body,
			        m.sent_at, m.event,
			        snippet(messages_fts, 0, char(2), char(3), '…', 16)
			 FROM messages_fts JOIN messages m ON m.id = messages_fts.rowid
			 WHERE messages_fts MATCH ?1 AND m.event = 0 AND m.server_uid = ?2
			 ORDER BY m.id DESC LIMIT ?3",
		)?;
		let rows = stmt.query_map(params![fts_query, server_uid, limit as i64], |r| {
			Ok(SearchHit { message: message_from_row(r)?, snippet: r.get(9)? })
		})?;
		Ok(rows.collect::<Result<_, _>>()?)
	}

	/// Links posted on a server, newest first. With a `filter`, only those where every word
	/// of it appears (ignoring ASCII case) in the address, the sender's name or the message.
	pub fn links(&self, server_uid: &str, filter: &str, limit: usize) -> Result<Vec<LinkHit>> {
		let mut sql = String::from(
			"SELECT m.id, m.server_uid, m.kind, m.target, m.sender_uid, m.sender_name, m.body,
			        m.sent_at, m.event, l.url
			 FROM message_links l JOIN messages m ON m.id = l.message_id
			 WHERE m.server_uid = ?1",
		);
		let words: Vec<String> = filter
			.split_whitespace()
			.map(|w| {
				let escaped = w.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
				format!("%{escaped}%")
			})
			.collect();
		for i in 0..words.len() {
			let p = i + 3;
			sql.push_str(&format!(
				" AND (l.url LIKE ?{p} ESCAPE '\\' OR m.sender_name LIKE ?{p} ESCAPE '\\'
				       OR m.body LIKE ?{p} ESCAPE '\\')"
			));
		}
		sql.push_str(" ORDER BY l.message_id DESC, l.position LIMIT ?2");
		let mut stmt = self.conn.prepare(&sql)?;
		let mut values: Vec<&dyn rusqlite::ToSql> = vec![&server_uid];
		let limit = limit as i64;
		values.push(&limit);
		for w in &words {
			values.push(w);
		}
		let rows = stmt.query_map(values.as_slice(), |r| {
			Ok(LinkHit { message: message_from_row(r)?, url: r.get(9)? })
		})?;
		Ok(rows.collect::<Result<_, _>>()?)
	}

	/// Up to `limit` messages of a chat from `from_id` on (including it), oldest first. Used
	/// to show a message found in the history in its chat.
	pub fn messages_from(
		&self,
		server_uid: &str,
		kind: ChatKind,
		target: &str,
		from_id: i64,
		limit: usize,
	) -> Result<Vec<MessageRecord>> {
		let mut stmt = self.conn.prepare(
			"SELECT id, server_uid, kind, target, sender_uid, sender_name, body, sent_at, event
			 FROM messages
			 WHERE server_uid=?1 AND kind=?2 AND target=?3 AND id >= ?4
			 ORDER BY id LIMIT ?5",
		)?;
		let rows = stmt.query_map(
			params![server_uid, kind as i64, target, from_id, limit as i64],
			message_from_row,
		)?;
		Ok(rows.collect::<Result<_, _>>()?)
	}

	/// The name the other side of a private chat last wrote under, if they wrote at all.
	pub fn private_chat_name(&self, server_uid: &str, uid: &str) -> Result<Option<String>> {
		Ok(self
			.conn
			.query_row(
				"SELECT sender_name FROM messages
				 WHERE server_uid=?1 AND kind=?2 AND target=?3 AND sender_uid=?3 AND event=0
				 ORDER BY id DESC LIMIT 1",
				params![server_uid, ChatKind::Private as i64, uid],
				|r| r.get(0),
			)
			.optional()?)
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

/// Plain user text as an FTS5 query: every word quoted (so operators in it are not
/// interpreted) and matched as a prefix. `None` for no words.
fn fts_query(query: &str) -> Option<String> {
	let q = query
		.split_whitespace()
		.map(|w| format!("\"{}\"*", w.replace('"', "\"\"")))
		.collect::<Vec<_>>()
		.join(" ");
	(!q.is_empty()).then_some(q)
}

fn insert_links(conn: &Connection, message_id: i64, body: &str) -> Result<()> {
	let links = crate::links::extract(body, LINKS_PER_MESSAGE);
	if links.is_empty() {
		return Ok(());
	}
	let mut stmt = conn.prepare_cached(
		"INSERT INTO message_links (message_id, position, url) VALUES (?1, ?2, ?3)",
	)?;
	for (i, url) in links.iter().enumerate() {
		stmt.execute(params![message_id, i as i64, url])?;
	}
	Ok(())
}

/// Index the links of every stored message (the migration that added `message_links`).
fn index_links(conn: &Connection) -> Result<()> {
	let mut stmt = conn.prepare(
		"SELECT id, body FROM messages
		 WHERE event = 0 AND (body LIKE '%http://%' OR body LIKE '%https://%')",
	)?;
	let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
	let mut indexed = 0usize;
	for row in rows {
		let (id, body) = row?;
		insert_links(conn, id, &body)?;
		indexed += 1;
	}
	tracing::info!(messages = indexed, "indexed the links of the message history");
	Ok(())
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
	fn links_are_indexed_on_insert_and_listed_newest_first() {
		let db = Database::open_in_memory().unwrap();
		db.insert_message(&msg(
			"1",
			"see https://a.example/x and [url=https://b.example]b[/url]",
			1,
		))
		.unwrap();
		db.insert_message(&msg("1", "no link", 2)).unwrap();
		db.insert_message(&NewMessage {
			sender_name: "Bob",
			kind: ChatKind::Private,
			target: "u2",
			sender_uid: "u2",
			..msg("", "private https://c.example/100%_off", 3)
		})
		.unwrap();
		db.insert_message(&NewMessage { event: true, ..msg("1", "event https://e.example", 4) })
			.unwrap();
		db.insert_message(&NewMessage { server_uid: "other", ..msg("1", "https://o.example", 5) })
			.unwrap();

		let urls = |filter: &str| -> Vec<String> {
			db.links("srv", filter, 50).unwrap().into_iter().map(|l| l.url).collect()
		};
		assert_eq!(
			urls(""),
			["https://c.example/100%_off", "https://a.example/x", "https://b.example"],
			"newest message first, links in their order; no events, no other servers"
		);
		let all = db.links("srv", "", 50).unwrap();
		assert_eq!(all[0].message.kind, ChatKind::Private);
		assert_eq!(all[0].message.sender_name, "Bob");
		assert_eq!(db.links("srv", "", 2).unwrap().len(), 2, "limit");

		assert_eq!(urls("bob"), ["https://c.example/100%_off"], "by sender");
		assert_eq!(urls("C.EXAMPLE"), ["https://c.example/100%_off"], "by address, any case");
		assert_eq!(
			urls("see"),
			["https://a.example/x", "https://b.example"],
			"by the text around them"
		);
		assert!(urls("see bob").is_empty(), "every word must match");
		assert_eq!(urls("100%_"), ["https://c.example/100%_off"], "wildcards are literal");
		assert!(urls("%%").is_empty());
		assert!(urls("_").len() == 1);
		assert!(urls("nothing").is_empty());

		// Deleting the history takes the links with it.
		db.delete_all_messages().unwrap();
		assert!(urls("").is_empty());
	}

	#[test]
	fn upgrade_indexes_links_of_existing_history() {
		let conn = Connection::open_in_memory().unwrap();
		for sql in &MIGRATIONS[..LINKS_VERSION - 1] {
			conn.execute_batch(sql).unwrap();
		}
		conn.pragma_update(None, "user_version", (LINKS_VERSION - 1) as u32).unwrap();
		let insert = |body: &str, event: bool| {
			conn.execute(
				"INSERT INTO messages
				   (server_uid, kind, target, sender_uid, sender_name, body, sent_at, event)
				 VALUES ('srv', 1, '1', 'u', 'Ann', ?1, 0, ?2)",
				params![body, event],
			)
			.unwrap();
		};
		insert("old https://old.example/1 https://old.example/2", false);
		insert("nothing here", false);
		insert("Ann connected https://event.example", true);
		insert("[img]https://pic.example/p.png[/img]", false);

		let db = Database::init(conn).unwrap();
		let urls: Vec<_> = db.links("srv", "", 10).unwrap().into_iter().map(|l| l.url).collect();
		assert_eq!(urls, ["https://old.example/1", "https://old.example/2"]);
		// New messages are indexed as well.
		db.insert_message(&msg("1", "new https://new.example", 9)).unwrap();
		assert_eq!(db.links("srv", "new", 10).unwrap()[0].url, "https://new.example");
	}

	#[test]
	fn find_messages_of_one_server_newest_first() {
		let db = Database::open_in_memory().unwrap();
		db.insert_message(&msg("1", "[b]raid[/b] tonight", 1)).unwrap();
		db.insert_message(&msg("2", "raid again", 2)).unwrap();
		db.insert_message(&NewMessage { server_uid: "other", ..msg("1", "raid elsewhere", 3) })
			.unwrap();
		db.insert_message(&NewMessage { event: true, ..msg("1", "Raid Bob connected", 4) })
			.unwrap();

		let hits = db.find_messages("srv", "rai", 10).unwrap();
		let bodies: Vec<_> = hits.iter().map(|h| h.message.body.as_str()).collect();
		assert_eq!(bodies, ["raid again", "[b]raid[/b] tonight"]);
		assert_eq!(hits[0].snippet, "\u{2}raid\u{3} again");
		assert!(db.find_messages("srv", "  ", 10).unwrap().is_empty());
		assert!(db.find_messages("srv", "\"(", 10).is_ok());
		assert_eq!(db.find_messages("srv", "raid", 1).unwrap().len(), 1);
	}

	#[test]
	fn messages_from_a_found_one_and_private_names() {
		let db = Database::open_in_memory().unwrap();
		let ids: Vec<i64> =
			(0..5).map(|i| db.insert_message(&msg("1", &format!("m{i}"), i)).unwrap()).collect();
		db.insert_message(&msg("2", "elsewhere", 9)).unwrap();
		let from = db.messages_from("srv", ChatKind::Channel, "1", ids[2], 10).unwrap();
		let bodies: Vec<_> = from.iter().map(|m| m.body.as_str()).collect();
		assert_eq!(bodies, ["m2", "m3", "m4"]);
		assert_eq!(db.messages_from("srv", ChatKind::Channel, "1", ids[0], 2).unwrap().len(), 2);

		let private = |sender_uid: &'static str, name: &'static str| NewMessage {
			kind: ChatKind::Private,
			target: "bob-uid",
			sender_uid,
			sender_name: name,
			..msg("", "hi", 0)
		};
		db.insert_message(&private("bob-uid", "Bob")).unwrap();
		db.insert_message(&private("bob-uid", "Bobby")).unwrap();
		db.insert_message(&private("u1", "Alice")).unwrap();
		assert_eq!(db.private_chat_name("srv", "bob-uid").unwrap().as_deref(), Some("Bobby"));
		assert_eq!(db.private_chat_name("srv", "nobody").unwrap(), None);
	}

	/// The demo's 10 000 messages, a sixth with links: listing and filtering stay quick.
	#[test]
	fn link_queries_scale() {
		let db = Database::open_in_memory().unwrap();
		let bodies: Vec<(String, String)> = (0..10_000)
			.map(|i| {
				let body = match i % 6 {
					0 => format!("check https://example.com/patch/{i} for details"),
					1 => format!("[url=https://example.org/{i}]the guide[/url] explains it"),
					_ => format!("just talking {i}"),
				};
				((i % 7).to_string(), body)
			})
			.collect();
		let messages: Vec<_> =
			bodies.iter().enumerate().map(|(i, (c, b))| msg(c, b, i as i64)).collect();
		let start = std::time::Instant::now();
		assert_eq!(db.insert_messages(&messages).unwrap().len(), 10_000);
		let inserted = start.elapsed();

		let start = std::time::Instant::now();
		assert_eq!(db.links("srv", "", 500).unwrap().len(), 500);
		assert_eq!(db.links("srv", "patch/99", 500).unwrap().len(), 19);
		assert!(db.links("srv", "absent", 500).unwrap().is_empty());
		assert_eq!(db.find_messages("srv", "guide", 500).unwrap().len(), 500);
		let queried = start.elapsed();
		eprintln!("10 000 messages inserted in {inserted:?}, four queries in {queried:?}");
		assert!(queried < std::time::Duration::from_secs(2), "{queried:?}");
	}

	#[test]
	fn user_volume() {
		let db = Database::open_in_memory().unwrap();
		assert_eq!(db.user_volume("x").unwrap(), None);
		db.set_user_volume("x", 0.5, true).unwrap();
		assert_eq!(db.user_volume("x").unwrap(), Some((0.5, true)));
	}
}
