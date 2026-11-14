use std::collections::{HashMap, HashSet};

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
}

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
			*s = (*s * gain).clamp(-1.0, 1.0);
		}
		stopped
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
}
