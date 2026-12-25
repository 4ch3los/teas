//! Sound packs: what each event sounds like, or says.
//!
//! Events carry the names of TeamSpeak 3 sound packs (`OTHER_RECEIVED_POKE` …), so three
//! kinds of pack work:
//!
//! - Teas's own: `teas` (chimes made in code), `teas-speech` (spoken lines), `off`.
//! - TeamSpeak 3 packs: a folder with `settings.ini`, whose `[soundfiles]` section maps
//!   events to `play("file.wav")` or `say("text with ${clientname}")`.
//! - freedesktop.org sound themes: a folder with `index.theme` (the Sound Theme
//!   Specification), whose sounds are found by the names of the Sound Naming
//!   Specification. Teas maps its events to those names (`message-new-instant` …), and to
//!   names of its own (`teas-client-joined` …) that a theme may add.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use teas_audio::{Cue, Tone};
use teas_client::SoundEvent;

/// What an event does.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
	Play(Cue),
	/// A line with `${clientname}`, `${channelname}` and `${servername}`.
	Say(String),
}

#[derive(Clone, Debug, Default)]
pub struct Pack {
	pub name: String,
	actions: HashMap<String, Action>,
}

impl Pack {
	pub fn action(&self, event: &str) -> Option<&Action> {
		self.actions.get(event)
	}

	pub fn len(&self) -> usize {
		self.actions.len()
	}
}

/// A pack that can be chosen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackInfo {
	/// What the settings store: `teas`, `teas-speech`, `off`, or the folder.
	pub id: String,
	pub name: String,
	/// "Teas", "TeamSpeak 3", "Sound theme".
	pub kind: &'static str,
}

