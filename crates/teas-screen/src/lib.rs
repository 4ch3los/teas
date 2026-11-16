//! Screen sharing through [Screego](https://screego.net) servers, without a browser.
//!
//! Screego pairs everyone who shares with everyone who watches over its WebSocket
//! ([`signal`]); video then flows directly between them over WebRTC. Teas speaks H.264 only
//! (decoded and encoded with openh264), which every browser offers.
//!
//! - [`watch`] joins a room and decodes every shared screen to RGBA frames.
//! - [`share`] shares a screen ([`capture`]: ScreenCaptureKit on macOS, xcap on Windows
//!   and Linux), or a moving test pattern for testing without one.
//!
//! Desktop only for now (see `Cargo.toml`); on phones [`watch`] fails with a message.

#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub mod capture;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
mod decode;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
mod encode;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub mod host;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
mod peer;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
mod picture;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub mod signal;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub mod viewer;

#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub use capture::{AVAILABLE as CAN_SHARE, SourceInfo, Target, sources, thumbnails};
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub use decode::Frame;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub use host::{Host, HostEvent, HostOptions, Source, share, share_screen, share_test_pattern};
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub use signal::{Mode, RoomUser};
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub use viewer::{Viewer, ViewerEvent, watch};

#[cfg(any(target_os = "ios", target_os = "android"))]
mod phone;
#[cfg(any(target_os = "ios", target_os = "android"))]
pub use phone::{
	CAN_SHARE, Frame, Host, HostEvent, RoomUser, SourceInfo, Target, Viewer, ViewerEvent,
	share_screen, sources, thumbnails, watch,
};
