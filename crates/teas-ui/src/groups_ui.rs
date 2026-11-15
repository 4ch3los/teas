//! Groups and permissions: a user's groups, the server's groups with their members, and
//! the permission editor for groups, channels and users.
//!
//! Changes apply at once, as in TeamSpeak: the client lists the permissions again after
//! each change and the server tells everyone about group changes. The demo keeps its own
//! permissions so the screens can be tried without a server.

use std::collections::HashMap;
use std::sync::Arc;

use slint::{ModelRc, SharedString, VecModel};
use teas_client::{
	Action, ConnectionId, GRANT, GroupInfo, GroupKind, GroupMember, GroupUse, PermissionDef,
	PermissionTarget, PermissionValue, ServerState, permission_category,
};

use crate::{GroupChoice, GroupListItem, MemberItem, PermissionItem, PromptInfo, Ui, UserAction};

/// The permission editor's target and what the server sent for it.
struct PermView {
	connection: ConnectionId,
	/// One target, or for users the server and their channel (the tabs).
	targets: Vec<PermissionTarget>,
	scope: usize,
	values: Option<Result<Vec<PermissionValue>, String>>,
}

#[derive(Default)]
pub(crate) struct Groups {
	/// The user whose groups sheet is open.
	client: Option<u16>,
	/// The group sheet: server or channel groups, the selected group and its members.
	kind: Option<GroupKind>,
	selected: u64,
	members: Vec<GroupMember>,
	/// What a prompt offers: groups to copy for a new group, users to add.
	choices: Vec<u64>,
	perm: Option<PermView>,
	/// Permission names per server tab, asked for once.
	definitions: HashMap<ConnectionId, Arc<[PermissionDef]>>,
	/// The demo's permissions.
	demo: HashMap<PermissionTarget, Vec<PermissionValue>>,
}

fn strings(v: impl IntoIterator<Item = String>) -> ModelRc<SharedString> {
	ModelRc::new(VecModel::from(v.into_iter().map(SharedString::from).collect::<Vec<_>>()))
}

/// Regular groups (the ones users can be in), in the server's order.
fn regular(groups: &HashMap<u64, GroupInfo>) -> Vec<(u64, &GroupInfo)> {
	let mut list: Vec<_> = groups
		.iter()
		.filter(|(_, g)| g.kind == GroupUse::Regular)
		.map(|(id, g)| (*id, g))
		.collect();
	// As TeamSpeak: by sort id, then by id.
	list.sort_by_key(|(id, g)| (g.sort_id, *id));
	list
}

fn groups_of(state: &ServerState, kind: GroupKind) -> &HashMap<u64, GroupInfo> {
	match kind {
		GroupKind::Server => &state.server_groups,
		GroupKind::Channel => &state.channel_groups,
	}
}

/// What the server's error names mean, for people.
fn friendly(error: &str) -> String {
	match error {
		"PermissionDefaultGroupForbidden" => {
			"The server's default group cannot be changed like that: users without another group are in it.".into()
		}
		e if e.contains("Permission") => {
			"You do not have the permission for this on this server.".into()
		}
		"DatabaseEmptyResult" => "Nothing here.".into(),
		e => format!("The server said: {e}."),
	}
}

