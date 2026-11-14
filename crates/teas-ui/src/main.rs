//! The `teas` binary.
//!
//! ```text
//! teas                          start screen: bookmarks, recent servers, quick connect
//! teas --demo                   generated data (phase 0 UI prototype)
//! teas --connect HOST [--nickname NAME] [--channel PATH]
//! teas --no-audio               do not open the microphone and speakers
//! teas --compact                force the mobile layout
//! teas --data-dir DIR           keep the database below DIR
//! ```

use teas_client::ConnectParams;

fn main() -> anyhow::Result<()> {
	tracing_subscriber::fmt()
		.with_env_filter(
			tracing_subscriber::EnvFilter::try_from_default_env()
				.unwrap_or_else(|_| "warn,teas=info".into()),
		)
		.init();

	let mut opts = teas_ui::RunOptions {
		audio: true,
		demo_messages: 10_000,
		demo_tree_rows: 500,
		..Default::default()
	};
	let mut params = ConnectParams::default();
	let mut args = std::env::args().skip(1);
	while let Some(arg) = args.next() {
		let mut value =
			|name: &str| args.next().ok_or_else(|| anyhow::anyhow!("{name} needs a value"));
		match arg.as_str() {
			"--connect" => params.address = value("--connect")?,
			"--nickname" => params.nickname = value("--nickname")?,
			"--channel" => params.default_channel = Some(value("--channel")?),
			"--password" => params.server_password = Some(value("--password")?),
			"--demo" => opts.demo = true,
			// Voice is on by default; `--audio` is kept for old scripts.
			"--audio" => opts.audio = true,
			"--no-audio" => opts.audio = false,
			"--compact" => opts.compact = true,
			"--data-dir" => opts.data_dir = Some(value("--data-dir")?.into()),
			"--messages" => opts.demo_messages = value("--messages")?.parse()?,
			"--tree-rows" => opts.demo_tree_rows = value("--tree-rows")?.parse()?,
			"-h" | "--help" => {
				println!(
					"usage: teas [--demo | --connect HOST [--nickname NAME] [--channel PATH] [--password PW]] [--no-audio] [--compact] [--data-dir DIR]"
				);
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
