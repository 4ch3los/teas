//! "Even out voices": a slow automatic gain per talker so quiet and loud people end up
//! about equally loud.
//!
//! This is deliberately not a compressor. It follows each talker's speech level over
//! seconds, not syllables, so the dynamics inside a sentence stay as they are:
//!
//! 1. Each block's RMS is measured before any volume is applied.
//! 2. Blocks below an absolute gate (silence, line noise) or far below the talker's own
//!    level (pauses, breaths) are ignored, so silence is never boosted and the gain holds.
//!    Only if a talker stays far below their old level for [`RELEARN_S`] (they turned their
//!    microphone down) is that counted as their new level.
//! 3. Voiced blocks feed a power average: a plain running mean for the first seconds, so a
//!    new talker is measured quickly, then an exponential average over a few seconds.
//! 4. The gain that brings that average to [`TARGET_DB`] is clamped to
//!    [`MIN_GAIN_DB`]..=[`MAX_GAIN_DB`] and approached at a limited rate in dB per second,
//!    so it never jumps (no clicks) and never pumps with single words.

/// Speech level everyone is brought towards, as the RMS of voiced blocks in dBFS.
pub const TARGET_DB: f32 = -24.0;
/// Blocks quieter than this are not speech.
pub const GATE_DB: f32 = -50.0;
/// Blocks this far below the talker's level are pauses, not speech.
pub const RELATIVE_GATE_DB: f32 = 15.0;
/// Seconds of steady sound below the relative gate after which it counts as speech.
pub const RELEARN_S: f32 = 10.0;
/// The most a quiet talker is raised; more would mostly raise their background noise.
pub const MAX_GAIN_DB: f32 = 12.0;
/// The most a loud talker is lowered.
pub const MIN_GAIN_DB: f32 = -12.0;
/// How fast the gain may rise and fall, in dB per second. Falling is faster, so someone
/// who gets loud is tamed sooner than someone quiet is raised.
const RISE_DB_PER_S: f32 = 6.0;
const FALL_DB_PER_S: f32 = 12.0;
/// Time constant of the level average once settled, in seconds of speech.
const AVERAGE_S: f32 = 3.0;

/// Leveling state of one talker. Kept across talk spurts, so the gain a talker needs is
/// remembered between sentences.
#[derive(Clone, Debug, Default)]
pub struct Leveler {
	/// Average power of voiced blocks; `None` until the talker has said something.
	power: Option<f32>,
	/// Seconds of speech measured so far (capped once the average has settled).
	voiced_s: f32,
	gain_db: f32,
	/// Seconds of blocks caught by the relative gate (but not the absolute one) in a row.
	below_s: f32,
}

fn db(power: f32) -> f32 {
	10.0 * power.max(1e-12).log10()
}

impl Leveler {
	pub fn new() -> Self {
		Self::default()
	}

	/// Measure one block of interleaved audio at 48 kHz and move the gain. Returns the gain
	/// to apply from now on, as a factor.
	pub fn process(&mut self, samples: &[f32], channels: usize) -> f32 {
		let channels = channels.max(1);
		if samples.len() < channels {
			return self.gain();
		}
		let dt = (samples.len() / channels) as f32 / crate::SAMPLE_RATE as f32;
		let power = samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32;
		let level = db(power);
		if level < GATE_DB {
			return self.gain();
		}
		let pause = self.power.is_some_and(|average| level < db(average) - RELATIVE_GATE_DB);
		if pause {
			self.below_s += dt;
			if self.below_s < RELEARN_S {
				return self.gain();
			}
			// Start measuring afresh; the gain itself still moves at its usual rate.
			*self = Self { gain_db: self.gain_db, ..Self::default() };
		} else {
			self.below_s = 0.0;
		}
		self.voiced_s = (self.voiced_s + dt).min(AVERAGE_S);
		// A running mean while young (weight dt / voiced time), then exponential.
		let weight = (dt / self.voiced_s).max(dt / AVERAGE_S).min(1.0);
		let average = match self.power {
			Some(p) => p + (power - p) * weight,
			None => power,
		};
		self.power = Some(average);

		let wanted = (TARGET_DB - db(average)).clamp(MIN_GAIN_DB, MAX_GAIN_DB);
		let step = wanted - self.gain_db;
		let step = step.clamp(-FALL_DB_PER_S * dt, RISE_DB_PER_S * dt);
		self.gain_db += step;
		self.gain()
	}

	/// The current gain as a factor.
	pub fn gain(&self) -> f32 {
		10f32.powf(self.gain_db / 20.0)
	}

