//! Selecting several users in the channel tree and moving them to another channel: by
//! dragging, by "Move to…" and then a click on the channel, or to our own channel.

use slint::{DataTransfer, SharedString};
use teas_client::TreeRow;

use crate::Ui;
use crate::tree::{self, MoveInProgress, SelectClick};

impl Ui {
	/// A plain click on a tree row: select only it and show it.
	pub(crate) fn tree_clicked(&self, index: i32) {
		let row = self.rows.borrow().get(index as usize).cloned();
		let was_multi = {
			let mut view = self.view.borrow_mut();
			let was_multi = view.selection.is_multi();
			match row {
				Some(TreeRow::Client { id, .. }) => {
					view.selection.click(id, SelectClick::Only, &[])
				}
				_ => view.selection.clear(),
			}
			was_multi
		};
		if was_multi {
			self.refresh_tree();
		}
		self.show_details(index);
	}

	/// A Ctrl/Cmd- or Shift-click on a user.
	pub(crate) fn tree_select_more(&self, client: u16, how: SelectClick) {
		let order: Vec<u16> = self
			.rows
			.borrow()
			.iter()
			.filter_map(|r| match *r {
				TreeRow::Client { id, .. } => Some(id),
				TreeRow::Channel { .. } => None,
			})
			.collect();
		let (single, multi) = {
			let mut view = self.view.borrow_mut();
			view.selection.click(client, how, &order);
			let s = &view.selection;
			(if s.len() == 1 { s.ids().first().copied() } else { None }, s.is_multi())
		};
		self.refresh_tree();
		// One user left is the ordinary selection; several are marked row by row instead.
		let index = single.and_then(|id| self.client_row(id));
		if let Some(w) = self.window() {
			w.set_selected_tree_index(index.map_or(-1, |i| i as i32));
		}
		if let Some(index) = index {
			self.show_details(index as i32);
		} else if !multi {
			self.clear_details();
		}
	}

	fn client_row(&self, client: u16) -> Option<usize> {
		self.rows
			.borrow()
			.iter()
			.position(|r| matches!(*r, TreeRow::Client { id, .. } if id == client))
	}

	/// Who an action on `client` moves: the selection if they are part of it, else them.
	fn move_targets(&self, client: u16) -> Vec<u16> {
		self.view.borrow().selection.targets(client)
	}

	/// A drag of `client` began.
	pub(crate) fn start_drag_move(&self, client: u16) {
		let clients = self.move_targets(client);
		{
			let mut view = self.view.borrow_mut();
			// Dragging a user outside the selection drags only them, and selects them.
			if !view.selection.contains(client) || clients.len() == 1 {
				view.selection.click(client, SelectClick::Only, &[]);
			}
			view.moving = Some(MoveInProgress { clients, dragging: true });
		}
		self.refresh_tree();
		if let Some(index) = self.client_row(client)
			&& !self.view.borrow().selection.is_multi()
		{
			if let Some(w) = self.window() {
				w.set_selected_tree_index(index as i32);
			}
			self.show_details(index as i32);
		}
	}

	/// The drag ended, dropped on a channel or not.
	pub(crate) fn end_drag_move(&self) {
		let dragging = self.view.borrow().moving.as_ref().is_some_and(|m| m.dragging);
		if dragging {
			self.view.borrow_mut().moving = None;
		}
		// Rows that changed during the drag were held back; show them now.
		self.refresh_tree();
	}

	/// "Move to…": the next channel clicked takes them.
	pub(crate) fn start_pick_move(&self, client: u16) {
		let clients = self.move_targets(client);
		self.view.borrow_mut().moving = Some(MoveInProgress { clients, dragging: false });
		self.refresh_tree();
	}

	pub(crate) fn cancel_move(&self) {
		if self.view.borrow_mut().moving.take().is_some() {
			self.refresh_tree();
		}
	}

	/// Something was dropped on a channel row.
	pub(crate) fn dropped_on_channel(&self, data: &DataTransfer, channel: u64) {
		let moving = self.view.borrow_mut().moving.take();
		let clients = match moving {
			Some(m) => m.clients,
			// Not a drag we know about: take the payload's word for who it is.
			None => {
				let Ok(text) = data.plain_text() else { return };
				let Some(client) =
					text.strip_prefix("teas-client:").and_then(|s| s.parse::<u16>().ok())
				else {
					return;
				};
				vec![client]
			}
		};
		self.move_clients(&clients, channel);
	}

	/// The channel was chosen after "Move to…".
	pub(crate) fn finish_pick_move(&self, channel: u64) {
		let Some(moving) = self.view.borrow_mut().moving.take() else { return };
		self.move_clients(&moving.clients, channel);
	}

	pub(crate) fn move_to_my_channel(&self, client: u16) {
		let Some(own) = self.state.borrow().own_channel() else { return };
		let clients = tree::fetchable(&self.state.borrow(), &self.move_targets(client));
		self.move_clients(&clients, own);
	}

	/// Move each of `clients` to `channel`. Each move is its own request, so the server
	/// allows or refuses them one by one and failures are reported per user. We ourselves
	/// join instead, which asks for the channel's password.
	fn move_clients(&self, clients: &[u16], channel: u64) {
		let (others, me) = {
			let state = self.state.borrow();
			(
				tree::plan_move(&state, clients, channel),
				clients.contains(&state.own_client) && state.own_channel() != Some(channel),
			)
		};
		for client in others {
			self.move_client(client, channel);
		}
		if me {
			self.join(channel);
		}
		// The drop or pick itself may not change any row; the move hint must go regardless.
		self.refresh_tree();
	}

	/// Keep the tree's move hint and selection count in step. Called by `refresh_tree`.
	pub(crate) fn refresh_move_hint(&self) {
		let Some(w) = self.window() else { return };
		let (label, picking, count) = {
			let mut view = self.view.borrow_mut();
			let state = self.state.borrow();
			view.selection.retain_existing(&state);
			let (label, picking) = match &view.moving {
				Some(m) => (tree::names_label(&state, &m.clients), !m.dragging),
				None => (String::new(), false),
			};
			(label, picking, view.selection.len())
		};
		w.set_tree_move_label(SharedString::from(label));
		w.set_tree_move_picking(picking);
		w.set_tree_selection_count(count as i32);
	}
}
