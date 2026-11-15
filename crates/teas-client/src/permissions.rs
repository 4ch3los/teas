//! Groups and permissions: the lists a server sends when asked (in parts, ended by the
//! answer to the request) and the commands that change them.
//!
//! Permissions are sent by number. The server's own list ([`PermissionDef`], asked for once
//! per session) gives each number its name and description, so Teas works with whatever
//! permissions a server version has.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::iter;
use std::sync::{Arc, RwLock};

use tracing::debug;
use tsclientlib::messages::c2s;
use tsclientlib::messages::s2c::InMessage;
use tsclientlib::prelude::*;
use tsclientlib::{
	ChannelGroupId, ChannelId, ClientDbId, GroupType, MessageHandle, Permission, ServerGroupId,
	TsError,
};
use tsproto_packets::packets::OutCommand;

use crate::client::Inner;
use crate::connection::Shared;
use crate::notify::Notification;
use crate::state::ConnectionId;

/// The power needed to change a permission ("grant" in TeamSpeak) is stored as a permission
/// of its own: the permission's id with this bit set.
pub const GRANT: u32 = 0x8000;

/// Server groups apply on the whole server, channel groups in one channel each.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GroupKind {
	Server,
	Channel,
}

/// What a group is for: regular groups hold users; templates are copied into new virtual
/// servers and query groups hold ServerQuery logins.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum GroupUse {
	Template,
	#[default]
	Regular,
	Query,
}

impl From<GroupType> for GroupUse {
	fn from(t: GroupType) -> Self {
		match t {
			GroupType::Template => GroupUse::Template,
			GroupType::Regular => GroupUse::Regular,
			GroupType::Query => GroupUse::Query,
		}
	}
}

/// Whose permissions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PermissionTarget {
	ServerGroup(u64),
	ChannelGroup(u64),
	Channel(u64),
	/// A user on the whole server, by database id.
	Client(u64),
	/// A user in one channel, by database id.
	ChannelClient {
		channel: u64,
		client: u64,
	},
}

impl PermissionTarget {
	/// Whether a permission here can be negated (only server groups).
	pub fn can_negate(self) -> bool {
		matches!(self, PermissionTarget::ServerGroup(_))
	}

	/// Whether a permission here can skip channel groups and channel permissions.
	pub fn can_skip(self) -> bool {
		matches!(self, PermissionTarget::ServerGroup(_) | PermissionTarget::Client(_))
	}
}

/// A permission the server knows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PermissionDef {
	pub id: u32,
	/// Like `b_client_kick_from_server`: `b_` permissions are on (1) or off (0), `i_` ones a
	/// number, mostly a power compared with a needed power.
	pub name: String,
	pub description: String,
}

/// A permission set on a target. Grants have ids with [`GRANT`] set.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PermissionValue {
	pub id: u32,
	pub value: i32,
	pub negated: bool,
	pub skip: bool,
}

/// A user in a group.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GroupMember {
	pub database_id: u64,
	/// Empty when the server did not say.
	pub name: String,
	pub uid: String,
	/// Channel groups: the channel this membership is for; 0 for server groups.
	pub channel: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum PermCommand {
	Definitions,
	List(PermissionTarget),
	Set { target: PermissionTarget, value: PermissionValue },
	Remove { target: PermissionTarget, id: u32 },
	Members { kind: GroupKind, group: u64 },
	CreateGroup { kind: GroupKind, name: String, copy_from: Option<u64> },
	RenameGroup { kind: GroupKind, group: u64, name: String },
	DeleteGroup { kind: GroupKind, group: u64, force: bool },
	AddToServerGroup { group: u64, client: u64 },
	RemoveFromServerGroup { group: u64, client: u64 },
	SetChannelGroup { group: u64, channel: u64, client: u64 },
}

impl PermCommand {
	pub fn name(&self) -> &'static str {
		match self {
			PermCommand::Definitions => "list permissions",
			PermCommand::List(_) => "list permissions",
			PermCommand::Set { .. } => "change the permission",
			PermCommand::Remove { .. } => "remove the permission",
			PermCommand::Members { .. } => "list the group's members",
			PermCommand::CreateGroup { .. } => "create the group",
			PermCommand::RenameGroup { .. } => "rename the group",
			PermCommand::DeleteGroup { .. } => "delete the group",
			PermCommand::AddToServerGroup { .. } => "add to the group",
			PermCommand::RemoveFromServerGroup { .. } => "remove from the group",
			PermCommand::SetChannelGroup { .. } => "change the channel group",
		}
	}
}

