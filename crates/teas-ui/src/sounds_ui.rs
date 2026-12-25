//! Playing sound events: the chosen pack's sound, or its line spoken, for everything that
//! happens on any tab and for what the user does here (mute, away, transfers).

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use slint::{ModelRc, SharedString, VecModel};
use teas_client::SoundEvent;

use crate::sound_packs::{self, Action, Pack, PackInfo};
use crate::{Ui, with_ui};

/// The same event again within this is not repeated (a burst of joins).
const SAME_EVENT_GAP: Duration = Duration::from_millis(400);
/// At most this many events in `BURST_WINDOW` are played.
const BURST: usize = 5;
const BURST_WINDOW: Duration = Duration::from_secs(3);

#[derive(Default)]
pub(crate) struct Sounds {
	pack: Option<Pack>,
	/// Bumped by every load, so a slow old load does not replace a newer one.
	generation: u64,
	packs: Vec<PackInfo>,
	speaker: Option<teas_audio::Speaker>,
	last: HashMap<&'static str, Instant>,
	recent: VecDeque<Instant>,
}

impl Sounds {
	/// Rate limit: whether `name` may sound now, and note that it did.
	fn allow(&mut self, name: &'static str, now: Instant) -> bool {
		if self.last.get(name).is_some_and(|t| now.duration_since(*t) < SAME_EVENT_GAP) {
			return false;
		}
		while self.recent.front().is_some_and(|t| now.duration_since(*t) > BURST_WINDOW) {
			self.recent.pop_front();
		}
		if self.recent.len() >= BURST {
			return false;
		}
		self.last.insert(name, now);
		self.recent.push_back(now);
		true
	}
}

impl Ui {
	fn sounds_dir(&self) -> Option<PathBuf> {
		self.with_store(|s| s.sounds_dir()).flatten()
	}

	/// Find the packs and load the chosen one.
	pub(crate) fn init_sounds(&self) {
		let mut chosen = self.settings.borrow().sounds.pack.clone();
		if let Some(new) = self.sounds_dir().and_then(|d| sound_packs::relocated(&chosen, &d)) {
			self.choose_sound_pack(&new);
			chosen = new;
		}
		self.refresh_sound_packs(&chosen);
		self.load_sound_pack(chosen);
	}

	/// List the packs in settings, with `chosen` selected.
	fn refresh_sound_packs(&self, chosen: &str) {
		let packs = sound_packs::discover(self.sounds_dir().as_deref(), chosen);
		let index = packs.iter().position(|p| p.id == chosen).unwrap_or(0) as i32;
		if let Some(w) = self.window() {
			let names: Vec<SharedString> = packs
				.iter()
				.map(|p| match p.kind {
					"Teas" => p.name.as_str().into(),
					kind => format!("{} ({kind})", p.name).into(),
				})
				.collect();
			w.set_sound_packs(ModelRc::new(VecModel::from(names)));
			let mut data = w.get_settings();
			data.sound_pack = index;
			w.set_settings(data);
		}
		self.sounds.borrow_mut().packs = packs;
	}

	/// The pack id for a row of the settings list.
	pub(crate) fn sound_pack_id(&self, index: i32) -> Option<String> {
		self.sounds.borrow().packs.get(index.max(0) as usize).map(|p| p.id.clone())
	}

	/// Load a pack on a worker thread (decoding takes a moment) and use it when done.
	pub(crate) fn load_sound_pack(&self, id: String) {
		let generation = {
			let mut s = self.sounds.borrow_mut();
			s.generation += 1;
			s.generation
		};
		std::thread::Builder::new()
			.name("sound pack".into())
			.spawn(move || {
				let result = sound_packs::load(&id);
				let _ = slint::invoke_from_event_loop(move || {
					with_ui(|ui| {
						if ui.sounds.borrow().generation != generation {
							return;
						}
						let note = match result {
							Ok(pack) => {
								let note = match pack.len() {
									0 if id != "off" => {
										format!("{} has no sounds Teas can play.", pack.name)
									}
									_ => String::new(),
								};
								ui.sounds.borrow_mut().pack = Some(pack);
								note
							}
							Err(e) => {
								ui.sounds.borrow_mut().pack = None;
								format!("Cannot use that pack: {e}")
							}
						};
						if let Some(w) = ui.window() {
							w.set_sound_note(note.into());
						}
					})
				});
			})
			.expect("spawn a thread");
	}

	/// Play or say what the pack has for this event.
	pub(crate) fn sound(&self, event: &SoundEvent) {
		let (volume, muted) = {
			let s = self.settings.borrow();
			(s.sounds.volume, s.sounds.muted_events.iter().any(|m| m == event.name))
		};
		if muted || volume <= 0.0 {
			return;
		}
		let action = {
			let mut sounds = self.sounds.borrow_mut();
			let Some(action) = sounds.pack.as_ref().and_then(|p| p.action(event.name)).cloned()
			else {
				return;
			};
			if !sounds.allow(event.name, Instant::now()) {
				return;
			}
			action
		};
		match action {
			Action::Play(cue) => {
				if let Some(audio) = self.audio.borrow().as_ref() {
					audio.play_cue(cue, volume);
				}
			}
			Action::Say(line) => {
				let text = sound_packs::render(&line, event);
				let mut sounds = self.sounds.borrow_mut();
				sounds.speaker.get_or_insert_with(teas_audio::Speaker::new).speak(&text, volume);
			}
		}
	}

