//! myTeamSpeak accounts: signing in, and reading the identities and bookmarks that the
//! official TeamSpeak client keeps in the account.
//!
//! What the official client sends is described in `docs/myteamspeak-api` (not part of the
//! repository; reconstructed from its traffic). In short: every call is an HTTPS `POST` to
//! `clientapi.myteamspeak.com/<service>` whose body is the method name (one length byte, then
//! ASCII) followed by a protobuf message; the reply is the output message.
//!
//! Signing in sends a hash of the password, never the password itself. Synced bookmarks and
//! identities arrive encrypted: each item is `IV (16) || AES-256-CTR || SHA-512(plaintext)`
//! under an item key, which the account hands out wrapped (AES-256-GCM) in a key derived from
//! the password. Teas only reads: nothing is ever uploaded.

use std::collections::HashMap;
use std::fmt;

use aes_gcm::aead::{AeadInOut, KeyInit};
use base64::Engine as _;
use ctr::cipher::{KeyIvInit, StreamCipher};
use prost::Message;
use sha2::{Digest, Sha512};

/// Where the official client talks to.
pub const API_URL: &str = "https://clientapi.myteamspeak.com";

/// The all-zero version: "send me everything".
const NO_VERSION: &str = "00000000-0000-0000-0000-000000000000";
/// Rounds of PBKDF2 the official client uses for both derived keys.
const PBKDF2_ROUNDS: u32 = 10_000;
/// `Sync_Version.V1_1`, what current clients send.
const SYNC_VERSION: i32 = 1;

#[derive(Debug, thiserror::Error)]
pub enum MyTsError {
	#[error("the e-mail address or password is wrong")]
	WrongPassword,
	#[error("the account is not activated yet: confirm the e-mail myTeamSpeak sent first")]
	NotActivated,
	#[error("myTeamSpeak is not available right now, try again later")]
	Offline,
	#[error("myTeamSpeak refused to sign in (code {0})")]
	Refused(i32),
	#[error("myTeamSpeak refused to sync (status {0})")]
	SyncRefused(i32),
	#[error("the session expired")]
	SessionExpired,
	#[error("cannot reach myTeamSpeak: {0}")]
	Http(String),
	#[error("myTeamSpeak sent something Teas does not understand: {0}")]
	Protocol(String),
	#[error("cannot decrypt the synced items; the account's key did not fit")]
	Decrypt,
}

pub type Result<T> = std::result::Result<T, MyTsError>;

/// What signing in derives from the e-mail and password; enough to sign in again and read
/// synced items without asking for the password. Keep it in the secret store.
#[derive(Clone, PartialEq, Eq)]
pub struct Credentials {
	pub email: String,
	/// What the account takes as password: a PBKDF2 hash of the typed one, in base64.
	login_password: String,
	/// Unwraps the item key the account hands out.
	encryption_key: [u8; 32],
	/// Decrypts items; known after the first sign-in.
	item_key: Option<[u8; 32]>,
	/// The last session, reused until it expires.
	session: Option<String>,
}

impl fmt::Debug for Credentials {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("Credentials").field("email", &self.email).finish_non_exhaustive()
	}
}

impl Credentials {
	/// Derive both keys from what the user typed, the way the official client does.
	pub fn derive(email: &str, password: &str) -> Self {
		let email = email.trim();
		let salt = |purpose: &str| format!("{}{purpose}{password}", email.to_lowercase());
		let mut login = [0u8; 48];
		pbkdf2::pbkdf2_hmac::<Sha512>(
			password.as_bytes(),
			salt("ts3Login").as_bytes(),
			PBKDF2_ROUNDS,
			&mut login,
		);
		let mut encryption_key = [0u8; 32];
		pbkdf2::pbkdf2_hmac::<Sha512>(
			password.as_bytes(),
			salt("ts3Encryption").as_bytes(),
			PBKDF2_ROUNDS,
			&mut encryption_key,
		);
		Self {
			email: email.to_string(),
			login_password: base64::engine::general_purpose::STANDARD.encode(login),
			encryption_key,
			item_key: None,
			session: None,
		}
	}

	/// The form kept in the secret store: `key=value` lines.
	pub fn to_secret(&self) -> String {
		let mut out = format!(
			"v=1\nemail={}\nlogin={}\nenc={}\n",
			self.email,
			self.login_password,
			hex(&self.encryption_key)
		);
		if let Some(k) = &self.item_key {
			out += &format!("item={}\n", hex(k));
		}
		if let Some(s) = &self.session {
			out += &format!("session={s}\n");
		}
		out
	}

	/// Read [`Credentials::to_secret`] back; `None` if it is not that.
	pub fn from_secret(text: &str) -> Option<Self> {
		let fields: HashMap<&str, &str> = text.lines().filter_map(|l| l.split_once('=')).collect();
		if fields.get("v") != Some(&"1") {
			return None;
		}
		Some(Self {
			email: fields.get("email")?.to_string(),
			login_password: fields.get("login")?.to_string(),
			encryption_key: unhex(fields.get("enc")?)?,
			item_key: fields.get("item").and_then(|k| unhex(k)),
			session: fields.get("session").filter(|s| !s.is_empty()).map(|s| s.to_string()),
		})
	}
}