/// Every event Teas raises, with how its own sounds and lines go. The names are TeamSpeak's.
const EVENTS: &[(&str, Option<Tone>, &str)] = &[
	("CONNECTION_CONNECTED", Some(Tone::Up), "Connected to ${servername}"),
	("CONNECTION_DISCONNECTED", Some(Tone::Down), "Disconnected from ${servername}"),
	("CONNECTION_LOST_CONNECTION", Some(Tone::Alert), "Connection to ${servername} lost"),
	("CLIENT_CONNECTION_CONNECTED_CURRENT_CHANNEL", Some(Tone::Up), "${clientname} connected"),
	(
		"CLIENT_CONNECTION_DISCONNECTED_CURRENT_CHANNEL",
		Some(Tone::Down),
		"${clientname} disconnected",
	),
	(
		"CLIENT_CONNECTION_LOST_CONNECTION_CURRENT_CHANNEL",
		Some(Tone::Down),
		"${clientname} lost the connection",
	),
	(
		"CLIENT_SWITCHED_TO_CURRENT_CHANNEL_APPEARS",
		Some(Tone::Up),
		"${clientname} joined your channel",
	),
	(
		"CLIENT_SWITCHED_TO_CURRENT_CHANNEL_STAYS",
		Some(Tone::Up),
		"${clientname} joined your channel",
	),
	(
		"CLIENT_SWITCHED_FROM_CURRENT_CHANNEL_DISAPPEARS",
		Some(Tone::Down),
		"${clientname} left your channel",
	),
	(
		"CLIENT_SWITCHED_FROM_CURRENT_CHANNEL_STAYS",
		Some(Tone::Down),
		"${clientname} left your channel",
	),
	(
		"CLIENT_MOVED_TO_CURRENT_CHANNEL_APPEARS",
		Some(Tone::Up),
		"${clientname} was moved to your channel",
	),
	(
		"CLIENT_MOVED_TO_CURRENT_CHANNEL_STAYS",
		Some(Tone::Up),
		"${clientname} was moved to your channel",
	),
	(
		"CLIENT_MOVED_FROM_CURRENT_CHANNEL_DISAPPEARS",
		Some(Tone::Down),
		"${clientname} was moved away",
	),
	("CLIENT_MOVED_FROM_CURRENT_CHANNEL_STAYS", Some(Tone::Down), "${clientname} was moved away"),
	(
		"CLIENT_WAS_KICKED_FROM_CHANNEL_FROM_CURRENT_CHANNEL_DISAPPEARS",
		Some(Tone::Down),
		"${clientname} was kicked from your channel",
	),
	(
		"CLIENT_WAS_KICKED_FROM_CHANNEL_FROM_CURRENT_CHANNEL_STAYS",
		Some(Tone::Down),
		"${clientname} was kicked from your channel",
	),
	(
		"CLIENT_WAS_KICKED_FROM_CHANNEL_TO_CURRENT_CHANNEL_APPEARS",
		Some(Tone::Up),
		"${clientname} was kicked into your channel",
	),
	(
		"CLIENT_WAS_KICKED_FROM_CHANNEL_TO_CURRENT_CHANNEL_STAYS",
		Some(Tone::Up),
		"${clientname} was kicked into your channel",
	),
	(
		"CLIENT_WAS_KICKED_FROM_SERVER_CURRENT_CHANNEL",
		Some(Tone::Down),
		"${clientname} was kicked from the server",
	),
	("CLIENT_WAS_BANNED_CURRENT_CHANNEL", Some(Tone::Down), "${clientname} was banned"),
	("YOU_SWITCHED_CHANNEL", None, "Joined ${channelname}"),
	("YOU_WERE_MOVED_TO_DIFFERENT_CHANNEL", Some(Tone::Up), "You were moved to ${channelname}"),
	("YOU_WERE_KICKED_FROM_CHANNEL", Some(Tone::Alert), "You were kicked from the channel"),
	("YOU_WERE_KICKED_FROM_SERVER", Some(Tone::Alert), "You were kicked from the server"),
	("YOU_WERE_BANNED", Some(Tone::Alert), "You were banned"),
	("OTHER_RECEIVED_POKE", Some(Tone::Poke), "${clientname} poked you"),
	("CHAT_RECEIVED_MESSAGE_CLIENT", Some(Tone::Pop), "Message from ${clientname}"),
	("CHAT_RECEIVED_MESSAGE_CHANNEL", None, "${clientname} wrote in the channel"),
	("CHAT_RECEIVED_MESSAGE_SERVER", None, "${clientname} wrote to the server"),
	("CHANNEL_CREATED_BY_YOU", None, "Channel ${channelname} created"),
	("CHANNEL_DELETED_BY_YOU", None, "Channel ${channelname} deleted"),
	("SOUND_CAPTURE_MUTED", Some(Tone::Click), "Microphone muted"),
	("SOUND_CAPTURE_UNMUTED", Some(Tone::Click), "Microphone on"),
	("SOUND_PLAYBACK_MUTED", Some(Tone::Click), "Sound muted"),
	("SOUND_PLAYBACK_UNMUTED", Some(Tone::Click), "Sound on"),
	("STATUS_SET_AWAY", Some(Tone::Click), "You are away"),
	("STATUS_SET_PRESENT", Some(Tone::Click), "You are back"),
	("OTHER_FILETRANSFER_COMPLETE", Some(Tone::Done), "Transfer finished"),
	("OTHER_FILETRANSFER_FAILED", Some(Tone::Alert), "Transfer failed"),
	("SERVER_INSUFFICIENT_PERMISSIONS", Some(Tone::Alert), "Insufficient permissions"),
	("SERVER_ERROR", Some(Tone::Alert), "Error"),
];

/// Events the settings list, with a label each, grouped as TeamSpeak does.
pub fn event_labels() -> Vec<(&'static str, &'static str)> {
	vec![
		("CONNECTION_CONNECTED", "Connected"),
		("CONNECTION_LOST_CONNECTION", "Connection lost"),
		("CLIENT_CONNECTION_CONNECTED_CURRENT_CHANNEL", "Someone connects to your channel"),
		("CLIENT_SWITCHED_TO_CURRENT_CHANNEL_STAYS", "Someone joins your channel"),
		("CLIENT_SWITCHED_FROM_CURRENT_CHANNEL_STAYS", "Someone leaves your channel"),
		("OTHER_RECEIVED_POKE", "You are poked"),
		("CHAT_RECEIVED_MESSAGE_CLIENT", "Private message"),
		("CHAT_RECEIVED_MESSAGE_CHANNEL", "Channel message"),
		("SOUND_CAPTURE_MUTED", "Microphone muted or on"),
		("STATUS_SET_AWAY", "Away or back"),
		("OTHER_FILETRANSFER_COMPLETE", "Transfer finished"),
		("YOU_WERE_KICKED_FROM_SERVER", "Kicked or banned"),
	]
}