	/// An event about what we did here, on the server on screen.
	pub(crate) fn local_sound(&self, name: &'static str) {
		let mut event = SoundEvent::new(name);
		event.server = self.state.borrow().name.clone();
		event.client =
			self.window().map(|w| w.get_status().nickname.to_string()).unwrap_or_default();
		self.sound(&event);
	}

	/// The test button: a poke, as the pack has it.
	pub(crate) fn sound_test(&self) {
		self.sounds.borrow_mut().last.clear();
		let mut event = SoundEvent::new("OTHER_RECEIVED_POKE");
		event.client = "Teas".into();
		event.server = "Teas".into();
		let has_it =
			self.sounds.borrow().pack.as_ref().and_then(|p| p.action(event.name)).is_some();
		if !has_it {
			event.name = "CONNECTION_CONNECTED";
		}
		self.sound(&event);
	}

	/// Settings: mute or unmute an event (and its partners, like on and off).
	pub(crate) fn set_sound_event_muted(&self, event: &str, muted: bool) {
		let mut settings = self.settings.borrow().clone();
		let related = sound_packs::related(event);
		settings.sounds.muted_events.retain(|e| !related.contains(&e.as_str()));
		if muted {
			settings.sounds.muted_events.extend(related.iter().map(|e| e.to_string()));
		}
		self.with_store(|s| s.save_settings(&settings));
		*self.settings.borrow_mut() = settings;
		self.refresh_sound_events();
	}

	pub(crate) fn refresh_sound_events(&self) {
		let Some(w) = self.window() else { return };
		let muted = self.settings.borrow().sounds.muted_events.clone();
		let rows: Vec<crate::SoundEventItem> = sound_packs::event_labels()
			.into_iter()
			.map(|(name, label)| crate::SoundEventItem {
				name: name.into(),
				label: label.into(),
				on: !muted.iter().any(|m| m == name),
			})
			.collect();
		w.set_sound_events(ModelRc::new(VecModel::from(rows)));
	}

	/// Save `id` as the chosen pack.
	fn choose_sound_pack(&self, id: &str) {
		let mut settings = self.settings.borrow().clone();
		settings.sounds.pack = id.into();
		self.with_store(|s| s.save_settings(&settings));
		*self.settings.borrow_mut() = settings;
	}

	#[cfg(all(
		feature = "desktop",
		any(target_os = "macos", target_os = "windows", target_os = "linux")
	))]
	pub(crate) fn add_sound_pack(&self) {
		let Some(dir) =
			rfd::FileDialog::new().set_title("Choose a sound pack folder").pick_folder()
		else {
			return;
		};
		match sound_packs::describe(&dir) {
			Some(info) => {
				self.choose_sound_pack(&info.id);
				self.refresh_sound_packs(&info.id);
				self.load_sound_pack(info.id);
			}
			None => {
				if let Some(w) = self.window() {
					w.set_sound_note(
						"That folder is no sound pack: it needs a settings.ini (TeamSpeak 3) or an index.theme (sound theme)."
							.into(),
					);
				}
			}
		}
	}

	/// Pick a folder in Files; `import_sound_pack` then copies it.
	#[cfg(target_os = "ios")]
	pub(crate) fn add_sound_pack(&self) {
		if let Some(w) = self.window() {
			crate::ios::present_sound_pack_picker(&w);
		}
	}

	/// Copy the picked folder's packs on a worker thread and use the first. `folder` keeps
	/// access to it until it is dropped.
	#[cfg(target_os = "ios")]
	pub(crate) fn import_sound_pack(&self, folder: crate::ios::PickedFolder) {
		let Some(sounds_dir) = self.sounds_dir() else { return };
		if let Some(w) = self.window() {
			w.set_sound_note("Copying…".into());
		}
		std::thread::spawn(move || {
			let result = sound_packs::import(folder.path(), &sounds_dir);
			drop(folder);
			let _ = slint::invoke_from_event_loop(move || {
				with_ui(|ui| match result {
					Ok(ids) => {
						let Some(id) = ids.into_iter().next() else { return };
						ui.choose_sound_pack(&id);
						ui.refresh_sound_packs(&id);
						ui.load_sound_pack(id);
					}
					Err(why) => {
						if let Some(w) = ui.window() {
							w.set_sound_note(why.into());
						}
					}
				});
			});
		});
	}

	#[cfg(not(any(
		target_os = "ios",
		all(
			feature = "desktop",
			any(target_os = "macos", target_os = "windows", target_os = "linux")
		)
	)))]
	pub(crate) fn add_sound_pack(&self) {}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn bursts_are_limited() {
		let mut s = Sounds::default();
		let t = Instant::now();
		assert!(s.allow("A", t));
		assert!(!s.allow("A", t + Duration::from_millis(100)), "same event right again");
		assert!(s.allow("A", t + Duration::from_millis(500)));
		for (i, name) in ["B", "C", "D"].iter().enumerate() {
			assert!(s.allow(name, t + Duration::from_millis(600 + i as u64)));
		}
		assert!(!s.allow("E", t + Duration::from_millis(700)), "five in three seconds");
		assert!(s.allow("E", t + Duration::from_secs(4)), "the window moved on");
	}
}
