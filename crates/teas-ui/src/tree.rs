//! `ServerState` → rows for the channel tree view.

use std::collections::{BTreeSet, HashMap, HashSet};

use teas_client::{ChannelKind, ServerState, SpacerAlign as Align, TreeRow};

use slint::{ModelRc, VecModel};

use crate::chat_model::{avatar_color, initial};
use crate::icons::{Pictures, badges, decorated_name};
use crate::{RowKind, SpacerAlign, TreeBadge, TreeItem};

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
	/// Clients muted for us only.
	pub local_muted: HashSet<u16>,
	/// Whom we whisper to on this server.
	pub whisper: WhisperSet,
}

/// The clients and channels we whisper to instead of talking to our channel.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WhisperSet {
	pub clients: BTreeSet<u16>,
	pub channels: BTreeSet<u64>,
}

impl WhisperSet {
	pub fn is_empty(&self) -> bool {
		self.clients.is_empty() && self.channels.is_empty()
	}

	/// What to hand the voice engine; `None` talks to the channel.
	pub fn target(&self) -> Option<teas_audio::WhisperTarget> {
		(!self.is_empty()).then(|| teas_audio::WhisperTarget {
			clients: self.clients.iter().copied().collect(),
			channels: self.channels.iter().copied().collect(),
		})
	}

	/// Drop clients that left and channels that were deleted. Returns whether anything went.
	pub fn retain_existing(&mut self, state: &ServerState) -> bool {
		let before = (self.clients.len(), self.channels.len());
		self.clients.retain(|c| state.clients.contains_key(c));
		self.channels.retain(|c| state.channels.contains_key(c));
		before != (self.clients.len(), self.channels.len())
	}

	/// Names for the status bar: "Ann, Ben, #Lobby"; long lists end in "+2".
	pub fn label(&self, state: &ServerState) -> String {
		let names: Vec<String> = self
			.clients
			.iter()
			.filter_map(|c| state.clients.get(c).map(|c| c.name.clone()))
			.chain(
				self.channels
					.iter()
					.filter_map(|c| state.channels.get(c).map(|c| format!("#{}", c.name))),
			)
			.collect();
		const SHOWN: usize = 3;
		match names.len() {
			n if n > SHOWN => format!("{} +{}", names[..SHOWN].join(", "), n - SHOWN),
			_ => names.join(", "),
		}
	}
}

impl TreeViewState {
	pub fn toggle(&mut self, channel: u64) {
		if !self.collapsed.remove(&channel) {
			self.collapsed.insert(channel);
		}
	}
}

/// Flatten the tree. Also returns the row identities so callbacks can map an index back.
/// `pics` has the avatars and icons that have arrived.
pub fn tree_items(
	state: &ServerState,
	view: &TreeViewState,
	pics: &dyn Pictures,
) -> (Vec<TreeItem>, Vec<TreeRow>) {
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
				let icon = pics.icon(ch.icon).map(|(image, tint)| TreeBadge {
					image,
					tint,
					label: "Channel icon".into(),
				});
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
					whispered: view.whisper.channels.contains(&id),
					has_icon: icon.is_some(),
					icon: icon.unwrap_or_default(),
					..Default::default()
				}
			}
			TreeRow::Client { id, depth } => {
				let c = &state.clients[&id];
				let avatar =
					(!c.avatar_hash.is_empty()).then(|| pics.avatar(&c.avatar_hash)).flatten();
				TreeItem {
					kind: RowKind::Client,
					id: i32::from(id),
					depth: depth as i32,
					name: decorated_name(state, c).into(),
					has_avatar: avatar.is_some(),
					avatar: avatar.unwrap_or_default(),
					badges: ModelRc::new(VecModel::from(badges(state, c, pics))),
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
					local_muted: view.local_muted.contains(&id),
					whispered: view.whisper.clients.contains(&id),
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
			tree_items(&state, view, &())
				.0
				.into_iter()
				.filter(|i| i.talking)
				.map(|i| i.id)
				.collect()
		};
		assert!(talking(&view).is_empty());
		view.own_talking = true;
		assert_eq!(talking(&view), [i32::from(state.own_client)]);
	}

	#[test]
	fn whisper_set_marks_rows_and_follows_the_server() {
		let mut state = crate::fake::server(40, &mut crate::fake::Rng::new(1));
		let mut view = TreeViewState::default();
		let other = *state.clients.keys().find(|&&c| c != state.own_client).unwrap();
		let channel = state.clients[&other].channel;
		view.whisper.clients.insert(other);
		view.whisper.channels.insert(channel);
		view.local_muted.insert(other);

		let items = tree_items(&state, &view, &()).0;
		let row = items.iter().find(|i| i.kind == RowKind::Client && i.id == i32::from(other));
		assert!(row.is_some_and(|r| r.whispered && r.local_muted));
		let ch = items.iter().find(|i| i.kind == RowKind::Channel && i.id == channel as i32);
		assert!(ch.is_some_and(|c| c.whispered));

		let target = view.whisper.target().unwrap();
		assert_eq!((target.clients, target.channels), (vec![other], vec![channel]));
		let name = state.clients[&other].name.clone();
		assert!(view.whisper.label(&state).starts_with(&name));

		// The client leaves: it drops out, the channel stays.
		state.clients.remove(&other);
		assert!(view.whisper.retain_existing(&state));
		assert!(!view.whisper.retain_existing(&state));
		assert_eq!(view.whisper.clients.len(), 0);
		assert!(!view.whisper.is_empty());
	}

	#[test]
	fn whisper_label_shortens_long_lists() {
		let mut state = ServerState::default();
		let mut set = WhisperSet::default();
		for (id, name) in [(1, "Ann"), (2, "Ben"), (3, "Cid"), (4, "Dot"), (5, "Eve")] {
			state.clients.insert(
				id,
				teas_client::ClientInfo {
					id,
					uid: String::new(),
					name: name.into(),
					channel: 1,
					input_muted: false,
					output_muted: false,
					input_hardware: true,
					away_message: None,
					talk_power: 0,
					is_channel_commander: false,
					is_priority_speaker: false,
					is_query: false,
					country_code: String::new(),
					server_groups: Vec::new(),
					avatar_hash: String::new(),
					..Default::default()
				},
			);
			set.clients.insert(id);
		}
		assert_eq!(set.label(&state), "Ann, Ben, Cid +2");
		assert!(WhisperSet::default().target().is_none());
	}

	#[test]
	fn rules_and_text() {
		assert!(is_rule("---"));
		assert!(is_rule("─"));
		assert!(!is_rule(""));
		assert!(!is_rule("-=Games=-"));
	}
}
