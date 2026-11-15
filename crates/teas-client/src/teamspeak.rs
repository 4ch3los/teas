//! Identities of the official TeamSpeak 3 client: where it keeps them and the formats it
//! reads and writes.
//!
//! - `settings.db` (client 3.5 and later): an SQLite file whose `ProtobufItems` table holds
//!   every synced item as a protobuf message. Identities have item type 1 and carry the key,
//!   name, nickname and whether it is the default.
//! - `ts3clientui_qt.secrets.conf` (older clients): a Qt INI file with an `[Identities]`
//!   array (`1\id=`, `1\identity=`, `1\nickname=`, …).
//! - Export files (`.ini`): one `[Identity]` section with `id`, `identity` and `nickname`.
//!
//! Keys are `<counter>V<key>`, where the key is usually obfuscated (see
//! [`tsclientlib::Identity::new_from_str`], which reads both forms).

use std::path::{Path, PathBuf};

/// An identity found in TeamSpeak data, not checked or saved yet.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FoundIdentity {
	/// The name the official client shows; may be empty.
	pub name: String,
	pub nickname: String,
	/// As written: `<counter>V<key>`, obfuscated or not, or a bare key.
	pub key: String,
	/// The official client's default identity.
	pub default: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum ReadError {
	#[error("cannot read {path}: {source}")]
	Io { path: PathBuf, source: std::io::Error },
	#[error("cannot read the TeamSpeak settings database {path}: {source}")]
	Database { path: PathBuf, source: rusqlite::Error },
}

/// Files of the official client that can hold identities, newest format first, whether or
/// not they exist.
pub fn known_locations() -> Vec<PathBuf> {
	let mut dirs = Vec::new();
	if cfg!(target_os = "macos") {
		if let Some(home) = std::env::var_os("HOME") {
			dirs.push(PathBuf::from(home).join("Library/Application Support/TeamSpeak 3"));
		}
	} else if cfg!(target_os = "windows") {
		if let Some(appdata) = std::env::var_os("APPDATA") {
			dirs.push(PathBuf::from(appdata).join("TS3Client"));
		}
	} else if let Some(home) = std::env::var_os("HOME") {
		dirs.push(PathBuf::from(home).join(".ts3client"));
	}
	dirs.into_iter()
		.flat_map(|d| [d.join("settings.db"), d.join("ts3clientui_qt.secrets.conf")])
		.collect()
}

/// Identities of the official client installed on this computer, with the file each came
/// from. Files that do not exist are skipped; unreadable ones are reported.
pub fn find_installed() -> (Vec<FoundIdentity>, Vec<ReadError>) {
	let mut found = Vec::new();
	let mut errors = Vec::new();
	for path in known_locations().into_iter().filter(|p| p.is_file()) {
		match read_file(&path) {
			Ok(f) => found.extend(f),
			Err(e) => errors.push(e),
		}
	}
	(found, errors)
}

/// Identities in a file of any of the supported formats.
pub fn read_file(path: &Path) -> Result<Vec<FoundIdentity>, ReadError> {
	let io = |source| ReadError::Io { path: path.to_owned(), source };
	let bytes = std::fs::read(path).map_err(io)?;
	if bytes.starts_with(b"SQLite format 3\0") {
		return read_settings_db(path);
	}
	Ok(parse_text(&String::from_utf8_lossy(&bytes)))
}

