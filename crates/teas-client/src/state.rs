//! Typed, front-end friendly server state built from `tsclientlib`'s book.

use std::collections::HashMap;

/// Our id for one server tab. Stable for the life of the tab, across reconnects.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ConnectionId(pub u64);

/// Where a connection is in its life.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConnectionStatus {
	Connecting,
	Connected,
	/// Lost the connection and trying again. `attempt` starts at 1.
	Reconnecting {
		attempt: u32,
		reason: String,
	},
	/// Gave up. The front end offers "Reconnect" and "Edit bookmark".
	Failed {
		reason: String,
	},
	/// Closed by the user.
	Disconnected,
}

impl ConnectionStatus {
	pub fn is_connected(&self) -> bool {
		matches!(self, ConnectionStatus::Connected)
	}
}

/// How a channel should be drawn.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ChannelKind {
	#[default]
	Normal,
	/// A root channel named like `[spacer]`, `[cspacer]Title` or `[*spacer]---`.
	Spacer { align: SpacerAlign, text: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpacerAlign {
	Left,
	Center,
	Right,
	/// `[*spacer]x`: repeat the text across the full width.
	Repeat,
}

/// How long a channel lives.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ChannelLifetime {
	#[default]
	Permanent,
	/// Deleted when the server restarts.
	SemiPermanent,
	/// Deleted when the last user leaves.
	Temporary,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChannelInfo {
	pub id: u64,
	pub parent: u64,
	/// Id of the sibling this channel is sorted after; 0 for the first.
	pub order: u64,
	pub name: String,
	pub topic: String,
	pub has_password: bool,
	pub is_default: bool,
	pub max_clients: Option<u32>,
	pub kind: ChannelKind,
	/// BBCode. `None` until asked for with [`crate::Action::RequestChannelDescription`].
	pub description: Option<String>,
	/// Voice codec, like "Opus Voice".
	pub codec: String,
	pub codec_quality: Option<u8>,
	pub needed_talk_power: i32,
	pub lifetime: ChannelLifetime,
	/// Icon id; 0 for none. See [`crate::Action::FetchIcon`].
	pub icon: u32,
}

/// What the server tells about a client only when asked
/// ([`crate::Action::RequestClientDetails`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClientDetails {
	/// Client version, like "3.6.2 [Build: 1695203293]".
	pub version: String,
	pub platform: String,
	/// First and latest connection, in Unix seconds.
	pub created: i64,
	pub last_connected: i64,
	pub connections: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClientInfo {
	pub id: u16,
	pub uid: String,
	pub name: String,
	pub channel: u64,
	pub input_muted: bool,
	pub output_muted: bool,
	pub input_hardware: bool,
	pub away_message: Option<String>,
	pub talk_power: i32,
	pub is_channel_commander: bool,
	pub is_priority_speaker: bool,
	pub is_query: bool,
	pub country_code: String,
	pub server_groups: Vec<u64>,
	/// Hash of the avatar file; empty when the client has none.
	pub avatar_hash: String,
	pub database_id: u64,
	pub channel_group: u64,
	/// Free text set by the user or an admin.
	pub description: String,
	pub is_recording: bool,
	pub details: Option<ClientDetails>,
	/// Icon id set for this client; 0 for none.
	pub icon: u32,
}

/// A server or channel group.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GroupInfo {
	pub name: String,
	pub sort_id: i32,
	/// Icon id; 0 for none. Ids below 1000 are drawn by clients themselves.
	pub icon: u32,
	/// Shown next to members' names (`namemode`): 0 not, 1 before, 2 after.
	pub name_mode: u8,
	/// Regular groups hold users; templates and query groups are for server admins.
	pub kind: crate::GroupUse,
	/// Kept in the server's database; temporary groups go when the server restarts.
	pub permanent: bool,
	/// Powers needed to change the group and to add or remove members.
	pub needed_modify_power: i32,
	pub needed_member_add_power: i32,
	pub needed_member_remove_power: i32,
}

/// Facts about the server itself.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ServerInfo {
	pub version: String,
	pub platform: String,
	pub max_clients: u16,
	/// Unix seconds.
	pub created: i64,
	/// Host banner: the image and where clicking it leads. Either may be empty.
	pub banner_gfx_url: String,
	pub banner_url: String,
	pub host_message: String,
	/// The server's icon id; 0 for none.
	pub icon: u32,
	/// The groups new users get, and the channel group users have where they have none.
	pub default_server_group: u64,
	pub default_channel_group: u64,
}

