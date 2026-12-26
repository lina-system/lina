//! Bounded SIXEL terminal-image decoding to PNG.
//!
//! General-purpose image processing stays in `Bun.Image`; the native boundary
//! exists because SIXEL has no equivalent decoder there.

#[path = "sixel_codec.rs"]
mod codec;
use napi::bindgen_prelude::*;
use napi_derive::napi;

use crate::task;

const MAX_DECODED_PIXELS: usize = 4 * 1024 * 1024;
const MAX_IMAGE_EDGE: usize = 8192;
const MAX_SIXEL_BYTES: usize = 20 * 1024 * 1024;
const MAX_PNG_BYTES: usize = 20 * 1024 * 1024;

/// Decode one complete SIXEL control string into a PNG on the native blocking
/// pool. Raster declarations, repeats, and row advances are bounded before
/// allocating the decoded RGBA buffer.
#[napi]
pub fn decode_sixel_to_png_async(bytes: Uint8Array) -> task::Promise<Uint8Array> {
	// An oversized payload rejects without being copied off the JS heap.
	let bytes = (bytes.len() <= MAX_SIXEL_BYTES).then(|| bytes.to_vec());
	task::blocking("sixel.decode", (), move |_| {
		let bytes =
			bytes.ok_or_else(|| Error::from_reason("SIXEL payload exceeds the 20 MiB limit"))?;
		decode_sixel(&bytes).map(Uint8Array::from)
	})
}

fn decode_sixel(bytes: &[u8]) -> Result<Vec<u8>> {
	preflight_sixel_dimensions(bytes)?;
	let (rgba, width, height) = codec::decode(bytes)?;
	let mut png = Vec::with_capacity(rgba.len().min(MAX_PNG_BYTES));
	{
		let mut encoder = png::Encoder::new(&mut png, width, height);
		encoder.set_color(png::ColorType::Rgba);
		encoder.set_depth(png::BitDepth::Eight);
		// Fast deflate with default adaptive filtering matches `image`'s PNG
		// encoder speed and keeps repeating SIXEL rows compact.
		encoder.set_compression(png::Compression::Fast);
		let mut writer = encoder.write_header().map_err(|err| {
			Error::from_reason(format!("Failed to encode decoded SIXEL as PNG: {err}"))
		})?;
		writer.write_image_data(&rgba).map_err(|err| {
			Error::from_reason(format!("Failed to encode decoded SIXEL as PNG: {err}"))
		})?;
	}
	if png.len() > MAX_PNG_BYTES {
		return Err(Error::from_reason("Decoded SIXEL PNG exceeds the 20 MiB limit"));
	}
	Ok(png)
}

fn guard_dimensions(width: usize, height: usize) -> Result<()> {
	if width == 0
		|| height == 0
		|| width > MAX_IMAGE_EDGE
		|| height > MAX_IMAGE_EDGE
		|| width.saturating_mul(height) > MAX_DECODED_PIXELS
	{
		return Err(Error::from_reason("SIXEL image dimensions exceed the decode limit"));
	}
	Ok(())
}

fn preflight_sixel_dimensions(bytes: &[u8]) -> Result<()> {
	let payload_start = bytes
		.array_windows()
		.position(|window| window == b"\x1bP")
		.map(|index| index + 2)
		.or_else(|| {
			bytes
				.iter()
				.position(|byte| *byte == 0x90)
				.map(|index| index + 1)
		})
		.ok_or_else(|| Error::from_reason("SIXEL data is missing a DCS introducer"))?;
	let q = bytes[payload_start..]
		.iter()
		.position(|byte| *byte == b'q')
		.map(|index| payload_start + index + 1)
		.ok_or_else(|| Error::from_reason("SIXEL data is missing its q introducer"))?;

	let mut x = 0usize;
	let mut y = 0usize;
	let mut max_width = 0usize;
	let mut max_height = 0usize;
	let mut index = q;
	while index < bytes.len() {
		let byte = bytes[index];
		if byte == 0x9c || (byte == 0x1b && bytes.get(index + 1) == Some(&b'\\')) {
			break;
		}
		match byte {
			b'?'..=b'~' => {
				x = x.saturating_add(1);
				max_width = max_width.max(x);
				max_height = max_height.max(y.saturating_add(6));
			},
			b'!' => {
				let (count, next) = decimal(bytes, index + 1);
				if let Some(sixel) = bytes.get(next)
					&& (b'?'..=b'~').contains(sixel)
				{
					x = x.saturating_add(count);
					max_width = max_width.max(x);
					max_height = max_height.max(y.saturating_add(6));
					index = next;
				}
			},
			b'-' => {
				y = y.saturating_add(6);
				x = 0;
			},
			b'$' => x = 0,
			b'"' => {
				let mut values = [0usize; 4];
				let mut next = index + 1;
				for value in &mut values {
					let (parsed, end) = decimal(bytes, next);
					*value = parsed;
					next = end;
					if bytes.get(next) != Some(&b';') {
						break;
					}
					next += 1;
				}
				if values[2] > 0 || values[3] > 0 {
					guard_dimensions(values[2].max(1), values[3].max(1))?;
					max_width = max_width.max(values[2]);
					max_height = max_height.max(values[3]);
				}
				index = next.saturating_sub(1);
			},
			_ => {},
		}
		guard_dimensions(max_width.max(1), max_height.max(1))?;
		index += 1;
	}
	guard_dimensions(max_width.max(1), max_height.max(1))
}