/// Muting one event of a pair mutes its partners too (on/off, join/leave, kick/ban …).
pub fn related(event: &str) -> Vec<&'static str> {
	let groups: &[&[&str]] = &[
		&[
			"SOUND_CAPTURE_MUTED",
			"SOUND_CAPTURE_UNMUTED",
			"SOUND_PLAYBACK_MUTED",
			"SOUND_PLAYBACK_UNMUTED",
		],
		&["STATUS_SET_AWAY", "STATUS_SET_PRESENT"],
		&["OTHER_FILETRANSFER_COMPLETE", "OTHER_FILETRANSFER_FAILED"],
		&["YOU_WERE_KICKED_FROM_SERVER", "YOU_WERE_KICKED_FROM_CHANNEL", "YOU_WERE_BANNED"],
		&["CONNECTION_CONNECTED", "CONNECTION_DISCONNECTED"],
		&[
			"CLIENT_CONNECTION_CONNECTED_CURRENT_CHANNEL",
			"CLIENT_CONNECTION_DISCONNECTED_CURRENT_CHANNEL",
			"CLIENT_CONNECTION_LOST_CONNECTION_CURRENT_CHANNEL",
		],
		&[
			"CLIENT_SWITCHED_TO_CURRENT_CHANNEL_STAYS",
			"CLIENT_SWITCHED_TO_CURRENT_CHANNEL_APPEARS",
			"CLIENT_MOVED_TO_CURRENT_CHANNEL_STAYS",
			"CLIENT_MOVED_TO_CURRENT_CHANNEL_APPEARS",
		],
		&[
			"CLIENT_SWITCHED_FROM_CURRENT_CHANNEL_STAYS",
			"CLIENT_SWITCHED_FROM_CURRENT_CHANNEL_DISAPPEARS",
			"CLIENT_MOVED_FROM_CURRENT_CHANNEL_STAYS",
			"CLIENT_MOVED_FROM_CURRENT_CHANNEL_DISAPPEARS",
		],
	];
	groups.iter().find(|g| g.contains(&event)).map(|g| g.to_vec()).unwrap_or_else(|| {
		EVENTS.iter().find(|e| e.0 == event).map(|e| vec![e.0]).unwrap_or_default()
	})
}

/// The names of the Sound Naming Specification (and Teas's own) to look for in a sound
/// theme, best first. Each is also tried shortened at its dashes, as the spec says.
fn theme_names(event: &str) -> &'static [&'static str] {
	match event {
		"CONNECTION_CONNECTED" => &["service-login"],
		"CONNECTION_DISCONNECTED" => &["service-logout"],
		"CONNECTION_LOST_CONNECTION" => &["network-connectivity-lost", "dialog-warning"],
		"OTHER_RECEIVED_POKE" => &["teas-poke", "phone-incoming-call", "bell"],
		"CHAT_RECEIVED_MESSAGE_CLIENT" => &["message-new-instant"],
		"OTHER_FILETRANSFER_COMPLETE" => &["complete-download", "complete"],
		"OTHER_FILETRANSFER_FAILED" => &["dialog-error"],
		"YOU_WERE_KICKED_FROM_SERVER" | "YOU_WERE_BANNED" | "YOU_WERE_KICKED_FROM_CHANNEL" => {
			&["teas-kicked", "dialog-warning"]
		}
		"SERVER_ERROR" => &["dialog-error"],
		"SERVER_INSUFFICIENT_PERMISSIONS" => &["dialog-warning"],
		"SOUND_CAPTURE_MUTED" | "SOUND_PLAYBACK_MUTED" => &["teas-muted", "audio-volume-change"],
		"SOUND_CAPTURE_UNMUTED" | "SOUND_PLAYBACK_UNMUTED" => {
			&["teas-unmuted", "audio-volume-change"]
		}
		e if e.contains("TO_CURRENT_CHANNEL")
			|| e == "CLIENT_CONNECTION_CONNECTED_CURRENT_CHANNEL" =>
		{
			&["teas-client-joined"]
		}
		e if e.contains("FROM_CURRENT_CHANNEL") || e.contains("CURRENT_CHANNEL") => {
			&["teas-client-left"]
		}
		_ => &[],
	}
}

/// Fill in a line's placeholders.
pub fn render(template: &str, event: &SoundEvent) -> String {
	template
		.replace("${clientname}", &event.client)
		.replace("${channelname}", &event.channel)
		.replace("${servername}", &event.server)
}

fn builtin_tones() -> Pack {
	let mut cues: HashMap<Tone, Cue> = HashMap::new();
	let actions = EVENTS
		.iter()
		.filter_map(|(name, tone, _)| {
			let tone = (*tone)?;
			let cue = cues.entry(tone).or_insert_with(|| tone.cue()).clone();
			Some((name.to_string(), Action::Play(cue)))
		})
		.collect();
	Pack { name: "Teas sounds".into(), actions }
}