	/// The current gain in dB.
	pub fn gain_db(&self) -> f32 {
		self.gain_db
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	/// 10 ms of a stereo 220 Hz tone with the given peak amplitude, starting at sample `t`.
	fn tone(amplitude: f32, t: &mut usize) -> Vec<f32> {
		let mut out = Vec::with_capacity(960);
		for _ in 0..480 {
			let s = amplitude
				* (2.0 * std::f32::consts::PI * 220.0 * *t as f32 / crate::SAMPLE_RATE as f32)
					.sin();
			out.extend([s, s]);
			*t += 1;
		}
		out
	}

	fn rms_db(samples: &[f32]) -> f32 {
		db(samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32)
	}

	/// Feed `seconds` of a tone; returns the output level of the last block in dBFS and
	/// the largest gain change between two blocks, in dB.
	fn run(l: &mut Leveler, amplitude: f32, seconds: f32) -> (f32, f32) {
		let mut t = 0;
		let mut gain = l.gain();
		let mut largest_step = 0f32;
		let mut out = 0.0;
		for _ in 0..(seconds * 100.0) as usize {
			let block = tone(amplitude, &mut t);
			let applied: Vec<f32> = block.iter().map(|s| s * gain).collect();
			out = rms_db(&applied);
			let next = l.process(&block, 2);
			largest_step = largest_step.max((20.0 * (next / gain).log10()).abs());
			gain = next;
		}
		(out, largest_step)
	}

	#[test]
	fn loud_and_quiet_end_up_alike() {
		let (mut loud, mut quiet) = (Leveler::new(), Leveler::new());
		let (loud_out, _) = run(&mut loud, 0.3, 8.0);
		let (quiet_out, _) = run(&mut quiet, 0.04, 8.0);
		// Inputs are about 17.5 dB apart.
		assert!((loud_out - TARGET_DB).abs() < 0.5, "loud talker at {loud_out} dBFS");
		assert!((quiet_out - TARGET_DB).abs() < 0.5, "quiet talker at {quiet_out} dBFS");
		assert!(loud.gain() < 1.0 && quiet.gain() > 1.0);
	}

	#[test]
	fn silence_and_noise_are_not_boosted() {
		let mut l = Leveler::new();
		run(&mut l, 0.0, 5.0);
		assert_eq!(l.gain(), 1.0);
		// Hiss at about -63 dBFS: below the gate.
		run(&mut l, 0.001, 5.0);
		assert_eq!(l.gain(), 1.0);
	}

	#[test]
	fn pauses_hold_the_gain() {
		let mut l = Leveler::new();
		run(&mut l, 0.04, 6.0);
		let settled = l.gain_db();
		// Quiet room tone between sentences, above the absolute gate but well below speech.
		run(&mut l, 0.005, 5.0);
		assert!((l.gain_db() - settled).abs() < 1e-3, "{} vs {settled}", l.gain_db());
	}

	#[test]
	fn a_talker_who_stays_quieter_is_relearned() {
		let mut l = Leveler::new();
		run(&mut l, 0.3, 6.0);
		let loud = l.gain_db();
		// 20 dB quieter for good: held at first, then measured again.
		run(&mut l, 0.03, RELEARN_S - 1.0);
		assert!((l.gain_db() - loud).abs() < 1e-3);
		let (out, _) = run(&mut l, 0.03, 10.0);
		assert!((out - TARGET_DB).abs() < 1.0, "now at {out} dBFS");
	}

	#[test]
	fn gain_is_clamped() {
		let mut whisper = Leveler::new();
		run(&mut whisper, 0.01, 10.0);
		assert!((whisper.gain_db() - MAX_GAIN_DB).abs() < 1e-3, "{}", whisper.gain_db());
		let mut shout = Leveler::new();
		run(&mut shout, 1.0, 10.0);
		assert!((shout.gain_db() - MIN_GAIN_DB).abs() < 1e-3, "{}", shout.gain_db());
	}

	#[test]
	fn gain_moves_smoothly() {
		let mut l = Leveler::new();
		let (_, step) = run(&mut l, 0.02, 4.0);
		assert!(step <= RISE_DB_PER_S * 0.01 + 1e-3, "rose {step} dB in 10 ms");
		// The same talker suddenly much louder.
		let (_, step) = run(&mut l, 0.8, 4.0);
		assert!(step <= FALL_DB_PER_S * 0.01 + 1e-3, "fell {step} dB in 10 ms");
	}

	#[test]
	fn empty_blocks_change_nothing() {
		let mut l = Leveler::new();
		assert_eq!(l.process(&[], 2), 1.0);
		assert_eq!(l.process(&[0.5], 2), 1.0);
	}
}
