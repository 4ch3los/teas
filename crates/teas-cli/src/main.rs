//! `teas-cli`: a headless Teas client.
//!
//! Phase 0 protocol prototype: connect, join a channel, send a message and play received
//! audio (and send the microphone) through the same crates the app uses.
//!
//! ```text
//! teas-cli connect localhost --nickname bot --channel "Lobby" --message "hello"
//! teas-cli devices
//! teas-cli identity new Main
//! teas-cli identity list
//! teas-cli identity teamspeak --import
//! teas-cli account login you@example.org
//! teas-cli account sync
//! teas-cli bookmark add Friends ts.example.com --nickname me --identity Main
//! teas-cli connect Friends
//! teas-cli recent
//! teas-cli search "some words"
//! ```

mod headless;
mod recorder;
// Screen sharing is desktop only (see teas-screen).
#[cfg(not(any(target_os = "ios", target_os = "android")))]
mod screen;

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use teas_audio::{AudioEngine, EngineConfig, NoopSession, TransmitMode};
use teas_client::{
	Account, Action, Bookmarks, ChannelLifetime, ChannelProperties, ChatKey, Client, ClientConfig,
	ConnectParams, ConnectionId, ConnectionStatus, GroupKind, Identities, IdentityInfo,
	MessageTarget, Notification, PasswordChange, PermissionTarget, PermissionValue, TreeRow,
	VoiceIo,
};
use teas_store::{Database, IdentityId, Paths, Settings};
use tokio::io::{AsyncBufReadExt, BufReader};

#[derive(Parser)]
#[command(version, about = "Headless client for TeamSpeak 3 compatible servers")]
struct Cli {
	/// Keep all data below this directory instead of the per-user default.
	#[arg(long, global = true)]
	data_dir: Option<std::path::PathBuf>,
	#[command(subcommand)]
	command: Command,
}

// Parsed once at start-up; the size of the `Connect` variant does not matter.
#[allow(clippy::large_enum_variant)]
#[derive(Subcommand)]
enum Command {
	/// Connect to a server and chat on stdin.
	Connect {
		/// Bookmark names or server addresses like `localhost` or `ts.example.com:9987`; each
		/// opens a tab. Options given here override the bookmarks' and apply to every tab.
		#[arg(required = true)]
		targets: Vec<String>,
		/// Default: the bookmark's nickname, else "teas-cli".
		#[arg(short, long)]
		nickname: Option<String>,
		/// Channel path to join, e.g. `Lobby/Sub`.
		#[arg(short, long)]
		channel: Option<String>,
		#[arg(long)]
		channel_password: Option<String>,
		#[arg(long)]
		server_password: Option<String>,
		/// Send this to the channel once connected.
		#[arg(short, long)]
		message: Option<String>,
		/// Name of a saved identity (see `identity list`), or one in `<counter>V<key>` format.
		/// Default: the first saved identity; one named "Default" is created if there is none.
		#[arg(long)]
		identity: Option<String>,
		/// Do not open audio devices.
		#[arg(long)]
		no_audio: bool,
		/// Listen only; do not open the microphone.
		#[arg(long)]
		no_mic: bool,
		/// Voice activation threshold in dBFS; use `--continuous` to always send.
		#[arg(long, default_value_t = -45.0, allow_hyphen_values = true)]
		vad: f32,
		#[arg(long)]
		continuous: bool,
		/// Send a generated sine tone of this frequency instead of the microphone (no devices).
		#[arg(long)]
		tone: Option<f32>,
		/// With `--tone`: send 0.5 s bursts every 2 s and log when each starts, for
		/// measuring latency against `--listen` (which logs when sound starts arriving).
		#[arg(long, requires = "tone")]
		bursts: bool,
		/// Decode received voice and report what arrived, without speakers (no devices).
		#[arg(long)]
		listen: bool,
		/// With `--tone` or `--listen`: print what was sent and received every this many
		/// seconds, as `[audio] window …` lines (see `scripts/soak.sh`).
		#[arg(long)]
		report: Option<u64>,
		/// Disconnect after this many seconds; stdin is then optional.
		#[arg(long)]
		duration: Option<u64>,
		/// Log commands (-v), packets (-vv), UDP packets (-vvv).
		#[arg(short, long, action = clap::ArgAction::Count)]
		verbose: u8,
		/// Write all commands exchanged with the server to this file, for replay tests.
		#[arg(long)]
		record: Option<std::path::PathBuf>,
	},
	/// List audio devices.
	Devices,
	/// Manage bookmarks.
	Bookmark {
		#[command(subcommand)]
		action: BookmarkAction,
	},
	/// List recently connected servers, newest first.
	Recent,
	/// Manage saved identities. Without a subcommand, print a new identity without saving it.
	Identity {
		#[command(subcommand)]
		action: Option<IdentityAction>,
	},
	/// Search the local message history.
	Search { query: String },
	/// Sign in to myTeamSpeak and bring its identities and bookmarks over.
	Account {
		#[command(subcommand)]
		action: AccountAction,
	},
	/// Show what a link preview would show for a web address.
	Preview { url: String },
	#[cfg(not(any(target_os = "ios", target_os = "android")))]
	/// List the screens and windows `screen-share` can share, with their ids.
	ScreenSources,
	#[cfg(not(any(target_os = "ios", target_os = "android")))]
	/// Watch a Screego room and report the pictures that arrive.
	ScreenWatch {
		/// A room link, like `https://screen.example.org/?room=teas-…`.
		link: String,
		#[arg(long, default_value = "teas-cli")]
		name: String,
		#[arg(long, default_value_t = 10)]
		seconds: u64,
		/// Save the last picture here (PPM).
		#[arg(long)]
		save: Option<std::path::PathBuf>,
	},
	#[cfg(not(any(target_os = "ios", target_os = "android")))]
	/// Share the screen (or a test pattern) in a Screego room; creates the room if needed.
	ScreenShare {
		link: String,
		#[arg(long, default_value = "teas-cli")]
		name: String,
		#[arg(long, default_value_t = 10)]
		seconds: u64,
		/// Share moving colour bars instead of the screen.
		#[arg(long)]
		test_pattern: bool,
		/// Share this screen instead of the main one (an id from `screen-sources`).
		#[arg(long, conflicts_with = "window")]
		display: Option<u32>,
		/// Share this window (an id from `screen-sources`).
		#[arg(long)]
		window: Option<u32>,
		#[arg(long, default_value_t = 15)]
		fps: u32,
		/// How the room connects people when we create it: local, stun or turn (TURN needs a
		/// Screego login on servers in `turn` auth mode).
		#[arg(long, default_value = "stun")]
		mode: String,
	},
}

#[derive(Subcommand)]
enum AccountAction {
	/// Sign in and sync. The password is read from `TEAS_MYTS_PASSWORD`, else asked for.
	Login { email: String },
	/// Sync identities and bookmarks from the account (one way: nothing is uploaded).
	Sync,
	/// Forget the account; synced identities and bookmarks stay as local ones.
	Logout,
	/// Show who is signed in and when the last sync was.
	Status,
}

#[derive(Subcommand)]
enum BookmarkAction {
	List,
	/// Add a bookmark, or change the one with this name.
	Add {
		name: String,
		address: String,
		#[arg(short, long)]
		nickname: Option<String>,
		/// Name of a saved identity.
		#[arg(long)]
		identity: Option<String>,
		/// Channel path to join, e.g. `Lobby/Sub`.
		#[arg(short, long)]
		channel: Option<String>,
		/// Saved in the keychain.
		#[arg(long)]
		server_password: Option<String>,
		/// Remove a saved server password.
		#[arg(long, conflicts_with = "server_password")]
		no_server_password: bool,
	},
	Delete {
		name: String,
	},
}