fn builtin_speech() -> Pack {
	let actions = EVENTS
		.iter()
		.filter(|(name, _, _)| {
			!name.starts_with("CHAT_RECEIVED_MESSAGE_CHANNEL")
				&& !name.starts_with("CHAT_RECEIVED_MESSAGE_SERVER")
		})
		.map(|(name, _, line)| (name.to_string(), Action::Say(line.to_string())))
		.collect();
	Pack { name: "Teas speech".into(), actions }
}

/// Load a pack by its id. Decoding sound files takes a moment: call it off the UI thread.
pub fn load(id: &str) -> Result<Pack, String> {
	match id {
		"teas" | "" => Ok(builtin_tones()),
		"teas-speech" => Ok(builtin_speech()),
		"off" => Ok(Pack { name: "Off".into(), actions: HashMap::new() }),
		dir => {
			let dir = Path::new(dir);
			if dir.join("settings.ini").is_file() {
				load_teamspeak(dir)
			} else if dir.join("index.theme").is_file() {
				load_theme(dir)
			} else {
				Err(format!("{} holds no settings.ini or index.theme", dir.display()))
			}
		}
	}
}

/// `[section]` → key → value of an INI file; `#` and `;` start comments.
fn ini(text: &str) -> HashMap<String, HashMap<String, String>> {
	let mut out: HashMap<String, HashMap<String, String>> = HashMap::new();
	let mut section = String::new();
	for line in text.lines() {
		let line = line.trim();
		if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
			continue;
		}
		if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
			section = name.trim().to_ascii_lowercase();
			continue;
		}
		if let Some((key, value)) = line.split_once('=') {
			out.entry(section.clone())
				.or_default()
				.insert(key.trim().to_string(), value.trim().to_string());
		}
	}
	out
}

/// `play("file")` or `say("text")` → which and the quoted part.
fn call(value: &str) -> Option<(&str, &str)> {
	let (function, rest) = value.split_once('(')?;
	let inner = rest.trim_end().strip_suffix(')')?.trim();
	let inner = inner.strip_prefix('"').and_then(|i| i.strip_suffix('"')).unwrap_or(inner);
	Some((function.trim(), inner))
}

fn load_teamspeak(dir: &Path) -> Result<Pack, String> {
	let text = std::fs::read(dir.join("settings.ini")).map_err(|e| e.to_string())?;
	let ini = ini(&String::from_utf8_lossy(&text));
	let name = ini
		.get("info")
		.and_then(|i| i.get("name"))
		.cloned()
		.unwrap_or_else(|| dir.file_name().unwrap_or_default().to_string_lossy().into_owned());
	let mut actions = HashMap::new();
	let mut decoded: HashMap<PathBuf, Option<Cue>> = HashMap::new();
	for (event, value) in ini.get("soundfiles").into_iter().flatten() {
		match call(value) {
			Some(("play", file)) => {
				// Teas has no contacts: everyone is "neutral".
				let path = dir.join(file.replace("${clientType}", "neutral"));
				let cue = decoded
					.entry(path.clone())
					.or_insert_with(|| {
						let data = std::fs::read(&path).ok()?;
						teas_audio::decode_cue(&data)
							.map_err(
								|e| tracing::debug!(path = %path.display(), %e, "skipping sound"),
							)
							.ok()
					})
					.clone();
				if let Some(cue) = cue {
					actions.insert(event.clone(), Action::Play(cue));
				}
			}
			Some(("say", line)) => {
				actions.insert(event.clone(), Action::Say(line.to_string()));
			}
			_ => {}
		}
	}
	Ok(Pack { name, actions })
}