fn hex(bytes: &[u8]) -> String {
	bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex<const N: usize>(s: &str) -> Option<[u8; N]> {
	if s.len() != N * 2 || !s.is_ascii() {
		return None;
	}
	let mut out = [0u8; N];
	for (i, b) in out.iter_mut().enumerate() {
		*b = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()?;
	}
	Some(out)
}

/// Unwrap the item key: `0x02 || tag (16) || IV (12) || ciphertext (32)`, AES-256-GCM
/// under the encryption key, no associated data.
fn unwrap_item_key(encryption_key: &[u8; 32], wrapped: &[u8]) -> Result<[u8; 32]> {
	if wrapped.len() != 61 || wrapped[0] != 2 {
		return Err(MyTsError::Protocol(format!(
			"an item key of {} bytes, version {}",
			wrapped.len(),
			wrapped.first().copied().unwrap_or(0)
		)));
	}
	let (tag, rest) = wrapped[1..].split_at(16);
	let (iv, ciphertext) = rest.split_at(12);
	let mut key = [0u8; 32];
	key.copy_from_slice(ciphertext);
	aes_gcm::Aes256Gcm::new(encryption_key.into())
		.decrypt_inout_detached(
			iv.try_into().map_err(|_| MyTsError::Decrypt)?,
			b"",
			key.as_mut_slice().into(),
			tag.try_into().map_err(|_| MyTsError::Decrypt)?,
		)
		.map_err(|_| MyTsError::Decrypt)?;
	Ok(key)
}

/// Decrypt one synced item: `IV (16) || AES-256-CTR (counter little-endian) || SHA-512`.
fn decrypt_item(item_key: &[u8; 32], blob: &[u8]) -> Result<Vec<u8>> {
	if blob.len() < 16 + 64 {
		return Err(MyTsError::Decrypt);
	}
	let Some((iv, rest)) = blob.split_first_chunk::<16>() else {
		return Err(MyTsError::Decrypt);
	};
	let (ciphertext, hash) = rest.split_at(rest.len() - 64);
	let mut plain = ciphertext.to_vec();
	ctr::Ctr128LE::<aes::Aes256>::new(item_key.into(), iv.into()).apply_keystream(&mut plain);
	if Sha512::digest(&plain).as_slice() != hash {
		return Err(MyTsError::Decrypt);
	}
	Ok(plain)
}

/// The inverse of [`decrypt_item`], for tests.
#[cfg(test)]
pub(crate) fn encrypt_item(item_key: &[u8; 32], iv: [u8; 16], plain: &[u8]) -> Vec<u8> {
	let mut ct = plain.to_vec();
	ctr::Ctr128LE::<aes::Aes256>::new(item_key.into(), &iv.into()).apply_keystream(&mut ct);
	[&iv[..], &ct, Sha512::digest(plain).as_slice()].concat()
}

/// The inverse of [`unwrap_item_key`], for tests.
#[cfg(test)]
pub(crate) fn wrap_item_key(encryption_key: &[u8; 32], item_key: &[u8; 32]) -> Vec<u8> {
	let iv = [7u8; 12];
	let mut ct = *item_key;
	let tag = aes_gcm::Aes256Gcm::new(encryption_key.into())
		.encrypt_inout_detached(&iv.into(), b"", ct.as_mut_slice().into())
		.unwrap();
	[&[2u8][..], tag.as_slice(), &iv, &ct].concat()
}

/// The protobuf messages Teas uses, with only the fields it needs. Field numbers are the
/// official client's.
pub(crate) mod pb {
	#[derive(Clone, PartialEq, prost::Message)]
	pub struct LoginData {
		#[prost(string, tag = "1")]
		pub email: String,
		#[prost(string, tag = "2")]
		pub password: String,
		#[prost(bool, tag = "3")]
		pub skip_session: bool,
		/// `LoginOrigin`: 0 = client.
		#[prost(int32, tag = "4")]
		pub origin: i32,
		#[prost(int32, tag = "5")]
		pub sync_version: i32,
	}

	#[derive(Clone, PartialEq, prost::Message)]
	pub struct LoginSession {
		/// The item key, wrapped.
		#[prost(bytes = "vec", tag = "1")]
		pub key: Vec<u8>,
		#[prost(string, tag = "2")]
		pub session: String,
		#[prost(string, tag = "4")]
		pub uuid: String,
		/// `ErrorCommon`.
		#[prost(int32, tag = "5")]
		pub error: i32,
		#[prost(string, tag = "8")]
		pub username: String,
	}

	#[derive(Clone, PartialEq, prost::Message)]
	pub struct SyncRequest {
		#[prost(string, tag = "1")]
		pub session: String,
		#[prost(string, tag = "3")]
		pub globalversion: String,
		#[prost(int32, tag = "4")]
		pub sync_version: i32,
	}

	#[derive(Clone, PartialEq, prost::Message)]
	pub struct SyncReply {
		/// `SyncStatus`.
		#[prost(int32, tag = "1")]
		pub status: i32,
		#[prost(message, repeated, tag = "2")]
		pub classes: Vec<ItemClass>,
		#[prost(string, tag = "3")]
		pub globalversion: String,
	}

	#[derive(Clone, PartialEq, prost::Message)]
	pub struct ItemClass {
		/// `Item_Class`: 0 bookmark, 1 identity, 6 folder, …
		#[prost(int32, tag = "1")]
		pub itemclass: i32,
		#[prost(message, repeated, tag = "3")]
		pub detail: Vec<ItemDetail>,
	}

	#[derive(Clone, PartialEq, prost::Message)]
	pub struct ItemDetail {
		#[prost(string, tag = "1")]
		pub item_uuid: String,
		#[prost(bytes = "vec", tag = "3")]
		pub item_blob: Vec<u8>,
		/// Spelled `item_delte_on_server` by the official client.
		#[prost(bool, tag = "4")]
		pub deleted: bool,
	}

	/// `com.teamspeak.sync.proto.Item_Data` (proto2); `item_content` is a oneof, which on
	/// the wire is just whichever of the fields is present.
	#[derive(Clone, PartialEq, prost::Message)]
	pub struct ItemData {
		#[prost(string, optional, tag = "2")]
		pub item_uuid: Option<String>,
		/// 0 added, 1 changed, 2 deleted, 3 not touched.
		#[prost(int32, optional, tag = "4")]
		pub manipulated: Option<i32>,
		#[prost(uint32, optional, tag = "6")]
		pub item_type: Option<u32>,
		#[prost(string, optional, tag = "7")]
		pub parent: Option<String>,
		#[prost(string, optional, tag = "8")]
		pub sort_order: Option<String>,
		#[prost(message, optional, tag = "16")]
		pub bookmark: Option<BookmarkData>,
		#[prost(message, optional, tag = "17")]
		pub identity: Option<IdentityData>,
		#[prost(message, optional, tag = "22")]
		pub item_folder: Option<ItemFolder>,
	}

	#[derive(Clone, PartialEq, prost::Message)]
	pub struct BookmarkData {
		#[prost(string, optional, tag = "1")]
		pub name: Option<String>,
		#[prost(string, optional, tag = "2")]
		pub address: Option<String>,
		#[prost(uint32, optional, tag = "3")]
		pub port: Option<u32>,
		#[prost(string, optional, tag = "4")]
		pub nickname: Option<String>,
		#[prost(string, optional, tag = "6")]
		pub identity: Option<String>,
		#[prost(string, optional, tag = "7")]
		pub server_password: Option<String>,
		#[prost(string, optional, tag = "8")]
		pub default_channel: Option<String>,
		#[prost(string, optional, tag = "9")]
		pub default_channel_password: Option<String>,
		#[prost(string, optional, tag = "15")]
		pub server_uid: Option<String>,
	}

	#[derive(Clone, PartialEq, prost::Message)]
	pub struct IdentityData {
		#[prost(string, optional, tag = "1")]
		pub unique_identity: Option<String>,
		#[prost(string, optional, tag = "2")]
		pub id_name: Option<String>,
		#[prost(string, optional, tag = "3")]
		pub nickname: Option<String>,
		#[prost(bool, optional, tag = "5")]
		pub is_default: Option<bool>,
	}

	#[derive(Clone, PartialEq, prost::Message)]
	pub struct ItemFolder {
		#[prost(string, optional, tag = "1")]
		pub folder_name: Option<String>,
		/// The `Item_Class` the folder holds.
		#[prost(int32, optional, tag = "2")]
		pub folder_type: Option<i32>,
	}
}

const ERROR_SESSION_EXPIRED: i32 = 103;
const ERROR_SESSION_SERVER_OFFLINE: i32 = 104;
const ERROR_LOGIN_OK: i32 = 200;
const ERROR_LOGIN_OFFLINE: i32 = 201;
const ERROR_LOGIN_FAILED: i32 = 202;
const ERROR_LOGIN_EMAIL_PENDING: i32 = 203;

const SYNC_SESSION_EXPIRED: i32 = 102;
const SYNC_IN_SYNC: i32 = 300;
const SYNC_NOT_IN_SYNC: i32 = 301;

const CLASS_BOOKMARK: i32 = 0;
const CLASS_IDENTITY: i32 = 1;
const CLASS_FOLDER: i32 = 6;

/// The account after signing in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountInfo {
	pub username: String,
	pub uuid: String,
}

