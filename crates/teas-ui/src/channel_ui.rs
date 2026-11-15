//! Channel administration (create, edit, delete) and our own profile (description,
//! avatar), from the tree's context menu and the details panel.

use std::sync::Arc;

use teas_client::{Action, ChannelInfo, ChannelKind, ChannelLifetime, ChannelProperties};

use crate::{ChannelDraft, PromptInfo, Ui, UserAction};

/// Avatars are scaled down to fit this square, as servers limit their size.
// Phones have no file dialog yet, so nothing picks an avatar there.
#[cfg_attr(
	not(all(
		feature = "desktop",
		any(target_os = "macos", target_os = "windows", target_os = "linux")
	)),
	allow(dead_code)
)]
const AVATAR_SIZE: u32 = 300;
/// Images up to this size and within `AVATAR_SIZE` are uploaded as they are.
// Phones have no file dialog yet, so nothing picks an avatar there.
#[cfg_attr(
	not(all(
		feature = "desktop",
		any(target_os = "macos", target_os = "windows", target_os = "linux")
	)),
	allow(dead_code)
)]
const AVATAR_BYTES: usize = 200 * 1024;

fn lifetime_index(l: ChannelLifetime) -> i32 {
	match l {
		ChannelLifetime::Temporary => 0,
		ChannelLifetime::SemiPermanent => 1,
		ChannelLifetime::Permanent => 2,
	}
}

fn lifetime_from(index: i32) -> ChannelLifetime {
	match index {
		0 => ChannelLifetime::Temporary,
		1 => ChannelLifetime::SemiPermanent,
		_ => ChannelLifetime::Permanent,
	}
}

/// Everything the editor shows, as properties. Empty number fields mean unlimited and 0.
pub(crate) fn draft_properties(d: &ChannelDraft) -> ChannelProperties {
	let number = |s: &str| s.trim().parse::<u32>().ok();
	let password = if d.clear_password {
		Some(String::new())
	} else {
		Some(d.password.to_string()).filter(|p| !p.is_empty())
	};
	ChannelProperties {
		name: Some(d.name.trim().to_string()),
		topic: Some(d.topic.trim().to_string()),
		// Not loaded yet: leave it alone rather than clearing it.
		description: (!d.description_loading).then(|| d.description.to_string()),
		password,
		lifetime: Some(lifetime_from(d.lifetime)),
		is_default: Some(d.is_default),
		max_clients: Some(number(&d.max_clients)),
		codec_quality: Some(d.quality.clamp(0, 10) as u8),
		needed_talk_power: Some(number(&d.talk_power).unwrap_or(0) as i32),
	}
}

/// What a new channel gets: only what is set, so the server's defaults apply otherwise.
fn new_channel_properties(d: &ChannelDraft) -> ChannelProperties {
	let mut p = draft_properties(d);
	p.topic = p.topic.filter(|t| !t.is_empty());
	p.description = p.description.filter(|t| !t.is_empty());
	p.is_default = p.is_default.filter(|d| *d);
	// The server does not take it when creating; the editor hides it.
	p.needed_talk_power = None;
	p
}

impl Ui {
	/// Open the editor for a new channel inside `parent` (0 for the top level).
	pub(crate) fn new_channel(&self, parent: u64) {
		let Some(w) = self.window() else { return };
		let place = match self.state.borrow().channels.get(&parent) {
			Some(p) => format!("Inside {}", p.name),
			None => String::new(),
		};
		self.channel_editing.set(0);
		w.set_channel_draft(ChannelDraft {
			parent: parent as i32,
			place: place.into(),
			quality: 6,
			..Default::default()
		});
		w.set_editing_channel(true);
	}

	pub(crate) fn edit_channel(&self, channel: u64) {
		let Some(w) = self.window() else { return };
		let Some(c) = self.state.borrow().channels.get(&channel).cloned() else { return };
		if c.description.is_none() {
			self.dispatch(Action::RequestChannelDescription {
				connection: self.connection(),
				channel,
			});
		}
		self.channel_editing.set(channel);
		w.set_channel_draft(ChannelDraft {
			id: channel as i32,
			parent: c.parent as i32,
			name: c.name.as_str().into(),
			topic: c.topic.as_str().into(),
			description: c.description.clone().unwrap_or_default().into(),
			description_loading: c.description.is_none() && self.is_live(),
			has_password: c.has_password,
			lifetime: lifetime_index(c.lifetime),
			is_default: c.is_default,
			was_default: c.is_default,
			max_clients: c.max_clients.map(|m| m.to_string()).unwrap_or_default().into(),
			talk_power: if c.needed_talk_power > 0 {
				c.needed_talk_power.to_string().into()
			} else {
				Default::default()
			},
			quality: c.codec_quality.map_or(6, i32::from),
			..Default::default()
		});
		w.set_editing_channel(true);
	}

