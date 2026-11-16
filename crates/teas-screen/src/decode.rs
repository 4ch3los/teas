//! From RTP packets of an H.264 stream to RGBA pictures.

use std::time::{Duration, Instant};

use openh264::formats::YUVSource;
use rtc::media::io::sample_builder::SampleBuilder;
use rtc::rtp::codec::h264::H264Packet;

/// One decoded picture, 4 bytes per pixel, rows without padding.
#[derive(Clone)]
pub struct Frame {
	pub width: u32,
	pub height: u32,
	pub rgba: Vec<u8>,
}

impl std::fmt::Debug for Frame {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		write!(f, "Frame({}×{})", self.width, self.height)
	}
}

/// A complete access unit (all NAL units of one picture, Annex B).
pub(crate) struct AccessUnit {
	pub data: Vec<u8>,
	/// Packets were lost before it: the picture may be broken until the next key frame.
	pub after_loss: bool,
}

/// Puts packets back in order and joins them into access units.
pub(crate) struct Reassembler {
	builder: SampleBuilder<H264Packet>,
}

impl Reassembler {
	pub fn new() -> Self {
		Self {
			// Wait at most this long for a missing packet (NACK usually brings it back sooner).
			builder: SampleBuilder::new(512, H264Packet::default(), 90_000)
				.with_max_time_delay(Duration::from_millis(400)),
		}
	}

	pub fn push(&mut self, packet: rtc::rtp::Packet) -> Vec<AccessUnit> {
		let now = Instant::now();
		self.builder.push(now, packet);
		let mut out = Vec::new();
		while let Some(sample) = self.builder.pop(now) {
			let lost = sample.prev_dropped_packets.saturating_sub(sample.prev_padding_packets);
			out.push(AccessUnit { data: sample.data.to_vec(), after_loss: lost > 0 });
		}
		out
	}
}

/// openh264's decoder, giving RGBA.
pub(crate) struct Decoder {
	inner: openh264::decoder::Decoder,
}

impl Decoder {
	pub fn new() -> anyhow::Result<Self> {
		Ok(Self { inner: openh264::decoder::Decoder::new()? })
	}

	/// `Ok(None)` while a picture needs more data (such as after parameter sets alone).
	pub fn decode(&mut self, unit: &[u8]) -> anyhow::Result<Option<Frame>> {
		let Some(yuv) = self.inner.decode(unit)? else { return Ok(None) };
		let (width, height) = yuv.dimensions();
		let mut rgba = vec![0; width * height * 4];
		yuv.write_rgba8(&mut rgba);
		Ok(Some(Frame { width: width as u32, height: height as u32, rgba }))
	}
}
