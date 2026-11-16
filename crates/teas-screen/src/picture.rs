//! Pictures on their way to the encoder: I420 (Y, then U and V at half size), BT.709 in
//! video range, which is what ScreenCaptureKit gives and what the stream announces.

use openh264::formats::YUVSource;

/// One picture in I420 without row padding. Width and height are even.
#[derive(Clone)]
pub struct YuvFrame {
	pub width: usize,
	pub height: usize,
	pub y: Vec<u8>,
	pub u: Vec<u8>,
	pub v: Vec<u8>,
}

impl std::fmt::Debug for YuvFrame {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		write!(f, "YuvFrame({}×{})", self.width, self.height)
	}
}

impl YUVSource for YuvFrame {
	fn dimensions(&self) -> (usize, usize) {
		(self.width, self.height)
	}

	fn strides(&self) -> (usize, usize, usize) {
		(self.width, self.width / 2, self.width / 2)
	}

	fn y(&self) -> &[u8] {
		&self.y
	}

	fn u(&self) -> &[u8] {
		&self.u
	}

	fn v(&self) -> &[u8] {
		&self.v
	}
}

/// The largest size that fits in `max` keeping `size`'s aspect ratio, never larger than
/// `size`, rounded down to even numbers (H.264 4:2:0 needs them).
pub fn fit(size: (usize, usize), max: (usize, usize)) -> (usize, usize) {
	let (w, h) = (size.0.max(2), size.1.max(2));
	let scale = (max.0 as f64 / w as f64).min(max.1 as f64 / h as f64).min(1.0);
	let even = |x: f64| ((x as usize) & !1).max(2);
	(even(w as f64 * scale), even(h as f64 * scale))
}

/// Packed RGBA (`stride` bytes per row) scaled down to fit in `max` by averaging blocks of
/// pixels; gives the new size and tight RGBA. `None` for pictures too small or too short.
pub fn shrink_rgba(
	width: usize,
	height: usize,
	rgba: &[u8],
	stride: usize,
	max: (usize, usize),
) -> Option<(usize, usize, Vec<u8>)> {
	if width < 2 || height < 2 || rgba.len() < stride * (height - 1) + width * 4 {
		return None;
	}
	let (ow, oh) = fit((width, height), max);
	let mut out = vec![0u8; ow * oh * 4];
	for oy in 0..oh {
		let (y0, y1) = (oy * height / oh, ((oy + 1) * height / oh).max(oy * height / oh + 1));
		for ox in 0..ow {
			let (x0, x1) = (ox * width / ow, ((ox + 1) * width / ow).max(ox * width / ow + 1));
			let (mut r, mut g, mut b) = (0u32, 0u32, 0u32);
			for sy in y0..y1 {
				let row = &rgba[sy * stride..];
				for sx in x0..x1 {
					let p = &row[sx * 4..sx * 4 + 3];
					r += u32::from(p[0]);
					g += u32::from(p[1]);
					b += u32::from(p[2]);
				}
			}
			let n = ((y1 - y0) * (x1 - x0)) as u32;
			let i = (oy * ow + ox) * 4;
			out[i..i + 4].copy_from_slice(&[(r / n) as u8, (g / n) as u8, (b / n) as u8, 255]);
		}
	}
	Some((ow, oh, out))
}

impl YuvFrame {
	/// From the two planes of NV12 (Y, then interleaved U and V), with row strides.
	#[cfg_attr(not(target_os = "macos"), allow(dead_code))] // ScreenCaptureKit's formats
	pub fn from_nv12(
		width: usize,
		height: usize,
		y_plane: &[u8],
		y_stride: usize,
		uv_plane: &[u8],
		uv_stride: usize,
	) -> Option<Self> {
		let (width, height) = (width & !1, height & !1);
		if width == 0 || height == 0 {
			return None;
		}
		let mut y = Vec::with_capacity(width * height);
		for row in 0..height {
			y.extend_from_slice(y_plane.get(row * y_stride..row * y_stride + width)?);
		}
		let (cw, ch) = (width / 2, height / 2);
		let mut u = Vec::with_capacity(cw * ch);
		let mut v = Vec::with_capacity(cw * ch);
		for row in 0..ch {
			let line = uv_plane.get(row * uv_stride..row * uv_stride + cw * 2)?;
			for pair in line.as_chunks::<2>().0 {
				u.push(pair[0]);
				v.push(pair[1]);
			}
		}
		Some(Self { width, height, y, u, v })
	}

	/// From packed RGBA (`stride` bytes per row), scaled down to fit in `max`. Scaling
	/// averages whole blocks of pixels, so text stays as readable as the size allows.
	pub fn from_rgba(
		width: usize,
		height: usize,
		rgba: &[u8],
		stride: usize,
		max: (usize, usize),
	) -> Option<Self> {
		let (ow, oh, small) = shrink_rgba(width, height, rgba, stride, max)?;
		let rgb: Vec<u16> = small
			.as_chunks::<4>()
			.0
			.iter()
			.flat_map(|p| [u16::from(p[0]), u16::from(p[1]), u16::from(p[2])])
			.collect();
		Some(Self::from_rgb(ow, oh, &rgb))
	}

