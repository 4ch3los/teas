use std::collections::HashMap;
use std::sync::Mutex;

use crate::Result;

/// Keychain service name under which all Teas secrets are stored.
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
}

impl SecretKey {
	fn account(&self) -> String {
		match self {
			SecretKey::Identity(id) => format!("identity/{id}"),
			SecretKey::ServerPassword(id) => format!("bookmark/{id}/password"),
			SecretKey::ChannelPassword { server_uid, channel_id } => {
				format!("channel/{server_uid}/{channel_id}")
			}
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
	pub struct KeyringSecrets;

	fn entry(key: &SecretKey) -> Result<keyring::Entry> {
		keyring::Entry::new(SERVICE, &key.account()).map_err(|e| Error::Secret(e.to_string()))
	}

	impl SecretStore for KeyringSecrets {
		fn get(&self, key: &SecretKey) -> Result<Option<String>> {
			match entry(key)?.get_password() {
				Ok(v) => Ok(Some(v)),
				Err(keyring::Error::NoEntry) => Ok(None),
				Err(e) => Err(Error::Secret(e.to_string())),
			}
		}

		fn set(&self, key: &SecretKey, value: &str) -> Result<()> {
			entry(key)?.set_password(value).map_err(|e| Error::Secret(e.to_string()))
		}

		fn delete(&self, key: &SecretKey) -> Result<()> {
			match entry(key)?.delete_credential() {
				Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
				Err(e) => Err(Error::Secret(e.to_string())),
			}
		}
	}

	pub fn available() -> bool {
		keyring::Entry::store_status().is_ok()
	}
}

/// The best secret store on this platform.
///
/// Falls back to [`MemorySecrets`] (secrets are then lost on exit) and logs a warning when
/// no keychain is available. The encrypted-file fallback described in the plan replaces
/// this in phase 1.
pub fn default_secret_store() -> Box<dyn SecretStore> {
	#[cfg(all(feature = "keyring", not(any(target_os = "ios", target_os = "android"))))]
	if os::available() {
		return Box::new(os::KeyringSecrets);
	}
	tracing::warn!(service = SERVICE, "no OS keychain available, secrets are kept in memory only");
	Box::new(MemorySecrets::default())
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
