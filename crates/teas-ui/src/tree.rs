//! `ServerState` → rows for the channel tree view.

use std::collections::{BTreeSet, HashMap, HashSet};

use teas_client::{ChannelKind, ServerState, SpacerAlign as Align, TreeRow};

use slint::{Model, ModelRc, VecModel};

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
	/// Users picked with Ctrl/Cmd- and Shift-click, to act on together.
	pub selection: ClientSelection,
	/// Users on their way to another channel, while one is being chosen.
	pub moving: Option<MoveInProgress>,
}

/// How a click on a user changes the selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectClick {
	/// A plain click: only this user.
	Only,
	/// Ctrl-click (Cmd on macOS): add or remove this user.
	Toggle,
	/// Shift-click: everyone between the last clicked user and this one.
	Range,
}

/// The users selected in the tree. One user is the ordinary single selection; two or more
/// are acted on together by moves.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClientSelection {
	ids: BTreeSet<u16>,
	/// Where a Shift-click range starts: the last user clicked without Shift.
	anchor: Option<u16>,
}

impl ClientSelection {
	/// Apply a click on `id`. `order` is the users in tree order, for ranges.
	pub fn click(&mut self, id: u16, how: SelectClick, order: &[u16]) {
		match how {
			SelectClick::Only => {
				self.ids = BTreeSet::from([id]);
				self.anchor = Some(id);
			}
			SelectClick::Toggle => {
				if !self.ids.remove(&id) {
					self.ids.insert(id);
				}
				self.anchor = Some(id);
			}
			SelectClick::Range => {
				let pos = |c: u16| order.iter().position(|&o| o == c);
				match (self.anchor.and_then(pos), pos(id)) {
					(Some(a), Some(b)) => {
						self.ids = order[a.min(b)..=a.max(b)].iter().copied().collect();
					}
					_ => self.click(id, SelectClick::Only, order),
				}
			}
		}
	}

	pub fn clear(&mut self) {
		self.ids.clear();
		self.anchor = None;
	}

	pub fn contains(&self, id: u16) -> bool {
		self.ids.contains(&id)
	}

	pub fn len(&self) -> usize {
		self.ids.len()
	}

	pub fn is_empty(&self) -> bool {
		self.ids.is_empty()
	}

	/// Several users: the tree marks each and moves act on all of them.
	pub fn is_multi(&self) -> bool {
		self.ids.len() > 1
	}

	pub fn ids(&self) -> Vec<u16> {
		self.ids.iter().copied().collect()
	}

	/// Whom an action on `id` applies to: the whole selection if `id` is part of a
	/// multi-selection, else only `id`.
	pub fn targets(&self, id: u16) -> Vec<u16> {
		if self.is_multi() && self.contains(id) { self.ids() } else { vec![id] }
	}

	/// Drop users that left. Returns whether anyone went.
	pub fn retain_existing(&mut self, state: &ServerState) -> bool {
		let before = self.ids.len();
		self.ids.retain(|c| state.clients.contains_key(c));
		if self.anchor.is_some_and(|a| !state.clients.contains_key(&a)) {
			self.anchor = None;
		}
		before != self.ids.len()
	}
}

/// A move of users to another channel that is waiting for the channel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MoveInProgress {
	pub clients: Vec<u16>,
	/// They are being dragged; otherwise the next channel clicked takes them.
	pub dragging: bool,
}

/// Of `clients`, the other users a move to `channel` would actually move: ones still on the
/// server and not already there. Our own client is left out; joining is a separate path
/// that asks for passwords. Empty if `channel` is gone or a spacer.
pub fn plan_move(state: &ServerState, clients: &[u16], channel: u64) -> Vec<u16> {
	if state.channels.get(&channel).is_none_or(|c| c.kind != ChannelKind::Normal) {
		return Vec::new();
	}
	let mut seen = HashSet::new();
	clients
		.iter()
		.copied()
		.filter(|id| seen.insert(*id))
		.filter(|id| *id != state.own_client)
		.filter(|id| state.clients.get(id).is_some_and(|c| c.channel != channel))
		.collect()
}