/// Find a sound in a theme and the themes it inherits from.
fn theme_file(dirs: &[PathBuf], theme: &Path, name: &str, depth: usize) -> Option<PathBuf> {
	if depth > 4 {
		return None;
	}
	let text = std::fs::read_to_string(theme.join("index.theme")).ok()?;
	let ini = ini(&text);
	let main = ini.get("sound theme")?;
	let subdirs: Vec<&str> = main
		.get("Directories")
		.map(|d| d.split(',').map(str::trim).filter(|d| !d.is_empty()).collect())
		.unwrap_or_default();
	// Stereo first; then whatever else the theme has.
	let mut ordered: Vec<&str> = subdirs
		.iter()
		.copied()
		.filter(|d| {
			ini.get(&d.to_ascii_lowercase())
				.and_then(|s| s.get("OutputProfile"))
				.is_some_and(|p| p == "stereo")
		})
		.collect();
	let rest: Vec<&str> = subdirs.iter().copied().filter(|d| !ordered.contains(d)).collect();
	ordered.extend(rest);
	let mut candidate = name.to_string();
	loop {
		for sub in &ordered {
			for ext in ["disabled", "oga", "ogg", "wav"] {
				let file = theme.join(sub).join(format!("{candidate}.{ext}"));
				if file.is_file() {
					return Some(file);
				}
			}
		}
		match candidate.rsplit_once('-') {
			Some((shorter, _)) => candidate = shorter.to_string(),
			None => break,
		}
	}
	for parent in main
		.get("Inherits")
		.map(|i| i.split(',').map(str::trim).collect::<Vec<_>>())
		.unwrap_or_default()
	{
		for base in dirs {
			let dir = base.join(parent);
			if dir.join("index.theme").is_file()
				&& let Some(f) = theme_file(dirs, &dir, name, depth + 1)
			{
				return Some(f);
			}
		}
	}
	None
}

fn load_theme(dir: &Path) -> Result<Pack, String> {
	let text = std::fs::read_to_string(dir.join("index.theme")).map_err(|e| e.to_string())?;
	let name = ini(&text)
		.get("sound theme")
		.and_then(|s| s.get("Name"))
		.cloned()
		.unwrap_or_else(|| dir.file_name().unwrap_or_default().to_string_lossy().into_owned());
	// Inherited themes live next to this one, or in the system's sound folders.
	let mut dirs: Vec<PathBuf> = dir.parent().map(Path::to_path_buf).into_iter().collect();
	dirs.extend(system_theme_dirs());
	let mut actions = HashMap::new();
	for (event, _, _) in EVENTS {
		let Some(file) = theme_names(event).iter().find_map(|n| theme_file(&dirs, dir, n, 0))
		else {
			continue;
		};
		// `name.disabled` means: silent on purpose.
		if file.extension().is_some_and(|e| e == "disabled") {
			continue;
		}
		if let Ok(cue) = std::fs::read(&file)
			.map_err(|e| e.to_string())
			.and_then(|d| teas_audio::decode_cue(&d).map_err(|e| e.to_string()))
		{
			actions.insert(event.to_string(), Action::Play(cue));
		}
	}
	Ok(Pack { name, actions })
}

fn system_theme_dirs() -> Vec<PathBuf> {
	let mut dirs = Vec::new();
	if let Some(home) = directories::BaseDirs::new() {
		dirs.push(home.data_dir().join("sounds"));
	}
	let data =
		std::env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".into());
	dirs.extend(data.split(':').filter(|d| !d.is_empty()).map(|d| Path::new(d).join("sounds")));
	dirs
}

/// Where packs may be found: TeamSpeak 3's own folders, the system's sound themes, and a
/// `sounds` folder in Teas's data folder for packs the user adds by hand.
fn search_dirs(teas_sounds: Option<&Path>) -> Vec<PathBuf> {
	// Phones have only Teas's own folder.
	#[cfg_attr(any(target_os = "ios", target_os = "android"), allow(unused_mut))]
	let mut dirs: Vec<PathBuf> = teas_sounds.map(Path::to_path_buf).into_iter().collect();
	#[cfg(target_os = "macos")]
	{
		dirs.push("/Applications/TeamSpeak 3 Client.app/Contents/SharedSupport/sound".into());
		if let Some(home) = directories::BaseDirs::new() {
			dirs.push(home.data_dir().join("TeamSpeak 3").join("sound"));
		}
	}
	#[cfg(target_os = "windows")]
	{
		for var in ["ProgramFiles", "LOCALAPPDATA"] {
			if let Some(base) = std::env::var_os(var) {
				dirs.push(Path::new(&base).join("TeamSpeak 3 Client").join("sound"));
			}
		}
		if let Some(appdata) = std::env::var_os("APPDATA") {
			dirs.push(Path::new(&appdata).join("TS3Client").join("sound"));
		}
	}
	#[cfg(target_os = "linux")]
	{
		dirs.push("/opt/teamspeak3-client/sound".into());
		if let Some(home) = directories::BaseDirs::new() {
			dirs.push(home.home_dir().join(".ts3client").join("sound"));
		}
		dirs.extend(system_theme_dirs());
	}
	dirs
}