/// What to do once a change went through.
#[derive(Clone, Copy, Debug)]
enum After {
	Relist(PermissionTarget),
	Members(GroupKind, u64),
	Groups(GroupKind),
	Deleted(GroupKind, u64),
}

/// Lists being collected and changes waiting for their answer, for one session.
pub(crate) struct PermState {
	id: ConnectionId,
	definitions: Option<Arc<[PermissionDef]>>,
	definitions_request: Option<MessageHandle>,
	definition_parts: Vec<PermissionDef>,
	lists: HashMap<MessageHandle, PermissionTarget>,
	values: HashMap<PermissionTarget, Vec<PermissionValue>>,
	member_requests: HashMap<MessageHandle, (GroupKind, u64)>,
	members: HashMap<(GroupKind, u64), Vec<GroupMember>>,
	/// Channel group members arrive without names: asked for one by one.
	name_requests: HashMap<MessageHandle, (GroupKind, u64)>,
	ops: HashMap<MessageHandle, (&'static str, After)>,
}

impl PermState {
	pub fn new(id: ConnectionId) -> Self {
		Self {
			id,
			definitions: None,
			definitions_request: None,
			definition_parts: Vec::new(),
			lists: HashMap::new(),
			values: HashMap::new(),
			member_requests: HashMap::new(),
			members: HashMap::new(),
			name_requests: HashMap::new(),
			ops: HashMap::new(),
		}
	}

	fn failed(&self, ctx: &Inner, what: &str, error: String) {
		ctx.publish(Notification::CommandFailed { connection: self.id, what: what.into(), error });
	}

	pub fn command(&mut self, con: &mut tsclientlib::Connection, cmd: PermCommand, ctx: &Inner) {
		let what = cmd.name();
		let sent = match cmd {
			PermCommand::Definitions => {
				if let Some(list) = &self.definitions {
					ctx.publish(Notification::PermissionDefinitions {
						connection: self.id,
						list: Ok(list.clone()),
					});
					return;
				}
				if self.definitions_request.is_some() {
					return;
				}
				c2s::OutPermListRequestMessage::new().send_with_result(con).map(|h| {
					self.definition_parts.clear();
					self.definitions_request = Some(h);
				})
			}
			PermCommand::List(target) => self.list(con, target),
			PermCommand::Set { target, value } => {
				set_command(target, value).send_with_result(con).map(|h| {
					self.ops.insert(h, (what, After::Relist(target)));
				})
			}
			PermCommand::Remove { target, id } => {
				remove_command(target, id).send_with_result(con).map(|h| {
					self.ops.insert(h, (what, After::Relist(target)));
				})
			}
			PermCommand::Members { kind, group } => self.list_members(con, kind, group),
			PermCommand::CreateGroup { kind, name, copy_from } => {
				create_group_command(kind, &name, copy_from).send_with_result(con).map(|h| {
					self.ops.insert(h, (what, After::Groups(kind)));
				})
			}
			PermCommand::RenameGroup { kind, group, name } => {
				let cmd = match kind {
					GroupKind::Server => c2s::OutServerGroupRenameMessage::new(&mut iter::once(
						c2s::OutServerGroupRenamePart {
							server_group_id: ServerGroupId(group),
							name: name.as_str().into(),
						},
					)),
					GroupKind::Channel => c2s::OutChannelGroupRenameMessage::new(&mut iter::once(
						c2s::OutChannelGroupRenamePart {
							channel_group: ChannelGroupId(group),
							name: name.as_str().into(),
						},
					)),
				};
				cmd.send_with_result(con).map(|h| {
					self.ops.insert(h, (what, After::Groups(kind)));
				})
			}
			PermCommand::DeleteGroup { kind, group, force } => {
				let cmd = match kind {
					GroupKind::Server => c2s::OutServerGroupDelMessage::new(&mut iter::once(
						c2s::OutServerGroupDelPart { server_group_id: ServerGroupId(group), force },
					)),
					GroupKind::Channel => c2s::OutChannelGroupDelMessage::new(&mut iter::once(
						c2s::OutChannelGroupDelPart { channel_group: ChannelGroupId(group), force },
					)),
				};
				cmd.send_with_result(con).map(|h| {
					self.ops.insert(h, (what, After::Deleted(kind, group)));
				})
			}
			PermCommand::AddToServerGroup { group, client } => {
				let part = c2s::OutServerGroupAddClientPart {
					server_group_id: ServerGroupId(group),
					client_db_id: ClientDbId(client),
				};
				c2s::OutServerGroupAddClientMessage::new(&mut iter::once(part))
					.send_with_result(con)
					.map(|h| {
						self.ops.insert(h, (what, After::Members(GroupKind::Server, group)));
					})
			}
			PermCommand::RemoveFromServerGroup { group, client } => {
				let part = c2s::OutServerGroupDelClientPart {
					server_group_id: ServerGroupId(group),
					client_db_id: ClientDbId(client),
				};
				c2s::OutServerGroupDelClientMessage::new(&mut iter::once(part))
					.send_with_result(con)
					.map(|h| {
						self.ops.insert(h, (what, After::Members(GroupKind::Server, group)));
					})
			}
			PermCommand::SetChannelGroup { group, channel, client } => {
				let part = c2s::OutSetClientChannelGroupPart {
					channel_group: ChannelGroupId(group),
					channel_id: ChannelId(channel),
					client_db_id: ClientDbId(client),
				};
				c2s::OutSetClientChannelGroupMessage::new(&mut iter::once(part))
					.send_with_result(con)
					.map(|h| {
						self.ops.insert(h, (what, After::Members(GroupKind::Channel, group)));
					})
			}
		};
		if let Err(e) = sent {
			self.failed(ctx, what, e.to_string());
		}
	}

