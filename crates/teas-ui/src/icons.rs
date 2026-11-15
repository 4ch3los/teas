//! Pictures in the tree and the details: avatars, channel and group icons.
//!
//! Icons with ids from 1000 come from the server's file store and are shown as they are.
//! Smaller ids are the ones TeamSpeak's default groups use; clients draw those themselves,
//! and Teas has its own line drawings for them, tinted per group.

use std::cell::RefCell;
use std::collections::HashMap;

use slint::{Color, Image};
use teas_client::{ClientInfo, FIRST_SERVER_ICON, ServerState};

use crate::TreeBadge;

/// Our drawings for the ids of the default groups, and their tints.
fn builtin(id: u32) -> Option<(Image, Color)> {
	thread_local! {
		static CACHE: RefCell<HashMap<u32, Option<Image>>> = RefCell::default();
	}
	let (svg, tint): (&[u8], u32) = match id {
		// Channel Admin
		100 => (include_bytes!("../ui/icons/star.svg"), 0xe2a336),
		// Operator
		200 => (include_bytes!("../ui/icons/wrench.svg"), 0x3e8ef7),
		// Server Admin
		300 => (include_bytes!("../ui/icons/shield.svg"), 0xe5484d),
		// Admin Server Query
		500 => (include_bytes!("../ui/icons/terminal.svg"), 0x8b8d98),
		// Voice
		600 => (include_bytes!("../ui/icons/mic.svg"), 0x30a46c),
		_ => return None,
	};
	let image = CACHE.with(|c| {
		c.borrow_mut().entry(id).or_insert_with(|| Image::load_from_svg_data(svg).ok()).clone()
	})?;
	Some((image, Color::from_argb_encoded(0xff00_0000 | tint)))
}

/// Where the tree and the details get pictures from.
pub trait Pictures {
	/// A downloaded avatar, by hash.
	fn avatar(&self, hash: &str) -> Option<Image>;
	/// A downloaded icon of the server on screen.
	fn server_icon(&self, id: u32) -> Option<Image>;

	/// An icon to draw and its tint (transparent: draw as it is).
	fn icon(&self, id: u32) -> Option<(Image, Color)> {
		match id {
			0 => None,
			id if id < FIRST_SERVER_ICON => builtin(id),
			id => self.server_icon(id).map(|i| (i, Color::from_argb_u8(0, 0, 0, 0))),
		}
	}
}

/// No pictures, for tests and before anything arrived.
impl Pictures for () {
	fn avatar(&self, _: &str) -> Option<Image> {
		None
	}
	fn server_icon(&self, _: u32) -> Option<Image> {
		None
	}
}

/// The groups of a client that have an icon, in the server's order (server groups by sort
/// id, then the channel group), then the client's own icon: (icon id, label).
pub fn badge_ids(state: &ServerState, c: &ClientInfo) -> Vec<(u32, String)> {
	let mut groups: Vec<_> =
		c.server_groups.iter().filter_map(|g| state.server_groups.get(g)).collect();
	groups.sort_by_key(|g| g.sort_id);
	let mut out: Vec<(u32, String)> =
		groups.iter().filter(|g| g.icon != 0).map(|g| (g.icon, g.name.clone())).collect();
	if let Some(g) = state.channel_groups.get(&c.channel_group).filter(|g| g.icon != 0) {
		out.push((g.icon, g.name.clone()));
	}
	if c.icon != 0 {
		out.push((c.icon, String::new()));
	}
	out
}

/// Badges for the tree, at most `MAX_BADGES`; icons not here yet are left out.
pub fn badges(state: &ServerState, c: &ClientInfo, pics: &dyn Pictures) -> Vec<TreeBadge> {
	const MAX_BADGES: usize = 4;
	badge_ids(state, c)
		.into_iter()
		.filter_map(|(id, label)| {
			let (image, tint) = pics.icon(id)?;
			Some(TreeBadge { image, tint, label: label.into() })
		})
		.take(MAX_BADGES)
		.collect()
}

/// The name with the groups that ask for it (`namemode`): `[Admin] Ann`, `Ann [Admin]`.
pub fn decorated_name(state: &ServerState, c: &ClientInfo) -> String {
	let mut groups: Vec<_> =
		c.server_groups.iter().filter_map(|g| state.server_groups.get(g)).collect();
	groups.sort_by_key(|g| g.sort_id);
	groups.extend(state.channel_groups.get(&c.channel_group));
	let mut name = c.name.clone();
	for g in groups {
		match g.name_mode {
			1 => name = format!("[{}] {name}", g.name),
			2 => name = format!("{name} [{}]", g.name),
			_ => {}
		}
	}
	name
}

/// Icon ids the server on screen should send for the clients and channels in view.
pub fn wanted_icons<'a>(
	state: &ServerState,
	clients: impl Iterator<Item = &'a ClientInfo>,
	channels: impl Iterator<Item = u64>,
) -> Vec<u32> {
	let mut ids: Vec<u32> = clients.flat_map(|c| badge_ids(state, c)).map(|(id, _)| id).collect();
	ids.extend(channels.filter_map(|c| state.channels.get(&c)).map(|c| c.icon));
	ids.push(state.info.icon);
	ids.retain(|id| *id >= FIRST_SERVER_ICON);
	ids.sort_unstable();
	ids.dedup();
	ids
}

#[cfg(test)]
mod tests {
	use super::*;
	use teas_client::GroupInfo;

	fn state() -> ServerState {
		let mut s = ServerState::default();
		let g = |name: &str, sort_id, icon, name_mode| GroupInfo {
			name: name.into(),
			sort_id,
			icon,
			name_mode,
			..Default::default()
		};
		s.server_groups.insert(6, g("Server Admin", 10, 300, 0));
		s.server_groups.insert(7, g("Normal", 20, 0, 0));
		s.server_groups.insert(9, g("Clan", 5, 2_000_000_000, 1));
		s.channel_groups.insert(5, g("Channel Admin", 10, 100, 0));
		s.channel_groups.insert(8, g("Guest", 30, 0, 2));
		s
	}

	#[test]
	fn badges_follow_sort_order() {
		let s = state();
		let c = ClientInfo {
			name: "Ann".into(),
			server_groups: vec![7, 6, 9],
			channel_group: 5,
			icon: 1234,
			..Default::default()
		};
		let ids: Vec<u32> = badge_ids(&s, &c).into_iter().map(|(id, _)| id).collect();
		assert_eq!(ids, [2_000_000_000, 300, 100, 1234]);
		// Without downloads only the built-in ones can be drawn.
		assert_eq!(badges(&s, &c, &()).len(), 2);
		assert_eq!(wanted_icons(&s, [&c].into_iter(), [].into_iter()), [1234, 2_000_000_000]);
	}

	#[test]
	fn names_carry_groups_that_ask() {
		let s = state();
		let c = ClientInfo {
			name: "Ann".into(),
			server_groups: vec![9],
			channel_group: 8,
			..Default::default()
		};
		assert_eq!(decorated_name(&s, &c), "[Clan] Ann [Guest]");
	}
}
