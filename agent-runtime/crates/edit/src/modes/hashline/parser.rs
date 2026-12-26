//! Token-driven parser for hashline section bodies.

use std::{
	collections::{BTreeMap, BTreeSet, HashMap, HashSet},
	fmt,
};

pub use super::messages::AbsoluteRangeOp;
use super::{
	format::is_snapshot_tag,
	input::Parsed,
	messages::{self, json_quote},
	prefixes::{is_read_metadata_line, strip_one_leading_hashline_prefix},
	tokenizer::{BlockTarget, Token, Tokenizer, is_hunk_header_text},
	types::{Anchor, BlockMode, BlockSpan, Cursor, Edit, FileOp, ParsedRange, PasteTarget},
};
use crate::{error::EditError, scan};

const MAX_EXPANDED_RANGE_LINES: u32 = 100_000;
const REM_TAKES_NO_BODY: &str = "`REM` deletes the whole file and takes no body rows or line ops \
                                 other than bodyless `CUT`s. Issue it alone under the header, or \
                                 after the `CUT`s that capture lines to move.";
const MOVE_TAKES_NO_BODY: &str = "`MV DEST` does not take body rows. Put line edits above the \
                                  `MV` row; the destination path follows `MV` on the same line.";
const COLONLESS_SPAN_PUT: &str = "Colonless `PUT` is clipboard-backed, and span targets need a \
                                  named register (`PUT 5.=9 @name`); the anonymous register \
                                  pastes only at gaps (`PUT >40`). To write literal content, add \
                                  `:` and `+TEXT` body rows.";
const EMPTY_PUT_AUTO_CUT: &str =
	"Interpreted an empty `PUT` body as deletion. Use `CUT N.=M` or `CUT N*` for bodyless deletes.";
const EMPTY_INSERT: &str = "`PUT <N:` / `PUT >N:` promises body rows and got none. Write `+TEXT` \
                            rows, or drop the `:` to paste a register (`PUT >N` = anonymous, `PUT \
                            >N @name` = named).";

pub(super) fn is_unified_hunk_header(line: &str) -> bool {
	fn sp(s: &str) -> Option<&str> {
		match s.as_bytes() {
			[b' ', b'!'..=b'~', ..] => Some(&s[1..]),
			_ => scan::space(s),
		}
	}
	fn rng(s: &str) -> Option<&str> {
		scan::digits(s.strip_prefix(['-', '+']).unwrap_or(s))
			.and_then(|(_, r)| scan::digits(r.strip_prefix(',')?))
			.map(|(_, r)| r)
	}
	line
		.strip_prefix("@@")
		.and_then(sp)
		.and_then(rng)
		.and_then(sp)
		.and_then(rng)
		.and_then(sp)
		.is_some_and(|r| r.starts_with("@@"))
}

fn is_header_shaped(line: &str) -> bool {
	let line = line.trim_start();
	if let Some(body) = line.strip_prefix('[') {
		return body
			.trim_end()
			.strip_suffix(']')
			.and_then(|b| b.rsplit_once('#'))
			.is_some_and(|(p, t)| !p.is_empty() && is_snapshot_tag(t) && !p.contains(']'));
	}
	let len = match line.as_bytes().first() {
		Some(b'P' | b'C' | b'R') => 3,
		Some(b'M') => 2,
		_ => return false,
	};
	line.split_at_checked(len).is_some_and(|(v, r)| {
		matches!(v, "PUT" | "CUT" | "REM" | "MV") && (r.is_empty() || scan::space(r).is_some())
	})
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidAbsoluteRange {
	pub patch_line: u32,
	pub start_line: u32,
	pub end_line:   u32,
	pub op:         AbsoluteRangeOp,
	pub register:   Option<String>,
	pub block:      Option<BlockSpan>,
}

impl InvalidAbsoluteRange {
	pub fn message(&self) -> String {
		messages::invalid_absolute_range_message(
			self.patch_line,
			self.start_line,
			self.end_line,
			self.op,
			self.block,
			self.register.as_deref(),
		)
	}

	#[must_use]
	pub fn with_block(&self, block: BlockSpan) -> Self {
		Self { block: Some(block), ..self.clone() }
	}
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseFailure {
	InvalidAbsoluteRange(InvalidAbsoluteRange),
	Other(String),
}
impl fmt::Display for ParseFailure {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			Self::InvalidAbsoluteRange(e) => f.write_str(&e.message()),
			Self::Other(m) => f.write_str(m),
		}
	}
}
impl From<ParseFailure> for EditError {
	fn from(v: ParseFailure) -> Self {
		Self::parse(v.to_string())
	}
}

