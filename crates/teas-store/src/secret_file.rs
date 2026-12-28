//! Secrets in an encrypted file, for systems without a usable keychain (plan, section 4,
//! "Secrets": "an encrypted-file fallback where none exists").
//!
//! The file holds all secrets as one TOML table, encrypted with XChaCha20-Poly1305 under a
//! 32-byte key. Every write uses a fresh random nonce and replaces the file atomically.
//!
//! [`EncryptedFileSecrets::open_in`] keeps the key in a second file next to it, readable by
//! the user only, created at random on first use (the project owner's choice over a
//! passphrase: no prompt). That protects against the secrets showing up in plain text, not
//! against someone who can read the user's files: whoever has both files has the secrets.
//!
//! File layout: `TEASSEC1` (8 bytes, also authenticated) ‖ nonce (24 bytes) ‖ ciphertext.

use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use chacha20poly1305::XChaCha20Poly1305;
use chacha20poly1305::aead::{Aead, Generate, KeyInit, Payload};

use crate::secrets::{SecretKey, SecretStore};
use crate::{Error, Result};

const MAGIC: &[u8; 8] = b"TEASSEC1";
const NONCE_LEN: usize = 24;
const SECRETS_FILE: &str = "secrets.bin";
const KEY_FILE: &str = "secrets.key";

pub struct EncryptedFileSecrets {
	path: PathBuf,
	cipher: XChaCha20Poly1305,
	secrets: Mutex<HashMap<String, String>>,
}

impl EncryptedFileSecrets {
	/// Open the file at `path`, or start empty if it does not exist yet. Fails if the file
	/// exists but `key` does not decrypt it (wrong key, damaged or not a secrets file).
	pub fn open(path: impl Into<PathBuf>, key: &[u8; 32]) -> Result<Self> {
		let path = path.into();
		let cipher = XChaCha20Poly1305::new(key.into());
		let secrets = match fs::read(&path) {
			Ok(data) => decrypt(&cipher, &data)?,
			Err(e) if e.kind() == std::io::ErrorKind::NotFound => HashMap::new(),
			Err(e) => return Err(e.into()),
		};
		Ok(Self { path, cipher, secrets: Mutex::new(secrets) })
	}

	/// `secrets.bin` in `dir`, with its key in `secrets.key` (created on first use).
	pub fn open_in(dir: &Path) -> Result<Self> {
		fs::create_dir_all(dir)?;
		let key = machine_key(&dir.join(KEY_FILE))?;
		Self::open(dir.join(SECRETS_FILE), &key)
	}

	fn save(&self, secrets: &HashMap<String, String>) -> Result<()> {
		let plain = toml::to_string(secrets)
			.map_err(|e| Error::Secret(format!("could not write the secrets file: {e}")))?;
		let nonce = <[u8; NONCE_LEN]>::generate();
		let sealed = self
			.cipher
			.encrypt(&nonce.into(), Payload { msg: plain.as_bytes(), aad: MAGIC })
			.map_err(|_| Error::Secret("could not encrypt the secrets file".into()))?;
		let mut data = Vec::with_capacity(MAGIC.len() + NONCE_LEN + sealed.len());
		data.extend_from_slice(MAGIC);
		data.extend_from_slice(&nonce);
		data.extend_from_slice(&sealed);
		write_atomically(&self.path, &data)
	}
}

impl SecretStore for EncryptedFileSecrets {
	fn get(&self, key: &SecretKey) -> Result<Option<String>> {
		Ok(self.secrets.lock().unwrap().get(&key.account()).cloned())
	}

	fn set(&self, key: &SecretKey, value: &str) -> Result<()> {
		let mut secrets = self.secrets.lock().unwrap();
		let old = secrets.insert(key.account(), value.to_owned());
		if let Err(e) = self.save(&secrets) {
			// Keep memory and file in step.
			match old {
				Some(v) => secrets.insert(key.account(), v),
				None => secrets.remove(&key.account()),
			};
			return Err(e);
		}
		Ok(())
	}

	fn delete(&self, key: &SecretKey) -> Result<()> {
		let mut secrets = self.secrets.lock().unwrap();
		let Some(old) = secrets.remove(&key.account()) else { return Ok(()) };
		if let Err(e) = self.save(&secrets) {
			secrets.insert(key.account(), old);
			return Err(e);
		}
		Ok(())
	}
}

fn decrypt(cipher: &XChaCha20Poly1305, data: &[u8]) -> Result<HashMap<String, String>> {
	let invalid = || Error::Secret("the secrets file cannot be decrypted with this key".into());
	if data.len() < MAGIC.len() + NONCE_LEN || &data[..MAGIC.len()] != MAGIC {
		return Err(Error::Secret("not a Teas secrets file".into()));
	}
	let (nonce, sealed) =
		data[MAGIC.len()..].split_first_chunk::<NONCE_LEN>().ok_or_else(invalid)?;
	let plain =
		cipher.decrypt(nonce.into(), Payload { msg: sealed, aad: MAGIC }).map_err(|_| invalid())?;
	let text = String::from_utf8(plain).map_err(|_| invalid())?;
	toml::from_str(&text).map_err(|e| Error::Secret(format!("damaged secrets file: {e}")))
}

/// Read the key file, or create it with a random key if it does not exist.
fn machine_key(path: &Path) -> Result<[u8; 32]> {
	let mut options = fs::OpenOptions::new();
	options.write(true).create_new(true);
	#[cfg(unix)]
	{
		use std::os::unix::fs::OpenOptionsExt;
		options.mode(0o600);
	}
	match options.open(path) {
		Ok(mut file) => {
			let key = <[u8; 32]>::generate();
			file.write_all(&key)?;
			file.sync_all()?;
			Ok(key)
		}
		// Exists already (possibly created a moment ago by another process).
		Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => fs::read(path)?
			.try_into()
			.map_err(|_| Error::Secret(format!("{} is not a Teas key file", path.display()))),
		Err(e) => Err(e.into()),
	}
}