/// A snapshot of one server, rebuilt after every batch of book events.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ServerState {
	pub name: String,
	/// The server's unique id, used as key for history and saved passwords.
	pub uid: String,
	pub welcome_message: String,
	pub info: ServerInfo,
	pub own_client: u16,
	pub channels: HashMap<u64, ChannelInfo>,
	pub clients: HashMap<u16, ClientInfo>,
	pub server_groups: HashMap<u64, GroupInfo>,
	pub channel_groups: HashMap<u64, GroupInfo>,
}

/// One row of the channel tree, in display order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TreeRow {
	Channel { id: u64, depth: usize },
	Client { id: u16, depth: usize },
}

impl ServerState {
	pub fn own_channel(&self) -> Option<u64> {
		self.clients.get(&self.own_client).map(|c| c.channel)
	}

	/// Sub-channels of `parent` in server order.
	///
	/// The server sends each channel's `order` as the id of the sibling above it. The chain is
	/// followed from 0; channels with a broken chain are appended by id so nothing vanishes.
	pub fn children(&self, parent: u64) -> Vec<&ChannelInfo> {
		let mut siblings: Vec<&ChannelInfo> =
			self.channels.values().filter(|c| c.parent == parent).collect();
		siblings.sort_by_key(|c| c.id);
		let by_order: HashMap<u64, &ChannelInfo> = siblings.iter().map(|c| (c.order, *c)).collect();

		let mut out = Vec::with_capacity(siblings.len());
		let mut prev = 0;
		while let Some(next) = by_order.get(&prev) {
			if out.iter().any(|c: &&ChannelInfo| c.id == next.id) {
				break; // cycle
			}
			out.push(*next);
			prev = next.id;
		}
		for c in siblings {
			if !out.iter().any(|o| o.id == c.id) {
				out.push(c);
			}
		}
		out
	}

	/// Clients in a channel, sorted like the official client: talk power, then name.
	pub fn clients_in(&self, channel: u64) -> Vec<&ClientInfo> {
		let mut v: Vec<_> = self.clients.values().filter(|c| c.channel == channel).collect();
		v.sort_by(|a, b| {
			b.talk_power.cmp(&a.talk_power).then_with(|| {
				a.name.to_lowercase().cmp(&b.name.to_lowercase()).then(a.id.cmp(&b.id))
			})
		});
		v
	}

	/// The whole tree flattened in display order, skipping children of collapsed channels.
	pub fn tree_rows(&self, is_collapsed: impl Fn(u64) -> bool) -> Vec<TreeRow> {
		let mut rows = Vec::with_capacity(self.channels.len() + self.clients.len());
		self.push_rows(0, 0, &is_collapsed, &mut rows);
		rows
	}

	fn push_rows(
		&self,
		parent: u64,
		depth: usize,
		is_collapsed: &impl Fn(u64) -> bool,
		rows: &mut Vec<TreeRow>,
	) {
		for ch in self.children(parent) {
			rows.push(TreeRow::Channel { id: ch.id, depth });
			if is_collapsed(ch.id) {
				continue;
			}
			for cl in self.clients_in(ch.id) {
				rows.push(TreeRow::Client { id: cl.id, depth: depth + 1 });
			}
			self.push_rows(ch.id, depth + 1, is_collapsed, rows);
		}
	}

