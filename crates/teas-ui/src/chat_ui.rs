//! What the chat's context menus need from Rust: who wrote a message, its text, and pasting
//! pictures (see `ChatActions` in `chat.slint`).

use std::rc::Rc;

use slint::ComponentHandle;

use crate::{AppWindow, ChatActions, ChatPerson, Ui, bbcode};

impl Ui {
	pub(crate) fn connect_chat_callbacks(self: &Rc<Self>, w: &AppWindow) {
		let actions = w.global::<ChatActions>();
		let weak = Rc::downgrade(self);
		actions.on_paste_media({
			let weak = weak.clone();
			move || weak.upgrade().is_some_and(|ui| ui.paste_media())
		});
		actions.on_person({
			let weak = weak.clone();
			move |id| weak.upgrade().and_then(|ui| ui.message_sender(id)).unwrap_or_default()
		});
		actions.on_message_text({
			let weak = weak.clone();
			move |id| {
				let message = weak.upgrade().and_then(|ui| ui.chat.message(id));
				message.map(|m| bbcode::plain(&m.body)).unwrap_or_default().into()
			}
		});
		actions.on_selected_code(|text, a, b| selected_code(&text, a, b).into());
		actions.on_user_action(move |action, id| {
			if let Some(ui) = weak.upgrade() {
				ui.user_action(action, id);
			}
		});
	}

	/// Who wrote a message, and who that is on the server now. `None` for events and our
	/// own notes, which nobody wrote.
	fn message_sender(&self, id: i32) -> Option<ChatPerson> {
		let message = self.chat.message(id)?;
		if message.event || (self.is_live() && message.sender_uid.is_empty()) {
			return None;
		}
		let state = self.state.borrow();
		// Names are free to take once their owner has left, so only the unique id tells who
		// it was. The demo's messages have none.
		let client = if message.own {
			state.clients.get(&state.own_client)
		} else {
			state.clients.values().find(|c| match message.sender_uid.as_str() {
				"" => c.name == message.sender,
				uid => c.uid == uid,
			})
		};
		let view = self.view.borrow();
		Some(ChatPerson {
			name: message.sender.as_str().into(),
			uid: message.sender_uid.as_str().into(),
			client: client.map_or(0, |c| i32::from(c.id)),
			online: client.is_some(),
			own: message.own || client.is_some_and(|c| c.id == state.own_client),
			here: client.is_some_and(|c| Some(c.channel) == state.own_channel()),
			whispered: client.is_some_and(|c| view.whisper.clients.contains(&c.id)),
			local_muted: client.is_some_and(|c| view.local_muted.contains(&c.id)),
		})
	}
}

/// The part of a code block's text (see `MessageItem::select_text`) between two byte
/// offsets, with normal spaces.
fn selected_code(text: &str, a: i32, b: i32) -> String {
	let (start, end) = (a.min(b).max(0) as usize, a.max(b).max(0) as usize);
	text.get(start..end).unwrap_or_default().replace('\u{a0}', " ")
}

#[cfg(test)]
mod tests {
	use super::selected_code;

	#[test]
	fn code_is_copied_with_normal_spaces() {
		let text = "a\u{a0}b\nc";
		assert_eq!(selected_code(text, text.len() as i32, 0), "a b\nc");
		assert_eq!(selected_code(text, 1, 4), " b");
		assert_eq!(selected_code(text, 2, 99), "");
	}
}
