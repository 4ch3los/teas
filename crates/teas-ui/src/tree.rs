//! `ServerState` → rows for the channel tree view.

use std::collections::{HashMap, HashSet};

use teas_client::{ChannelKind, ServerState, SpacerAlign as Align, TreeRow};

use crate::chat_model::{avatar_color, initial};
use crate::{RowKind, SpacerAlign, TreeItem};

/// Per-tab view state of the tree.
#[derive(Default)]
pub struct TreeViewState {
	pub collapsed: HashSet<u64>,
	pub talking: HashSet<u16>,
	/// Local playback volume per client, in percent; missing means 100.
	pub volumes: HashMap<u16, f32>,
	/// We are sending voice. The server does not report our own talking, so the client
	/// tells us separately.
	pub own_talking: bool,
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
						// "---" and the like become a plain rule (empty name); other repeated
						// text is repeated to fill the row.
						let name = if align == SpacerAlign::Repeat && is_rule(text) {
							String::new()
						} else if align == SpacerAlign::Repeat && !text.is_empty() {
							text.repeat(80 / text.chars().count().max(1))
						} else {
							// The view draws the rules, so drop hand-made ones: "— Talk —".
							text.trim_matches(|c: char| c.is_whitespace() || RULE_CHARS.contains(c))
								.to_string()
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
					talking: view.talking.contains(&id)
						|| (id == state.own_client && view.own_talking),
					input_muted: c.input_muted || !c.input_hardware,
					output_muted: c.output_muted,
					away: c.away_message.is_some(),
					is_self: id == state.own_client,
					country: c.country_code.as_str().into(),
					away_message: c.away_message.as_deref().unwrap_or_default().into(),
					initial: initial(&c.name),
					avatar_color: avatar_color(&c.name),
					..Default::default()
				}
			}
		})
		.collect();
	(items, rows)
}

/// Characters servers use to draw lines in spacer names.
const RULE_CHARS: &str = "-_=~.*─━═·—–";

/// Spacer text that only draws a line, like `---`, `___` or `...`.
fn is_rule(text: &str) -> bool {
	!text.is_empty() && text.chars().all(|c| RULE_CHARS.contains(c))
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn own_talking_marks_our_row() {
		let state = crate::fake::server(40, &mut crate::fake::Rng::new(1));
		let mut view = TreeViewState::default();
		let talking = |view: &TreeViewState| -> Vec<i32> {
			tree_items(&state, view).0.into_iter().filter(|i| i.talking).map(|i| i.id).collect()
		};
		assert!(talking(&view).is_empty());
		view.own_talking = true;
		assert_eq!(talking(&view), [i32::from(state.own_client)]);
	}

	#[test]
	fn rules_and_text() {
		assert!(is_rule("---"));
		assert!(is_rule("─"));
		assert!(!is_rule(""));
		assert!(!is_rule("-=Games=-"));
	}
}