/// An identity kept in the account.
#[derive(Clone, PartialEq, Eq)]
pub struct CloudIdentity {
	/// Item uuid in the account.
	pub uuid: String,
	pub name: String,
	pub nickname: String,
	/// `<counter>V<key>`, as the official client writes it.
	pub key: String,
	/// The official client's default identity.
	pub default: bool,
}

impl fmt::Debug for CloudIdentity {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("CloudIdentity")
			.field("uuid", &self.uuid)
			.field("name", &self.name)
			.field("nickname", &self.nickname)
			.field("default", &self.default)
			.finish_non_exhaustive()
	}
}

/// A bookmark kept in the account.
#[derive(Clone, PartialEq, Eq)]
pub struct CloudBookmark {
	/// Item uuid in the account.
	pub uuid: String,
	pub name: String,
	/// Host, with `:port` when it is not the default.
	pub address: String,
	pub nickname: String,
	/// The identity it uses, as the official client names it (an identity's item uuid or
	/// name); empty for the default one.
	pub identity: String,
	pub server_password: String,
	/// Channel path like `Lobby/Sub`.
	pub default_channel: String,
	/// Folder path like `Games / Clan`; empty for none.
	pub folder: String,
}

impl fmt::Debug for CloudBookmark {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("CloudBookmark")
			.field("uuid", &self.uuid)
			.field("name", &self.name)
			.field("address", &self.address)
			.field("folder", &self.folder)
			.finish_non_exhaustive()
	}
}

/// Everything Teas reads from an account, in the account's order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CloudData {
	pub identities: Vec<CloudIdentity>,
	pub bookmarks: Vec<CloudBookmark>,
	/// Items that could not be decrypted or read.
	pub unreadable: usize,
}

/// A connection to myTeamSpeak. Cheap to create; needs a Tokio runtime to run in.
#[derive(Clone, Debug)]
pub struct MyTeamSpeak {
	base: String,
}

impl Default for MyTeamSpeak {
	fn default() -> Self {
		Self::new()
	}
}

impl MyTeamSpeak {
	pub fn new() -> Self {
		Self::with_base_url(API_URL)
	}