/// What a folder holds, if it is a pack.
pub fn describe(dir: &Path) -> Option<PackInfo> {
	let id = dir.to_string_lossy().into_owned();
	let folder = dir.file_name()?.to_string_lossy().into_owned();
	if dir.join("settings.ini").is_file() {
		let text = std::fs::read(dir.join("settings.ini")).ok()?;
		let name =
			ini(&String::from_utf8_lossy(&text)).get("info").and_then(|i| i.get("name")).cloned();
		Some(PackInfo { id, name: name.unwrap_or(folder), kind: "TeamSpeak 3" })
	} else if dir.join("index.theme").is_file() {
		let text = std::fs::read_to_string(dir.join("index.theme")).ok()?;
		let ini = ini(&text);
		let theme = ini.get("sound theme")?;
		// Themes that only lend sounds to others are not worth choosing.
		if theme.get("Hidden").is_some_and(|h| h == "true") {
			return None;
		}
		Some(PackInfo {
			id,
			name: theme.get("Name").cloned().unwrap_or(folder),
			kind: "Sound theme",
		})
	} else {
		None
	}
}

/// More than any real pack needs; stops a wrong folder from filling the phone.
#[cfg_attr(not(target_os = "ios"), allow(dead_code))]
const MAX_IMPORT_BYTES: u64 = 100 * 1024 * 1024;

/// Copy the pack in `source`, or all packs directly below it (such as TeamSpeak 3's whole
/// `sound` folder), into `teas_sounds`. Returns their ids there, by name; a pack whose folder
/// has the same name is replaced. For phones, where other folders cannot be read later on.
#[cfg_attr(not(target_os = "ios"), allow(dead_code))]
pub fn import(source: &Path, teas_sounds: &Path) -> Result<Vec<String>, String> {
	let mut packs: Vec<PackInfo> = match describe(source) {
		Some(p) => vec![p],
		None => std::fs::read_dir(source)
			.map_err(|e| format!("Could not read that folder: {e}"))?
			.flatten()
			.filter_map(|e| describe(&e.path()))
			.collect(),
	};
	if packs.is_empty() {
		return Err("That folder is no sound pack: it needs a settings.ini (TeamSpeak 3) or an \
		            index.theme (sound theme)."
			.into());
	}
	packs.sort_by(|a, b| a.name.cmp(&b.name));
	std::fs::create_dir_all(teas_sounds).map_err(|e| format!("Could not copy the pack: {e}"))?;
	let mut left = MAX_IMPORT_BYTES;
	let mut ids = Vec::new();
	for pack in packs {
		let from = Path::new(&pack.id);
		let Some(folder) = from.file_name() else { continue };
		let to = teas_sounds.join(folder);
		// Copied aside first, so a failure leaves an older copy as it was. Not a pack to
		// `discover` if left behind: it lacks the files at its top level.
		let aside = teas_sounds.join(".importing");
		let _ = std::fs::remove_dir_all(&aside);
		let result = copy_dir(from, &aside.join("pack"), &mut left, 0).and_then(|()| {
			if to.exists() {
				std::fs::remove_dir_all(&to)?;
			}
			std::fs::rename(aside.join("pack"), &to)
		});
		let _ = std::fs::remove_dir_all(&aside);
		result.map_err(|e| format!("Could not copy {}: {e}", pack.name))?;
		ids.push(to.to_string_lossy().into_owned());
	}
	Ok(ids)
}

/// Copy regular files and folders; links are skipped.
fn copy_dir(from: &Path, to: &Path, left: &mut u64, depth: usize) -> std::io::Result<()> {
	if depth > 4 {
		return Err(std::io::Error::other("too many folders inside each other"));
	}
	std::fs::create_dir_all(to)?;
	for entry in std::fs::read_dir(from)? {
		let entry = entry?;
		let kind = entry.file_type()?;
		let target = to.join(entry.file_name());
		if kind.is_dir() {
			copy_dir(&entry.path(), &target, left, depth + 1)?;
		} else if kind.is_file() {
			*left = left
				.checked_sub(entry.metadata()?.len())
				.ok_or_else(|| std::io::Error::other("it is larger than 100 MB"))?;
			std::fs::copy(entry.path(), target)?;
		}
	}
	Ok(())
}

