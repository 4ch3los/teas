/// Things the platform audio session reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionEvent {
	/// Another app or a phone call took the audio session.
	InterruptionBegan,
	/// The interruption ended; streams may be restarted.
	InterruptionEnded,
	/// Headphones plugged in or removed, Bluetooth connected, and so on.
	RouteChanged,
}

/// The platform audio session.
///
/// On iOS this configures the `AVAudioSession` category (play and record, voice chat mode)
/// and reports interruptions and route changes. Desktop platforms have no such concept and
/// use [`NoopSession`]. The pipeline only ever talks to this trait, so session details do
/// not leak into capture or playback.
pub trait AudioSession: Send {
	/// Called before streams are opened.
	fn activate(&mut self) -> crate::Result<()>;
	/// Called after streams are closed.
	fn deactivate(&mut self);
	/// Ask the user for microphone access if the platform requires it.
	/// Returns whether access is granted.
	fn request_microphone(&mut self) -> bool {
		true
	}
}

/// Session for platforms without an audio session (macOS, Windows, Linux).
#[derive(Debug, Default)]
pub struct NoopSession;

impl AudioSession for NoopSession {
	fn activate(&mut self) -> crate::Result<()> {
		Ok(())
	}
	fn deactivate(&mut self) {}
}