	/// Another server, for tests.
	pub fn with_base_url(base: &str) -> Self {
		Self { base: base.trim_end_matches('/').to_string() }
	}

	/// Sign in with what the user typed. On success the credentials can sync without the
	/// password from now on.
	pub async fn sign_in(&self, email: &str, password: &str) -> Result<(Credentials, AccountInfo)> {
		let mut creds = Credentials::derive(email, password);
		let info = self.login(&mut creds).await?;
		Ok((creds, info))
	}

	/// Read the account's identities and bookmarks. Reuses the stored session and signs in
	/// again when it has expired, so `creds` may change: store it again afterwards.
	pub async fn fetch(&self, creds: &mut Credentials) -> Result<(CloudData, AccountInfo)> {
		let mut info = None;
		if creds.session.is_none() || creds.item_key.is_none() {
			info = Some(self.login(creds).await?);
		}
		let reply = match self.request_items(creds).await {
			Err(MyTsError::SessionExpired) if info.is_none() => {
				info = Some(self.login(creds).await?);
				self.request_items(creds).await?
			}
			other => other?,
		};
		let item_key = creds.item_key.ok_or(MyTsError::Decrypt)?;
		let info =
			info.unwrap_or_else(|| AccountInfo { username: String::new(), uuid: String::new() });
		Ok((read_items(&item_key, &reply), info))
	}

	async fn login(&self, creds: &mut Credentials) -> Result<AccountInfo> {
		let reply: pb::LoginSession = self
			.call(
				"/authentication",
				"login",
				&pb::LoginData {
					email: creds.email.clone(),
					password: creds.login_password.clone(),
					skip_session: false,
					origin: 0,
					sync_version: SYNC_VERSION,
				},
			)
			.await?;
		match reply.error {
			ERROR_LOGIN_OK => {}
			ERROR_LOGIN_FAILED => return Err(MyTsError::WrongPassword),
			ERROR_LOGIN_EMAIL_PENDING => return Err(MyTsError::NotActivated),
			ERROR_LOGIN_OFFLINE | ERROR_SESSION_SERVER_OFFLINE => return Err(MyTsError::Offline),
			code => return Err(MyTsError::Refused(code)),
		}
		if reply.session.is_empty() {
			return Err(MyTsError::Protocol("no session after signing in".into()));
		}
		creds.item_key = Some(unwrap_item_key(&creds.encryption_key, &reply.key)?);
		creds.session = Some(reply.session);
		Ok(AccountInfo { username: reply.username, uuid: reply.uuid })
	}

	async fn request_items(&self, creds: &Credentials) -> Result<pb::SyncReply> {
		let reply: pb::SyncReply = self
			.call(
				"/synchronization",
				"requestServerItems",
				&pb::SyncRequest {
					session: creds.session.clone().unwrap_or_default(),
					globalversion: NO_VERSION.into(),
					sync_version: SYNC_VERSION,
				},
			)
			.await?;
		match reply.status {
			SYNC_IN_SYNC | SYNC_NOT_IN_SYNC => Ok(reply),
			SYNC_SESSION_EXPIRED | ERROR_SESSION_EXPIRED => Err(MyTsError::SessionExpired),
			status => Err(MyTsError::SyncRefused(status)),
		}
	}

	async fn call<Rep: Message + Default>(
		&self,
		service: &str,
		method: &str,
		request: &impl Message,
	) -> Result<Rep> {
		let mut body = Vec::with_capacity(1 + method.len() + request.encoded_len());
		body.push(method.len() as u8);
		body.extend_from_slice(method.as_bytes());
		request.encode(&mut body).expect("a Vec grows");
		// A client per call: it belongs to the runtime it was made in, and callers may use a
		// short-lived one each time.
		let http = reqwest::Client::builder()
			.user_agent(concat!("Teas/", env!("CARGO_PKG_VERSION")))
			.timeout(std::time::Duration::from_secs(30))
			.build()
			.map_err(|e| MyTsError::Http(e.to_string()))?;
		let response = http
			.post(format!("{}{service}", self.base))
			.header(reqwest::header::CONTENT_TYPE, "application/ts3cloud")
			.body(body)
			.send()
			.await
			.map_err(|e| MyTsError::Http(e.to_string()))?;
		let status = response.status();
		if !status.is_success() {
			return Err(MyTsError::Http(format!("{method}: HTTP {status}")));
		}
		let bytes = response.bytes().await.map_err(|e| MyTsError::Http(e.to_string()))?;
		Rep::decode(bytes.as_ref()).map_err(|e| MyTsError::Protocol(format!("{method}: {e}")))
	}
}