#[derive(Subcommand)]
enum IdentityAction {
	/// List saved identities with their unique id and security level.
	List,
	/// Create and save a new identity.
	New {
		name: String,
	},
	/// Save an identity from a file (e.g. one exported by the official client), `-` for
	/// stdin, or a `<counter>V<key>` string.
	Import {
		name: String,
		source: String,
	},
	/// List the identities of the official TeamSpeak 3 client (its `settings.db`, or the
	/// older `ts3clientui_qt.secrets.conf`), and import them with `--import`.
	Teamspeak {
		/// Read this file instead of the client's own; also takes exported `.ini` files.
		#[arg(long)]
		file: Option<std::path::PathBuf>,
		/// Save the ones not saved yet.
		#[arg(long)]
		import: bool,
	},
	/// Print an identity in `<counter>V<key>` format. This includes the private key.
	Export {
		name: String,
		/// Print it as the official client's `.ini` export instead, which it can import.
		#[arg(long)]
		teamspeak: bool,
	},
	/// Set the nickname used with an identity when a bookmark does not set one.
	Nickname {
		name: String,
		nickname: String,
	},
	Rename {
		name: String,
		new_name: String,
	},
	/// Delete an identity and its key.
	Delete {
		name: String,
	},
	/// Raise the security level (hash cash) to at least `level`. Each level takes about
	/// twice as long as the one before.
	Level {
		name: String,
		level: u8,
	},
}

fn main() -> Result<()> {
	use tracing_subscriber::prelude::*;

	let cli = Cli::parse();
	let recorder = match &cli.command {
		Command::Connect { record: Some(path), .. } => Some(
			recorder::Recorder::create(path)
				.with_context(|| format!("could not create {}", path.display()))?,
		),
		_ => None,
	};
	let filter = tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
		"warn,teas=info,rtc=error,rtc_dtls=error,rtc_mdns=error,rtc_ice=error,webrtc=error".into()
	});
	tracing_subscriber::registry()
		.with(tracing_subscriber::fmt::layer().with_writer(std::io::stderr).with_filter(filter))
		.with(recorder.map(|r| {
			r.with_filter(
				tracing_subscriber::filter::Targets::new()
					.with_target("tsproto", tracing::Level::DEBUG),
			)
		}))
		.init();

	let paths = match &cli.data_dir {
		Some(d) => Paths::under(d),
		None => Paths::desktop()?,
	};
	paths.create_all()?;

	match cli.command {
		Command::Devices => {
			println!("Input:");
			for d in teas_audio::input_devices()? {
				println!("  {}{}", d.name, if d.is_default { " (default)" } else { "" });
			}
			println!("Output:");
			for d in teas_audio::output_devices()? {
				println!("  {}{}", d.name, if d.is_default { " (default)" } else { "" });
			}
			Ok(())
		}
		Command::Identity { action: None } => {
			let (export, uid) = teas_client::create_identity();
			println!("uid:      {uid}\nidentity: {export}");
			Ok(())
		}
		Command::Identity { action: Some(action) } => {
			identity_command(&store(&paths, cli.data_dir.as_deref())?.0, action)
		}
		Command::Bookmark { action } => {
			let (ids, bookmarks) = store(&paths, cli.data_dir.as_deref())?;
			bookmark_command(&ids, &bookmarks, action)
		}
		Command::Recent => {
			for address in store(&paths, cli.data_dir.as_deref())?.1.recent(20)? {
				println!("{address}");
			}
			Ok(())
		}
		Command::Account { action } => account_command(&paths, cli.data_dir.as_deref(), action),
		Command::Preview { url } => {
			let runtime = tokio::runtime::Runtime::new()?;
			let p = runtime
				.block_on(teas_client::fetch_link_preview(&url))
				.map_err(anyhow::Error::msg)?;
			println!("site:        {}", p.site);
			println!("title:       {}", p.title);
			println!("description: {}", p.description);
			let image = p.image.as_ref().map_or(0, |i| i.len());
			println!(
				"image:       {image} bytes{}",
				if p.is_image { " (the link is a picture)" } else { "" }
			);
			Ok(())
		}
		#[cfg(not(any(target_os = "ios", target_os = "android")))]
		Command::ScreenWatch { link, name, seconds, save } => {
			screen::watch(&link, &name, seconds, save.as_deref())
		}
		#[cfg(not(any(target_os = "ios", target_os = "android")))]
		Command::ScreenSources => {
			for s in teas_screen::sources()? {
				let (kind, id) = match s.target {
					teas_screen::Target::Display(id) => ("screen", id),
					teas_screen::Target::Window(id) => ("window", id),
				};
				let app = if s.app.is_empty() { String::new() } else { format!(" — {}", s.app) };
				println!("{kind} {id}: {}{app} ({}×{})", s.name, s.width, s.height);
			}
			Ok(())
		}
		#[cfg(not(any(target_os = "ios", target_os = "android")))]
		Command::ScreenShare { link, name, seconds, test_pattern, display, window, fps, mode } => {
			let mode = match mode.as_str() {
				"local" => teas_screen::Mode::Local,
				"stun" => teas_screen::Mode::Stun,
				"turn" => teas_screen::Mode::Turn,
				other => anyhow::bail!("unknown mode {other}; use local, stun or turn"),
			};
			let source = if test_pattern {
				teas_screen::Source::TestPattern
			} else {
				let target = window
					.map(teas_screen::Target::Window)
					.or(display.map(teas_screen::Target::Display));
				teas_screen::Source::Screen(teas_screen::capture::CaptureOptions {
					target,
					fps,
					..Default::default()
				})
			};
			screen::share(&link, &name, seconds, mode, source)
		}
		Command::Search { query } => {
			let db = Database::open(&paths.database_file())?;
			for hit in db.search_messages(&query, 50)? {
				println!("{}  {}: {}", hit.message.sent_at, hit.message.sender_name, hit.snippet);
			}
			Ok(())
		}
		Command::Connect {
			targets,
			nickname,
			channel,
			channel_password,
			server_password,
			message,
			identity,
			no_audio,
			no_mic,
			vad,
			continuous,
			tone,
			bursts,
			listen,
			report,
			duration,
			verbose,
			record,
		} => {
			let rt = tokio::runtime::Runtime::new()?;
			let (identities, bookmarks) = store(&paths, cli.data_dir.as_deref())?;
			let resolver = Resolver {
				identities,
				bookmarks,
				default_paths: cli.data_dir.is_none(),
				nickname,
				identity,
				channel,
				channel_password,
				server_password,
				// Recording needs tsclientlib's command log.
				verbose: if record.is_some() { verbose.max(1) } else { verbose },
			};
			let opts = ConnectOpts {
				targets,
				message,
				audio: !no_audio,
				mic: !no_mic,
				tone,
				bursts,
				listen,
				report: report.map(std::time::Duration::from_secs),
				duration: duration.map(std::time::Duration::from_secs),
				mode: if continuous {
					TransmitMode::Continuous
				} else {
					TransmitMode::VoiceActivation { threshold_db: vad }
				},
			};
			rt.block_on(connect(paths, resolver, opts))
		}
	}
}

struct ConnectOpts {
	targets: Vec<String>,
	message: Option<String>,
	audio: bool,
	mic: bool,
	mode: TransmitMode,
	tone: Option<f32>,
	bursts: bool,
	listen: bool,
	report: Option<std::time::Duration>,
	duration: Option<std::time::Duration>,
}

/// Turns a bookmark name or address into connection parameters, with the command line's
/// options on top. Used for the tabs given at start and for `/connect`.
struct Resolver {
	identities: Identities,
	bookmarks: Bookmarks,
	default_paths: bool,
	nickname: Option<String>,
	identity: Option<String>,
	channel: Option<String>,
	channel_password: Option<String>,
	server_password: Option<String>,
	verbose: u8,
}