	/// After a state update: hand the editor a description that just arrived.
	pub(crate) fn refresh_channel_editor(&self) {
		let channel = self.channel_editing.get();
		let Some(w) = self.window().filter(|w| channel != 0 && w.get_editing_channel()) else {
			return;
		};
		let mut draft = w.get_channel_draft();
		if !draft.description_loading || draft.id as u64 != channel {
			return;
		}
		let description =
			self.state.borrow().channels.get(&channel).and_then(|c| c.description.clone());
		if let Some(description) = description {
			draft.description = description.into();
			draft.description_loading = false;
			w.set_channel_draft(draft);
		}
	}

	pub(crate) fn save_channel(&self, draft: ChannelDraft) {
		if let Some(w) = self.window() {
			w.set_editing_channel(false);
		}
		self.channel_editing.set(0);
		let connection = self.connection();
		if draft.id == 0 {
			let parent = draft.parent as u64;
			let after = self.state.borrow().children(parent).last().map(|c| c.id);
			let properties = new_channel_properties(&draft);
			if self.is_live() {
				self.dispatch(Action::CreateChannel { connection, parent, after, properties });
			} else {
				self.create_local(parent, after, properties);
			}
		} else {
			let channel = draft.id as u64;
			let Some(current) = self.state.borrow().channels.get(&channel).cloned() else {
				return;
			};
			let properties = draft_properties(&draft).changes_from(&current);
			if properties.is_empty() {
				return;
			}
			if self.is_live() {
				self.dispatch(Action::EditChannel { connection, channel, properties });
			} else {
				self.edit_local(channel, &properties);
			}
		}
	}

	/// Ask before deleting; users inside and sub-channels are named.
	pub(crate) fn confirm_delete_channel(&self, channel: u64) {
		let Some(w) = self.window() else { return };
		let (name, users, subs) = {
			let state = self.state.borrow();
			let Some(c) = state.channels.get(&channel) else { return };
			let name = match &c.kind {
				ChannelKind::Spacer { .. } => "this spacer".to_string(),
				ChannelKind::Normal => c.name.clone(),
			};
			let family = descendants(&state, channel);
			let users = state.clients.values().filter(|c| family.contains(&c.channel)).count();
			(name, users, family.len() - 1)
		};
		let mut parts = Vec::new();
		if users > 0 {
			parts.push(format!(
				"{users} {} in it {} moved to the default channel.",
				if users == 1 { "user" } else { "users" },
				if users == 1 { "is" } else { "are" },
			));
		}
		if subs > 0 {
			parts.push(format!(
				"Its {subs} {} deleted too.",
				if subs == 1 { "sub-channel is" } else { "sub-channels are" },
			));
		}
		parts.push("This cannot be undone.".into());
		w.set_prompt(PromptInfo {
			action: UserAction::DeleteChannel,
			id: channel as i32,
			title: format!("Delete {name}?").into(),
			message: parts.join(" ").into(),
			no_field: true,
			confirm: "Delete".into(),
			danger: true,
			..Default::default()
		});
		w.set_prompting(true);
	}

	pub(crate) fn delete_channel(&self, channel: u64) {
		if let Some(w) = self.window() {
			w.set_editing_channel(false);
		}
		self.channel_editing.set(0);
		let force = {
			let state = self.state.borrow();
			descendants(&state, channel).len() > 1
				|| state.clients.values().any(|c| c.channel == channel)
		};
		if self.is_live() {
			self.dispatch(Action::DeleteChannel { connection: self.connection(), channel, force });
		} else {
			self.delete_local(channel);
		}
	}

	/// `client` is `None` (or our own id) for our own description.
	pub(crate) fn open_description_prompt(&self, client: Option<u16>) {
		let Some(w) = self.window() else { return };
		let (current, other) = {
			let state = self.state.borrow();
			let client = client.filter(|c| *c != state.own_client);
			let id = client.unwrap_or(state.own_client);
			let Some(c) = state.clients.get(&id) else { return };
			(c.description.clone(), client.map(|id| (id, c.name.clone())))
		};
		let (action, id, title, message) = match &other {
			Some((id, name)) => (
				UserAction::EditClientDescription,
				i32::from(*id),
				format!("Description of {name}"),
				"Everyone sees it in their details on this server. Changing someone else's needs the permission.",
			),
			None => (
				UserAction::EditDescription,
				0,
				"Your description".to_string(),
				"Others see it in the details of you on this server.",
			),
		};
		w.set_prompt(PromptInfo {
			action,
			id,
			title: title.into(),
			message: message.into(),
			field_label: "Description".into(),
			placeholder: "Say something about yourself".into(),
			text: current.into(),
			confirm: "Save".into(),
			..Default::default()
		});
		w.set_prompting(true);
	}

