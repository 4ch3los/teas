//! Voice for the UI: the audio engine behind a switch, configured from the settings.
//!
//! The client gets one [`VoiceIo`] for its whole life. Changing a device opens a new
//! [`AudioEngine`] and swaps it in behind that switch, with the same packet channel and the
//! mute and volume state carried over, so connections never notice.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use teas_audio::{
	AudioEngine, DeviceInfo, EngineConfig, InAudioBuf, Level, OutPacket, TalkerId, TransmitMode,
	WhisperTarget,
};
use teas_client::VoiceIo;
use teas_store::{ActivationMode, AudioSettings};
use tokio::sync::mpsc;

/// What the switch remembers, to restore on a new engine.
#[derive(Default)]
struct Carried {
	capture_muted: bool,
	output_muted: bool,
	volumes: HashMap<TalkerId, f32>,
	muted: HashMap<TalkerId, bool>,
	whisper: Option<WhisperTarget>,
}

#[derive(Default)]
struct Switch {
	engine: Mutex<Option<Arc<AudioEngine>>>,
	carried: Mutex<Carried>,
}

impl Switch {
	fn engine(&self) -> Option<Arc<AudioEngine>> {
		self.engine.lock().unwrap().clone()
	}
}

impl VoiceIo for Switch {
	fn play(&self, id: TalkerId, packet: InAudioBuf) -> bool {
		self.engine().is_some_and(|e| e.play(id, packet))
	}

	fn talkers(&self) -> Vec<TalkerId> {
		self.engine().map(|e| e.mixer().talkers()).unwrap_or_default()
	}

	fn remove_connection(&self, connection: u64) {
		if let Some(e) = self.engine() {
			e.mixer().remove_connection(connection);
		}
	}

	fn set_capture_muted(&self, muted: bool) {
		self.carried.lock().unwrap().capture_muted = muted;
		if let Some(e) = self.engine() {
			e.capture().set_muted(muted);
		}
	}

	fn set_output_muted(&self, muted: bool) {
		self.carried.lock().unwrap().output_muted = muted;
		if let Some(e) = self.engine() {
			e.mixer().set_output_muted(muted);
		}
	}

	fn set_push_to_talk(&self, pressed: bool) {
		if let Some(e) = self.engine() {
			e.capture().set_push_to_talk(pressed);
		}
	}

	fn set_user_volume(&self, id: TalkerId, volume: f32) {
		self.carried.lock().unwrap().volumes.insert(id, volume);
		if let Some(e) = self.engine() {
			e.mixer().set_user_volume(id, volume);
		}
	}

	fn set_user_muted(&self, id: TalkerId, muted: bool) {
		self.carried.lock().unwrap().muted.insert(id, muted);
		if let Some(e) = self.engine() {
			e.mixer().set_user_muted(id, muted);
		}
	}

	fn set_whisper(&self, target: Option<WhisperTarget>) {
		self.carried.lock().unwrap().whisper = target.clone();
		if let Some(e) = self.engine() {
			e.capture().set_whisper(target);
		}
	}

	fn is_transmitting(&self) -> bool {
		self.engine().is_some_and(|e| e.capture().is_transmitting())
	}
}

/// The UI's handle on voice.
pub struct Audio {
	switch: Arc<Switch>,
	packets: mpsc::Sender<OutPacket>,
	/// Devices the running (or starting) engine opens, to skip restarts that change nothing.
	opened: Arc<Mutex<Option<Devices>>>,
	/// Bumped by every start; a slower, older start does not install its engine.
	generation: Arc<AtomicU64>,
}

type Devices = (Option<String>, Option<String>);

impl Audio {
	/// The audio side of a client: what to hand to `ClientConfig`. No devices are open yet.
	pub fn new() -> (Self, Arc<dyn VoiceIo>, mpsc::Receiver<OutPacket>) {
		let (packets, rx) = mpsc::channel(64);
		let switch = Arc::new(Switch::default());
		let voice: Arc<dyn VoiceIo> = switch.clone();
		let audio = Self { switch, packets, opened: Arc::default(), generation: Arc::default() };
		(audio, voice, rx)
	}

	/// Open the devices in `settings` (unless already open) and apply the rest of them.
	///
	/// Opening runs on its own thread and `done` is called there with the outcome: it can
	/// take a while, and on iOS the system's microphone prompt needs the main thread free.
	/// An error is a sentence for the user. Without microphone access the speakers still
	/// play, and `done` gets the error that says so.
	pub fn start(
		&self,
		settings: &AudioSettings,
		done: impl FnOnce(Result<(), String>) + Send + 'static,
	) {
		let devices = (settings.input_device.clone(), settings.output_device.clone());
		if self.opened.lock().unwrap().as_ref() == Some(&devices) && self.switch.engine().is_some()
		{
			self.apply(settings);
			done(Ok(()));
			return;
		}
		let generation = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
		*self.opened.lock().unwrap() = Some(devices.clone());
		let (switch, packets, settings) =
			(self.switch.clone(), self.packets.clone(), settings.clone());
		let (opened, current) = (self.opened.clone(), self.generation.clone());
		std::thread::spawn(move || {
			// Close the old devices first: some cannot be opened twice.
			*switch.engine.lock().unwrap() = None;
			let started = AudioEngine::start(
				EngineConfig {
					input_device: devices.0.clone(),
					output_device: devices.1.clone(),
					capture: true,
				},
				teas_audio::platform_session(),
				packets,
			);
			if current.load(Ordering::SeqCst) != generation {
				// A newer start has taken over; it will report.
				return;
			}
			match started {
				Ok(engine) => {
					restore(&engine, &switch.carried.lock().unwrap());
					apply(&engine, &settings);
					let microphone = engine.has_microphone();
					*switch.engine.lock().unwrap() = Some(Arc::new(engine));
					done(if microphone { Ok(()) } else { Err(NO_MICROPHONE.into()) });
				}
				Err(e) => {
					*opened.lock().unwrap() = None;
					done(Err(format!(
						"Cannot open the microphone or speakers: {e}. Pick another device."
					)));
				}
			}
		});
	}

