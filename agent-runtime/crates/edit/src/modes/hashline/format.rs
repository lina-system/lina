//! Hashline syntax constants and display helpers.

use super::types::Cursor;

const DIGITS2: &[u8; 200] = b"\
0001020304050607080910111213141516171819\
2021222324252627282930313233343536373839\
4041424344454647484950515253545556575859\
6061626364656667686970717273747576777879\
8081828384858687888990919293949596979899";

#[inline]
pub(crate) fn push_u32_bytes(out: &mut Vec<u8>, mut n: u32) {
	if n < 10 {
		out.push(b'0' + n as u8);
		return;
	}
	let mut buf = [0u8; 10];
	let mut i = buf.len();
	while n >= 100 {
		let d = (n % 100) as usize * 2;
		n /= 100;
		i -= 2;
		buf[i] = DIGITS2[d];
		buf[i + 1] = DIGITS2[d + 1];
	}
	if n >= 10 {
		let d = n as usize * 2;
		i -= 2;
		buf[i] = DIGITS2[d];
		buf[i + 1] = DIGITS2[d + 1];
	} else {
		i -= 1;
		buf[i] = b'0' + n as u8;
	}
	out.extend_from_slice(&buf[i..]);
}

#[inline]
pub(crate) fn push_u32(out: &mut String, n: u32) {
	// SAFETY: `push_u32_bytes` appends ASCII digits only.
	push_u32_bytes(unsafe { out.as_mut_vec() }, n);
}

/// File-header opening delimiter.
pub const HL_FILE_PREFIX: &str = "[";
/// File-header closing delimiter.
pub const HL_FILE_SUFFIX: &str = "]";
/// Literal payload-row sigil.
pub const HL_PAYLOAD_REPLACE: &str = "+";
/// Write-hunk keyword.
pub const HL_PUT_KEYWORD: &str = "PUT";
/// Cut-hunk keyword.
pub const HL_CUT_KEYWORD: &str = "CUT";
/// Whole-file removal keyword.
pub const HL_REM_KEYWORD: &str = "REM";
/// Whole-file move keyword.
pub const HL_MOVE_KEYWORD: &str = "MV";
/// Header/body delimiter.
pub const HL_HEADER_COLON: &str = ":";
/// Before-anchor gap sigil.
pub const HL_GAP_BEFORE: &str = "<";
/// After-anchor gap sigil.
pub const HL_GAP_AFTER: &str = ">";
/// Syntactic-block locator suffix.
pub const HL_BLOCK_SUFFIX: &str = "*";
/// End-of-file anchor.
pub const HL_EOF_ANCHOR: &str = "$";
/// Clipboard-register sigil.
pub const HL_REGISTER_SIGIL: &str = "@";
/// Path/tag separator.
pub const HL_FILE_HASH_SEP: &str = "#";
/// Canonical inclusive-range separator.
pub const HL_RANGE_SEP: &str = ".=";
/// Numbered-line body separator.
pub const HL_LINE_BODY_SEP: &str = ":";
/// Number of hexadecimal characters in a snapshot tag.
pub const HL_FILE_HASH_LENGTH: usize = 4;
/// Representative snapshot tags used in diagnostics.
pub const HL_FILE_HASH_EXAMPLES: [&str; 3] = ["1A2B", "3C4D", "9F3E"];

/// Whether a snapshot tag has the required four hexadecimal digits.
pub(super) fn is_snapshot_tag(tag: &str) -> bool {
	tag.len() == HL_FILE_HASH_LENGTH && tag.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Format a concrete replacement hunk header.
pub fn format_replace_header(start: u32, end: u32) -> String {
	format!("PUT {start}.={end}:")
}
/// Format a concrete cut hunk header.
pub fn format_cut_header(start: u32, end: u32) -> String {
	format!("CUT {start}.={end}")
}
/// Format a gap locator.
pub fn format_gap_locator(cursor: Cursor) -> String {
	match cursor {
		Cursor::Bof => "<1".into(),
		Cursor::Eof => ">$".into(),
		Cursor::BeforeAnchor(a) => format!("<{}", a.line),
		Cursor::AfterAnchor(a) => format!(">{}", a.line),
	}
}
/// Format an insertion hunk header.
pub fn format_insert_header(cursor: Cursor) -> String {
	format!("PUT {}:", format_gap_locator(cursor))
}
/// Format a named clipboard register.
pub fn format_register(name: &str) -> String {
	format!("@{name}")
}
/// Format representative line anchors for a diagnostic.
pub fn describe_anchor_examples(line_prefix: &str) -> String {
	let examples = if line_prefix.is_empty() {
		["160".to_string(), "42".to_string(), "7".to_string()]
	} else {
		let shortened = line_prefix
			.char_indices()
			.next_back()
			.map_or("4", |(index, _)| &line_prefix[..index]);
		[
			line_prefix.to_string(),
			format!("{}2", if shortened.is_empty() { "4" } else { shortened }),
			"7".to_string(),
		]
	};
	examples.map(|example| format!("\"{example}\"")).join(", ")
}
/// Format a file section header.
pub fn format_hashline_header(path: &str, tag: &str) -> String {
	let mut out = String::with_capacity(path.len() + tag.len() + 3);
	out.push('[');
	out.push_str(path);
	out.push('#');
	out.push_str(tag);
	out.push(']');
	out
}
/// Format one numbered source line.
pub fn format_numbered_line(line_number: u32, line: &str) -> String {
	let mut output = String::with_capacity(line.len() + 11);
	write_numbered_line(&mut output, line_number, line);
	output
}
/// Append one numbered source line to `output`: the single definition of the
/// numbered-row encoding.
#[inline]
fn write_numbered_line(output: &mut String, line_number: u32, line: &str) {
	push_u32(output, line_number);
	output.push(':');
	output.push_str(line);
}
/// Split text into lines addressable by hashline anchors.
pub fn split_addressable_file_lines(text: &str) -> Vec<&str> {
	let mut lines: Vec<_> = text.split('\n').collect();
	if text.ends_with('\n') {
		lines.pop();
	}
	lines
}
/// Append every LF-delimited numbered row of `text` into `out` (cleared
/// first), including a terminal blank sentinel.
pub fn format_numbered_lines_into(text: &str, start_line: u32, out: &mut Vec<u8>) {
	out.clear();
	let est_lines = (text.len() >> 4).max(16);
	let digits = start_line.max(1000).ilog10() as usize + 2;
	out.reserve(text.len() + est_lines * digits);
	let mut number = start_line;
	for (i, line) in text.split('\n').enumerate() {
		if i > 0 {
			out.push(b'\n');
		}
		push_u32_bytes(out, number);
		out.push(b':');
		out.extend_from_slice(line.as_bytes());
		number = number.saturating_add(1);
	}
}

/// Format every LF-delimited row, including a terminal blank sentinel.
pub fn format_numbered_lines(text: &str, start_line: u32) -> String {
	let mut out = Vec::new();
	format_numbered_lines_into(text, start_line, &mut out);
	// SAFETY: only ASCII digits, `:`, `\n`, and slices of valid UTF-8 `text`
	// were appended.
	unsafe { String::from_utf8_unchecked(out) }
}
/// Compute the normalized four-hex content tag.
pub use crate::store::file_hash as compute_file_hash;
