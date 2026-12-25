//! Settings, first-run setup, voice, global shortcuts and notifications, as the window
//! sees them.

use slint::{ModelRc, SharedString, VecModel};
use teas_client::Action;

use crate::{Ui, audio, prefs};

impl Ui {
	/// Live mode start-up: show the saved settings, open voice and maybe first-run setup.
	pub(crate) fn init_settings(&self, with_audio: bool, may_show_first_run: bool) {
		let Some(w) = self.window() else { return };
		let settings = self.settings.borrow().clone();
		w.set_settings(prefs::to_data(&settings));
		w.set_hotkeys_available(cfg!(all(
			feature = "desktop",
			any(target_os = "macos", target_os = "windows", target_os = "linux")
		)));
		self.refresh_devices();
		if with_audio {
			// On iOS, CallKit activates the audio session when a voice connection starts;
			// opening the microphone on launch would pause CarPlay music while idle.
			#[cfg(not(target_os = "ios"))]
			self.start_audio();
		} else {
			w.set_audio_error("Voice is off (started with --no-audio).".into());
		}
		self.apply_hotkeys();
		self.chat.set_previews_enabled(settings.privacy.load_remote_content);
		if may_show_first_run && !settings.first_run_done {
			w.set_first_run(true);
		}
	}

	fn refresh_devices(&self) {
		let Some(w) = self.window() else { return };
		let inputs = audio::device_choices(teas_audio::input_devices());
		let outputs = audio::device_choices(teas_audio::output_devices());
		w.set_input_devices(ModelRc::new(VecModel::from(
			inputs.into_iter().map(SharedString::from).collect::<Vec<_>>(),
		)));
		w.set_output_devices(ModelRc::new(VecModel::from(
			outputs.into_iter().map(SharedString::from).collect::<Vec<_>>(),
		)));
	}

	/// Open (or reopen) the devices from the settings; failures show in the views.
	pub(crate) fn start_audio(&self) {
		let settings = self.settings.borrow().audio.clone();
		let audio = self.audio.borrow();
		let Some(audio) = audio.as_ref() else { return };
		audio.start(&settings, |result| {
			let _ = slint::invoke_from_event_loop(move || {
				crate::with_ui(|ui| {
					let Some(w) = ui.window() else { return };
					match result {
						Ok(()) => w.set_audio_error(SharedString::new()),
						Err(e) => {
							tracing::warn!(%e, "audio");
							w.set_audio_error(e.into());
						}
					}
				});
			});
		});
	}

	pub(crate) fn open_settings(&self) {
		let Some(w) = self.window() else { return };
		if self.audio.borrow().is_none() {
			// The demo has no settings to edit.
			return;
		}
		self.refresh_devices();
		w.set_settings_page(1);
		w.set_showing_settings(true);
	}

	/// The views changed something: apply it and save.
	pub(crate) fn on_settings_changed(&self) {
		let Some(w) = self.window() else { return };
		let before = self.settings.borrow().clone();
		let mut after = before.clone();
		let data = w.get_settings();
		prefs::apply_data(&data, &mut after);
		if let Some(id) = self.sound_pack_id(data.sound_pack) {
			after.sounds.pack = id;
		}
		if after == before {
			return;
		}
		if after.sounds.pack != before.sounds.pack {
			self.load_sound_pack(after.sounds.pack.clone());
		}
		*self.settings.borrow_mut() = after.clone();
		self.with_store(|s| s.save_settings(&after));
		if after.screen_share != before.screen_share {
			self.refresh_share_status();
		}
		if after.scot.server != before.scot.server {
			self.scot_server_changed();
		} else if after.scot != before.scot {
			self.refresh_scot();
		}
		if after.updates.channel != before.updates.channel {
			self.on_update_channel_changed();
		}
		if after.audio != before.audio {
			let devices_changed = after.audio.input_device != before.audio.input_device
				|| after.audio.output_device != before.audio.output_device;
			if let Some(a) = self.audio.borrow().as_ref() {
				if a.is_running() {
					if devices_changed {
						self.start_audio();
					} else {
						a.apply(&after.audio);
					}
				} else if cfg!(not(target_os = "ios")) {
					self.start_audio();
				}
			}
			// A failed device leaves the error up until a start succeeds.
		}
		if after.hotkeys != before.hotkeys {
			self.apply_hotkeys();
		}
		if after.privacy.load_remote_content != before.privacy.load_remote_content {
			self.chat.set_previews_enabled(after.privacy.load_remote_content);
		}
		if after.nickname != before.nickname && !after.nickname.is_empty() {
			w.set_quick_nickname(after.nickname.as_str().into());
		}
	}

	pub(crate) fn confirm_delete_history(&self) {
		let Some(w) = self.window() else { return };
		w.set_prompt(crate::PromptInfo {
			action: crate::UserAction::DeleteHistory,
			title: "Delete the message history?".into(),
			message: "Every stored message of every server is deleted from this device. This cannot be undone.".into(),
			no_field: true,
			confirm: "Delete".into(),
			danger: true,
			..Default::default()
		});
		w.set_prompting(true);
	}

