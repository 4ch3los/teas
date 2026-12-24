//! Deterministic fake data for the phase 0 UI prototype and for UI tests.

use slint::{Image, Rgba8Pixel, SharedPixelBuffer};
use teas_client::{
	ChannelInfo, ChannelLifetime, ClientConnection, ClientDetails, ClientInfo, GroupInfo,
	ServerInfo, ServerState, parse_spacer,
};

use crate::chat_model::RawMessage;

/// Small xorshift generator so the data is the same on every run.
pub struct Rng(u64);

impl Rng {
	pub fn new(seed: u64) -> Self {
		Self(seed.max(1))
	}

	pub fn next_u64(&mut self) -> u64 {
		let mut x = self.0;
		x ^= x << 13;
		x ^= x >> 7;
		x ^= x << 17;
		self.0 = x;
		x
	}

	pub fn below(&mut self, n: usize) -> usize {
		(self.next_u64() % n.max(1) as u64) as usize
	}

	pub fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
		&items[self.below(items.len())]
	}

	pub fn chance(&mut self, percent: u64) -> bool {
		self.next_u64() % 100 < percent
	}
}

const NAMES: &[&str] = &[
	"Alice", "Bob", "Carla", "Dmitri", "Eve", "Farah", "Gustav", "Hiro", "Ines", "Jamal", "Kai",
	"Lena", "Mateo", "Nora", "Olu", "Priya", "Quinn", "Rafa", "Sven", "Tamsin", "Uma", "Viktor",
	"Wen", "Xenia", "Yusuf", "Zoë",
];
const WORDS: &[&str] = &[
	"raid",
	"tonight",
	"anyone",
	"up",
	"for",
	"a",
	"round",
	"the",
	"patch",
	"notes",
	"look",
	"great",
	"lag",
	"server",
	"brb",
	"coffee",
	"my",
	"mic",
	"is",
	"crackling",
	"again",
	"gg",
	"nice",
	"shot",
	"who",
	"has",
	"the",
	"map",
	"let's",
	"go",
	"east",
	"base",
	"ready",
	"check",
];