/// Identities in the official client's `settings.db`. Opened read-only, so the client may
/// keep running.
pub fn read_settings_db(path: &Path) -> Result<Vec<FoundIdentity>, ReadError> {
	use rusqlite::{Connection, OpenFlags};
	let db_err = |source| ReadError::Database { path: path.to_owned(), source };
	let conn = Connection::open_with_flags(
		path,
		OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
	)
	.map_err(db_err)?;
	conn.busy_timeout(std::time::Duration::from_secs(2)).map_err(db_err)?;
	let has_table = conn
		.query_row(
			"SELECT count(*) FROM sqlite_master WHERE type='table' AND name='ProtobufItems'",
			[],
			|r| r.get::<_, i64>(0),
		)
		.map_err(db_err)?;
	if has_table == 0 {
		return Ok(Vec::new());
	}
	let mut stmt = conn
		.prepare("SELECT value FROM ProtobufItems ORDER BY CAST(key AS INTEGER)")
		.map_err(db_err)?;
	let rows = stmt
		.query_map([], |r| {
			// Declared VARCHAR, stored as BLOB.
			Ok(match r.get_ref(0)? {
				rusqlite::types::ValueRef::Blob(b) | rusqlite::types::ValueRef::Text(b) => {
					b.to_vec()
				}
				_ => Vec::new(),
			})
		})
		.map_err(db_err)?;
	let mut found = Vec::new();
	for row in rows {
		if let Some(identity) = protobuf_identity(&row.map_err(db_err)?) {
			found.push(identity);
		}
	}
	Ok(found)
}

/// Item type of identities in `ProtobufItems` (field 6).
const ITEM_IDENTITY: u64 = 1;

/// The identity in one `ProtobufItems` value, if it is one.
///
/// Item: 6 = type, 17 = identity { 1 = key, 2 = name, 3 = nickname, 4 = phonetic nickname,
/// 5 = default }.
fn protobuf_identity(item: &[u8]) -> Option<FoundIdentity> {
	let fields = proto::fields(item)?;
	let kind = fields.iter().find_map(|f| match f {
		(6, proto::Value::Varint(v)) => Some(*v),
		_ => None,
	})?;
	if kind != ITEM_IDENTITY {
		return None;
	}
	let body = fields.iter().find_map(|f| match f {
		(17, proto::Value::Bytes(b)) => Some(*b),
		_ => None,
	})?;
	let mut out = FoundIdentity::default();
	for (field, value) in proto::fields(body)? {
		match (field, value) {
			(1, proto::Value::Bytes(b)) => out.key = String::from_utf8_lossy(b).into_owned(),
			(2, proto::Value::Bytes(b)) => out.name = String::from_utf8_lossy(b).into_owned(),
			(3, proto::Value::Bytes(b)) => out.nickname = String::from_utf8_lossy(b).into_owned(),
			(5, proto::Value::Varint(v)) => out.default = v != 0,
			_ => {}
		}
	}
	(!out.key.is_empty()).then_some(out)
}

/// Just enough of the protobuf wire format to walk messages.
mod proto {
	pub enum Value<'a> {
		Varint(u64),
		Bytes(&'a [u8]),
		Fixed,
	}

	fn varint(data: &[u8], pos: &mut usize) -> Option<u64> {
		let mut value = 0u64;
		for shift in (0..64).step_by(7) {
			let byte = *data.get(*pos)?;
			*pos += 1;
			value |= u64::from(byte & 0x7f) << shift;
			if byte < 0x80 {
				return Some(value);
			}
		}
		None
	}

	/// The top-level fields of a message, or `None` if it is not one.
	pub fn fields(data: &[u8]) -> Option<Vec<(u64, Value<'_>)>> {
		let mut out = Vec::new();
		let mut pos = 0;
		while pos < data.len() {
			let tag = varint(data, &mut pos)?;
			let value = match tag & 7 {
				0 => Value::Varint(varint(data, &mut pos)?),
				1 | 5 => {
					pos += if tag & 7 == 1 { 8 } else { 4 };
					Value::Fixed
				}
				2 => {
					let len = usize::try_from(varint(data, &mut pos)?).ok()?;
					let bytes = data.get(pos..pos.checked_add(len)?)?;
					pos += len;
					Value::Bytes(bytes)
				}
				_ => return None,
			};
			if pos > data.len() {
				return None;
			}
			out.push((tag >> 3, value));
		}
		Some(out)
	}
}