	pub(crate) fn from_book(book: &tsclientlib::data::Connection) -> Self {
		let channels = book
			.channels
			.values()
			.map(|c| {
				let parent = c.parent.0;
				ChannelInfo {
					id: c.id.0,
					parent,
					order: c.order.0,
					kind: if parent == 0 { parse_spacer(&c.name) } else { ChannelKind::Normal },
					name: c.name.clone(),
					topic: c.topic.clone().unwrap_or_default(),
					has_password: c.has_password.unwrap_or(false),
					is_default: c.is_default.unwrap_or(false),
					max_clients: c.max_clients.as_ref().and_then(|m| match m {
						tsclientlib::MaxClients::Limited(n) => Some(u32::from(*n)),
						_ => None,
					}),
					description: c.optional_data.as_ref().map(|d| d.description.clone()),
					codec: codec_name(c.codec).into(),
					codec_quality: c.codec_quality,
					needed_talk_power: c.needed_talk_power.unwrap_or(0),
					icon: c.icon.map_or(0, |i| i.0),
					lifetime: match c.channel_type {
						tsclientlib::ChannelType::Permanent => ChannelLifetime::Permanent,
						tsclientlib::ChannelType::SemiPermanent => ChannelLifetime::SemiPermanent,
						tsclientlib::ChannelType::Temporary => ChannelLifetime::Temporary,
					},
				}
			})
			.map(|c| (c.id, c))
			.collect();
		let clients = book
			.clients
			.values()
			.map(|c| ClientInfo {
				id: c.id.0,
				uid: c.uid.as_ref().map(|u| u.as_ref().to_string()).unwrap_or_default(),
				name: c.name.clone(),
				channel: c.channel.0,
				input_muted: c.input_muted,
				output_muted: c.output_muted,
				input_hardware: c.input_hardware_enabled,
				away_message: c.away_message.clone(),
				talk_power: c.talk_power,
				is_channel_commander: c.is_channel_commander,
				is_priority_speaker: c.is_priority_speaker,
				is_query: matches!(c.client_type, tsclientlib::ClientType::Query { .. }),
				country_code: c.country_code.clone(),
				server_groups: c.server_groups.iter().map(|g| g.0).collect(),
				avatar_hash: c.avatar_hash.clone(),
				database_id: c.database_id.0,
				channel_group: c.channel_group.0,
				description: c.description.clone(),
				is_recording: c.is_recording,
				icon: c.icon.0,
				details: c.optional_data.as_ref().map(|d| ClientDetails {
					version: d.version.clone(),
					platform: d.platform.clone(),
					created: d.created.unix_timestamp(),
					last_connected: d.last_connected.unix_timestamp(),
					connections: d.connections_total,
				}),
			})
			.map(|c| (c.id, c))
			.collect();
		let server = &book.server;
		ServerState {
			name: server.name.clone(),
			uid: server.public_key.get_uid(),
			welcome_message: server.welcome_message.clone(),
			info: ServerInfo {
				version: server.version.clone(),
				platform: server.platform.clone(),
				max_clients: server.max_clients,
				created: server.created.unix_timestamp(),
				banner_gfx_url: server.hostbanner_gfx_url.clone(),
				banner_url: server.hostbanner_url.clone(),
				host_message: server.hostmessage.clone(),
				icon: server.icon.0,
				default_server_group: server.default_server_group.0,
				default_channel_group: server.default_channel_group.0,
			},
			own_client: book.own_client.0,
			channels,
			clients,
			server_groups: book
				.server_groups
				.values()
				.map(|g| {
					(
						g.id.0,
						GroupInfo {
							kind: g.group_type.into(),
							permanent: g.is_permanent,
							needed_modify_power: g.needed_modify_power,
							needed_member_add_power: g.needed_member_add_power,
							needed_member_remove_power: g.needed_member_remove_power.unwrap_or(0),
							..group(&g.name, g.sort_id, g.icon.0, g.naming_mode)
						},
					)
				})
				.collect(),
			channel_groups: book
				.channel_groups
				.values()
				.map(|g| {
					(
						g.id.0,
						GroupInfo {
							kind: g.group_type.into(),
							permanent: g.is_permanent,
							needed_modify_power: g.needed_modify_power,
							needed_member_add_power: g.needed_member_add_power,
							needed_member_remove_power: g.needed_member_remove_power.unwrap_or(0),
							..group(&g.name, g.sort_id, g.icon.0, g.naming_mode)
						},
					)
				})
				.collect(),
		}
	}
}

fn group(
	name: &str,
	sort_id: i32,
	icon: u32,
	name_mode: tsclientlib::GroupNamingMode,
) -> GroupInfo {
	use tsclientlib::GroupNamingMode as M;
	let name_mode = match name_mode {
		M::None => 0,
		M::Before => 1,
		M::After => 2,
	};
	GroupInfo { name: name.to_owned(), sort_id, icon, name_mode, ..Default::default() }
}

fn codec_name(codec: tsclientlib::Codec) -> &'static str {
	use tsclientlib::Codec::*;
	match codec {
		SpeexNarrowband => "Speex Narrowband",
		SpeexWideband => "Speex Wideband",
		SpeexUltrawideband => "Speex Ultra-Wideband",
		CeltMono => "CELT Mono",
		OpusVoice => "Opus Voice",
		OpusMusic => "Opus Music",
	}
}

/// Parse TeamSpeak's spacer naming convention.
pub fn parse_spacer(name: &str) -> ChannelKind {
	let Some(rest) = name.strip_prefix('[') else { return ChannelKind::Normal };
	let Some(close) = rest.find(']') else { return ChannelKind::Normal };
	let tag = &rest[..close];
	let text = rest[close + 1..].to_string();
	let (align, body) = match tag.as_bytes().first() {
		Some(b'*') => (SpacerAlign::Repeat, &tag[1..]),
		Some(b'c') => (SpacerAlign::Center, &tag[1..]),
		Some(b'r') => (SpacerAlign::Right, &tag[1..]),
		Some(b'l') => (SpacerAlign::Left, &tag[1..]),
		_ => (SpacerAlign::Left, tag),
	};
	if body.starts_with("spacer") {
		ChannelKind::Spacer { align, text }
	} else {
		ChannelKind::Normal
	}
}

