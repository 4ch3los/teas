//! Deterministic fake data for the phase 0 UI prototype and for UI tests.

use slint::{Image, Rgba8Pixel, SharedPixelBuffer};
use teas_client::{ChannelInfo, ClientInfo, ServerState, parse_spacer};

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
		welcome_message: "Welcome to the [b]Teas[/b] prototype".into(),
		own_client: 1,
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
				name,
				topic: String::new(),
				has_password: false,
				is_default: id == 1,
				max_clients: None,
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
				country_code: "DE".into(),
				server_groups: vec![],
				avatar_hash: String::new(),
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
				body: body(rng, id),
				// About one message every 40 s back from now.
				sent_at: now - (before_id - id) * 40_000,
				own: sender == "Kai",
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
		body: body(rng, id),
		sent_at: now,
		own: false,
	}
}

/// Generated pictures for `teas-demo://image/N`, standing in for inline images.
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