/// Decrypt and read the identities, bookmarks and bookmark folders of a sync reply.
fn read_items(item_key: &[u8; 32], reply: &pb::SyncReply) -> CloudData {
	let mut data = CloudData::default();
	let mut items: Vec<(i32, String, pb::ItemData)> = Vec::new();
	for class in &reply.classes {
		if !matches!(class.itemclass, CLASS_BOOKMARK | CLASS_IDENTITY | CLASS_FOLDER) {
			continue;
		}
		for detail in class.detail.iter().filter(|d| !d.deleted) {
			let item = decrypt_item(item_key, &detail.item_blob)
				.ok()
				.and_then(|plain| pb::ItemData::decode(plain.as_slice()).ok());
			match item {
				// Deleted locally but not yet on the server.
				Some(item) if item.manipulated == Some(2) => {}
				Some(item) => items.push((class.itemclass, detail.item_uuid.clone(), item)),
				None => data.unreadable += 1,
			}
		}
	}

	// Folders of bookmarks, by uuid: name and parent.
	let folders: HashMap<&str, (&str, &str)> = items
		.iter()
		.filter_map(|(_, uuid, item)| {
			let folder = item.item_folder.as_ref()?;
			(folder.folder_type.unwrap_or(0) == CLASS_BOOKMARK).then(|| {
				(
					uuid.as_str(),
					(
						folder.folder_name.as_deref().unwrap_or(""),
						item.parent.as_deref().unwrap_or(""),
					),
				)
			})
		})
		.collect();
	let folder_path = |parent: &str| {
		let mut names: Vec<&str> = Vec::new();
		let mut at = folders.get_key_value(parent).map(|(k, _)| *k);
		while let Some(key) = at {
			let (name, up) = folders[key];
			if names.len() > 16 {
				break;
			}
			names.push(name.trim());
			at = folders.get_key_value(up).map(|(k, _)| *k);
		}
		names.reverse();
		names.retain(|n| !n.is_empty());
		names.join(" / ")
	};
	// Folder order: by the folder's own place among its siblings.
	let folder_rank: HashMap<String, usize> = {
		let entries: Vec<(&str, &str, &str, String)> = items
			.iter()
			.filter(|(_, uuid, _)| folders.contains_key(uuid.as_str()))
			.map(|(_, uuid, item)| {
				(
					uuid.as_str(),
					item.parent.as_deref().unwrap_or(""),
					item.sort_order.as_deref().unwrap_or(""),
					folder_path(uuid),
				)
			})
			.collect();
		let mut ranked: Vec<String> = Vec::new();
		rank_tree("", &entries, &mut ranked);
		ranked.into_iter().enumerate().map(|(i, p)| (p, i)).collect()
	};

	let mut bookmarks: Vec<(&str, &str, &str, CloudBookmark)> = Vec::new();
	for (class, uuid, item) in &items {
		let uuid = item.item_uuid.clone().filter(|u| !u.is_empty()).unwrap_or_else(|| uuid.clone());
		match (*class, &item.identity, &item.bookmark) {
			(CLASS_IDENTITY, Some(i), _) => {
				let key = i.unique_identity.clone().unwrap_or_default();
				if key.is_empty() {
					data.unreadable += 1;
					continue;
				}
				data.identities.push(CloudIdentity {
					uuid,
					name: i.id_name.clone().unwrap_or_default(),
					nickname: i.nickname.clone().unwrap_or_default(),
					key,
					default: i.is_default.unwrap_or(false),
				});
			}
			(CLASS_BOOKMARK, _, Some(b)) => {
				let address = b.address.as_deref().unwrap_or("").trim();
				if address.is_empty() {
					data.unreadable += 1;
					continue;
				}
				let parent = item.parent.as_deref().unwrap_or("");
				bookmarks.push((
					parent,
					item.sort_order.as_deref().unwrap_or(""),
					item.item_uuid.as_deref().unwrap_or(""),
					CloudBookmark {
						uuid,
						name: b.name.clone().unwrap_or_default().trim().to_string(),
						address: with_port(address, b.port.unwrap_or(0)),
						nickname: b.nickname.clone().unwrap_or_default(),
						identity: b.identity.clone().unwrap_or_default(),
						server_password: b.server_password.clone().unwrap_or_default(),
						default_channel: b
							.default_channel
							.as_deref()
							.unwrap_or("")
							.trim()
							.trim_start_matches('/')
							.to_string(),
						folder: folder_path(parent),
					},
				));
			}
			_ => {}
		}
	}

	// Bookmarks without a folder first, then folder by folder; within one, in the order
	// the official client keeps them.
	// (rank, folder, members as (sort order, item uuid, bookmark))
	type Group<'a> = (usize, String, Vec<(&'a str, &'a str, CloudBookmark)>);
	let mut groups: Vec<Group<'_>> = Vec::new();
	for (_, sort, item_uuid, b) in bookmarks {
		let rank = if b.folder.is_empty() {
			0
		} else {
			1 + folder_rank.get(&b.folder).copied().unwrap_or(usize::MAX - 1)
		};
		match groups.iter_mut().find(|g| g.1 == b.folder) {
			Some(g) => g.2.push((sort, item_uuid, b)),
			None => groups.push((rank, b.folder.clone(), vec![(sort, item_uuid, b)])),
		}
	}
	groups.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
	for (_, _, members) in groups {
		let keys: Vec<(&str, &str, &str)> =
			members.iter().map(|(sort, uuid, b)| (*uuid, *sort, b.name.as_str())).collect();
		let order = sibling_order(&keys);
		let mut members: Vec<Option<CloudBookmark>> =
			members.into_iter().map(|(_, _, b)| Some(b)).collect();
		data.bookmarks.extend(order.into_iter().filter_map(|i| members[i].take()));
	}
	data
}

/// Folder paths in display order, depth first.
fn rank_tree(parent: &str, entries: &[(&str, &str, &str, String)], out: &mut Vec<String>) {
	let children: Vec<&(&str, &str, &str, String)> =
		entries.iter().filter(|e| e.1 == parent).collect();
	let keys: Vec<(&str, &str, &str)> = children.iter().map(|e| (e.0, e.2, e.3.as_str())).collect();
	for i in sibling_order(&keys) {
		if out.len() > entries.len() {
			return;
		}
		out.push(children[i].3.clone());
		rank_tree(children[i].0, entries, out);
	}
}