impl Ui {
	fn groups(&self) -> std::cell::RefMut<'_, Groups> {
		self.groups.borrow_mut()
	}

	// ---- A user's groups ---------------------------------------------------------------

	pub(crate) fn open_client_groups(&self, client: u16) {
		self.groups().client = Some(client);
		self.refresh_client_groups();
		if let Some(w) = self.window() {
			w.set_showing_client_groups(true);
		}
	}

	pub(crate) fn refresh_client_groups(&self) {
		let Some(w) = self.window() else { return };
		let Some(client) = self.groups.borrow().client else { return };
		let state = self.state.borrow();
		let Some(c) = state.clients.get(&client) else {
			// They left.
			w.set_showing_client_groups(false);
			return;
		};
		let title = if client == state.own_client {
			"Your groups".into()
		} else {
			format!("Groups of {}", c.name)
		};
		let channel = state.channels.get(&c.channel).map(|ch| ch.name.clone()).unwrap_or_default();
		// Users are in the default group when in no other: it cannot be given or taken.
		let server: Vec<GroupChoice> = regular(&state.server_groups)
			.into_iter()
			.filter(|(id, _)| *id != state.info.default_server_group)
			.map(|(id, g)| GroupChoice {
				id: id as i32,
				name: g.name.as_str().into(),
				on: c.server_groups.contains(&id),
			})
			.collect();
		let channel_groups: Vec<GroupChoice> = regular(&state.channel_groups)
			.into_iter()
			.map(|(id, g)| GroupChoice {
				id: id as i32,
				name: g.name.as_str().into(),
				on: c.channel_group == id,
			})
			.collect();
		w.set_client_groups_title(title.into());
		w.set_client_groups_channel(channel.into());
		w.set_client_server_groups(ModelRc::new(VecModel::from(server)));
		w.set_client_channel_groups(ModelRc::new(VecModel::from(channel_groups)));
	}

	pub(crate) fn client_server_group_toggled(&self, group: i32, on: bool) {
		let Some(client) = self.groups.borrow().client else { return };
		let group = group as u64;
		let Some(db) = self.state.borrow().clients.get(&client).map(|c| c.database_id) else {
			return;
		};
		let connection = self.connection();
		if self.is_live() {
			self.dispatch(if on {
				Action::AddToServerGroup { connection, group, client: db }
			} else {
				Action::RemoveFromServerGroup { connection, group, client: db }
			});
		} else {
			self.change_client(client, |c| {
				c.server_groups.retain(|g| *g != group);
				if on {
					c.server_groups.push(group);
				}
			});
		}
	}

	pub(crate) fn client_channel_group_chosen(&self, group: i32) {
		let Some(client) = self.groups.borrow().client else { return };
		let group = group as u64;
		let Some((db, channel)) =
			self.state.borrow().clients.get(&client).map(|c| (c.database_id, c.channel))
		else {
			return;
		};
		if self.is_live() {
			let connection = self.connection();
			self.dispatch(Action::SetChannelGroup { connection, group, channel, client: db });
		} else {
			self.change_client(client, |c| c.channel_group = group);
		}
	}

	/// Demo: change a user and show it.
	fn change_client(&self, client: u16, f: impl FnOnce(&mut teas_client::ClientInfo)) {
		{
			let mut state = self.state.borrow_mut();
			if let Some(c) = Arc::make_mut(&mut state).clients.get_mut(&client) {
				f(c);
			}
		}
		self.refresh_tree();
		self.refresh_groups_ui();
	}

	/// The state changed: show it in the open sheets.
	pub(crate) fn refresh_groups_ui(&self) {
		let Some(w) = self.window() else { return };
		if w.get_showing_client_groups() {
			self.refresh_client_groups();
		}
		if w.get_showing_groups() {
			self.refresh_group_list();
		}
	}

	// ---- The server's groups -----------------------------------------------------------

	pub(crate) fn open_groups(&self) {
		let Some(w) = self.window() else { return };
		let kind = match w.get_groups_tab() {
			1 => GroupKind::Channel,
			_ => GroupKind::Server,
		};
		self.groups().kind = Some(kind);
		w.set_group_open(false);
		w.set_showing_groups(true);
		self.refresh_group_list();
	}

	pub(crate) fn groups_tab_changed(&self, tab: i32) {
		let kind = if tab == 1 { GroupKind::Channel } else { GroupKind::Server };
		{
			let mut g = self.groups();
			g.kind = Some(kind);
			g.selected = 0;
			g.members.clear();
		}
		self.refresh_group_list();
	}

	pub(crate) fn groups_closed(&self) {
		let mut g = self.groups();
		g.kind = None;
		g.selected = 0;
		g.members.clear();
	}

	/// The list of groups and the selected one; selects the first when none is.
	fn refresh_group_list(&self) {
		let Some(w) = self.window() else { return };
		let Some(kind) = self.groups.borrow().kind else { return };
		let (items, first, selected) = {
			let state = self.state.borrow();
			let default = match kind {
				GroupKind::Server => state.info.default_server_group,
				GroupKind::Channel => state.info.default_channel_group,
			};
			let list = regular(groups_of(&state, kind));
			let items: Vec<GroupListItem> = list
				.iter()
				.map(|(id, g)| GroupListItem {
					id: *id as i32,
					name: g.name.as_str().into(),
					detail: group_detail(*id, g, default).into(),
				})
				.collect();
			let selected = self.groups.borrow().selected;
			let selected = list
				.iter()
				.find(|(id, _)| *id == selected)
				.map(|(id, g)| (*id, g.name.clone(), group_detail(*id, g, default)));
			(items, list.first().map(|(id, _)| *id), selected)
		};
		w.set_groups(ModelRc::new(VecModel::from(items)));
		match selected {
			Some((id, name, detail)) => {
				w.set_group_selected(id as i32);
				w.set_group_name(name.into());
				w.set_group_detail(detail.into());
			}
			// The selected group is gone (or none was selected yet).
			None => match first {
				// Phones open a group only when tapped.
				Some(first) if !w.get_compact() => self.group_select(first as i32),
				_ => {
					self.groups().selected = 0;
					w.set_group_selected(0);
					w.set_group_open(false);
				}
			},
		}
	}

	pub(crate) fn group_select(&self, id: i32) {
		let Some(w) = self.window() else { return };
		let Some(kind) = self.groups.borrow().kind else { return };
		{
			let mut g = self.groups();
			g.selected = id as u64;
			g.members.clear();
		}
		w.set_group_selected(id);
		w.set_group_members(ModelRc::default());
		w.set_group_members_error(SharedString::new());
		let default = {
			let state = self.state.borrow();
			match kind {
				GroupKind::Server => state.info.default_server_group,
				GroupKind::Channel => state.info.default_channel_group,
			}
		};
		// Nobody is listed in the default group: it is what users without another have.
		w.set_group_is_default(id as u64 == default);
		w.set_group_members_loading(id as u64 != default);
		self.refresh_group_list();
		if id as u64 == default {
			return;
		}
		if self.is_live() {
			let connection = self.connection();
			self.dispatch(Action::ListGroupMembers { connection, kind, group: id as u64 });
		} else {
			let members = self.demo_members(kind, id as u64);
			self.show_members(kind, id as u64, Ok(members));
		}
	}

	fn demo_members(&self, kind: GroupKind, group: u64) -> Vec<GroupMember> {
		let state = self.state.borrow();
		let mut list: Vec<GroupMember> = state
			.clients
			.values()
			.filter(|c| match kind {
				GroupKind::Server => c.server_groups.contains(&group),
				GroupKind::Channel => c.channel_group == group,
			})
			.map(|c| GroupMember {
				database_id: c.database_id,
				name: c.name.clone(),
				uid: c.uid.clone(),
				channel: if kind == GroupKind::Channel { c.channel } else { 0 },
			})
			.collect();
		list.sort_by_cached_key(|m| m.name.to_lowercase());
		list
	}

	pub(crate) fn show_members(
		&self,
		kind: GroupKind,
		group: u64,
		members: Result<Vec<GroupMember>, String>,
	) {
		let Some(w) = self.window() else { return };
		{
			let g = self.groups.borrow();
			if g.kind != Some(kind) || g.selected != group {
				return;
			}
		}
		w.set_group_members_loading(false);
		match members {
			Ok(members) => {
				let rows: Vec<MemberItem> = {
					let state = self.state.borrow();
					members
						.iter()
						.map(|m| {
							let online =
								state.clients.values().any(|c| c.database_id == m.database_id);
							let detail = match kind {
								GroupKind::Channel => state
									.channels
									.get(&m.channel)
									.map(|c| format!("In {}", c.name))
									.unwrap_or_else(|| format!("In channel {}", m.channel)),
								GroupKind::Server if online => "Online".into(),
								GroupKind::Server => String::new(),
							};
							MemberItem {
								id: m.database_id as i32,
								name: if m.name.is_empty() {
									format!("User {}", m.database_id).into()
								} else {
									m.name.as_str().into()
								},
								detail: detail.into(),
								channel: m.channel as i32,
							}
						})
						.collect()
				};
				w.set_group_members_error(SharedString::new());
				w.set_group_members(ModelRc::new(VecModel::from(rows)));
				self.groups().members = members;
			}
			Err(e) => {
				w.set_group_members(ModelRc::default());
				w.set_group_members_error(friendly(&e).into());
			}
		}
	}

	pub(crate) fn group_remove_member(&self, member: MemberItem) {
		let Some(kind) = self.groups.borrow().kind else { return };
		let group = self.groups.borrow().selected;
		let client = member.id as u64;
		let connection = self.connection();
		if self.is_live() {
			let action = match kind {
				GroupKind::Server => Action::RemoveFromServerGroup { connection, group, client },
				// A channel group is taken away by giving the server's default one.
				GroupKind::Channel => Action::SetChannelGroup {
					connection,
					group: self.state.borrow().info.default_channel_group,
					channel: member.channel as u64,
					client,
				},
			};
			self.dispatch(action);
		} else {
			let id = self
				.state
				.borrow()
				.clients
				.values()
				.find(|c| c.database_id == client)
				.map(|c| c.id);
			let default = self.state.borrow().info.default_channel_group;
			if let Some(id) = id {
				self.change_client(id, |c| match kind {
					GroupKind::Server => c.server_groups.retain(|g| *g != group),
					GroupKind::Channel => c.channel_group = default,
				});
			}
			self.group_select(group as i32);
		}
	}

	fn selected_group(&self) -> Option<(GroupKind, u64, String)> {
		let g = self.groups.borrow();
		let kind = g.kind?;
		let state = self.state.borrow();
		let name = groups_of(&state, kind).get(&g.selected)?.name.clone();
		Some((kind, g.selected, name))
	}

	fn kind_word(kind: GroupKind) -> &'static str {
		match kind {
			GroupKind::Server => "server group",
			GroupKind::Channel => "channel group",
		}
	}

	/// The prompts for new, rename, delete and add member.
	pub(crate) fn open_group_prompt(&self, action: UserAction) {
		let Some(w) = self.window() else { return };
		let Some(kind) = self.groups.borrow().kind else { return };
		let selected = self.selected_group();
		let word = Self::kind_word(kind);
		let prompt = match (action, selected) {
			(UserAction::NewGroup, _) => {
				let others: Vec<(u64, String)> = {
					let state = self.state.borrow();
					regular(groups_of(&state, kind))
						.into_iter()
						.map(|(id, g)| (id, g.name.clone()))
						.collect()
				};
				let current = self.groups.borrow().selected;
				let choice = others.iter().position(|(id, _)| *id == current).map_or(0, |i| i + 1);
				self.groups().choices =
					std::iter::once(0).chain(others.iter().map(|(id, _)| *id)).collect();
				PromptInfo {
					action,
					title: format!("New {word}").into(),
					field_label: "Name".into(),
					placeholder: "Moderators".into(),
					confirm: "Create".into(),
					choice_label: "Permissions".into(),
					choices: strings(
						std::iter::once("None".to_string())
							.chain(others.iter().map(|(_, n)| format!("Copy from {n}"))),
					),
					choice: choice as i32,
					..Default::default()
				}
			}
			(UserAction::RenameGroup, Some((_, id, name))) => PromptInfo {
				action,
				id: id as i32,
				title: format!("Rename {name}").into(),
				field_label: "Name".into(),
				text: name.into(),
				confirm: "Rename".into(),
				..Default::default()
			},
			(UserAction::DeleteGroup, Some((_, id, name))) => PromptInfo {
				action,
				id: id as i32,
				title: format!("Delete {name}?").into(),
				message: format!(
					"Everyone in it loses the {word} and what it allows. This cannot be undone."
				)
				.into(),
				no_field: true,
				confirm: "Delete".into(),
				danger: true,
				..Default::default()
			},
			(UserAction::AddGroupMember, Some((GroupKind::Server, id, name))) => {
				let candidates: Vec<(u64, String)> = {
					let state = self.state.borrow();
					let mut list: Vec<(u64, String)> = state
						.clients
						.values()
						.filter(|c| !c.is_query && !c.server_groups.contains(&id))
						.map(|c| (c.database_id, c.name.clone()))
						.collect();
					list.sort_by_cached_key(|(_, n)| n.to_lowercase());
					list
				};
				if candidates.is_empty() {
					PromptInfo {
						action: UserAction::Message,
						title: format!("Add to {name}").into(),
						message: "Everyone online is in this group already. Users who are offline can be added from their details once they are here."
							.into(),
						no_field: true,
						confirm: "OK".into(),
						..Default::default()
					}
				} else {
					self.groups().choices = candidates.iter().map(|(db, _)| *db).collect();
					PromptInfo {
						action,
						id: id as i32,
						title: format!("Add to {name}").into(),
						message: "Users online now.".into(),
						no_field: true,
						confirm: "Add".into(),
						choice_label: "User".into(),
						choices: strings(candidates.into_iter().map(|(_, n)| n)),
						..Default::default()
					}
				}
			}
			_ => return,
		};
		w.set_prompt(prompt);
		w.set_prompting(true);
	}

	pub(crate) fn group_prompt_confirmed(
		&self,
		action: UserAction,
		id: i32,
		text: &str,
		choice: i32,
	) {
		let Some(kind) = self.groups.borrow().kind else { return };
		let connection = self.connection();
		let group = id as u64;
		let name = text.trim().to_string();
		let choice = self.groups.borrow().choices.get(choice.max(0) as usize).copied();
		match action {
			UserAction::NewGroup if !name.is_empty() => {
				let copy_from = choice.filter(|c| *c != 0);
				if self.is_live() {
					self.dispatch(Action::CreateGroup { connection, kind, name, copy_from });
				} else {
					let id = {
						let mut state = self.state.borrow_mut();
						let s = Arc::make_mut(&mut state);
						let groups = match kind {
							GroupKind::Server => &mut s.server_groups,
							GroupKind::Channel => &mut s.channel_groups,
						};
						let id = groups.keys().max().copied().unwrap_or(0) + 1;
						let sort_id = groups.values().map(|g| g.sort_id).max().unwrap_or(0) + 1;
						groups.insert(
							id,
							GroupInfo { name, sort_id, permanent: true, ..Default::default() },
						);
						id
					};
					if let Some(from) = copy_from {
						let source = self.groups.borrow().demo.get(&target_of(kind, from)).cloned();
						if let Some(values) = source {
							self.groups().demo.insert(target_of(kind, id), values);
						}
					}
					self.groups().selected = id;
					self.refresh_group_list();
					self.group_select(id as i32);
				}
			}
			UserAction::RenameGroup if !name.is_empty() => {
				if self.is_live() {
					self.dispatch(Action::RenameGroup { connection, kind, group, name });
				} else {
					self.change_demo_group(kind, group, |groups| {
						if let Some(g) = groups.get_mut(&group) {
							g.name = name;
						}
					});
				}
			}
			UserAction::DeleteGroup => {
				if self.is_live() {
					self.dispatch(Action::DeleteGroup { connection, kind, group, force: true });
				} else {
					self.change_demo_group(kind, group, |groups| {
						groups.remove(&group);
					});
				}
			}
			UserAction::AddGroupMember => {
				let Some(client) = choice else { return };
				if self.is_live() {
					self.dispatch(Action::AddToServerGroup { connection, group, client });
				} else {
					let id = self
						.state
						.borrow()
						.clients
						.values()
						.find(|c| c.database_id == client)
						.map(|c| c.id);
					if let Some(id) = id {
						self.change_client(id, |c| c.server_groups.push(group));
					}
					self.group_select(group as i32);
				}
			}
			_ => {}
		}
	}

	fn change_demo_group(
		&self,
		kind: GroupKind,
		_group: u64,
		f: impl FnOnce(&mut HashMap<u64, GroupInfo>),
	) {
		{
			let mut state = self.state.borrow_mut();
			let s = Arc::make_mut(&mut state);
			f(match kind {
				GroupKind::Server => &mut s.server_groups,
				GroupKind::Channel => &mut s.channel_groups,
			});
		}
		self.refresh_tree();
		self.refresh_groups_ui();
	}

	// ---- Permissions ---------------------------------------------------------------------

	pub(crate) fn open_group_permissions(&self) {
		let Some((kind, group, name)) = self.selected_group() else { return };
		let title = format!("Permissions of {name}");
		self.open_permissions(vec![target_of(kind, group)], title);
	}

	pub(crate) fn open_channel_permissions(&self, channel: u64) {
		let Some(name) = self.state.borrow().channels.get(&channel).map(|c| c.name.clone()) else {
			return;
		};
		self.open_permissions(
			vec![PermissionTarget::Channel(channel)],
			format!("Permissions of {name}"),
		);
	}

	pub(crate) fn open_client_permissions(&self, client: u16) {
		let Some((db, channel, name, own)) = ({
			let state = self.state.borrow();
			state
				.clients
				.get(&client)
				.map(|c| (c.database_id, c.channel, c.name.clone(), client == state.own_client))
		}) else {
			return;
		};
		let title =
			if own { "Your permissions".to_string() } else { format!("Permissions of {name}") };
		self.open_permissions(
			vec![
				PermissionTarget::Client(db),
				PermissionTarget::ChannelClient { channel, client: db },
			],
			title,
		);
	}

	fn open_permissions(&self, targets: Vec<PermissionTarget>, title: String) {
		let Some(w) = self.window() else { return };
		let connection = self.connection();
		let scopes: Vec<String> = match targets.as_slice() {
			[_, PermissionTarget::ChannelClient { channel, .. }] => {
				let channel = self
					.state
					.borrow()
					.channels
					.get(channel)
					.map(|c| c.name.clone())
					.unwrap_or_default();
				vec!["On the server".into(), format!("In {channel}")]
			}
			_ => Vec::new(),
		};
		{
			let mut g = self.groups();
			g.perm = Some(PermView { connection, targets, scope: 0, values: None });
			if !self.is_live() && g.demo.is_empty() {
				g.demo = demo_permissions();
			}
		}
		w.set_perm_title(title.into());
		w.set_perm_scopes(strings(scopes));
		w.set_perm_scope(0);
		w.set_perm_query(SharedString::new());
		w.set_perm_show_all(false);
		w.set_showing_permissions(true);
		if self.is_live() && !self.groups.borrow().definitions.contains_key(&connection) {
			self.dispatch(Action::ListPermissionDefinitions { connection });
		}
		self.request_permissions();
	}

	fn current_target(&self) -> Option<PermissionTarget> {
		let g = self.groups.borrow();
		let p = g.perm.as_ref()?;
		p.targets.get(p.scope).copied()
	}

	fn request_permissions(&self) {
		let Some(target) = self.current_target() else { return };
		if let Some(p) = self.groups().perm.as_mut() {
			p.values = None;
		}
		if self.is_live() {
			let connection = self.connection();
			self.dispatch(Action::ListPermissions { connection, target });
		} else {
			let values = self.groups.borrow().demo.get(&target).cloned().unwrap_or_default();
			if let Some(p) = self.groups().perm.as_mut() {
				p.values = Some(Ok(values));
			}
		}
		self.refresh_permissions();
	}

	pub(crate) fn permissions_closed(&self) {
		self.groups().perm = None;
		if let Some(w) = self.window() {
			w.set_perm_items(ModelRc::default());
		}
	}

	pub(crate) fn perm_scope_changed(&self, scope: i32) {
		if let Some(p) = self.groups().perm.as_mut() {
			p.scope = scope.max(0) as usize;
		}
		self.request_permissions();
	}

	pub(crate) fn on_permission_definitions(
		&self,
		connection: ConnectionId,
		list: Result<Arc<[PermissionDef]>, String>,
	) {
		match list {
			Ok(list) => {
				self.groups().definitions.insert(connection, list);
			}
			Err(e) => {
				if let Some(p) = self.groups().perm.as_mut()
					&& p.connection == connection
				{
					p.values = Some(Err(e));
				}
			}
		}
		self.refresh_permissions();
	}

	pub(crate) fn on_permissions(
		&self,
		connection: ConnectionId,
		target: PermissionTarget,
		values: Result<Vec<PermissionValue>, String>,
	) {
		{
			let mut g = self.groups();
			let Some(p) = g.perm.as_mut() else { return };
			if p.connection != connection || p.targets.get(p.scope) != Some(&target) {
				return;
			}
			p.values = Some(values);
		}
		self.refresh_permissions();
	}

	/// The definitions to show: the server's, or the demo's.
	fn definitions(&self, connection: ConnectionId) -> Option<Arc<[PermissionDef]>> {
		if self.is_live() {
			self.groups.borrow().definitions.get(&connection).cloned()
		} else {
			Some(demo_definitions())
		}
	}

	pub(crate) fn refresh_permissions(&self) {
		let Some(w) = self.window() else { return };
		let (connection, target, values) = {
			let g = self.groups.borrow();
			let Some(p) = g.perm.as_ref() else { return };
			(p.connection, p.targets.get(p.scope).copied(), p.values.clone())
		};
		let Some(target) = target else { return };
		w.set_perm_can_negate(target.can_negate());
		w.set_perm_can_skip(target.can_skip());
		let definitions = self.definitions(connection);
		let (items, loading, error) = match (definitions, values) {
			(_, Some(Err(e))) => (Vec::new(), false, friendly(&e)),
			(Some(defs), Some(Ok(values))) => {
				let query = w.get_perm_query().to_lowercase();
				(
					permission_rows(&defs, &values, query.trim(), w.get_perm_show_all()),
					false,
					String::new(),
				)
			}
			_ => (Vec::new(), true, String::new()),
		};
		w.set_perm_loading(loading);
		w.set_perm_error(error.into());
		w.set_perm_items(ModelRc::new(VecModel::from(items)));
	}

	fn current_value(&self, id: u32) -> Option<PermissionValue> {
		let g = self.groups.borrow();
		let p = g.perm.as_ref()?;
		p.values.as_ref()?.as_ref().ok()?.iter().find(|v| v.id == id).copied()
	}

	fn send_permission(&self, value: Option<PermissionValue>, id: u32) {
		let Some(target) = self.current_target() else { return };
		if self.is_live() {
			let connection = self.connection();
			self.dispatch(match value {
				Some(value) => Action::SetPermission { connection, target, value },
				None => Action::RemovePermission { connection, target, id },
			});
		} else {
			{
				let mut g = self.groups();
				let list = g.demo.entry(target).or_default();
				list.retain(|v| v.id != id);
				if let Some(value) = value {
					list.push(value);
					list.sort_by_key(|v| v.id);
				}
			}
			self.request_permissions();
		}
	}

	pub(crate) fn perm_set_value(&self, id: i32, text: &str) {
		let id = id as u32;
		let current = self.current_value(id);
		let text = text.trim();
		if text.is_empty() {
			if current.is_some() {
				self.send_permission(None, id);
			}
			return;
		}
		let Ok(value) = text.parse::<i32>() else {
			// Show the old value again.
			self.refresh_permissions();
			return;
		};
		if current.is_some_and(|c| c.value == value) {
			return;
		}
		let base = current.unwrap_or(PermissionValue { id, ..Default::default() });
		self.send_permission(Some(PermissionValue { value, ..base }), id);
	}

	pub(crate) fn perm_set_flag(&self, id: i32, flag: i32, on: bool) {
		let id = id as u32;
		let Some(mut value) = self.current_value(id) else { return };
		match flag {
			0 => value.negated = on,
			_ => value.skip = on,
		}
		self.send_permission(Some(value), id);
	}

	pub(crate) fn perm_set_grant(&self, id: i32, text: &str) {
		let id = id as u32 | GRANT;
		let current = self.current_value(id);
		let text = text.trim();
		if text.is_empty() {
			if current.is_some() {
				self.send_permission(None, id);
			}
			return;
		}
		match text.parse::<i32>() {
			Ok(value) if current.is_none_or(|c| c.value != value) => {
				self.send_permission(Some(PermissionValue { id, value, ..Default::default() }), id);
			}
			Ok(_) => {}
			Err(_) => self.refresh_permissions(),
		}
	}

	pub(crate) fn perm_remove(&self, id: i32) {
		self.send_permission(None, id as u32);
	}
}