	#[allow(clippy::result_large_err)] // tsclientlib's error type
	fn list(
		&mut self,
		con: &mut tsclientlib::Connection,
		target: PermissionTarget,
	) -> Result<(), tsclientlib::Error> {
		let h = list_command(target).send_with_result(con)?;
		self.values.remove(&target);
		self.lists.insert(h, target);
		Ok(())
	}

	#[allow(clippy::result_large_err)] // tsclientlib's error type
	fn list_members(
		&mut self,
		con: &mut tsclientlib::Connection,
		kind: GroupKind,
		group: u64,
	) -> Result<(), tsclientlib::Error> {
		let mut cmd = match kind {
			GroupKind::Server => c2s::OutServerGroupClientListRequestMessage::new(&mut iter::once(
				c2s::OutServerGroupClientListRequestPart { server_group_id: ServerGroupId(group) },
			)),
			GroupKind::Channel => c2s::OutChannelGroupClientListRequestMessage::new(
				&mut iter::once(c2s::OutChannelGroupClientListRequestPart {
					channel_id: None,
					client_db_id: None,
					channel_group: Some(ChannelGroupId(group)),
				}),
			),
		};
		if kind == GroupKind::Server {
			cmd.write_bin_arg("-names", b"");
		}
		let h = cmd.send_with_result(con)?;
		self.members.remove(&(kind, group));
		self.member_requests.insert(h, (kind, group));
		Ok(())
	}