/// The order of sibling items given `(uuid, sort_order, name)`. What `sort_order` holds is
/// not documented: when every one names a sibling, it is read as "after that item"; else
/// items are sorted by it (as a number where it is one), then by name.
fn sibling_order(items: &[(&str, &str, &str)]) -> Vec<usize> {
	let is_sibling = |s: &str| items.iter().any(|(u, _, _)| !u.is_empty() && *u == s);
	let chained = items.iter().filter(|(_, s, _)| !s.is_empty()).count() > 0
		&& items.iter().all(|(_, s, _)| s.is_empty() || is_sibling(s));
	let mut order: Vec<usize> = Vec::with_capacity(items.len());
	if chained {
		let mut left: Vec<usize> = (0..items.len()).collect();
		// Heads: no predecessor.
		let mut heads: Vec<usize> =
			left.iter().copied().filter(|&i| items[i].1.is_empty()).collect();
		heads.sort_by_key(|&i| items[i].2);
		for head in heads {
			let mut cur = head;
			loop {
				if !left.contains(&cur) {
					break;
				}
				left.retain(|&i| i != cur);
				order.push(cur);
				match left.iter().copied().find(|&i| items[i].1 == items[cur].0) {
					Some(next) => cur = next,
					None => break,
				}
			}
		}
		// Cycles or broken chains: by name.
		left.sort_by_key(|&i| items[i].2);
		order.extend(left);
	} else {
		order.extend(0..items.len());
		order.sort_by(|&a, &b| {
			let (sa, sb) = (items[a].1, items[b].1);
			match (sa.parse::<f64>(), sb.parse::<f64>()) {
				(Ok(x), Ok(y)) => x.total_cmp(&y),
				_ => sa.cmp(sb),
			}
			.then_with(|| items[a].2.cmp(items[b].2))
		});
	}
	order
}

/// `host` with `:port` when the port is not TeamSpeak's default and the address has none.
fn with_port(address: &str, port: u32) -> String {
	if port == 0 || port == 9987 {
		return address.to_string();
	}
	let has_port = match address.strip_prefix('[') {
		Some(rest) => rest.contains("]:"),
		None => address.matches(':').count() == 1,
	};
	if has_port {
		address.to_string()
	} else if address.contains(':') && !address.starts_with('[') {
		format!("[{address}]:{port}")
	} else {
		format!("{address}:{port}")
	}
}

#[cfg(test)]
pub(crate) mod tests {
	use super::*;

	#[test]
	fn derives_keys_like_the_official_client() {
		let c = Credentials::derive(" Kai@Example.org ", "hunter2");
		assert_eq!(c.email, "Kai@Example.org");
		// 48 bytes in base64: 64 characters, as the client sends.
		assert_eq!(c.login_password.len(), 64);
		// The salt uses the lower-case address.
		assert_eq!(
			Credentials::derive("kai@example.org", "hunter2").login_password,
			c.login_password
		);
		assert_ne!(
			Credentials::derive("kai@example.org", "hunter3").login_password,
			c.login_password
		);

		// PBKDF2-HMAC-SHA512 itself, against values from Python's
		// hashlib.pbkdf2_hmac("sha512", b"pw", b"a@b.cts3Loginpw", 10000, 48) (and
		// b"a@b.cts3Encryptionpw", 32).
		let d = Credentials::derive("a@b.c", "pw");
		let raw = base64::engine::general_purpose::STANDARD.decode(&d.login_password).unwrap();
		assert_eq!(hex(&raw), LOGIN_VECTOR);
		assert_eq!(hex(&d.encryption_key), ENCRYPTION_VECTOR);
	}

	const LOGIN_VECTOR: &str = "3ce8be9c0bf09360877e22dc46167d89f0fe7f20eee25c3a5c81a7bdb4a2f75532ee551ed2712ece416b2c5fdd4a4a3b";
	const ENCRYPTION_VECTOR: &str =
		"53983f99dde1e5b74bf4f2c1dcd35120ac8b7d76bcc97cdc6e072c65e59162aa";

	#[test]
	fn credentials_round_trip_through_the_secret_store() {
		let mut c = Credentials::derive("kai@example.org", "pw");
		assert_eq!(Credentials::from_secret(&c.to_secret()), Some(c.clone()));
		c.item_key = Some([9; 32]);
		c.session = Some("abc".into());
		assert_eq!(Credentials::from_secret(&c.to_secret()), Some(c.clone()));
		assert!(!format!("{c:?}").contains("abc"));
		assert_eq!(Credentials::from_secret("nonsense"), None);
	}

	#[test]
	fn unwraps_keys_and_decrypts_items() {
		let enc = [1u8; 32];
		let item_key = [2u8; 32];
		let wrapped = wrap_item_key(&enc, &item_key);
		assert_eq!(wrapped.len(), 61);
		assert_eq!(unwrap_item_key(&enc, &wrapped).unwrap(), item_key);
		assert!(matches!(unwrap_item_key(&[3; 32], &wrapped), Err(MyTsError::Decrypt)));

		// Long enough that the counter carries out of the first byte.
		let plain: Vec<u8> = (0..5000u32).map(|i| (i % 251) as u8).collect();
		let mut iv = [0u8; 16];
		iv[0] = 0xff;
		let blob = encrypt_item(&item_key, iv, &plain);
		assert_eq!(decrypt_item(&item_key, &blob).unwrap(), plain);
		let mut broken = blob.clone();
		broken[20] ^= 1;
		assert!(decrypt_item(&item_key, &broken).is_err());
	}