/// Identities in text: an exported `.ini`, an old `ts3clientui_qt.secrets.conf`, or keys
/// pasted one per line (`<counter>V<key>` or bare).
pub fn parse_text(text: &str) -> Vec<FoundIdentity> {
	let mut found: Vec<(String, FoundIdentity)> = Vec::new();
	let mut section = String::new();
	let mut default_name = None;
	let mut saw_ini = false;
	for line in text.lines() {
		let line = line.trim();
		if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
			section = name.to_string();
			saw_ini = true;
			continue;
		}
		// Other sections (bookmarks, …) may name identities but hold none.
		if !matches!(section.as_str(), "" | "Identity" | "Identities") {
			continue;
		}
		let Some((key, value)) = line.split_once('=') else { continue };
		let value = qt_value(value.trim());
		// `1\identity` in an `[Identities]` array; plain `identity` in an export.
		let (group, field) = match key.trim().rsplit_once(['\\', '/']) {
			Some((index, field)) => (format!("{section}/{index}"), field),
			None => (section.clone(), key.trim()),
		};
		if section == "Identities" && field == "SelectedIdentity" {
			default_name = Some(value);
			continue;
		}
		let entry = match found.iter_mut().find(|(g, _)| *g == group) {
			Some((_, e)) => e,
			None => {
				found.push((group, FoundIdentity::default()));
				&mut found.last_mut().expect("just pushed").1
			}
		};
		match field {
			"identity" => entry.key = value,
			"id" => entry.name = value,
			"nickname" => entry.nickname = value,
			_ => {}
		}
	}
	let mut found: Vec<FoundIdentity> =
		found.into_iter().map(|(_, f)| f).filter(|f| !f.key.is_empty()).collect();
	if let Some(name) = default_name {
		for f in &mut found {
			f.default = f.name == name;
		}
	}
	if found.is_empty() && !saw_ini {
		// Keys, one per line.
		found = text
			.lines()
			.map(|l| l.trim().trim_matches('"'))
			.filter(|l| !l.is_empty())
			.map(|key| FoundIdentity { key: key.to_string(), ..Default::default() })
			.collect();
	}
	found
}

/// A value as Qt's INI format writes it: maybe quoted, with `\"`, `\\`, `\n`, `\t` and
/// `\xHHHH` escapes.
fn qt_value(raw: &str) -> String {
	let inner = raw.strip_prefix('"').and_then(|r| r.strip_suffix('"')).unwrap_or(raw);
	let mut out = String::with_capacity(inner.len());
	let mut chars = inner.chars().peekable();
	while let Some(c) = chars.next() {
		if c != '\\' {
			out.push(c);
			continue;
		}
		match chars.next() {
			Some('n') => out.push('\n'),
			Some('t') => out.push('\t'),
			Some('x') => {
				let mut hex = String::new();
				while hex.len() < 4 && chars.peek().is_some_and(char::is_ascii_hexdigit) {
					hex.push(chars.next().expect("peeked"));
				}
				match u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32) {
					Some(ch) => out.push(ch),
					None => out.push_str(&hex),
				}
			}
			Some(other) => out.push(other),
			None => out.push('\\'),
		}
	}
	out
}

/// An identity as the official client exports it, so it can import it again.
pub fn to_ini(name: &str, nickname: &str, identity: &tsclientlib::Identity) -> String {
	let key = format!("{}V{}", identity.counter(), identity.key().to_ts_obfuscated());
	format!(
		"[Identity]\nid={}\nidentity=\"{key}\"\nnickname={}\nphonetic_nickname=\n",
		ini_escape(name),
		ini_escape(nickname)
	)
}