/// A server with roughly `rows` tree rows (channels plus clients).
pub fn server(rows: usize, rng: &mut Rng) -> ServerState {
	let mut s = ServerState {
		name: "Prototype Server".into(),
		uid: "prototype".into(),
		welcome_message: "Welcome to the [b]Teas[/b] prototype. Be nice, keep the [i]Lobby[/i] \
			quiet and read the [url=https://example.com/rules]rules[/url]."
			.into(),
		info: ServerInfo {
			version: "3.13.7 [Build: 1655727713]".into(),
			platform: "Linux".into(),
			max_clients: 512,
			created: 1_577_836_800,
			banner_gfx_url: DEMO_BANNER.into(),
			banner_url: "https://example.com".into(),
			host_message: String::new(),
			icon: 0,
			default_server_group: 8,
			default_channel_group: 8,
		},
		own_client: 1,
		// Icons: the built-in drawings, and generated "server" icons (`demo_icon`).
		server_groups: [
			(6, "Server Admin", 10, 300),
			(7, "Normal", 20, 0),
			(8, "Guest", 30, 0),
			(9, "Moderator", 15, 200),
			(10, "Streamer", 25, DEMO_ICONS),
		]
		.into_iter()
		.map(|(id, name, sort_id, icon)| {
			(
				id,
				GroupInfo {
					name: name.into(),
					sort_id,
					icon,
					permanent: id != 8,
					..Default::default()
				},
			)
		})
		.collect(),
		channel_groups: [
			(5, "Channel Admin", 10, 100),
			(6, "Operator", 20, 200),
			(8, "Guest", 30, 0),
		]
		.into_iter()
		.map(|(id, name, sort_id, icon)| {
			(
				id,
				GroupInfo {
					name: name.into(),
					sort_id,
					icon,
					permanent: id != 8,
					..Default::default()
				},
			)
		})
		.collect(),
		..Default::default()
	};
	let channel_target = rows * 3 / 10;
	let mut next_id = 1u64;
	let mut last_child: std::collections::HashMap<u64, u64> = Default::default();
	let mut add = |s: &mut ServerState, parent: u64, name: String| -> u64 {
		let id = next_id;
		next_id += 1;
		let order = last_child.insert(parent, id).unwrap_or(0);
		s.channels.insert(
			id,
			ChannelInfo {
				id,
				parent,
				order,
				kind: if parent == 0 {
					parse_spacer(&name)
				} else {
					teas_client::ChannelKind::Normal
				},
				topic: if id == 1 { "Say hi, then find a room".into() } else { String::new() },
				// Every seventh channel has an icon.
				icon: if id % 7 == 3 { DEMO_ICONS + 1 + (id % 3) as u32 } else { 0 },
				description: Some(if id == 1 {
					"Everyone lands here first.\n\n[b]Rules[/b]\n[list][*]No music bots\n[*]Push-to-talk after 22:00[/list]\nQuestions? Ask a [color=#2f5fe0]Moderator[/color].".into()
				} else {
					format!("The [b]{name}[/b] room.")
				}),
				name,
				has_password: false,
				is_default: id == 1,
				max_clients: (id.is_multiple_of(3)).then_some(8),
				codec: if id.is_multiple_of(4) { "Opus Music" } else { "Opus Voice" }.into(),
				codec_quality: Some(if id.is_multiple_of(4) { 10 } else { 6 }),
				needed_talk_power: if id.is_multiple_of(7) { 25 } else { 0 },
				lifetime: if id.is_multiple_of(11) {
					ChannelLifetime::SemiPermanent
				} else {
					ChannelLifetime::Permanent
				},
			},
		);
		id
	};

	let lobby = add(&mut s, 0, "Lobby".into());
	let mut parents = vec![lobby];
	let mut group = 0;
	while s.channels.len() < channel_target {
		if s.channels.len() % 25 == 1 {
			group += 1;
			add(&mut s, 0, format!("[cspacer{group}]— Section {group} —"));
			let root = add(&mut s, 0, format!("Area {group}"));
			parents = vec![root];
			continue;
		}
		let parent = *rng.pick(&parents);
		let name = format!("{} {}", rng.pick(WORDS), s.channels.len());
		let id = add(&mut s, parent, name);
		if rng.chance(15) {
			s.channels.get_mut(&id).unwrap().has_password = true;
		}
		if rng.chance(40) {
			parents.push(id);
		}
	}
	add(&mut s, 0, "[*spacer99]·".into());
	add(&mut s, 0, "AFK".into());

	let channel_ids: Vec<u64> = s
		.channels
		.values()
		.filter(|c| matches!(c.kind, teas_client::ChannelKind::Normal))
		.map(|c| c.id)
		.collect();
	let clients = rows.saturating_sub(s.channels.len());
	for i in 0..clients {
		let id = (i + 1) as u16;
		let channel = if id == 1 { lobby } else { *rng.pick(&channel_ids) };
		let name = if id == 1 {
			"You".to_string()
		} else {
			format!(
				"{}{}",
				rng.pick(NAMES),
				if rng.chance(50) { (i % 97).to_string() } else { String::new() }
			)
		};
		s.clients.insert(
			id,
			ClientInfo {
				id,
				uid: format!("fake-uid-{id}"),
				name,
				channel,
				input_muted: rng.chance(10),
				output_muted: rng.chance(4),
				input_hardware: true,
				away_message: rng.chance(8).then(|| "away".to_string()),
				talk_power: if rng.chance(5) { 50 } else { 0 },
				is_channel_commander: false,
				is_priority_speaker: false,
				is_query: false,
				country_code: ["DE", "AT", "NL", "SE", "US"][usize::from(id) % 5].into(),
				server_groups: match id % 9 {
					0 => vec![6, 7],
					3 => vec![9, 7, 10],
					_ => vec![7],
				},
				// Every other client has a picture (drawn by `demo_avatar`).
				avatar_hash: if id.is_multiple_of(2) {
					format!("demo-{id}")
				} else {
					String::new()
				},
				database_id: u64::from(id) + 40,
				channel_group: if id.is_multiple_of(6) { 5 } else { 8 },
				description: match id % 5 {
					0 => "Usually around in the evenings. Ask me about the raid schedule.".into(),
					2 => "Streaming on Fridays".into(),
					_ => String::new(),
				},
				is_recording: id.is_multiple_of(23),
				details: Some(ClientDetails {
					version: "3.6.2 [Build: 1695203293]".into(),
					platform: ["Windows", "macOS", "Linux"][usize::from(id) % 3].into(),
					created: 1_600_000_000 + i64::from(id) * 86_400 * 9,
					last_connected: 1_763_000_000 - i64::from(id) * 3_600,
					connections: 12 + u32::from(id) * 7,
				}),
				connection: Some(demo_connection(id)),
				icon: 0,
			},
		);
	}
	s
}

