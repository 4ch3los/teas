//! Notices a microphone that stopped working without an error.

/// Looks without a callback before the input counts as stopped.
const STOPPED_AFTER: u32 = 2;
/// Looks with nothing but digital silence before the input counts as dead. Real microphones
/// always have some noise; exact zeros are a stuck stream, a closed laptop lid or a
/// microphone muted in hardware.
const SILENT_AFTER: u32 = 5;
/// The longest wait between two attempts, in looks. Reopening can be pointless (a hardware
/// mute) and audible (a Bluetooth headset), so attempts that do not help get rarer.
const MAX_WAIT: u32 = 150;

/// What is wrong with the input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Trouble {
	/// The callback is not called any more, or no stream is open.
	Stopped,
	/// The callback gets only zeros.
	Silent,
}

/// Counts looks in one bad state, and doubles the wait each time it reports.
#[derive(Debug)]
struct Patience {
	first: u32,
	wait: u32,
	seen: u32,
}

impl Patience {
	fn new(first: u32) -> Self {
		Self { first, wait: first, seen: 0 }
	}

	fn reset(&mut self) {
		*self = Self::new(self.first);
	}

	/// One more bad look. True when it is time to do something.
	fn bad(&mut self) -> bool {
		self.seen += 1;
		if self.seen < self.wait {
			return false;
		}
		self.seen = 0;
		self.wait = (self.wait * 2).min(MAX_WAIT);
		true
	}
}

/// Decides from the capture callback's counters when to open the microphone again.
#[derive(Debug)]
pub(crate) struct InputWatch {
	blocks: u64,
	sounding: u64,
	stopped: Patience,
	silent: Patience,
}

impl Default for InputWatch {
	fn default() -> Self {
		Self {
			blocks: 0,
			sounding: 0,
			stopped: Patience::new(STOPPED_AFTER),
			silent: Patience::new(SILENT_AFTER),
		}
	}
}

impl InputWatch {
	/// One look at the counters: callbacks so far, and those that carried any sound.
	pub fn tick(&mut self, blocks: u64, sounding: u64) -> Option<Trouble> {
		let running = blocks != self.blocks;
		let sound = sounding != self.sounding;
		(self.blocks, self.sounding) = (blocks, sounding);
		if !running {
			return self.stopped.bad().then_some(Trouble::Stopped);
		}
		self.stopped.reset();
		if !sound {
			return self.silent.bad().then_some(Trouble::Silent);
		}
		self.silent.reset();
		None
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn healthy_input_is_left_alone() {
		let mut w = InputWatch::default();
		assert!((1..1000).all(|i| w.tick(i * 100, i * 100).is_none()));
	}

	#[test]
	fn stopped_input_is_reported_with_growing_waits() {
		let mut w = InputWatch::default();
		w.tick(100, 100);
		let reports: Vec<u32> = (1..=14).filter(|_| w.tick(100, 100).is_some()).collect();
		assert_eq!(reports, [2, 6, 14]);
		// Working again: the next stop is noticed quickly.
		assert_eq!(w.tick(200, 200), None);
		assert_eq!(w.tick(200, 200), None);
		assert_eq!(w.tick(200, 200), Some(Trouble::Stopped));
	}

	#[test]
	fn digital_silence_is_reported() {
		let mut w = InputWatch::default();
		w.tick(100, 100);
		let reports: Vec<u64> =
			(1..=15).filter(|i| w.tick(100 + i, 100) == Some(Trouble::Silent)).collect();
		assert_eq!(reports, [5, 15]);
		// Any sound starts over.
		assert_eq!(w.tick(200, 101), None);
		assert!((1..5).all(|i| w.tick(200 + i, 101).is_none()));
		assert_eq!(w.tick(300, 101), Some(Trouble::Silent));
	}
}