fn ini_escape(s: &str) -> String {
	let s = s.replace('\\', "\\\\").replace('\n', " ");
	if s.contains([',', ';', '"', '=']) || s.starts_with(' ') || s.ends_with(' ') {
		format!("\"{}\"", s.replace('"', "\\\""))
	} else {
		s
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn reads_an_export() {
		let f = parse_text("[Identity]\nid=Main\nidentity=\"12V abc\"\nnickname=Kai\n");
		assert_eq!(
			f,
			vec![FoundIdentity {
				name: "Main".into(),
				nickname: "Kai".into(),
				key: "12V abc".into(),
				default: false
			}]
		);
	}

	#[test]
	fn reads_secrets_conf_arrays() {
		let text = "[General]\nfoo=bar\n\n[Identities]\n1\\id=Default\n1\\identity=\"1Vaaa\"\n\
			1\\nickname=Bob\n2\\id=\"Work, too\"\n2\\identity=\"2Vbbb\"\n2\\nickname=B\\xfcro\n\
			SelectedIdentity=\"Work, too\"\nsize=2\n";
		let f = parse_text(text);
		assert_eq!(f.len(), 2);
		assert_eq!(
			(f[0].name.as_str(), f[0].key.as_str(), f[0].default),
			("Default", "1Vaaa", false)
		);
		assert_eq!(
			(f[1].name.as_str(), f[1].nickname.as_str(), f[1].default),
			("Work, too", "Büro", true)
		);
	}

	#[test]
	fn reads_pasted_keys() {
		let f = parse_text("  1Vaaa \n\n\"2Vbbb\"\n");
		assert_eq!(f.iter().map(|f| f.key.as_str()).collect::<Vec<_>>(), ["1Vaaa", "2Vbbb"]);
		// An INI without identities is not read as keys.
		assert!(parse_text("[General]\nx=1\n").is_empty());
	}

	/// Encodes a protobuf field, for building test items.
	fn field(n: u64, value: &[u8]) -> Vec<u8> {
		let mut out = Vec::new();
		push_varint(&mut out, n << 3 | 2);
		push_varint(&mut out, value.len() as u64);
		out.extend_from_slice(value);
		out
	}
	fn varint_field(n: u64, v: u64) -> Vec<u8> {
		let mut out = Vec::new();
		push_varint(&mut out, n << 3);
		push_varint(&mut out, v);
		out
	}
	fn push_varint(out: &mut Vec<u8>, mut v: u64) {
		while v >= 0x80 {
			out.push((v as u8) | 0x80);
			v >>= 7;
		}
		out.push(v as u8);
	}

	#[test]
	fn reads_settings_db_items() {
		let identity = [
			field(1, b"7Vkey"),
			field(2, "Neue Identität".as_bytes()),
			field(3, b"Kai"),
			field(4, b""),
			varint_field(5, 1),
		]
		.concat();
		let item = [
			field(2, b"uuid"),
			varint_field(4, 3),
			varint_field(6, ITEM_IDENTITY),
			varint_field(9, 1_700_000_000_000),
			field(17, &identity),
		]
		.concat();
		let bookmark = [varint_field(6, 0), field(16, b"\x0a\x03abc")].concat();

		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("settings.db");
		{
			let conn = rusqlite::Connection::open(&path).unwrap();
			conn.execute_batch(
				"CREATE TABLE ProtobufItems (timestamp INTEGER UNSIGNED NOT NULL, \
				 key VARCHAR NOT NULL UNIQUE, value VARCHAR)",
			)
			.unwrap();
			for (k, v) in [("1", &bookmark), ("2", &item), ("3", &b"\xff\xff".to_vec())] {
				conn.execute(
					"INSERT INTO ProtobufItems VALUES (0, ?1, ?2)",
					rusqlite::params![k, v],
				)
				.unwrap();
			}
		}
		let found = read_file(&path).unwrap();
		assert_eq!(
			found,
			vec![FoundIdentity {
				name: "Neue Identität".into(),
				nickname: "Kai".into(),
				key: "7Vkey".into(),
				default: true,
			}]
		);
	}

	#[test]
	fn export_reads_back() {
		let identity = tsclientlib::Identity::create();
		let ini = to_ini("Main; old", "Kai", &identity);
		let f = parse_text(&ini);
		assert_eq!(f[0].name, "Main; old");
		assert_eq!(f[0].nickname, "Kai");
		let back = tsclientlib::Identity::new_from_str(&f[0].key).unwrap();
		assert_eq!(back.key().to_pub().get_uid(), identity.key().to_pub().get_uid());
		assert_eq!(back.counter(), identity.counter());
	}
}
