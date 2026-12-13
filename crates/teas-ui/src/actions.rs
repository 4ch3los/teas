//! What the tree's context menu and the details panel can do to a user or channel: poke,
//! kick, ban (through a prompt for the text), local mute and whisper.

use std::sync::Arc;
use std::time::Duration;

use slint::{ModelRc, SharedString, VecModel};
use teas_client::{Action, ConnectionId};

use crate::tree::{SelectClick, WhisperSet};
use crate::{Backend, PromptInfo, Ui, UserAction};

/// Ban durations offered, with their labels. `None` is permanent.
const BAN_DURATIONS: [(&str, Option<u64>); 5] = [
	("1 hour", Some(3600)),
	("1 day", Some(86_400)),
	("1 week", Some(7 * 86_400)),
	("30 days", Some(30 * 86_400)),
	("Permanent", None),
];

const KICK_FROM: [&str; 2] = ["From the channel", "From the server"];

impl Ui {
	pub(crate) fn user_action(&self, action: UserAction, id: i32) {
		let client = id as u16;
		let channel = id as u64;
		match action {
			UserAction::Message => self.message_client(client),
			UserAction::Poke
			| UserAction::KickChannel
			| UserAction::KickServer
			| UserAction::Ban => self.open_prompt(action, client),
			UserAction::MuteLocal => self.set_local_muted(client, true),
			UserAction::UnmuteLocal => self.set_local_muted(client, false),
			UserAction::Whisper => self.change_whisper(|w| {
				w.clients.insert(client);
			}),
			UserAction::Unwhisper => self.change_whisper(|w| {
				w.clients.remove(&client);
			}),
			UserAction::WhisperChannel => {
				// Spacers are decoration; nobody is in them.
				let normal = self
					.state
					.borrow()
					.channels
					.get(&channel)
					.is_some_and(|c| c.kind == teas_client::ChannelKind::Normal);
				if normal {
					self.change_whisper(|w| {
						w.channels.insert(channel);
					});
				}
			}
			UserAction::UnwhisperChannel => self.change_whisper(|w| {
				w.channels.remove(&channel);
			}),
			UserAction::StopWhisper => self.stop_whisper(),
			UserAction::Join => self.join(channel),
			UserAction::Toggle => {
				self.view.borrow_mut().toggle(channel);
				self.refresh_tree();
			}
			UserAction::BrowseFiles => self.browse_files(channel),
			UserAction::DeleteHistory => self.confirm_delete_history(),
			UserAction::NewFolder => self.file_prompt(UserAction::NewFolder, &Default::default()),
			UserAction::RenameFile | UserAction::DeleteFile => {}
			UserAction::CreateChannel => self.new_channel(channel),
			UserAction::EditChannel => self.edit_channel(channel),
			UserAction::DeleteChannel => self.confirm_delete_channel(channel),
			UserAction::EditDescription => self.open_description_prompt(None),
			UserAction::EditClientDescription => self.open_description_prompt(Some(client)),
			UserAction::ClientGroups => self.open_client_groups(client),
			UserAction::ClientPermissions => self.open_client_permissions(client),
			UserAction::ChannelPermissions => self.open_channel_permissions(channel),
			UserAction::ManageGroups => self.open_groups(),
			UserAction::NewGroup
			| UserAction::RenameGroup
			| UserAction::DeleteGroup
			| UserAction::AddGroupMember => self.open_group_prompt(action),
			UserAction::GroupPermissions => self.open_group_permissions(),
			UserAction::ManageBans => self.open_bans(),
			// Asked for from the ban list; see `prompt_confirmed`.
			UserAction::RemoveBan => {}
			UserAction::ChooseAvatar => self.choose_avatar(),
			UserAction::RemoveAvatar => self.remove_avatar(),
			UserAction::MoveToMyChannel => self.move_to_my_channel(client),
			UserAction::MoveTo => self.start_pick_move(client),
			UserAction::MoveDragStart => self.start_drag_move(client),
			UserAction::MoveDragEnd => self.end_drag_move(),
			UserAction::MoveHere => self.finish_pick_move(channel),
			UserAction::MoveCancel => self.cancel_move(),
			UserAction::SelectToggle => self.tree_select_more(client, SelectClick::Toggle),
			UserAction::SelectRange => self.tree_select_more(client, SelectClick::Range),
		}
	}