	/// Messages that are not book events: list parts.
	pub fn message(&mut self, msg: &InMessage) {
		// Permission list parts: (target, id, value, negated, skip).
		let mut found: Vec<(PermissionTarget, Option<u32>, i32, bool, bool)> = Vec::new();
		match msg {
			InMessage::PermList(list) => {
				if self.definitions_request.is_none() {
					return;
				}
				// The list starts with where each section ends (`group_id_end`), then names
				// the permissions in order without their ids: the first is 1.
				for part in list.iter() {
					let Some(name) = &part.permission_name else { continue };
					let id = part
						.permission_id
						.map(|p| p.0)
						.unwrap_or(self.definition_parts.len() as u32 + 1);
					self.definition_parts.push(PermissionDef {
						id,
						name: name.clone(),
						description: part.permission_description.clone().unwrap_or_default(),
					});
				}
			}
			InMessage::ServerGroupPermList(list) => found.extend(list.iter().map(|p| {
				(
					PermissionTarget::ServerGroup(p.server_group_id.0),
					p.permission_id.map(|p| p.0),
					p.permission_value,
					p.permission_negated,
					p.permission_skip,
				)
			})),
			InMessage::ChannelGroupPermList(list) => found.extend(list.iter().map(|p| {
				(
					PermissionTarget::ChannelGroup(p.channel_group.0),
					p.permission_id.map(|p| p.0),
					p.permission_value,
					p.permission_negated,
					p.permission_skip,
				)
			})),
			InMessage::ChannelPermList(list) => found.extend(list.iter().map(|p| {
				(
					PermissionTarget::Channel(p.channel_id.0),
					Some(p.permission_id.0),
					p.permission_value,
					p.permission_negated,
					p.permission_skip,
				)
			})),
			InMessage::ClientPermList(list) => found.extend(list.iter().map(|p| {
				(
					PermissionTarget::Client(p.client_db_id.0),
					p.permission_id.map(|p| p.0),
					p.permission_value,
					p.permission_negated,
					p.permission_skip,
				)
			})),
			InMessage::ChannelClientPermList(list) => found.extend(list.iter().map(|p| {
				(
					PermissionTarget::ChannelClient {
						channel: p.channel_id.0,
						client: p.client_db_id.0,
					},
					p.permission_id.map(|p| p.0),
					p.permission_value,
					p.permission_negated,
					p.permission_skip,
				)
			})),
			InMessage::ServerGroupClientList(list) => {
				for p in list.iter() {
					let key = (GroupKind::Server, p.server_group_id.0);
					if self.member_requests.values().any(|k| *k == key) {
						self.members.entry(key).or_default().push(GroupMember {
							database_id: p.client_db_id.0,
							name: p.name.clone().unwrap_or_default(),
							uid: p.uid.as_ref().map(|u| u.as_ref().to_string()).unwrap_or_default(),
							channel: 0,
						});
					}
				}
			}
			InMessage::ChannelGroupClientList(list) => {
				for p in list.iter() {
					let key = (GroupKind::Channel, p.channel_group.0);
					if self.member_requests.values().any(|k| *k == key) {
						self.members.entry(key).or_default().push(GroupMember {
							database_id: p.client_db_id.0,
							channel: p.channel_id.0,
							..Default::default()
						});
					}
				}
			}
			InMessage::ClientNameFromDbId(list) => {
				for p in list.iter() {
					for members in self.members.values_mut() {
						for m in members.iter_mut().filter(|m| m.database_id == p.client_db_id.0) {
							m.name = p.name.clone();
							m.uid = p.client_uid.as_ref().to_string();
						}
					}
				}
			}
			_ => {}
		}
		// Only lists we asked for: parts of a list asked for before a change must not mix
		// with the new one.
		for (target, id, value, negated, skip) in found {
			if let Some(id) = id
				&& self.lists.values().any(|t| *t == target)
			{
				self.values.entry(target).or_default().push(PermissionValue {
					id,
					value,
					negated,
					skip,
				});
			}
		}
	}