const CODE: &[(&str, &str)] = &[
	(
		"rust",
		"fn main() {\n    let voices = vec![\"a\", \"b\"];\n    for v in &voices {\n        println!(\"{v}\");\n    }\n}",
	),
	(
		"python",
		"def mix(frames):\n    # sum and clip\n    return [max(-1, min(1, sum(f))) for f in zip(*frames)]",
	),
	("json", "{\n  \"server\": \"localhost\",\n  \"port\": 9987,\n  \"channels\": [1, 2, 3]\n}"),
	("", "plain log line 1\nplain log line 2"),
];

/// One message body of a random kind.
fn body(rng: &mut Rng, i: i64) -> String {
	let sentence =
		|rng: &mut Rng, n: usize| (0..n).map(|_| *rng.pick(WORDS)).collect::<Vec<_>>().join(" ");
	match rng.below(12) {
		0 => format!("[b]{}[/b] and [i]{}[/i]", sentence(rng, 3), sentence(rng, 4)),
		1 => format!("check https://example.com/patch/{i} for details"),
		2 => format!("[url=https://example.org/{i}]the guide[/url] explains {}", sentence(rng, 5)),
		3 => {
			let (lang, code) = rng.pick(CODE);
			if lang.is_empty() {
				format!("logs:[code]{code}[/code]")
			} else {
				format!("try this:[code={lang}]{code}[/code]")
			}
		}
		4 => "😀 🎧 🔥 gg wp 👍".to_string(),
		5 => format!(
			"[color=#d6336c]{}[/color] [u]{}[/u] [s]old[/s]",
			sentence(rng, 2),
			sentence(rng, 2)
		),
		6 => format!("[img]teas-demo://image/{}[/img]", i % 4),
		7 => {
			let n = 40 + rng.below(40);
			sentence(rng, n)
		}
		8 => format!("{}\n{}\n{}", sentence(rng, 4), sentence(rng, 6), sentence(rng, 3)),
		9 => "[list][*]bring snacks[*]update drivers[*]be on time[/list]".to_string(),
		_ => {
			let n = 3 + rng.below(10);
			sentence(rng, n)
		}
	}
}

/// `count` messages with ids ending just below `before_id`, oldest first.
/// Plausible connection statistics, counted on from now. Every seventh user shows only
/// what servers send before a client has reported its numbers; every fourth one their
/// address, as if we had the permission to see it.
fn demo_connection(id: u16) -> ClientConnection {
	use std::time::Duration;
	let n = u64::from(id);
	let connected = Duration::from_secs(n * 1_237 % 30_000 + 40);
	let idle = Duration::from_secs(if id == 1 { 0 } else { n * 311 % 2_400 });
	let mut c = ClientConnection {
		connected: Some(connected),
		idle: Some(idle.min(connected)),
		received_ms: crate::now_ms(),
		..Default::default()
	};
	if id.is_multiple_of(7) && id != 1 {
		return c;
	}
	let secs = connected.as_secs();
	let rate_in = 600 + n * 397 % 6_000;
	let rate_out = 250 + n * 131 % 2_500;
	c.ping = Some(Duration::from_micros(8_000 + n * 7_919 % 90_000));
	c.ping_deviation = Some(Duration::from_micros(300 + n * 733 % 6_000));
	c.packet_loss = Some(if id.is_multiple_of(5) { (n * 17 % 300) as u32 } else { 0 });
	c.bandwidth_received = Some(rate_in);
	c.bandwidth_sent = Some(rate_out);
	c.bytes_received = Some(rate_in * secs / 3);
	c.bytes_sent = Some(rate_out * secs / 3);
	if id.is_multiple_of(4) {
		c.address = Some(format!("198.51.100.{}", n % 250 + 1));
	}
	c
}

