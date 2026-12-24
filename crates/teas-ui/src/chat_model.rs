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
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use slint::{
	Color, Image, Model, ModelNotify, ModelRc, ModelTracker, SharedString, StyledText, VecModel,
};
use teas_client::screen_share::{self, StreamLink};

use crate::bbcode::{self, Part};
use crate::highlight::highlight;
use crate::{MessageItem, MessageLink, SegmentKind};

/// A message as it comes from the client or the database.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawMessage {
	pub id: i64,
	pub sender: String,
	/// The sender's unique id; empty for our own notes and in the demo.
	pub sender_uid: String,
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

/// Asks for a link's preview (the UI passes it on to the client).
pub type PreviewRequester = Box<dyn Fn(&str)>;

/// What a link shows, decoded for the view.
#[derive(Clone, Debug, Default)]
pub struct Preview {
	pub title: String,
	pub description: String,
	pub site: String,
	pub image: Option<Image>,
	/// The link is a picture: shown inline instead of as a card.
	pub is_image: bool,
}

/// Links previewed per message, at most.
const PREVIEWS_PER_MESSAGE: usize = 2;

/// Messages closer together than this from the same sender share one header.
const GROUP_GAP_MS: i64 = 5 * 60 * 1000;
const CACHE_LIMIT: usize = 4000;

struct Entry {
	msg: RawMessage,
	parts: Vec<Part>,
	/// A shared screen the message points to: one card right after its parts.
	stream: Option<StreamLink>,
	/// Links that may get a preview row.
	links: Vec<String>,
}

impl Entry {
	fn new(msg: RawMessage) -> Self {
		let mut parts = bbcode::parse(&msg.body);
		if parts.is_empty() {
			parts.push(Part::Text(String::new()));
		}
		let (stream, links) = if msg.event {
			(None, Vec::new())
		} else {
			let mut links = bbcode::links(&msg.body, PREVIEWS_PER_MESSAGE + 1);
			// A stream gets its own card, not a preview of the Screego page.
			let stream = links.iter().find_map(|l| screen_share::parse_stream_link(l));
			if let Some(s) = &stream {
				links.retain(|l| *l != s.url);
			}
			links.truncate(PREVIEWS_PER_MESSAGE);
			(stream, links)
		};
		Self { msg, parts, stream, links }
	}

	/// Rows before the link previews: the parts and the stream card.
	fn fixed_rows(&self) -> usize {
		self.parts.len() + usize::from(self.stream.is_some())
	}
}

#[derive(Default)]
struct Data {
	entries: Vec<Entry>,
	/// (entry index, part index) per list row. Part indexes past the message's parts are
	/// its link previews, in the order of `shown_links`.
	rows: Vec<(u32, u16)>,
	/// Arrived previews; `None` when a link has nothing to show.
	previews: HashMap<String, Option<Preview>>,
	/// Link previews are allowed (privacy settings).
	enabled: bool,
}

impl Data {
	/// The links of an entry that have a preview to show.
	fn shown_links<'a>(&'a self, e: &'a Entry) -> impl Iterator<Item = &'a String> + 'a {
		e.links
			.iter()
			.filter(move |l| self.enabled && matches!(self.previews.get(*l), Some(Some(_))))
	}

	fn row_count_of(&self, e: &Entry) -> usize {
		e.fixed_rows() + self.shown_links(e).count()
	}

	fn rebuild_rows(&mut self) {
		let mut rows = Vec::with_capacity(self.rows.len());
		for (i, e) in self.entries.iter().enumerate() {
			rows.extend((0..self.row_count_of(e)).map(|p| (i as u32, p as u16)));
		}
		self.rows = rows;
	}

	fn rows_of_entry(&self, entry: &Entry, index: u32) -> std::ops::Range<usize> {
		let start = self.rows.partition_point(|(e, _)| *e < index);
		start..start + self.row_count_of(entry)
	}
}

pub struct ChatModel {
	data: RefCell<Data>,
	cache: RefCell<HashMap<(i64, u16), MessageItem>>,
	notify: ModelNotify,
	dark: Cell<bool>,
	resolve_image: ImageResolver,
	request_preview: RefCell<Option<PreviewRequester>>,
	/// Links asked for, to ask once.
	requested: RefCell<HashSet<String>>,
}

impl ChatModel {
	pub fn new(resolve_image: ImageResolver) -> Rc<Self> {
		Rc::new(Self {
			data: RefCell::new(Data::default()),
			cache: RefCell::new(HashMap::new()),
			notify: ModelNotify::default(),
			dark: Cell::new(false),
			resolve_image,
			request_preview: RefCell::new(None),
			requested: RefCell::new(HashSet::new()),
		})
	}

	/// Where to ask for previews of links that come into view.
	pub fn set_preview_requester(&self, request: PreviewRequester) {
		*self.request_preview.borrow_mut() = Some(request);
	}