impl Resolver {
	/// The parameters, and the saved identity's id if one is used.
	fn resolve(&self, target: &str) -> Result<(ConnectParams, Option<IdentityId>)> {
		let bookmark = self.bookmarks.find_by_name(target)?;
		let mut params = match &bookmark {
			Some(b) => self.bookmarks.connect_params(b)?,
			None => ConnectParams { address: target.to_owned(), ..Default::default() },
		};
		let choice = match &self.identity {
			Some(arg) => match self.identities.find_by_name(arg)? {
				Some(i) => IdentityChoice::Saved(i.id),
				None => IdentityChoice::Given(arg.clone()),
			},
			None => match bookmark.as_ref().and_then(|b| b.identity) {
				Some(id) => IdentityChoice::Saved(id),
				None => IdentityChoice::Default,
			},
		};
		let (identity, identity_id) =
			choose_identity(&self.identities, choice, self.default_paths)?;
		params.identity = Some(identity);
		if let Some(n) = &self.nickname {
			params.nickname = n.clone();
		} else if params.nickname.is_empty() {
			params.nickname = "teas-cli".into();
		}
		params.server_password = self.server_password.clone().or(params.server_password);
		params.default_channel = self.channel.clone().or(params.default_channel);
		params.default_channel_password = self.channel_password.clone();
		params.verbose = self.verbose;
		Ok((params, identity_id))
	}
}
/// Where earlier versions of the CLI kept their one identity, outside the database.
const LEGACY_IDENTITY: teas_store::SecretKey = teas_store::SecretKey::Identity(0);

/// Saved identities and bookmarks. A custom `--data-dir` gets its own keychain service,
/// since secrets are stored by database id.
fn store(paths: &Paths, data_dir: Option<&std::path::Path>) -> Result<(Identities, Bookmarks)> {
	let (identities, bookmarks, _) = open_all(paths, data_dir)?;
	Ok((identities, bookmarks))
}

fn open_all(
	paths: &Paths,
	data_dir: Option<&std::path::Path>,
) -> Result<(Identities, Bookmarks, Account)> {
	let db = Arc::new(Mutex::new(Database::open(&paths.database_file())?));
	let namespace = data_dir.map(|d| d.canonicalize().unwrap_or_else(|_| d.to_owned()));
	let secrets: Arc<dyn teas_store::SecretStore> = Arc::from(teas_store::secret_store(
		&paths.data_dir,
		namespace.as_ref().and_then(|p| p.to_str()),
	));
	let identities = Identities::new(db.clone(), secrets.clone());
	let bookmarks = Bookmarks::new(db.clone(), secrets.clone(), identities.clone());
	let mut account = Account::new(db, secrets, identities.clone(), bookmarks.clone());
	// For tests against another server.
	if let Ok(url) = std::env::var("TEAS_MYTS_URL") {
		account = account.with_api(teas_client::myteamspeak::MyTeamSpeak::with_base_url(&url));
	}
	Ok((identities, bookmarks, account))
}

fn account_command(
	paths: &Paths,
	data_dir: Option<&std::path::Path>,
	action: AccountAction,
) -> Result<()> {
	let (_, _, account) = open_all(paths, data_dir)?;
	let settings_file = paths.settings_file();
	let mut settings = Settings::load(&settings_file).unwrap_or_default();
	let now = || {
		std::time::SystemTime::now()
			.duration_since(std::time::UNIX_EPOCH)
			.map_or(0, |d| d.as_millis() as i64)
	};
	let sync = |settings: &mut Settings| -> Result<()> {
		let report = account.sync_blocking()?;
		settings.account.last_sync = Some(now());
		if !report.username.is_empty() {
			settings.account.username = report.username.clone();
		}
		if settings.default_identity.is_none() {
			settings.default_identity = report.default_identity.map(|i| i.0);
		}
		settings.save(&settings_file)?;
		println!("Synced: {}", report.summary());
		if report.identities_unlinked > 0 {
			println!(
				"{} identities left the account; they stay in Teas.",
				report.identities_unlinked
			);
		}
		Ok(())
	};
	match action {
		AccountAction::Login { email } => {
			let password = match std::env::var("TEAS_MYTS_PASSWORD") {
				Ok(p) => p,
				Err(_) => read_password("myTeamSpeak password: ")?,
			};
			let info = account.sign_in_blocking(&email, &password)?;
			settings.account.email = email.trim().to_string();
			settings.account.username = info.username.clone();
			settings.account.last_sync = None;
			settings.save(&settings_file)?;
			println!(
				"Signed in as {}.",
				if info.username.is_empty() { &email } else { &info.username }
			);
			sync(&mut settings)
		}
		AccountAction::Sync => sync(&mut settings),
		AccountAction::Logout => {
			account.sign_out()?;
			settings.account.email.clear();
			settings.account.username.clear();
			settings.account.last_sync = None;
			settings.save(&settings_file)?;
			println!("Signed out. Synced identities and bookmarks stay as local ones.");
			Ok(())
		}
		AccountAction::Status => {
			match account.signed_in_email()? {
				Some(email) => {
					println!("Signed in as {email} ({})", settings.account.username);
					match settings.account.last_sync {
						Some(at) => println!("Last sync: {} minutes ago", (now() - at) / 60_000),
						None => println!("Not synced yet."),
					}
				}
				None => println!("Not signed in."),
			}
			Ok(())
		}
	}
}

/// Read a password from the terminal without showing it (where `stty` exists).
fn read_password(prompt: &str) -> Result<String> {
	use std::io::Write;
	eprint!("{prompt}");
	std::io::stderr().flush()?;
	let hide = |on: bool| {
		let _ = std::process::Command::new("stty")
			.arg(if on { "-echo" } else { "echo" })
			.stdin(std::process::Stdio::inherit())
			.status();
	};
	hide(true);
	let mut line = String::new();
	let read = std::io::stdin().read_line(&mut line);
	hide(false);
	eprintln!();
	read?;
	Ok(line.trim_end_matches(['\r', '\n']).to_string())
}

fn bookmark_command(ids: &Identities, bookmarks: &Bookmarks, action: BookmarkAction) -> Result<()> {
	match action {
		BookmarkAction::List => {
			let names: HashMap<_, _> = ids.list()?.into_iter().map(|i| (i.id, i.name)).collect();
			for b in bookmarks.list()? {
				let identity = b.identity.and_then(|i| names.get(&i)).map_or("-", |n| n.as_str());
				let password =
					b.id.map(|id| bookmarks.has_password(id)).transpose()?.unwrap_or(false);
				println!(
					"{:<16} {:<28} nickname {:<12} identity {:<10} channel {:<12}{}",
					b.name,
					b.address,
					if b.nickname.is_empty() { "-" } else { &b.nickname },
					identity,
					if b.default_channel.is_empty() { "-" } else { &b.default_channel },
					if password { "  password saved" } else { "" },
				);
			}
		}
		BookmarkAction::Add {
			name,
			address,
			nickname,
			identity,
			channel,
			server_password,
			no_server_password,
		} => {
			let existing = bookmarks.find_by_name(&name)?;
			let identity = identity.map(|n| find_identity(ids, &n).map(|i| i.id)).transpose()?;
			let b = teas_store::Bookmark {
				id: existing.as_ref().and_then(|b| b.id),
				name,
				address,
				nickname: nickname
					.or_else(|| existing.as_ref().map(|b| b.nickname.clone()))
					.unwrap_or_default(),
				identity: identity.or_else(|| existing.as_ref().and_then(|b| b.identity)),
				default_channel: channel
					.or_else(|| existing.as_ref().map(|b| b.default_channel.clone()))
					.unwrap_or_default(),
				folder: existing.as_ref().map(|b| b.folder.clone()).unwrap_or_default(),
				sync_uuid: existing.as_ref().and_then(|b| b.sync_uuid.clone()),
			};
			let password = match (&server_password, no_server_password) {
				(Some(pw), _) => PasswordChange::Set(pw),
				(None, true) => PasswordChange::Clear,
				(None, false) => PasswordChange::Keep,
			};
			bookmarks.save(&b, password)?;
			println!("{} \"{}\"", if existing.is_some() { "updated" } else { "added" }, b.name);
		}
		BookmarkAction::Delete { name } => {
			let b = bookmarks
				.find_by_name(&name)?
				.with_context(|| format!("no bookmark named \"{name}\""))?;
			bookmarks.delete(b.id.expect("saved bookmarks have an id"))?;
		}
	}
	Ok(())
}