	/// The server on screen; the demo counts as one.
	fn shown_connection(&self) -> Option<ConnectionId> {
		if self.is_live() { self.active_tab() } else { Some(self.connection()) }
	}

	pub(crate) fn is_live(&self) -> bool {
		matches!(*self.backend.borrow(), Backend::Live { .. })
	}

	fn client_name(&self, client: u16) -> Option<String> {
		self.state.borrow().clients.get(&client).map(|c| c.name.clone())
	}

	/// Ask for the text of a poke, kick or ban.
	fn open_prompt(&self, action: UserAction, client: u16) {
		let Some(w) = self.window() else { return };
		let Some(name) = self.client_name(client) else { return };
		let strings = |v: &[&str]| -> ModelRc<SharedString> {
			ModelRc::new(VecModel::from(
				v.iter().map(|s| SharedString::from(*s)).collect::<Vec<_>>(),
			))
		};
		let base = PromptInfo { action, id: i32::from(client), ..Default::default() };
		let prompt = match action {
			UserAction::Poke => PromptInfo {
				title: format!("Poke {name}").into(),
				message: "They get a notification with your message.".into(),
				field_label: "Message".into(),
				placeholder: "Got a minute?".into(),
				confirm: "Poke".into(),
				..base
			},
			UserAction::KickChannel | UserAction::KickServer => PromptInfo {
				title: format!("Kick {name}").into(),
				message: "From the channel sends them to the default channel. From the server disconnects them; they can come back.".into(),
				field_label: "Reason (optional)".into(),
				confirm: "Kick".into(),
				danger: true,
				choice_label: "Kick".into(),
				choices: strings(&KICK_FROM),
				choice: i32::from(action == UserAction::KickServer),
				..base
			},
			_ => PromptInfo {
				title: format!("Ban {name}").into(),
				message: "They are disconnected and cannot come back until the ban ends. The ban also covers their address.".into(),
				field_label: "Reason (optional)".into(),
				confirm: "Ban".into(),
				danger: true,
				choice_label: "Duration".into(),
				choices: strings(&BAN_DURATIONS.map(|(label, _)| label)),
				..base
			},
		};
		w.set_prompt(prompt);
		w.set_prompting(true);
	}

	pub(crate) fn prompt_confirmed(&self, action: UserAction, id: i32, text: &str, choice: i32) {
		if let Some(w) = self.window() {
			w.set_prompting(false);
		}
		match action {
			UserAction::DeleteChannel => return self.delete_channel(id as u64),
			UserAction::EditDescription => return self.set_description(None, text),
			UserAction::EditClientDescription => {
				return self.set_description(Some(id as u16), text);
			}
			UserAction::NewGroup
			| UserAction::RenameGroup
			| UserAction::DeleteGroup
			| UserAction::AddGroupMember => {
				return self.group_prompt_confirmed(action, id, text, choice);
			}
			UserAction::DeleteHistory => return self.delete_history(),
			UserAction::RemoveBan => return self.remove_ban(id as u32),
			UserAction::NewFolder | UserAction::RenameFile | UserAction::DeleteFile => {
				return self.file_prompt_confirmed(action, text);
			}
			_ => {}
		}
		let client = id as u16;
		let connection = self.connection();
		let text = text.trim().to_string();
		let reason = (!text.is_empty()).then(|| text.clone());
		let name = self.client_name(client).unwrap_or_else(|| "them".into());
		match action {
			UserAction::Poke => {
				if self.is_live() {
					self.dispatch(Action::Poke { connection, client, text: text.clone() });
				}
				let note = if text.is_empty() {
					format!("You poked {name}.")
				} else {
					format!("You poked {name}: {text}")
				};
				self.push_local("Teas", crate::bbcode::escape(&note));
			}
			UserAction::KickChannel | UserAction::KickServer => {
				let from_server = choice == 1;
				if self.is_live() {
					self.dispatch(Action::Kick { connection, client, from_server, reason });
				} else if from_server {
					self.remove_local(client);
				} else {
					let default =
						self.state.borrow().channels.values().find(|c| c.is_default).map(|c| c.id);
					if let Some(default) = default {
						self.move_local(client, default);
					}
				}
			}
			UserAction::Ban => {
				let duration = BAN_DURATIONS
					.get(choice.max(0) as usize)
					.and_then(|(_, secs)| *secs)
					.map(Duration::from_secs);
				if self.is_live() {
					self.dispatch(Action::Ban { connection, client, duration, reason });
				} else {
					self.remove_local(client);
				}
			}
			_ => {}
		}
	}