	/// The answer to a command. Returns false when it is not ours.
	pub fn result(
		&mut self,
		con: &mut tsclientlib::Connection,
		handle: MessageHandle,
		result: &Result<(), tsclientlib::CommandError>,
		ctx: &Inner,
		shared: &RwLock<Shared>,
	) -> bool {
		let empty = |r: &Result<(), tsclientlib::CommandError>| match r {
			Ok(()) => Ok(()),
			// An empty list is an error to TeamSpeak.
			Err(e) if e.error == TsError::DatabaseEmptyResult => Ok(()),
			Err(e) => Err(e.to_string()),
		};
		if self.definitions_request == Some(handle) {
			self.definitions_request = None;
			let parts = std::mem::take(&mut self.definition_parts);
			let list = empty(result).map(|()| {
				let list: Arc<[PermissionDef]> = parts.into();
				self.definitions = Some(list.clone());
				list
			});
			debug!(count = list.as_ref().map(|l| l.len()).unwrap_or(0), "permission list");
			ctx.publish(Notification::PermissionDefinitions { connection: self.id, list });
			return true;
		}
		if let Some(target) = self.lists.remove(&handle) {
			let values = self.values.remove(&target).unwrap_or_default();
			let values = empty(result).map(|()| values);
			ctx.publish(Notification::Permissions { connection: self.id, target, values });
			return true;
		}
		if let Some(key) = self.member_requests.remove(&handle) {
			match empty(result) {
				Err(e) => {
					self.members.remove(&key);
					ctx.publish(Notification::GroupMembers {
						connection: self.id,
						kind: key.0,
						group: key.1,
						members: Err(e),
					});
				}
				Ok(()) => self.members_listed(con, key, ctx, shared),
			}
			return true;
		}
		if let Some(key) = self.name_requests.remove(&handle) {
			if !self.name_requests.values().any(|k| *k == key) {
				self.publish_members(key, ctx);
			}
			return true;
		}
		if let Some((what, after)) = self.ops.remove(&handle) {
			if let Err(e) = result {
				self.failed(ctx, what, e.to_string());
				return true;
			}
			let sent = match after {
				After::Relist(target) => self.list(con, target),
				After::Members(kind, group) => self.list_members(con, kind, group),
				After::Groups(kind) => request_groups(con, kind),
				After::Deleted(kind, group) => {
					{
						let mut s = shared.write().unwrap();
						s.deleted_groups.insert((kind, group));
					}
					if let Ok(book) = con.get_state() {
						crate::connection::publish_state(self.id, book, shared, ctx);
					}
					Ok(())
				}
			};
			if let Err(e) = sent {
				debug!(%e, "refreshing after a change failed");
			}
			return true;
		}
		false
	}

	/// A member list is complete: fill in names, asking the server for those of users not
	/// online, then publish it.
	fn members_listed(
		&mut self,
		con: &mut tsclientlib::Connection,
		key: (GroupKind, u64),
		ctx: &Inner,
		shared: &RwLock<Shared>,
	) {
		let online: HashMap<u64, (String, String)> = shared
			.read()
			.unwrap()
			.state
			.clients
			.values()
			.map(|c| (c.database_id, (c.name.clone(), c.uid.clone())))
			.collect();
		let mut unknown = HashSet::new();
		for m in self.members.entry(key).or_default().iter_mut() {
			if !m.name.is_empty() {
				continue;
			}
			match online.get(&m.database_id) {
				Some((name, uid)) => {
					m.name = name.clone();
					m.uid = uid.clone();
				}
				None => {
					unknown.insert(m.database_id);
				}
			}
		}
		// A big channel group could mean many requests: name the first ones only.
		for db in unknown.into_iter().take(100) {
			let part = c2s::OutClientNameFromDbIdRequestPart { client_db_id: ClientDbId(db) };
			match c2s::OutClientNameFromDbIdRequestMessage::new(&mut iter::once(part))
				.send_with_result(con)
			{
				Ok(h) => {
					self.name_requests.insert(h, key);
				}
				Err(e) => debug!(%e, "asking for a name failed"),
			}
		}
		if !self.name_requests.values().any(|k| *k == key) {
			self.publish_members(key, ctx);
		}
	}

