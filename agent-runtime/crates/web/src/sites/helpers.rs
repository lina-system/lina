//! Shared routing, decoding, JSON, DOM, and Markdown builders for site
//! handlers.

use std::{borrow::Cow, fmt, fmt::Write as _, ops::Range};

use serde_json::Value;
use url::Url;

use super::{Action, Context, Done, Fetch, arr_of, fetch, format_number, iso_date, str_of, u64_of};
use crate::dom::{Doc, Element, Node};

/// True when `url`'s host matches one of `hosts` (exact, lowercase).
#[inline]
pub fn host_is(url: &Url, hosts: &[&str]) -> bool {
	url.host_str().is_some_and(|h| hosts.contains(&h))
}

/// Non-empty path segments of `url`.
#[inline]
pub fn path_segs(url: &Url) -> Option<Vec<&str>> {
	Some(url.path_segments()?.filter(|s| !s.is_empty()).collect())
}

/// Check `host_is(url, hosts)` and return non-empty path segments.
#[inline]
pub fn host_segs<'a>(url: &'a Url, hosts: &[&str]) -> Option<Vec<&'a str>> {
	host_is(url, hosts).then(|| path_segs(url)).flatten()
}

/// First query parameter value matching `key`.
#[inline]
pub fn query_param<'a>(url: &'a Url, key: &str) -> Option<Cow<'a, str>> {
	url.query_pairs().find(|(k, _)| k == key).map(|(_, v)| v)
}

/// True when `text` is non-empty ASCII digits.
#[inline]
pub fn is_digits(text: &str) -> bool {
	!text.is_empty() && text.bytes().all(|b| b.is_ascii_digit())
}

/// Leading decimal integer (`parseInt(s, 10)` style).
pub fn leading_int(text: &str) -> Option<i64> {
	let s = text.trim_start();
	let rest = s.strip_prefix(['+', '-']).unwrap_or(s);
	let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
	(digits > 0)
		.then(|| s[..s.len() - rest.len() + digits].parse().ok())
		.flatten()
}

/// Strip an ASCII case-insensitive prefix.
pub fn strip_prefix_icase<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
	let (head, tail) = text.split_at_checked(prefix.len())?;
	head.eq_ignore_ascii_case(prefix).then_some(tail)
}

/// Strip an ASCII case-insensitive suffix.
pub fn strip_suffix_icase<'a>(text: &'a str, suffix: &str) -> Option<&'a str> {
	let at = text.len().checked_sub(suffix.len())?;
	let (head, tail) = text.split_at_checked(at)?;
	tail.eq_ignore_ascii_case(suffix).then_some(head)
}

/// Fetch `url` with `Accept: application/json`, parse JSON, and pass to `next`.
pub fn fetch_json(
	url: impl Into<String>,
	next: impl FnOnce(Value, &Context) -> Option<Action> + Send + 'static,
) -> Option<Action> {
	fetch(Fetch::get(url).accept_json(), move |reply, ctx| next(reply.json_value()?, ctx))
}

/// Percent-decode `%XX` escapes; invalid escapes pass through
/// (`decodeURIComponent`-lossy).
pub fn decode_lossy(text: &str) -> String {
	if !text.contains('%') {
		return text.to_owned();
	}
	let bytes = text.as_bytes();
	let mut out = Vec::with_capacity(bytes.len());
	let mut i = 0;
	while i < bytes.len() {
		if bytes[i] == b'%'
			&& i + 2 < bytes.len()
			&& let (Some(h), Some(l)) = (hex_digit(bytes[i + 1]), hex_digit(bytes[i + 2]))
		{
			out.push((h << 4) | l);
			i += 3;
		} else {
			out.push(bytes[i]);
			i += 1;
		}
	}
	String::from_utf8_lossy(&out).into_owned()
}

#[inline]
const fn hex_digit(byte: u8) -> Option<u8> {
	match byte {
		b'0'..=b'9' => Some(byte - b'0'),
		b'a'..=b'f' => Some(byte - b'a' + 10),
		b'A'..=b'F' => Some(byte - b'A' + 10),
		_ => None,
	}
}

/// Boolean at `key`, defaulting to `false`.
#[inline]
pub fn flag(val: &Value, key: &str) -> bool {
	val.get(key).and_then(Value::as_bool).unwrap_or(false)
}

/// First non-empty string value matching any key in `keys`.
pub fn first_str<'a>(val: &'a Value, keys: &[&str]) -> Option<&'a str> {
	keys.iter().find_map(|k| str_of(val, k))
}

/// Compact count string from `u64_of(val, key)`.
pub fn count_str(val: &Value, key: &str) -> String {
	format_number(u64_of(val, key).unwrap_or(0) as f64)
}

