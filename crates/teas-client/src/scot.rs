//! Image sharing through a [scot](https://gitlab.com/4ch3los/scot) server.
//!
//! Uploads images over scot's HTTP API (`POST /api/upload`) authenticated with a bearer
//! API token, optionally encrypting them end-to-end (scot E2EE format v1) before upload so
//! the server only stores ciphertext and the key stays in the link's `#fragment`.
//!
//! The token can be pasted, or fetched with scot's device sign-in ([`start_device_login`],
//! [`wait_for_device_token`]): the user approves Teas in the browser. The flow is modelled on
//! RFC 8628, but with JSON request bodies.

use std::io::Read;
use std::path::Path;
use std::time::Duration;

use aes_gcm::aead::{Aead, AeadCore, KeyInit, OsRng, Payload};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use reqwest::Url;
use serde::Deserialize;

/// Leading bytes needed to sniff any image or video type scot accepts.
pub const SNIFF_LEN: usize = 512;

/// Header of scot end-to-end encrypted blobs (format v1): magic `"SCE"` and version `1`.
const E2EE_HEADER: &[u8; 4] = b"SCE\x01";
const E2EE_KEY_LEN: usize = 32;
const E2EE_NONCE_LEN: usize = 12;
const E2EE_OVERHEAD: usize = 4 + E2EE_NONCE_LEN + 16;

const TEST_TIMEOUT: Duration = Duration::from_secs(15);
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(120);

const NOT_SCOT: &str = "unexpected answer, is this the URL of a scot server?";

/// Errors talking to a scot server.
#[derive(Debug, thiserror::Error)]
pub enum ScotError {
	#[error("invalid scot server address")]
	InvalidServer,
	#[error("no scot API token configured")]
	MissingToken,
	#[error("unsupported file type")]
	UnsupportedType,
	#[error("API token was rejected by the server (401)")]
	Unauthorized,
	#[error("{message} ({status})")]
	Server { status: u16, message: String },
	#[error("could not reach the scot server: {0}")]
	Http(String),
	#[error("could not read the file: {0}")]
	Io(#[from] std::io::Error),
	#[error("could not encrypt the file: {0}")]
	Encryption(String),
	#[error("this server cannot sign in with the browser yet: update it, or use an API token")]
	SignInUnsupported,
	#[error("the sign-in was denied in the browser")]
	SignInDenied,
	#[error("the sign-in has expired, please try again")]
	SignInExpired,
}

/// A sign-in the user has to approve in the browser (`POST /api/device/code`).
///
/// Not `Debug`: `device_code` is a secret.
#[derive(Clone, Deserialize)]
pub struct DeviceLogin {
	/// Secret that fetches the token once the sign-in is approved.
	device_code: String,
	/// Shown both here and in the browser, for the user to compare.
	pub user_code: String,
	/// The approval page, for typing in by hand.
	pub verification_uri: String,
	/// The approval page with the code filled in.
	pub verification_uri_complete: String,
	/// Seconds until the sign-in expires.
	expires_in: u64,
	/// Seconds between polls.
	interval: u64,
}

/// Information about the token's scot account (`GET /api/me`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct ScotUser {
	pub username: String,
	pub display_name: String,
	pub base_url: String,
}

/// What scot returns for an uploaded file (`POST /api/upload`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct UploadedFile {
	pub id: i64,
	pub name: String,
	pub url: String,
	pub raw_url: String,
	pub content_type: String,
	pub size: i64,
	pub kind: String,
	pub encrypted: bool,
}

/// Per-upload options.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UploadOptions {
	/// Encrypt the file client-side before upload and append `#<key>` to the returned URL.
	pub encrypt: bool,
}

/// Normalize a scot server address from settings to `https://host` (preserving any path
/// prefix, without a trailing slash). `None` when empty or not an http(s) URL.
pub fn server_base(input: &str) -> Option<String> {
	let input = input.trim();
	if input.is_empty() {
		return None;
	}
	let with_scheme =
		if input.contains("://") { input.to_string() } else { format!("https://{input}") };
	let mut url = Url::parse(&with_scheme).ok()?;
	if !matches!(url.scheme(), "https" | "http") || url.host_str().is_none_or(str::is_empty) {
		return None;
	}
	url.set_query(None);
	url.set_fragment(None);
	let s: String = url.into();
	Some(s.trim_end_matches('/').to_string())
}

