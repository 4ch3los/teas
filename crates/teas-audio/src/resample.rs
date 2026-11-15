//! Rate and channel conversion between devices and the 48 kHz pipeline.
//!
//! Devices run at whatever rate they are set to: Bluetooth headsets with their microphone in
//! use run at 16 or 24 kHz, some interfaces at 44.1 or 96 kHz. Asking a device to change
//! its rate changes it for every app and can time out (AirPods do), so the device keeps its
//! rate and Teas converts. Linear interpolation, block by block, without clicks between
//! blocks: plenty for voice, which Opus limits to 20 kHz anyway.

/// Converts a stream of interleaved frames from one rate to another.
#[derive(Clone, Debug)]
pub struct Resampler {
	channels: usize,
	/// Input frames per output frame.
	step: f64,
	/// Position of the next output frame, in input frames, counted from `last`.
	pos: f64,
	/// The last input frame of the previous block, to interpolate across blocks.
	last: Vec<f32>,
}

impl Resampler {
	pub fn new(from: u32, to: u32, channels: usize) -> Self {
		Self {
			channels: channels.max(1),
			step: from.max(1) as f64 / to.max(1) as f64,
			pos: 1.0,
			last: vec![0.0; channels.max(1)],
		}
	}

	/// Whether this changes the rate at all.
	pub fn is_identity(&self) -> bool {
		(self.step - 1.0).abs() < 1e-9
	}

	/// Convert one block, appending to `out`.
	pub fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
		let ch = self.channels;
		let frames = input.len() / ch;
		if frames == 0 {
			return;
		}
		// Frame `i` of [last, input…]: 0 is `last`, 1.. are the block's.
		let frame =
			|i: usize, c: usize| if i == 0 { self.last[c] } else { input[(i - 1) * ch + c] };
		while self.pos <= frames as f64 {
			let i = self.pos.floor() as usize;
			let t = (self.pos - i as f64) as f32;
			for c in 0..ch {
				let a = frame(i, c);
				let b = if i < frames { frame(i + 1, c) } else { a };
				out.push(a + (b - a) * t);
			}
			self.pos += self.step;
		}
		self.pos -= frames as f64;
		self.last.copy_from_slice(&input[(frames - 1) * ch..frames * ch]);
	}
}

/// Map interleaved stereo onto a device's channels: mono gets the average, stereo stays,
/// more channels get left and right on the first two and silence on the rest.
pub fn stereo_to(channels: usize, stereo: &[f32], out: &mut Vec<f32>) {
	for f in stereo.as_chunks::<2>().0 {
		match channels {
			0 => {}
			1 => out.push((f[0] + f[1]) * 0.5),
			n => {
				out.extend_from_slice(f);
				out.extend(std::iter::repeat_n(0.0, n - 2));
			}
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn sine(rate: u32, freq: f32, frames: usize) -> Vec<f32> {
		(0..frames).map(|i| (std::f32::consts::TAU * freq * i as f32 / rate as f32).sin()).collect()
	}

	#[test]
	fn same_rate_passes_through() {
		let mut r = Resampler::new(48_000, 48_000, 1);
		assert!(r.is_identity());
		let input: Vec<f32> = (0..10).map(|i| i as f32).collect();
		let mut out = Vec::new();
		r.process(&input, &mut out);
		assert_eq!(out, input);
	}

	#[test]
	fn block_sizes_do_not_matter() {
		// 24 kHz → 48 kHz in blocks of odd sizes gives the same as one block.
		let input = sine(24_000, 440.0, 2400);
		let mut whole = Vec::new();
		Resampler::new(24_000, 48_000, 1).process(&input, &mut whole);
		let mut blocks = Vec::new();
		let mut r = Resampler::new(24_000, 48_000, 1);
		for chunk in input.chunks(37) {
			r.process(chunk, &mut blocks);
		}
		assert_eq!(whole.len(), blocks.len());
		assert!(whole.iter().zip(&blocks).all(|(a, b)| (a - b).abs() < 1e-5));
		// About twice as many frames, and still the same tone.
		assert!((whole.len() as i64 - 4800).abs() <= 1, "{}", whole.len());
		let reference = sine(48_000, 440.0, whole.len());
		let err: f32 =
			whole.iter().zip(&reference).skip(4).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
		assert!(err < 0.03, "{err}");
	}

	#[test]
	fn rates_down_and_odd() {
		for (from, to) in [
			(48_000, 44_100),
			(48_000, 24_000),
			(44_100, 48_000),
			(16_000, 48_000),
			(48_000, 96_000),
		] {
			let mut r = Resampler::new(from, to, 2);
			let input = vec![0.25f32; from as usize / 10 * 2];
			let mut out = Vec::new();
			for chunk in input.chunks(2 * 97) {
				r.process(chunk, &mut out);
			}
			let frames = out.len() / 2;
			let expected = to as usize / 10;
			assert!((frames as i64 - expected as i64).abs() <= 2, "{from}→{to}: {frames}");
			assert!(out[4..].iter().all(|s| (s - 0.25).abs() < 1e-6), "{from}→{to}");
		}
	}

	#[test]
	fn channel_layouts() {
		let mut out = Vec::new();
		stereo_to(1, &[1.0, 0.0, 0.5, 0.5], &mut out);
		assert_eq!(out, [0.5, 0.5]);
		out.clear();
		stereo_to(4, &[1.0, -1.0], &mut out);
		assert_eq!(out, [1.0, -1.0, 0.0, 0.0]);
	}
}