	/// `client` is `None` for our own description.
	pub(crate) fn set_description(&self, client: Option<u16>, text: &str) {
		let description = text.trim().to_string();
		if self.is_live() {
			let connection = self.connection();
			self.dispatch(Action::SetDescription { connection, client, description });
		} else {
			let own = self.state.borrow().own_client;
			let id = client.unwrap_or(own);
			{
				let mut state = self.state.borrow_mut();
				if let Some(c) = Arc::make_mut(&mut state).clients.get_mut(&id) {
					c.description = description;
				}
			}
			self.refresh_tree();
		}
	}

	pub(crate) fn remove_avatar(&self) {
		if self.is_live() {
			self.dispatch(Action::SetAvatar { connection: self.connection(), image: None });
		} else {
			self.change_own(|c| c.avatar_hash.clear());
		}
	}

	#[cfg(all(
		feature = "desktop",
		any(target_os = "macos", target_os = "windows", target_os = "linux")
	))]
	pub(crate) fn choose_avatar(&self) {
		let Some(path) = rfd::FileDialog::new()
			.set_title("Choose an avatar")
			.add_filter("Image", &["png", "jpg", "jpeg"])
			.pick_file()
		else {
			return;
		};
		let connection = self.connection();
		// Decoding and scaling a photo takes a moment; keep the window responsive.
		std::thread::spawn(move || {
			let result = std::fs::read(&path)
				.map_err(|e| format!("cannot read {}: {e}", path.display()))
				.and_then(|data| prepare_avatar(&data));
			let _ = slint::invoke_from_event_loop(move || {
				crate::with_ui(|ui| match result {
					Ok(image) => {
						ui.dispatch(Action::SetAvatar { connection, image: Some(image.into()) })
					}
					Err(e) => ui.push_local(
						"Teas",
						format!(
							"[color=#d63939]{}[/color]",
							crate::bbcode::escape(&format!("Cannot use that avatar: {e}"))
						),
					),
				});
			});
		});
	}

	#[cfg(not(all(
		feature = "desktop",
		any(target_os = "macos", target_os = "windows", target_os = "linux")
	)))]
	pub(crate) fn choose_avatar(&self) {}

	/// Demo mode: change our own client.
	fn change_own(&self, f: impl FnOnce(&mut teas_client::ClientInfo)) {
		{
			let mut state = self.state.borrow_mut();
			let s = Arc::make_mut(&mut state);
			let own = s.own_client;
			if let Some(c) = s.clients.get_mut(&own) {
				f(c);
			}
		}
		self.refresh_tree();
	}

	fn create_local(&self, parent: u64, after: Option<u64>, p: ChannelProperties) {
		{
			let mut state = self.state.borrow_mut();
			let s = Arc::make_mut(&mut state);
			let id = s.channels.keys().max().copied().unwrap_or(0) + 1;
			let mut c = ChannelInfo {
				id,
				parent,
				order: after.unwrap_or(0),
				description: Some(String::new()),
				codec: "Opus Voice".into(),
				..Default::default()
			};
			apply(&mut c, &p);
			s.channels.insert(id, c);
		}
		self.refresh_tree();
	}

	fn edit_local(&self, channel: u64, p: &ChannelProperties) {
		{
			let mut state = self.state.borrow_mut();
			let s = Arc::make_mut(&mut state);
			if p.is_default == Some(true) {
				for c in s.channels.values_mut() {
					c.is_default = false;
				}
			}
			if let Some(c) = s.channels.get_mut(&channel) {
				apply(c, p);
			}
		}
		self.refresh_tree();
	}

	fn delete_local(&self, channel: u64) {
		{
			let mut state = self.state.borrow_mut();
			let s = Arc::make_mut(&mut state);
			let gone = descendants(s, channel);
			let default = s.channels.values().find(|c| c.is_default).map(|c| c.id);
			// The channel sorted after it now follows the one before it.
			let order = s.channels.get(&channel).map_or(0, |c| c.order);
			for c in s.channels.values_mut() {
				if c.order == channel {
					c.order = order;
				}
			}
			s.channels.retain(|id, _| !gone.contains(id));
			for c in s.clients.values_mut() {
				if gone.contains(&c.channel)
					&& let Some(default) = default
				{
					c.channel = default;
				}
			}
		}
		self.refresh_tree();
	}
}

/// A channel and everything below it.
fn descendants(state: &teas_client::ServerState, channel: u64) -> Vec<u64> {
	let mut out = vec![channel];
	let mut i = 0;
	while i < out.len() {
		let parent = out[i];
		out.extend(state.channels.values().filter(|c| c.parent == parent).map(|c| c.id));
		i += 1;
	}
	out
}