#[cfg(test)]
pub(crate) mod tests {
	use super::*;

	pub fn channel(id: u64, parent: u64, order: u64, name: &str) -> ChannelInfo {
		ChannelInfo {
			id,
			parent,
			order,
			name: name.into(),
			topic: String::new(),
			has_password: false,
			is_default: false,
			max_clients: None,
			kind: if parent == 0 { parse_spacer(name) } else { ChannelKind::Normal },
			..Default::default()
		}
	}

	pub fn client(id: u16, channel: u64, name: &str, talk_power: i32) -> ClientInfo {
		ClientInfo {
			id,
			uid: format!("uid{id}"),
			name: name.into(),
			channel,
			input_muted: false,
			output_muted: false,
			input_hardware: true,
			away_message: None,
			talk_power,
			is_channel_commander: false,
			is_priority_speaker: false,
			is_query: false,
			country_code: String::new(),
			server_groups: vec![],
			avatar_hash: String::new(),
			..Default::default()
		}
	}

	pub fn sample() -> ServerState {
		let mut s = ServerState { name: "Test".into(), own_client: 1, ..Default::default() };
		// Root order: 10, 30, 20 (order points at the sibling above).
		for c in [
			channel(10, 0, 0, "Lobby"),
			channel(20, 0, 30, "[cspacer]Games"),
			channel(30, 0, 10, "Talk"),
			channel(31, 30, 0, "Sub A"),
			channel(32, 30, 31, "Sub B"),
		] {
			s.channels.insert(c.id, c);
		}
		for c in [
			client(1, 10, "me", 0),
			client(2, 10, "bob", 0),
			client(3, 10, "Alice", 0),
			client(4, 10, "boss", 50),
			client(5, 31, "deep", 0),
		] {
			s.clients.insert(c.id, c);
		}
		s
	}

	#[test]
	fn sibling_order_follows_chain() {
		let s = sample();
		let ids: Vec<_> = s.children(0).iter().map(|c| c.id).collect();
		assert_eq!(ids, [10, 30, 20]);
		let ids: Vec<_> = s.children(30).iter().map(|c| c.id).collect();
		assert_eq!(ids, [31, 32]);
	}

	#[test]
	fn broken_chain_keeps_all_channels() {
		let mut s = sample();
		s.channels.get_mut(&30).unwrap().order = 999;
		let ids: Vec<_> = s.children(0).iter().map(|c| c.id).collect();
		assert_eq!(ids.len(), 3);
		assert_eq!(ids[0], 10);
	}

	#[test]
	fn clients_sorted_by_talk_power_then_name() {
		let s = sample();
		let names: Vec<_> = s.clients_in(10).iter().map(|c| c.name.as_str()).collect();
		assert_eq!(names, ["boss", "Alice", "bob", "me"]);
	}

	#[test]
	fn tree_rows_with_collapse() {
		let s = sample();
		let rows = s.tree_rows(|_| false);
		assert_eq!(rows.len(), 5 + 5);
		assert_eq!(rows[0], TreeRow::Channel { id: 10, depth: 0 });
		assert!(rows.contains(&TreeRow::Client { id: 5, depth: 2 }));

		let rows = s.tree_rows(|id| id == 30);
		assert!(!rows.contains(&TreeRow::Channel { id: 31, depth: 1 }));
		assert!(!rows.contains(&TreeRow::Client { id: 5, depth: 2 }));
		assert!(rows.contains(&TreeRow::Channel { id: 30, depth: 0 }));
	}

	#[test]
	fn spacers() {
		assert_eq!(parse_spacer("Lobby"), ChannelKind::Normal);
		assert_eq!(
			parse_spacer("[cspacer]Games"),
			ChannelKind::Spacer { align: SpacerAlign::Center, text: "Games".into() }
		);
		assert_eq!(
			parse_spacer("[*spacer0]-"),
			ChannelKind::Spacer { align: SpacerAlign::Repeat, text: "-".into() }
		);
		assert_eq!(
			parse_spacer("[spacer1]"),
			ChannelKind::Spacer { align: SpacerAlign::Left, text: String::new() }
		);
		assert_eq!(parse_spacer("[AFK] room"), ChannelKind::Normal);
	}
}