#[derive(Debug, Clone)]
struct PayloadRow {
	text:     String,
	line_num: u32,
	bare:     bool,
	minus:    bool,
}
#[derive(Debug, Clone)]
struct Pending {
	target:          BlockTarget,
	line_num:        u32,
	payloads:        Vec<PayloadRow>,
	had_colon:       bool,
	deferred_blanks: Vec<PayloadRow>,
}

#[derive(Default)]
pub struct Executor {
	edits:                    Vec<Edit>,
	warnings:                 Vec<String>,
	edit_index:               u32,
	pending:                  Option<Pending>,
	file_op:                  Option<FileOp>,
	terminated:               bool,
	skippable_comments:       Vec<(u32, String)>,
	recovered_snapshot_lines: HashSet<u32>,
}

impl Executor {
	pub fn new() -> Self {
		Self::default()
	}

	pub fn push(&mut self, token: Token) -> Result<(), ParseFailure> {
		self.feed(token)
	}

	pub fn end(&mut self) -> Result<Parsed, ParseFailure> {
		std::mem::take(self).finish(false)
	}

	pub fn reset(&mut self) {
		*self = Self::default();
	}

	fn warn_once(&mut self, w: &str) {
		if !self.warnings.iter().any(|x| x == w) {
			self.warnings.push(w.to_string());
		}
	}

	fn close_section(&mut self) -> Result<(), ParseFailure> {
		if self.terminated {
			return Ok(());
		}
		self.consume_comments()?;
		self.flush_pending()
	}

	fn consume_comments(&mut self) -> Result<(), ParseFailure> {
		for (line, text) in std::mem::take(&mut self.skippable_comments) {
			self.handle_raw(&text, line)?;
		}
		Ok(())
	}

	fn feed(&mut self, token: Token) -> Result<(), ParseFailure> {
		if self.terminated {
			return Ok(());
		}
		match token {
			Token::EnvelopeBegin { .. } => self.consume_comments(),
			Token::EnvelopeEnd { .. } => {
				self.consume_comments()?;
				self.terminated = true;
				Ok(())
			},
			Token::Abort { .. } => {
				self.terminated = true;
				Ok(())
			},
			Token::Header { .. } => self.close_section(),
			Token::Blank { line_num } => {
				self.consume_comments()?;
				self.handle_blank("", line_num);
				Ok(())
			},
			Token::PayloadLiteral { line_num, text } => {
				self.consume_comments()?;
				self.handle_literal(&text, line_num)
			},
			Token::Raw { line_num, text } => {
				if self.pending.is_none() && text.trim_start().starts_with('#') {
					self.skippable_comments.push((line_num, text));
					return Ok(());
				}
				self.consume_comments()?;
				self.handle_raw(&text, line_num)
			},
			Token::OpBlock { line_num, target, had_colon } => {
				self.skippable_comments.clear();
				match &target {
					BlockTarget::Replace { range, register } => {
						validate_range(*range, line_num, AbsoluteRangeOp::Replace, register.as_deref())?;
					},
					BlockTarget::Cut { range, register } => {
						validate_range(*range, line_num, AbsoluteRangeOp::Cut, register.as_deref())?;
					},
					_ => {},
				}
				if had_colon && matches!(target, BlockTarget::Cut { .. } | BlockTarget::CutBlock { .. })
				{
					self.warn_once(
						"Ignored a trailing `:` on bodyless `CUT`. Prefer `CUT N.=M` / `CUT N*` without \
						 a colon.",
					);
				}
				if had_colon
					&& !matches!(target, BlockTarget::Rem | BlockTarget::Move { .. })
					&& target.register().is_some()
				{
					return fail_at(
						line_num,
						"`PUT … @name` pastes the register and never takes `:` — the colon promises \
						 body rows. Drop the colon (`PUT >40 @name`), or drop `@name` and write `+TEXT` \
						 body rows.",
					);
				}
				self.flush_pending()?;
				match target {
					BlockTarget::Rem => self.set_file_op(FileOp::Rem, line_num),
					BlockTarget::Move { dest } => self.set_file_op(FileOp::Move { dest }, line_num),
					target => {
						self.pending = Some(Pending {
							target,
							line_num,
							payloads: Vec::new(),
							had_colon,
							deferred_blanks: Vec::new(),
						});
						Ok(())
					},
				}
			},
		}
	}