fn target_of(kind: GroupKind, group: u64) -> PermissionTarget {
	match kind {
		GroupKind::Server => PermissionTarget::ServerGroup(group),
		GroupKind::Channel => PermissionTarget::ChannelGroup(group),
	}
}

fn group_detail(id: u64, g: &GroupInfo, default: u64) -> String {
	match (id == default, g.permanent) {
		(true, true) => "Default for new users".into(),
		(true, false) => "Default for new users · temporary".into(),
		(false, false) => "Temporary".into(),
		(false, true) => String::new(),
	}
}

/// The editor's rows: sections in the server's order, permissions set here (or all, with
/// `show_all`) that match the search.
pub(crate) fn permission_rows(
	defs: &[PermissionDef],
	values: &[PermissionValue],
	query: &str,
	show_all: bool,
) -> Vec<PermissionItem> {
	let set: HashMap<u32, PermissionValue> = values.iter().map(|v| (v.id, *v)).collect();
	let mut rows = Vec::new();
	let mut section = "";
	for d in defs {
		let value = set.get(&d.id);
		let grant = set.get(&(d.id | GRANT));
		if !show_all && value.is_none() && grant.is_none() {
			continue;
		}
		if !query.is_empty()
			&& !d.name.to_lowercase().contains(query)
			&& !d.description.to_lowercase().contains(query)
		{
			continue;
		}
		let category = permission_category(&d.name);
		if category != section {
			section = category;
			rows.push(PermissionItem { header: true, name: category.into(), ..Default::default() });
		}
		rows.push(PermissionItem {
			id: d.id as i32,
			header: false,
			name: d.name.as_str().into(),
			description: d.description.as_str().into(),
			boolean: d.name.starts_with("b_"),
			set: value.is_some(),
			value: value.map_or(0, |v| v.value),
			value_text: value.map(|v| v.value.to_string()).unwrap_or_default().into(),
			negated: value.is_some_and(|v| v.negated),
			skip: value.is_some_and(|v| v.skip),
			grant_text: grant.map(|g| g.value.to_string()).unwrap_or_default().into(),
		});
	}
	rows
}

