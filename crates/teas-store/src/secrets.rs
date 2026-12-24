use std::collections::HashMap;
use std::sync::Mutex;

use crate::Result;

/// Keychain service name under which all Teas secrets are stored.
#[cfg(all(feature = "keyring", not(any(target_os = "ios", target_os = "android"))))]
const SERVICE: &str = "Teas";

/// What a secret belongs to. Turned into the keychain account name.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum SecretKey {
	/// Private key of an identity (by identity id in the database).
	Identity(i64),
	/// Server password of a bookmark.
	ServerPassword(i64),
	/// Saved password of a channel, per server unique id and channel id.
	ChannelPassword { server_uid: String, channel_id: u64 },
	/// What signing in to myTeamSpeak left: derived keys and the session, never the typed
	/// password.
	MyTeamSpeak,
	/// API token for uploading images to a scot server.
	ScotToken,
}

impl SecretKey {
	pub(crate) fn account(&self) -> String {
		match self {
			SecretKey::Identity(id) => format!("identity/{id}"),
			SecretKey::ServerPassword(id) => format!("bookmark/{id}/password"),
			SecretKey::ChannelPassword { server_uid, channel_id } => {
				format!("channel/{server_uid}/{channel_id}")
			}
			SecretKey::MyTeamSpeak => "myteamspeak/account".to_owned(),
			SecretKey::ScotToken => "scot/token".to_owned(),
		}
	}
}

/// Storage for identity keys and passwords.
pub trait SecretStore: Send + Sync {
	fn get(&self, key: &SecretKey) -> Result<Option<String>>;
	fn set(&self, key: &SecretKey, value: &str) -> Result<()>;
	fn delete(&self, key: &SecretKey) -> Result<()>;
}

/// In-memory store for tests and as the last resort when no keychain exists.
#[derive(Default)]
pub struct MemorySecrets(Mutex<HashMap<String, String>>);

impl SecretStore for MemorySecrets {
	fn get(&self, key: &SecretKey) -> Result<Option<String>> {
		Ok(self.0.lock().unwrap().get(&key.account()).cloned())
	}

	fn set(&self, key: &SecretKey, value: &str) -> Result<()> {
		self.0.lock().unwrap().insert(key.account(), value.to_owned());
		Ok(())
	}

	fn delete(&self, key: &SecretKey) -> Result<()> {
		self.0.lock().unwrap().remove(&key.account());
		Ok(())
	}
}

#[cfg(all(feature = "keyring", not(any(target_os = "ios", target_os = "android"))))]
mod os {
	use super::*;
	use crate::Error;

	/// The OS keychain: macOS Keychain, Windows Credential Manager, Secret Service.
	pub struct KeyringSecrets {
		pub service: String,
	}

	impl KeyringSecrets {
		fn entry(&self, key: &SecretKey) -> Result<keyring::Entry> {
			keyring::Entry::new(&self.service, &key.account())
				.map_err(|e| Error::Secret(e.to_string()))
		}
	}

	impl SecretStore for KeyringSecrets {
		fn get(&self, key: &SecretKey) -> Result<Option<String>> {
			match self.entry(key)?.get_password() {
				Ok(v) => Ok(Some(v)),
				Err(keyring::Error::NoEntry) => Ok(None),
				Err(e) => Err(Error::Secret(e.to_string())),
			}
		}

		fn set(&self, key: &SecretKey, value: &str) -> Result<()> {
			self.entry(key)?.set_password(value).map_err(|e| Error::Secret(e.to_string()))
		}

		fn delete(&self, key: &SecretKey) -> Result<()> {
			match self.entry(key)?.delete_credential() {
				Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
				Err(e) => Err(Error::Secret(e.to_string())),
			}
		}
	}

	pub fn available() -> bool {
		keyring::Entry::store_status().is_ok()
	}
}

/// The OS keychain under the default service name, or memory if there is none. Only for
/// reading what earlier versions stored there; new code uses [`secret_store`].
pub fn default_secret_store() -> Box<dyn SecretStore> {
	#[cfg(all(feature = "keyring", not(any(target_os = "ios", target_os = "android"))))]
	if os::available() {
		return Box::new(os::KeyringSecrets { service: SERVICE.to_owned() });
	}
	Box::new(MemorySecrets::default())
}

/// The secret store for the data in `data_dir`: the OS keychain, or where there is none an
/// encrypted file in `data_dir` with a key kept next to it
/// ([`EncryptedFileSecrets::open_in`](crate::EncryptedFileSecrets::open_in)). Memory is the
/// last resort, with a warning. `TEAS_SECRETS=file` picks the file even with a keychain.
///
/// Secrets are keyed by database ids, so each data directory needs its own keychain
/// service: `namespace` (e.g. the directory, for `Paths::under`) names it, `None` is the
/// default service.
pub fn secret_store(data_dir: &std::path::Path, namespace: Option<&str>) -> Box<dyn SecretStore> {
	let force_file = std::env::var("TEAS_SECRETS").is_ok_and(|v| v == "file");
	#[cfg(all(feature = "keyring", not(any(target_os = "ios", target_os = "android"))))]
	if !force_file && os::available() {
		let service = match namespace {
			Some(ns) => format!("{SERVICE} ({ns})"),
			None => SERVICE.to_owned(),
		};
		return Box::new(os::KeyringSecrets { service });
	}
	let _ = (force_file, namespace);
	match crate::EncryptedFileSecrets::open_in(data_dir) {
		Ok(store) => Box::new(store),
		Err(e) => {
			tracing::warn!(%e, "no keychain and no secrets file, secrets are kept in memory only");
			Box::new(MemorySecrets::default())
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn memory_store() {
		let s = MemorySecrets::default();
		let k = SecretKey::ChannelPassword { server_uid: "abc".into(), channel_id: 7 };
		assert_eq!(s.get(&k).unwrap(), None);
		s.set(&k, "pw").unwrap();
		assert_eq!(s.get(&k).unwrap().as_deref(), Some("pw"));
		s.delete(&k).unwrap();
		assert_eq!(s.get(&k).unwrap(), None);
	}
}
