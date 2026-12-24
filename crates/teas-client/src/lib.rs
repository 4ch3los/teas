//! The centre of Teas: server connections, typed state, actions and notifications.
//!
//! Front ends hold a [`Client`], send it [`Action`]s and subscribe to [`Notification`]s.
//! Nothing above this crate talks to `tsclientlib` directly.

mod account;
mod action;
mod admin;
mod bans;
mod bookmark;
mod chat;
mod client;
mod connection;
pub mod files;
mod identity;
mod media;
pub mod myteamspeak;
mod notify;
mod permissions;
mod preview;
mod replay;
pub mod scot;
pub mod screen_share;
mod server_log;
mod sound_event;
mod state;
pub mod teamspeak;
pub mod update;
mod voice;

pub use account::{Account, AccountError, SyncReport};
pub use action::{Action, ChannelProperties, ConnectParams, LifecycleEvent, MessageTarget};
pub use bans::{Ban, BanListError};
pub use bookmark::{BookmarkError, Bookmarks, PasswordChange};
pub use chat::{ChatBuffers, ChatKey, ChatMessage};
pub use client::{Client, ClientConfig};
pub use files::{FileEntry, TransferId, TransferInfo, TransferKind, TransferState};
pub use identity::{DEFAULT_LEVEL, Identities, IdentityError, IdentityInfo, ImportCandidate};
pub use media::FIRST_SERVER_ICON;
pub use notify::Notification;
pub use permissions::{
	GRANT, GroupKind, GroupMember, GroupUse, PermissionDef, PermissionTarget, PermissionValue,
	permission_category,
};
pub use preview::{LinkPreview, fetch as fetch_link_preview};
pub use replay::{RecordedLine, Recording, ReplayError, redact_command};
pub use sound_event::SoundEvent;
pub use state::{
	ChannelInfo, ChannelKind, ChannelLifetime, ClientConnection, ClientDetails, ClientInfo,
	ConnectionId, ConnectionStatus, GroupInfo, ServerInfo, ServerState, SpacerAlign, TreeRow,
	parse_spacer,
};
pub use voice::{VoiceIo, VoicePhase, VoiceState};

/// Create a new identity and return it in TeamSpeak's `<counter>V<key>` export format,
/// together with its public unique id.
pub fn create_identity() -> (String, String) {
	let identity = tsclientlib::Identity::create();
	(connection::export_identity(&identity), identity.key().to_pub().get_uid())
}
