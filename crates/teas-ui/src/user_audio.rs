//! Each user's own volume and local mute, remembered by their unique id: across sessions,
//! across servers, and when they leave and come back.
//!
//! Saved settings are applied the first time a client shows up in a server's state (on
//! connect, or when they join later), on any tab. Changes are written to the database a
//! moment after the slider stops, so dragging does not write on every step.

use std::collections::HashMap;
use std::time::Duration;

use slint::Timer;
use teas_client::{Action, ConnectionId, ServerState};

use crate::{Ui, with_ui};

/// How long after the last change a volume is written.
const SAVE_DELAY: Duration = Duration::from_millis(500);

#[derive(Default)]
pub struct UserAudio {
	/// Per connection, the clients whose saved settings were applied: client id → unique id.
	applied: HashMap<ConnectionId, HashMap<u16, String>>,
	/// Changes not written yet, by unique id: volume factor and mute.
	pending: HashMap<String, (f32, bool)>,
}

/// Clients in `state` that `applied` has not seen, or whose id now belongs to someone else;
/// they are added to `applied`, and clients that left are dropped from it. Our own client
/// and clients whose unique id is not known yet are skipped.
fn newcomers(applied: &mut HashMap<u16, String>, state: &ServerState) -> Vec<(u16, String)> {
	applied.retain(|id, uid| state.clients.get(id).is_some_and(|c| &c.uid == uid));
	let mut new = Vec::new();
	for (id, c) in &state.clients {
		if *id == state.own_client || c.uid.is_empty() || applied.contains_key(id) {
			continue;
		}
		applied.insert(*id, c.uid.clone());
		new.push((*id, c.uid.clone()));
	}
	new
}

impl Ui {
	/// A server's state arrived: give users who just appeared their saved volume and mute.
	pub(crate) fn restore_user_audio(&self, connection: ConnectionId, state: &ServerState) {
		let new =
			newcomers(self.user_audio.borrow_mut().applied.entry(connection).or_default(), state);
		if new.is_empty() {
			return;
		}
		let saved: Vec<(u16, f32, bool)> = self
			.with_store(|s| {
				let pending = &self.user_audio.borrow().pending;
				let db = s.db.lock().unwrap();
				new.iter()
					.map(|(id, uid)| {
						let (volume, muted) = pending
							.get(uid)
							.copied()
							.or_else(|| db.user_volume(uid).ok().flatten())
							.unwrap_or((1.0, false));
						(*id, volume, muted)
					})
					.collect()
			})
			.unwrap_or_default();
		// Applied to everyone new, defaults included: a client id that comes back may now
		// be someone else, who must not inherit the previous owner's volume.
		for &(client, volume, muted) in &saved {
			self.dispatch(Action::SetUserVolume { connection, client, volume });
			self.dispatch(Action::SetUserMuted { connection, client, muted });
		}
		let set = |view: &mut crate::tree::TreeViewState| {
			for &(client, volume, muted) in &saved {
				if volume == 1.0 {
					view.volumes.remove(&client);
				} else {
					view.volumes.insert(client, volume * 100.0);
				}
				if muted {
					view.local_muted.insert(client);
				} else {
					view.local_muted.remove(&client);
				}
			}
		};
		if self.connection() == connection {
			set(&mut self.view.borrow_mut());
		} else if let Some(p) = self.parked.borrow_mut().get_mut(&connection) {
			set(&mut p.view);
		}
	}

	/// The user changed the volume or local mute of `client` on the tab on screen:
	/// remember it for their unique id. Mutes are written at once, volumes shortly after.
	pub(crate) fn save_user_audio(&self, client: u16, now: bool) {
		let Some(uid) = self
			.state
			.borrow()
			.clients
			.get(&client)
			.map(|c| c.uid.clone())
			.filter(|u| !u.is_empty())
		else {
			return;
		};
		let (volume, muted) = {
			let view = self.view.borrow();
			(
				view.volumes.get(&client).copied().unwrap_or(100.0) / 100.0,
				view.local_muted.contains(&client),
			)
		};
		let first = {
			let mut ua = self.user_audio.borrow_mut();
			let first = ua.pending.is_empty();
			ua.pending.insert(uid, (volume, muted));
			first
		};
		if now {
			self.flush_user_audio();
		} else if first {
			Timer::single_shot(SAVE_DELAY, || with_ui(|ui| ui.flush_user_audio()));
		}
	}

	/// Write the changes not saved yet.
	pub(crate) fn flush_user_audio(&self) {
		let pending = std::mem::take(&mut self.user_audio.borrow_mut().pending);
		if pending.is_empty() {
			return;
		}
		self.with_store(|s| {
			let db = s.db.lock().unwrap();
			for (uid, (volume, muted)) in pending {
				if let Err(e) = db.set_user_volume(&uid, volume, muted) {
					tracing::warn!(%e, "cannot save a user's volume");
				}
			}
		});
	}

	/// A tab closed: its clients are applied afresh if it is opened again.
	pub(crate) fn forget_user_audio(&self, connection: ConnectionId) {
		self.user_audio.borrow_mut().applied.remove(&connection);
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use teas_client::ClientInfo;

	fn state(clients: &[(u16, &str)]) -> ServerState {
		let mut s = ServerState { own_client: 1, ..Default::default() };
		for &(id, uid) in clients {
			s.clients.insert(id, ClientInfo { id, uid: uid.into(), ..Default::default() });
		}
		s
	}

	#[test]
	fn newcomers_once_and_again_when_an_id_changes_hands() {
		let mut applied = HashMap::new();
		let mut new = newcomers(&mut applied, &state(&[(1, "me"), (2, "ann"), (3, "")]));
		new.sort();
		assert_eq!(new, vec![(2, "ann".to_string())], "not ourselves, not without a uid");
		assert!(newcomers(&mut applied, &state(&[(1, "me"), (2, "ann")])).is_empty());
		// The uid arrives later; Ann leaves and Ben gets her id.
		let mut new = newcomers(&mut applied, &state(&[(2, "ben"), (3, "cid")]));
		new.sort();
		assert_eq!(new, vec![(2, "ben".to_string()), (3, "cid".to_string())]);
		// Ann leaves; when she comes back she is new again.
		assert!(newcomers(&mut applied, &state(&[(3, "cid")])).is_empty());
		assert_eq!(newcomers(&mut applied, &state(&[(3, "cid"), (2, "ann")])).len(), 1);
	}
}
