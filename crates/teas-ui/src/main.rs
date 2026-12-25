//! The `teas` binary.
//!
//! ```text
//! teas                          start screen: bookmarks, recent servers, quick connect
//! teas --demo                   generated data (phase 0 UI prototype)
//! teas --connect HOST [--nickname NAME] [--channel PATH]
//! teas --no-audio               do not open the microphone and speakers
//! teas --compact                force the mobile layout
//! teas --ios-design             force the mobile layout with the iOS look
//! teas --data-dir DIR           keep the database below DIR
//! teas --version                version, and the commit for preview builds
//! ```

// Release builds on Windows are GUI apps: no console window next to Teas.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use teas_client::ConnectParams;
use teas_ui::VERSION;

fn main() -> anyhow::Result<()> {
	// If relaunched by the auto-updater, wait until the previous process exits before
	// opening audio devices or the database.
	let raw_args: Vec<String> = std::env::args().skip(1).collect();
	for pair in raw_args.windows(2) {
		if pair[0] == "--wait-pid"
			&& let Ok(pid) = pair[1].parse::<u32>()
		{
			teas_client::update::wait_for_pid_exit(pid);
		}
	}
	teas_client::update::cleanup_old_binary();
	let filter = || {
		tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
			"warn,teas=info,rtc=error,rtc_dtls=error,rtc_mdns=error,rtc_ice=error,webrtc=error"
				.into()
		})
	};
	// TEAS_LOG_FILE=path writes the log to a file (relative to $HOME), for devices whose
	// console is out of reach, like an iPhone.
	match std::env::var_os("TEAS_LOG_FILE")
		.map(|p| std::path::Path::new(&std::env::var_os("HOME").unwrap_or_default()).join(p))
	{
		Some(path) => {
			let file = std::fs::File::create(&path)?;
			tracing_subscriber::fmt()
				.with_env_filter(filter())
				.with_ansi(false)
				.with_writer(std::sync::Mutex::new(file))
				.init();
		}
		None => tracing_subscriber::fmt().with_env_filter(filter()).init(),
	}

	tracing::info!(version = VERSION, "starting Teas");

	let mut opts = teas_ui::RunOptions {
		audio: true,
		demo_messages: 10_000,
		demo_tree_rows: 500,
		..Default::default()
	};
	let mut params = ConnectParams::default();
	let mut args = raw_args.into_iter();
	while let Some(arg) = args.next() {
		let mut value =
			|name: &str| args.next().ok_or_else(|| anyhow::anyhow!("{name} needs a value"));
		match arg.as_str() {
			"--connect" => params.address = value("--connect")?,
			"--nickname" => params.nickname = value("--nickname")?,
			"--channel" => params.default_channel = Some(value("--channel")?),
			"--password" => params.server_password = Some(value("--password")?),
			"--wait-pid" => {
				let _ = value("--wait-pid")?;
			}
			"--demo" => opts.demo = true,
			// Voice is on by default; `--audio` is kept for old scripts.
			"--audio" => opts.audio = true,
			"--no-audio" => opts.audio = false,
			"--compact" => opts.compact = true,
			"--ios-design" => {
				opts.compact = true;
				opts.ios_design = true;
			}
			"--data-dir" => opts.data_dir = Some(value("--data-dir")?.into()),
			"--messages" => opts.demo_messages = value("--messages")?.parse()?,
			"--tree-rows" => opts.demo_tree_rows = value("--tree-rows")?.parse()?,
			"-h" | "--help" => {
				println!(
					"usage: teas [--demo | --connect HOST [--nickname NAME] [--channel PATH] [--password PW]] [--no-audio] [--compact] [--ios-design] [--data-dir DIR] [--version]"
				);
				return Ok(());
			}
			"-V" | "--version" => {
				println!("teas {VERSION}");
				return Ok(());
			}
			other => anyhow::bail!("unknown argument {other}"),
		}
	}
	if !params.address.is_empty() {
		opts.connect = Some(params);
	}
	teas_ui::run(opts)
}