/// Where the pack `chosen` is now, if its folder is gone but `teas_sounds` has one of that
/// name: iOS moves the app's data to a new path with every update.
pub fn relocated(chosen: &str, teas_sounds: &Path) -> Option<String> {
	let old = Path::new(chosen);
	if !old.is_absolute() || old.exists() {
		return None;
	}
	let new = teas_sounds.join(old.file_name()?);
	describe(&new).map(|p| p.id)
}

/// All packs that can be chosen: Teas's own first, then those found, then `chosen` if it is
/// a folder found nowhere else.
pub fn discover(teas_sounds: Option<&Path>, chosen: &str) -> Vec<PackInfo> {
	let mut out = vec![
		PackInfo { id: "teas".into(), name: "Teas sounds".into(), kind: "Teas" },
		PackInfo { id: "teas-speech".into(), name: "Teas speech".into(), kind: "Teas" },
		PackInfo { id: "off".into(), name: "Off".into(), kind: "Teas" },
	];
	for base in search_dirs(teas_sounds) {
		let Ok(entries) = std::fs::read_dir(&base) else { continue };
		let mut found: Vec<PackInfo> =
			entries.flatten().filter_map(|e| describe(&e.path())).collect();
		found.sort_by(|a, b| a.name.cmp(&b.name));
		for p in found {
			if !out.iter().any(|o| o.id == p.id) {
				out.push(p);
			}
		}
	}
	if !out.iter().any(|o| o.id == chosen)
		&& let Some(p) = describe(Path::new(chosen))
	{
		out.push(p);
	}
	out
}

#[cfg(test)]
mod tests {
	use super::*;

	fn wav(path: &Path) {
		let spec = hound::WavSpec {
			channels: 1,
			sample_rate: 44_100,
			bits_per_sample: 16,
			sample_format: hound::SampleFormat::Int,
		};
		let mut w = hound::WavWriter::create(path, spec).unwrap();
		for i in 0..4410 {
			w.write_sample(((i % 50) as i16 - 25) * 500).unwrap();
		}
		w.finalize().unwrap();
	}

	#[test]
	fn teamspeak_packs() {
		let dir = tempfile::tempdir().unwrap();
		wav(&dir.path().join("poke.wav"));
		wav(&dir.path().join("neutral_joined.wav"));
		std::fs::write(
			dir.path().join("settings.ini"),
			"[info]\nname = My Pack\n\n[soundfiles]\n# comment\nOTHER_RECEIVED_POKE = play(\"poke.wav\")\n\
			 CLIENT_SWITCHED_TO_CURRENT_CHANNEL_STAYS = play(\"${clientType}_joined.wav\")\n\
			 CONNECTION_CONNECTED = say(\"Hello ${servername}\")\nCHAT_RECEIVED_MESSAGE_CLIENT = \n\
			 YOU_WERE_BANNED = play(\"missing.wav\")\n",
		)
		.unwrap();
		let pack = load(&dir.path().to_string_lossy()).unwrap();
		assert_eq!(pack.name, "My Pack");
		assert!(matches!(pack.action("OTHER_RECEIVED_POKE"), Some(Action::Play(_))));
		assert!(matches!(
			pack.action("CLIENT_SWITCHED_TO_CURRENT_CHANNEL_STAYS"),
			Some(Action::Play(_))
		));
		assert_eq!(
			pack.action("CONNECTION_CONNECTED"),
			Some(&Action::Say("Hello ${servername}".into()))
		);
		assert_eq!(pack.action("CHAT_RECEIVED_MESSAGE_CLIENT"), None, "empty means silent");
		assert_eq!(pack.action("YOU_WERE_BANNED"), None, "missing files are skipped");
		assert_eq!(describe(dir.path()).unwrap().kind, "TeamSpeak 3");
	}

	#[test]
	fn packs_are_imported_and_found_after_a_move() {
		let root = tempfile::tempdir().unwrap();
		let source = root.path().join("sound");
		for (folder, name) in [("default", "Female"), ("default_male", "Male")] {
			let dir = source.join(folder);
			std::fs::create_dir_all(dir.join("more")).unwrap();
			wav(&dir.join("more/poke.wav"));
			std::fs::write(
				dir.join("settings.ini"),
				format!(
					"[info]\nname = {name}\n[soundfiles]\nOTHER_RECEIVED_POKE = play(\"more/poke.wav\")\n"
				),
			)
			.unwrap();
		}
		let sounds = root.path().join("teas/sounds");
		assert!(import(&source.join("default/more"), &sounds).is_err(), "not a pack");

		// One pack, then the whole folder, which replaces the first.
		assert_eq!(import(&source.join("default"), &sounds).unwrap().len(), 1);
		std::fs::write(sounds.join("default/stale"), "").unwrap();
		let ids = import(&source, &sounds).unwrap();
		assert_eq!(ids.len(), 2);
		assert!(!sounds.join("default/stale").exists());
		assert!(!sounds.join(".importing").exists());
		let pack = load(&ids[0]).unwrap();
		assert_eq!(pack.name, "Female");
		assert!(pack.action("OTHER_RECEIVED_POKE").is_some());

		assert_eq!(relocated(&ids[1], &sounds), None, "still there");
		assert_eq!(relocated("teas", &sounds), None);
		assert_eq!(relocated("/old/container/sounds/default_male", &sounds), Some(ids[1].clone()));
		assert_eq!(relocated("/old/container/sounds/gone", &sounds), None);
	}