/// ISO `YYYY-MM-DD` date prefix from `str_of(val, key)`.
pub fn date_of<'a>(val: &'a Value, key: &str) -> Option<&'a str> {
	str_of(val, key).and_then(iso_date)
}

/// Non-empty trimmed string field at `field` inside objects of `arr_of(val,
/// arr_key)`.
pub fn field_strs<'a>(val: &'a Value, arr_key: &str, field: &str) -> Vec<&'a str> {
	arr_of(val, arr_key)
		.iter()
		.filter_map(|item| str_of(item, field))
		.collect()
}

/// Non-empty string items of `arr_of(val, key)` (untrimmed).
pub fn raw_strs<'a>(val: &'a Value, key: &str) -> Vec<&'a str> {
	arr_of(val, key)
		.iter()
		.filter_map(Value::as_str)
		.filter(|s| !s.is_empty())
		.collect()
}

/// Push `item` only when not already present.
pub fn push_unique<T: PartialEq>(values: &mut Vec<T>, item: T) {
	if !values.contains(&item) {
		values.push(item);
	}
}

/// Format seconds as `H:MM:SS` or `M:SS`.
pub fn fmt_duration(total: u64) -> String {
	let (h, m, s) = (total / 3600, total % 3600 / 60, total % 60);
	if h > 0 {
		format!("{h}:{m:02}:{s:02}")
	} else {
		format!("{m}:{s:02}")
	}
}

/// Concise Markdown builder matching site-handler output conventions exactly.
#[derive(Default)]
pub struct Md(pub String);

impl Md {
	/// Start with `# <title>\n\n`.
	pub fn new(title: impl fmt::Display) -> Self {
		let mut s = String::with_capacity(512);
		let _ = write!(s, "# {title}\n\n");
		Self(s)
	}

	/// Start empty.
	pub fn empty() -> Self {
		Self(String::with_capacity(512))
	}

	/// Append `<desc>\n\n` if `Some`.
	pub fn desc(&mut self, text: Option<impl fmt::Display>) -> &mut Self {
		if let Some(t) = text {
			let _ = write!(self.0, "{t}\n\n");
		}
		self
	}

	/// Append `**<label>:** <value>\n` if `value` is `Some`.
	pub fn kv(&mut self, label: &str, value: Option<impl fmt::Display>) -> &mut Self {
		if let Some(v) = value {
			let _ = writeln!(self.0, "**{label}:** {v}");
		}
		self
	}

	/// Append `**<label>:** <value>\n` unconditionally.
	pub fn kv_req(&mut self, label: &str, value: impl fmt::Display) -> &mut Self {
		let _ = writeln!(self.0, "**{label}:** {value}");
		self
	}

	/// Emit `**<label>:** <str_of(val, key)>\n` for each present pair.
	pub fn kvs(&mut self, val: &Value, pairs: &[(&str, &str)]) -> &mut Self {
		for &(label, key) in pairs {
			self.kv(label, str_of(val, key));
		}
		self
	}

	/// Append `**<label>:** <items joined by ", ">\n` if non-empty.
	pub fn list_kv(&mut self, label: &str, items: &[impl AsRef<str>]) -> &mut Self {
		if !items.is_empty() {
			let _ = write!(self.0, "**{label}:** ");
			for (i, item) in items.iter().enumerate() {
				if i > 0 {
					self.0.push_str(", ");
				}
				self.0.push_str(item.as_ref());
			}
			self.0.push('\n');
		}
		self
	}

	/// Append non-empty `**Label:** value` pairs joined by `sep` plus `\n`.
	pub fn row_sep(&mut self, sep: &str, fields: &[(&str, Option<&str>)]) -> &mut Self {
		let mut first = true;
		for &(label, val) in fields {
			let Some(v) = val else { continue };
			if !first {
				self.0.push_str(sep);
			}
			first = false;
			let _ = write!(self.0, "**{label}:** {v}");
		}
		if !first {
			self.0.push('\n');
		}
		self
	}

	/// Append non-empty `**Label:** value` pairs joined by `" · "` plus `\n`.
	pub fn row(&mut self, fields: &[(&str, Option<&str>)]) -> &mut Self {
		self.row_sep(" · ", fields)
	}

	/// Append non-empty `**Label:** value` pairs joined by `" · "` with owned
	/// values.
	pub fn row_str(&mut self, fields: &[(&str, Option<String>)]) -> &mut Self {
		let mut first = true;
		for (label, val) in fields {
			let Some(v) = val else { continue };
			if !first {
				self.0.push_str(" · ");
			}
			first = false;
			let _ = write!(self.0, "**{label}:** {v}");
		}
		if !first {
			self.0.push('\n');
		}
		self
	}

	/// Append `\n## <heading>\n\n`.
	pub fn h2(&mut self, heading: impl fmt::Display) -> &mut Self {
		let _ = write!(self.0, "\n## {heading}\n\n");
		self
	}