	/// Demo mode: a user leaves.
	fn remove_local(&self, client: u16) {
		Arc::make_mut(&mut self.state.borrow_mut()).clients.remove(&client);
		self.refresh_tree();
	}

	fn set_local_muted(&self, client: u16, muted: bool) {
		{
			let mut view = self.view.borrow_mut();
			if muted {
				view.local_muted.insert(client);
			} else {
				view.local_muted.remove(&client);
			}
		}
		self.dispatch(Action::SetUserMuted { connection: self.connection(), client, muted });
		self.save_user_audio(client, true);
		self.refresh_tree();
	}

	/// Change whom the tab on screen whispers to. Only one server whispers at a time, and
	/// it carries our voice.
	fn change_whisper(&self, f: impl FnOnce(&mut WhisperSet)) {
		let Some(conn) = self.shown_connection() else { return };
		if let Some(other) = self.whisper_tab.get().filter(|&o| o != conn)
			&& let Some(p) = self.parked.borrow_mut().get_mut(&other)
		{
			p.view.whisper = WhisperSet::default();
		}
		let empty = {
			let mut view = self.view.borrow_mut();
			f(&mut view.whisper);
			view.whisper.is_empty()
		};
		self.whisper_tab.set((!empty).then_some(conn));
		if !empty && self.voice_connection.get() != Some(conn) {
			self.dispatch(Action::StartVoice { connection: conn });
		}
		self.apply_whisper();
		self.refresh_tree();
	}

	fn stop_whisper(&self) {
		match self.whisper_tab.get() {
			Some(id) if self.shown_connection() == Some(id) => {
				self.change_whisper(|w| *w = WhisperSet::default())
			}
			Some(id) => {
				if let Some(p) = self.parked.borrow_mut().get_mut(&id) {
					p.view.whisper = WhisperSet::default();
				}
				self.whisper_tab.set(None);
				self.apply_whisper();
			}
			None => {}
		}
	}

	/// Hand the whisper list to the voice engine and show it in the status bar.
	fn apply_whisper(&self) {
		let whisper_tab = self.whisper_tab.get();
		let (target, label) = if whisper_tab.is_some() && whisper_tab == self.shown_connection() {
			let view = self.view.borrow();
			(view.whisper.target(), view.whisper.label(&self.state.borrow()))
		} else {
			whisper_tab
				.and_then(|id| {
					let parked = self.parked.borrow();
					let p = parked.get(&id)?;
					Some((p.view.whisper.target(), p.view.whisper.label(&p.state)))
				})
				.unwrap_or_default()
		};
		self.dispatch(Action::SetWhisper(target));
		*self.whisper_label.borrow_mut() = label;
		self.show_whisper_label();
	}

	/// The status bar is parked with each tab, but whispering is global: show it on every tab.
	pub(crate) fn show_whisper_label(&self) {
		let label = self.whisper_label.borrow().clone();
		if self.window().is_some_and(|w| w.get_status().whisper != label.as_str()) {
			self.set_status(|s| s.whisper = label.into());
		}
	}

	/// After a state update on screen: forget targets that left.
	pub(crate) fn prune_whisper(&self) {
		if self.whisper_tab.get().is_none() || self.whisper_tab.get() != self.shown_connection() {
			return;
		}
		let (changed, empty) = {
			let mut view = self.view.borrow_mut();
			let changed = view.whisper.retain_existing(&self.state.borrow());
			(changed, view.whisper.is_empty())
		};
		if changed {
			if empty {
				self.whisper_tab.set(None);
			}
			self.apply_whisper();
		}
	}

	/// A tab closes: if it whispered, talk to the channel again.
	pub(crate) fn forget_whisper(&self, id: ConnectionId) {
		if self.whisper_tab.get() == Some(id) {
			self.whisper_tab.set(None);
			self.apply_whisper();
		}
	}
}