	/// The counter block counts up little-endian from the IV, byte 0 first: the second
	/// block's keystream is AES(IV + 1) with the carry going to byte 1.
	#[test]
	fn counter_is_little_endian() {
		use aes::cipher::{BlockCipherEncrypt, KeyInit};
		let key = [5u8; 32];
		let mut iv = [0u8; 16];
		iv[0] = 0xff;
		let blob = encrypt_item(&key, iv, &[0u8; 32]);
		let keystream = &blob[16..48];
		let aes = aes::Aes256::new(&key.into());
		let mut second = [0u8; 16];
		second[1] = 1;
		let mut block = second.into();
		aes.encrypt_block(&mut block);
		assert_eq!(&keystream[16..], block.as_slice());
	}

	#[test]
	fn ports_and_addresses() {
		assert_eq!(with_port("ts.example", 9987), "ts.example");
		assert_eq!(with_port("ts.example", 0), "ts.example");
		assert_eq!(with_port("ts.example", 9000), "ts.example:9000");
		assert_eq!(with_port("ts.example:9001", 9000), "ts.example:9001");
		assert_eq!(with_port("2001:db8::1", 9000), "[2001:db8::1]:9000");
		assert_eq!(with_port("[2001:db8::1]:9001", 9000), "[2001:db8::1]:9001");
	}

	#[test]
	fn sibling_orders() {
		// Chained: each names the one before it.
		let items = [("c", "b", "C"), ("a", "", "A"), ("b", "a", "B")];
		assert_eq!(sibling_order(&items), [1, 2, 0]);
		// Numbers, then text.
		let items = [("x", "10", "X"), ("y", "9", "Y"), ("z", "9", "A")];
		assert_eq!(sibling_order(&items), [2, 1, 0]);
		// Nothing to go by: names.
		let items = [("x", "", "b"), ("y", "", "a")];
		assert_eq!(sibling_order(&items), [1, 0]);
	}

	/// An encrypted item as the account stores it.
	pub(crate) fn blob(item_key: &[u8; 32], item: &pb::ItemData) -> Vec<u8> {
		encrypt_item(item_key, [4; 16], &item.encode_to_vec())
	}

	pub(crate) fn identity_item(uuid: &str, name: &str, key: &str, default: bool) -> pb::ItemData {
		pb::ItemData {
			item_uuid: Some(uuid.into()),
			item_type: Some(1),
			identity: Some(pb::IdentityData {
				unique_identity: Some(key.into()),
				id_name: Some(name.into()),
				nickname: Some(format!("{name} nick")),
				is_default: Some(default),
			}),
			..Default::default()
		}
	}

	pub(crate) fn bookmark_item(
		uuid: &str,
		name: &str,
		address: &str,
		parent: &str,
		identity: &str,
	) -> pb::ItemData {
		pb::ItemData {
			item_uuid: Some(uuid.into()),
			item_type: Some(0),
			parent: Some(parent.into()),
			sort_order: Some(String::new()),
			bookmark: Some(pb::BookmarkData {
				name: Some(name.into()),
				address: Some(address.into()),
				port: Some(9987),
				nickname: Some("Kai".into()),
				identity: Some(identity.into()),
				server_password: Some(String::new()),
				default_channel: Some("/Lobby/Sub".into()),
				..Default::default()
			}),
			..Default::default()
		}
	}

	pub(crate) fn folder_item(uuid: &str, name: &str) -> pb::ItemData {
		pb::ItemData {
			item_uuid: Some(uuid.into()),
			item_type: Some(6),
			item_folder: Some(pb::ItemFolder {
				folder_name: Some(name.into()),
				folder_type: Some(0),
			}),
			..Default::default()
		}
	}

	pub(crate) fn reply(item_key: &[u8; 32], items: &[(i32, pb::ItemData)]) -> pb::SyncReply {
		let mut classes: Vec<pb::ItemClass> = Vec::new();
		for (class, item) in items {
			let detail = pb::ItemDetail {
				item_uuid: item.item_uuid.clone().unwrap_or_default(),
				item_blob: blob(item_key, item),
				deleted: false,
			};
			match classes.iter_mut().find(|c| c.itemclass == *class) {
				Some(c) => c.detail.push(detail),
				None => classes.push(pb::ItemClass { itemclass: *class, detail: vec![detail] }),
			}
		}
		pb::SyncReply { status: SYNC_NOT_IN_SYNC, classes, globalversion: "v1".into() }
	}

	#[test]
	fn reads_identities_bookmarks_and_folders() {
		let key = [8u8; 32];
		let mut deleted = bookmark_item("b9", "Gone", "gone.example", "", "");
		deleted.manipulated = Some(2);
		let mut ported = bookmark_item("b3", "Ported", "p.example", "", "");
		ported.bookmark.as_mut().unwrap().port = Some(10000);
		let mut r = reply(
			&key,
			&[
				(1, identity_item("i1", "Main", "12Vkey", true)),
				(6, folder_item("f1", "Friends")),
				(0, bookmark_item("b1", "Home", "home.example", "f1", "i1")),
				(0, ported),
				(0, deleted),
				(4, bookmark_item("x", "Add-on", "x", "", "")),
			],
		);
		r.classes[0].detail.push(pb::ItemDetail {
			item_uuid: "bad".into(),
			item_blob: vec![0; 100],
			deleted: false,
		});
		let data = read_items(&key, &r);
		assert_eq!(data.unreadable, 1);
		assert_eq!(data.identities.len(), 1);
		assert_eq!(
			(
				data.identities[0].name.as_str(),
				data.identities[0].key.as_str(),
				data.identities[0].default
			),
			("Main", "12Vkey", true)
		);
		let b: Vec<_> = data
			.bookmarks
			.iter()
			.map(|b| (b.name.as_str(), b.address.as_str(), b.folder.as_str()))
			.collect();
		assert_eq!(b, [("Ported", "p.example:10000", ""), ("Home", "home.example", "Friends")]);
		assert_eq!(data.bookmarks[1].default_channel, "Lobby/Sub");
		assert_eq!(data.bookmarks[1].identity, "i1");
	}