	fn finish(mut self, streaming: bool) -> Result<Parsed, ParseFailure> {
		self.consume_comments()?;
		if !streaming
			|| self
				.pending
				.as_ref()
				.is_some_and(|p| !p.payloads.is_empty() || complete_bodyless(p))
		{
			self.flush_pending()?;
		} else {
			self.pending = None;
		}
		if matches!(self.file_op, Some(FileOp::Rem)) && !only_cuts(&self.edits) {
			return Err(ParseFailure::Other(REM_TAKES_NO_BODY.into()));
		}
		self.normalize_overlaps()?;
		Ok(Parsed { edits: self.edits, file_op: self.file_op, warnings: self.warnings })
	}

	fn set_file_op(&mut self, op: FileOp, line_num: u32) -> Result<(), ParseFailure> {
		if self.file_op.is_some() {
			return fail_at(
				line_num,
				"only one file-level op (`REM` or `MV`) per section. Merge them under one header.",
			);
		}
		if matches!(op, FileOp::Rem) && !only_cuts(&self.edits) {
			return fail_at(line_num, REM_TAKES_NO_BODY);
		}
		self.file_op = Some(op);
		Ok(())
	}

	fn push_row(
		&mut self,
		text: &str,
		line_num: u32,
		bare: bool,
		minus: bool,
	) -> Result<(), ParseFailure> {
		let p = self.pending.as_ref().expect("pending checked");
		if let Some(msg) = bodyless_message(&p.target, p.had_colon) {
			return fail_at(line_num, msg);
		}
		let p = self.pending.as_mut().expect("checked");
		p.payloads.append(&mut p.deferred_blanks);
		p.payloads
			.push(PayloadRow { text: text.to_string(), line_num, bare, minus });
		Ok(())
	}

	fn handle_literal(&mut self, text: &str, line_num: u32) -> Result<(), ParseFailure> {
		if self.pending.is_none() {
			if self.file_op.is_some() {
				return fail_at(line_num, MOVE_TAKES_NO_BODY);
			}
			return fail_at(
				line_num,
				&format!(
					"payload line has no preceding hunk header. Got {}.",
					json_quote(&format!("+{text}"))
				),
			);
		}
		let p = self.pending.as_ref().expect("checked");
		if let Some(msg) = bodyless_message(&p.target, p.had_colon) {
			return fail_at(line_num, msg);
		}
		if is_hunk_header_text(text) {
			self.warnings.push(format!(
				"line {line_num}: body row `+{text}` is itself a valid hunk header, so it was \
				 inserted into the file as literal text rather than executed. Ops are never \
				 `+`-prefixed — drop the `+` to run it, and re-issue if this line landed in the file \
				 by mistake."
			));
		}
		self.push_row(text, line_num, false, false)
	}