/// Of `clients`, those "Move to My Channel" would fetch: other users not already with us.
pub fn fetchable(state: &ServerState, clients: &[u16]) -> Vec<u16> {
	match state.own_channel() {
		Some(own) => plan_move(state, clients, own),
		None => Vec::new(),
	}
}

/// Names for the move hint: "Ann", "Ann and Ben", "Ann, Ben and Cid", "Ann, Ben and 3 others".
pub fn names_label(state: &ServerState, clients: &[u16]) -> String {
	let names: Vec<&str> =
		clients.iter().filter_map(|c| state.clients.get(c)).map(|c| c.name.as_str()).collect();
	match names.as_slice() {
		[] => String::new(),
		[one] => (*one).to_string(),
		[a, b] => format!("{a} and {b}"),
		[a, b, c] => format!("{a}, {b} and {c}"),
		[a, b, rest @ ..] => format!("{a}, {b} and {} others", rest.len()),
	}
}

/// Put fresh rows into the tree's model. Rows are updated in place when their number is
/// unchanged, so the list keeps its row elements: a drag that started on one survives, and
/// nothing is rebuilt when only a flag changed.
pub fn update_model(model: &VecModel<TreeItem>, items: Vec<TreeItem>) {
	if model.row_count() != items.len() {
		model.set_vec(items);
		return;
	}
	for (i, item) in items.into_iter().enumerate() {
		if model.row_data(i).as_ref() != Some(&item) {
			model.set_row_data(i, item);
		}
	}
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
					in_selection: view.selection.is_multi() && view.selection.contains(id),
					moving: view.moving.as_ref().is_some_and(|m| m.clients.contains(&id)),
					here: own_channel == Some(c.channel),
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

	/// A server with channels 1 and 2 and a spacer 3; we are client 1 in channel 1.
	fn small_server(clients: &[(u16, &str, u64)]) -> ServerState {
		let mut state = ServerState { own_client: 1, ..Default::default() };
		for (id, kind) in [
			(1, ChannelKind::Normal),
			(2, ChannelKind::Normal),
			(3, ChannelKind::Spacer { align: Align::Left, text: String::new() }),
		] {
			state.channels.insert(
				id,
				teas_client::ChannelInfo {
					id,
					name: format!("Channel {id}"),
					kind,
					..Default::default()
				},
			);
		}
		for &(id, name, channel) in clients {
			state.clients.insert(
				id,
				teas_client::ClientInfo { id, name: name.into(), channel, ..Default::default() },
			);
		}
		state
	}

	#[test]
	fn selection_clicks() {
		let order = [10, 11, 12, 13, 14];
		let mut sel = ClientSelection::default();
		sel.click(11, SelectClick::Only, &order);
		assert_eq!(sel.ids(), [11]);
		assert!(!sel.is_multi());

		// Ctrl-click adds and removes.
		sel.click(13, SelectClick::Toggle, &order);
		assert_eq!(sel.ids(), [11, 13]);
		assert!(sel.is_multi());
		sel.click(11, SelectClick::Toggle, &order);
		assert_eq!(sel.ids(), [13]);

		// Shift-click spans from the last click without Shift (11, even though that click
		// removed it), either way round, and keeps that anchor.
		sel.click(10, SelectClick::Range, &order);
		assert_eq!(sel.ids(), [10, 11]);
		sel.click(14, SelectClick::Range, &order);
		assert_eq!(sel.ids(), [11, 12, 13, 14]);

		// A plain click starts over.
		sel.click(12, SelectClick::Only, &order);
		assert_eq!(sel.ids(), [12]);

		// Shift-click without an anchor, or on a user not in the tree, selects just them.
		let mut fresh = ClientSelection::default();
		fresh.click(12, SelectClick::Range, &order);
		assert_eq!(fresh.ids(), [12]);
		fresh.click(99, SelectClick::Range, &order);
		assert_eq!(fresh.ids(), [99]);

		sel.clear();
		assert!(sel.is_empty());
	}

	#[test]
	fn selection_targets_and_departures() {
		let state = small_server(&[(1, "Me", 1), (2, "Ann", 2), (3, "Ben", 2)]);
		let mut sel = ClientSelection::default();
		sel.click(2, SelectClick::Only, &[]);
		sel.click(3, SelectClick::Toggle, &[]);
		// An action on a selected user takes the whole selection, on anyone else only them.
		assert_eq!(sel.targets(2), [2, 3]);
		assert_eq!(sel.targets(1), [1]);
		sel.click(4, SelectClick::Toggle, &[]);
		assert_eq!(sel.len(), 3);
		assert!(sel.retain_existing(&state));
		assert_eq!(sel.ids(), [2, 3]);
		assert!(!sel.retain_existing(&state));
		// A single selection acts on its user only.
		sel.click(2, SelectClick::Only, &[]);
		assert_eq!(sel.targets(2), [2]);
	}

	#[test]
	fn moves_skip_who_need_not_or_cannot_go() {
		let state = small_server(&[(1, "Me", 1), (2, "Ann", 2), (3, "Ben", 1), (4, "Cid", 2)]);
		// Ourselves, users already there, gone users and repeats are left out.
		assert_eq!(plan_move(&state, &[1, 2, 3, 4, 9, 3], 2), [3]);
		assert_eq!(plan_move(&state, &[2, 3, 4], 1), [2, 4]);
		// Not into spacers or channels that are gone.
		assert!(plan_move(&state, &[2], 3).is_empty());
		assert!(plan_move(&state, &[2], 42).is_empty());
		// "Move to my channel": everyone not already with us.
		assert_eq!(fetchable(&state, &[1, 2, 3, 4]), [2, 4]);
		let mut alone = state.clone();
		alone.own_client = 77;
		assert!(fetchable(&alone, &[2]).is_empty());
	}

	#[test]
	fn move_labels() {
		let state = small_server(&[
			(1, "Me", 1),
			(2, "Ann", 2),
			(3, "Ben", 2),
			(4, "Cid", 2),
			(5, "Dot", 2),
			(6, "Eve", 2),
		]);
		assert_eq!(names_label(&state, &[]), "");
		assert_eq!(names_label(&state, &[2, 99]), "Ann");
		assert_eq!(names_label(&state, &[2, 3]), "Ann and Ben");
		assert_eq!(names_label(&state, &[2, 3, 4]), "Ann, Ben and Cid");
		assert_eq!(names_label(&state, &[2, 3, 4, 5, 6]), "Ann, Ben and 3 others");
	}

	#[test]
	fn rows_show_selection_moves_and_our_channel() {
		let state = small_server(&[(1, "Me", 1), (2, "Ann", 2), (3, "Ben", 1), (4, "Cid", 2)]);
		let mut view = TreeViewState::default();
		let client = |view: &TreeViewState, id: i32| -> TreeItem {
			tree_items(&state, view, &())
				.0
				.into_iter()
				.find(|i| i.kind == RowKind::Client && i.id == id)
				.unwrap()
		};
		assert!(client(&view, 3).here && !client(&view, 2).here);
		// One selected user is the ordinary selection, not marked row by row.
		view.selection.click(2, SelectClick::Only, &[]);
		assert!(!client(&view, 2).in_selection);
		view.selection.click(4, SelectClick::Toggle, &[]);
		assert!(client(&view, 2).in_selection && client(&view, 4).in_selection);
		assert!(!client(&view, 3).in_selection);
		view.moving = Some(MoveInProgress { clients: vec![2, 4], dragging: true });
		assert!(client(&view, 4).moving && !client(&view, 3).moving);
	}

	#[test]
	fn model_updates_in_place_when_the_shape_holds() {
		let item = |id: i32, name: &str| TreeItem { id, name: name.into(), ..Default::default() };
		let model = VecModel::from(vec![item(1, "a"), item(2, "b")]);
		update_model(&model, vec![item(1, "a"), item(2, "B")]);
		assert_eq!(model.row_data(1).unwrap().name, "B");
		assert_eq!(model.row_count(), 2);
		update_model(&model, vec![item(3, "c")]);
		assert_eq!(model.row_count(), 1);
		assert_eq!(model.row_data(0).unwrap().id, 3);
	}

	#[test]
	fn rules_and_text() {
		assert!(is_rule("---"));
		assert!(is_rule("─"));
		assert!(!is_rule(""));
		assert!(!is_rule("-=Games=-"));
	}
}
