//! Screen sharing through a [Screego](https://screego.net) server.
//!
//! Teas does not send video itself (yet): the person sharing opens a Screego room in the
//! browser and Teas tells the channel where it is. Every TeamSpeak channel has its own
//! room, named after the server and the channel, so everyone sharing in a channel ends up
//! in the same room, and Screego shows all of their screens.
//!
//! The announcement is an ordinary `[URL]` link, so users of other clients can click it
//! too. Teas recognises such links by the room name ([`ROOM_PREFIX`]) and shows a card
//! with a "Watch" button instead.

use std::collections::HashSet;

use reqwest::Url;
use sha2::{Digest, Sha256};

use crate::state::ServerState;

/// Rooms made by Teas start with this. Links to other rooms stay ordinary links.
pub const ROOM_PREFIX: &str = "teas-";

/// The Screego server's address from the settings, as `https://host/` (with its path, if
/// it is served below one). `None` when it is empty or not a web address.
pub fn server_base(input: &str) -> Option<String> {
	let input = input.trim();
	if input.is_empty() {
		return None;
	}
	let with_scheme =
		if input.contains("://") { input.to_string() } else { format!("https://{input}") };
	let mut url = Url::parse(&with_scheme).ok()?;
	if !matches!(url.scheme(), "https" | "http") || url.host_str().is_none_or(str::is_empty) {
		return None;
	}
	url.set_query(None);
	url.set_fragment(None);
	if !url.path().ends_with('/') {
		let path = format!("{}/", url.path());
		url.set_path(&path);
	}
	Some(url.into())
}

/// The room of a channel: the same for everyone on the server, different for every channel
/// and server. Hashed, so the link does not tell the channel's id or the server's.
pub fn room_id(server_uid: &str, channel: u64) -> String {
	let digest = Sha256::digest(format!("{server_uid}\n{channel}"));
	let hex: String = digest.iter().take(8).map(|b| format!("{b:02x}")).collect();
	format!("{ROOM_PREFIX}{hex}")
}

/// Where the person sharing goes: Screego creates the room, or joins it when someone else
/// in the channel already shares. The room stays open when its first member leaves, so the
/// others keep sharing.
pub fn share_url(base: &str, room: &str) -> String {
	format!("{base}?room={room}&create=true&closeOnOwnerLeave=false")
}

/// Where viewers go.
pub fn watch_url(base: &str, room: &str) -> String {
	format!("{base}?room={room}")
}

/// The channel message that announces a share.
pub fn announcement(watch_url: &str) -> String {
	format!("[URL={watch_url}]📺 I'm sharing my screen, click to watch[/URL]")
}

/// The private message for someone who comes into the channel while we share.
pub fn invitation(watch_url: &str) -> String {
	format!("[URL={watch_url}]📺 I'm sharing my screen in this channel, click to watch[/URL]")
}

/// A link to a room made by Teas.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamLink {
	pub url: String,
	/// The Screego server's host, shown on the card.
	pub host: String,
	pub room: String,
}

/// Recognise a link to a Teas room on any Screego server.
pub fn parse_stream_link(url: &str) -> Option<StreamLink> {
	let parsed = Url::parse(url).ok()?;
	if !matches!(parsed.scheme(), "https" | "http") {
		return None;
	}
	let host = parsed.host_str()?.to_string();
	let room = parsed.query_pairs().find(|(k, _)| k == "room").map(|(_, v)| v.into_owned())?;
	let name = room.strip_prefix(ROOM_PREFIX)?;
	if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
		return None;
	}
	Some(StreamLink { url: url.to_string(), host, room })
}

/// Our share in one channel: who to invite as people come in.
#[derive(Clone, Debug)]
pub struct Sharing {
	pub channel: u64,
	pub watch_url: String,
	/// Clients in the channel at the last update; only newcomers are invited.
	present: HashSet<u16>,
	/// Unique ids already invited, so someone who leaves and comes back is not asked again.
	invited: HashSet<String>,
}

/// What a state change means for a share.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SharingUpdate {
	/// Still sharing; send these clients the invitation.
	Invite(Vec<u16>),
	/// We left the channel (or the server): the share is over as far as Teas is concerned.
	Left,
}

impl Sharing {
	/// Start sharing in `channel`. The people already there see the announcement.
	pub fn new(state: &ServerState, channel: u64, watch_url: String) -> Self {
		let present = members(state, channel);
		let invited =
			present.iter().filter_map(|id| state.clients.get(id)).map(|c| c.uid.clone()).collect();
		Self { channel, watch_url, present, invited }
	}

