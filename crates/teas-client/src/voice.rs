//! The voice session: which connection carries our voice, and its state.
//!
//! This is a first-class object so that CallKit on iOS (and Android's telecom API) can drive
//! it: start, hold, resume, mute and end map one to one onto call actions.

use teas_audio::{InAudioBuf, TalkerId, WhisperTarget};

use crate::state::ConnectionId;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VoicePhase {
	/// No connection carries voice.
	Idle,
	Active,
	/// Paused by the system (phone call) or the user. Nothing is sent or played.
	Held,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VoiceState {
	pub phase: VoicePhase,
	pub connection: Option<ConnectionId>,
	pub input_muted: bool,
	pub output_muted: bool,
}

impl Default for VoiceState {
	fn default() -> Self {
		Self { phase: VoicePhase::Idle, connection: None, input_muted: false, output_muted: false }
	}
}

impl VoiceState {
	/// Whether the microphone is off for the user and everyone else: muted itself, or
	/// because the sound is muted. Who cannot hear the others does not talk either; unmuting
	/// the sound brings back the microphone's own setting (`input_muted`).
	pub fn mic_off(&self) -> bool {
		self.input_muted || self.output_muted
	}

	/// Whether captured audio is sent at all.
	pub fn captures(&self) -> bool {
		self.phase == VoicePhase::Active && !self.mic_off()
	}

	/// Whether captured audio should go to `connection`.
	pub fn sends_to(&self, connection: ConnectionId) -> bool {
		self.captures() && self.connection == Some(connection)
	}

	/// Whether audio received on `connection` should be played.
	pub fn plays_from(&self, _connection: ConnectionId) -> bool {
		// All tabs are audible, like the official client, unless the session is held.
		self.phase != VoicePhase::Held && !self.output_muted
	}

	pub fn start(&mut self, connection: ConnectionId) {
		self.connection = Some(connection);
		self.phase = VoicePhase::Active;
	}

	pub fn hold(&mut self) {
		if self.phase == VoicePhase::Active {
			self.phase = VoicePhase::Held;
		}
	}

	pub fn resume(&mut self) {
		if self.phase == VoicePhase::Held {
			self.phase = VoicePhase::Active;
		}
	}

	pub fn end(&mut self) {
		self.phase = VoicePhase::Idle;
		self.connection = None;
	}

	/// The voice connection went away.
	pub fn connection_closed(&mut self, connection: ConnectionId) {
		if self.connection == Some(connection) {
			self.end();
		}
	}
}

/// What the client needs from the audio pipeline.
///
/// Implemented for [`teas_audio::AudioEngine`]; tests and headless tools can pass `None`
/// or their own implementation.
pub trait VoiceIo: Send + Sync {
	/// Queue a received packet. Returns `true` if the talker just started.
	fn play(&self, id: TalkerId, packet: InAudioBuf) -> bool;
	/// Talkers with audio queued right now.
	fn talkers(&self) -> Vec<TalkerId>;
	fn remove_connection(&self, connection: u64);
	fn set_capture_muted(&self, muted: bool);
	fn set_output_muted(&self, muted: bool);
	fn set_push_to_talk(&self, pressed: bool);
	fn set_user_volume(&self, id: TalkerId, volume: f32);
	fn set_user_muted(&self, id: TalkerId, muted: bool);
	fn set_whisper(&self, target: Option<WhisperTarget>);
	fn is_transmitting(&self) -> bool;
}

impl VoiceIo for teas_audio::AudioEngine {
	fn play(&self, id: TalkerId, packet: InAudioBuf) -> bool {
		teas_audio::AudioEngine::play(self, id, packet)
	}

	fn talkers(&self) -> Vec<TalkerId> {
		self.mixer().talkers()
	}

	fn remove_connection(&self, connection: u64) {
		self.mixer().remove_connection(connection)
	}

	fn set_capture_muted(&self, muted: bool) {
		self.capture().set_muted(muted)
	}

	fn set_output_muted(&self, muted: bool) {
		self.mixer().set_output_muted(muted)
	}

	fn set_push_to_talk(&self, pressed: bool) {
		self.capture().set_push_to_talk(pressed)
	}

	fn set_user_volume(&self, id: TalkerId, volume: f32) {
		self.mixer().set_user_volume(id, volume)
	}

	fn set_user_muted(&self, id: TalkerId, muted: bool) {
		self.mixer().set_user_muted(id, muted)
	}

	fn set_whisper(&self, target: Option<WhisperTarget>) {
		self.capture().set_whisper(target)
	}

	fn is_transmitting(&self) -> bool {
		self.capture().is_transmitting()
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn call_like_transitions() {
		let a = ConnectionId(1);
		let b = ConnectionId(2);
		let mut v = VoiceState::default();
		assert!(!v.sends_to(a));

		v.start(a);
		assert!(v.sends_to(a));
		assert!(!v.sends_to(b));

		v.hold();
		assert!(!v.sends_to(a));
		assert!(!v.plays_from(b));
		v.resume();
		assert!(v.sends_to(a));

		v.input_muted = true;
		assert!(!v.sends_to(a));
		assert!(v.plays_from(a));

		// Muting the sound silences the microphone too, without changing its own setting.
		v.input_muted = false;
		v.output_muted = true;
		assert!(v.mic_off() && !v.captures() && !v.sends_to(a));
		assert!(!v.input_muted);
		v.output_muted = false;
		assert!(v.sends_to(a));

		v.connection_closed(b);
		assert_eq!(v.connection, Some(a));
		v.connection_closed(a);
		assert_eq!(v.phase, VoicePhase::Idle);
	}
}
