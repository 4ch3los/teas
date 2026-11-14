//! Voice for the UI: the audio engine behind a switch, configured from the settings.
//!
//! The client gets one [`VoiceIo`] for its whole life. Changing a device opens a new
//! [`AudioEngine`] and swaps it in behind that switch, with the same packet channel and the
//! mute and volume state carried over, so connections never notice.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use teas_audio::{
	AudioEngine, DeviceInfo, EngineConfig, InAudioBuf, Level, NoopSession, OutPacket, TalkerId,
	TransmitMode, WhisperTarget,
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
	/// Devices the running engine opened, to skip restarts that change nothing.
	opened: Option<(Option<String>, Option<String>)>,
}

impl Audio {
	/// The audio side of a client: what to hand to `ClientConfig`. No devices are open yet.
	pub fn new() -> (Self, Arc<dyn VoiceIo>, mpsc::Receiver<OutPacket>) {
		let (packets, rx) = mpsc::channel(64);
		let switch = Arc::new(Switch::default());
		let voice: Arc<dyn VoiceIo> = switch.clone();
		(Self { switch, packets, opened: None }, voice, rx)
	}

	/// Open the devices in `settings` (unless already open) and apply the rest of them.
	pub fn start(&mut self, settings: &AudioSettings) -> anyhow::Result<()> {
		let devices = (settings.input_device.clone(), settings.output_device.clone());
		if self.opened.as_ref() != Some(&devices) || self.switch.engine().is_none() {
			// Close the old devices first: some cannot be opened twice.
			*self.switch.engine.lock().unwrap() = None;
			self.opened = None;
			let engine = AudioEngine::start(
				EngineConfig {
					input_device: devices.0.clone(),
					output_device: devices.1.clone(),
					capture: true,
				},
				Box::new(NoopSession),
				self.packets.clone(),
			)?;
			{
				let carried = self.switch.carried.lock().unwrap();
				let mut capture = engine.capture();
				capture.set_muted(carried.capture_muted);
				capture.set_whisper(carried.whisper.clone());
				drop(capture);
				let mut mixer = engine.mixer();
				mixer.set_output_muted(carried.output_muted);
				for (id, v) in &carried.volumes {
					mixer.set_user_volume(*id, *v);
				}
				for (id, m) in &carried.muted {
					mixer.set_user_muted(*id, *m);
				}
			}
			*self.switch.engine.lock().unwrap() = Some(Arc::new(engine));
			self.opened = Some(devices);
		}
		self.apply(settings);
		Ok(())
	}

	/// Settings that apply without reopening devices.
	pub fn apply(&self, settings: &AudioSettings) {
		let Some(engine) = self.switch.engine() else { return };
		{
			let mut capture = engine.capture();
			capture.set_mode(transmit_mode(settings));
			capture.set_noise_suppression(settings.noise_suppression);
			capture.set_gain(settings.input_gain);
		}
		engine.mixer().set_master_volume(settings.master_volume);
	}

	/// Close the devices (for example when audio fails or the user turns it off).
	pub fn stop(&mut self) {
		*self.switch.engine.lock().unwrap() = None;
		self.opened = None;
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
