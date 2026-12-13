//! Everything a front end can ask the client to do.

use std::sync::Arc;

use crate::files::TransferId;
use crate::permissions::{GroupKind, PermissionTarget, PermissionValue};
use crate::state::{ChannelInfo, ChannelLifetime, ConnectionId};

/// Parameters for opening a server tab.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConnectParams {
	/// Host, host:port, or a nickname resolved through the TeamSpeak server list.
	pub address: String,
	pub nickname: String,
	/// Identity in TeamSpeak's `<counter>V<key>` export format. `None` creates a new one.
	pub identity: Option<String>,
	pub server_password: Option<String>,
	/// Channel path like `Lobby/Sub`, joined right after connecting.
	pub default_channel: Option<String>,
	pub default_channel_password: Option<String>,
	/// Log commands and packets for debugging.
	pub verbose: u8,
}

/// Where to send a text message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MessageTarget {
	Server,
	/// Our current channel. TeamSpeak only allows writing to the channel one is in.
	Channel,
	Client(u16),
}

/// Settings of a channel to create or change. `None` leaves a setting as it is (or at the
/// server's default when creating).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChannelProperties {
	pub name: Option<String>,
	pub topic: Option<String>,
	/// BBCode.
	pub description: Option<String>,
	/// A new password; `Some("")` removes it.
	pub password: Option<String>,
	pub lifetime: Option<ChannelLifetime>,
	/// Make this the channel new users join. Only `true` means something: a server always
	/// has one default channel, so the flag moves rather than being cleared.
	pub is_default: Option<bool>,
	/// `Some(None)` is unlimited.
	pub max_clients: Option<Option<u32>>,
	/// Opus quality, 0..=10.
	pub codec_quality: Option<u8>,
	pub needed_talk_power: Option<i32>,
}

impl ChannelProperties {
	/// Nothing to change.
	pub fn is_empty(&self) -> bool {
		*self == Self::default()
	}

	/// Only what differs from the channel as it is. Servers refuse an edit that "changes"
	/// the name to the name it already has, so unchanged settings must not be sent.
	pub fn changes_from(&self, current: &ChannelInfo) -> Self {
		fn keep<T: PartialEq + Clone>(new: &Option<T>, old: &T) -> Option<T> {
			new.as_ref().filter(|n| *n != old).cloned()
		}
		Self {
			name: keep(&self.name, &current.name),
			topic: keep(&self.topic, &current.topic),
			// Unknown until asked for: an edited description is always sent.
			description: match &current.description {
				Some(old) => keep(&self.description, old),
				None => self.description.clone(),
			},
			password: match self.password.as_deref() {
				// Removing a password the channel does not have changes nothing.
				Some("") if !current.has_password => None,
				_ => self.password.clone(),
			},
			lifetime: keep(&self.lifetime, &current.lifetime),
			is_default: self.is_default.filter(|&d| d && !current.is_default),
			max_clients: keep(&self.max_clients, &current.max_clients),
			codec_quality: self.codec_quality.filter(|q| Some(*q) != current.codec_quality),
			needed_talk_power: keep(&self.needed_talk_power, &current.needed_talk_power),
		}
	}
}

/// Platform lifecycle events. iOS delivers all of them; desktop mostly none.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LifecycleEvent {
	/// The app is going to the background or the screen locks.
	Suspend,
	Resume,
	/// The network path changed (Wi-Fi to cellular, VPN up/down, ...).
	NetworkChanged,
	/// A phone call or another app took the audio session.
	AudioInterruptionBegan,
	AudioInterruptionEnded,
}