fn find_identity(ids: &Identities, name: &str) -> Result<IdentityInfo> {
	ids.find_by_name(name)?
		.with_context(|| format!("no identity named \"{name}\" (see `identity list`)"))
}

fn identity_command(ids: &Identities, action: IdentityAction) -> Result<()> {
	match action {
		IdentityAction::List => {
			for i in ids.list()? {
				let level = i.level.map_or("?".to_string(), |l| l.to_string());
				println!("{:<20} level {level:>2}  {}  {}", i.name, i.uid, i.nickname);
			}
		}
		IdentityAction::New { name } => {
			let i = ids.create(&name)?;
			println!("created \"{}\": {} (level {})", i.name, i.uid, i.level.unwrap_or(0));
		}
		IdentityAction::Import { name, source } => {
			let text = if source == "-" {
				std::io::read_to_string(std::io::stdin())?
			} else if std::path::Path::new(&source).is_file() {
				std::fs::read_to_string(&source)?
			} else {
				source
			};
			let i = ids.import(&name, &text)?;
			println!("imported \"{}\": {} (level {})", i.name, i.uid, i.level.unwrap_or(0));
		}
		IdentityAction::Teamspeak { file, import } => {
			let found = match &file {
				Some(path) => teas_client::teamspeak::read_file(path)?,
				None => {
					let (found, errors) = teas_client::teamspeak::find_installed();
					for e in errors {
						eprintln!("{e}");
					}
					if found.is_empty() {
						let places = teas_client::teamspeak::known_locations();
						eprintln!("no TeamSpeak 3 identities found; looked in:");
						for p in places {
							eprintln!("  {}", p.display());
						}
					}
					found
				}
			};
			let (candidates, invalid) = ids.candidates(&found)?;
			if invalid > 0 {
				eprintln!("{invalid} entries were not valid identities");
			}
			for c in candidates {
				let state = match (&c.existing, import) {
					(Some(name), _) => format!("saved as \"{name}\""),
					(None, true) => match ids.add(&c) {
						Ok(i) => format!("imported as \"{}\"", i.name),
						Err(e) => format!("not imported: {e}"),
					},
					(None, false) => "new".to_string(),
				};
				println!(
					"{:<24} level {:>2}  {}  {}{}",
					c.name,
					c.level,
					c.uid,
					state,
					if c.default { "  (default there)" } else { "" }
				);
			}
		}
		IdentityAction::Export { name, teamspeak } => {
			let id = find_identity(ids, &name)?.id;
			if teamspeak {
				print!("{}", ids.export_teamspeak(id)?)
			} else {
				println!("{}", ids.export(id)?)
			}
		}
		IdentityAction::Nickname { name, nickname } => {
			ids.set_nickname(find_identity(ids, &name)?.id, &nickname)?;
		}
		IdentityAction::Rename { name, new_name } => {
			ids.rename(find_identity(ids, &name)?.id, &new_name)?;
		}
		IdentityAction::Delete { name } => ids.delete(find_identity(ids, &name)?.id)?,
		IdentityAction::Level { name, level } => {
			let i = find_identity(ids, &name)?;
			eprintln!("raising \"{}\" from level {} to {level}…", i.name, i.level.unwrap_or(0));
			println!("level {}", ids.raise_level(i.id, level)?);
		}
	}
	Ok(())
}

/// Which identity to connect with.
enum IdentityChoice {
	Saved(IdentityId),
	/// A key in `<counter>V<key>` format, not saved.
	Given(String),
	/// The first saved one, else the one earlier versions kept in the keychain, else a new
	/// "Default".
	Default,
}

/// The identity's key, and its id if it is a saved one.
fn choose_identity(
	ids: &Identities,
	choice: IdentityChoice,
	default_paths: bool,
) -> Result<(String, Option<IdentityId>)> {
	match choice {
		IdentityChoice::Saved(id) => return Ok((ids.export(id)?, Some(id))),
		IdentityChoice::Given(key) => return Ok((key, None)),
		IdentityChoice::Default => {}
	}
	let saved = match ids.list()?.into_iter().next() {
		Some(i) => i,
		None => {
			let legacy = default_paths
				.then(|| teas_store::default_secret_store().get(&LEGACY_IDENTITY).ok().flatten())
				.flatten();
			match legacy {
				Some(key) => ids.import("Default", &key)?,
				None => {
					eprintln!("[identity] creating identity \"Default\"");
					ids.create("Default")?
				}
			}
		}
	};
	Ok((ids.export(saved.id)?, Some(saved.id)))
}

/// The open server tabs of `connect`.
struct Tabs {
	open: Vec<ConnectionId>,
	current: Option<ConnectionId>,
	addresses: HashMap<ConnectionId, String>,
	identities: HashMap<ConnectionId, IdentityId>,
	greeted: HashSet<ConnectionId>,
	/// Set once a second tab opens; from then on output names its tab.
	several: bool,
}

impl Tabs {
	/// Output prefix naming the tab, once there has been more than one.
	fn tag(&self, id: ConnectionId) -> String {
		if self.several { format!("[#{}] ", id.0) } else { String::new() }
	}

	fn open(&mut self, client: &Client, resolver: &Resolver, target: &str) -> Result<ConnectionId> {
		let (params, identity_id) = resolver.resolve(target)?;
		let address = params.address.clone();
		let id = client.connect(params);
		self.open.push(id);
		self.several |= self.open.len() > 1;
		self.current = Some(id);
		self.addresses.insert(id, address);
		if let Some(i) = identity_id {
			self.identities.insert(id, i);
		}
		Ok(id)
	}

	fn closed(&mut self, id: ConnectionId) {
		self.open.retain(|t| *t != id);
		if self.current == Some(id) {
			self.current = self.open.first().copied();
		}
	}

	fn disconnect_all(&self, client: &Client) {
		for id in &self.open {
			client.dispatch(Action::Disconnect { connection: *id, message: None });
		}
	}
}