	/// Turn link previews on or off (privacy settings).
	pub fn set_previews_enabled(&self, enabled: bool) {
		{
			let mut d = self.data.borrow_mut();
			if d.enabled == enabled {
				return;
			}
			d.enabled = enabled;
			d.rebuild_rows();
		}
		self.cache.borrow_mut().clear();
		self.notify.reset();
	}

	/// A preview arrived (or there is none): add its row under the messages with the link,
	/// and show it in place of `[img]` links to it.
	pub fn preview_ready(&self, url: &str, preview: Option<Preview>) {
		let mut changes: Vec<(usize, bool)> = Vec::new();
		{
			let mut d = self.data.borrow_mut();
			d.previews.insert(url.to_string(), preview);
			if !d.enabled {
				return;
			}
			d.rebuild_rows();
			let d = &*d;
			let mut cache = self.cache.borrow_mut();
			for (i, e) in d.entries.iter().enumerate() {
				let card = e.links.iter().position(|l| l == url);
				let picture =
					e.parts.iter().position(|p| matches!(p, Part::Image { url: u } if u == url));
				if card.is_none() && picture.is_none() {
					continue;
				}
				// Rows of this message shift and its last row changes: render it again.
				let rows = d.rows_of_entry(e, i as u32);
				for p in 0..rows.len() as u16 + 1 {
					cache.remove(&(e.msg.id, p));
				}
				if let Some(k) = card {
					let shown = d.shown_links(e).position(|l| *l == e.links[k]);
					if let Some(shown) = shown {
						let row = rows.start + e.fixed_rows() + shown;
						changes.extend((rows.start..row).map(|r| (r, false)));
						changes.push((row, true));
						changes.extend((row + 1..rows.end).map(|r| (r, false)));
						continue;
					}
				}
				changes.extend(rows.map(|r| (r, false)));
			}
		}
		for (row, added) in changes {
			if added {
				self.notify.row_added(row, 1);
			} else {
				self.notify.row_changed(row);
			}
		}
	}

	/// The title of a link's page, if its preview has arrived and has one.
	pub fn preview_title(&self, url: &str) -> Option<String> {
		match self.data.borrow().previews.get(url) {
			Some(Some(p)) if !p.is_image && !p.title.trim().is_empty() => Some(p.title.clone()),
			_ => None,
		}
	}