	fn publish_members(&mut self, key: (GroupKind, u64), ctx: &Inner) {
		let mut members = self.members.remove(&key).unwrap_or_default();
		members.sort_by_cached_key(|m| (m.channel, m.name.to_lowercase(), m.database_id));
		ctx.publish(Notification::GroupMembers {
			connection: self.id,
			kind: key.0,
			group: key.1,
			members: Ok(members),
		});
	}
}

/// Ask for the list of groups again; the book takes the answer.
#[allow(clippy::result_large_err)] // tsclientlib's error type
fn request_groups(
	con: &mut tsclientlib::Connection,
	kind: GroupKind,
) -> Result<(), tsclientlib::Error> {
	match kind {
		GroupKind::Server => c2s::OutServerGroupListRequestMessage::new().send(con),
		GroupKind::Channel => c2s::OutChannelGroupListRequestMessage::new().send(con),
	}
}

fn list_command(target: PermissionTarget) -> OutCommand {
	match target {
		PermissionTarget::ServerGroup(g) => {
			c2s::OutServerGroupPermListRequestMessage::new(&mut iter::once(
				c2s::OutServerGroupPermListRequestPart { server_group_id: ServerGroupId(g) },
			))
		}
		PermissionTarget::ChannelGroup(g) => {
			c2s::OutChannelGroupPermListRequestMessage::new(&mut iter::once(
				c2s::OutChannelGroupPermListRequestPart { channel_group: ChannelGroupId(g) },
			))
		}
		PermissionTarget::Channel(c) => c2s::OutChannelPermListRequestMessage::new(
			&mut iter::once(c2s::OutChannelPermListRequestPart { channel_id: ChannelId(c) }),
		),
		PermissionTarget::Client(db) => c2s::OutClientPermListRequestMessage::new(&mut iter::once(
			c2s::OutClientPermListRequestPart { client_db_id: ClientDbId(db) },
		)),
		PermissionTarget::ChannelClient { channel, client } => {
			c2s::OutChannelClientPermListRequestMessage::new(&mut iter::once(
				c2s::OutChannelClientPermListRequestPart {
					channel_id: ChannelId(channel),
					client_db_id: ClientDbId(client),
				},
			))
		}
	}
}

fn set_command(target: PermissionTarget, v: PermissionValue) -> OutCommand {
	let id = Some(Permission(v.id));
	let name: Option<Cow<'static, str>> = None;
	match target {
		PermissionTarget::ServerGroup(g) => c2s::OutServerGroupAddPermMessage::new(
			&mut iter::once(c2s::OutServerGroupAddPermPart {
				server_group_id: ServerGroupId(g),
				permission_id: id,
				permission_name_id: name,
				permission_value: v.value,
				permission_negated: v.negated,
				permission_skip: v.skip,
			}),
		),
		PermissionTarget::ChannelGroup(g) => c2s::OutChannelGroupAddPermMessage::new(
			&mut iter::once(c2s::OutChannelGroupAddPermPart {
				channel_group: ChannelGroupId(g),
				permission_id: id,
				permission_name_id: name,
				permission_value: v.value,
			}),
		),
		PermissionTarget::Channel(c) => {
			c2s::OutChannelAddPermMessage::new(&mut iter::once(c2s::OutChannelAddPermPart {
				channel_id: ChannelId(c),
				permission_id: id,
				permission_name_id: name,
				permission_value: v.value,
			}))
		}
		PermissionTarget::Client(db) => {
			c2s::OutClientAddPermMessage::new(&mut iter::once(c2s::OutClientAddPermPart {
				client_db_id: ClientDbId(db),
				permission_id: id,
				permission_name_id: name,
				permission_value: v.value,
				permission_skip: v.skip,
			}))
		}
		PermissionTarget::ChannelClient { channel, client } => {
			c2s::OutChannelClientAddPermMessage::new(&mut iter::once(
				c2s::OutChannelClientAddPermPart {
					channel_id: ChannelId(channel),
					client_db_id: ClientDbId(client),
					permission_id: id,
					permission_name_id: name,
					permission_value: v.value,
				},
			))
		}
	}
}

fn remove_command(target: PermissionTarget, id: u32) -> OutCommand {
	let permission_id = Some(Permission(id));
	let permission_name_id: Option<Cow<'static, str>> = None;
	match target {
		PermissionTarget::ServerGroup(g) => c2s::OutServerGroupDelPermMessage::new(
			&mut iter::once(c2s::OutServerGroupDelPermPart {
				server_group_id: ServerGroupId(g),
				permission_id,
				permission_name_id,
			}),
		),
		PermissionTarget::ChannelGroup(g) => c2s::OutChannelGroupDelPermMessage::new(
			&mut iter::once(c2s::OutChannelGroupDelPermPart {
				channel_group: ChannelGroupId(g),
				permission_id,
				permission_name_id,
			}),
		),
		PermissionTarget::Channel(c) => {
			c2s::OutChannelDelPermMessage::new(&mut iter::once(c2s::OutChannelDelPermPart {
				channel_id: ChannelId(c),
				permission_id,
				permission_name_id,
			}))
		}
		PermissionTarget::Client(db) => {
			c2s::OutClientDelPermMessage::new(&mut iter::once(c2s::OutClientDelPermPart {
				client_db_id: ClientDbId(db),
				permission_id,
				permission_name_id,
			}))
		}
		PermissionTarget::ChannelClient { channel, client } => {
			c2s::OutChannelClientDelPermMessage::new(&mut iter::once(
				c2s::OutChannelClientDelPermPart {
					channel_id: ChannelId(channel),
					client_db_id: ClientDbId(client),
					permission_id,
					permission_name_id,
				},
			))
		}
	}
}

fn create_group_command(kind: GroupKind, name: &str, copy_from: Option<u64>) -> OutCommand {
	match (kind, copy_from) {
		(GroupKind::Server, None) => {
			c2s::OutServerGroupAddMessage::new(&mut iter::once(c2s::OutServerGroupAddPart {
				name: name.into(),
				group_type: None,
			}))
		}
		(GroupKind::Channel, None) => {
			c2s::OutChannelGroupAddMessage::new(&mut iter::once(c2s::OutChannelGroupAddPart {
				name: name.into(),
				group_type: None,
			}))
		}
		// A target of 0 makes a new group.
		(GroupKind::Server, Some(from)) => {
			c2s::OutServerGroupCopyMessage::new(&mut iter::once(c2s::OutServerGroupCopyPart {
				source_server_group_id: ServerGroupId(from),
				target_server_group_id: ServerGroupId(0),
				name: name.into(),
				group_type: GroupType::Regular,
			}))
		}
		(GroupKind::Channel, Some(from)) => {
			c2s::OutChannelGroupCopyMessage::new(&mut iter::once(c2s::OutChannelGroupCopyPart {
				source_channel_group_id: ChannelGroupId(from),
				target_channel_group_id: ChannelGroupId(0),
				name: name.into(),
				group_type: GroupType::Regular,
			}))
		}
	}
}

/// Where a permission belongs, from its name, for headings in an editor.
pub fn permission_category(name: &str) -> &'static str {
	let body = name.get(2..).unwrap_or(name);
	if body.starts_with("serverinstance") || body.starts_with("serverquery") {
		"Server instance"
	} else if body.starts_with("virtualserver") {
		"Virtual server"
	} else if body.starts_with("ft_") {
		"File transfer"
	} else if body.starts_with("group") || body.starts_with("server_group") {
		"Groups"
	} else if body.starts_with("channel") {
		"Channels"
	} else if body.starts_with("client") {
		"Clients"
	} else {
		"Other"
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn categories() {
		assert_eq!(permission_category("b_serverinstance_help_view"), "Server instance");
		assert_eq!(permission_category("b_virtualserver_channelgroup_list"), "Virtual server");
		assert_eq!(permission_category("i_ft_file_upload_power"), "File transfer");
		assert_eq!(permission_category("i_group_modify_power"), "Groups");
		assert_eq!(permission_category("i_server_group_member_add_power"), "Groups");
		assert_eq!(permission_category("b_channel_create_permanent"), "Channels");
		assert_eq!(permission_category("i_client_kick_from_server_power"), "Clients");
		assert_eq!(permission_category("b_icon_manage"), "Other");
	}

	#[test]
	fn what_targets_allow() {
		assert!(PermissionTarget::ServerGroup(6).can_negate());
		assert!(!PermissionTarget::ChannelGroup(5).can_negate());
		assert!(PermissionTarget::Client(2).can_skip());
		assert!(!PermissionTarget::Channel(1).can_skip());
	}

	#[test]
	fn member_lists_ask_for_names() {
		let cmd = {
			let mut c = c2s::OutServerGroupClientListRequestMessage::new(&mut iter::once(
				c2s::OutServerGroupClientListRequestPart { server_group_id: ServerGroupId(6) },
			));
			c.write_bin_arg("-names", b"");
			c
		};
		let packet = cmd.into_packet();
		let text = String::from_utf8_lossy(packet.content()).to_string();
		assert_eq!(text, "servergroupclientlist sgid=6 -names");
	}
}
