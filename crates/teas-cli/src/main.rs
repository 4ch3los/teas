//! `teas-cli`: a headless Teas client.
//!
//! Phase 0 protocol prototype: connect, join a channel, send a message and play received
//! audio (and send the microphone) through the same crates the app uses.
//!
//! ```text
//! teas-cli connect localhost --nickname bot --channel "Lobby" --message "hello"
//! teas-cli devices
//! teas-cli identity
//! teas-cli search "some words"
//! ```

mod headless;

use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use teas_audio::{AudioEngine, EngineConfig, NoopSession, TransmitMode};
use teas_client::{
	Action, ChatKey, Client, ClientConfig, ConnectParams, ConnectionStatus, MessageTarget,
	Notification, TreeRow, VoiceIo,
};
use teas_store::{Database, Paths, Settings};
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

#[derive(Subcommand)]
enum Command {
	/// Connect to a server and chat on stdin.
	Connect {
		/// Server address, e.g. `localhost` or `ts.example.com:9987`.
		address: String,
		#[arg(short, long, default_value = "teas-cli")]
		nickname: String,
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
		/// Identity in `<counter>V<key>` format. Default: the one saved by an earlier run.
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
		/// Decode received voice and report what arrived, without speakers (no devices).
		#[arg(long)]
		listen: bool,
		/// Disconnect after this many seconds; stdin is then optional.
		#[arg(long)]
		duration: Option<u64>,
		/// Log commands (-v), packets (-vv), UDP packets (-vvv).
		#[arg(short, long, action = clap::ArgAction::Count)]
		verbose: u8,
	},
	/// List audio devices.
	Devices,
	/// Create a new identity and print it.
	Identity,
	/// Search the local message history.
	Search { query: String },
}

fn main() -> Result<()> {
	tracing_subscriber::fmt()
		.with_env_filter(
			tracing_subscriber::EnvFilter::try_from_default_env()
				.unwrap_or_else(|_| "warn,teas=info".into()),
		)
		.with_writer(std::io::stderr)
		.init();

	let cli = Cli::parse();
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
		Command::Identity => {
			let (export, uid) = teas_client::create_identity();
			println!("uid:      {uid}\nidentity: {export}");
			Ok(())
		}
		Command::Search { query } => {
			let db = Database::open(&paths.database_file())?;
			for hit in db.search_messages(&query, 50)? {
				println!("{}  {}: {}", hit.message.sent_at, hit.message.sender_name, hit.snippet);
			}
			Ok(())
		}
		Command::Connect {
			address,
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
			listen,
			duration,
			verbose,
		} => {
			let rt = tokio::runtime::Runtime::new()?;
			let opts = ConnectOpts {
				params: ConnectParams {
					address,
					nickname,
					identity,
					server_password,
					default_channel: channel,
					default_channel_password: channel_password,
					verbose,
				},
				message,
				audio: !no_audio,
				mic: !no_mic,
				tone,
				listen,
				duration: duration.map(std::time::Duration::from_secs),
				mode: if continuous {
					TransmitMode::Continuous
				} else {
					TransmitMode::VoiceActivation { threshold_db: vad }
				},
			};
			rt.block_on(connect(paths, opts))
		}
	}
}

struct ConnectOpts {
	params: ConnectParams,
	message: Option<String>,
	audio: bool,
	mic: bool,
	mode: TransmitMode,
	tone: Option<f32>,
	listen: bool,
	duration: Option<std::time::Duration>,
}

/// Where the CLI keeps the identity it created, so later runs reuse it.
const IDENTITY_SECRET: teas_store::SecretKey = teas_store::SecretKey::Identity(0);