/// Detect the MIME type of an image or video scot accepts from its leading bytes, matching
/// scot's server-side `internal/media.Detect`.
pub fn detect_content_type(data: &[u8]) -> Option<&'static str> {
	if data.starts_with(b"\x89PNG\r\n\x1a\n") {
		return Some("image/png");
	}
	if data.starts_with(b"\xff\xd8\xff") {
		return Some("image/jpeg");
	}
	if data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a") {
		return Some("image/gif");
	}
	if data.len() >= 12 && &data[0..4] == b"RIFF" && &data[8..12] == b"WEBP" {
		return Some("image/webp");
	}
	if data.len() >= 26 && data.starts_with(b"BM") {
		return Some("image/bmp");
	}
	if data.starts_with(b"\x1a\x45\xdf\xa3") {
		return Some("video/webm");
	}
	if data.len() >= 12 && &data[4..8] == b"ftyp" {
		return detect_isobmff(data);
	}
	None
}

fn detect_isobmff(data: &[u8]) -> Option<&'static str> {
	let major = &data[8..12];
	if major == b"avif" || major == b"avis" {
		return Some("image/avif");
	}
	if major == b"qt  " {
		return Some("video/quicktime");
	}
	let box_size = u32::from_be_bytes([data[0], data[1], data[2], data[3]]) as usize;
	let limit = box_size.min(data.len());
	let mut brands = vec![major];
	let mut i = 16;
	while i + 4 <= limit {
		brands.push(&data[i..i + 4]);
		i += 4;
	}
	let has_any = |wanted: &[&[u8; 4]]| brands.iter().any(|b| wanted.iter().any(|w| *b == *w));
	if has_any(&[b"heic", b"heix", b"mif1", b"msf1"])
		&& !has_any(&[b"isom", b"mp41", b"mp42", b"avc1", b"iso2"])
	{
		return None;
	}
	Some("video/mp4")
}

/// Whether `data` starts with an image format scot accepts (PNG, JPEG, GIF, WebP, AVIF, BMP).
pub fn is_image(data: &[u8]) -> bool {
	detect_content_type(data).is_some_and(|ct| ct.starts_with("image/"))
}

/// The MIME type of the regular file at `path`, if it is an image or video scot accepts.
fn file_content_type(path: &Path) -> Option<&'static str> {
	if !std::fs::metadata(path).ok()?.is_file() {
		return None;
	}
	let mut buf = [0u8; SNIFF_LEN];
	let n = std::fs::File::open(path).ok()?.read(&mut buf).ok()?;
	detect_content_type(&buf[..n])
}

/// Whether `path` is a regular file whose contents start like an image scot accepts.
pub fn is_image_file(path: &Path) -> bool {
	file_content_type(path).is_some_and(|ct| ct.starts_with("image/"))
}

/// Whether `path` is a regular file whose contents start like an image or video scot accepts.
pub fn is_media_file(path: &Path) -> bool {
	file_content_type(path).is_some()
}

/// Chat message text that shares an uploaded link in TeamSpeak BBCode so it is clickable in
/// official TeamSpeak clients and renders inline in Teas (when link previews are enabled).
pub fn chat_message(url: &str) -> String {
	format!("[URL]{url}[/URL]")
}

/// Encrypt `plain` in scot's E2EE v1 format under a fresh random 256-bit key and 96-bit
/// nonce. Returns `(ciphertext_blob, base64url_key)`.
pub fn encrypt(plain: &[u8]) -> Result<(Vec<u8>, String), ScotError> {
	let key = Aes256Gcm::generate_key(&mut OsRng);
	let nonce = Aes256Gcm::generate_nonce(&mut OsRng);
	let key_bytes: [u8; E2EE_KEY_LEN] = key.into();
	let nonce_bytes: [u8; E2EE_NONCE_LEN] = nonce.into();
	let blob = seal(plain, &key_bytes, &nonce_bytes)?;
	Ok((blob, URL_SAFE_NO_PAD.encode(key_bytes)))
}

