//! Change notifications published to all front ends.

use std::sync::Arc;

use crate::chat::{ChatKey, ChatMessage};
use crate::state::{ConnectionId, ConnectionStatus, ServerState};
use crate::voice::VoiceState;

#[derive(Clone, Debug)]
pub enum Notification {
	/// A connection was opened, reconnected, failed or closed.
	Status {
		connection: ConnectionId,
		status: ConnectionStatus,
	},
	/// The server state changed. Carries the full new snapshot; it is cheap to clone.
	State {
		connection: ConnectionId,
		state: Arc<ServerState>,
	},
	/// A chat message arrived (or our own was echoed back).
	Message {
		connection: ConnectionId,
		chat: ChatKey,
		message: ChatMessage,
	},
	Poke {
		connection: ConnectionId,
		from: u16,
		from_name: String,
		text: String,
	},
	/// A remote client started or stopped talking.
	Talking {
		connection: ConnectionId,
		client: u16,
		talking: bool,
	},
	/// We started or stopped sending voice.
	OwnTalking {
		talking: bool,
	},
	/// A command was rejected by the server, e.g. a wrong channel password.
	CommandFailed {
		connection: ConnectionId,
		what: String,
		error: String,
	},
	/// A new identity was created for a connection and should be saved.
	IdentityCreated {
		connection: ConnectionId,
		export: String,
		uid: String,
	},
	/// The server required a higher security level and the connection raised it. Save the
	/// new export over the old one (see `Identities::update_from_connection`) so the work is
	/// not repeated next time.
	IdentityUpgraded {
		connection: ConnectionId,
		export: String,
		level: u8,
	},
	Voice(VoiceState),
	/// A client's avatar was downloaded ([`crate::Action::FetchAvatar`]). `hash` is the
	/// client's `avatar_hash` at the time, so front ends can cache by it.
	Avatar {
		connection: ConnectionId,
		uid: String,
		hash: String,
		data: Arc<[u8]>,
	},
	/// An image from the web was downloaded ([`crate::Action::FetchImage`]).
	Image {
		url: String,
		data: Arc<[u8]>,
	},
}

impl Notification {
	pub fn connection(&self) -> Option<ConnectionId> {
		match self {
			Notification::Status { connection, .. }
			| Notification::State { connection, .. }
			| Notification::Message { connection, .. }
			| Notification::Poke { connection, .. }
			| Notification::Talking { connection, .. }
			| Notification::CommandFailed { connection, .. }
			| Notification::IdentityCreated { connection, .. }
			| Notification::IdentityUpgraded { connection, .. }
			| Notification::Avatar { connection, .. } => Some(*connection),
			Notification::OwnTalking { .. }
			| Notification::Voice(_)
			| Notification::Image { .. } => None,
		}
	}
}