/// Demo mode: what the server would do with an edit.
fn apply(c: &mut ChannelInfo, p: &ChannelProperties) {
	if let Some(name) = &p.name {
		c.name = name.clone();
		c.kind = if c.parent == 0 { teas_client::parse_spacer(name) } else { ChannelKind::Normal };
	}
	if let Some(topic) = &p.topic {
		c.topic = topic.clone();
	}
	if let Some(d) = &p.description {
		c.description = Some(d.clone());
	}
	if let Some(pw) = &p.password {
		c.has_password = !pw.is_empty();
	}
	if let Some(l) = p.lifetime {
		c.lifetime = l;
	}
	if let Some(d) = p.is_default {
		c.is_default = d;
	}
	if let Some(m) = p.max_clients {
		c.max_clients = m;
	}
	if let Some(q) = p.codec_quality {
		c.codec_quality = Some(q);
	}
	if let Some(t) = p.needed_talk_power {
		c.needed_talk_power = t;
	}
}

/// Make an image fit for an avatar: PNG or JPEG, scaled down to fit `AVATAR_SIZE` when it
/// is larger or too heavy. Small images go up as they are.
#[cfg_attr(
	not(all(
		feature = "desktop",
		any(target_os = "macos", target_os = "windows", target_os = "linux")
	)),
	allow(dead_code)
)]
pub(crate) fn prepare_avatar(data: &[u8]) -> Result<Vec<u8>, String> {
	let format = image::guess_format(data).map_err(|_| "Teas reads PNG and JPEG images")?;
	if !matches!(format, image::ImageFormat::Png | image::ImageFormat::Jpeg) {
		return Err("Teas reads PNG and JPEG images".into());
	}
	let img = image::load_from_memory_with_format(data, format).map_err(|e| e.to_string())?;
	if data.len() <= AVATAR_BYTES && img.width() <= AVATAR_SIZE && img.height() <= AVATAR_SIZE {
		return Ok(data.to_vec());
	}
	let img = if img.width() > AVATAR_SIZE || img.height() > AVATAR_SIZE {
		img.resize(AVATAR_SIZE, AVATAR_SIZE, image::imageops::FilterType::Lanczos3)
	} else {
		img
	};
	let mut out = std::io::Cursor::new(Vec::new());
	if img.color().has_alpha() {
		img.write_to(&mut out, image::ImageFormat::Png).map_err(|e| e.to_string())?;
	} else {
		let rgb = img.to_rgb8();
		image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 88)
			.encode_image(&rgb)
			.map_err(|e| e.to_string())?;
	}
	Ok(out.into_inner())
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn draft_to_properties() {
		let d = ChannelDraft {
			name: " Games ".into(),
			max_clients: "".into(),
			talk_power: "12".into(),
			lifetime: 1,
			quality: 14,
			..Default::default()
		};
		let p = draft_properties(&d);
		assert_eq!(p.name.as_deref(), Some("Games"));
		assert_eq!(p.max_clients, Some(None));
		assert_eq!(p.needed_talk_power, Some(12));
		assert_eq!(p.lifetime, Some(ChannelLifetime::SemiPermanent));
		assert_eq!(p.codec_quality, Some(10));
		assert_eq!(p.password, None);
		let clear = ChannelDraft { clear_password: true, password: "x".into(), ..d.clone() };
		assert_eq!(draft_properties(&clear).password.as_deref(), Some(""));
		let loading = ChannelDraft { description_loading: true, ..d.clone() };
		assert_eq!(draft_properties(&loading).description, None);

		let new = new_channel_properties(&d);
		assert_eq!((new.topic, new.description, new.is_default), (None, None, None));
		assert_eq!(new.needed_talk_power, None);
	}

	#[test]
	fn avatars_are_scaled_down() {
		let mut big = image::RgbImage::new(800, 400);
		for (x, _, p) in big.enumerate_pixels_mut() {
			*p = image::Rgb([(x % 256) as u8, 40, 90]);
		}
		let mut png = std::io::Cursor::new(Vec::new());
		image::DynamicImage::ImageRgb8(big).write_to(&mut png, image::ImageFormat::Png).unwrap();
		let out = prepare_avatar(png.get_ref()).unwrap();
		let img = image::load_from_memory(&out).unwrap();
		assert_eq!((img.width(), img.height()), (300, 150));
		assert_eq!(image::guess_format(&out).unwrap(), image::ImageFormat::Jpeg);

		let mut small = std::io::Cursor::new(Vec::new());
		image::DynamicImage::ImageRgba8(image::RgbaImage::new(64, 64))
			.write_to(&mut small, image::ImageFormat::Png)
			.unwrap();
		assert_eq!(prepare_avatar(small.get_ref()).unwrap(), small.into_inner());
		assert!(prepare_avatar(b"GIF89a....").is_err());
	}
}