async fn connect(paths: Paths, mut opts: ConnectOpts) -> Result<()> {
	let db = Arc::new(Mutex::new(Database::open(&paths.database_file())?));
	let settings = Settings::load(&paths.settings_file())?;
	let secrets = teas_store::default_secret_store();
	if opts.params.identity.is_none() {
		opts.params.identity = secrets.get(&IDENTITY_SECRET).ok().flatten();
	}

	let mut config = ClientConfig { store: Some(db), ..Default::default() };
	let mut headless = None;
	let _engine = if opts.tone.is_some() || opts.listen {
		let (audio, rx) = headless::HeadlessAudio::start(opts.tone)?;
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
		engine.mixer().set_master_volume(settings.audio.master_volume);
		let engine: Arc<dyn VoiceIo> = Arc::new(engine);
		config.audio = Some(engine.clone());
		config.audio_packets = Some(rx);
		Some(engine)
	} else {
		None
	};

	let client = Client::new(tokio::runtime::Handle::current(), config);
	let mut events = client.subscribe();
	let id = client.connect(opts.params.clone());
	eprintln!("Type a message and press Enter. Commands: /tree /join <id> /pm <client id> <text>");
	eprintln!("  /poke <client id> <text> /mute /unmute /away [msg] /back /quit");

	let mut stdin = BufReader::new(tokio::io::stdin()).lines();
	let mut stdin_open = true;
	let mut greeted = false;
	let mut names = std::collections::HashMap::new();
	let deadline = opts.duration.map(|d| tokio::time::Instant::now() + d);
	let mut quitting = false;
	loop {
		tokio::select! {
			_ = async { tokio::time::sleep_until(deadline.unwrap()).await }, if deadline.is_some() && !quitting => {
				quitting = true;
				client.dispatch(Action::Disconnect { connection: id, message: None });
			}
			n = events.recv() => {
				let Ok(n) = n else { continue };
				match n {
					Notification::Status { status, .. } => {
						eprintln!("[status] {status:?}");
						match status {
							ConnectionStatus::Disconnected => break,
							ConnectionStatus::Failed { .. } => {
								eprintln!("Connection failed. /reconnect or /quit.");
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
						println!("[{place}] {}: {}", message.sender_name, message.body);
					}
					Notification::Poke { from_name, text, .. } => {
						println!("[poke] {from_name}: {text}");
					}
					Notification::Talking { client: c, talking, .. } => {
						// The talker may already have left when "stopped" arrives; remember names.
						if let Some(name) = client.state(id).and_then(|s| s.clients.get(&c).map(|c| c.name.clone())) {
							names.insert(c, name);
						}
						let name = names.get(&c).cloned().unwrap_or_else(|| format!("client {c}"));
						eprintln!("[voice] {name} {}", if talking { "talking" } else { "stopped" });
					}
					Notification::OwnTalking { talking } => {
						eprintln!("[voice] you {}", if talking { "are talking" } else { "stopped" });
					}
					Notification::CommandFailed { what, error, .. } => {
						eprintln!("[error] {what}: {error}");
					}
					Notification::IdentityCreated { export, uid, .. } => {
						eprintln!("[identity] created {uid}");
						if let Err(e) = secrets.set(&IDENTITY_SECRET, &export) {
							eprintln!("[identity] could not save it: {e}");
						}
					}
					// Greet once the channel list and our own client are known.
					Notification::State { state, .. }
						if !greeted && state.own_channel().is_some() && !state.channels.is_empty() =>
					{
						greeted = true;
						eprintln!("[server] {}", state.name);
						print_tree(&client, id);
						if let Some(text) = opts.message.take() {
							client.dispatch(Action::SendMessage {
								connection: id,
								target: MessageTarget::Channel,
								text,
							});
						}
					}
					Notification::State { .. } | Notification::Voice(_) => {}
				}
			}
			line = stdin.next_line(), if stdin_open => {
				let Some(line) = line? else {
					stdin_open = false;
					// Without --duration, closing stdin ends the session.
					if deadline.is_none() {
						client.dispatch(Action::Disconnect { connection: id, message: None });
					}
					continue;
				};
				handle_line(&client, id, line.trim());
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
				"[audio] received {} frames with audio ({:.1} s), average {:.1} dBFS, peak {:.1} dBFS, pitch about {:.0} Hz",
				s.voiced_frames,
				s.voiced_frames as f32 * 0.02,
				s.average_db(),
				s.peak_db,
				s.estimated_hz()
			);
		}
	}
	Ok(())
}

fn handle_line(client: &Client, id: teas_client::ConnectionId, line: &str) {
	let (cmd, rest) = line.split_once(' ').unwrap_or((line, ""));
	let action = match cmd {
		"" => return,
		"/quit" => Action::Disconnect { connection: id, message: Some(rest.to_string()) },
		"/reconnect" => Action::Reconnect { connection: id },
		"/tree" => return print_tree(client, id),
		"/join" => match rest.parse() {
			Ok(channel) => Action::SwitchChannel { connection: id, channel, password: None },
			Err(_) => return eprintln!("usage: /join <channel id>  (ids are shown by /tree)"),
		},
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

fn print_tree(client: &Client, id: teas_client::ConnectionId) {
	let Some(state) = client.state(id) else { return };
	for row in state.tree_rows(|_| false) {
		match row {
			TreeRow::Channel { id, depth } => {
				let ch = &state.channels[&id];
				eprintln!("{}# {} [{}]", "  ".repeat(depth), ch.name, ch.id);
			}
			TreeRow::Client { id, depth } => {
				let c = &state.clients[&id];
				let me = if id == state.own_client { " (you)" } else { "" };
				eprintln!("{}- {} [{}]{me}", "  ".repeat(depth), c.name, c.id);
			}
		}
	}
}