async fn connect(paths: Paths, resolver: Resolver, opts: ConnectOpts) -> Result<()> {
	let db = Arc::new(Mutex::new(Database::open(&paths.database_file())?));
	let settings = Settings::load(&paths.settings_file())?;

	let mut config = ClientConfig { store: Some(db), ..Default::default() };
	let mut headless = None;
	let _engine = if opts.tone.is_some() || opts.listen {
		let (audio, rx) = headless::HeadlessAudio::start(opts.tone, opts.bursts)?;
		config.audio = Some(audio.clone());
		config.audio_packets = opts.tone.is_some().then_some(rx);
		headless = Some(audio.clone());
		Some(audio as Arc<dyn VoiceIo>)
	} else if opts.audio {
		let (tx, rx) = tokio::sync::mpsc::channel(64);
		let engine = AudioEngine::start(
			EngineConfig {
				input_device: settings.audio.input_device.clone(),
				output_device: settings.audio.output_device.clone(),
				capture: opts.mic,
			},
			Box::new(NoopSession),
			tx,
		)
		.context("could not open audio devices (try --no-audio)")?;
		{
			let mut cap = engine.capture();
			cap.set_mode(opts.mode);
			cap.set_noise_suppression(settings.audio.noise_suppression);
			cap.set_gain(settings.audio.input_gain);
		}
		{
			let mut mixer = engine.mixer();
			mixer.set_master_volume(settings.audio.master_volume);
			mixer.set_leveling(settings.audio.even_out_voices);
		}
		let engine: Arc<dyn VoiceIo> = Arc::new(engine);
		config.audio = Some(engine.clone());
		config.audio_packets = Some(rx);
		Some(engine)
	} else {
		None
	};

	let client = Client::new(tokio::runtime::Handle::current(), config);
	let mut events = client.subscribe();
	let mut tabs = Tabs {
		open: Vec::new(),
		current: None,
		addresses: HashMap::new(),
		identities: HashMap::new(),
		greeted: HashSet::new(),
		several: false,
	};
	for target in &opts.targets {
		tabs.open(&client, &resolver, target)?;
	}
	// The first tab is the one typed into; the first connection also carries voice.
	tabs.current = tabs.open.first().copied();
	eprintln!(
		"Type a message and press Enter. Commands: /tree /join <id> [password] /pm <client id> <text>"
	);
	eprintln!("  /server <text> /poke <client id> <text> /mute /unmute /away [msg] /back /quit");
	eprintln!(
		"  /kick <client id> [reason] /kickch <client id> [reason] /ban <client id> <minutes> [reason]"
	);
	eprintln!(
		"  /whisper <client id>… #<channel id>… | off  /tabs /tab <n> /connect <bookmark or address>"
	);
	eprintln!(
		"  /mkch <parent id, 0 for top> <name> /editch <channel id> <setting>=<value> /rmch <channel id> [force]"
	);
	eprintln!("  /desc <text> /cdesc <client id> <text> /avatar <image file> | none");
	eprintln!(
		"  /clients /groups /members sg|cg <id> /mkgroup sg|cg <name> /cpgroup sg|cg <from id> <name> /rngroup sg|cg <id> <name> /rmgroup sg|cg <id> [force]"
	);
	eprintln!(
		"  /sgadd /sgdel <group id> <database id> /setcg <group id> <channel id> <database id>"
	);
	eprintln!(
		"  /permdefs [filter] /perms <target> /setperm <target> <permission> <value> [negated] [skip] [grant] /delperm <target> <permission> [grant]"
	);
	eprintln!(
		"    targets: sg:<id> cg:<id> ch:<id> cl:<database id> cc:<channel id>:<database id>"
	);
	eprintln!("  /bans /unban <ban id> /unbanall");
	eprintln!(
		"  /ls <channel id> [path] /mkdir /rm <channel id> <path> /mv <channel id> <from> <to>"
	);
	eprintln!(
		"  /get <channel id> <path> <local file> /put <channel id> <local file> <path> [overwrite]"
	);
	eprintln!(
		"  /pause /resume /cancel <transfer id>  (/chpw <password> for the channel commands)"
	);

	let mut stdin = BufReader::new(tokio::io::stdin()).lines();
	let mut stdin_open = true;
	let mut names = HashMap::new();
	let deadline = opts.duration.map(|d| tokio::time::Instant::now() + d);
	let mut quitting = false;
	let mut report = opts
		.report
		.filter(|_| headless.is_some())
		.map(|d| tokio::time::interval_at(tokio::time::Instant::now() + d, d));
	let mut last_report = headless::Stats::default();
	loop {
		tokio::select! {
			_ = async { report.as_mut().unwrap().tick().await }, if report.is_some() => {
				let now = headless.as_ref().unwrap().stats();
				let w = now.since(&last_report);
				last_report = now;
				eprintln!(
					"[audio] window {} sent={} voiced={} dropouts={} dropout_frames={} hz={:.0} avg_db={:.1}",
					headless::unix_ms(),
					w.sent_packets,
					w.voiced_frames,
					w.dropouts,
					w.dropout_frames,
					w.estimated_hz(),
					w.average_db(),
				);
			}
			_ = async { tokio::time::sleep_until(deadline.unwrap()).await }, if deadline.is_some() && !quitting => {
				quitting = true;
				tabs.disconnect_all(&client);
			}
			n = events.recv() => {
				let Ok(n) = n else { continue };
				let tag = n.connection().map(|c| tabs.tag(c)).unwrap_or_default();
				match n {
					Notification::Status { connection, status } => {
						eprintln!("{tag}[status] {status:?}");
						match status {
							ConnectionStatus::Disconnected => {
								tabs.closed(connection);
								if tabs.open.is_empty() {
									break;
								}
							}
							ConnectionStatus::Failed { .. } => {
								eprintln!("{tag}Connection failed. /reconnect or /quit.");
							}
							_ => {}
						}
					}
					Notification::Message { chat, message, .. } => {
						let place = match chat {
							ChatKey::Server => "server".to_string(),
							ChatKey::Channel(c) => format!("channel {c}"),
							ChatKey::Private { .. } => "private".to_string(),
						};
						if message.event {
							println!("{tag}[{place}] * {}", message.body);
						} else {
							println!("{tag}[{place}] {}: {}", message.sender_name, message.body);
						}
					}
					Notification::Poke { from_name, text, .. } => {
						println!("{tag}[poke] {from_name}: {text}");
					}
					Notification::Talking { connection, client: c, talking } => {
						// The talker may already have left when "stopped" arrives; remember names.
						if let Some(name) = client.state(connection).and_then(|s| s.clients.get(&c).map(|c| c.name.clone())) {
							names.insert((connection, c), name);
						}
						let name = names.get(&(connection, c)).cloned().unwrap_or_else(|| format!("client {c}"));
						eprintln!("{tag}[voice] {name} {}", if talking { "talking" } else { "stopped" });
					}
					Notification::OwnTalking { talking } => {
						eprintln!("[voice] you {}", if talking { "are talking" } else { "stopped" });
					}
					Notification::CommandFailed { what, error, .. } => {
						eprintln!("{tag}[error] {what}: {error}");
					}
					// Not expected: the CLI always passes an identity.
					Notification::IdentityCreated { uid, .. } => {
						eprintln!("{tag}[identity] created {uid} (not saved)");
					}
					Notification::IdentityUpgraded { connection, export, level } => {
						eprintln!("{tag}[identity] the server required a higher level; raised it to {level}");
						if let Some(id) = tabs.identities.get(&connection)
							&& let Err(e) = resolver.identities.update_from_connection(*id, &export)
						{
							eprintln!("{tag}[identity] could not save it: {e}");
						}
					}
					// Greet once the channel list and our own client are known.
					Notification::State { connection, state }
						if !tabs.greeted.contains(&connection)
							&& state.own_channel().is_some()
							&& !state.channels.is_empty() =>
					{
						tabs.greeted.insert(connection);
						eprintln!("{tag}[server] {}", state.name);
						print_tree(&client, connection, &tag);
						if let Some(text) = &opts.message {
							client.dispatch(Action::SendMessage {
								connection,
								target: MessageTarget::Channel,
								text: text.clone(),
							});
						}
					}
					Notification::FileList { channel, path, files, .. } => match files {
						Ok(files) => {
							println!("[files] #{channel} {path}: {} entries", files.len());
							for f in files {
								if f.is_dir {
									println!("  {}/", f.name);
								} else {
									println!("  {} ({} bytes)", f.name, f.size);
								}
							}
						}
						Err(e) => println!("[files] #{channel} {path}: {e}"),
					},
					Notification::PermissionDefinitions { list, .. } => match list {
						Ok(list) => {
							println!("[permdefs] {} permissions", list.len());
							*PERMISSIONS.lock().unwrap() = list.to_vec();
						}
						Err(e) => println!("[permdefs] {e}"),
					},
					Notification::Permissions { target, values, .. } => match values {
						Ok(values) => {
							println!("[perms] {target:?}: {} set", values.len());
							for v in values {
								println!(
									"  {} = {}{}{}",
									permission_name(v.id),
									v.value,
									if v.negated { " negated" } else { "" },
									if v.skip { " skip" } else { "" }
								);
							}
						}
						Err(e) => println!("[perms] {target:?}: {e}"),
					},
					Notification::GroupMembers { kind, group, members, .. } => match members {
						Ok(members) => {
							println!("[members] {kind:?} {group}: {}", members.len());
							for m in members {
								println!(
									"  {} {} {}{}",
									m.database_id,
									m.name,
									m.uid,
									if m.channel != 0 { format!(" in #{}", m.channel) } else { String::new() }
								);
							}
						}
						Err(e) => println!("[members] {kind:?} {group}: {e}"),
					},
					Notification::Bans { bans, .. } => match bans {
						Ok(bans) => {
							println!("[bans] {}", bans.len());
							let now = std::time::SystemTime::now()
								.duration_since(std::time::UNIX_EPOCH)
								.map_or(0, |d| d.as_secs() as i64);
							for b in bans {
								let ends = match b.remaining(now) {
									None => "permanent".to_string(),
									Some(0) => "ended".to_string(),
									Some(s) => format!("{s} s left"),
								};
								println!(
									"  #{} {:?} uid={:?} ip={:?} name={:?} by {:?}, {ends}, reason {:?}",
									b.id, b.last_nickname, b.uid, b.ip, b.name, b.invoker_name, b.reason
								);
							}
						}
						Err(e) if e.permission_denied => println!("[bans] not allowed: {}", e.message),
						Err(e) => println!("[bans] {}", e.message),
					},
					Notification::FilesChanged { channel, path, .. } => {
						println!("[files] #{channel} {path} changed");
					}
					Notification::Transfer(t) => {
						use teas_client::TransferState as S;
						let what = match &t.state {
							S::Waiting => "waiting".to_string(),
							S::Running => format!("{} of {} bytes", t.done, t.size),
							S::Paused => format!("paused at {} of {} bytes", t.done, t.size),
							S::Done => format!("done, {} bytes", t.size),
							S::Failed(e) => format!("failed at {} bytes: {e}", t.done),
							S::Cancelled => "cancelled".to_string(),
						};
						println!("[transfer {}] {}: {what}", t.id.0, t.remote);
					}
					Notification::State { .. }
					| Notification::Voice(_)
					| Notification::Avatar { .. }
					| Notification::Icon { .. }
					| Notification::LinkPreview { .. }
					| Notification::Sound(_)
					| Notification::Image { .. } => {}
				}
			}
			line = stdin.next_line(), if stdin_open => {
				let Some(line) = line? else {
					stdin_open = false;
					// Without --duration, closing stdin ends the session.
					if deadline.is_none() {
						tabs.disconnect_all(&client);
					}
					continue;
				};
				let line = line.trim();
				let (cmd, rest) = line.split_once(' ').unwrap_or((line, ""));
				match cmd {
					"/tabs" => {
						for id in &tabs.open {
							let mark = if tabs.current == Some(*id) { "*" } else { " " };
							let status = client.status(*id).map(|s| format!("{s:?}")).unwrap_or_default();
							let server = client.state(*id).map(|s| s.name.clone()).unwrap_or_default();
							eprintln!("{mark} #{} {} {server} {status}", id.0, tabs.addresses[id]);
						}
					}
					"/tab" => match rest.parse().map(ConnectionId) {
						Ok(id) if tabs.open.contains(&id) => {
							tabs.current = Some(id);
							eprintln!("typing into #{}", id.0);
						}
						_ => eprintln!("usage: /tab <n>  (numbers are shown by /tabs)"),
					},
					"/connect" if !rest.is_empty() => match tabs.open(&client, &resolver, rest) {
						Ok(id) => eprintln!("opened #{}", id.0),
						Err(e) => eprintln!("[error] {e:#}"),
					},
					"/connect" => eprintln!("usage: /connect <bookmark or address>"),
					_ => match tabs.current {
						Some(id) => handle_line(&client, id, line),
						None => eprintln!("no open tab; /connect <bookmark or address>"),
					},
				}
			}
		}
	}
	if let Some(audio) = headless {
		let s = audio.stats();
		if opts.tone.is_some() {
			eprintln!("[audio] sent {} voice packets", s.sent_packets);
		}
		if opts.listen {
			eprintln!(
				"[audio] received {} frames with audio ({:.1} s), average {:.1} dBFS, peak {:.1} dBFS, pitch about {:.0} Hz, {} dropouts ({} frames)",
				s.voiced_frames,
				s.voiced_frames as f32 * 0.02,
				s.average_db(),
				s.peak_db,
				s.estimated_hz(),
				s.dropouts,
				s.dropout_frames
			);
		}
	}
	Ok(())
}