/// A few real permissions for the demo.
fn demo_definitions() -> Arc<[PermissionDef]> {
	thread_local! {
		static DEFS: Arc<[PermissionDef]> = [
			("b_serverinstance_info_view", "Retrieve global server information"),
			("b_virtualserver_info_view", "Retrieve virtual server information"),
			("b_virtualserver_servergroup_list", "List server groups"),
			("b_virtualserver_channelgroup_list", "List channel groups"),
			("i_channel_create_modify_with_codec_maxquality", "Max quality for codec on channels"),
			("b_channel_create_permanent", "Create permanent channels"),
			("b_channel_create_temporary", "Create temporary channels"),
			("b_channel_modify_name", "Modify channel name"),
			("i_channel_needed_join_power", "Needed channel join power"),
			("i_channel_subscribe_power", "Channel subscribe power"),
			("i_group_modify_power", "Group modify power"),
			("i_group_member_add_power", "Group member add power"),
			("i_server_group_member_add_power", "Server group member add power"),
			("b_client_info_view", "Retrieve client information"),
			("i_client_talk_power", "Client talk power"),
			("i_client_poke_power", "Client poke power"),
			("i_client_needed_poke_power", "Needed client poke power"),
			("i_client_kick_from_channel_power", "Client kick from channel power"),
			("i_client_kick_from_server_power", "Client kick from server power"),
			("i_client_ban_power", "Client ban power"),
			("b_client_ignore_antiflood", "Ignore antiflood measurements"),
			("i_ft_file_upload_power", "File upload power"),
			("i_ft_file_download_power", "File download power"),
		]
		.into_iter()
		.enumerate()
		.map(|(i, (name, description))| PermissionDef {
			id: i as u32 + 1,
			name: name.into(),
			description: description.into(),
		})
		.collect();
	}
	DEFS.with(Clone::clone)
}