	/// Back to RGBA (BT.709, video range), for small previews.
	#[cfg_attr(not(target_os = "macos"), allow(dead_code))] // ScreenCaptureKit's formats
	pub fn to_rgba(&self) -> Vec<u8> {
		let mut out = Vec::with_capacity(self.width * self.height * 4);
		for row in 0..self.height {
			for col in 0..self.width {
				let c = i32::from(self.y[row * self.width + col]) - 16;
				let ci = (row / 2) * (self.width / 2) + col / 2;
				let d = i32::from(self.u[ci]) - 128;
				let e = i32::from(self.v[ci]) - 128;
				let r = (298 * c + 459 * e + 128) >> 8;
				let g = (298 * c - 55 * d - 136 * e + 128) >> 8;
				let b = (298 * c + 541 * d + 128) >> 8;
				out.extend([
					r.clamp(0, 255) as u8,
					g.clamp(0, 255) as u8,
					b.clamp(0, 255) as u8,
					255,
				]);
			}
		}
		out
	}

	/// From RGB, one value per channel (0–255), even width and height. BT.709, video range.
	fn from_rgb(width: usize, height: usize, rgb: &[u16]) -> Self {
		let luma = |r: i32, g: i32, b: i32| ((47 * r + 157 * g + 16 * b + 128) >> 8) + 16;
		let mut y = Vec::with_capacity(width * height);
		for p in rgb.as_chunks::<3>().0 {
			y.push(luma(i32::from(p[0]), i32::from(p[1]), i32::from(p[2])).clamp(16, 235) as u8);
		}
		let (cw, ch) = (width / 2, height / 2);
		let mut u = Vec::with_capacity(cw * ch);
		let mut v = Vec::with_capacity(cw * ch);
		for cy in 0..ch {
			for cx in 0..cw {
				let (mut r, mut g, mut b) = (0i32, 0i32, 0i32);
				for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
					let i = ((cy * 2 + dy) * width + cx * 2 + dx) * 3;
					r += i32::from(rgb[i]);
					g += i32::from(rgb[i + 1]);
					b += i32::from(rgb[i + 2]);
				}
				let (r, g, b) = (r / 4, g / 4, b / 4);
				u.push((((-26 * r - 86 * g + 112 * b + 128) >> 8) + 128).clamp(16, 240) as u8);
				v.push((((112 * r - 102 * g - 10 * b + 128) >> 8) + 128).clamp(16, 240) as u8);
			}
		}
		Self { width, height, y, u, v }
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn fitting() {
		assert_eq!(fit((3420, 2354), (1920, 1080)), (1568, 1080));
		assert_eq!(fit((1280, 720), (1920, 1080)), (1280, 720));
		assert_eq!(fit((1281, 721), (1920, 1080)), (1280, 720));
		assert_eq!(fit((3840, 2160), (1920, 1080)), (1920, 1080));
	}

	#[test]
	fn rgba_colours_and_scaling() {
		// 4×2 white, then 4×2 black below: scaled to 2×2, top row white, bottom black.
		let mut rgba = vec![255u8; 4 * 2 * 4];
		rgba.extend(std::iter::repeat_n([0, 0, 0, 255], 4 * 2).flatten());
		let f = YuvFrame::from_rgba(4, 4, &rgba, 16, (2, 2)).unwrap();
		assert_eq!((f.width, f.height), (2, 2));
		assert_eq!(f.y, [235, 235, 16, 16]);
		// Grey has no colour.
		assert_eq!((f.u[0], f.v[0]), (128, 128));

		let red: Vec<u8> = std::iter::repeat_n([255, 0, 0, 255], 4).flatten().collect();
		let r = YuvFrame::from_rgba(2, 2, &red, 8, (2, 2)).unwrap();
		assert_eq!((r.y[0], r.u[0], r.v[0]), (63, 102, 240));
	}

	#[test]
	fn back_to_rgba() {
		let red: Vec<u8> = std::iter::repeat_n([255, 0, 0, 255], 4).flatten().collect();
		let rgba = YuvFrame::from_rgba(2, 2, &red, 8, (2, 2)).unwrap().to_rgba();
		let p = &rgba[..4];
		assert!(p[0] > 245 && p[1] < 10 && p[2] < 10, "{p:?}");
	}

	#[test]
	fn nv12_with_padding() {
		// 4×2, rows padded to 6 bytes.
		let y = [1, 2, 3, 4, 0, 0, 5, 6, 7, 8, 0, 0];
		let uv = [10, 20, 30, 40, 0, 0];
		let f = YuvFrame::from_nv12(4, 2, &y, 6, &uv, 6).unwrap();
		assert_eq!(f.y, [1, 2, 3, 4, 5, 6, 7, 8]);
		assert_eq!((f.u, f.v), (vec![10, 30], vec![20, 40]));
		assert!(YuvFrame::from_nv12(4, 2, &y[..8], 6, &uv, 6).is_none(), "short plane");
	}
}