	/// Append `\n## <heading>\n\n` followed by `- <item>\n` lines if `items` is
	/// non-empty.
	pub fn bullets(&mut self, heading: impl fmt::Display, items: &[impl fmt::Display]) -> &mut Self {
		if !items.is_empty() {
			self.h2(heading);
			for item in items {
				let _ = writeln!(self.0, "- {item}");
			}
		}
		self
	}

	/// Append `\n## <heading> (<len>)\n\n` followed by `- <item>\n` lines if
	/// non-empty.
	pub fn bullets_counted(&mut self, heading: &str, items: &[impl fmt::Display]) -> &mut Self {
		if !items.is_empty() {
			let _ = write!(self.0, "\n## {heading} ({})\n\n", items.len());
			for item in items {
				let _ = writeln!(self.0, "- {item}");
			}
		}
		self
	}

	/// Append `\n## <heading>\n\n<body>\n` if `body` is `Some`.
	pub fn section(&mut self, heading: &str, body: Option<impl fmt::Display>) -> &mut Self {
		if let Some(b) = body {
			let _ = write!(self.0, "\n## {heading}\n\n{b}\n");
		}
		self
	}

	/// Append `\n---\n\n## <heading>\n\n<body>\n` if `body` is `Some`.
	pub fn hr_section(&mut self, heading: &str, body: Option<impl fmt::Display>) -> &mut Self {
		if let Some(b) = body {
			let _ = write!(self.0, "\n---\n\n## {heading}\n\n{b}\n");
		}
		self
	}

	/// Append `\n## <heading>\n\n```<lang>\n<body>\n```\n` if `body` is `Some`.
	pub fn code_section(&mut self, heading: &str, lang: &str, body: Option<&str>) -> &mut Self {
		if let Some(b) = body {
			let _ = write!(self.0, "\n## {heading}\n\n```{lang}\n{}\n```\n", b.trim());
		}
		self
	}

	/// Append formatted arguments.
	pub fn fmt(&mut self, args: fmt::Arguments<'_>) -> &mut Self {
		let _ = self.0.write_fmt(args);
		self
	}

	/// Append raw text.
	pub fn raw(&mut self, text: &str) -> &mut Self {
		self.0.push_str(text);
		self
	}

	/// Append one newline.
	pub fn nl(&mut self) -> &mut Self {
		self.0.push('\n');
		self
	}

	/// Finish into `String`.
	pub fn finish(self) -> String {
		self.0
	}

	/// Finish directly as `Option<Action>`.
	pub fn done(
		&mut self,
		method: &'static str,
		title: impl Into<String>,
		note: impl Into<String>,
	) -> Option<Action> {
		Done::new(std::mem::take(&mut self.0), method)
			.title(title)
			.note(note)
			.finish()
	}
}

/// Elements in `range` in document order with their arena index.
pub fn dom_elements<'a>(
	doc: &'a Doc<'a>,
	range: Range<usize>,
) -> impl Iterator<Item = (usize, Element<'a>)> + 'a {
	range.filter_map(move |index| doc.tag(index).map(|el| (index, el)))
}

/// First element in `range` matching `pred`.
pub fn dom_find<'a>(
	doc: &'a Doc<'a>,
	range: Range<usize>,
	pred: impl Fn(Element<'_>) -> bool,
) -> Option<(usize, Element<'a>)> {
	dom_elements(doc, range).find(|&(_, el)| pred(el))
}

/// All elements in `range` matching `pred`.
pub fn dom_find_all<'a>(
	doc: &'a Doc<'a>,
	range: Range<usize>,
	pred: impl Fn(Element<'_>) -> bool,
) -> Vec<(usize, Element<'a>)> {
	dom_elements(doc, range)
		.filter(|&(_, el)| pred(el))
		.collect()
}

/// Whether `el`'s `class` attribute contains token `class`.
pub fn dom_has_class(el: Element<'_>, class: &str) -> bool {
	el.attr("class")
		.is_some_and(|c| c.split_ascii_whitespace().any(|t| t == class))
}

/// Concatenated text of all descendants in `range`.
pub fn dom_text(doc: &Doc<'_>, range: Range<usize>) -> String {
	let mut out = String::new();
	for node in doc.iter_range(range) {
		if let Node::Text(text) = node {
			out.push_str(text);
		}
	}
	out
}

/// Escape `&`, `<`, `>`, and optionally `"` into `out`.
pub fn dom_escape(text: &str, quote: bool, out: &mut String) {
	for ch in text.chars() {
		match ch {
			'&' => out.push_str("&amp;"),
			'<' => out.push_str("&lt;"),
			'>' => out.push_str("&gt;"),
			'"' if quote => out.push_str("&quot;"),
			_ => out.push(ch),
		}
	}
}
