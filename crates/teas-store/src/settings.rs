use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::Result;

/// All user settings, saved as one TOML file.
///
/// Every field has a default, so files written by older versions (or edited by hand and
/// missing keys) still load. `version` lets later releases migrate renamed keys.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
	pub version: u32,
	/// Nickname used when a bookmark does not set one.
	pub nickname: String,
	/// Set once the first-run setup has been completed.
	pub first_run_done: bool,
	/// Identity (database id) for quick connect and bookmarks without one; `None` (or one
	/// that no longer exists) means the oldest.
	pub default_identity: Option<i64>,
	pub audio: AudioSettings,
	pub appearance: Appearance,
	pub privacy: PrivacySettings,
	pub hotkeys: HotkeySettings,
	pub notifications: NotificationSettings,
	pub account: AccountSettings,
	pub sounds: SoundSettings,
	pub screen_share: ScreenShareSettings,
	pub scot: ScotSettings,
	pub updates: UpdateSettings,
}

/// Screen sharing through a Screego server.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScreenShareSettings {
	/// The Screego server's address, like `screen.example.org`; empty turns sharing off.
	pub server: String,
}

/// Image sharing through a scot server (<https://gitlab.com/4ch3los/scot>).
///
/// The API token is kept in the secret store (`SecretKey::ScotToken`), not here.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScotSettings {
	/// The scot server's address, like `scot.example.com`; empty turns image uploads off.
	pub server: String,
	/// Encrypt uploads end-to-end before sending; the key stays in the link's `#fragment`.
	pub encrypt: bool,
}

/// Automatic update checks against GitHub releases (desktop only).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UpdateSettings {
	/// Check for a newer version when Teas starts.
	pub check_on_start: bool,
	/// Which release track to follow.
	pub channel: UpdateChannel,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum UpdateChannel {
	Stable,
	Preview,
}

impl Default for UpdateChannel {
	fn default() -> Self {
		if env!("CARGO_PKG_VERSION").contains('-') { Self::Preview } else { Self::Stable }
	}
}

impl Default for UpdateSettings {
	fn default() -> Self {
		Self { check_on_start: true, channel: UpdateChannel::default() }
	}
}

/// Notification sounds and spoken lines.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SoundSettings {
	/// `teas` (Teas's own sounds), `teas-speech` (spoken lines), `off`, or the folder of a
	/// sound pack: a TeamSpeak 3 pack (`settings.ini`) or a freedesktop.org sound theme
	/// (`index.theme`).
	pub pack: String,
	/// 0.0..=1.0.
	pub volume: f32,
	/// Events (by their TeamSpeak 3 names) that stay quiet whatever the pack says.
	pub muted_events: Vec<String>,
}

impl Default for SoundSettings {
	fn default() -> Self {
		Self { pack: "teas".into(), volume: 0.7, muted_events: Vec::new() }
	}
}

/// The myTeamSpeak account, as far as it can be shown without the keychain. Its keys and
/// session are in the secret store (`SecretKey::MyTeamSpeak`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AccountSettings {
	/// E-mail address signed in with; empty when signed out.
	pub email: String,
	/// The account's user name, as myTeamSpeak reports it.
	pub username: String,
	/// Sync identities and bookmarks when Teas starts.
	pub sync_on_start: bool,
	/// Unix time in milliseconds of the last successful sync.
	pub last_sync: Option<i64>,
}

impl Default for AccountSettings {
	fn default() -> Self {
		Self { email: String::new(), username: String::new(), sync_on_start: true, last_sync: None }
	}
}

impl AccountSettings {
	pub fn signed_in(&self) -> bool {
		!self.email.is_empty()
	}
}

/// Global keyboard shortcuts, working while another app is in front (desktop only).
/// Written like `Alt+Space` or `Ctrl+Shift+M`; `None` means not set.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HotkeySettings {
	pub push_to_talk: Option<String>,
	pub toggle_mute: Option<String>,
	pub toggle_speakers: Option<String>,
}