fn handle_line(client: &Client, id: ConnectionId, line: &str) {
	let (cmd, rest) = line.split_once(' ').unwrap_or((line, ""));
	if let Some(action) = perm_command(client, id, cmd, rest) {
		return match action {
			Ok(action) => client.dispatch(action),
			Err(usage) if usage.is_empty() => {}
			Err(usage) => eprintln!("{usage}"),
		};
	}
	if let Some(action) = file_command(client, id, cmd, rest) {
		return match action {
			Ok(action) => client.dispatch(action),
			Err(usage) => eprintln!("{usage}"),
		};
	}
	let action = match cmd {
		"" => return,
		"/quit" => Action::Disconnect { connection: id, message: Some(rest.to_string()) },
		"/reconnect" => Action::Reconnect { connection: id },
		"/tree" => return print_tree(client, id, ""),
		"/join" => {
			let (channel, password) = rest.split_once(' ').unwrap_or((rest, ""));
			match channel.parse() {
				Ok(channel) => Action::SwitchChannel {
					connection: id,
					channel,
					password: (!password.is_empty()).then(|| password.to_string()),
				},
				Err(_) => {
					return eprintln!(
						"usage: /join <channel id> [password]  (ids are shown by /tree)"
					);
				}
			}
		}
		"/pm" | "/poke" => {
			let Some((target, text)) = rest.split_once(' ') else {
				return eprintln!("usage: {cmd} <client id> <text>");
			};
			let Ok(target) = target.parse() else { return eprintln!("bad client id") };
			if cmd == "/pm" {
				Action::SendMessage {
					connection: id,
					target: MessageTarget::Client(target),
					text: text.into(),
				}
			} else {
				Action::Poke { connection: id, client: target, text: text.into() }
			}
		}
		"/kick" | "/kickch" => {
			let (target, reason) = rest.split_once(' ').unwrap_or((rest, ""));
			let Ok(target) = target.parse() else {
				return eprintln!("usage: {cmd} <client id> [reason]");
			};
			Action::Kick {
				connection: id,
				client: target,
				from_server: cmd == "/kick",
				reason: (!reason.is_empty()).then(|| reason.to_string()),
			}
		}
		"/ban" => {
			let mut words = rest.splitn(3, ' ');
			let usage = "usage: /ban <client id> <minutes, 0 for permanent> [reason]";
			let (Some(Ok(target)), Some(Ok(minutes))) =
				(words.next().map(str::parse), words.next().map(str::parse::<u64>))
			else {
				return eprintln!("{usage}");
			};
			Action::Ban {
				connection: id,
				client: target,
				duration: (minutes > 0).then(|| std::time::Duration::from_secs(minutes * 60)),
				reason: words.next().map(str::to_string),
			}
		}
		"/mkch" => {
			let Some((Ok(parent), name)) =
				rest.split_once(' ').map(|(p, n)| (p.parse::<u64>(), n.trim()))
			else {
				return eprintln!("usage: /mkch <parent id, 0 for top> <name>");
			};
			Action::CreateChannel {
				connection: id,
				parent,
				after: None,
				properties: ChannelProperties { name: Some(name.into()), ..Default::default() },
			}
		}
		"/editch" => {
			let usage = "usage: /editch <channel id> <setting>=<value>, settings: name topic \
				description password lifetime=permanent|semi|temporary max=<n>|unlimited \
				quality=0..10 talkpower=<n> default";
			let Some((Ok(channel), setting)) =
				rest.split_once(' ').map(|(c, s)| (c.parse::<u64>(), s))
			else {
				return eprintln!("{usage}");
			};
			match channel_setting(setting) {
				Ok(properties) => Action::EditChannel { connection: id, channel, properties },
				Err(e) => return eprintln!("{e}\n{usage}"),
			}
		}
		"/rmch" => {
			let (channel, force) = rest.split_once(' ').unwrap_or((rest, ""));
			let Ok(channel) = channel.parse() else {
				return eprintln!("usage: /rmch <channel id> [force]");
			};
			Action::DeleteChannel { connection: id, channel, force: force == "force" }
		}
		"/desc" => {
			Action::SetDescription { connection: id, client: None, description: rest.into() }
		}
		"/cdesc" => {
			let (target, text) = rest.split_once(' ').unwrap_or((rest, ""));
			let Ok(target) = target.parse() else {
				return eprintln!("usage: /cdesc <client id> <text>");
			};
			Action::SetDescription {
				connection: id,
				client: Some(target),
				description: text.into(),
			}
		}
		"/avatar" if rest == "none" => Action::SetAvatar { connection: id, image: None },
		"/avatar" if !rest.is_empty() => match std::fs::read(rest) {
			Ok(data) => Action::SetAvatar { connection: id, image: Some(data.into()) },
			Err(e) => return eprintln!("cannot read {rest}: {e}"),
		},
		"/avatar" => return eprintln!("usage: /avatar <image file> | none"),
		"/server" if !rest.is_empty() => {
			Action::SendMessage { connection: id, target: MessageTarget::Server, text: rest.into() }
		}
		"/server" => return eprintln!("usage: /server <text>"),
		"/whisper" => match parse_whisper(rest) {
			Ok(target) => Action::SetWhisper(target),
			Err(e) => return eprintln!("{e}"),
		},
		"/mute" => Action::SetInputMuted(true),
		"/unmute" => Action::SetInputMuted(false),
		"/away" => Action::SetAway {
			connection: id,
			message: Some(if rest.is_empty() { "away".into() } else { rest.into() }),
		},
		"/back" => Action::SetAway { connection: id, message: None },
		_ if cmd.starts_with('/') => return eprintln!("unknown command {cmd}"),
		_ => Action::SendMessage {
			connection: id,
			target: MessageTarget::Channel,
			text: line.into(),
		},
	};
	client.dispatch(action);
}

