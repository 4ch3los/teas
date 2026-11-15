//! Spoken notifications through the system's voice.
//!
//! macOS and iOS use AVSpeechSynthesizer; Linux the speech-dispatcher command `spd-say`
//! (or `espeak-ng`); Windows the System.Speech voice through PowerShell. The last two need
//! nothing at build time and stay silent when the tool is missing.

/// Speaks lines one after the other. Not `Send` on Apple platforms: keep it on the thread
/// that made it.
pub struct Speaker {
	#[cfg(any(target_os = "macos", target_os = "ios"))]
	synth: objc2::rc::Retained<objc2_avf_audio::AVSpeechSynthesizer>,
	#[cfg(not(any(target_os = "macos", target_os = "ios")))]
	child: std::cell::RefCell<Option<std::process::Child>>,
}

impl Default for Speaker {
	fn default() -> Self {
		Self::new()
	}
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
#[expect(
	unsafe_code,
	reason = "AVSpeechSynthesizer is only reachable through objc2's unsafe bindings"
)]
impl Speaker {
	pub fn new() -> Self {
		// SAFETY: plain constructor of an Objective-C object.
		Self { synth: unsafe { objc2_avf_audio::AVSpeechSynthesizer::new() } }
	}

	/// Say `text` after anything still being said; `volume` 0.0..=1.0.
	pub fn speak(&self, text: &str, volume: f32) {
		if text.trim().is_empty() {
			return;
		}
		let text = objc2_foundation::NSString::from_str(text);
		// SAFETY: the utterance is created, configured and handed over on this thread; the
		// synthesizer keeps it until spoken.
		unsafe {
			let utterance = objc2_avf_audio::AVSpeechUtterance::speechUtteranceWithString(&text);
			utterance.setVolume(volume.clamp(0.0, 1.0));
			self.synth.speakUtterance(&utterance);
		}
	}

	/// Stop talking now.
	pub fn stop(&self) {
		// SAFETY: plain method call on our own object.
		unsafe {
			self.synth.stopSpeakingAtBoundary(objc2_avf_audio::AVSpeechBoundary::Immediate);
		}
	}
}

#[cfg(not(any(target_os = "macos", target_os = "ios")))]
impl Speaker {
	pub fn new() -> Self {
		Self { child: std::cell::RefCell::new(None) }
	}

	/// Say `text`; a line still being said is cut off. `volume` 0.0..=1.0.
	pub fn speak(&self, text: &str, volume: f32) {
		if text.trim().is_empty() {
			return;
		}
		self.stop();
		let child = command(text, volume.clamp(0.0, 1.0)).and_then(|mut c| {
			c.stdin(std::process::Stdio::null())
				.stdout(std::process::Stdio::null())
				.stderr(std::process::Stdio::null())
				.spawn()
				.ok()
		});
		*self.child.borrow_mut() = child;
	}

	pub fn stop(&self) {
		if let Some(mut c) = self.child.borrow_mut().take() {
			let _ = c.kill();
			let _ = c.wait();
		}
	}
}

#[cfg(target_os = "windows")]
fn command(text: &str, volume: f32) -> Option<std::process::Command> {
	// Single quotes are doubled inside a PowerShell string; nothing else is special there.
	let text = text.replace('\'', "''");
	let script = format!(
		"Add-Type -AssemblyName System.Speech; $s = New-Object System.Speech.Synthesis.SpeechSynthesizer; \
		 $s.Volume = {}; $s.Speak('{text}')",
		(volume * 100.0) as u32
	);
	let mut c = std::process::Command::new("powershell");
	c.args(["-NoProfile", "-NonInteractive", "-Command", &script]);
	Some(c)
}

#[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "ios")))]
fn command(text: &str, volume: f32) -> Option<std::process::Command> {
	let on_path = |tool: &str| {
		std::env::var_os("PATH")
			.is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(tool).is_file()))
	};
	if on_path("spd-say") {
		let mut c = std::process::Command::new("spd-say");
		// spd-say's volume runs from -100 to 100.
		c.args(["-w", "-i", &((volume * 200.0) as i32 - 100).to_string(), "--", text]);
		Some(c)
	} else if on_path("espeak-ng") {
		let mut c = std::process::Command::new("espeak-ng");
		c.args(["-a", &((volume * 200.0) as u32).to_string(), "--", text]);
		Some(c)
	} else {
		tracing::debug!("no speech tool (spd-say, espeak-ng) found");
		None
	}
}
