//! Stateful line tokenizer for hashline patches.

pub use super::types::ParsedRange;
use super::{
	format::{
		HL_CUT_KEYWORD, HL_FILE_HASH_LENGTH, HL_FILE_HASH_SEP, HL_FILE_PREFIX, HL_FILE_SUFFIX,
		HL_MOVE_KEYWORD, HL_PUT_KEYWORD, HL_REM_KEYWORD, describe_anchor_examples,
	},
	messages::{ABORT_MARKER, BEGIN_PATCH_MARKER, END_PATCH_MARKER, json_quote},
	types::Anchor,
};
use crate::{error::EditError, scan};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BlockTarget {
	Replace { range: ParsedRange, register: Option<String> },
	Block { anchor: Anchor, register: Option<String> },
	InsertBefore { anchor: Anchor, register: Option<String> },
	InsertAfter { anchor: Anchor, register: Option<String> },
	InsertAfterBlock { anchor: Anchor, register: Option<String> },
	Cut { range: ParsedRange, register: Option<String> },
	CutBlock { anchor: Anchor, register: Option<String> },
	Bof { register: Option<String> },
	Eof { register: Option<String> },
	Rem,
	Move { dest: String },
}

macro_rules! reg_field {
	($s:expr) => {
		match $s {
			Self::Replace { register, .. }
			| Self::Block { register, .. }
			| Self::InsertBefore { register, .. }
			| Self::InsertAfter { register, .. }
			| Self::InsertAfterBlock { register, .. }
			| Self::Cut { register, .. }
			| Self::CutBlock { register, .. }
			| Self::Bof { register }
			| Self::Eof { register } => Some(register),
			Self::Rem | Self::Move { .. } => None,
		}
	};
}

impl BlockTarget {
	pub fn register(&self) -> Option<&str> {
		reg_field!(self).and_then(|r| r.as_deref())
	}

	const fn register_mut(&mut self) -> Option<&mut Option<String>> {
		reg_field!(self)
	}
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Token {
	Blank { line_num: u32 },
	EnvelopeBegin { line_num: u32 },
	EnvelopeEnd { line_num: u32 },
	Abort { line_num: u32 },
	Header { line_num: u32, path: String, file_hash: Option<String> },
	OpBlock { line_num: u32, target: BlockTarget, had_colon: bool },
	PayloadLiteral { line_num: u32, text: String },
	Raw { line_num: u32, text: String },
}

impl Token {
	pub const fn line_num(&self) -> u32 {
		match self {
			Self::Blank { line_num }
			| Self::EnvelopeBegin { line_num }
			| Self::EnvelopeEnd { line_num }
			| Self::Abort { line_num }
			| Self::Header { line_num, .. }
			| Self::OpBlock { line_num, .. }
			| Self::PayloadLiteral { line_num, .. }
			| Self::Raw { line_num, .. } => *line_num,
		}
	}
}

#[derive(Debug)]
pub struct Tokenizer {
	buffer:        String,
	next_line_num: u32,
	closed:        bool,
}
impl Default for Tokenizer {
	fn default() -> Self {
		Self::new()
	}
}

impl Tokenizer {
	pub const fn new() -> Self {
		Self { buffer: String::new(), next_line_num: 1, closed: false }
	}

	pub fn feed(&mut self, chunk: &str) -> Result<Vec<Token>, EditError> {
		if self.closed {
			return Err(EditError::parse("Tokenizer is closed; call reset() before reusing."));
		}
		if chunk.is_empty() {
			return Ok(Vec::new());
		}
		self.buffer.push_str(chunk);
		let (mut tokens, mut start) = (Vec::new(), 0);
		while let Some(offset) = self.buffer[start..].find('\n') {
			let end = start + offset;
			let line = self.buffer[start..end]
				.strip_suffix('\r')
				.unwrap_or_else(|| &self.buffer[start..end]);
			tokens.push(classify_line(line, self.next_line_num));
			self.next_line_num = self.next_line_num.saturating_add(1);
			start = end + 1;
		}
		self.buffer.drain(..start);
		Ok(tokens)
	}