fn seal(
	plain: &[u8],
	key: &[u8; E2EE_KEY_LEN],
	nonce: &[u8; E2EE_NONCE_LEN],
) -> Result<Vec<u8>, ScotError> {
	let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(key));
	let ciphertext = cipher
		.encrypt(Nonce::from_slice(nonce), Payload { msg: plain, aad: E2EE_HEADER })
		.map_err(|_| ScotError::Encryption("AES-256-GCM encryption failed".into()))?;
	let mut blob = Vec::with_capacity(E2EE_HEADER.len() + E2EE_NONCE_LEN + ciphertext.len());
	blob.extend_from_slice(E2EE_HEADER);
	blob.extend_from_slice(nonce);
	blob.extend_from_slice(&ciphertext);
	Ok(blob)
}

/// Decrypt a scot E2EE v1 blob with the unpadded base64url key from the link `#fragment`.
pub fn decrypt(blob: &[u8], key_fragment: &str) -> Result<Vec<u8>, ScotError> {
	if blob.len() < E2EE_OVERHEAD || blob[..3] != E2EE_HEADER[..3] {
		return Err(ScotError::Encryption("not an encrypted scot file".into()));
	}
	if blob[3] != E2EE_HEADER[3] {
		return Err(ScotError::Encryption("unsupported encryption format version".into()));
	}
	let trimmed = key_fragment.trim().trim_start_matches('#').trim_end_matches('=');
	let key = URL_SAFE_NO_PAD
		.decode(trimmed)
		.ok()
		.filter(|k| k.len() == E2EE_KEY_LEN)
		.ok_or_else(|| ScotError::Encryption("invalid key".into()))?;
	let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(&key));
	let nonce = Nonce::from_slice(&blob[4..4 + E2EE_NONCE_LEN]);
	cipher
		.decrypt(nonce, Payload { msg: &blob[4 + E2EE_NONCE_LEN..], aad: &blob[..4] })
		.map_err(|_| ScotError::Encryption("wrong key or damaged file".into()))
}

fn sanitize_file_name(name: &str) -> String {
	let cleaned: String = name
		.chars()
		.map(|c| if c == '"' || c == '\\' || (c as u32) < 0x20 { '_' } else { c })
		.collect();
	if cleaned.is_empty() { "image".into() } else { cleaned }
}

fn random_boundary() -> String {
	let bytes: [u8; 16] = Aes256Gcm::generate_nonce(&mut OsRng)
		.into_iter()
		.chain(Aes256Gcm::generate_nonce(&mut OsRng).into_iter().take(4))
		.collect::<Vec<_>>()
		.try_into()
		.expect("16 bytes");
	let mut hex = String::with_capacity("teas-scot-".len() + 32);
	hex.push_str("teas-scot-");
	for b in bytes {
		use std::fmt::Write as _;
		let _ = write!(&mut hex, "{b:02x}");
	}
	hex
}

fn build_multipart(boundary: &str, file_name: &str, data: &[u8]) -> Vec<u8> {
	let safe_name = sanitize_file_name(file_name);
	let mut body = Vec::with_capacity(data.len() + 256);
	body.extend_from_slice(b"--");
	body.extend_from_slice(boundary.as_bytes());
	body.extend_from_slice(b"\r\nContent-Disposition: form-data; name=\"file\"; filename=\"");
	body.extend_from_slice(safe_name.as_bytes());
	body.extend_from_slice(b"\"\r\nContent-Type: application/octet-stream\r\n\r\n");
	body.extend_from_slice(data);
	body.extend_from_slice(b"\r\n--");
	body.extend_from_slice(boundary.as_bytes());
	body.extend_from_slice(b"--\r\n");
	body
}

fn http_client(timeout: Duration) -> Result<reqwest::Client, ScotError> {
	reqwest::Client::builder()
		.timeout(timeout)
		.user_agent("Teas")
		.build()
		.map_err(|e| ScotError::Http(e.to_string()))
}

