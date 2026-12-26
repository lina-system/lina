//! Character encoding detection and decoding for web documents.

use encoding_rs::{Encoding, UTF_8, WINDOWS_1252};

pub(crate) fn charset(content_type: &str) -> Option<&'static Encoding> {
	content_type
		.split(';')
		.filter_map(|f| f.trim().split_once('='))
		.find(|(k, _)| k.trim().eq_ignore_ascii_case("charset"))
		.and_then(|(_, v)| Encoding::for_label(v.trim().trim_matches(['\'', '"']).as_bytes()))
}

/// Prescan the first 1024 bytes for `<meta charset=...>` or
/// `<meta http-equiv="content-type" content="...; charset=...">` without
/// allocating a DOM.
fn meta_charset(bytes: &[u8]) -> Option<&'static Encoding> {
	let prefix = &bytes[..bytes.len().min(1024)];
	let mut i = 0;
	while let Some(off) = memchr::memchr(b'<', &prefix[i..]) {
		let lt = i + off;
		if lt + 6 >= prefix.len() {
			break;
		}
		if prefix[lt + 1..].starts_with(b"!--") {
			i = prefix[lt + 4..]
				.windows(3)
				.position(|w| w == b"-->")
				.map_or(prefix.len(), |p| lt + 7 + p);
			continue;
		}
		let end_name = lt + 1;
		if prefix[end_name..].len() < 5
			|| !prefix[end_name..end_name + 4].eq_ignore_ascii_case(b"meta")
			|| !matches!(prefix[end_name + 4], b' ' | b'\t' | b'\n' | b'\r' | b'\x0c' | b'/')
		{
			i = lt + 1;
			continue;
		}
		let mut p = end_name + 4;
		let mut cs: Option<&[u8]> = None;
		let mut http_equiv: Option<&[u8]> = None;
		let mut content: Option<&[u8]> = None;
		while p < prefix.len() {
			while p < prefix.len() && prefix[p].is_ascii_whitespace() {
				p += 1;
			}
			if p >= prefix.len() || prefix[p] == b'>' {
				p += 1;
				break;
			}
			if prefix[p] == b'/' {
				p += 1;
				continue;
			}
			let ns = p;
			while p < prefix.len()
				&& !matches!(prefix[p], b' ' | b'\t' | b'\n' | b'\r' | b'\x0c' | b'=' | b'/' | b'>')
			{
				p += 1;
			}
			let name = &prefix[ns..p];
			while p < prefix.len() && prefix[p].is_ascii_whitespace() {
				p += 1;
			}
			let mut val: &[u8] = b"";
			if p < prefix.len() && prefix[p] == b'=' {
				p += 1;
				while p < prefix.len() && prefix[p].is_ascii_whitespace() {
					p += 1;
				}
				if p < prefix.len() && (prefix[p] == b'"' || prefix[p] == b'\'') {
					let q = prefix[p];
					p += 1;
					let vs = p;
					if let Some(end) = memchr::memchr(q, &prefix[p..]) {
						val = &prefix[vs..p + end];
						p += end + 1;
					} else {
						p = prefix.len();
						break;
					}
				} else {
					let vs = p;
					while p < prefix.len() && !prefix[p].is_ascii_whitespace() && prefix[p] != b'>' {
						p += 1;
					}
					val = &prefix[vs..p];
				}
			}
			if name.eq_ignore_ascii_case(b"charset") && cs.is_none() {
				cs = Some(val);
			} else if name.eq_ignore_ascii_case(b"http-equiv") && http_equiv.is_none() {
				http_equiv = Some(val);
			} else if name.eq_ignore_ascii_case(b"content") && content.is_none() {
				content = Some(val);
			}
		}
		let encoding = cs.and_then(Encoding::for_label).or_else(|| {
			http_equiv
				.filter(|v| v.eq_ignore_ascii_case(b"content-type"))
				.and(content)
				.and_then(|c| std::str::from_utf8(c).ok())
				.and_then(charset)
		});
		if let Some(enc) = encoding {
			// A UTF-16 declaration in an ASCII-encoded meta element is interpreted
			// as UTF-8.
			return Some(if enc == encoding_rs::UTF_16LE || enc == encoding_rs::UTF_16BE {
				UTF_8
			} else {
				enc
			});
		}
		i = p;
	}
	None
}

#[inline]
fn has_hidden_control(bytes: &[u8]) -> bool {
	let mut i = 0;
	while i < bytes.len() {
		let b = bytes[i];
		if b < 0x20 {
			if !matches!(b, b'\n' | b'\r' | b'\t' | 0x0c) {
				return true;
			}
		} else if b == 0x7f
			|| (b == 0xc2 && i + 1 < bytes.len() && (0x80..=0x9f).contains(&bytes[i + 1]))
		{
			return true;
		}
		i += 1;
	}
	false
}

/// Decode bytes using a BOM, the transport charset, an HTML meta declaration,
/// or UTF-8 with a Windows-1252 fallback, in that order.
///
/// Strip control characters other than the whitespace used for document layout.
pub fn decode(bytes: &[u8], content_type: Option<&str>, html: bool) -> String {
	let declared = Encoding::for_bom(bytes).or_else(|| {
		content_type
			.and_then(charset)
			.or_else(|| if html { meta_charset(bytes) } else { None })
			.map(|encoding| (encoding, 0))
	});
	let mut body = match declared {
		None => match str::from_utf8(bytes) {
			Ok(text) => std::borrow::Cow::Borrowed(text),
			Err(_) => WINDOWS_1252.decode_without_bom_handling(bytes).0,
		},
		Some((encoding, skip)) => encoding.decode_without_bom_handling(&bytes[skip..]).0,
	};
	if has_hidden_control(body.as_bytes()) {
		body
			.to_mut()
			.retain(|c| !c.is_control() || matches!(c, '\n' | '\r' | '\t' | '\x0c'));
	}
	body.into_owned()
}

#[cfg(test)]
mod tests {
	use super::decode;

	#[test]
	fn decode_uses_bom_then_transport_then_html_meta() {
		let html = b"<meta charset=windows-1252><p>\x80</p>";
		assert!(decode(html, None, true).contains('€'));
		assert!(decode(html, Some("text/html; charset=\"windows-1251\""), true).contains('Ђ'));
		assert_eq!(decode(b"\xff\xfex\0", Some("text/plain; charset=windows-1252"), false), "x");
	}

	#[test]
	fn undeclared_legacy_bytes_and_stray_controls_still_render() {
		assert!(decode(b"<p>caf\xe9</p>", Some("text/html"), true).contains("café"));
		let bare = b"<meta http-equiv=Content-Type content='charset=windows-1251'><p>\x80</p>";
		assert!(decode(bare, None, true).contains('Ђ'));
		assert!(!decode(bare, Some("text/plain"), false).contains('Ђ'));
		let text = "a\x1b[1mb\u{85}c\tz".as_bytes();
		assert_eq!(decode(text, Some("text/plain"), false), "a[1mbc\tz");
	}
}