	#[test]
	fn sound_themes_fall_back_and_inherit() {
		let root = tempfile::tempdir().unwrap();
		let base = root.path().join("base");
		std::fs::create_dir_all(base.join("stereo")).unwrap();
		std::fs::write(
			base.join("index.theme"),
			"[Sound Theme]\nName=Base\nDirectories=stereo\n\n[stereo]\nOutputProfile=stereo\n",
		)
		.unwrap();
		wav(&base.join("stereo/service-login.wav"));
		wav(&base.join("stereo/message.wav"));
		let mine = root.path().join("mine");
		std::fs::create_dir_all(mine.join("stereo")).unwrap();
		std::fs::write(mine.join("index.theme"), "[Sound Theme]\nName=Mine\nInherits=base\nDirectories=stereo\n\n[stereo]\nOutputProfile=stereo\n").unwrap();
		wav(&mine.join("stereo/bell.wav"));
		std::fs::write(mine.join("stereo/service-logout.disabled"), "").unwrap();

		let pack = load(&mine.to_string_lossy()).unwrap();
		assert_eq!(pack.name, "Mine");
		assert!(pack.action("OTHER_RECEIVED_POKE").is_some(), "falls back to bell");
		assert!(pack.action("CONNECTION_CONNECTED").is_some(), "inherited from Base");
		assert!(
			pack.action("CHAT_RECEIVED_MESSAGE_CLIENT").is_some(),
			"message-new-instant → message"
		);
		assert!(pack.action("CONNECTION_DISCONNECTED").is_none(), ".disabled is silent");
		assert_eq!(describe(&mine).unwrap().kind, "Sound theme");
	}

	#[test]
	fn builtin_packs_and_lines() {
		let tones = load("teas").unwrap();
		assert!(matches!(tones.action("OTHER_RECEIVED_POKE"), Some(Action::Play(_))));
		assert!(
			tones.action("CHAT_RECEIVED_MESSAGE_CHANNEL").is_none(),
			"busy channels stay quiet"
		);
		let speech = load("teas-speech").unwrap();
		let Some(Action::Say(line)) = speech.action("OTHER_RECEIVED_POKE") else { panic!() };
		let mut e = SoundEvent::new("OTHER_RECEIVED_POKE");
		e.client = "Ann".into();
		assert_eq!(render(line, &e), "Ann poked you");
		assert_eq!(load("off").unwrap().len(), 0);
		assert!(load("/nonexistent/pack").is_err());
		let ids: Vec<String> = discover(None, "teas").into_iter().map(|p| p.id).collect();
		assert_eq!(ids[..3], ["teas", "teas-speech", "off"]);
	}

	/// Loads the packs of an installed TeamSpeak 3 client, when there is one:
	/// `cargo test -p teas-ui installed_packs -- --ignored --nocapture`.
	#[test]
	#[ignore = "depends on what is installed"]
	fn installed_packs() {
		for info in discover(None, "teas").into_iter().skip(3) {
			let start = std::time::Instant::now();
			let pack = load(&info.id).unwrap();
			let (play, say) = pack.actions.values().fold((0, 0), |(p, s), a| match a {
				Action::Play(_) => (p + 1, s),
				Action::Say(_) => (p, s + 1),
			});
			println!(
				"{} ({}): {play} sounds, {say} lines, {:?}",
				info.name,
				info.kind,
				start.elapsed()
			);
		}
	}

	#[test]
	fn every_event_has_a_line() {
		for (name, _, line) in EVENTS {
			assert!(!line.is_empty(), "{name}");
			assert!(!related(name).is_empty(), "{name}");
		}
	}
}
