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

/// The session for this platform: [`IosSession`] on iOS, [`NoopSession`] elsewhere.
pub fn platform_session() -> Box<dyn AudioSession> {
	#[cfg(target_os = "ios")]
	return Box::new(IosSession);
	#[cfg(not(target_os = "ios"))]
	Box::new(NoopSession)
}

/// iOS: play and record in voice-chat mode, so the microphone can open, the system's
/// echo cancellation runs and audio goes to the speaker (or a Bluetooth headset) rather
/// than the earpiece. Without a category that allows recording, opening the input fails.
#[cfg(target_os = "ios")]
#[derive(Debug, Default)]
pub struct IosSession;

// The one exception to the workspace's `unsafe_code = "deny"`: AVAudioSession has no safe
// Rust wrapper, so its setters are called through objc2's bindings. iOS only.
#[cfg(target_os = "ios")]
#[expect(unsafe_code, reason = "AVAudioSession is only reachable through objc2's unsafe bindings")]
impl AudioSession for IosSession {
	fn activate(&mut self) -> crate::Result<()> {
		use objc2_avf_audio::{
			AVAudioSession, AVAudioSessionCategoryOptions, AVAudioSessionCategoryPlayAndRecord,
			AVAudioSessionModeVoiceChat,
		};
		let fail = |what: &str, e: &dyn std::fmt::Debug| {
			crate::Error::Device(format!("audio session: {what}: {e:?}"))
		};
		// SAFETY: the shared session is a process-wide singleton; these are its documented
		// setters, called before any stream is opened.
		unsafe {
			let session = AVAudioSession::sharedInstance();
			let (Some(category), Some(mode)) =
				(AVAudioSessionCategoryPlayAndRecord, AVAudioSessionModeVoiceChat)
			else {
				return Err(crate::Error::Device("audio session constants missing".into()));
			};
			session
				.setCategory_mode_options_error(
					category,
					mode,
					AVAudioSessionCategoryOptions::DefaultToSpeaker
						| AVAudioSessionCategoryOptions::AllowBluetoothHFP,
				)
				.map_err(|e| fail("category", &e))?;
			// Opus runs at 48 kHz; the hardware may still pick another rate.
			if let Err(e) = session.setPreferredSampleRate_error(crate::SAMPLE_RATE as f64) {
				tracing::warn!(?e, "cannot prefer 48 kHz");
			}
			session.setActive_error(true).map_err(|e| fail("activate", &e))?;
			tracing::info!(
				sample_rate = session.sampleRate(),
				input_available = session.isInputAvailable(),
				input_channels = session.inputNumberOfChannels(),
				input_gain = session.inputGain(),
				input_muted = objc2_avf_audio::AVAudioApplication::sharedInstance().isInputMuted(),
				category = ?session.category(),
				mode = ?session.mode(),
				route = ?session.currentRoute(),
				"audio session active"
			);
		}
		Ok(())
	}

	fn deactivate(&mut self) {
		use objc2_avf_audio::{AVAudioSession, AVAudioSessionSetActiveOptions};
		// SAFETY: as above. NotifyOthersOnDeactivation lets iOS / CarPlay resume music or
		// podcasts automatically once voice chat ends.
		unsafe {
			let _ = AVAudioSession::sharedInstance().setActive_withOptions_error(
				false,
				AVAudioSessionSetActiveOptions::NotifyOthersOnDeactivation,
			);
		}
	}

	/// Without access iOS still opens the input but delivers silence, so ask first. The
	/// system shows its prompt on the main thread; this runs on the audio thread and waits.
	fn request_microphone(&mut self) -> bool {
		use objc2_avf_audio::{AVAudioApplication, AVAudioApplicationRecordPermission};
		// SAFETY: the shared application object is a process-wide singleton; asking for
		// record permission is its documented use, and the block only sends on a channel.
		unsafe {
			let permission = AVAudioApplication::sharedInstance().recordPermission();
			tracing::info!(?permission, "microphone permission");
			match permission {
				AVAudioApplicationRecordPermission::Granted => return true,
				AVAudioApplicationRecordPermission::Denied => {
					tracing::warn!("microphone access is denied");
					return false;
				}
				_ => {}
			}
			let (tx, rx) = std::sync::mpsc::channel();
			let answer = block2::RcBlock::new(move |granted: objc2::runtime::Bool| {
				let _ = tx.send(granted.as_bool());
			});
			AVAudioApplication::requestRecordPermissionWithCompletionHandler(&answer);
			let granted = rx.recv().unwrap_or(false);
			tracing::info!(granted, "asked for microphone access");
			granted
		}
	}
}
