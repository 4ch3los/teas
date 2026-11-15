//! Everything a front end can ask the client to do.

use crate::state::ConnectionId;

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
	SetPushToTalk(bool),
	/// Ask the server for a client's version, platform and connection history; they arrive
	/// in [`crate::ClientInfo::details`] with the next state.
	RequestClientDetails {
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