async fn parse_response<T: serde::de::DeserializeOwned>(
	response: reqwest::Response,
) -> Result<T, ScotError> {
	let status = response.status();
	let content_type = response
		.headers()
		.get(reqwest::header::CONTENT_TYPE)
		.and_then(|v| v.to_str().ok())
		.unwrap_or_default()
		.to_ascii_lowercase();
	let bytes = response.bytes().await.map_err(|e| ScotError::Http(e.to_string()))?;

	if !status.is_success() {
		if status == reqwest::StatusCode::UNAUTHORIZED {
			return Err(ScotError::Unauthorized);
		}
		#[derive(Deserialize)]
		struct ApiError {
			error: Option<String>,
		}
		let mut message = serde_json::from_slice::<ApiError>(&bytes)
			.ok()
			.and_then(|e| e.error)
			.unwrap_or_default();
		if message.is_empty() {
			if status.is_redirection() || content_type.contains("text/html") {
				message = NOT_SCOT.into();
			} else {
				message = status.canonical_reason().unwrap_or("request failed").into();
			}
		}
		return Err(ScotError::Server { status: status.as_u16(), message });
	}

	serde_json::from_slice(&bytes)
		.map_err(|_| ScotError::Server { status: status.as_u16(), message: NOT_SCOT.into() })
}

/// POST a JSON body without a token, as the device sign-in endpoints want it.
async fn post_json<T: serde::de::DeserializeOwned>(
	http: &reqwest::Client,
	url: &str,
	body: serde_json::Value,
) -> Result<T, ScotError> {
	let response = http
		.post(url)
		.header(reqwest::header::ACCEPT, "application/json")
		.header(reqwest::header::CONTENT_TYPE, "application/json")
		.body(body.to_string())
		.send()
		.await
		.map_err(|e| ScotError::Http(e.to_string()))?;
	parse_response(response).await
}

/// Begin a browser sign-in. `name` is how Teas appears on the approval page and in the
/// account's list of API tokens.
pub async fn start_device_login(server: &str, name: &str) -> Result<DeviceLogin, ScotError> {
	let base = server_base(server).ok_or(ScotError::InvalidServer)?;
	let http = http_client(TEST_TIMEOUT)?;
	let body = serde_json::json!({ "name": name });
	let login: DeviceLogin =
		post_json(&http, &format!("{base}/api/device/code"), body).await.map_err(|e| match e {
			// How scot answers for API routes it does not have.
			ScotError::Server { status: 404, message } if message == "not found" => {
				ScotError::SignInUnsupported
			}
			e => e,
		})?;
	let is_web = |url: &str| {
		Url::parse(url).is_ok_and(|u| matches!(u.scheme(), "https" | "http") && u.has_host())
	};
	if login.device_code.is_empty()
		|| login.user_code.is_empty()
		|| !is_web(&login.verification_uri)
		|| !is_web(&login.verification_uri_complete)
	{
		return Err(ScotError::Server { status: 200, message: NOT_SCOT.into() });
	}
	Ok(login)
}

/// Poll until the user has approved or denied `login` in the browser, and return the new API
/// token. Network and server errors are retried until the sign-in expires; drop the future to
/// stop waiting.
pub async fn wait_for_device_token(server: &str, login: &DeviceLogin) -> Result<String, ScotError> {
	#[derive(Deserialize)]
	struct Token {
		access_token: String,
	}

	let base = server_base(server).ok_or(ScotError::InvalidServer)?;
	let url = format!("{base}/api/device/token");
	let http = http_client(TEST_TIMEOUT)?;
	let interval = Duration::from_secs(login.interval.clamp(1, 60));
	let lifetime = Duration::from_secs(login.expires_in.min(3600));
	let poll = async {
		loop {
			tokio::time::sleep(interval).await;
			let body = serde_json::json!({ "device_code": login.device_code });
			match post_json::<Token>(&http, &url, body).await {
				Ok(t) if !t.access_token.is_empty() => return Ok(t.access_token),
				Ok(_) => {
					return Err(ScotError::Server {
						status: 200,
						message: "the scot server did not return a token".into(),
					});
				}
				Err(ScotError::Server { status: 400, message }) => match message.as_str() {
					"authorization_pending" => {}
					"access_denied" => return Err(ScotError::SignInDenied),
					"expired_token" => return Err(ScotError::SignInExpired),
					_ => return Err(ScotError::Server { status: 400, message }),
				},
				Err(e) => tracing::debug!(%e, "scot sign-in poll failed, trying again"),
			}
		}
	};
	tokio::time::timeout(lifetime, poll).await.unwrap_or(Err(ScotError::SignInExpired))
}

