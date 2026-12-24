//! Settings file ⇄ the settings and first-run views, and naming keyboard shortcuts.

use slint::SharedString;
use slint::platform::Key;
use teas_store::{ActivationMode, Settings, Theme, UpdateChannel};

use crate::SettingsData;
use crate::audio::{DEFAULT_DEVICE, device_setting};

/// What the views show for `settings`.
pub fn to_data(s: &Settings) -> SettingsData {
	let device = |d: &Option<String>| SharedString::from(d.as_deref().unwrap_or(DEFAULT_DEVICE));
	let key = |k: &Option<String>| SharedString::from(k.as_deref().unwrap_or_default());
	SettingsData {
		nickname: s.nickname.as_str().into(),
		theme: match s.appearance.theme {
			Theme::System => 0,
			Theme::Light => 1,
			Theme::Dark => 2,
		},
		input_device: device(&s.audio.input_device),
		output_device: device(&s.audio.output_device),
		activation: match s.audio.activation {
			ActivationMode::VoiceActivation => 0,
			ActivationMode::PushToTalk => 1,
			ActivationMode::Continuous => 2,
		},
		vad_threshold: s.audio.vad_threshold_db,
		noise_suppression: s.audio.noise_suppression,
		input_gain: (s.audio.input_gain * 100.0).round(),
		master_volume: (s.audio.master_volume * 100.0).round(),
		even_out_voices: s.audio.even_out_voices,
		ptt_key: key(&s.hotkeys.push_to_talk),
		mute_key: key(&s.hotkeys.toggle_mute),
		speakers_key: key(&s.hotkeys.toggle_speakers),
		notify_pokes: s.notifications.pokes,
		notify_private: s.notifications.private_messages,
		notify_mentions: s.notifications.mentions,
		store_history: s.privacy.store_history,
		link_previews: s.privacy.load_remote_content,
		// The pack's row is set once the packs are found (`Ui::init_sounds`).
		sound_pack: 0,
		sound_volume: (s.sounds.volume * 100.0).round(),
		screen_share_server: s.screen_share.server.as_str().into(),
		scot_server: s.scot.server.as_str().into(),
		scot_encrypt: s.scot.encrypt,
		update_check_on_start: s.updates.check_on_start,
		update_channel: match s.updates.channel {
			UpdateChannel::Stable => 0,
			UpdateChannel::Preview => 1,
		},
	}
}

/// Write what the views edited back into `settings`.
pub fn apply_data(d: &SettingsData, s: &mut Settings) {
	let key = |k: &SharedString| (!k.is_empty()).then(|| k.to_string());
	s.nickname = d.nickname.trim().to_string();
	s.appearance.theme = match d.theme {
		1 => Theme::Light,
		2 => Theme::Dark,
		_ => Theme::System,
	};
	s.audio.input_device = device_setting(&d.input_device);
	s.audio.output_device = device_setting(&d.output_device);
	s.audio.activation = match d.activation {
		1 => ActivationMode::PushToTalk,
		2 => ActivationMode::Continuous,
		_ => ActivationMode::VoiceActivation,
	};
	s.audio.vad_threshold_db = d.vad_threshold.clamp(-70.0, 0.0);
	s.audio.noise_suppression = d.noise_suppression;
	s.audio.input_gain = (d.input_gain / 100.0).clamp(0.0, 2.0);
	s.audio.master_volume = (d.master_volume / 100.0).clamp(0.0, 2.0);
	s.audio.even_out_voices = d.even_out_voices;
	s.hotkeys.push_to_talk = key(&d.ptt_key);
	s.hotkeys.toggle_mute = key(&d.mute_key);
	s.hotkeys.toggle_speakers = key(&d.speakers_key);
	s.notifications.pokes = d.notify_pokes;
	s.notifications.private_messages = d.notify_private;
	s.notifications.mentions = d.notify_mentions;
	s.privacy.store_history = d.store_history;
	s.privacy.load_remote_content = d.link_previews;
	s.sounds.volume = (d.sound_volume / 100.0).clamp(0.0, 1.0);
	s.screen_share.server = d.screen_share_server.trim().to_string();
	s.scot.server = d.scot_server.trim().to_string();
	s.scot.encrypt = d.scot_encrypt;
	s.updates.check_on_start = d.update_check_on_start;
	s.updates.channel = match d.update_channel {
		0 => UpdateChannel::Stable,
		_ => UpdateChannel::Preview,
	};
}