	pub fn end(&mut self) -> Vec<Token> {
		if self.closed {
			return Vec::new();
		}
		self.closed = true;
		if self.buffer.is_empty() {
			return Vec::new();
		}
		let mut line = std::mem::take(&mut self.buffer);
		if line.ends_with('\r') {
			line.pop();
		}
		let token = classify_line(&line, self.next_line_num);
		self.next_line_num = self.next_line_num.saturating_add(1);
		vec![token]
	}

	pub fn reset(&mut self) {
		self.buffer.clear();
		self.next_line_num = 1;
		self.closed = false;
	}

	pub fn tokenize_all(&mut self, text: &str) -> Result<Vec<Token>, EditError> {
		self.reset();
		let mut t = self.feed(text)?;
		t.extend(self.end());
		Ok(t)
	}

	pub fn tokenize(&self, line: &str, line_num: u32) -> Token {
		classify_line(line, line_num)
	}

	pub fn is_op(&self, line: &str) -> bool {
		parse_hunk_header(line).is_some()
	}
}

pub fn split_hashline_lines(text: &str) -> Vec<String> {
	if text.is_empty() {
		return vec![String::new()];
	}
	text
		.split_inclusive('\n')
		.map(|l| {
			let l = l.strip_suffix('\n').unwrap_or(l);
			l.strip_suffix('\r').unwrap_or(l).to_string()
		})
		.collect()
}

pub fn parse_lid(raw: &str, line_num: u32) -> Result<Anchor, EditError> {
	let v = raw.trim();
	let line = (!v.is_empty() && !v.starts_with('0') && v.bytes().all(|b| b.is_ascii_digit()))
		.then(|| v.parse::<u32>().ok())
		.flatten();
	let Some(line) = line else {
		return Err(EditError::parse_at(
			format!(
				"line {line_num}: expected a line number such as {}; got {}. Use [PATH#hash] from \
				 your latest read for file-version binding.",
				describe_anchor_examples("119"),
				json_quote(raw)
			),
			line_num,
		));
	};
	Ok(Anchor { line })
}

pub fn is_hunk_header_text(text: &str) -> bool {
	let lead = text.trim_start();
	[HL_PUT_KEYWORD, HL_CUT_KEYWORD, HL_REM_KEYWORD, HL_MOVE_KEYWORD]
		.iter()
		.any(|k| lead.starts_with(k))
		&& parse_hunk_header(text).is_some()
}

pub fn op_labels(input: &str) -> Vec<String> {
	let Ok(tokens) = Tokenizer::new().tokenize_all(input) else {
		return Vec::new();
	};
	tokens
		.into_iter()
		.filter_map(|t| match t {
			Token::OpBlock { target, had_colon, .. } => Some(op_label(&target, had_colon)),
			_ => None,
		})
		.collect()
}

fn op_label(target: &BlockTarget, had_colon: bool) -> String {
	let span = |r: ParsedRange| {
		if r.start.line == r.end.line {
			"N.=N"
		} else {
			"N.=M"
		}
	};
	let (head, can_paste, is_cut) = match target {
		BlockTarget::Replace { range, .. } => (format!("PUT {}", span(*range)), false, false),
		BlockTarget::Block { .. } => ("PUT N*".into(), false, false),
		BlockTarget::InsertBefore { .. } => ("PUT <N".into(), true, false),
		BlockTarget::InsertAfter { .. } => ("PUT >N".into(), true, false),
		BlockTarget::Bof { .. } => ("PUT <1".into(), true, false),
		BlockTarget::Eof { .. } => ("PUT >$".into(), true, false),
		BlockTarget::InsertAfterBlock { .. } => ("PUT >N*".into(), true, false),
		BlockTarget::Cut { range, .. } => (format!("CUT {}", span(*range)), false, true),
		BlockTarget::CutBlock { .. } => ("CUT N*".into(), false, true),
		BlockTarget::Rem => return "REM".to_string(),
		BlockTarget::Move { .. } => return "MV".to_string(),
	};
	let suf = match (target.register().is_some(), had_colon) {
		(true, true) => " @reg: (invalid)",
		(true, false) => " @reg",
		(false, true) if is_cut => ": (invalid)",
		(false, true) => ":",
		(false, false) if is_cut || can_paste => "",
		(false, false) => " (invalid)",
	};
	format!("{head}{suf}")
}

fn parse_number_prefix(raw: &str) -> Option<(u32, usize)> {
	let (d, _) = scan::digits(raw)?;
	(!d.starts_with('0'))
		.then(|| d.parse().ok().map(|n| (n, d.len())))
		.flatten()
}

fn parse_range(raw: &str) -> Option<(ParsedRange, usize, bool)> {
	let leading = raw.len() - raw.trim_start().len();
	let (start, used) = parse_number_prefix(&raw[leading..])?;
	let (mut cursor, mut saw_sep) = (leading + used, false);
	while let Some(ch) = raw[cursor..]
		.chars()
		.next()
		.filter(|c| c.is_whitespace() || matches!(c, '-' | '.' | '=' | '…'))
	{
		saw_sep |= !ch.is_whitespace();
		cursor += ch.len_utf8();
	}
	if let Some((end, count)) = parse_number_prefix(&raw[cursor..]) {
		cursor += count;
		while raw
			.as_bytes()
			.get(cursor)
			.is_some_and(u8::is_ascii_whitespace)
		{
			cursor += 1;
		}
		return Some((
			ParsedRange { start: Anchor { line: start }, end: Anchor { line: end } },
			cursor,
			true,
		));
	}
	let dangling =
		saw_sep && (cursor == raw.len() || matches!(raw.as_bytes().get(cursor), Some(b':' | b'@')));
	Some((
		ParsedRange { start: Anchor { line: start }, end: Anchor { line: start } },
		cursor,
		dangling,
	))
}

fn parse_register_and_colon(raw: &str, mut target: BlockTarget) -> Option<(BlockTarget, bool)> {
	let mut rest = raw.trim_start();
	if let Some(reg_raw) = rest.strip_prefix('@') {
		let len = reg_raw
			.bytes()
			.take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
			.count();
		if len == 0 || len > 64 {
			return None;
		}
		if let Some(slot) = target.register_mut() {
			*slot = Some(reg_raw[..len].to_string());
		}
		rest = reg_raw[len..].trim_start();
	}
	let had_colon = rest.starts_with(':');
	if had_colon {
		rest = rest[1..].trim_start();
	}
	rest.is_empty().then_some((target, had_colon))
}

fn parse_range_or_block(raw: &str, is_cut: bool) -> Option<(BlockTarget, bool)> {
	let rest = raw.trim_start();
	let (range, used, had_sep) = parse_range(rest)?;
	let tail = &rest[used..];
	if let Some(tail) = tail.strip_prefix('*') {
		if had_sep {
			return None;
		}
		let t = if is_cut {
			BlockTarget::CutBlock { anchor: range.start, register: None }
		} else {
			BlockTarget::Block { anchor: range.start, register: None }
		};
		return parse_register_and_colon(tail, t);
	}
	let t = if is_cut {
		BlockTarget::Cut { range, register: None }
	} else {
		BlockTarget::Replace { range, register: None }
	};
	parse_register_and_colon(tail, t)
}

fn parse_put_target(raw: &str) -> Option<(BlockTarget, bool)> {
	let rest = raw.trim_start();
	if let Some(after) = rest.strip_prefix('>').map(str::trim_start) {
		if let Some(tail) = after.strip_prefix('$') {
			return parse_register_and_colon(tail, BlockTarget::Eof { register: None });
		}
		let (line, used) = parse_number_prefix(after)?;
		let (target, tail) = match after[used..].strip_prefix('*') {
			Some(t) => (BlockTarget::InsertAfterBlock { anchor: Anchor { line }, register: None }, t),
			None => {
				(BlockTarget::InsertAfter { anchor: Anchor { line }, register: None }, &after[used..])
			},
		};
		return parse_register_and_colon(tail, target);
	}
	if let Some(after) = rest.strip_prefix('<').map(str::trim_start) {
		let (line, used) = parse_number_prefix(after)?;
		let tail = after[used..]
			.strip_prefix('*')
			.unwrap_or_else(|| &after[used..]);
		let target = if line == 1 {
			BlockTarget::Bof { register: None }
		} else {
			BlockTarget::InsertBefore { anchor: Anchor { line }, register: None }
		};
		return parse_register_and_colon(tail, target);
	}
	parse_range_or_block(rest, false)
}

fn keyword_tail<'a>(line: &'a str, kw: &str) -> Option<&'a str> {
	let rest = line.strip_prefix(kw)?;
	(rest.is_empty()
		|| rest.starts_with(':')
		|| rest.chars().next().is_some_and(char::is_whitespace))
	.then_some(rest)
}