	/// Ask for previews of a message's links and pictures that are not known yet.
	fn want_previews(&self, d: &Data, e: &Entry) {
		if !d.enabled {
			return;
		}
		let Some(request) = &*self.request_preview.borrow() else { return };
		let pictures = e.parts.iter().filter_map(|p| match p {
			Part::Image { url } => Some(url),
			_ => None,
		});
		for url in e.links.iter().chain(pictures) {
			if !d.previews.contains_key(url) && self.requested.borrow_mut().insert(url.clone()) {
				request(url);
			}
		}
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

	/// The message shown with this id (see `MessageItem::id`).
	pub fn message(&self, id: i32) -> Option<RawMessage> {
		self.data.borrow().entries.iter().rev().map(|e| &e.msg).find(|m| m.id as i32 == id).cloned()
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
			let count = d.row_count_of(&entry);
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
		if part_index == 0 {
			self.want_previews(d, entry);
		}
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
			last: part_index + 1 == d.row_count_of(entry),
			own: m.own,
			event: m.event,
			..Default::default()
		};
		if part_index == entry.parts.len()
			&& let Some(stream) = &entry.stream
		{
			item.kind = SegmentKind::Stream;
			item.link = stream.url.as_str().into();
			item.title = if m.own {
				"You are sharing your screen".into()
			} else {
				format!("{} is sharing their screen", m.sender).into()
			};
			item.site = stream.host.as_str().into();
			item.plain = format!("{}, on {}", item.title, stream.host).into();
			return item;
		}
		let Some(part) = entry.parts.get(part_index) else {
			// A link preview.
			let shown: Vec<&String> = d.shown_links(entry).collect();
			let Some(url) = shown.get(part_index - entry.fixed_rows()) else { return item };
			let Some(Some(p)) = d.previews.get(*url) else { return item };
			item.link = url.as_str().into();
			match (&p.image, p.is_image) {
				(Some(image), true) => {
					item.kind = SegmentKind::Image;
					item.image = image.clone();
					item.plain = format!("picture from {}", p.site).into();
				}
				_ => {
					item.kind = SegmentKind::Preview;
					item.title = p.title.as_str().into();
					item.description = p.description.as_str().into();
					item.site = p.site.as_str().into();
					item.has_image = p.image.is_some();
					item.image = p.image.clone().unwrap_or_default();
					item.plain = format!("{}: {}", p.site, p.title).into();
				}
			}
			return item;
		};
		match part {
			Part::Text(md) => set_text(&mut item, md),
			Part::Code { language, code } => {
				item.kind = SegmentKind::Code;
				item.text = StyledText::from_markdown(&highlight(code, language, dark))
					.unwrap_or_else(|_| StyledText::from_plain_text(code));
				item.plain = code.as_str().into();
				// Laid out like the highlighted code, which has non-breaking spaces. Tabs are
				// widened there; keep them for copying and show the plain code instead.
				item.restyled = code.contains('\t');
				item.select_text = if item.restyled {
					item.plain.clone()
				} else {
					code.lines().collect::<Vec<_>>().join("\n").replace(' ', "\u{a0}").into()
				};
				item.language = language.as_str().into();
			}
			Part::Image { url } => match (self.resolve_image)(url).or_else(|| {
				let p = d.previews.get(url)?.as_ref()?;
				p.image.clone().filter(|_| d.enabled && p.is_image)
			}) {
				Some(image) => {
					item.link = url.as_str().into();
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
	let shown = bbcode::read_markdown(md);
	item.kind = SegmentKind::Text;
	// Text without markup is shown as it is: Markdown would turn "- a" into a list.
	item.text = if shown.markup { StyledText::from_markdown(md).ok() } else { None }
		.unwrap_or_else(|| StyledText::from_plain_text(&shown.text));
	item.plain = shown.text.as_str().into();
	item.select_text = item.plain.clone();
	item.restyled = shown.restyled;
	item.links = ModelRc::new(VecModel::from_iter(shown.links.into_iter().map(|(range, url)| {
		MessageLink { start: range.start as i32, end: range.end as i32, url: url.into() }
	})));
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
			sender_uid: String::new(),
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
	fn stream_links_get_a_card_and_no_preview() {
		let asked = Rc::new(RefCell::new(Vec::new()));
		let m = ChatModel::new(Box::new(|_| None));
		let log = asked.clone();
		m.set_preview_requester(Box::new(move |u| log.borrow_mut().push(u.to_string())));
		m.set_previews_enabled(true);
		let watch = "https://screen.example.org/?room=teas-0123456789abcdef";
		let body = teas_client::screen_share::announcement(watch) + " and https://a.example/x";
		m.replace(vec![RawMessage { body, ..msg(1, "Ann", 0) }]);
		let r = rows(&m);
		let kinds: Vec<_> = r.iter().map(|r| r.kind).collect();
		assert_eq!(kinds, [SegmentKind::Text, SegmentKind::Stream]);
		assert_eq!(r[1].link, watch);
		assert_eq!(r[1].title, "Ann is sharing their screen");
		assert_eq!(r[1].site, "screen.example.org");
		assert!(r[1].last && !r[0].last);
		assert_eq!(*asked.borrow(), ["https://a.example/x"], "the Screego page is not fetched");

		// A preview row goes after the card.
		m.preview_ready(
			"https://a.example/x",
			Some(Preview { title: "A".into(), ..Default::default() }),
		);
		let kinds: Vec<_> = rows(&m).iter().map(|r| r.kind).collect();
		assert_eq!(kinds, [SegmentKind::Text, SegmentKind::Stream, SegmentKind::Preview]);
	}

	#[test]
	fn images_fall_back_to_links() {
		let m = ChatModel::new(Box::new(|_| None));
		m.replace(vec![RawMessage { body: "[img]https://x/y.png[/img]".into(), ..msg(1, "a", 0) }]);
		assert_eq!(m.row_data(0).unwrap().kind, SegmentKind::Text);
	}

	#[test]
	fn previews_add_rows_when_allowed() {
		let asked = Rc::new(RefCell::new(Vec::new()));
		let m = ChatModel::new(Box::new(|_| None));
		let log = asked.clone();
		m.set_preview_requester(Box::new(move |u| log.borrow_mut().push(u.to_string())));
		let body = "see https://a.example/x and [img]https://b.example/p.png[/img]";
		m.replace(vec![RawMessage { body: body.into(), ..msg(1, "a", 0) }, msg(2, "a", 1)]);
		let _ = rows(&m);
		assert!(asked.borrow().is_empty(), "nothing is fetched while previews are off");

		m.set_previews_enabled(true);
		let before = m.row_count();
		let _ = rows(&m);
		assert_eq!(*asked.borrow(), ["https://a.example/x", "https://b.example/p.png"]);
		let _ = rows(&m);
		assert_eq!(asked.borrow().len(), 2, "each link is asked for once");

		let card =
			Preview { title: "A page".into(), site: "a.example".into(), ..Default::default() };
		m.preview_ready("https://a.example/x", Some(card));
		assert_eq!(m.row_count(), before + 1);
		let r = rows(&m);
		let i = r.iter().position(|r| r.kind == SegmentKind::Preview).unwrap();
		assert_eq!((r[i].title.as_str(), r[i].link.as_str()), ("A page", "https://a.example/x"));
		assert!(r[i].last && !r[i - 1].last, "the card ends the message");

		// A link with nothing to show adds nothing; turning previews off hides the card.
		m.preview_ready("https://b.example/p.png", None);
		assert_eq!(m.row_count(), before + 1);
		m.set_previews_enabled(false);
		assert_eq!(m.row_count(), before);

		// New messages with a known link get the card right away.
		m.set_previews_enabled(true);
		m.push(RawMessage { body: "again https://a.example/x".into(), ..msg(3, "b", 2) });
		assert_eq!(m.row_count(), before + 3);
	}
}
