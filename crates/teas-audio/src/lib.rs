//! Audio for Teas: capture, playback, Opus and voice processing.
//!
//! The pipeline is split into pure, testable parts and the device layer:
//!
//! - [`CaptureProcessor`]: gain, noise suppression, loudness, voice activation,
//!   transmission mode and Opus encoding. Fed with mono 48 kHz samples, emits packets.
//! - [`Mixer`]: per-talker jitter buffers (from `tsclientlib`), per-user and master volume,
//!   and optionally a [`Leveler`] per talker that evens out how loud people are.
//! - [`AudioEngine`]: owns the `cpal` streams on a dedicated thread and connects them to
//!   the two parts above.
//! - [`Cue`] and [`Speaker`]: notification sounds (mixed into playback) and spoken lines.
//! - [`AudioSession`]: hides the platform audio session (iOS categories, route changes,
//!   interruptions) from the pipeline.

mod capture;
mod cue;
mod devices;
mod engine;
mod leveler;
mod mixer;
mod resample;
mod session;
mod speech;
mod watch;

pub use capture::{CaptureProcessor, Level, TransmitMode, WhisperTarget};
pub use cue::{Cue, CueError, Tone, decode as decode_cue};
pub use devices::{DeviceInfo, input_devices, output_devices};
pub use engine::{AudioEngine, EngineConfig};
pub use leveler::Leveler;
pub use mixer::{Mixer, TalkerId};
pub use resample::Resampler;
pub use session::{AudioSession, NoopSession, SessionEvent, platform_session};
pub use speech::Speaker;
pub use tsproto_packets::packets::{InAudioBuf, OutPacket};

/// TeamSpeak uses 48 kHz Opus.
pub const SAMPLE_RATE: u32 = 48_000;
/// 20 ms frames.
pub const FRAME_SAMPLES: usize = SAMPLE_RATE as usize / 50;
/// Maximum Opus frame size (RFC 6716).
pub const MAX_OPUS_FRAME: usize = 1275;

#[derive(Debug, thiserror::Error)]
pub enum Error {
	#[error("no {0} device available")]
	NoDevice(&'static str),
	#[error("audio device error: {0}")]
	Device(String),
	#[error("opus error: {0}")]
	Opus(#[from] audiopus::Error),
	#[error("audio thread stopped")]
	EngineStopped,
}

pub type Result<T, E = Error> = std::result::Result<T, E>;