fn check_config(server: &str, token: &str) -> Result<(String, String), ScotError> {
	let base = server_base(server).ok_or(ScotError::InvalidServer)?;
	let token = token.trim().to_string();
	if token.is_empty() {
		return Err(ScotError::MissingToken);
	}
	Ok((base, token))
}

/// Verify the server URL and API token against `GET /api/me`.
pub async fn test_connection(server: &str, token: &str) -> Result<ScotUser, ScotError> {
	let (base, token) = check_config(server, token)?;
	let http = http_client(TEST_TIMEOUT)?;
	let response = http
		.get(format!("{base}/api/me"))
		.header(reqwest::header::AUTHORIZATION, format!("Bearer {token}"))
		.header(reqwest::header::ACCEPT, "application/json")
		.send()
		.await
		.map_err(|e| ScotError::Http(e.to_string()))?;
	parse_response(response).await
}

/// Upload raw file bytes to scot (`POST /api/upload`).
pub async fn upload_bytes(
	server: &str,
	token: &str,
	file_name: &str,
	data: Vec<u8>,
	options: UploadOptions,
) -> Result<UploadedFile, ScotError> {
	let (base, token) = check_config(server, token)?;
	let mut url =
		Url::parse(&format!("{base}/api/upload")).map_err(|_| ScotError::InvalidServer)?;

	let (payload, key_fragment) = if options.encrypt {
		let content_type = detect_content_type(&data).ok_or(ScotError::UnsupportedType)?;
		let (blob, key) = encrypt(&data)?;
		url.query_pairs_mut()
			.append_pair("encrypted", "1")
			.append_pair("content_type", content_type);
		(blob, Some(key))
	} else {
		(data, None)
	};

	let boundary = random_boundary();
	let body = build_multipart(&boundary, file_name, &payload);
	let http = http_client(UPLOAD_TIMEOUT)?;
	let response = http
		.post(url)
		.header(reqwest::header::AUTHORIZATION, format!("Bearer {token}"))
		.header(reqwest::header::ACCEPT, "application/json")
		.header(reqwest::header::CONTENT_TYPE, format!("multipart/form-data; boundary={boundary}"))
		.body(body)
		.send()
		.await
		.map_err(|e| ScotError::Http(e.to_string()))?;

	let mut uploaded: UploadedFile = parse_response(response).await?;
	if uploaded.url.is_empty() {
		return Err(ScotError::Server {
			status: 200,
			message: "the scot server did not return a URL".into(),
		});
	}
	if let Some(key) = key_fragment {
		if !uploaded.encrypted {
			return Err(ScotError::Server {
				status: 200,
				message: "the server did not store the file as encrypted (too old?)".into(),
			});
		}
		uploaded.url = format!("{}#{key}", uploaded.url);
	}
	Ok(uploaded)
}

/// Read `path` and upload it to scot.
pub async fn upload_file(
	server: &str,
	token: &str,
	path: &Path,
	options: UploadOptions,
) -> Result<UploadedFile, ScotError> {
	let data = tokio::fs::read(path).await?;
	let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
	upload_bytes(server, token, &name, data, options).await
}

#[cfg(test)]
mod tests {
	use base64::engine::general_purpose::STANDARD;
	use tokio::io::{AsyncReadExt, AsyncWriteExt};
	use tokio::net::TcpListener;

	use super::*;

	#[test]
	fn server_addresses() {
		assert_eq!(server_base("scot.example.com").as_deref(), Some("https://scot.example.com"));
		assert_eq!(
			server_base(" https://scot.example.com/sub/?x=1#y ").as_deref(),
			Some("https://scot.example.com/sub")
		);
		assert_eq!(server_base("http://127.0.0.1:8080/").as_deref(), Some("http://127.0.0.1:8080"));
		assert_eq!(server_base(""), None);
		assert_eq!(server_base("   "), None);
		assert_eq!(server_base("ftp://scot.example.com"), None);
		assert_eq!(server_base("https://"), None);
	}

