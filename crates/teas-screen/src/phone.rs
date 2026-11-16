//! Phones: the viewer's types without WebRTC (see `Cargo.toml` for why), so front ends
//! build unchanged. [`watch`], [`sources`] and [`share_screen`] always fail.

#[derive(Clone, Debug)]
pub struct Frame {
	pub width: u32,
	pub height: u32,
	pub rgba: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoomUser {
	pub id: String,
	pub name: String,
	pub streaming: bool,
	pub you: bool,
	pub owner: bool,
}

#[derive(Debug)]
pub enum ViewerEvent {
	Room(Vec<RoomUser>),
	StreamStarted { session: String, peer: String },
	Frame { session: String, frame: Frame },
	StreamEnded { session: String, reason: Option<String> },
	Closed(String),
}

/// Phones cannot share their screen yet.
pub const CAN_SHARE: bool = false;

pub struct Viewer;

pub fn watch(
	_runtime: &tokio::runtime::Handle,
	_link: &str,
	_username: &str,
	_on_event: impl Fn(ViewerEvent) + Send + Sync + 'static,
) -> anyhow::Result<Viewer> {
	anyhow::bail!("watching screens is not available on phones yet")
}

#[derive(Debug)]
pub enum HostEvent {
	Room(Vec<RoomUser>),
	ViewerJoined { session: String, peer: String },
	ViewerLeft { session: String },
	Closed(String),
}

pub struct Host;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Target {
	Display(u32),
	Window(u32),
}

#[derive(Clone, Debug)]
pub struct SourceInfo {
	pub target: Target,
	pub name: String,
	pub app: String,
	pub width: u32,
	pub height: u32,
}

pub fn sources() -> anyhow::Result<Vec<SourceInfo>> {
	anyhow::bail!("sharing the screen is not available on phones yet")
}

pub fn thumbnails(
	_targets: &[Target],
	_limit: std::time::Duration,
	_each: impl FnMut(Target, Frame),
) -> anyhow::Result<()> {
	Ok(())
}

pub fn share_screen(
	_runtime: &tokio::runtime::Handle,
	_link: &str,
	_username: &str,
	_target: Option<Target>,
	_on_event: impl Fn(HostEvent) + Send + Sync + 'static,
) -> anyhow::Result<Host> {
	anyhow::bail!("sharing the screen is not available on phones yet")
}
