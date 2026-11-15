use std::collections::{HashMap, HashSet};

use crate::Cue;

use tsclientlib::audio::AudioHandler;
use tsproto_packets::packets::InAudioBuf;

/// One remote talker: a client on one of our server connections.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TalkerId {
	pub connection: u64,
	pub client: u16,
}

/// Mixes all incoming voice streams into one interleaved stereo 48 kHz buffer.
///
/// Jitter buffering, packet-loss concealment and decoding come from `tsclientlib`'s
/// [`AudioHandler`]. This adds per-user volume, local mute and master volume.
pub struct Mixer {
	handler: AudioHandler<TalkerId>,
	volumes: HashMap<TalkerId, f32>,
	muted: HashSet<TalkerId>,
	master: f32,
	output_muted: bool,
	/// Notification sounds being played, with their position (in samples) and gain.
	cues: Vec<(Cue, usize, f32)>,
	cue_volume: f32,
}

/// Notification sounds playing at once, at most; the oldest makes room.
const MAX_CUES: usize = 4;

impl Default for Mixer {
	fn default() -> Self {
		Self::new()
	}
}

impl Mixer {
	pub fn new() -> Self {
		Self {
			handler: AudioHandler::new(),
			volumes: HashMap::new(),
			muted: HashSet::new(),
			master: 1.0,
			output_muted: false,
			cues: Vec::new(),
			cue_volume: 0.8,
		}
	}

	/// Queue a received packet. Returns `true` when this talker just started talking.
	pub fn push(&mut self, id: TalkerId, packet: InAudioBuf) -> bool {
		if self.muted.contains(&id) {
			return false;
		}
		match self.handler.handle_packet(id, packet) {
			Ok(started) => {
				if let Some(id) = started
					&& let Some(q) = self.handler.get_mut_queues().get_mut(&id)
				{
					q.volume = self.volumes.get(&id).copied().unwrap_or(1.0);
				}
				started.is_some()
			}
			Err(error) => {
				tracing::debug!(%error, ?id, "dropping audio packet");
				false
			}
		}
	}

	/// Fill an interleaved stereo buffer. Returns the talkers that stopped talking.
	pub fn fill(&mut self, buf: &mut [f32]) -> Vec<TalkerId> {
		buf.fill(0.0);
		let stopped = self.handler.fill_buffer(buf);
		let gain = if self.output_muted { 0.0 } else { self.master };
		for s in buf.iter_mut() {
			*s *= gain;
		}
		// Notification sounds play even with the speakers muted: muting is about voices,
		// and "sound muted" is itself a notification.
		for (cue, pos, cue_gain) in &mut self.cues {
			let gain = *cue_gain * self.cue_volume;
			let rest = &cue.0[*pos..];
			let n = rest.len().min(buf.len());
			for (out, s) in buf.iter_mut().zip(&rest[..n]) {
				*out += s * gain;
			}
			*pos += n;
		}
		self.cues.retain(|(cue, pos, _)| *pos < cue.0.len());
		for s in buf.iter_mut() {
			*s = s.clamp(-1.0, 1.0);
		}
		stopped
	}

	/// Play a notification sound over the voices; `gain` 0.0..=1.0 on top of the cue volume.
	pub fn play_cue(&mut self, cue: Cue, gain: f32) {
		if self.cues.len() >= MAX_CUES {
			self.cues.remove(0);
		}
		self.cues.push((cue, 0, gain.clamp(0.0, 1.0)));
	}

	/// Volume of notification sounds, 0.0..=1.0.
	pub fn set_cue_volume(&mut self, volume: f32) {
		self.cue_volume = volume.clamp(0.0, 1.0);
	}

	/// Talkers that currently have audio queued.
	pub fn talkers(&self) -> Vec<TalkerId> {
		self.handler.get_queues().keys().copied().collect()
	}

	pub fn set_user_volume(&mut self, id: TalkerId, volume: f32) {
		let volume = volume.clamp(0.0, 4.0);
		self.volumes.insert(id, volume);
		if let Some(q) = self.handler.get_mut_queues().get_mut(&id) {
			q.volume = volume;
		}
	}

	pub fn set_user_muted(&mut self, id: TalkerId, muted: bool) {
		if muted {
			self.muted.insert(id);
			self.handler.get_mut_queues().remove(&id);
		} else {
			self.muted.remove(&id);
		}
	}

	pub fn set_master_volume(&mut self, volume: f32) {
		self.master = volume.clamp(0.0, 2.0);
	}

	pub fn set_output_muted(&mut self, muted: bool) {
		self.output_muted = muted;
	}

	/// Drop all queued audio, e.g. after a reconnect.
	pub fn reset(&mut self) {
		self.handler.reset();
	}

	/// Forget all talkers of one connection, e.g. when it closes.
	pub fn remove_connection(&mut self, connection: u64) {
		self.handler.get_mut_queues().retain(|id, _| id.connection != connection);
		self.volumes.retain(|id, _| id.connection != connection);
		self.muted.retain(|id| id.connection != connection);
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn silent_when_nobody_talks() {
		let mut m = Mixer::new();
		let mut buf = vec![1.0; 1920];
		assert!(m.fill(&mut buf).is_empty());
		assert!(buf.iter().all(|s| *s == 0.0));
		assert!(m.talkers().is_empty());
	}

	#[test]
	fn cues_play_once_over_muted_output() {
		let mut m = Mixer::new();
		m.set_output_muted(true);
		m.set_cue_volume(1.0);
		m.play_cue(Cue(vec![0.5; 3000].into()), 0.5);
		let mut buf = vec![0.0; 1920];
		m.fill(&mut buf);
		assert!(buf.iter().all(|s| (*s - 0.25).abs() < 1e-6));
		m.fill(&mut buf);
		assert!((buf[0] - 0.25).abs() < 1e-6 && buf[1080] == 0.0, "the rest, then silence");
		m.fill(&mut buf);
		assert!(buf.iter().all(|s| *s == 0.0), "played once");
	}
}