	fn handle_raw(&mut self, text: &str, line_num: u32) -> Result<(), ParseFailure> {
		if self.pending.is_none() && is_read_metadata_line(text) {
			self.warn_once(
				"Ignored copied read-output elision row(s). Re-read elided ranges before editing them.",
			);
			return Ok(());
		}
		if let Some(msg) = contamination_message(text) {
			return fail_at(line_num, &msg);
		}
		if self.file_op.is_some() {
			return fail_at(line_num, MOVE_TAKES_NO_BODY);
		}
		if self.pending.is_some() {
			if text.trim().is_empty() {
				self.handle_blank(text, line_num);
				return Ok(());
			}
			let p = self.pending.as_ref().expect("checked");
			if let Some(msg) = bodyless_message(&p.target, p.had_colon) {
				return fail_at(line_num, msg);
			}
			if is_header_shaped(text) {
				return fail_at(line_num, &malformed_header_msg(text, true));
			}
			let minus = text.trim_start().starts_with('-');
			if !minus {
				self.warn_once(
					"Auto-prefixed bare body row(s) with `+`. Body rows must be `+TEXT` literal lines.",
				);
			}
			return self.push_row(text, line_num, true, minus);
		}
		if text.trim().is_empty() {
			return Ok(());
		}
		if let Some(range) = parse_bare_range(text) {
			validate_range(range, line_num, AbsoluteRangeOp::Replace, None)?;
			self.pending = Some(Pending {
				target: BlockTarget::Replace { range, register: None },
				line_num,
				payloads: Vec::new(),
				had_colon: true,
				deferred_blanks: Vec::new(),
			});
			self.warn_once(
				"Recovered a bare `N.=M:` header as `PUT N.=M:`. Prefix replacement ranges with `PUT`.",
			);
			return Ok(());
		}
		if let Some((line, value)) = parse_snapshot_row(text) {
			if !self.recovered_snapshot_lines.insert(line) {
				return fail_at(
					line_num,
					&format!(
						"two or more pasted `{line}:TEXT` read-output rows name line {line}. Such rows \
						 are recovered as single-line `PUT {line}.={line}:` replacements, so repeating \
						 a number would keep only the last row and drop the rest. Write the hunk \
						 explicitly: one `PUT {line}.=M:` header covering exactly the lines that \
						 change, followed by `+TEXT` body rows holding their complete final content."
					),
				);
			}
			let anchor = Anchor { line };
			self.push_insert(Cursor::BeforeAnchor(anchor), value, line_num, true);
			self.push_delete_range(ParsedRange { start: anchor, end: anchor }, line_num);
			self.warn_once(
				"Recovered top-level `N:TEXT` snapshot row(s) as single-line `PUT N.=N:` \
				 replacements. Use explicit `PUT` headers for reliable edits.",
			);
			return Ok(());
		}
		if is_header_shaped(text) {
			return fail_at(line_num, &malformed_header_msg(text, false));
		}
		fail_at(
			line_num,
			&format!(
				"payload line has no preceding hunk header. Use `PUT N.=M:`, `PUT N*:`, or `PUT \
				 <N:`/`PUT >N:` above the body. Got {}.",
				json_quote(text)
			),
		)
	}

	fn handle_blank(&mut self, text: &str, line_num: u32) {
		if let Some(p) = self.pending.as_mut()
			&& bodyless_message(&p.target, p.had_colon).is_none()
			&& !p.payloads.is_empty()
		{
			p.deferred_blanks.push(PayloadRow {
				text: text.to_string(),
				line_num,
				bare: true,
				minus: false,
			});
		}
	}

