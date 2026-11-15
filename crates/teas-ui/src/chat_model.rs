//! A lazily rendered chat model.
//!
//! Each message is split into segments (text, code block, image), and every segment is one
//! row of the list: Slint's `ListView` measures wrapped text correctly only when it is not
//! inside a nested repeater, so rows are kept flat.
//!
//! BBCode is parsed when a message arrives (cheap). Turning segments into `StyledText`,
//! syntax highlighting and image loading happen only for rows that become visible, and
//! the results are cached.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use slint::{Color, Image, Model, ModelNotify, ModelTracker, SharedString, StyledText};

use crate::bbcode::{self, Part};
use crate::highlight::highlight;
use crate::{MessageItem, SegmentKind};

/// A message as it comes from the client or the database.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawMessage {
	pub id: i64,
	pub sender: String,
	pub body: String,
	/// Unix time in milliseconds.
	pub sent_at: i64,
	pub own: bool,
	/// A line about something that happened, without a sender (see `ChatMessage::event`).
	pub event: bool,
}

/// Turns an `[img]` URL into an image, or `None` to show it as a link instead
/// (for example while remote content is disabled in the privacy settings).
pub type ImageResolver = Box<dyn Fn(&str) -> Option<Image>>;

/// Messages closer together than this from the same sender share one header.
const GROUP_GAP_MS: i64 = 5 * 60 * 1000;
const CACHE_LIMIT: usize = 4000;

struct Entry {
	msg: RawMessage,
	parts: Vec<Part>,
}

impl Entry {
	fn new(msg: RawMessage) -> Self {
		let mut parts = bbcode::parse(&msg.body);
		if parts.is_empty() {
			parts.push(Part::Text(String::new()));
		}
		Self { msg, parts }
	}
}

#[derive(Default)]
struct Data {
	entries: Vec<Entry>,
	/// (entry index, part index) per list row.
	rows: Vec<(u32, u16)>,
}

impl Data {
	fn rebuild_rows(&mut self) {
		self.rows.clear();
		for (i, e) in self.entries.iter().enumerate() {
			self.rows.extend((0..e.parts.len()).map(|p| (i as u32, p as u16)));
		}
	}
}

pub struct ChatModel {
	data: RefCell<Data>,
	cache: RefCell<HashMap<(i64, u16), MessageItem>>,
	notify: ModelNotify,
	dark: Cell<bool>,
	resolve_image: ImageResolver,
}

impl ChatModel {
	pub fn new(resolve_image: ImageResolver) -> Rc<Self> {
		Rc::new(Self {
			data: RefCell::new(Data::default()),
			cache: RefCell::new(HashMap::new()),
			notify: ModelNotify::default(),
			dark: Cell::new(false),
			resolve_image,
		})
	}

	/// Re-render code highlighting for a light or dark theme.
	///
	/// Rows are marked changed one by one instead of resetting the model, because a reset
	/// makes the list jump back to the top.
	pub fn set_dark(&self, dark: bool) {
		if self.dark.replace(dark) != dark {
			self.cache.borrow_mut().clear();
			for row in 0..self.row_count() {
				self.notify.row_changed(row);
			}
		}
	}

	/// Number of messages (not rows).
	pub fn len(&self) -> usize {
		self.data.borrow().entries.len()
	}

	pub fn is_empty(&self) -> bool {
		self.data.borrow().entries.is_empty()
	}

	pub fn oldest_id(&self) -> Option<i64> {
		self.data.borrow().entries.first().map(|e| e.msg.id)
	}

	pub fn replace(&self, messages: Vec<RawMessage>) {
		{
			let mut d = self.data.borrow_mut();
			d.entries = messages.into_iter().map(Entry::new).collect();
			d.rebuild_rows();
		}
		self.cache.borrow_mut().clear();
		self.notify.reset();
	}

	pub fn push(&self, message: RawMessage) {
		let (first_row, count) = {
			let mut d = self.data.borrow_mut();
			let entry = Entry::new(message);
			let index = d.entries.len() as u32;
			let first_row = d.rows.len();
			let count = entry.parts.len();
			d.rows.extend((0..count).map(|p| (index, p as u16)));
			d.entries.push(entry);
			(first_row, count)
		};
		self.notify.row_added(first_row, count);
	}