fn parse_hunk_header(line: &str) -> Option<(BlockTarget, bool)> {
	let line = line.trim();
	if let Some(rest) = keyword_tail(line, HL_REM_KEYWORD) {
		return rest.trim().is_empty().then_some((BlockTarget::Rem, false));
	}
	if let Some(rest) = keyword_tail(line, HL_MOVE_KEYWORD) {
		let raw = rest.trim();
		let dest = raw
			.strip_circumfix('"', '"')
			.or_else(|| raw.strip_circumfix('\'', '\''))
			.or_else(|| (!raw.starts_with(['"', '\''])).then_some(raw))?;
		return (!dest.is_empty()).then_some((BlockTarget::Move { dest: dest.to_string() }, false));
	}
	if let Some(rest) = keyword_tail(line, HL_PUT_KEYWORD) {
		return parse_put_target(rest);
	}
	keyword_tail(line, HL_CUT_KEYWORD).and_then(|rest| parse_range_or_block(rest, true))
}

pub fn header_path_has_orphan_bracket(path: &str) -> bool {
	let mut depth = 0u32;
	for b in path.bytes() {
		match b {
			b'[' => depth += 1,
			b']' if depth == 0 => return true,
			b']' => depth -= 1,
			_ => {},
		}
	}
	false
}