	fn flush_pending(&mut self) -> Result<(), ParseFailure> {
		let Some(mut p) = self.pending.take() else {
			return Ok(());
		};
		self.resolve_minus_rows(&mut p.payloads)?;
		strip_uniform_bare_prefixes(&mut p.payloads);
		let (line, empty, has_colon) = (p.line_num, p.payloads.is_empty(), p.had_colon);
		match p.target {
			BlockTarget::Rem | BlockTarget::Move { .. } => {},
			BlockTarget::Cut { range, register } => {
				self.push_edit(|index| Edit::Cut { range, register, line_num: line, index });
				self.push_delete_range(range, line);
			},
			BlockTarget::CutBlock { anchor, register } => self.push_edit(|index| Edit::Block {
				anchor,
				payloads: Vec::new(),
				mode: Some(BlockMode::Cut),
				register,
				line_num: line,
				index,
			}),
			BlockTarget::Replace { range, register } => {
				if register.is_some() {
					self.push_edit(|index| Edit::Paste {
						at: PasteTarget::Span { range },
						register,
						line_num: line,
						index,
						block_start: None,
					});
				} else if empty && !has_colon {
					return fail_at(line, COLONLESS_SPAN_PUT);
				} else {
					if empty {
						self.warn_once(EMPTY_PUT_AUTO_CUT);
					}
					for row in p.payloads {
						self.push_insert(Cursor::BeforeAnchor(range.start), row.text, line, true);
					}
					self.push_delete_range(range, line);
				}
			},
			BlockTarget::Block { anchor, register } => {
				if register.is_none() && empty && !has_colon {
					return fail_at(line, COLONLESS_SPAN_PUT);
				}
				if register.is_none() && empty {
					self.warn_once(EMPTY_PUT_AUTO_CUT);
				}
				let payloads = if register.is_some() {
					Vec::new()
				} else {
					p.payloads.into_iter().map(|r| r.text).collect()
				};
				self.push_edit(|index| Edit::Block {
					anchor,
					payloads,
					mode: None,
					register,
					line_num: line,
					index,
				});
			},
			BlockTarget::InsertAfterBlock { anchor, register } => {
				if register.is_some() || (!has_colon && empty) {
					self.push_edit(|index| Edit::Block {
						anchor,
						payloads: Vec::new(),
						mode: Some(BlockMode::PasteAfter),
						register,
						line_num: line,
						index,
					});
				} else if empty {
					return fail_at(line, EMPTY_INSERT);
				} else {
					let payloads = p.payloads.into_iter().map(|r| r.text).collect();
					self.push_edit(|index| Edit::Block {
						anchor,
						payloads,
						mode: Some(BlockMode::InsertAfter),
						register: None,
						line_num: line,
						index,
					});
				}
			},
			target => {
				let (cursor, register) = match target {
					BlockTarget::InsertBefore { anchor, register } => {
						(Cursor::BeforeAnchor(anchor), register)
					},
					BlockTarget::InsertAfter { anchor, register } => {
						(Cursor::AfterAnchor(anchor), register)
					},
					BlockTarget::Bof { register } => (Cursor::Bof, register),
					BlockTarget::Eof { register } => (Cursor::Eof, register),
					_ => unreachable!(),
				};
				if register.is_some() || (!has_colon && empty) {
					self.push_edit(|index| Edit::Paste {
						at: PasteTarget::Gap { cursor },
						register,
						line_num: line,
						index,
						block_start: None,
					});
				} else if empty {
					return fail_at(line, EMPTY_INSERT);
				} else {
					for row in p.payloads {
						self.push_insert(cursor, row.text, line, false);
					}
				}
			},
		}
		Ok(())
	}

	fn resolve_minus_rows(&mut self, rows: &mut Vec<PayloadRow>) -> Result<(), ParseFailure> {
		let minus: Vec<_> = rows.iter().filter(|r| r.minus).collect();
		if minus.is_empty() {
			return Ok(());
		}
		let all_bullets = minus.iter().all(|r| markdown_bullet(&r.text));
		let explicit: Vec<_> = rows.iter().filter(|r| !r.bare).collect();
		if all_bullets && (explicit.is_empty() || explicit.iter().any(|r| markdown_bullet(&r.text))) {
			self.warn_once(
				"Auto-prefixed bare `- ` bullet row(s) as literal content. `-` rows never remove \
				 lines — the range does that; always prefix literal body rows with `+`: `+- item`.",
			);
			return Ok(());
		}
		if !explicit.is_empty() && !all_bullets {
			rows.retain(|r| !r.minus);
			self.warn_once(
				"Ignored unified-diff `-old` row(s); the range already removes old content, so only \
				 `+new` rows were kept.",
			);
			return Ok(());
		}
		fail_at(
			minus[0].line_num,
			"`-` rows are not valid; the range already names the lines being changed. For Markdown \
			 bullets or other literal `-` lines, prefix the literal row with `+`: `+- item`.",
		)
	}