	#[test]
	fn detects_supported_media_types() {
		assert_eq!(detect_content_type(b"\x89PNG\r\n\x1a\nrest"), Some("image/png"));
		assert_eq!(detect_content_type(b"\xff\xd8\xff\xe0rest"), Some("image/jpeg"));
		assert_eq!(detect_content_type(b"GIF87arest"), Some("image/gif"));
		assert_eq!(detect_content_type(b"GIF89arest"), Some("image/gif"));
		assert_eq!(detect_content_type(b"RIFF\x00\x00\x00\x00WEBPVP8 "), Some("image/webp"));
		let mut bmp = vec![0u8; 26];
		bmp[0] = b'B';
		bmp[1] = b'M';
		assert_eq!(detect_content_type(&bmp), Some("image/bmp"));
		assert_eq!(
			detect_content_type(b"\x00\x00\x00\x14ftypavif\x00\x00\x00\x00avif"),
			Some("image/avif")
		);
		assert_eq!(
			detect_content_type(b"\x00\x00\x00\x14ftypqt  \x00\x00\x00\x00qt  "),
			Some("video/quicktime")
		);
		assert_eq!(
			detect_content_type(b"\x00\x00\x00\x14ftypisom\x00\x00\x00\x00isom"),
			Some("video/mp4")
		);
		assert_eq!(detect_content_type(b"\x1a\x45\xdf\xa3rest"), Some("video/webm"));
		// HEIC is rejected by scot.
		assert_eq!(detect_content_type(b"\x00\x00\x00\x18ftypheic\x00\x00\x00\x00mif1heic"), None);
		assert_eq!(detect_content_type(b"plain text file"), None);

		assert!(is_image(b"\x89PNG\r\n\x1a\n"));
		assert!(is_image(b"GIF89a"));
		assert!(!is_image(b"\x1a\x45\xdf\xa3"));
		assert!(!is_image(b"hello"));
	}

	#[test]
	fn e2ee_matches_scot_test_vector() {
		// Official test vector from gitlab.com/4ch3los/scot:
		// client/internal/e2ee/testdata/vector.json
		let key_b64 = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8";
		let nonce_b64 = "oKGio6Slpqeoqaqr";
		let plain_b64 = "c2NvdCBlbmQtdG8tZW5kIGVuY3J5cHRpb24gdGVzdCB2ZWN0b3Ig8J+Ukgo=";
		let expected_blob_b64 = "U0NFAaChoqOkpaanqKmqq5V7E1llrmzbTxHo/mIUpP4Vwjpi68c2BfNgBvIa2AEhpBMki8BQc83ACJbCi01Aaj/I8Zy/l/CKxI4OiA==";

		let key: [u8; 32] = URL_SAFE_NO_PAD.decode(key_b64).unwrap().try_into().unwrap();
		let nonce: [u8; 12] = STANDARD.decode(nonce_b64).unwrap().try_into().unwrap();
		let plain = STANDARD.decode(plain_b64).unwrap();
		let expected_blob = STANDARD.decode(expected_blob_b64).unwrap();

		let sealed = seal(&plain, &key, &nonce).unwrap();
		assert_eq!(sealed, expected_blob);
		assert_eq!(decrypt(&sealed, key_b64).unwrap(), plain);
		assert_eq!(decrypt(&sealed, &format!("#{key_b64}")).unwrap(), plain);

		// Random round-trip.
		let (blob, key_str) = encrypt(b"hello scot").unwrap();
		assert_eq!(key_str.len(), 43);
		assert_eq!(decrypt(&blob, &key_str).unwrap(), b"hello scot");
	}

	#[test]
	fn multipart_sanitizes_filename() {
		let body = build_multipart("bound123", "my \"shot\"\n.png", b"PNGDATA");
		let text = String::from_utf8(body).unwrap();
		assert!(text.starts_with("--bound123\r\n"));
		assert!(text.contains("filename=\"my _shot__.png\""));
		assert!(text.contains("\r\n\r\nPNGDATA\r\n--bound123--\r\n"));
	}