/// The permissions of the server, once listed (`/permdefs`), to name them.
static PERMISSIONS: Mutex<Vec<teas_client::PermissionDef>> = Mutex::new(Vec::new());

fn parse_target(s: &str) -> Option<PermissionTarget> {
	let (kind, rest) = s.split_once(':')?;
	Some(match kind {
		"sg" => PermissionTarget::ServerGroup(rest.parse().ok()?),
		"cg" => PermissionTarget::ChannelGroup(rest.parse().ok()?),
		"ch" => PermissionTarget::Channel(rest.parse().ok()?),
		"cl" => PermissionTarget::Client(rest.parse().ok()?),
		"cc" => {
			let (channel, client) = rest.split_once(':')?;
			PermissionTarget::ChannelClient {
				channel: channel.parse().ok()?,
				client: client.parse().ok()?,
			}
		}
		_ => return None,
	})
}

fn parse_kind(s: &str) -> Option<GroupKind> {
	match s {
		"sg" => Some(GroupKind::Server),
		"cg" => Some(GroupKind::Channel),
		_ => None,
	}
}

/// A permission by number or by name (names need `/permdefs` first).
fn parse_permission(s: &str) -> Option<u32> {
	s.parse()
		.ok()
		.or_else(|| PERMISSIONS.lock().unwrap().iter().find(|p| p.name == s).map(|p| p.id))
}

fn permission_name(id: u32) -> String {
	let base = id & !teas_client::GRANT;
	let name = PERMISSIONS
		.lock()
		.unwrap()
		.iter()
		.find(|p| p.id == base)
		.map(|p| p.name.clone())
		.unwrap_or_else(|| format!("#{base}"));
	if id & teas_client::GRANT != 0 { format!("{name} (grant)") } else { name }
}

/// Group and permission commands; `None` when `cmd` is not one of them.
fn perm_command(
	client: &Client,
	connection: ConnectionId,
	cmd: &str,
	rest: &str,
) -> Option<Result<Action, String>> {
	let words: Vec<&str> = rest.split_whitespace().collect();
	let num = |i: usize| words.get(i).and_then(|w| w.parse::<u64>().ok());
	let kind = || words.first().and_then(|w| parse_kind(w));
	let action = match cmd {
		"/groups" => {
			let Some(state) = client.state(connection) else {
				return Some(Err("not connected".into()));
			};
			for (label, groups) in
				[("server", &state.server_groups), ("channel", &state.channel_groups)]
			{
				let mut groups: Vec<_> = groups.iter().collect();
				groups.sort_by_key(|(id, g)| (g.sort_id, **id));
				for (id, g) in groups {
					println!(
						"[group] {label} {id} {} ({:?}{})",
						g.name,
						g.kind,
						if g.permanent { "" } else { ", temporary" }
					);
				}
			}
			return Some(Err(String::new()));
		}
		"/clients" => {
			let Some(state) = client.state(connection) else {
				return Some(Err("not connected".into()));
			};
			let mut clients: Vec<_> = state.clients.values().collect();
			clients.sort_by_key(|c| c.id);
			for c in clients {
				println!(
					"[client] {} db {} {} groups {:?} channel group {}",
					c.id, c.database_id, c.name, c.server_groups, c.channel_group
				);
			}
			return Some(Err(String::new()));
		}
		"/members" => match (kind(), num(1)) {
			(Some(kind), Some(group)) => Ok(Action::ListGroupMembers { connection, kind, group }),
			_ => Err("usage: /members sg|cg <group id>"),
		},
		"/mkgroup" => match (kind(), rest.split_once(' ')) {
			(Some(kind), Some((_, name))) if !name.trim().is_empty() => Ok(Action::CreateGroup {
				connection,
				kind,
				name: name.trim().into(),
				copy_from: None,
			}),
			_ => Err("usage: /mkgroup sg|cg <name>"),
		},
		"/cpgroup" => match (kind(), num(1), words.get(2..).map(|w| w.join(" "))) {
			(Some(kind), Some(from), Some(name)) if !name.is_empty() => {
				Ok(Action::CreateGroup { connection, kind, name, copy_from: Some(from) })
			}
			_ => Err("usage: /cpgroup sg|cg <from id> <name>"),
		},
		"/rngroup" => match (kind(), num(1), words.get(2..).map(|w| w.join(" "))) {
			(Some(kind), Some(group), Some(name)) if !name.is_empty() => {
				Ok(Action::RenameGroup { connection, kind, group, name })
			}
			_ => Err("usage: /rngroup sg|cg <id> <name>"),
		},
		"/rmgroup" => match (kind(), num(1)) {
			(Some(kind), Some(group)) => Ok(Action::DeleteGroup {
				connection,
				kind,
				group,
				force: words.get(2) == Some(&"force"),
			}),
			_ => Err("usage: /rmgroup sg|cg <id> [force]"),
		},
		"/sgadd" | "/sgdel" => match (num(0), num(1)) {
			(Some(group), Some(client)) if cmd == "/sgadd" => {
				Ok(Action::AddToServerGroup { connection, group, client })
			}
			(Some(group), Some(client)) => {
				Ok(Action::RemoveFromServerGroup { connection, group, client })
			}
			_ => Err("usage: /sgadd|/sgdel <group id> <database id>"),
		},
		"/setcg" => match (num(0), num(1), num(2)) {
			(Some(group), Some(channel), Some(client)) => {
				Ok(Action::SetChannelGroup { connection, group, channel, client })
			}
			_ => Err("usage: /setcg <group id> <channel id> <database id>"),
		},
		"/permdefs" => Ok(Action::ListPermissionDefinitions { connection }),
		"/bans" => Ok(Action::ListBans { connection }),
		"/unban" => match num(0).and_then(|b| u32::try_from(b).ok()) {
			Some(ban) => Ok(Action::RemoveBan { connection, ban }),
			None => Err("usage: /unban <ban id>"),
		},
		"/unbanall" => Ok(Action::RemoveAllBans { connection }),
		"/perms" => match words.first().and_then(|w| parse_target(w)) {
			Some(target) => Ok(Action::ListPermissions { connection, target }),
			None => Err("usage: /perms <target>"),
		},
		"/setperm" => {
			let target = words.first().and_then(|w| parse_target(w));
			let id = words.get(1).and_then(|w| parse_permission(w));
			let value = words.get(2).and_then(|w| w.parse::<i32>().ok());
			let flag = |f: &str| words.iter().skip(3).any(|w| *w == f);
			match (target, id, value) {
				(Some(target), Some(id), Some(value)) => Ok(Action::SetPermission {
					connection,
					target,
					value: PermissionValue {
						id: if flag("grant") { id | teas_client::GRANT } else { id },
						value,
						negated: flag("negated"),
						skip: flag("skip"),
					},
				}),
				_ => Err(
					"usage: /setperm <target> <permission id or name> <value> [negated] [skip] [grant]",
				),
			}
		}
		"/delperm" => {
			let target = words.first().and_then(|w| parse_target(w));
			let id = words.get(1).and_then(|w| parse_permission(w));
			let grant = words.get(2) == Some(&"grant");
			match (target, id) {
				(Some(target), Some(id)) => Ok(Action::RemovePermission {
					connection,
					target,
					id: if grant { id | teas_client::GRANT } else { id },
				}),
				_ => Err("usage: /delperm <target> <permission id or name> [grant]"),
			}
		}
		_ => return None,
	};
	Some(action.map_err(str::to_string))
}