/// Which events show a system notification.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NotificationSettings {
	pub pokes: bool,
	pub private_messages: bool,
	/// Channel and server messages that contain our nickname.
	pub mentions: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioSettings {
	/// Device name; `None` means the system default.
	pub input_device: Option<String>,
	pub output_device: Option<String>,
	pub activation: ActivationMode,
	/// Voice activation threshold in dBFS.
	pub vad_threshold_db: f32,
	pub noise_suppression: bool,
	/// Master output volume, 0.0..=2.0.
	pub master_volume: f32,
	/// Microphone gain, 0.0..=2.0.
	pub input_gain: f32,
	/// Even out voices: raise quiet talkers and lower loud ones automatically, on top of
	/// each user's own volume. Off by default: it changes what people sound like, and it
	/// can raise the background noise of someone who transmits continuously.
	pub even_out_voices: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ActivationMode {
	VoiceActivation,
	PushToTalk,
	Continuous,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Appearance {
	pub theme: Theme,
	/// Persisted pane widths of the desktop shell, in logical pixels.
	pub tree_width: f32,
	pub details_width: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Theme {
	System,
	Light,
	Dark,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PrivacySettings {
	/// Fetch link previews and inline images from third-party hosts.
	pub load_remote_content: bool,
	/// Keep a local message history.
	pub store_history: bool,
}

impl Settings {
	pub const CURRENT_VERSION: u32 = 1;

	/// Load settings, falling back to defaults when the file does not exist.
	pub fn load(path: &Path) -> Result<Self> {
		match std::fs::read_to_string(path) {
			Ok(text) => Ok(toml::from_str(&text)?),
			Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
			Err(e) => Err(e.into()),
		}
	}

	/// Save atomically: write a temporary file next to the target, then rename it.
	pub fn save(&self, path: &Path) -> Result<()> {
		if let Some(parent) = path.parent() {
			std::fs::create_dir_all(parent)?;
		}
		let text = toml::to_string_pretty(self)?;
		let tmp = path.with_extension("toml.tmp");
		std::fs::write(&tmp, text)?;
		std::fs::rename(&tmp, path)?;
		Ok(())
	}
}

impl Default for Settings {
	fn default() -> Self {
		Self {
			version: Self::CURRENT_VERSION,
			nickname: String::new(),
			first_run_done: false,
			default_identity: None,
			audio: AudioSettings::default(),
			appearance: Appearance::default(),
			privacy: PrivacySettings::default(),
			hotkeys: HotkeySettings::default(),
			notifications: NotificationSettings::default(),
			account: AccountSettings::default(),
			sounds: SoundSettings::default(),
			screen_share: ScreenShareSettings::default(),
			scot: ScotSettings::default(),
			updates: UpdateSettings::default(),
		}
	}
}

impl Default for AudioSettings {
	fn default() -> Self {
		Self {
			input_device: None,
			output_device: None,
			activation: ActivationMode::VoiceActivation,
			vad_threshold_db: -45.0,
			noise_suppression: true,
			master_volume: 1.0,
			input_gain: 1.0,
			even_out_voices: false,
		}
	}
}

impl Default for Appearance {
	fn default() -> Self {
		Self { theme: Theme::System, tree_width: 280.0, details_width: 260.0 }
	}
}

impl Default for NotificationSettings {
	fn default() -> Self {
		Self { pokes: true, private_messages: true, mentions: true }
	}
}

impl Default for PrivacySettings {
	fn default() -> Self {
		Self { load_remote_content: false, store_history: true }
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn missing_file_gives_defaults() {
		let dir = tempfile::tempdir().unwrap();
		let s = Settings::load(&dir.path().join("nope.toml")).unwrap();
		assert_eq!(s, Settings::default());
	}

	#[test]
	fn round_trip() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("settings.toml");
		let s = Settings {
			nickname: "tester".into(),
			audio: AudioSettings { activation: ActivationMode::PushToTalk, ..Default::default() },
			hotkeys: HotkeySettings {
				push_to_talk: Some("Alt+Space".into()),
				..Default::default()
			},
			notifications: NotificationSettings { mentions: false, ..Default::default() },
			..Default::default()
		};
		s.save(&path).unwrap();
		assert_eq!(Settings::load(&path).unwrap(), s);
	}

	#[test]
	fn partial_file_fills_defaults() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("settings.toml");
		std::fs::write(&path, "nickname = \"x\"\n[audio]\nactivation = \"continuous\"\n").unwrap();
		let s = Settings::load(&path).unwrap();
		assert_eq!(s.nickname, "x");
		assert_eq!(s.audio.activation, ActivationMode::Continuous);
		assert_eq!(s.audio.master_volume, 1.0);
		assert!(!s.audio.even_out_voices);
		assert_eq!(s.version, Settings::CURRENT_VERSION);
	}
}