pub fn messages(count: usize, before_id: i64, rng: &mut Rng) -> Vec<RawMessage> {
	let now = std::time::SystemTime::now()
		.duration_since(std::time::UNIX_EPOCH)
		.map(|d| d.as_millis() as i64)
		.unwrap_or(0);
	let first = before_id - count as i64;
	let mut sender = *rng.pick(NAMES);
	(first..before_id)
		.map(|id| {
			if rng.chance(35) {
				sender = *rng.pick(NAMES);
			}
			RawMessage {
				id,
				sender: sender.to_string(),
				sender_uid: String::new(),
				body: body(rng, id),
				// About one message every 40 s back from now.
				sent_at: now - (before_id - id) * 40_000,
				own: sender == "Kai",
				event: false,
			}
		})
		.collect()
}

pub fn next_message(id: i64, rng: &mut Rng) -> RawMessage {
	let now = std::time::SystemTime::now()
		.duration_since(std::time::UNIX_EPOCH)
		.map(|d| d.as_millis() as i64)
		.unwrap_or(0);
	RawMessage {
		id,
		sender: rng.pick(NAMES).to_string(),
		sender_uid: String::new(),
		body: body(rng, id),
		sent_at: now,
		own: false,
		event: false,
	}
}

/// Generated pictures for `teas-demo://image/N`, standing in for inline images.
/// The demo server's host banner, drawn by [`demo_banner`].
pub const DEMO_BANNER: &str = "teas-demo://banner";

/// A wide banner for the demo server.
pub fn demo_banner() -> Image {
	let (w, h) = (468u32, 120u32);
	let mut buf = SharedPixelBuffer::<Rgba8Pixel>::new(w, h);
	for (i, px) in buf.make_mut_slice().iter_mut().enumerate() {
		let x = (i as u32 % w) as f32 / w as f32;
		let y = (i as u32 / w) as f32 / h as f32;
		let wave = ((x * 9.0 + y * 2.0).sin() * 0.5 + 0.5) * (1.0 - y) * 0.35;
		*px = Rgba8Pixel {
			r: (30.0 + 40.0 * x + 90.0 * wave) as u8,
			g: (52.0 + 30.0 * (1.0 - x) + 110.0 * wave) as u8,
			b: (140.0 + 80.0 * x + 30.0 * wave) as u8,
			a: 255,
		};
	}
	Image::from_rgba8(buf)
}

/// A picture for a demo client's `avatar_hash` (`demo-<id>`).
/// Ids of the generated icons, as if the server had them.
pub const DEMO_ICONS: u32 = 4_000_000_000;

/// A 32 px icon for the demo: a coloured diamond.
pub fn demo_icon(id: u32) -> Option<Image> {
	let n = id.checked_sub(DEMO_ICONS)?;
	let size = 32u32;
	let mut buf = SharedPixelBuffer::<Rgba8Pixel>::new(size, size);
	let c = hsl((n * 97 % 360) as f32, 0.7, 0.55);
	for (i, px) in buf.make_mut_slice().iter_mut().enumerate() {
		let x = (i as u32 % size) as f32 / size as f32 - 0.5;
		let y = (i as u32 / size) as f32 / size as f32 - 0.5;
		let inside = x.abs() + y.abs() < 0.45;
		*px = Rgba8Pixel {
			r: (c[0] * 255.0) as u8,
			g: (c[1] * 255.0) as u8,
			b: (c[2] * 255.0) as u8,
			a: if inside { 255 } else { 0 },
		};
	}
	Some(Image::from_rgba8(buf))
}

pub fn demo_avatar(hash: &str) -> Option<Image> {
	let n: u32 = hash.strip_prefix("demo-")?.parse().ok()?;
	let size = 96u32;
	let mut buf = SharedPixelBuffer::<Rgba8Pixel>::new(size, size);
	let hue = (n * 47 % 360) as f32;
	let (a, b) = (hsl(hue, 0.55, 0.55), hsl((hue + 40.0) % 360.0, 0.6, 0.35));
	for (i, px) in buf.make_mut_slice().iter_mut().enumerate() {
		let x = (i as u32 % size) as f32 / size as f32 - 0.5;
		let y = (i as u32 / size) as f32 / size as f32 - 0.5;
		// A head and shoulders on a gradient.
		let head = (x * x + (y + 0.1) * (y + 0.1)).sqrt() < 0.18;
		let body = (x * x + (y - 0.55) * (y - 0.55)).sqrt() < 0.36;
		let t = y + 0.5;
		let bg =
			[a[0] * (1.0 - t) + b[0] * t, a[1] * (1.0 - t) + b[1] * t, a[2] * (1.0 - t) + b[2] * t];
		let c = if head || body { [0.96, 0.94, 0.92] } else { bg };
		*px = Rgba8Pixel {
			r: (c[0] * 255.0) as u8,
			g: (c[1] * 255.0) as u8,
			b: (c[2] * 255.0) as u8,
			a: 255,
		};
	}
	Some(Image::from_rgba8(buf))
}

