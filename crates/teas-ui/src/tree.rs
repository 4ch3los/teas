//! `ServerState` → rows for the channel tree view.

use std::collections::HashSet;

use teas_client::{ChannelKind, ServerState, SpacerAlign as Align, TreeRow};

use crate::{RowKind, SpacerAlign, TreeItem};

/// Per-tab view state of the tree.
#[derive(Default)]
pub struct TreeViewState {
	pub collapsed: HashSet<u64>,
	pub talking: HashSet<u16>,
}

impl TreeViewState {
	pub fn toggle(&mut self, channel: u64) {
		if !self.collapsed.remove(&channel) {
			self.collapsed.insert(channel);
		}
	}
}

/// Flatten the tree. Also returns the row identities so callbacks can map an index back.
pub fn tree_items(state: &ServerState, view: &TreeViewState) -> (Vec<TreeItem>, Vec<TreeRow>) {
	let rows = state.tree_rows(|id| view.collapsed.contains(&id));
	let own_channel = state.own_channel();
	let items = rows
		.iter()
		.map(|row| match *row {
			TreeRow::Channel { id, depth } => {
				let ch = &state.channels[&id];
				let client_count = state.clients.values().filter(|c| c.channel == id).count();
				let has_children =
					client_count > 0 || state.channels.values().any(|c| c.parent == id);
				let (kind, name, align) = match &ch.kind {
					ChannelKind::Spacer { align, text } => {
						let align = match align {
							Align::Left => SpacerAlign::Left,
							Align::Center => SpacerAlign::Center,
							Align::Right => SpacerAlign::Right,
							Align::Repeat => SpacerAlign::Repeat,
						};
						let name = if align == SpacerAlign::Repeat && !text.is_empty() {
							text.repeat(80 / text.chars().count().max(1))
						} else {
							text.clone()
						};
						(RowKind::Spacer, name, align)
					}
					ChannelKind::Normal => (RowKind::Channel, ch.name.clone(), SpacerAlign::Left),
				};
				TreeItem {
					kind,
					id: id as i32,
					depth: depth as i32,
					name: name.into(),
					collapsed: view.collapsed.contains(&id),
					has_children,
					locked: ch.has_password,
					is_current: own_channel == Some(id),
					client_count: client_count as i32,
					align,
					..Default::default()
				}
			}
			TreeRow::Client { id, depth } => {
				let c = &state.clients[&id];
				TreeItem {
					kind: RowKind::Client,
					id: i32::from(id),
					depth: depth as i32,
					name: c.name.as_str().into(),
					talking: view.talking.contains(&id),
					input_muted: c.input_muted || !c.input_hardware,
					output_muted: c.output_muted,
					away: c.away_message.is_some(),
					is_self: id == state.own_client,
					country: c.country_code.as_str().into(),
					..Default::default()
				}
			}
		})
		.collect();
	(items, rows)
}