	/// Insert older messages at the top.
	pub fn prepend(&self, older: Vec<RawMessage>) {
		if older.is_empty() {
			return;
		}
		let (added, old_first_id) = {
			let mut d = self.data.borrow_mut();
			let old_first_id = d.entries.first().map(|e| e.msg.id);
			let before = d.rows.len();
			let mut entries: Vec<Entry> = older.into_iter().map(Entry::new).collect();
			entries.append(&mut d.entries);
			d.entries = entries;
			d.rebuild_rows();
			(d.rows.len() - before, old_first_id)
		};
		self.notify.row_added(0, added);
		// The previous first message may lose its header now.
		if let Some(id) = old_first_id {
			self.cache.borrow_mut().remove(&(id, 0));
			self.notify.row_changed(added);
		}
	}

	fn render(&self, d: &Data, entry_index: usize, part_index: usize) -> MessageItem {
		let entry = &d.entries[entry_index];
		let m = &entry.msg;
		let show_header = part_index == 0
			&& !m.event
			&& (entry_index == 0 || {
				let prev = &d.entries[entry_index - 1].msg;
				prev.event || prev.sender != m.sender || m.sent_at - prev.sent_at > GROUP_GAP_MS
			});
		let dark = self.dark.get();
		let mut item = MessageItem {
			id: m.id as i32,
			sender: m.sender.as_str().into(),
			initial: initial(&m.sender),
			avatar_color: avatar_color(&m.sender),
			time: format_time(m.sent_at).into(),
			show_header,
			last: part_index + 1 == entry.parts.len(),
			own: m.own,
			event: m.event,
			..Default::default()
		};
		match &entry.parts[part_index] {
			Part::Text(md) => set_text(&mut item, md),
			Part::Code { language, code } => {
				item.kind = SegmentKind::Code;
				item.text = StyledText::from_markdown(&highlight(code, language, dark))
					.unwrap_or_else(|_| StyledText::from_plain_text(code));
				item.plain = code.as_str().into();
				item.language = language.as_str().into();
			}
			Part::Image { url } => match (self.resolve_image)(url) {
				Some(image) => {
					item.kind = SegmentKind::Image;
					item.image = image;
					item.plain = "image".into();
				}
				None => {
					let link = format!(
						"[{}]({})",
						bbcode::escape(url),
						url.replace('(', "%28").replace(')', "%29")
					);
					set_text(&mut item, &link);
				}
			},
		}
		item
	}
}

fn set_text(item: &mut MessageItem, md: &str) {
	item.kind = SegmentKind::Text;
	item.text = StyledText::from_markdown(md).unwrap_or_else(|_| StyledText::from_plain_text(md));
	item.plain = bbcode::plain_from_markdown(md).into();
	item.language = SharedString::new();
}

impl Model for ChatModel {
	type Data = MessageItem;

	fn row_count(&self) -> usize {
		self.data.borrow().rows.len()
	}

	fn row_data(&self, row: usize) -> Option<MessageItem> {
		let d = self.data.borrow();
		let (e, p) = *d.rows.get(row)?;
		let key = (d.entries[e as usize].msg.id, p);
		if let Some(item) = self.cache.borrow().get(&key) {
			return Some(item.clone());
		}
		let item = self.render(&d, e as usize, p as usize);
		let mut cache = self.cache.borrow_mut();
		if cache.len() >= CACHE_LIMIT {
			cache.clear();
		}
		cache.insert(key, item.clone());
		Some(item)
	}

	fn model_tracker(&self) -> &dyn ModelTracker {
		&self.notify
	}
}