	pub fn update(&mut self, state: &ServerState) -> SharingUpdate {
		if state.own_channel() != Some(self.channel) {
			return SharingUpdate::Left;
		}
		let now = members(state, self.channel);
		let mut invite: Vec<u16> = now
			.difference(&self.present)
			.copied()
			.filter(|id| *id != state.own_client)
			.filter(|id| {
				state
					.clients
					.get(id)
					.is_some_and(|c| !c.is_query && self.invited.insert(c.uid.clone()))
			})
			.collect();
		invite.sort_unstable();
		self.present = now;
		SharingUpdate::Invite(invite)
	}
}

fn members(state: &ServerState, channel: u64) -> HashSet<u16> {
	state.clients.values().filter(|c| c.channel == channel).map(|c| c.id).collect()
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::state::ClientInfo;

	#[test]
	fn server_addresses() {
		assert_eq!(
			server_base("screen.example.org").as_deref(),
			Some("https://screen.example.org/")
		);
		assert_eq!(
			server_base(" https://screen.example.org/?room=x#y ").as_deref(),
			Some("https://screen.example.org/")
		);
		assert_eq!(
			server_base("http://host:5050/screego").as_deref(),
			Some("http://host:5050/screego/")
		);
		assert_eq!(server_base(""), None);
		assert_eq!(server_base("ftp://host"), None);
		assert_eq!(server_base("https://"), None);
	}

	#[test]
	fn rooms_differ_per_channel_and_server() {
		let a = room_id("server-a", 1);
		assert_eq!(a, room_id("server-a", 1));
		assert_ne!(a, room_id("server-a", 2));
		assert_ne!(a, room_id("server-b", 1));
		assert!(a.starts_with(ROOM_PREFIX));
		assert_eq!(a.len(), ROOM_PREFIX.len() + 16);
	}

	#[test]
	fn links_round_trip() {
		let base = server_base("screen.example.org").unwrap();
		let room = room_id("s", 7);
		let watch = watch_url(&base, &room);
		let link = parse_stream_link(&watch).unwrap();
		assert_eq!(link.host, "screen.example.org");
		assert_eq!(link.room, room);
		assert!(share_url(&base, &room).contains("create=true"));
		assert!(announcement(&watch).contains(&watch));
	}

	#[test]
	fn other_links_are_not_streams() {
		assert_eq!(parse_stream_link("https://screen.example.org/?room=movie-night"), None);
		assert_eq!(parse_stream_link("https://screen.example.org/"), None);
		assert_eq!(parse_stream_link("https://x.org/?room=teas-"), None);
		assert_eq!(parse_stream_link("https://x.org/?room=teas-a%22b"), None);
		assert_eq!(parse_stream_link("javascript:alert(1)//?room=teas-1"), None);
	}

	fn client(id: u16, channel: u64) -> ClientInfo {
		ClientInfo {
			id,
			uid: format!("uid-{id}"),
			name: format!("c{id}"),
			channel,
			..Default::default()
		}
	}

	fn state(clients: &[ClientInfo]) -> ServerState {
		ServerState {
			own_client: 1,
			clients: clients.iter().map(|c| (c.id, c.clone())).collect(),
			..Default::default()
		}
	}

	#[test]
	fn newcomers_are_invited_once() {
		let mut s =
			Sharing::new(&state(&[client(1, 5), client(2, 5), client(3, 6)]), 5, "u".into());
		assert_eq!(
			s.update(&state(&[client(1, 5), client(2, 5), client(3, 6)])),
			SharingUpdate::Invite(vec![])
		);
		// 3 comes in; 2 was there at the start.
		assert_eq!(
			s.update(&state(&[client(1, 5), client(2, 5), client(3, 5)])),
			SharingUpdate::Invite(vec![3])
		);
		// 3 leaves and comes back under a new client id: not asked again.
		assert_eq!(s.update(&state(&[client(1, 5), client(2, 5)])), SharingUpdate::Invite(vec![]));
		let back = ClientInfo { uid: "uid-3".into(), ..client(4, 5) };
		assert_eq!(
			s.update(&state(&[client(1, 5), client(2, 5), back])),
			SharingUpdate::Invite(vec![])
		);
		// Query clients are not people.
		let query = ClientInfo { is_query: true, ..client(9, 5) };
		assert_eq!(s.update(&state(&[client(1, 5), query])), SharingUpdate::Invite(vec![]));
		// We move away.
		assert_eq!(s.update(&state(&[client(1, 6)])), SharingUpdate::Left);
	}
}