fn hsl(h: f32, s: f32, l: f32) -> [f32; 3] {
	let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
	let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
	let m = l - c / 2.0;
	let (r, g, b) = match h as u32 / 60 {
		0 => (c, x, 0.0),
		1 => (x, c, 0.0),
		2 => (0.0, c, x),
		3 => (0.0, x, c),
		4 => (x, 0.0, c),
		_ => (c, 0.0, x),
	};
	[r + m, g + m, b + m]
}

pub fn demo_image(url: &str) -> Option<Image> {
	let n: u32 = url.strip_prefix("teas-demo://image/")?.parse().ok()?;
	let (w, h) = (240u32, 140u32);
	let mut buf = SharedPixelBuffer::<Rgba8Pixel>::new(w, h);
	let base = [(0x1c, 0x7e, 0xd6), (0xd6, 0x33, 0x6c), (0x2b, 0x8a, 0x3e), (0x70, 0x48, 0xe8)]
		[n as usize % 4];
	for (i, px) in buf.make_mut_slice().iter_mut().enumerate() {
		let x = (i as u32 % w) as f32 / w as f32;
		let y = (i as u32 / w) as f32 / h as f32;
		let shade = 0.55 + 0.45 * (1.0 - (x + y) / 2.0);
		let ring = (((x - 0.5).powi(2) + (y - 0.5).powi(2)).sqrt() * 18.0).sin() > 0.6;
		let f = if ring { shade * 0.75 } else { shade };
		*px = Rgba8Pixel {
			r: (base.0 as f32 * f) as u8,
			g: (base.1 as f32 * f) as u8,
			b: (base.2 as f32 * f) as u8,
			a: 255,
		};
	}
	Some(Image::from_rgba8(buf))
}

/// A channel's files in the demo.
pub fn files(path: &str) -> Vec<teas_client::FileEntry> {
	let e = |name: &str, size: u64, is_dir: bool| teas_client::FileEntry {
		name: name.into(),
		size,
		modified: 1_794_000_000 - size as i64 % 900_000,
		is_dir,
	};
	match path {
		"/" => vec![
			e("Screenshots", 0, true),
			e("Setups", 0, true),
			e("clan-rules.pdf", 184_320, false),
			e("map-pack-v3.zip", 48_211_968, false),
			e("theme.mp3", 3_407_872, false),
		],
		"/Screenshots" => {
			vec![e("raid-night.png", 1_258_291, false), e("victory.jpg", 734_003, false)]
		}
		_ => Vec::new(),
	}
}

/// What the demo's links show.
pub fn preview(url: &str) -> Option<crate::chat_model::Preview> {
	let host = url.split("://").nth(1)?.split('/').next()?.trim_start_matches("www.");
	let n = url.bytes().map(u32::from).sum::<u32>();
	Some(crate::chat_model::Preview {
		title: match n % 3 {
			0 => "Patch notes: the raid season starts Friday".into(),
			1 => "How we keep voice latency under 40 ms".into(),
			_ => "Map pack v3 — download and install guide".into(),
		},
		description: "Everything that changed, what it means for your team, and the three \
			settings worth checking before you log in tonight."
			.into(),
		site: host.to_string(),
		image: demo_image(&format!("teas-demo://image/{n}")),
		is_image: false,
	})
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn server_has_requested_size() {
		let s = server(500, &mut Rng::new(7));
		let rows = s.tree_rows(|_| false).len();
		assert!((480..=520).contains(&rows), "{rows} rows");
	}

	#[test]
	fn message_ids_are_contiguous() {
		let m = messages(100, 10_000, &mut Rng::new(1));
		assert_eq!(m.first().unwrap().id, 9_900);
		assert_eq!(m.last().unwrap().id, 9_999);
	}
}