/// A request from the front end. The UI never calls `tsclientlib` directly.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
	/// Close a server tab. New tabs are opened with [`crate::Client::connect`].
	Disconnect {
		connection: ConnectionId,
		message: Option<String>,
	},
	/// Retry a failed connection now.
	Reconnect {
		connection: ConnectionId,
	},
	SwitchChannel {
		connection: ConnectionId,
		channel: u64,
		password: Option<String>,
	},
	/// Move another user (needs the permission on the server).
	MoveClient {
		connection: ConnectionId,
		client: u16,
		channel: u64,
	},
	SendMessage {
		connection: ConnectionId,
		target: MessageTarget,
		text: String,
	},
	Poke {
		connection: ConnectionId,
		client: u16,
		text: String,
	},
	/// Kick a user from their channel (back to the default channel) or off the server.
	Kick {
		connection: ConnectionId,
		client: u16,
		from_server: bool,
		reason: Option<String>,
	},
	/// Ban a user; `None` bans permanently.
	Ban {
		connection: ConnectionId,
		client: u16,
		duration: Option<std::time::Duration>,
		reason: Option<String>,
	},
	SetInputMuted(bool),
	SetOutputMuted(bool),
	SetAway {
		connection: ConnectionId,
		message: Option<String>,
	},
	/// Create a channel under `parent` (0 for the top level), sorted after the sibling
	/// `after` (`None` puts it last). Needs `properties.name`.
	CreateChannel {
		connection: ConnectionId,
		parent: u64,
		after: Option<u64>,
		properties: ChannelProperties,
	},
	/// Change a channel. Send only what changed ([`ChannelProperties::changes_from`]).
	EditChannel {
		connection: ConnectionId,
		channel: u64,
		properties: ChannelProperties,
	},
	/// Delete a channel. Without `force` the server refuses while users or sub-channels are
	/// in it; with it, users go to the default channel and sub-channels are deleted too.
	DeleteChannel {
		connection: ConnectionId,
		channel: u64,
		force: bool,
	},
	/// Set a user's description (BBCode); empty removes it. `client` is `None` for our own;
	/// others' need the permission on the server.
	SetDescription {
		connection: ConnectionId,
		client: Option<u16>,
		description: String,
	},
	/// Upload a new avatar (PNG, JPEG or GIF, as the server's size limit allows), or remove it
	/// with `None`. Others see it once the upload is done.
	SetAvatar {
		connection: ConnectionId,
		image: Option<Arc<[u8]>>,
	},
	SetPushToTalk(bool),
	/// Ask for the permissions the server knows, with names and descriptions. Arrives as
	/// [`crate::Notification::PermissionDefinitions`]; asked once per session.
	ListPermissionDefinitions {
		connection: ConnectionId,
	},
	/// Ask for the permissions set on a group, channel or user. Arrives as
	/// [`crate::Notification::Permissions`], and again after each change through Teas.
	ListPermissions {
		connection: ConnectionId,
		target: PermissionTarget,
	},
	/// Set a permission (or, with an id with [`crate::GRANT`] set, its grant).
	SetPermission {
		connection: ConnectionId,
		target: PermissionTarget,
		value: PermissionValue,
	},
	RemovePermission {
		connection: ConnectionId,
		target: PermissionTarget,
		id: u32,
	},
	/// Ask who is in a group. Arrives as [`crate::Notification::GroupMembers`], and again
	/// after adding or removing someone through Teas.
	ListGroupMembers {
		connection: ConnectionId,
		kind: GroupKind,
		group: u64,
	},
	/// Create a group, empty or as a copy of `copy_from` (its permissions, not its members).
	CreateGroup {
		connection: ConnectionId,
		kind: GroupKind,
		name: String,
		copy_from: Option<u64>,
	},
	RenameGroup {
		connection: ConnectionId,
		kind: GroupKind,
		group: u64,
		name: String,
	},
	/// Delete a group; without `force` the server refuses while it has members.
	DeleteGroup {
		connection: ConnectionId,
		kind: GroupKind,
		group: u64,
		force: bool,
	},
	/// Add a user (by database id) to a server group.
	AddToServerGroup {
		connection: ConnectionId,
		group: u64,
		client: u64,
	},
	RemoveFromServerGroup {
		connection: ConnectionId,
		group: u64,
		client: u64,
	},
	/// Give a user (by database id) a channel group in one channel.
	SetChannelGroup {
		connection: ConnectionId,
		group: u64,
		channel: u64,
		client: u64,
	},
	/// Ask for the server's bans. Arrives as [`crate::Notification::Bans`], and again after
	/// removing bans through Teas. Needs `b_client_ban_list`.
	ListBans {
		connection: ConnectionId,
	},
	/// Remove a ban by its id ([`crate::Ban::id`]). Needs `b_client_ban_delete`, or
	/// `b_client_ban_delete_own` for bans one made oneself.
	RemoveBan {
		connection: ConnectionId,
		ban: u32,
	},
	/// Remove every ban of the server.
	RemoveAllBans {
		connection: ConnectionId,
	},
	/// List a folder of a channel's files (`path` like `/` or `/docs`). The answer arrives
	/// as [`crate::Notification::FileList`]. `password` is the channel's, if it has one.
	ListFiles {
		connection: ConnectionId,
		channel: u64,
		path: String,
		password: Option<String>,
	},
	/// Create a folder (`path` is the new folder's full path).
	CreateFolder {
		connection: ConnectionId,
		channel: u64,
		path: String,
		password: Option<String>,
	},
	/// Rename or move a file or folder within the channel.
	RenameFile {
		connection: ConnectionId,
		channel: u64,
		from: String,
		to: String,
		password: Option<String>,
	},
	/// Delete a file, or a folder with everything in it.
	DeleteFile {
		connection: ConnectionId,
		channel: u64,
		path: String,
		password: Option<String>,
	},
	/// Download `path` to the local file `to`. `size` is the size from the list, shown until
	/// the server confirms it. `id` comes from [`crate::Client::new_transfer_id`].
	Download {
		connection: ConnectionId,
		id: TransferId,
		channel: u64,
		path: String,
		password: Option<String>,
		to: std::path::PathBuf,
		size: u64,
	},
	/// Upload the local file `from` to `path`; `overwrite` replaces a file of that name.
	Upload {
		connection: ConnectionId,
		id: TransferId,
		channel: u64,
		path: String,
		password: Option<String>,
		from: std::path::PathBuf,
		overwrite: bool,
	},
	/// Stop a transfer, keeping what arrived, to resume it later.
	PauseTransfer {
		connection: ConnectionId,
		id: TransferId,
	},
	/// Continue a paused or failed transfer where it stopped.
	ResumeTransfer {
		connection: ConnectionId,
		id: TransferId,
	},
	/// Stop a transfer for good; a partial download is deleted.
	CancelTransfer {
		connection: ConnectionId,
		id: TransferId,
	},
	/// Ask the server for a client's version, platform and connection history; they arrive
	/// in [`crate::ClientInfo::details`] with the next state.
	RequestClientDetails {
		connection: ConnectionId,
		client: u16,
	},
	/// Ask the server how a client's connection is doing; the numbers arrive in
	/// [`crate::ClientInfo::connection`] with the next state. Ask again to refresh them.
	/// For our own client, ping, loss and traffic come from our own measurements.
	RequestConnectionInfo {
		connection: ConnectionId,
		client: u16,
	},
	/// Ask the server for a channel's description; it arrives in
	/// [`crate::ChannelInfo::description`] with the next state.
	RequestChannelDescription {
		connection: ConnectionId,
		channel: u64,
	},
	/// Download a client's avatar. Arrives as [`crate::Notification::Avatar`]; nothing
	/// arrives when the client has none or the server refuses.
	FetchAvatar {
		connection: ConnectionId,
		client: u16,
	},
	/// Download an icon of the server (ids from 1000; smaller ones are drawn by clients).
	/// Arrives as [`crate::Notification::Icon`]; each id is fetched once per session.
	FetchIcon {
		connection: ConnectionId,
		icon: u32,
	},
	/// Fetch what a link shows: a page's title, description and picture, or the picture
	/// itself. Arrives as [`crate::Notification::LinkPreview`]. Local addresses are refused.
	/// Front ends ask only when the user allowed it (it tells the site the user's address).
	FetchLinkPreview {
		url: String,
	},
	/// Download an image from the web, such as a server's host banner. Arrives as
	/// [`crate::Notification::Image`]. Only http(s), at most a few megabytes.
	FetchImage {
		url: String,
	},
	/// Local per-user volume, 0.0..=4.0.
	SetUserVolume {
		connection: ConnectionId,
		client: u16,
		volume: f32,
	},
	SetUserMuted {
		connection: ConnectionId,
		client: u16,
		muted: bool,
	},
	/// Whisper to these clients and channels of the voice connection instead of talking to
	/// the current channel; `None` talks to the channel again.
	SetWhisper(Option<teas_audio::WhisperTarget>),
	/// Make this connection the one that carries our voice.
	StartVoice {
		connection: ConnectionId,
	},
	HoldVoice,
	ResumeVoice,
	EndVoice,
	Lifecycle(LifecycleEvent),
}