	pub(crate) fn delete_history(&self) {
		if let Some(w) = self.window() {
			w.set_history_note("Deleting…".into());
		}
		self.store_in_background(
			|s| s.db.lock().unwrap().delete_all_messages(),
			|ui, result| {
				let note = match result {
					Ok(0) => "There was no stored history.".to_string(),
					Ok(1) => "Deleted 1 message.".to_string(),
					Ok(n) => format!("Deleted {n} messages."),
					Err(e) => format!("Cannot delete the history: {e}"),
				};
				if let Some(w) = ui.window() {
					w.set_history_note(note.into());
				}
			},
		);
	}

	pub(crate) fn finish_first_run(&self) {
		let Some(w) = self.window() else { return };
		self.on_settings_changed();
		let mut settings = self.settings.borrow().clone();
		settings.first_run_done = true;
		self.with_store(|s| s.save_settings(&settings));
		if !settings.nickname.is_empty() {
			w.set_quick_nickname(settings.nickname.as_str().into());
		}
		*self.settings.borrow_mut() = settings;
		w.set_first_run(false);
	}

	/// Feed the level meters while settings or first-run setup is open.
	pub(crate) fn poll_level(&self) {
		let Some(w) = self.window() else { return };
		if !w.get_showing_settings() && !w.get_first_run() {
			return;
		}
		let level = self.audio.borrow().as_ref().and_then(|a| a.level());
		match level {
			Some(l) => {
				w.set_input_level(l.db);
				w.set_input_transmitting(l.transmitting);
			}
			None => {
				w.set_input_level(-100.0);
				w.set_input_transmitting(false);
			}
		}
	}

	pub(crate) fn push_to_talk(&self, pressed: bool) {
		self.set_status(|s| s.talking = pressed && !s.input_muted);
		if let Some(a) = self.audio.borrow().as_ref() {
			a.set_push_to_talk(pressed);
		}
		self.dispatch(Action::SetPushToTalk(pressed));
	}

	#[cfg(all(
		feature = "desktop",
		any(target_os = "macos", target_os = "windows", target_os = "linux")
	))]
	fn apply_hotkeys(&self) {
		let settings = self.settings.borrow().hotkeys.clone();
		let mut hotkeys = self.hotkeys.borrow_mut();
		if hotkeys.is_none() {
			match crate::desktop::Hotkeys::new() {
				Ok(h) => *hotkeys = Some(h),
				Err(e) => {
					tracing::warn!(%e, "global shortcuts are not available");
					return;
				}
			}
		}
		if let Some(h) = hotkeys.as_mut() {
			for problem in h.set(&settings) {
				tracing::warn!(%problem, "cannot register a global shortcut");
			}
		}
	}

	#[cfg(not(all(
		feature = "desktop",
		any(target_os = "macos", target_os = "windows", target_os = "linux")
	)))]
	fn apply_hotkeys(&self) {}

	#[cfg(all(
		feature = "desktop",
		any(target_os = "macos", target_os = "windows", target_os = "linux")
	))]
	pub(crate) fn poll_hotkeys(&self) {
		use crate::desktop::HotkeyEvent;
		let events = self.hotkeys.borrow().as_ref().map(|h| h.poll()).unwrap_or_default();
		let Some(w) = self.window() else { return };
		for ev in events {
			match ev {
				HotkeyEvent::PushToTalk(pressed) => self.push_to_talk(pressed),
				HotkeyEvent::ToggleMute => w.invoke_toggle_mic(),
				HotkeyEvent::ToggleSpeakers => w.invoke_toggle_speakers(),
			}
		}
	}

	/// Show a system notification if the settings allow this kind.
	pub(crate) fn notify(&self, kind: Notify, title: String, body: String) {
		let s = self.settings.borrow();
		let allowed = match kind {
			Notify::Poke => s.notifications.pokes,
			Notify::Private => s.notifications.private_messages,
			Notify::Mention => s.notifications.mentions,
			// Asked for by the user; no setting.
			Notify::Transfer => true,
		};
		if !allowed {
			return;
		}
		#[cfg(all(
			feature = "desktop",
			any(target_os = "macos", target_os = "windows", target_os = "linux")
		))]
		crate::desktop::notify(title, crate::bbcode::plain(&body));
		#[cfg(not(all(
			feature = "desktop",
			any(target_os = "macos", target_os = "windows", target_os = "linux")
		)))]
		let _ = (title, body);
	}

	/// Our nickname on the server on screen or, for parked tabs, the saved one.
	pub(crate) fn mentions_me(&self, text: &str, nickname: &str) -> bool {
		!nickname.is_empty() && text.to_lowercase().contains(&nickname.to_lowercase())
	}
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Notify {
	Poke,
	Private,
	Mention,
	/// A download finished.
	Transfer,
}
