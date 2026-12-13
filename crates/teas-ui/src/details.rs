//! The details panel: a card for the server, then what is known about the selected channel
//! or user, or an overview of the server with nothing selected. Avatars and the host banner
//! are downloaded when first shown.

use std::cell::Cell;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use slint::{
	Color, Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, StyledText, VecModel,
};
use teas_client::{
	Action, ChannelKind, ChannelLifetime, ClientConnection, ClientInfo, ServerState, TreeRow,
};

use crate::bbcode::{self, Part};
use crate::tree::TreeViewState;
use crate::{
	Backend, DetailFact, DetailMember, DetailTag, DetailTagRow, DetailsInfo, DetailsKind,
	ServerHeader, Ui, chat_model, fake,
};

/// Avatars of at most this many members are downloaded when a channel is shown.
const MEMBER_AVATARS: usize = 10;
/// Group badges per row, counted in characters (Slint has no wrapping layout).
const TAG_ROW_CHARS: usize = 32;
/// Pictures are scaled down to fit this many pixels.
const MAX_PICTURE: u32 = 1024;
/// While a user is shown, their connection statistics are asked for again this often
/// (in seconds of the one-second tick that keeps their durations counting).
const CONNECTION_REFRESH: u32 = 5;

thread_local! {
	/// Ticks once a second while a user is shown.
	static CONNECTION_TICK: slint::Timer = slint::Timer::default();
	static TICKS: Cell<u32> = const { Cell::new(0) };
}

/// Pictures for the panel, shared by all tabs.
#[derive(Default)]
pub(crate) struct Media {
	/// By avatar hash. `None` while downloading or when that failed; not asked for again.
	avatars: HashMap<String, Option<Image>>,
	/// Web images by URL, with the same rule.
	images: HashMap<String, Option<Image>>,
	/// Server icons by server uid and icon id, with the same rule.
	icons: HashMap<(String, u32), Option<Image>>,
}

/// The pictures of one server.
pub(crate) struct ServerPictures<'a> {
	media: &'a Media,
	server: &'a str,
}

impl crate::icons::Pictures for ServerPictures<'_> {
	fn avatar(&self, hash: &str) -> Option<Image> {
		self.media.avatar(hash)
	}
	fn server_icon(&self, id: u32) -> Option<Image> {
		self.media.icons.get(&(self.server.to_owned(), id)).cloned().flatten()
	}
}