	async fn serve_once(response: &'static str) -> (String, tokio::task::JoinHandle<Vec<u8>>) {
		let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
		let addr = listener.local_addr().unwrap();
		let handle = tokio::spawn(async move {
			let (mut sock, _) = listener.accept().await.unwrap();
			let mut req = Vec::new();
			let mut buf = [0u8; 4096];
			// Read headers and full Content-Length body if present.
			let mut expected_total = None;
			loop {
				let n = sock.read(&mut buf).await.unwrap();
				if n == 0 {
					break;
				}
				req.extend_from_slice(&buf[..n]);
				if expected_total.is_none()
					&& let Some(pos) = req.windows(4).position(|w| w == b"\r\n\r\n")
				{
					let header_end = pos + 4;
					let headers = String::from_utf8_lossy(&req[..header_end]);
					let cl = headers
						.lines()
						.find_map(|l| {
							let (k, v) = l.split_once(':')?;
							k.eq_ignore_ascii_case("content-length")
								.then(|| v.trim().parse::<usize>().ok())
								.flatten()
						})
						.unwrap_or(0);
					expected_total = Some(header_end + cl);
				}
				if let Some(total) = expected_total
					&& req.len() >= total
				{
					break;
				}
			}
			sock.write_all(response.as_bytes()).await.unwrap();
			sock.shutdown().await.unwrap();
			req
		});
		(format!("http://{addr}"), handle)
	}

	#[tokio::test]
	async fn test_connection_success_and_unauthorized() {
		let resp = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n\
			{\"username\":\"alice\",\"display_name\":\"Alice\",\"base_url\":\"https://img.example.org\"}";
		let (base, req_task) = serve_once(resp).await;
		let user = test_connection(&base, "scot_secret123").await.unwrap();
		assert_eq!(user.username, "alice");
		let raw_req = String::from_utf8(req_task.await.unwrap()).unwrap();
		assert!(raw_req.starts_with("GET /api/me HTTP/1.1\r\n"));
		assert!(raw_req.to_ascii_lowercase().contains("authorization: bearer scot_secret123"));

		let unauth = "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n\
			{\"error\":\"unauthorized\"}";
		let (base, _) = serve_once(unauth).await;
		assert!(matches!(test_connection(&base, "bad").await, Err(ScotError::Unauthorized)));
	}

	fn json_response(status: &str, body: &str) -> &'static str {
		format!(
			"HTTP/1.1 {status}\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{body}"
		)
		.leak()
	}

	fn device_login(expires_in: u64) -> DeviceLogin {
		DeviceLogin {
			device_code: "secret".into(),
			user_code: "BCDF-GHJK".into(),
			verification_uri: "https://x/device".into(),
			verification_uri_complete: "https://x/device?code=BCDF-GHJK".into(),
			expires_in,
			interval: 1,
		}
	}

	/// Answer one connection after another, then stop listening.
	async fn serve_all(answers: Vec<&'static str>) -> String {
		let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
		let addr = listener.local_addr().unwrap();
		tokio::spawn(async move {
			for answer in answers {
				let (mut sock, _) = listener.accept().await.unwrap();
				let mut req = Vec::new();
				let mut buf = [0u8; 4096];
				while !req.ends_with(br#"{"device_code":"secret"}"#) {
					let n = sock.read(&mut buf).await.unwrap();
					assert_ne!(n, 0, "unexpected request: {}", String::from_utf8_lossy(&req));
					req.extend_from_slice(&buf[..n]);
				}
				assert!(req.starts_with(b"POST /api/device/token HTTP/1.1\r\n"));
				sock.write_all(answer.as_bytes()).await.unwrap();
				sock.shutdown().await.unwrap();
			}
		});
		format!("http://{addr}")
	}