	/// Settings that apply without reopening devices.
	pub fn apply(&self, settings: &AudioSettings) {
		if let Some(engine) = self.switch.engine() {
			apply(&engine, settings);
		}
	}

	pub fn is_running(&self) -> bool {
		self.switch.engine().is_some()
	}

	/// Input level of the last 20 ms, for meters.
	pub fn level(&self) -> Option<Level> {
		self.switch.engine().map(|e| e.capture().level())
	}

	pub fn set_push_to_talk(&self, pressed: bool) {
		self.switch.set_push_to_talk(pressed);
	}

	/// Play a notification sound at `volume` (0.0..=1.0); nothing while no device is open.
	pub fn play_cue(&self, cue: teas_audio::Cue, volume: f32) {
		if let Some(engine) = self.switch.engine() {
			engine.mixer().set_cue_volume(1.0);
			engine.play_cue(cue, volume);
		}
	}

	/// Reopen audio streams on the current route (used on iOS when CallKit activates the
	/// audio session).
	#[cfg(target_os = "ios")]
	pub fn reopen(&self) {
		if let Some(engine) = self.switch.engine() {
			engine.reopen();
		}
	}

	/// Close audio streams and deactivate the platform audio session (used on iOS when a
	/// CallKit call is held or ended so the mic is released and car audio can resume).
	#[cfg(target_os = "ios")]
	pub fn stop(&self) {
		self.generation.fetch_add(1, Ordering::SeqCst);
		*self.opened.lock().unwrap() = None;
		*self.switch.engine.lock().unwrap() = None;
	}
}

/// Mute, volumes and whisper from before a device change.
fn restore(engine: &AudioEngine, carried: &Carried) {
	{
		let mut capture = engine.capture();
		capture.set_muted(carried.capture_muted);
		capture.set_whisper(carried.whisper.clone());
	}
	let mut mixer = engine.mixer();
	mixer.set_output_muted(carried.output_muted);
	for (id, v) in &carried.volumes {
		mixer.set_user_volume(*id, *v);
	}
	for (id, m) in &carried.muted {
		mixer.set_user_muted(*id, *m);
	}
}

fn apply(engine: &AudioEngine, settings: &AudioSettings) {
	{
		let mut capture = engine.capture();
		capture.set_mode(transmit_mode(settings));
		capture.set_noise_suppression(settings.noise_suppression);
		capture.set_gain(settings.input_gain);
	}
	let mut mixer = engine.mixer();
	mixer.set_master_volume(settings.master_volume);
	mixer.set_leveling(settings.even_out_voices);
}

pub fn transmit_mode(settings: &AudioSettings) -> TransmitMode {
	match settings.activation {
		ActivationMode::VoiceActivation => {
			TransmitMode::VoiceActivation { threshold_db: settings.vad_threshold_db }
		}
		ActivationMode::PushToTalk => TransmitMode::PushToTalk,
		ActivationMode::Continuous => TransmitMode::Continuous,
	}
}

/// Device names for a picker: "System default" first, then the devices.
pub fn device_choices(devices: teas_audio::Result<Vec<DeviceInfo>>) -> Vec<String> {
	let mut names = vec![DEFAULT_DEVICE.to_string()];
	match devices {
		Ok(list) => names.extend(list.into_iter().map(|d| d.name)),
		Err(e) => tracing::warn!(%e, "cannot list audio devices"),
	}
	names
}

const NO_MICROPHONE: &str = "Teas may not use the microphone, so others cannot hear you. \
	Allow it in Settings → Privacy & Security → Microphone, then restart Teas.";

/// The picker entry that stands for `None`.
pub const DEFAULT_DEVICE: &str = "System default";

/// Picker entry → setting.
pub fn device_setting(choice: &str) -> Option<String> {
	(choice != DEFAULT_DEVICE && !choice.is_empty()).then(|| choice.to_string())
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn modes_and_device_choices() {
		let mut s = AudioSettings { vad_threshold_db: -30.0, ..Default::default() };
		assert_eq!(transmit_mode(&s), TransmitMode::VoiceActivation { threshold_db: -30.0 });
		s.activation = ActivationMode::PushToTalk;
		assert_eq!(transmit_mode(&s), TransmitMode::PushToTalk);

		assert_eq!(device_setting(DEFAULT_DEVICE), None);
		assert_eq!(device_setting("Shure MV7"), Some("Shure MV7".into()));
		let none: teas_audio::Result<Vec<DeviceInfo>> = Ok(vec![]);
		assert_eq!(device_choices(none), vec![DEFAULT_DEVICE.to_string()]);
	}

	#[test]
	fn switch_without_engine_is_silent() {
		let (audio, voice, _rx) = Audio::new();
		assert!(!audio.is_running());
		assert!(audio.level().is_none());
		voice.set_capture_muted(true);
		assert!(!voice.is_transmitting());
		assert!(voice.talkers().is_empty());
	}
}