fn parse_header(line: &str) -> Option<(String, Option<String>)> {
	let body = line
		.trim_end()
		.strip_circumfix(HL_FILE_PREFIX, HL_FILE_SUFFIX)?;
	if body.is_empty() {
		return None;
	}
	if let Some((path, hash)) = body.rsplit_once(HL_FILE_HASH_SEP) {
		if path.is_empty()
			|| header_path_has_orphan_bracket(path)
			|| hash.len() != HL_FILE_HASH_LENGTH
			|| !hash.bytes().all(|b| b.is_ascii_hexdigit())
		{
			return None;
		}
		return Some((path.to_string(), Some(hash.to_ascii_uppercase())));
	}
	(!header_path_has_orphan_bracket(body)).then(|| (body.to_string(), None))
}

fn classify_line(line: &str, line_num: u32) -> Token {
	if line.is_empty() {
		return Token::Blank { line_num };
	}
	match line.trim_end() {
		BEGIN_PATCH_MARKER => Token::EnvelopeBegin { line_num },
		END_PATCH_MARKER => Token::EnvelopeEnd { line_num },
		ABORT_MARKER => Token::Abort { line_num },
		_ => {
			if let Some((path, file_hash)) = parse_header(line) {
				Token::Header { line_num, path, file_hash }
			} else if let Some((target, had_colon)) = parse_hunk_header(line) {
				Token::OpBlock { line_num, target, had_colon }
			} else if let Some(text) = line.strip_prefix('+') {
				Token::PayloadLiteral { line_num, text: text.to_string() }
			} else {
				Token::Raw { line_num, text: line.to_string() }
			}
		},
	}
}