	fn push_edit(&mut self, build: impl FnOnce(u32) -> Edit) {
		let index = self.edit_index;
		self.edit_index = self.edit_index.saturating_add(1);
		self.edits.push(build(index));
	}

	fn push_insert(&mut self, cursor: Cursor, text: String, line_num: u32, replacement: bool) {
		self.push_edit(|index| Edit::Insert {
			cursor,
			text,
			line_num,
			index,
			replacement,
			block_start: None,
		});
	}

	fn push_delete_range(&mut self, range: ParsedRange, line_num: u32) {
		for line in range.start.line..=range.end.line {
			self.push_edit(|index| Edit::Delete {
				anchor: Anchor { line },
				line_num,
				index,
				old_assertion: None,
			});
		}
	}

	fn normalize_overlaps(&mut self) -> Result<(), ParseFailure> {
		let mut hunks: BTreeMap<u32, (BTreeSet<u32>, bool)> = BTreeMap::new();
		for edit in &self.edits {
			match edit {
				Edit::Cut { line_num, .. } => hunks.entry(*line_num).or_default().1 = true,
				Edit::Paste { at: PasteTarget::Span { range }, line_num, .. } => {
					let h = hunks.entry(*line_num).or_default();
					h.1 = true;
					h.0.extend(range.start.line..=range.end.line);
				},
				Edit::Delete { anchor, line_num, .. } => {
					hunks.entry(*line_num).or_default().0.insert(anchor.line);
				},
				_ => {},
			}
		}
		let (mut owner, mut dropped) = (HashMap::<u32, u32>::new(), HashSet::new());
		for (&line_num, (lines, _)) in &hunks {
			if lines.is_empty() {
				continue;
			}
			let overlaps: BTreeSet<u32> = lines.iter().filter_map(|l| owner.get(l).copied()).collect();
			if overlaps.is_empty() {
				owner.extend(lines.iter().map(|&l| (l, line_num)));
				continue;
			}
			let prev = (overlaps.len() == 1).then(|| *overlaps.first().expect("one"));
			if let Some(p) = prev
				&& hunks
					.get(&p)
					.is_some_and(|(old, clip)| !clip && old == lines)
			{
				dropped.insert(p);
				owner.retain(|_, v| *v != p);
				owner.extend(lines.iter().map(|&l| (l, line_num)));
				self.warn_once(
					"Multiple hunks targeted the same exact range; kept only the last. Issue one `PUT` \
					 or `CUT` hunk per range.",
				);
				continue;
			}
			let first = lines
				.iter()
				.find(|l| owner.contains_key(l))
				.copied()
				.unwrap_or(0);
			let prior = prev.map_or_else(|| "an earlier line".into(), |l| l.to_string());
			return fail_at(
				line_num,
				&format!(
					"anchor line {first} is already targeted by another hunk on line {prior}. Issue \
					 ONE hunk per range; payload is only the final desired content, never a \
					 before/after pair."
				),
			);
		}
		if !dropped.is_empty() {
			self.edits.retain(|e| !dropped.contains(&e.line_num()));
		}
		Ok(())
	}
}

fn validate_range(
	range: ParsedRange,
	line_num: u32,
	op: AbsoluteRangeOp,
	register: Option<&str>,
) -> Result<(), ParseFailure> {
	if range.end.line < range.start.line {
		return Err(ParseFailure::InvalidAbsoluteRange(InvalidAbsoluteRange {
			patch_line: line_num,
			start_line: range.start.line,
			end_line: range.end.line,
			op,
			register: register.map(str::to_owned),
			block: None,
		}));
	}
	let span = range.end.line - range.start.line + 1;
	if span > MAX_EXPANDED_RANGE_LINES {
		return fail_at(
			line_num,
			&format!(
				"{op} range spans {span} lines; the maximum is {MAX_EXPANDED_RANGE_LINES}. Split it \
				 into smaller hunks."
			),
		);
	}
	Ok(())
}