/// The channel password used by the file commands (`/chpw`).
static CHANNEL_PASSWORD: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// `/ls`, `/get` and the other file commands; `None` when `cmd` is not one of them.
fn file_command(
	client: &Client,
	connection: ConnectionId,
	cmd: &str,
	rest: &str,
) -> Option<Result<Action, String>> {
	let password = CHANNEL_PASSWORD.lock().unwrap().clone();
	let words: Vec<&str> = rest.split_whitespace().collect();
	let channel = || words.first().and_then(|w| w.parse::<u64>().ok());
	let transfer = || words.first().and_then(|w| w.parse().ok()).map(teas_client::TransferId);
	let action = match cmd {
		"/chpw" => {
			let pw = (!rest.is_empty()).then(|| rest.to_string());
			*CHANNEL_PASSWORD.lock().unwrap() = pw;
			return Some(Err("channel password set for the file commands".into()));
		}
		"/ls" => channel()
			.map(|channel| Action::ListFiles {
				connection,
				channel,
				path: words.get(1).unwrap_or(&"/").to_string(),
				password,
			})
			.ok_or("usage: /ls <channel id> [path]"),
		"/mkdir" => match (channel(), words.get(1)) {
			(Some(channel), Some(path)) => {
				Ok(Action::CreateFolder { connection, channel, path: path.to_string(), password })
			}
			_ => Err("usage: /mkdir <channel id> <path>"),
		},
		"/rm" => match (channel(), words.get(1)) {
			(Some(channel), Some(path)) => {
				Ok(Action::DeleteFile { connection, channel, path: path.to_string(), password })
			}
			_ => Err("usage: /rm <channel id> <path>"),
		},
		"/mv" => match (channel(), words.get(1), words.get(2)) {
			(Some(channel), Some(from), Some(to)) => Ok(Action::RenameFile {
				connection,
				channel,
				from: from.to_string(),
				to: to.to_string(),
				password,
			}),
			_ => Err("usage: /mv <channel id> <from> <to>"),
		},
		"/get" => match (channel(), words.get(1), words.get(2)) {
			(Some(channel), Some(path), Some(to)) => Ok(Action::Download {
				connection,
				id: client.new_transfer_id(),
				channel,
				path: path.to_string(),
				password,
				to: to.into(),
				size: 0,
			}),
			_ => Err("usage: /get <channel id> <path> <local file>"),
		},
		"/put" => match (channel(), words.get(1), words.get(2)) {
			(Some(channel), Some(from), Some(path)) => Ok(Action::Upload {
				connection,
				id: client.new_transfer_id(),
				channel,
				path: path.to_string(),
				password,
				from: from.into(),
				overwrite: words.get(3) == Some(&"overwrite"),
			}),
			_ => Err("usage: /put <channel id> <local file> <path> [overwrite]"),
		},
		"/pause" => transfer()
			.map(|id| Action::PauseTransfer { connection, id })
			.ok_or("usage: /pause <transfer id>"),
		"/resume" => transfer()
			.map(|id| Action::ResumeTransfer { connection, id })
			.ok_or("usage: /resume <transfer id>"),
		"/cancel" => transfer()
			.map(|id| Action::CancelTransfer { connection, id })
			.ok_or("usage: /cancel <transfer id>"),
		_ => return None,
	};
	Some(action.map_err(str::to_string))
}

/// One `setting=value` of `/editch`.
fn channel_setting(setting: &str) -> Result<ChannelProperties, String> {
	let (key, value) = setting.split_once('=').unwrap_or((setting, ""));
	let value = value.trim().to_string();
	let number = |v: &str| v.parse::<i64>().map_err(|_| format!("{key} needs a number"));
	let mut p = ChannelProperties::default();
	match key {
		"name" => p.name = Some(value),
		"topic" => p.topic = Some(value),
		"description" => p.description = Some(value),
		"password" => p.password = Some(value),
		"lifetime" => {
			p.lifetime = Some(match value.as_str() {
				"permanent" => ChannelLifetime::Permanent,
				"semi" => ChannelLifetime::SemiPermanent,
				"temporary" => ChannelLifetime::Temporary,
				_ => return Err("lifetime is permanent, semi or temporary".into()),
			})
		}
		"max" if value == "unlimited" => p.max_clients = Some(None),
		"max" => p.max_clients = Some(Some(number(&value)?.max(0) as u32)),
		"quality" => p.codec_quality = Some(number(&value)?.clamp(0, 10) as u8),
		"talkpower" => p.needed_talk_power = Some(number(&value)? as i32),
		"default" => p.is_default = Some(true),
		_ => return Err(format!("unknown setting {key}")),
	}
	Ok(p)
}

/// `/whisper 12 15 #3`: clients 12 and 15 and channel 3; `/whisper off` or no targets stops.
fn parse_whisper(rest: &str) -> Result<Option<teas_audio::WhisperTarget>, String> {
	let usage = "usage: /whisper <client id>… #<channel id>…  or  /whisper off";
	if rest.is_empty() || rest == "off" {
		return Ok(None);
	}
	let mut target = teas_audio::WhisperTarget::default();
	for word in rest.split_whitespace() {
		match word.strip_prefix('#') {
			Some(ch) => target.channels.push(ch.parse().map_err(|_| usage)?),
			None => target.clients.push(word.parse().map_err(|_| usage)?),
		}
	}
	Ok(Some(target))
}

fn print_tree(client: &Client, id: ConnectionId, tag: &str) {
	let Some(state) = client.state(id) else { return };
	for row in state.tree_rows(|_| false) {
		match row {
			TreeRow::Channel { id, depth } => {
				let ch = &state.channels[&id];
				eprintln!("{tag}{}# {} [{}]", "  ".repeat(depth), ch.name, ch.id);
			}
			TreeRow::Client { id, depth } => {
				let c = &state.clients[&id];
				let me = if id == state.own_client { " (you)" } else { "" };
				eprintln!("{tag}{}- {} [{}]{me}", "  ".repeat(depth), c.name, c.id);
			}
		}
	}
}