	#[tokio::test]
	async fn device_login_starts() {
		let ok = json_response(
			"200 OK",
			r#"{"device_code":"secret","user_code":"BCDF-GHJK","verification_uri":"https://x/device","verification_uri_complete":"https://x/device?code=BCDF-GHJK","expires_in":600,"interval":2}"#,
		);
		let (base, req_task) = serve_once(ok).await;
		let login = start_device_login(&base, "Teas on laptop").await.unwrap();
		assert_eq!(login.user_code, "BCDF-GHJK");
		assert_eq!(login.verification_uri_complete, "https://x/device?code=BCDF-GHJK");
		let req = String::from_utf8(req_task.await.unwrap()).unwrap();
		assert!(req.starts_with("POST /api/device/code HTTP/1.1\r\n"));
		assert!(req.ends_with(r#"{"name":"Teas on laptop"}"#));
		assert!(!req.to_ascii_lowercase().contains("authorization:"));
	}

	#[tokio::test]
	async fn device_login_rejects_old_servers_and_odd_links() {
		let (base, _) =
			serve_once(json_response("404 Not Found", r#"{"error":"not found"}"#)).await;
		assert!(matches!(
			start_device_login(&base, "Teas").await,
			Err(ScotError::SignInUnsupported)
		));

		let odd = json_response(
			"200 OK",
			r#"{"device_code":"secret","user_code":"BCDF-GHJK","verification_uri":"file:///etc","verification_uri_complete":"file:///etc","expires_in":600,"interval":2}"#,
		);
		let (base, _) = serve_once(odd).await;
		assert!(matches!(
			start_device_login(&base, "Teas").await,
			Err(ScotError::Server { status: 200, .. })
		));
	}

	#[tokio::test]
	async fn device_token_survives_pending_and_outages() {
		let base = serve_all(vec![
			json_response("400 Bad Request", r#"{"error":"authorization_pending"}"#),
			json_response("502 Bad Gateway", ""),
			json_response("200 OK", r#"{"access_token":"scot_new","token_type":"Bearer"}"#),
		])
		.await;
		assert_eq!(wait_for_device_token(&base, &device_login(60)).await.unwrap(), "scot_new");
	}

	#[tokio::test]
	async fn device_token_denied_and_expired() {
		let denied = json_response("400 Bad Request", r#"{"error":"access_denied"}"#);
		let base = serve_all(vec![denied]).await;
		let res = wait_for_device_token(&base, &device_login(60)).await;
		assert!(matches!(res, Err(ScotError::SignInDenied)));

		let expired = json_response("400 Bad Request", r#"{"error":"expired_token"}"#);
		let base = serve_all(vec![expired]).await;
		let res = wait_for_device_token(&base, &device_login(60)).await;
		assert!(matches!(res, Err(ScotError::SignInExpired)));

		// The server is gone: give up when the sign-in has run out.
		let base = serve_all(vec![]).await;
		let res = wait_for_device_token(&base, &device_login(1)).await;
		assert!(matches!(res, Err(ScotError::SignInExpired)));
	}

	#[tokio::test]
	async fn upload_plain_and_encrypted() {
		let png = b"\x89PNG\r\n\x1a\nfake-png-bytes".to_vec();

		let ok_plain = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n\
			{\"id\":7,\"name\":\"abc.png\",\"url\":\"https://scot.example.com/u/alice/abc.png\",\"encrypted\":false}";
		let (base, req_task) = serve_once(ok_plain).await;
		let res =
			upload_bytes(&base, "scot_tok", "shot.png", png.clone(), UploadOptions::default())
				.await
				.unwrap();
		assert_eq!(res.url, "https://scot.example.com/u/alice/abc.png");
		let raw = req_task.await.unwrap();
		let head = String::from_utf8_lossy(&raw);
		assert!(head.starts_with("POST /api/upload HTTP/1.1\r\n"));
		assert!(head.contains("filename=\"shot.png\""));
		assert!(raw.windows(png.len()).any(|w| w == png.as_slice()));

		let ok_enc = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n\
			{\"id\":8,\"name\":\"def.png\",\"url\":\"https://scot.example.com/u/alice/def.png\",\"encrypted\":true}";
		let (base, req_task) = serve_once(ok_enc).await;
		let res = upload_bytes(
			&base,
			"scot_tok",
			"shot.png",
			png.clone(),
			UploadOptions { encrypt: true },
		)
		.await
		.unwrap();
		let (url_part, key) = res.url.split_once('#').expect("key fragment");
		assert_eq!(url_part, "https://scot.example.com/u/alice/def.png");
		assert_eq!(key.len(), 43);

		let raw = req_task.await.unwrap();
		let head_end = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
		let req_line = String::from_utf8_lossy(&raw[..head_end]);
		assert!(
			req_line.contains("POST /api/upload?encrypted=1&content_type=image%2Fpng HTTP/1.1")
		);
		// Extract the encrypted blob from the multipart body and verify it decrypts to `png`.
		let body = &raw[head_end + 4..];
		let part_start = body.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
		let part_end =
			body[part_start..].windows(4).position(|w| w == b"\r\n--").unwrap() + part_start;
		assert_eq!(decrypt(&body[part_start..part_end], key).unwrap(), png);
	}
}