/// What the panel shows. Kept to skip redundant updates: Slint models never compare equal,
/// and the state changes many times a second while people talk.
#[derive(Clone, Default, PartialEq)]
pub(crate) struct Shown {
	kind: DetailsKind,
	id: i32,
	heading: String,
	subtitle: String,
	initial: SharedString,
	color: Color,
	avatar: Option<Image>,
	talking: bool,
	away: bool,
	is_self: bool,
	input_muted: bool,
	output_muted: bool,
	recording: bool,
	topic: String,
	/// Markdown for `StyledText`.
	description: String,
	description_title: &'static str,
	/// Text and kind (0 server group, 1 channel group).
	tags: Vec<Tag>,
	facts: Vec<(&'static str, String)>,
	/// Users: how their connection is doing.
	connection: Vec<(&'static str, String)>,
	members: Vec<Member>,
	volume: f32,
	local_muted: bool,
	whispered: bool,
	is_current: bool,
	has_password: bool,
}

#[derive(Clone, PartialEq)]
struct Member {
	id: u16,
	name: String,
	avatar: Option<Image>,
	talking: bool,
	away: bool,
	muted: bool,
	is_self: bool,
}

impl Shown {
	fn to_slint(&self) -> DetailsInfo {
		DetailsInfo {
			kind: self.kind,
			id: self.id,
			heading: self.heading.as_str().into(),
			subtitle: self.subtitle.as_str().into(),
			initial: self.initial.clone(),
			avatar_color: self.color,
			avatar: self.avatar.clone().unwrap_or_default(),
			has_avatar: self.avatar.is_some(),
			talking: self.talking,
			away: self.away,
			is_self: self.is_self,
			input_muted: self.input_muted,
			output_muted: self.output_muted,
			recording: self.recording,
			topic: self.topic.as_str().into(),
			description: StyledText::from_markdown(&self.description).unwrap_or_default(),
			has_description: !self.description.is_empty(),
			description_title: self.description_title.into(),
			tag_rows: model(tag_rows(&self.tags)),
			facts: model(fact_list(&self.facts)),
			connection: model(fact_list(&self.connection)),
			members: model(
				self.members
					.iter()
					.map(|m| DetailMember {
						id: i32::from(m.id),
						name: m.name.as_str().into(),
						initial: chat_model::initial(&m.name),
						color: chat_model::avatar_color(&m.name),
						avatar: m.avatar.clone().unwrap_or_default(),
						has_avatar: m.avatar.is_some(),
						talking: m.talking,
						away: m.away,
						muted: m.muted,
						is_self: m.is_self,
					})
					.collect(),
			),
			volume: self.volume,
			local_muted: self.local_muted,
			whispered: self.whispered,
			is_current: self.is_current,
			has_password: self.has_password,
		}
	}
}

fn fact_list(facts: &[(&'static str, String)]) -> Vec<DetailFact> {
	facts
		.iter()
		.map(|(label, value)| DetailFact { label: (*label).into(), value: value.as_str().into() })
		.collect()
}

fn model<T: Clone + 'static>(items: Vec<T>) -> ModelRc<T> {
	ModelRc::new(VecModel::from(items))
}

/// A group badge: name, 0 server or 1 channel group, and its icon.
type Tag = (String, i32, Option<(Image, slint::Color)>);

/// Split badges into rows that fit the panel at its narrowest.
fn tag_rows(tags: &[Tag]) -> Vec<DetailTagRow> {
	let mut rows: Vec<Vec<DetailTag>> = Vec::new();
	let mut used = 0;
	for (text, kind, icon) in tags {
		let width = text.chars().count() + 4 + if icon.is_some() { 2 } else { 0 };
		if rows.is_empty() || used + width > TAG_ROW_CHARS {
			rows.push(Vec::new());
			used = 0;
		}
		used += width;
		if let Some(row) = rows.last_mut() {
			let (icon, has_icon) = match icon {
				Some((image, tint)) => (
					crate::TreeBadge { image: image.clone(), tint: *tint, label: text.into() },
					true,
				),
				None => (Default::default(), false),
			};
			row.push(DetailTag { text: text.as_str().into(), kind: *kind, icon, has_icon });
		}
	}
	rows.into_iter().map(|tags| DetailTagRow { tags: model(tags) }).collect()
}

/// BBCode as one Markdown text; code becomes inline code and images links.
fn markdown(bb: &str) -> String {
	bbcode::parse(bb)
		.into_iter()
		.map(|part| match part {
			Part::Text(md) => md.trim().to_string(),
			Part::Code { code, .. } => format!("`{}`", code.trim().replace('`', "'")),
			Part::Image { url } => format!("[Image]({url})"),
		})
		.filter(|s| !s.is_empty())
		.collect::<Vec<_>>()
		.join("\n\n")
}

/// "12 Mar 2021" in local time.
fn date(unix: i64) -> String {
	use time::{OffsetDateTime, UtcOffset};
	let Ok(t) = OffsetDateTime::from_unix_timestamp(unix) else { return String::new() };
	let t = t.to_offset(UtcOffset::current_local_offset().unwrap_or(UtcOffset::UTC));
	let month = t.month().to_string();
	format!("{} {} {}", t.day(), &month[..3], t.year())
}

/// "3 s", "4m 12s", "2h 14m", "3d 5h": two units at most, so it stays short.
fn duration(d: Duration) -> String {
	let s = d.as_secs();
	match s {
		0..60 => format!("{s} s"),
		60..3_600 => format!("{}m {}s", s / 60, s % 60),
		3_600..86_400 => format!("{}h {}m", s / 3_600, s % 3_600 / 60),
		_ => format!("{}d {}h", s / 86_400, s % 86_400 / 3_600),
	}
}

/// "512 B", "1.2 KiB", "3.4 MiB".
fn bytes(n: u64) -> String {
	const UNITS: [&str; 4] = ["KiB", "MiB", "GiB", "TiB"];
	if n < 1024 {
		return format!("{n} B");
	}
	let mut value = n as f64 / 1024.0;
	let mut unit = 0;
	while value >= 1024.0 && unit < UNITS.len() - 1 {
		value /= 1024.0;
		unit += 1;
	}
	format!("{value:.1} {}", UNITS[unit])
}

/// "23 ms", or "0.4 ms" on a short line.
fn millis(d: Duration) -> String {
	let ms = d.as_secs_f64() * 1000.0;
	if ms < 10.0 { format!("{ms:.1} ms") } else { format!("{ms:.0} ms") }
}

/// Hundredths of a percent as "0.4 %".
fn percent(hundredths: u32) -> String {
	format!("{:.1} %", f64::from(hundredths) / 100.0)
}

/// "in · out" when both are known, else whichever is.
fn in_out(received: Option<u64>, sent: Option<u64>, unit: &str) -> Option<String> {
	match (received, sent) {
		(Some(r), Some(s)) => Some(format!("{}{unit} in · {}{unit} out", bytes(r), bytes(s))),
		(Some(r), None) => Some(format!("{}{unit} in", bytes(r))),
		(None, Some(s)) => Some(format!("{}{unit} out", bytes(s))),
		(None, None) => None,
	}
}

/// "14:02" today, else "12 Mar 2021", in local time.
fn since(unix_ms: i64, now_ms: i64) -> String {
	use time::{OffsetDateTime, UtcOffset};
	let offset = UtcOffset::current_local_offset().unwrap_or(UtcOffset::UTC);
	let at = |ms: i64| {
		OffsetDateTime::from_unix_timestamp(ms.div_euclid(1000)).ok().map(|t| t.to_offset(offset))
	};
	match (at(unix_ms), at(now_ms)) {
		(Some(t), Some(now)) if t.date() == now.date() => {
			format!("{:02}:{:02}", t.hour(), t.minute())
		}
		_ => date(unix_ms.div_euclid(1000)),
	}
}

/// The "Connection" section of a user: what the server told, counted on to `now_ms`.
/// Numbers we may not see were never sent and are left out.
fn connection_facts(
	conn: Option<&ClientConnection>,
	details: Option<&teas_client::ClientDetails>,
	is_self: bool,
	talking: bool,
	now_ms: i64,
) -> Vec<(&'static str, String)> {
	let mut facts = Vec::new();
	if let Some(c) = conn {
		if let Some(d) = c.connected_at(now_ms) {
			let start = now_ms - d.as_millis() as i64;
			facts.push((
				"Connected for",
				format!("{} · since {}", duration(d), since(start, now_ms)),
			));
		}
		// Talking is activity the server only learns of at the next request.
		if talking {
			facts.push(("Idle for", "Talking now".into()));
		} else if let Some(d) = c.idle_at(now_ms) {
			facts.push(("Idle for", duration(d)));
		}
		if let Some(ping) = c.ping {
			let value = match c.ping_deviation {
				Some(dev) => format!("{} ± {}", millis(ping), millis(dev)),
				None => millis(ping),
			};
			facts.push(("Ping", value));
		}
		if let Some(loss) = c.packet_loss {
			facts.push(("Packet loss", percent(loss)));
		}
		if let Some(v) = in_out(c.bandwidth_received, c.bandwidth_sent, "/s") {
			facts.push(("Bandwidth", v));
		}
		if let Some(v) = in_out(c.bytes_received, c.bytes_sent, "") {
			facts.push(("Transferred", v));
		}
		if let Some(address) = &c.address {
			facts.push(("Address", address.clone()));
		}
	}
	if let Some(d) = details {
		if d.connections > 0 {
			facts.push(("Connections", d.connections.to_string()));
		}
		if d.created > 0 {
			facts.push(("First seen", date(d.created)));
		}
		if d.last_connected > 0 && !is_self {
			facts.push(("Last connected", date(d.last_connected)));
		}
	}
	facts
}

/// "3.6.2 on Windows", without the build number.
fn software(version: &str, platform: &str) -> String {
	let version = version.split(" [").next().unwrap_or(version).trim();
	match (version.is_empty(), platform.is_empty()) {
		(true, _) => platform.to_string(),
		(false, true) => version.to_string(),
		(false, false) => format!("{version} on {platform}"),
	}
}

fn online(state: &ServerState) -> usize {
	state.clients.values().filter(|c| !c.is_query).count()
}

fn of(count: usize, max: Option<u32>) -> String {
	match max {
		Some(max) if max > 0 => format!("{count} of {max}"),
		_ => count.to_string(),
	}
}

fn overview(state: &ServerState) -> Shown {
	let mut facts = Vec::new();
	let info = &state.info;
	if !info.version.is_empty() {
		facts.push(("Version", software(&info.version, &info.platform)));
	}
	if !state.clients.is_empty() {
		facts.push(("Users online", of(online(state), Some(u32::from(info.max_clients)))));
	}
	let channels =
		state.channels.values().filter(|c| matches!(c.kind, ChannelKind::Normal)).count();
	if channels > 0 {
		facts.push(("Channels", channels.to_string()));
	}
	if info.created > 0 {
		facts.push(("Created", date(info.created)));
	}
	let mut description = markdown(&state.welcome_message);
	let host = markdown(&info.host_message);
	if !host.is_empty() && host != description {
		description =
			if description.is_empty() { host } else { format!("{description}\n\n{host}") };
	}
	Shown {
		kind: DetailsKind::None,
		heading: if state.name.is_empty() { "Server".into() } else { state.name.clone() },
		description,
		description_title: "WELCOME MESSAGE",
		facts,
		..Default::default()
	}
}

fn member(state: &ServerState, view: &TreeViewState, media: &Media, c: &ClientInfo) -> Member {
	let is_self = c.id == state.own_client;
	Member {
		id: c.id,
		name: c.name.clone(),
		avatar: media.avatar(&c.avatar_hash),
		talking: if is_self { view.own_talking } else { view.talking.contains(&c.id) },
		away: c.away_message.is_some(),
		muted: c.input_muted || !c.input_hardware,
		is_self,
	}
}

fn channel(state: &ServerState, view: &TreeViewState, media: &Media, id: u64) -> Option<Shown> {
	let ch = state.channels.get(&id)?;
	if matches!(ch.kind, ChannelKind::Spacer { .. }) {
		return None;
	}
	let members: Vec<Member> = state
		.clients_in(id)
		.into_iter()
		.filter(|c| !c.is_query)
		.map(|c| member(state, view, media, c))
		.collect();
	let is_current = state.own_channel() == Some(id);
	let mut subtitle = match (members.len(), ch.max_clients) {
		(0, None) => "Empty".to_string(),
		(1, None) => "1 person inside".to_string(),
		(n, max) => format!("{} people inside", of(n, max)),
	};
	if is_current {
		subtitle.push_str(" · you are here");
	}

	let mut facts = Vec::new();
	if !ch.codec.is_empty() {
		let codec = match ch.codec_quality {
			Some(q) => format!("{} · quality {q}", ch.codec),
			None => ch.codec.clone(),
		};
		facts.push(("Codec", codec));
	}
	facts.push((
		"Lifetime",
		match ch.lifetime {
			ChannelLifetime::Permanent => "Permanent",
			ChannelLifetime::SemiPermanent => "Until the server restarts",
			ChannelLifetime::Temporary => "Until it is empty",
		}
		.into(),
	));
	if ch.needed_talk_power > 0 {
		facts.push(("Talk power needed", ch.needed_talk_power.to_string()));
	}
	if ch.has_password {
		facts.push(("Password", "Required".into()));
	}
	if ch.is_default {
		facts.push(("Default channel", "Yes".into()));
	}
	facts.push(("Channel ID", id.to_string()));

	Some(Shown {
		kind: DetailsKind::Channel,
		id: id as i32,
		heading: ch.name.clone(),
		subtitle,
		topic: ch.topic.trim().to_string(),
		description: ch.description.as_deref().map(markdown).unwrap_or_default(),
		description_title: "DESCRIPTION",
		facts,
		members,
		whispered: view.whisper.channels.contains(&id),
		is_current,
		has_password: ch.has_password,
		..Default::default()
	})
}

fn client(state: &ServerState, view: &TreeViewState, media: &Media, id: u16) -> Option<Shown> {
	let c = state.clients.get(&id)?;
	let is_self = id == state.own_client;
	let channel = state.channels.get(&c.channel).map(|ch| ch.name.as_str()).unwrap_or_default();
	let talking = if is_self { view.own_talking } else { view.talking.contains(&id) };
	let subtitle = match (&c.away_message, talking) {
		(_, true) => format!("Talking in {channel}"),
		(Some(m), _) if !m.is_empty() => format!("Away: {m}"),
		(Some(_), _) => "Away".to_string(),
		(None, false) => format!("In {channel}"),
	};

	let mut groups: Vec<_> =
		c.server_groups.iter().filter_map(|g| state.server_groups.get(g)).collect();
	groups.sort_by(|a, b| a.sort_id.cmp(&b.sort_id).then_with(|| a.name.cmp(&b.name)));
	use crate::icons::Pictures;
	let pics = media.for_server(&state.uid);
	let mut tags: Vec<Tag> =
		groups.into_iter().map(|g| (g.name.clone(), 0, pics.icon(g.icon))).collect();
	if let Some(g) = state.channel_groups.get(&c.channel_group) {
		tags.push((g.name.clone(), 1, pics.icon(g.icon)));
	}

	let mut facts = vec![("Channel", channel.to_string())];
	if !c.country_code.is_empty() {
		facts.push(("Country", c.country_code.clone()));
	}
	if let Some(d) = &c.details {
		let client = software(&d.version, &d.platform);
		if !client.is_empty() {
			facts.push(("Client", client));
		}
	}
	if c.talk_power != 0 {
		facts.push(("Talk power", c.talk_power.to_string()));
	}
	if c.database_id != 0 {
		facts.push(("Database ID", c.database_id.to_string()));
	}

	Some(Shown {
		kind: DetailsKind::Client,
		id: i32::from(id),
		heading: c.name.clone(),
		subtitle,
		initial: chat_model::initial(&c.name),
		color: chat_model::avatar_color(&c.name),
		avatar: media.avatar(&c.avatar_hash),
		talking,
		away: c.away_message.is_some(),
		is_self,
		input_muted: c.input_muted || !c.input_hardware,
		output_muted: c.output_muted,
		recording: c.is_recording,
		description: markdown(&c.description),
		description_title: "ABOUT",
		tags,
		facts,
		connection: connection_facts(
			c.connection.as_ref(),
			c.details.as_ref(),
			is_self,
			talking,
			crate::now_ms(),
		),
		volume: view.volumes.get(&id).copied().unwrap_or(100.0),
		local_muted: view.local_muted.contains(&id),
		whispered: view.whisper.clients.contains(&id),
		..Default::default()
	})
}

impl Media {
	pub(crate) fn for_server<'a>(&'a self, server: &'a str) -> ServerPictures<'a> {
		ServerPictures { media: self, server }
	}

	fn avatar(&self, hash: &str) -> Option<Image> {
		if hash.is_empty() {
			return None;
		}
		self.avatars.get(hash).cloned().flatten()
	}
}

/// Decode a PNG or JPEG picture.
pub(crate) fn decode(data: &[u8]) -> Option<Image> {
	let picture = image::load_from_memory(data)
		.map_err(|e| tracing::debug!(%e, "cannot read picture"))
		.ok()?;
	let picture = if picture.width() > MAX_PICTURE || picture.height() > MAX_PICTURE {
		picture.thumbnail(MAX_PICTURE, MAX_PICTURE)
	} else {
		picture
	};
	let rgba = picture.into_rgba8();
	let buf = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
		rgba.as_raw(),
		rgba.width(),
		rgba.height(),
	);
	Some(Image::from_rgba8(buf))
}

fn start_connection_tick() {
	TICKS.with(|t| t.set(0));
	CONNECTION_TICK.with(|t| {
		t.start(slint::TimerMode::Repeated, Duration::from_secs(1), || {
			crate::with_ui(|ui| ui.connection_tick());
		});
	});
}

impl Ui {
	/// Show the channel or user of a tree row.
	pub(crate) fn show_details(&self, index: i32) {
		let Some(row) = self.rows.borrow().get(index as usize).cloned() else { return };
		match row {
			TreeRow::Channel { id, .. } => self.select_details(DetailsKind::Channel, id as i32),
			TreeRow::Client { id, .. } => self.select_details(DetailsKind::Client, i32::from(id)),
		}
	}

	/// Show a channel or user, and ask the server for what it only tells on request.
	pub(crate) fn select_details(&self, kind: DetailsKind, id: i32) {
		self.details_selection.set((kind, id));
		let connection = self.connection();
		match kind {
			DetailsKind::Client => {
				self.dispatch(Action::RequestClientDetails { connection, client: id as u16 });
				self.dispatch(Action::RequestConnectionInfo { connection, client: id as u16 });
				start_connection_tick();
			}
			DetailsKind::Channel => {
				self.dispatch(Action::RequestChannelDescription { connection, channel: id as u64 })
			}
			DetailsKind::None => {}
		}
		self.refresh_details();
	}

	/// Once a second while a user is shown: count their durations on, and now and then ask
	/// for fresh numbers. Stops once something else is shown.
	fn connection_tick(&self) {
		let (kind, id) = self.details_selection.get();
		if kind != DetailsKind::Client {
			CONNECTION_TICK.with(|t| t.stop());
			return;
		}
		let ticks = TICKS.with(|t| {
			t.set(t.get().wrapping_add(1));
			t.get()
		});
		if ticks.is_multiple_of(CONNECTION_REFRESH) {
			let connection = self.connection();
			self.dispatch(Action::RequestConnectionInfo { connection, client: id as u16 });
		}
		self.refresh_details();
	}

	/// A user picked from a channel's member list: select them in the tree too.
	pub(crate) fn select_member(&self, id: i32) {
		let index = self
			.rows
			.borrow()
			.iter()
			.position(|r| matches!(r, TreeRow::Client { id: c, .. } if i32::from(*c) == id));
		if let Some(w) = self.window() {
			w.set_selected_tree_index(index.map_or(-1, |i| i as i32));
		}
		self.select_details(DetailsKind::Client, id);
	}

	/// Show the server overview, for a new tab or the start screen.
	pub(crate) fn clear_details(&self) {
		self.details_selection.set((DetailsKind::None, 0));
		self.refresh_details();
	}

	/// Keep the panel in step with the state (talking, away, gone, new details).
	pub(crate) fn refresh_details(&self) {
		let Some(w) = self.window() else { return };
		let (kind, id) = self.details_selection.get();
		self.want_avatars(kind, id);
		let shown = {
			let state = self.state.borrow();
			let view = self.view.borrow();
			let media = self.media.borrow();
			let shown = match kind {
				DetailsKind::None => None,
				DetailsKind::Channel => channel(&state, &view, &media, id as u64),
				DetailsKind::Client => client(&state, &view, &media, id as u16),
			};
			shown.unwrap_or_else(|| overview(&state))
		};
		if shown.kind == DetailsKind::None {
			self.details_selection.set((DetailsKind::None, 0));
		}
		let changed = self.details_shown.borrow().as_ref() != Some(&shown);
		if changed {
			w.set_details(shown.to_slint());
			*self.details_shown.borrow_mut() = Some(shown);
		}
		self.refresh_server_header();
	}

	fn refresh_server_header(&self) {
		let Some(w) = self.window() else { return };
		let (name, online, banner_url, banner_link) = {
			let state = self.state.borrow();
			let online = if state.clients.is_empty() {
				String::new()
			} else {
				format!("{} online", of(online(&state), Some(u32::from(state.info.max_clients))))
			};
			(
				state.name.clone(),
				online,
				state.info.banner_gfx_url.clone(),
				state.info.banner_url.clone(),
			)
		};
		let banner = self.web_image(&banner_url);
		let header = if name.is_empty() {
			ServerHeader::default()
		} else {
			let ratio = banner.as_ref().map_or(0.0, |b| {
				let s = b.size();
				if s.width == 0 { 0.0 } else { s.height as f32 / s.width as f32 }
			});
			ServerHeader {
				name: name.into(),
				online: online.into(),
				address: self.server_address().into(),
				has_banner: banner.is_some(),
				banner: banner.unwrap_or_default(),
				banner_ratio: ratio,
				banner_url: banner_link.into(),
			}
		};
		if w.get_server_header() != header {
			w.set_server_header(header);
		}
	}

	fn server_address(&self) -> String {
		match &*self.backend.borrow() {
			Backend::Live { client, connection: Some(id), .. } => {
				client.address(*id).unwrap_or_default()
			}
			Backend::Live { .. } => String::new(),
			Backend::Demo { .. } => "demo.teas.example".into(),
		}
	}

	/// A web image, downloaded the first time it is asked for.
	fn web_image(&self, url: &str) -> Option<Image> {
		if url.is_empty() {
			return None;
		}
		if let Some(image) = self.media.borrow().images.get(url) {
			return image.clone();
		}
		if url == fake::DEMO_BANNER {
			let image = fake::demo_banner();
			self.media.borrow_mut().images.insert(url.into(), Some(image.clone()));
			return Some(image);
		}
		self.media.borrow_mut().images.insert(url.into(), None);
		self.dispatch(Action::FetchImage { url: url.into() });
		None
	}

	/// Start downloading the avatars the panel is about to show.
	fn want_avatars(&self, kind: DetailsKind, id: i32) {
		let wanted: Vec<(u16, String)> = {
			let state = self.state.borrow();
			let with_avatar =
				|c: &ClientInfo| (!c.avatar_hash.is_empty()).then(|| (c.id, c.avatar_hash.clone()));
			match kind {
				DetailsKind::Client => {
					state.clients.get(&(id as u16)).and_then(with_avatar).into_iter().collect()
				}
				DetailsKind::Channel => state
					.clients_in(id as u64)
					.into_iter()
					.filter_map(with_avatar)
					.take(MEMBER_AVATARS)
					.collect(),
				DetailsKind::None => Vec::new(),
			}
		};
		let demo = matches!(*self.backend.borrow(), Backend::Demo { .. });
		let connection = self.connection();
		for (client, hash) in wanted {
			if self.media.borrow().avatars.contains_key(&hash) {
				continue;
			}
			let picture = if demo { fake::demo_avatar(&hash) } else { None };
			self.media.borrow_mut().avatars.insert(hash, picture);
			if !demo {
				self.dispatch(Action::FetchAvatar { connection, client });
			}
		}
	}

	pub(crate) fn on_avatar(&self, hash: String, data: Arc<[u8]>) {
		let picture = decode(&data);
		self.media.borrow_mut().avatars.insert(hash, picture);
		self.pictures_arrived();
	}

	pub(crate) fn on_icon(&self, server: String, id: u32, data: Arc<[u8]>) {
		let picture = decode(&data);
		self.media.borrow_mut().icons.insert((server, id), picture);
		self.pictures_arrived();
	}

	/// Many pictures arrive in a row while a tree fills: redraw once they stop for a moment.
	fn pictures_arrived(&self) {
		if self.redraw_pending.replace(true) {
			return;
		}
		slint::Timer::single_shot(std::time::Duration::from_millis(120), || {
			crate::with_ui(|ui| {
				ui.redraw_pending.set(false);
				ui.refresh_tree();
			});
		});
	}

	/// Ask for the avatars and icons of what the tree shows, each once.
	pub(crate) fn want_pictures(&self) {
		let (avatars, icons, server) = {
			let state = self.state.borrow();
			let rows = self.rows.borrow();
			let clients: Vec<&ClientInfo> = rows
				.iter()
				.filter_map(|r| match r {
					teas_client::TreeRow::Client { id, .. } => state.clients.get(id),
					_ => None,
				})
				.collect();
			let channels = rows.iter().filter_map(|r| match r {
				teas_client::TreeRow::Channel { id, .. } => Some(*id),
				_ => None,
			});
			let icons = crate::icons::wanted_icons(&state, clients.iter().copied(), channels);
			let avatars: Vec<(u16, String)> = clients
				.iter()
				.filter(|c| !c.avatar_hash.is_empty())
				.map(|c| (c.id, c.avatar_hash.clone()))
				.collect();
			(avatars, icons, state.uid.clone())
		};
		let demo = matches!(*self.backend.borrow(), Backend::Demo { .. });
		let connection = self.connection();
		let mut media = self.media.borrow_mut();
		for (client, hash) in avatars {
			if media.avatars.contains_key(&hash) {
				continue;
			}
			let picture = if demo { fake::demo_avatar(&hash) } else { None };
			media.avatars.insert(hash, picture);
			if !demo {
				self.dispatch(Action::FetchAvatar { connection, client });
			}
		}
		for icon in icons {
			let key = (server.clone(), icon);
			if media.icons.contains_key(&key) {
				continue;
			}
			if demo {
				media.icons.insert(key, fake::demo_icon(icon));
				continue;
			}
			media.icons.insert(key, None);
			self.dispatch(Action::FetchIcon { connection, icon });
		}
	}

	pub(crate) fn on_image(&self, url: String, data: Arc<[u8]>) {
		let picture = decode(&data);
		self.media.borrow_mut().images.insert(url, picture);
		self.refresh_server_header();
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn badges_wrap_into_rows() {
		let tags: Vec<Tag> = ["Server Admin", "Moderator", "Normal", "Channel Admin"]
			.iter()
			.map(|t| (t.to_string(), 0, None))
			.collect();
		let rows = tag_rows(&tags);
		let sizes: Vec<usize> = rows.iter().map(|r| slint::Model::row_count(&r.tags)).collect();
		assert_eq!(sizes, vec![2, 2]);
	}

	#[test]
	fn software_drops_the_build() {
		assert_eq!(software("3.6.2 [Build: 1695203293]", "Windows"), "3.6.2 on Windows");
		assert_eq!(software("", "Linux"), "Linux");
	}

	#[test]
	fn durations_read_short() {
		let s = Duration::from_secs;
		assert_eq!(duration(s(0)), "0 s");
		assert_eq!(duration(s(3)), "3 s");
		assert_eq!(duration(s(252)), "4m 12s");
		assert_eq!(duration(s(2 * 3_600 + 14 * 60 + 59)), "2h 14m");
		assert_eq!(duration(s(3 * 86_400 + 5 * 3_600)), "3d 5h");
	}

	#[test]
	fn byte_counts_use_binary_units() {
		assert_eq!(bytes(0), "0 B");
		assert_eq!(bytes(1023), "1023 B");
		assert_eq!(bytes(1229), "1.2 KiB");
		assert_eq!(bytes(3 * 1024 * 1024 + 400 * 1024), "3.4 MiB");
		assert_eq!(in_out(Some(1229), Some(300), "/s").unwrap(), "1.2 KiB/s in · 300 B/s out");
		assert_eq!(in_out(None, Some(300), "").unwrap(), "300 B out");
		assert_eq!(in_out(None, None, ""), None);
	}

	#[test]
	fn ping_and_loss() {
		assert_eq!(millis(Duration::from_micros(23_400)), "23 ms");
		assert_eq!(millis(Duration::from_micros(420)), "0.4 ms");
		assert_eq!(percent(40), "0.4 %");
		assert_eq!(percent(0), "0.0 %");
	}

	#[test]
	fn connection_section_counts_on_and_hides_the_unknown() {
		let conn = ClientConnection {
			connected: Some(Duration::from_secs(60)),
			idle: Some(Duration::from_secs(10)),
			ping: Some(Duration::from_millis(30)),
			received_ms: 1_000_000,
			..Default::default()
		};
		let facts = connection_facts(Some(&conn), None, false, false, 1_005_000);
		let labels: Vec<_> = facts.iter().map(|(l, _)| *l).collect();
		assert_eq!(labels, ["Connected for", "Idle for", "Ping"]);
		assert!(facts[0].1.starts_with("1m 5s · since "));
		assert_eq!(facts[1].1, "15 s");
		assert_eq!(facts[2].1, "30 ms");

		let facts = connection_facts(Some(&conn), None, false, true, 1_005_000);
		assert_eq!(facts[1].1, "Talking now");
		assert!(connection_facts(None, None, false, false, 0).is_empty());
	}

	#[test]
	fn descriptions_become_markdown() {
		assert_eq!(markdown(""), "");
		assert!(markdown("[b]Hi[/b]").contains("**Hi**"));
	}
}
