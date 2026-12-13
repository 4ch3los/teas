//! Change notifications published to all front ends.

use std::sync::Arc;

use crate::bans::{Ban, BanListError};
use crate::chat::{ChatKey, ChatMessage};
use crate::files::{FileEntry, TransferInfo};
use crate::permissions::{
	GroupKind, GroupMember, PermissionDef, PermissionTarget, PermissionValue,
};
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
	/// An icon of the server was downloaded ([`crate::Action::FetchIcon`]). Icons belong
	/// to the server; ids mean nothing elsewhere.
	Icon {
		connection: ConnectionId,
		icon: u32,
		data: Arc<[u8]>,
	},
	/// What a link shows ([`crate::Action::FetchLinkPreview`]), or why there is nothing.
	LinkPreview {
		url: String,
		preview: Result<crate::LinkPreview, String>,
	},
	/// An image from the web was downloaded ([`crate::Action::FetchImage`]).
	Image {
		url: String,
		data: Arc<[u8]>,
	},
	/// The files of a channel folder ([`crate::Action::ListFiles`]), folders first, by name.
	/// An error is the server's answer, such as a wrong channel password.
	FileList {
		connection: ConnectionId,
		channel: u64,
		path: String,
		files: Result<Vec<FileEntry>, String>,
	},
	/// Something in this folder was created, renamed or deleted by us; list it again.
	FilesChanged {
		connection: ConnectionId,
		channel: u64,
		path: String,
	},
	/// The permissions the server knows ([`crate::Action::ListPermissionDefinitions`]).
	PermissionDefinitions {
		connection: ConnectionId,
		list: Result<Arc<[PermissionDef]>, String>,
	},
	/// The permissions set on a target ([`crate::Action::ListPermissions`]), in the
	/// server's order. An error is the server's answer, such as a missing permission.
	Permissions {
		connection: ConnectionId,
		target: PermissionTarget,
		values: Result<Vec<PermissionValue>, String>,
	},
	/// Who is in a group ([`crate::Action::ListGroupMembers`]), by channel, then name.
	GroupMembers {
		connection: ConnectionId,
		kind: GroupKind,
		group: u64,
		members: Result<Vec<GroupMember>, String>,
	},
	/// The server's bans ([`crate::Action::ListBans`]), in the server's order. An empty
	/// list is `Ok`; an error says whether the permission is missing.
	Bans {
		connection: ConnectionId,
		bans: Result<Vec<Ban>, BanListError>,
	},
	/// A transfer started, moved on, or ended.
	Transfer(TransferInfo),
	/// Something worth a sound or a spoken line, named like TeamSpeak 3 sound pack events.
	Sound(crate::SoundEvent),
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
			| Notification::Avatar { connection, .. }
			| Notification::Icon { connection, .. }
			| Notification::FileList { connection, .. }
			| Notification::FilesChanged { connection, .. }
			| Notification::PermissionDefinitions { connection, .. }
			| Notification::Permissions { connection, .. }
			| Notification::GroupMembers { connection, .. }
			| Notification::Bans { connection, .. } => Some(*connection),
			Notification::Transfer(t) => Some(t.connection),
			Notification::Sound(e) => e.connection,
			Notification::OwnTalking { .. }
			| Notification::Voice(_)
			| Notification::Image { .. }
			| Notification::LinkPreview { .. } => None,
		}
	}
}