/// The demo's permissions, set on its groups, channels and users.
pub(crate) fn demo_permissions() -> HashMap<PermissionTarget, Vec<PermissionValue>> {
	let id = |name: &str| {
		demo_definitions().iter().find(|d| d.name == name).map(|d| d.id).unwrap_or_default()
	};
	let v = |name: &str, value: i32| PermissionValue { id: id(name), value, ..Default::default() };
	let grant = |name: &str, value: i32| PermissionValue {
		id: id(name) | GRANT,
		value,
		..Default::default()
	};
	let mut map = HashMap::new();
	map.insert(
		PermissionTarget::ServerGroup(6),
		vec![
			v("b_serverinstance_info_view", 1),
			v("b_virtualserver_info_view", 1),
			v("b_virtualserver_servergroup_list", 1),
			v("b_channel_create_permanent", 1),
			v("i_group_modify_power", 75),
			grant("i_group_modify_power", 75),
			v("i_client_kick_from_server_power", 75),
			v("i_client_ban_power", 75),
			PermissionValue { skip: true, ..v("i_client_talk_power", 75) },
			v("i_ft_file_upload_power", 100),
		],
	);
	map.insert(
		PermissionTarget::ServerGroup(7),
		vec![
			v("b_virtualserver_info_view", 1),
			v("b_channel_create_temporary", 1),
			v("b_client_info_view", 1),
			v("i_client_poke_power", 25),
			v("i_ft_file_download_power", 25),
		],
	);
	map.insert(
		PermissionTarget::ChannelGroup(5),
		vec![
			v("b_channel_modify_name", 1),
			v("i_client_kick_from_channel_power", 50),
			v("i_client_talk_power", 50),
		],
	);
	map
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn rows_show_set_permissions_in_sections() {
		let defs = demo_definitions();
		let values = demo_permissions().remove(&PermissionTarget::ServerGroup(6)).unwrap();
		let rows = permission_rows(&defs, &values, "", false);
		let headers: Vec<&str> =
			rows.iter().filter(|r| r.header).map(|r| r.name.as_str()).collect();
		assert_eq!(
			headers,
			["Server instance", "Virtual server", "Channels", "Groups", "Clients", "File transfer"]
		);
		let modify = rows.iter().find(|r| r.name == "i_group_modify_power").unwrap();
		assert_eq!((modify.value_text.as_str(), modify.grant_text.as_str()), ("75", "75"));
		let talk = rows.iter().find(|r| r.name == "i_client_talk_power").unwrap();
		assert!(talk.skip && !talk.boolean);
		assert!(rows.iter().find(|r| r.name == "b_channel_create_permanent").unwrap().boolean);
		// Grants do not get rows of their own, and unset permissions are left out.
		// Ten values, one of them the grant of i_group_modify_power.
		assert_eq!(rows.iter().filter(|r| !r.header).count(), 9);
	}

	#[test]
	fn search_and_all() {
		let defs = demo_definitions();
		let all = permission_rows(&defs, &[], "", true);
		assert_eq!(all.iter().filter(|r| !r.header).count(), defs.len());
		assert!(all.iter().all(|r| !r.set));
		let kick = permission_rows(&defs, &[], "kick", true);
		let names: Vec<&str> = kick.iter().filter(|r| !r.header).map(|r| r.name.as_str()).collect();
		assert_eq!(names, ["i_client_kick_from_channel_power", "i_client_kick_from_server_power"]);
		// The description counts too.
		assert_eq!(permission_rows(&defs, &[], "antiflood", true).len(), 2);
		assert!(permission_rows(&defs, &[], "", false).is_empty());
	}
}