fn decimal(bytes: &[u8], mut index: usize) -> (usize, usize) {
	let mut value = 0usize;
	while let Some(&digit @ b'0'..=b'9') = bytes.get(index) {
		value = value
			.saturating_mul(10)
			.saturating_add((digit - b'0') as usize);
		index += 1;
	}
	(value, index)
}

#[cfg(test)]
mod tests {
	use super::*;

	fn decode_png(bytes: &[u8]) -> (u32, u32, Vec<u8>) {
		let decoder = png::Decoder::new(std::io::Cursor::new(bytes));
		let mut reader = decoder.read_info().expect("valid PNG");
		let mut buf = vec![0; reader.output_buffer_size().unwrap()];
		let info = reader.next_frame(&mut buf).expect("decode PNG frame");
		buf.truncate(info.buffer_size());
		assert_eq!(info.color_type, png::ColorType::Rgba);
		(info.width, info.height, buf)
	}

	fn pixel(rgba: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
		let i = ((y * width + x) * 4) as usize;
		rgba[i..i + 4].try_into().unwrap()
	}

	#[test]
	fn decodes_c1_hls_palette_changes_repeats_and_transparency() {
		let png = decode_sixel(b"\x90;1q\"1;1;4;6#3;1;120;50;100!3~?-$#3;2;0;100;0!4~\x9c").unwrap();
		let (w, h, rgba) = decode_png(&png);
		assert_eq!((w, h), (4, 12));
		assert_eq!(pixel(&rgba, w, 0, 0), [255, 0, 0, 255]);
		assert_eq!(pixel(&rgba, w, 3, 0), [0, 0, 0, 0]);
		assert_eq!(pixel(&rgba, w, 3, 11), [0, 255, 0, 255]);
	}

	#[test]
	fn rejects_missing_introducer_and_oversized_raster() {
		assert!(decode_sixel(b"not sixel").is_err());
		assert!(decode_sixel(b"\x1bPq\"1;1;9000;9000\x1b\\").is_err());
	}

	#[test]
	fn decodes_stored_multicolor_partial_transparency_and_damaged_inputs() {
		// Expected dimensions, pixels, and error behavior captured from the
		// original decoder on commit aa0aa4b86.
		let multicolor = concat!(
			"\x1bP9;1;0q\"1;1;20;18",
			"#0;2;93;7;12#1;2;9;84;28#2;2;17;24;90#3;2;68;36;19#4;2;95;80;10",
			"#5;2;10;90;85#6;2;85;15;75#7;2;40;40;40#8;2;75;75;75#9;2;100;50;0",
			"#10;2;0;50;100#11;2;50;100;0#12;2;50;0;100#13;2;0;100;50#14;2;100;0;50",
			"#15;2;20;60;30#16;2;60;20;30#17;2;30;20;60#18;1;120;50;100#200;2;12;34;56",
			"!20?-?#1$!1?w#2$!2?~#3$!3?F#4$!4?w#5$!5?~#6$!6?F#7$!7?w#8$!8?~#9$!9?F",
			"?#11$!11?~#12$!12?F#13$!13?w#14$!14?~#15$!15?F#16$!16?w#17$!17?~#18$!18?F",
			"#200$!19?w-#0;2;0;100;0#0~?#200~?!4?#0F#200w\x1b\\",
		);
		let png = decode_sixel(multicolor.as_bytes()).unwrap();
		let (w, h, rgba) = decode_png(&png);
		assert_eq!((w, h), (20, 18));
		let expected: &[(u32, u32, [u8; 4])] = &[
			(0, 0, [0, 0, 0, 0]),
			(10, 5, [0, 0, 0, 0]),
			(19, 0, [0, 0, 0, 0]),
			(0, 6, [0, 0, 0, 0]),
			(10, 6, [0, 0, 0, 0]),
			(1, 6, [0, 0, 0, 0]),
			(1, 10, [23, 214, 71, 255]),
			(2, 6, [43, 61, 230, 255]),
			(2, 10, [43, 61, 230, 255]),
			(3, 6, [173, 92, 48, 255]),
			(3, 10, [0, 0, 0, 0]),
			(5, 6, [26, 230, 217, 255]),
			(9, 6, [255, 128, 0, 255]),
			(12, 6, [128, 0, 255, 255]),
			(15, 6, [51, 153, 77, 255]),
			(18, 6, [255, 0, 0, 255]),
			(19, 9, [31, 87, 143, 255]),
			(0, 12, [0, 255, 0, 255]),
			(1, 12, [0, 0, 0, 0]),
			(2, 12, [31, 87, 143, 255]),
			(3, 12, [0, 0, 0, 0]),
			(8, 12, [0, 255, 0, 255]),
			(8, 16, [0, 0, 0, 0]),
			(9, 12, [0, 0, 0, 0]),
			(9, 16, [31, 87, 143, 255]),
		];
		for &(x, y, px) in expected {
			assert_eq!(pixel(&rgba, w, x, y), px, "pixel ({x}, {y})");
		}

		// Truncated palette sequence matches original 1x1 black pixel output.
		let trunc_png = decode_sixel(b"\x1bPq#1;2;100;0").unwrap();
		let (tw, th, trgba) = decode_png(&trunc_png);
		assert_eq!((tw, th), (1, 1));
		assert_eq!(pixel(&trgba, tw, 0, 0), [0, 0, 0, 255]);

		// Damaged huge repeat is rejected with the original limit error.
		let err = decode_sixel(b"\x1bPq!5000000~").unwrap_err();
		assert!(
			err.reason
				.contains("SIXEL image dimensions exceed the decode limit"),
			"{err}"
		);
	}
}