fn fail_at<T>(line: u32, msg: &str) -> Result<T, ParseFailure> {
	Err(ParseFailure::Other(format!("line {line}: {msg}")))
}
fn malformed_header_msg(text: &str, in_hunk: bool) -> String {
	format!(
		"{} is not a valid op or file header; nothing was applied. Ops: `PUT N.=M:`, `PUT N*:`, \
		 `PUT <N:`, `PUT >N:`, `CUT N.=M`, `CUT N*`, `REM`, `MV DEST`. File header: `[PATH#TAG]` on \
		 its own line.{}",
		json_quote(text),
		if in_hunk {
			" If it is file content, prefix the row with `+`."
		} else {
			""
		}
	)
}
fn bodyless_message(target: &BlockTarget, had_colon: bool) -> Option<&'static str> {
	match target {
		BlockTarget::Cut { .. } | BlockTarget::CutBlock { .. } => Some(
			"`CUT` deletes (and captures) the named lines and takes no body rows. To write new \
			 content, use `PUT N.=M:` with `+TEXT` rows.",
		),
		BlockTarget::Rem | BlockTarget::Move { .. } => None,
		_ if target.register().is_some() => Some(
			"A register `PUT` pastes captured lines and takes no `+` body rows. To write literal \
			 text, drop the `@name` and use `PUT …:` with body rows.",
		),
		_ if !had_colon => Some(
			"`PUT` without `:` is clipboard-backed and takes no body rows. Add `:` after the locator \
			 to write literal content (`PUT >40:` then `+TEXT` rows).",
		),
		_ => None,
	}
}
fn only_cuts(edits: &[Edit]) -> bool {
	edits.iter().all(|e| {
		matches!(
			e,
			Edit::Cut { .. } | Edit::Delete { .. } | Edit::Block { mode: Some(BlockMode::Cut), .. }
		)
	})
}
fn complete_bodyless(p: &Pending) -> bool {
	matches!(p.target, BlockTarget::Cut { .. } | BlockTarget::CutBlock { .. })
		|| p.target.register().is_some()
		|| (!p.had_colon
			&& matches!(
				p.target,
				BlockTarget::InsertBefore { .. }
					| BlockTarget::InsertAfter { .. }
					| BlockTarget::InsertAfterBlock { .. }
					| BlockTarget::Bof { .. }
					| BlockTarget::Eof { .. }
			))
}
fn markdown_bullet(text: &str) -> bool {
	text
		.trim_start()
		.strip_prefix("- ")
		.is_some_and(|r| r.chars().next().is_some_and(|c| !c.is_whitespace()))
}
fn parse_snapshot_row(text: &str) -> Option<(u32, String)> {
	let (num, rest) = scan::digits(text.trim_start()).filter(|(n, _)| !n.starts_with('0'))?;
	Some((num.parse().ok()?, rest.strip_prefix([':', '|'])?.to_string()))
}
fn parse_bare_range(text: &str) -> Option<ParsedRange> {
	let mut nums = text
		.trim()
		.strip_suffix(':')?
		.trim()
		.split(|c: char| c.is_whitespace() || matches!(c, '-' | '.' | '=' | '…'))
		.filter(|s| !s.is_empty());
	let (start, end): (u32, u32) = (nums.next()?.parse().ok()?, nums.next()?.parse().ok()?);
	(nums.next().is_none() && start != 0 && end != 0)
		.then_some(ParsedRange { start: Anchor { line: start }, end: Anchor { line: end } })
}
fn preview_48(s: &str) -> String {
	if s.chars().count() > 48 {
		format!("{}…", s.chars().take(48).collect::<String>())
	} else {
		s.into()
	}
}
fn contamination_message(text: &str) -> Option<String> {
	let trimmed = text.trim_start();
	if ["*** Update File:", "*** Add File:", "*** Delete File:", "*** Move to:"]
		.iter()
		.any(|p| trimmed.starts_with(p))
	{
		return Some(format!(
			"apply_patch sentinel {} is not valid in hashline. File sections start with \
			 `[path#HASH]` (no `Update File:` / `Add File:` keyword). Use `PUT N.=M:`, `CUT N.=M`, \
			 or `PUT <N:`/`PUT >N:` ops.",
			json_quote(&preview_48(trimmed))
		));
	}
	if trimmed.starts_with("@@") {
		return Some(if is_unified_hunk_header(trimmed) {
			"unified-diff hunk header (`@@ -N,M +N,M @@`) is not valid in hashline. Use `PUT N.=M:`, \
			 `CUT N.=M`, or `PUT <N:`/`PUT >N:` ops."
				.to_string()
		} else {
			format!(
				"`@@`-bracketed hunk header {} is not valid in hashline. Drop the `@@ ... @@` \
				 brackets and write a header such as `PUT N.=M:`.",
				json_quote(&preview_48(trimmed))
			)
		});
	}
	if !trimmed.is_empty()
		&& trimmed
			.bytes()
			.all(|b| b.is_ascii_digit() || b.is_ascii_whitespace())
		&& trimmed.split_whitespace().count() == 1
	{
		return Some(format!(
			"hunk headers need a verb and both endpoints. Use `PUT {0}.={0}:` to replace, or `CUT \
			 {0}.={0}` to delete.",
			trimmed.trim()
		));
	}
	let pieces: Vec<_> = trimmed.trim_end_matches(':').split_whitespace().collect();
	if pieces.len() == 2 && pieces.iter().all(|p| p.bytes().all(|b| b.is_ascii_digit())) {
		return Some(format!(
			"bare range hunk header {} is not valid. Hunk headers need a verb: use `PUT N.=M:` or \
			 `CUT N.=M`.",
			json_quote(trimmed)
		));
	}
	None
}
fn strip_uniform_bare_prefixes(rows: &mut [PayloadRow]) {
	let (mut saw, mut all_lit) = (false, true);
	for row in rows.iter().filter(|r| r.bare && !r.text.trim().is_empty()) {
		saw = true;
		let s = strip_one_leading_hashline_prefix(&row.text);
		if s == row.text {
			return;
		}
		let v = s.trim().trim_end_matches(',').trim();
		all_lit &= (v.len() >= 2
			&& ((v.starts_with('"') && v.ends_with('"'))
				|| (v.starts_with('\'') && v.ends_with('\''))))
			|| v.parse::<f64>().is_ok();
	}
	if saw && !all_lit {
		for row in rows
			.iter_mut()
			.filter(|r| r.bare && !r.text.trim().is_empty())
		{
			row.text = strip_one_leading_hashline_prefix(&row.text);
		}
	}
}

pub fn parse_patch(diff: &str) -> Result<Parsed, ParseFailure> {
	parse_section_body(diff, &[], false)
}
pub fn parse_patch_streaming(diff: &str) -> Result<Parsed, ParseFailure> {
	parse_section_body(diff, &[], true)
}

pub fn parse_section_body(
	diff: &str,
	boundaries: &[u32],
	streaming: bool,
) -> Result<Parsed, ParseFailure> {
	let mut tokens = Tokenizer::new()
		.tokenize_all(diff)
		.map_err(|e| ParseFailure::Other(e.to_string()))?;
	if streaming && let Some(&last) = boundaries.last() {
		let start = tokens.partition_point(|t| t.line_num() < last);
		if !tokens[start..]
			.iter()
			.any(|t| matches!(t, Token::OpBlock { .. }))
		{
			tokens.truncate(start);
		}
	}
	let (mut executor, mut boundaries) = (Executor::new(), boundaries.iter().peekable());
	for token in tokens {
		if boundaries
			.next_if(|&&line| line <= token.line_num())
			.is_some()
		{
			executor.close_section()?;
		}
		executor.feed(token)?;
	}
	executor.finish(streaming)
}
