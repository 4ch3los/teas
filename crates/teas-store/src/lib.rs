//! Persistent storage for Teas.
//!
//! - [`Paths`]: the directories the platform layer hands us. Nothing in this crate
//!   hard-codes a location, so it works inside the iOS sandbox.
//! - [`Database`]: SQLite with versioned migrations for bookmarks, identities, message
//!   history (with FTS5 full-text search and an index of posted links), per-user volume
//!   and channel passwords.
//! - [`links`]: which web addresses a message contains.
//! - [`Settings`]: one typed struct saved as TOML.
//! - [`SecretStore`]: identity keys and passwords in the OS keychain.

mod db;
pub mod links;
mod paths;
mod secret_file;
mod secrets;
mod settings;

pub use db::{
	Bookmark, BookmarkId, ChatKind, Database, IdentityId, IdentityRecord, LinkHit, MessageRecord,
	NewMessage, SCHEMA_VERSION, SearchHit,
};
pub use paths::Paths;
pub use secret_file::EncryptedFileSecrets;
pub use secrets::{MemorySecrets, SecretKey, SecretStore, default_secret_store, secret_store};
pub use settings::{
	AccountSettings, ActivationMode, Appearance, AudioSettings, HotkeySettings,
	NotificationSettings, PrivacySettings, ScotSettings, ScreenShareSettings, Settings,
	SoundSettings, Theme, UpdateChannel, UpdateSettings,
};

/// Errors produced by the store.
#[derive(Debug, thiserror::Error)]
pub enum Error {
	#[error("database error: {0}")]
	Db(#[from] rusqlite::Error),
	#[error("i/o error: {0}")]
	Io(#[from] std::io::Error),
	#[error("could not parse settings: {0}")]
	SettingsParse(#[from] toml::de::Error),
	#[error("could not write settings: {0}")]
	SettingsWrite(#[from] toml::ser::Error),
	#[error("database schema version {found} is newer than this build supports ({supported})")]
	SchemaTooNew { found: u32, supported: u32 },
	#[error("secret store error: {0}")]
	Secret(String),
	#[error("no platform directories available")]
	NoPlatformDirs,
}

pub type Result<T, E = Error> = std::result::Result<T, E>;