/// Write to a temporary file next to `path`, readable by the owner only, then rename it
/// over `path`, so a crash never leaves a half-written file.
fn write_atomically(path: &Path, data: &[u8]) -> Result<()> {
	let dir = path.parent().unwrap_or(Path::new("."));
	fs::create_dir_all(dir)?;
	let tmp = path.with_extension("tmp");
	{
		let mut options = fs::OpenOptions::new();
		options.write(true).create(true).truncate(true);
		#[cfg(unix)]
		{
			use std::os::unix::fs::OpenOptionsExt;
			options.mode(0o600);
		}
		let mut file = options.open(&tmp)?;
		file.write_all(data)?;
		file.sync_all()?;
	}
	fs::rename(&tmp, path)?;
	Ok(())
}

#[cfg(test)]
mod tests {
	use super::*;

	const KEY: [u8; 32] = [7; 32];

	fn identity(n: i64) -> SecretKey {
		SecretKey::Identity(n)
	}

	#[test]
	fn survives_reopening() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("secrets.bin");
		{
			let s = EncryptedFileSecrets::open(&path, &KEY).unwrap();
			assert_eq!(s.get(&identity(1)).unwrap(), None);
			s.set(&identity(1), "123Vkey").unwrap();
			s.set(&SecretKey::ServerPassword(4), "pw with spaces = and \"quotes\"").unwrap();
			s.set(&identity(2), "gone soon").unwrap();
			s.delete(&identity(2)).unwrap();
		}
		let s = EncryptedFileSecrets::open(&path, &KEY).unwrap();
		assert_eq!(s.get(&identity(1)).unwrap().as_deref(), Some("123Vkey"));
		assert_eq!(
			s.get(&SecretKey::ServerPassword(4)).unwrap().as_deref(),
			Some("pw with spaces = and \"quotes\"")
		);
		assert_eq!(s.get(&identity(2)).unwrap(), None);
	}

	#[test]
	fn file_is_encrypted_and_private() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("secrets.bin");
		let s = EncryptedFileSecrets::open(&path, &KEY).unwrap();
		s.set(&identity(1), "very-secret-value").unwrap();
		let first = fs::read(&path).unwrap();
		assert!(first.starts_with(MAGIC));
		assert!(!String::from_utf8_lossy(&first).contains("very-secret-value"));
		assert!(!String::from_utf8_lossy(&first).contains("identity"));
		// A new nonce on every write.
		s.set(&identity(1), "very-secret-value").unwrap();
		assert_ne!(fs::read(&path).unwrap(), first);
		#[cfg(unix)]
		{
			use std::os::unix::fs::PermissionsExt;
			assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
		}
	}

	#[test]
	fn machine_key_is_created_once_and_reused() {
		let dir = tempfile::tempdir().unwrap();
		EncryptedFileSecrets::open_in(dir.path()).unwrap().set(&identity(1), "kept").unwrap();
		let key = fs::read(dir.path().join(KEY_FILE)).unwrap();
		assert_eq!(key.len(), 32);
		#[cfg(unix)]
		{
			use std::os::unix::fs::PermissionsExt;
			let mode = fs::metadata(dir.path().join(KEY_FILE)).unwrap().permissions().mode();
			assert_eq!(mode & 0o777, 0o600);
		}
		let again = EncryptedFileSecrets::open_in(dir.path()).unwrap();
		assert_eq!(again.get(&identity(1)).unwrap().as_deref(), Some("kept"));
		assert_eq!(fs::read(dir.path().join(KEY_FILE)).unwrap(), key);

		// A damaged key file is an error, not a silent new key.
		fs::write(dir.path().join(KEY_FILE), b"short").unwrap();
		assert!(matches!(EncryptedFileSecrets::open_in(dir.path()), Err(Error::Secret(_))));
	}

	/// A file written by Teas with chacha20poly1305 0.10 must stay readable.
	#[test]
	fn reads_files_from_older_versions() {
		const OLD_FILE: &str = "544541535345433157c3a2552e113d5ae3c341cb9b9a967b32c1bfa1817ceddd775702aca14a50d7787a19f26c6dc1505dca1d7c83f814242f369e992a045c4ff84c8fd9ac52aec20c56d8453e8c69e05a";
		let data: Vec<u8> = (0..OLD_FILE.len())
			.step_by(2)
			.map(|i| u8::from_str_radix(&OLD_FILE[i..i + 2], 16).unwrap())
			.collect();
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("secrets.bin");
		fs::write(&path, data).unwrap();
		let s = EncryptedFileSecrets::open(&path, &KEY).unwrap();
		assert_eq!(s.get(&identity(1)).unwrap().as_deref(), Some("written by 0.10"));
	}

	#[test]
	fn wrong_key_and_tampering_are_refused() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("secrets.bin");
		EncryptedFileSecrets::open(&path, &KEY).unwrap().set(&identity(1), "x").unwrap();

		assert!(matches!(EncryptedFileSecrets::open(&path, &[8; 32]), Err(Error::Secret(_))));

		let mut data = fs::read(&path).unwrap();
		let last = data.len() - 1;
		data[last] ^= 1;
		fs::write(&path, &data).unwrap();
		assert!(matches!(EncryptedFileSecrets::open(&path, &KEY), Err(Error::Secret(_))));

		fs::write(&path, b"hello").unwrap();
		assert!(matches!(EncryptedFileSecrets::open(&path, &KEY), Err(Error::Secret(_))));
	}
}