	/// One HTTP/1.1 exchange per connection: reads a request, answers with `respond`.
	pub(crate) async fn fake_server(
		respond: impl Fn(&str, &str, &[u8]) -> Vec<u8> + Send + Sync + 'static,
	) -> String {
		use tokio::io::{AsyncReadExt, AsyncWriteExt};
		let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
		let addr = listener.local_addr().unwrap();
		let respond = std::sync::Arc::new(respond);
		tokio::spawn(async move {
			loop {
				let Ok((mut sock, _)) = listener.accept().await else { return };
				let respond = respond.clone();
				tokio::spawn(async move {
					let mut buf = Vec::new();
					let mut chunk = [0u8; 4096];
					let (head_end, length) = loop {
						let n = sock.read(&mut chunk).await.unwrap();
						if n == 0 {
							return;
						}
						buf.extend_from_slice(&chunk[..n]);
						if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
							let head = String::from_utf8_lossy(&buf[..end]).to_lowercase();
							let length = head
								.lines()
								.find_map(|l| l.strip_prefix("content-length:"))
								.and_then(|v| v.trim().parse::<usize>().ok())
								.unwrap_or(0);
							break (end + 4, length);
						}
					};
					while buf.len() < head_end + length {
						let n = sock.read(&mut chunk).await.unwrap();
						if n == 0 {
							return;
						}
						buf.extend_from_slice(&chunk[..n]);
					}
					let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
					let path = head.split_whitespace().nth(1).unwrap_or("").to_string();
					let body = &buf[head_end..head_end + length];
					let name_len = body[0] as usize;
					let method = String::from_utf8_lossy(&body[1..1 + name_len]).to_string();
					let reply = respond(&path, &method, &body[1 + name_len..]);
					let header = format!(
						"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
						reply.len()
					);
					sock.write_all(header.as_bytes()).await.unwrap();
					sock.write_all(&reply).await.unwrap();
					sock.shutdown().await.ok();
				});
			}
		});
		format!("http://{addr}")
	}

	/// A fake account for `email` / `password` holding `items`. Counts logins.
	pub(crate) async fn fake_account(
		email: &'static str,
		password: &'static str,
		items: Vec<(i32, pb::ItemData)>,
	) -> (MyTeamSpeak, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
		use std::sync::atomic::{AtomicUsize, Ordering};
		let expected = Credentials::derive(email, password);
		let item_key = [6u8; 32];
		let wrapped = wrap_item_key(&expected.encryption_key, &item_key);
		let sync_reply = reply(&item_key, &items).encode_to_vec();
		let logins = std::sync::Arc::new(AtomicUsize::new(0));
		let counter = logins.clone();
		let base = fake_server(move |path, method, body| match (path, method) {
			("/authentication", "login") => {
				let req = pb::LoginData::decode(body).unwrap();
				let n = counter.fetch_add(1, Ordering::SeqCst) + 1;
				let ok = req.email.eq_ignore_ascii_case(&expected.email)
					&& req.password == expected.login_password;
				pb::LoginSession {
					key: if ok { wrapped.clone() } else { Vec::new() },
					session: if ok { format!("session-{n}") } else { String::new() },
					uuid: "account-uuid".into(),
					error: if ok { ERROR_LOGIN_OK } else { ERROR_LOGIN_FAILED },
					username: "kai".into(),
				}
				.encode_to_vec()
			}
			("/synchronization", "requestServerItems") => {
				let req = pb::SyncRequest::decode(body).unwrap();
				// Only the newest session is valid.
				let current = format!("session-{}", counter.load(Ordering::SeqCst));
				if req.session != current {
					pb::SyncReply { status: SYNC_SESSION_EXPIRED, ..Default::default() }
						.encode_to_vec()
				} else {
					sync_reply.clone()
				}
			}
			_ => Vec::new(),
		})
		.await;
		(MyTeamSpeak::with_base_url(&base), logins)
	}

	#[tokio::test]
	async fn signs_in_fetches_and_signs_in_again_when_the_session_expires() {
		use std::sync::atomic::Ordering;
		let (api, logins) = fake_account(
			"kai@example.org",
			"pw",
			vec![(1, identity_item("i1", "Main", "12Vkey", true))],
		)
		.await;
		assert!(matches!(
			api.sign_in("kai@example.org", "wrong").await,
			Err(MyTsError::WrongPassword)
		));
		let (mut creds, info) = api.sign_in("KAI@example.org", "pw").await.unwrap();
		assert_eq!(info.username, "kai");
		assert_eq!(logins.load(Ordering::SeqCst), 2);

		let (data, _) = api.fetch(&mut creds).await.unwrap();
		assert_eq!(data.identities.len(), 1);
		// The session was reused.
		assert_eq!(logins.load(Ordering::SeqCst), 2);

		// Stale session: signs in again with the stored hash, no password needed.
		let mut stale = Credentials::from_secret(&creds.to_secret()).unwrap();
		stale.session = Some("session-old".into());
		let (data, info) = api.fetch(&mut stale).await.unwrap();
		assert_eq!(data.identities[0].name, "Main");
		assert_eq!(info.username, "kai");
		assert_eq!(logins.load(Ordering::SeqCst), 3);
		assert_eq!(stale.session.as_deref(), Some("session-3"));
	}
}
