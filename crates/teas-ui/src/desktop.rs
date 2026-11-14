//! Desktop-only pieces: global keyboard shortcuts and system notifications.
//!
//! Global shortcuts come from `global-hotkey`; like the tray icon, they need the platform
//! event loop Slint runs on the main thread, and their events are polled from a timer.

use std::str::FromStr;

use global_hotkey::hotkey::HotKey;
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use teas_store::HotkeySettings;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HotkeyEvent {
	PushToTalk(bool),
	ToggleMute,
	ToggleSpeakers,
}

pub struct Hotkeys {
	manager: GlobalHotKeyManager,
	registered: Vec<HotKey>,
	ptt: Option<u32>,
	mute: Option<u32>,
	speakers: Option<u32>,
}

impl Hotkeys {
	pub fn new() -> anyhow::Result<Self> {
		Ok(Self {
			manager: GlobalHotKeyManager::new()?,
			registered: Vec::new(),
			ptt: None,
			mute: None,
			speakers: None,
		})
	}

	/// Register the shortcuts in `settings`, replacing the previous ones. Returns a problem
	/// per shortcut that could not be registered (unreadable, or taken by another app).
	pub fn set(&mut self, settings: &HotkeySettings) -> Vec<String> {
		let _ = self.manager.unregister_all(&self.registered);
		self.registered.clear();
		let mut problems = Vec::new();
		let mut register = |what: &str, text: &Option<String>| -> Option<u32> {
			let text = text.as_deref()?;
			let hotkey = match HotKey::from_str(text) {
				Ok(h) => h,
				Err(e) => {
					problems.push(format!("{what} ({text}): {e}"));
					return None;
				}
			};
			match self.manager.register(hotkey) {
				Ok(()) => {
					self.registered.push(hotkey);
					Some(hotkey.id())
				}
				Err(e) => {
					problems.push(format!("{what} ({text}): {e}"));
					None
				}
			}
		};
		self.ptt = register("Push to talk", &settings.push_to_talk);
		self.mute = register("Mute microphone", &settings.toggle_mute);
		self.speakers = register("Mute speakers", &settings.toggle_speakers);
		problems
	}

	/// Drain pending shortcut presses.
	pub fn poll(&self) -> Vec<HotkeyEvent> {
		let mut out = Vec::new();
		while let Ok(ev) = GlobalHotKeyEvent::receiver().try_recv() {
			let id = Some(ev.id());
			let pressed = ev.state() == HotKeyState::Pressed;
			if id == self.ptt {
				out.push(HotkeyEvent::PushToTalk(pressed));
			} else if pressed && id == self.mute {
				out.push(HotkeyEvent::ToggleMute);
			} else if pressed && id == self.speakers {
				out.push(HotkeyEvent::ToggleSpeakers);
			}
		}
		out
	}
}

/// Show a system notification. Runs on its own thread: some platforms block until shown.
pub fn notify(title: String, body: String) {
	std::thread::spawn(move || {
		if let Err(e) =
			notify_rust::Notification::new().appname("Teas").summary(&title).body(&body).show()
		{
			tracing::warn!(%e, "cannot show a notification");
		}
	});
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::prefs::describe_key;

	/// What the settings view writes must be what the hotkey parser reads.
	#[test]
	fn described_keys_parse() {
		let space = slint::SharedString::from(slint::platform::Key::Space);
		for text in [
			describe_key(&space, false, true, false, false),
			describe_key("m", true, false, true, false),
			describe_key("k", false, false, false, true),
			describe_key("7", true, true, false, false),
			describe_key(
				&slint::SharedString::from(slint::platform::Key::F13),
				false,
				false,
				false,
				false,
			),
		] {
			assert!(HotKey::from_str(&text).is_ok(), "{text}");
		}
	}
}
