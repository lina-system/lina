//! Bounded SIXEL command parser and RGBA decoder (RGB and HLS registers).

use napi::{Error, Result};

use super::{decimal, guard_dimensions};

#[derive(Clone)]
struct Commands<'a> {
	bytes: &'a [u8],
	index: usize,
}

enum Command {
	Sixel(u8, usize),
	Color([usize; 5], usize),
	Raster([usize; 4]),
	CarriageReturn,
	Newline,
}

impl Commands<'_> {
	fn parameters<const N: usize>(&mut self) -> ([usize; N], usize) {
		let mut values = [0; N];
		let mut count = 0;
		loop {
			let (value, end) = decimal(self.bytes, self.index);
			if count < N {
				values[count] = value;
			}
			count += 1;
			self.index = end;
			if self.bytes.get(self.index) != Some(&b';') {
				break;
			}
			self.index += 1;
		}
		(values, count)
	}
}

impl Iterator for Commands<'_> {
	type Item = Command;

	fn next(&mut self) -> Option<Self::Item> {
		while let Some(&byte) = self.bytes.get(self.index) {
			self.index += 1;
			match byte {
				b'?'..=b'~' => return Some(Command::Sixel(byte - b'?', 1)),
				b'!' => {
					let (repeat, end) = decimal(self.bytes, self.index);
					self.index = end;
					if let Some(&value @ b'?'..=b'~') = self.bytes.get(end) {
						self.index += 1;
						return Some(Command::Sixel(value - b'?', repeat.max(1)));
					}
				},
				b'#' => {
					let (values, count) = self.parameters();
					return Some(Command::Color(values, count));
				},
				b'"' => return Some(Command::Raster(self.parameters().0)),
				b'$' => return Some(Command::CarriageReturn),
				b'-' => return Some(Command::Newline),
				0x18 | 0x1a | 0x1b | 0x80..=0x9f => {
					self.index = self.bytes.len();
					return None;
				},
				_ => {},
			}
		}
		None
	}
}

/// Decode one bounded SIXEL control string into straight/premultiplied RGBA8
/// bytes (alpha is always 0 with RGB 0, or 255).
pub(super) fn decode(bytes: &[u8]) -> Result<(Vec<u8>, u32, u32)> {
	let start = bytes
		.array_windows()
		.position(|pair| pair == b"\x1bP")
		.map(|i| i + 2)
		.or_else(|| bytes.iter().position(|&byte| byte == 0x90).map(|i| i + 1))
		.ok_or_else(|| Error::from_reason("SIXEL data is missing a DCS introducer"))?;
	let q = bytes[start..]
		.iter()
		.position(|&byte| byte == b'q')
		.map(|i| start + i)
		.ok_or_else(|| Error::from_reason("SIXEL data is missing its q introducer"))?;
	let header = &bytes[start..q];
	let transparent = header
		.split(|&byte| byte == b';')
		.nth(1)
		.is_some_and(|parameter| decimal(parameter, 0).0 == 1);
	let commands = Commands { bytes, index: q + 1 };
	let (mut width, mut height, mut x, mut y) = (1_usize, 1_usize, 0_usize, 0_usize);
	for command in commands.clone() {
		match command {
			Command::Sixel(bits, repeat) => {
				x = x.saturating_add(repeat);
				guard_dimensions(x, y.saturating_add(6))?;
				if bits != 0 {
					width = width.max(x);
					height = height.max(y + 6);
				}
			},
			Command::Raster(values) => {
				width = width.max(values[2]);
				height = height.max(values[3]);
			},
			Command::CarriageReturn => x = 0,
			Command::Newline => {
				x = 0;
				y = y.saturating_add(6);
			},
			Command::Color(..) => {},
		}
		guard_dimensions(width, height)?;
	}
	let mut palette = default_palette();
	let background = if transparent { [0; 4] } else { palette[0] };
	let mut rgba = vec![0u8; width * height * 4];
	if background != [0; 4] {
		for pixel in rgba.as_chunks_mut::<4>().0 {
			*pixel = background;
		}
	}
	let mut color = palette[0];
	x = 0;
	y = 0;
	for command in commands {
		match command {
			Command::Sixel(bits, repeat) => {
				for bit in 0..6 {
					if bits & (1 << bit) != 0 {
						let row = (y + bit) * width;
						for column in x..x + repeat {
							let off = (row + column) * 4;
							rgba[off..off + 4].copy_from_slice(&color);
						}
					}
				}
				x += repeat;
			},
			Command::Color(values, count) => {
				let index = values[0].min(palette.len() - 1);
				if count >= 5 {
					match values[1] {
						1 => palette[index] = hls(values[2], values[3], values[4]),
						2 => {
							palette[index] =
								[percent(values[2]), percent(values[3]), percent(values[4]), 255];
						},
						_ => {},
					}
				}
				color = palette[index];
			},
			Command::CarriageReturn => x = 0,
			Command::Newline => {
				x = 0;
				y += 6;
			},
			Command::Raster(_) => {},
		}
	}
	Ok((rgba, width as u32, height as u32))
}

fn percent(value: usize) -> u8 {
	((value.min(100) * 255 + 50) / 100) as u8
}

fn default_palette() -> [[u8; 4]; 256] {
	let mut palette = [[255; 4]; 256];
	let base = [
		[0, 0, 0],
		[20, 20, 80],
		[80, 13, 13],
		[20, 80, 20],
		[80, 20, 80],
		[20, 80, 80],
		[80, 80, 20],
		[53, 53, 53],
		[26, 26, 26],
		[33, 33, 60],
		[60, 26, 26],
		[33, 60, 33],
		[60, 33, 60],
		[33, 60, 60],
		[60, 60, 33],
		[80, 80, 80],
	];
	for (entry, color) in palette.iter_mut().zip(base) {
		let [r, g, b] = color.map(percent);
		*entry = [r, g, b, 255];
	}
	for index in 0..216 {
		palette[index + 16] =
			[percent(index / 36 * 20), percent(index / 6 % 6 * 20), percent(index % 6 * 20), 255];
	}
	for level in 0..24 {
		let value = percent(level * 100 / 23);
		palette[232 + level] = [value, value, value, 255];
	}
	palette
}

fn hls(hue: usize, lightness: usize, saturation: usize) -> [u8; 4] {
	let hue = ((hue % 360 + 240) % 360) as f64 / 60.0;
	let lightness = lightness.min(100) as f64 / 100.0;
	let saturation = saturation.min(100) as f64 / 100.0;
	let chroma = (1.0 - (lightness + lightness - 1.0).abs()) * saturation;
	let secondary = chroma * (1.0 - (hue % 2.0 - 1.0).abs());
	let rgb = match hue as usize {
		0 => [chroma, secondary, 0.0],
		1 => [secondary, chroma, 0.0],
		2 => [0.0, chroma, secondary],
		3 => [0.0, secondary, chroma],
		4 => [secondary, 0.0, chroma],
		_ => [chroma, 0.0, secondary],
	};
	let [r, g, b] = rgb.map(|channel| ((channel + lightness - chroma / 2.0) * 255.0).round() as u8);
	[r, g, b, 255]
}