/// Name a key press as a shortcut, like `Alt+Space` or `Cmd+Shift+M`, in the form the
/// hotkey parser reads. Empty when it cannot be a global shortcut: unknown keys, and
/// letters, digits or space without a modifier (they would swallow typing everywhere).
pub fn describe_key(text: &str, ctrl: bool, alt: bool, shift: bool, meta: bool) -> String {
	let named: &[(Key, &str)] = &[
		(Key::Space, "Space"),
		(Key::Tab, "Tab"),
		(Key::UpArrow, "Up"),
		(Key::DownArrow, "Down"),
		(Key::LeftArrow, "Left"),
		(Key::RightArrow, "Right"),
		(Key::Home, "Home"),
		(Key::End, "End"),
		(Key::PageUp, "PageUp"),
		(Key::PageDown, "PageDown"),
		(Key::Insert, "Insert"),
		(Key::F1, "F1"),
		(Key::F2, "F2"),
		(Key::F3, "F3"),
		(Key::F4, "F4"),
		(Key::F5, "F5"),
		(Key::F6, "F6"),
		(Key::F7, "F7"),
		(Key::F8, "F8"),
		(Key::F9, "F9"),
		(Key::F10, "F10"),
		(Key::F11, "F11"),
		(Key::F12, "F12"),
		(Key::F13, "F13"),
		(Key::F14, "F14"),
		(Key::F15, "F15"),
		(Key::F16, "F16"),
		(Key::F17, "F17"),
		(Key::F18, "F18"),
		(Key::F19, "F19"),
		(Key::F20, "F20"),
	];
	let (key, function_key) = match named.iter().find(|(k, _)| SharedString::from(*k) == text) {
		Some((_, name)) => (name.to_string(), name.starts_with('F')),
		None => {
			let mut chars = text.chars();
			match (chars.next(), chars.next()) {
				(Some(c), None) if c.is_ascii_alphanumeric() => {
					(c.to_ascii_uppercase().to_string(), false)
				}
				_ => return String::new(),
			}
		}
	};
	let alt_name = if cfg!(target_os = "macos") { "Option" } else { "Alt" };
	let mods: Vec<&str> = [(ctrl, "Ctrl"), (alt, alt_name), (shift, "Shift"), (meta, "Cmd")]
		.into_iter()
		.filter_map(|(on, name)| on.then_some(name))
		.collect();
	if mods.is_empty() && !function_key {
		return String::new();
	}
	mods.into_iter().chain([key.as_str()]).collect::<Vec<_>>().join("+")
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn settings_round_trip_through_the_view() {
		let mut s = Settings { nickname: "Kai".into(), ..Default::default() };
		s.audio.input_device = Some("Shure MV7".into());
		s.audio.activation = ActivationMode::PushToTalk;
		s.audio.input_gain = 1.5;
		s.audio.even_out_voices = true;
		s.hotkeys.push_to_talk = Some("Alt+Space".into());
		s.appearance.theme = Theme::Dark;
		s.scot.server = "scot.example.com".into();
		s.scot.encrypt = true;
		s.updates.check_on_start = false;
		s.updates.channel = UpdateChannel::Stable;
		let d = to_data(&s);
		assert_eq!(d.output_device, DEFAULT_DEVICE);
		assert_eq!(d.input_gain, 150.0);
		let mut back = Settings::default();
		apply_data(&d, &mut back);
		assert_eq!(back, s);
	}

	#[test]
	fn naming_shortcuts() {
		let space = SharedString::from(Key::Space);
		assert_eq!(describe_key(&space, false, true, false, false).split('+').count(), 2);
		assert_eq!(describe_key("m", true, false, true, false), "Ctrl+Shift+M");
		assert_eq!(describe_key("m", false, false, false, true), "Cmd+M");
		// Plain letters would swallow typing; function keys are fine alone.
		assert_eq!(describe_key("m", false, false, false, false), "");
		assert_eq!(describe_key(&SharedString::from(Key::F13), false, false, false, false), "F13");
		assert_eq!(describe_key("€", true, false, false, false), "");
	}
}