/// A stable avatar colour per name. All of them keep white initials readable (at least
/// 4.5:1), in both light and dark mode.
pub fn avatar_color(name: &str) -> Color {
	const COLORS: [u32; 10] = [
		0x2563c9, 0xa3367a, 0xb4541a, 0x0f8a6a, 0x5b4bd6, 0x0e7490, 0x9a3b3b, 0x4b6b2a, 0x6d4fc2,
		0x7a5c12,
	];
	let h = name.bytes().fold(5381u32, |h, b| h.wrapping_mul(33) ^ u32::from(b));
	let rgb = COLORS[(h % COLORS.len() as u32) as usize];
	Color::from_rgb_u8((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8)
}

/// The letter shown in an avatar: the first letter or digit of the name, upper case.
pub fn initial(name: &str) -> SharedString {
	name.chars()
		.find(|c| c.is_alphanumeric())
		.map(|c| c.to_uppercase().collect::<String>())
		.unwrap_or_else(|| "?".into())
		.into()
}

/// `HH:MM` in local time, with the date for messages older than today.
pub fn format_time(ms: i64) -> String {
	use time::{OffsetDateTime, UtcOffset};
	let offset = UtcOffset::current_local_offset().unwrap_or(UtcOffset::UTC);
	let Ok(t) = OffsetDateTime::from_unix_timestamp(ms / 1000) else { return String::new() };
	let t = t.to_offset(offset);
	let now = OffsetDateTime::now_utc().to_offset(offset);
	if t.date() == now.date() {
		format!("{:02}:{:02}", t.hour(), t.minute())
	} else {
		format!(
			"{}-{:02}-{:02} {:02}:{:02}",
			t.year(),
			t.month() as u8,
			t.day(),
			t.hour(),
			t.minute()
		)
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn msg(id: i64, sender: &str, t: i64) -> RawMessage {
		RawMessage {
			id,
			sender: sender.into(),
			body: format!("m{id}"),
			sent_at: t,
			own: false,
			event: false,
		}
	}

	fn rows(m: &ChatModel) -> Vec<MessageItem> {
		(0..m.row_count()).map(|i| m.row_data(i).unwrap()).collect()
	}

	#[test]
	fn headers_group_by_sender_and_time() {
		let m = ChatModel::new(Box::new(|_| None));
		m.replace(vec![
			msg(1, "a", 0),
			msg(2, "a", 1000),
			msg(3, "b", 2000),
			msg(4, "b", 2000 + GROUP_GAP_MS + 1),
		]);
		let headers: Vec<bool> = rows(&m).iter().map(|r| r.show_header).collect();
		assert_eq!(headers, [true, false, true, true]);
	}

	#[test]
	fn events_have_no_header_and_break_groups() {
		let m = ChatModel::new(Box::new(|_| None));
		let event = |id, t| RawMessage {
			sender: String::new(),
			body: "[b][noparse]Bob [x][/noparse][/b] connected".into(),
			event: true,
			..msg(id, "", t)
		};
		m.replace(vec![msg(1, "a", 0), event(2, 1000), msg(3, "a", 2000), event(4, 3000)]);
		let r = rows(&m);
		let headers: Vec<bool> = r.iter().map(|r| r.show_header).collect();
		assert_eq!(headers, [true, false, true, false]);
		assert!(r[1].event && !r[0].event);
		assert_eq!(r[1].plain, "Bob [x] connected");
	}

	#[test]
	fn segments_become_rows() {
		let m = ChatModel::new(Box::new(|_| None));
		m.replace(vec![
			RawMessage { body: "a[code]x[/code]b".into(), ..msg(1, "a", 0) },
			msg(2, "b", 0),
		]);
		let r = rows(&m);
		let kinds: Vec<_> = r.iter().map(|r| r.kind).collect();
		assert_eq!(
			kinds,
			[SegmentKind::Text, SegmentKind::Code, SegmentKind::Text, SegmentKind::Text]
		);
		let headers: Vec<_> = r.iter().map(|r| r.show_header).collect();
		assert_eq!(headers, [true, false, false, true]);
		let last: Vec<_> = r.iter().map(|r| r.last).collect();
		assert_eq!(last, [false, false, true, true]);
	}

	#[test]
	fn prepend_keeps_order_and_updates_header() {
		let m = ChatModel::new(Box::new(|_| None));
		m.replace(vec![msg(10, "a", 10_000)]);
		assert!(m.row_data(0).unwrap().show_header);
		m.prepend(vec![msg(8, "x", 8_000), msg(9, "a", 9_000)]);
		let ids: Vec<i32> = rows(&m).iter().map(|r| r.id).collect();
		assert_eq!(ids, [8, 9, 10]);
		assert!(!m.row_data(2).unwrap().show_header, "now continues message 9");
		assert_eq!(m.oldest_id(), Some(8));
		m.push(msg(11, "a", 11_000));
		assert_eq!(m.row_count(), 4);
		assert_eq!(m.len(), 4);
	}

	#[test]
	fn images_fall_back_to_links() {
		let m = ChatModel::new(Box::new(|_| None));
		m.replace(vec![RawMessage { body: "[img]https://x/y.png[/img]".into(), ..msg(1, "a", 0) }]);
		assert_eq!(m.row_data(0).unwrap().kind, SegmentKind::Text);
	}
}
