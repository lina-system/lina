//! Sloppy payload parsing: section headers -> internal op stream ->
//! [`Operation`]s, including parse-time recoveries.

use std::{
	borrow::Cow,
	collections::{HashMap, HashSet},
	fmt::Write as _,
};

use xutf::{GeneralCategoryGroup, Ucd};

use super::{
	apply::{
		Haystack, closest_desired_block, diff_shaped_candidates, is_diff_shaped, locate,
		normalize_text, opener_rows, parse_pattern,
	},
	types::{
		InlineSloppyRegion, Operation, OperationRewrite, Placement, SloppySection, indent_width,
		json_str, markers, push_note, unquote_json,
	},
};
use crate::{error::EditError, scan, text::utf16_len};

const OPENER: &str = markers::OPEN;
const REWRITE_HEADER: &str = markers::PUT;
const AFTER_HEADER: &str = "\0AFTER ";
const BEFORE_HEADER: &str = "\0BEFORE ";
const EMBEDDED_HEADER: &str = "\0EMBEDDED ";
const BLOCK_HEADER: &str = "\0BLOCK ";
const BLOCK_REPLACE_HEADER: &str = "\0LITERAL REPLACE ";
const BLOCK_ROWS: &str = "\0";
const HEADERS_LINE: &str = "\0HEADERS";
const TRAILING_BLANKS: &str = "\0BLANKS ";
const CUT_LINE: &str = "\0CUT";
const PASTE_AFTER_LINE: &str = "\0PASTE AFTER";
const PASTE_BEFORE_LINE: &str = "\0PASTE BEFORE";
const SELECT_OPEN: &str = markers::SELECT_OPEN;
const SELECT_CLOSE: &str = markers::SELECT_CLOSE;
const SELECT_DIVIDER: &str = markers::SELECT_DIVIDER;
const GAP: &str = markers::GAP;
const ADD_LINE: &str = markers::ADD;
const REMOVE_LINE: &str = markers::REMOVE;
const LITERAL_OPEN: &str = "\0V8LITOPEN\0";
const LITERAL_CLOSE: &str = "\0V8LITCLOSE\0";
const LITERAL_DIVIDER: &str = "\0V8LITDIV\0";

#[derive(Debug)]
enum Header<'a> {
	Edit { path: Option<String>, all: bool },
	Find { all: bool },
	Action(Action),
	Block(BlockAction, &'a str),
	InvalidBlock(&'static str),
}

#[derive(Debug, Clone, Copy)]
enum BlockAction {
	Cut,
	Paste(Placement),
	Delete,
	Replace,
	Insert(Placement),
}

impl BlockAction {
	const fn header(self) -> &'static str {
		match self {
			Self::Cut => "*** Cut Block",
			Self::Paste(Placement::Before) => "*** Paste Before Block",
			Self::Paste(Placement::After) => "*** Paste After Block",
			Self::Delete => "*** Delete Block",
			Self::Replace => "*** Replace Block",
			Self::Insert(Placement::Before) => "*** Insert Before Block",
			Self::Insert(Placement::After) => "*** Insert After Block",
		}
	}

	const fn selected_by(action: Action) -> Self {
		match action {
			Action::Cut => Self::Cut,
			Action::Paste(at) => Self::Paste(at),
			Action::Insert(at) => Self::Insert(at),
			Action::Replace => Self::Delete,
		}
	}
}

#[derive(Debug, Clone, Copy)]
enum Action {
	Replace,
	Insert(Placement),
	Cut,
	Paste(Placement),
}

impl Action {
	const fn header(self) -> &'static str {
		match self {
			Self::Replace => "*** Replace",
			Self::Insert(at) => at.header(),
			Self::Cut => "*** Cut",
			Self::Paste(at) => at.paste_header(),
		}
	}
}

struct RewriteBody {
	lines:  Vec<String>,
	action: Action,
}

const CONFLICTING_OPERATORS_LEAD: &str = "*** Find is followed by both";
const MISSING_ACTION: &str = "Incomplete edit has *** Find but no *** Replace or other action. \
                              Send one complete pair: *** Find with current text, then *** \
                              Replace with new text.";
const IGNORED_CLOSED_FIND: &str = "Ignored the last *** Find: the patch ended before its *** \
                                   Replace or other action. The other operations were applied; to \
                                   also change that text, send its *** Find again with an action.";
const QUOTED_BLOCK_BODY: &str = "Matched the text between *** Replace Block and *** Replace as a \
                                 *** Find. A *** Replace Block body is the new block alone; quote \
                                 old text only under *** Find.";
const OLD_BLOCK_ERROR: &str = "Invalid block edit: standalone *** Block is not supported. Put the \
                               action and opening-line prefix together, e.g. *** Delete Block: \
                               <opening-line prefix>.";
const BLOCK_SELECTOR_ERROR: &str =
	"Invalid block edit: follow the action with a colon and a nonblank opening-line prefix.";
const BLOCK_REPLACE_EMPTY: &str = "Invalid block edit: *** Replace Block needs a nonempty \
                                   replacement body. To delete the block, use *** Delete Block: \
                                   <opening-line prefix>.";
const BLOCK_ALL_ERROR: &str = "Invalid block edit: a block selects one unique opener; drop all.";

fn conflicting_operators(staged: &str, incoming: &str) -> EditError {
	EditError::parse(format!(
		"{CONFLICTING_OPERATORS_LEAD} {staged} and {incoming}. Use exactly one of *** Replace, *** \
		 Insert Before, or *** Insert After per *** Find."
	))
}

fn find_count(lines: &[String]) -> usize {
	lines
		.iter()
		.filter(|l| matches!(parse_header(l), Some(Header::Find { .. })))
		.count()
}

fn missing_action(lines: &[String], ordinal: usize) -> EditError {
	let total = find_count(lines);
	EditError::parse(format!(
		"{MISSING_ACTION} The one missing its action is *** Find {ordinal} of {total} in this edit."
	))
}

fn block_body_error(action: BlockAction) -> EditError {
	EditError::parse(format!(
		"Invalid block edit: {} takes no body. Start the next operation with a new header.",
		action.header()
	))
}

fn is_header_pair_error(error: &EditError) -> bool {
	matches!(error, EditError::Parse { message, .. } if message.starts_with(MISSING_ACTION)
		|| message.starts_with("Invalid block edit:") || message.starts_with(CONFLICTING_OPERATORS_LEAD))
}

const fn insert_header(at: Placement) -> &'static str {
	match at {
		Placement::Before => BEFORE_HEADER,
		Placement::After => AFTER_HEADER,
	}
}

const fn paste_line(at: Placement) -> &'static str {
	match at {
		Placement::Before => PASTE_BEFORE_LINE,
		Placement::After => PASTE_AFTER_LINE,
	}
}

fn bodyless_action(line: &str) -> Option<Action> {
	match line {
		CUT_LINE => Some(Action::Cut),
		PASTE_BEFORE_LINE => Some(Action::Paste(Placement::Before)),
		PASTE_AFTER_LINE => Some(Action::Paste(Placement::After)),
		_ => None,
	}
}

fn strip_insert_header(line: &str) -> Option<(Placement, &str)> {
	line
		.strip_prefix(AFTER_HEADER)
		.map(|e| (Placement::After, e))
		.or_else(|| {
			line
				.strip_prefix(BEFORE_HEADER)
				.map(|e| (Placement::Before, e))
		})
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tail {
	Streaming,
	Closed,
	Final,
}

impl Tail {
	fn of(input: &str, streaming: bool) -> Self {
		if streaming {
			return Self::Streaming;
		}
		let mut rows = input
			.lines()
			.rev()
			.filter(|r| !r.trim().is_empty() && !is_fence_line(r));
		if rows.next().is_some_and(|r| is_envelope_end(r.trim()))
			&& matches!(
				rows.find_map(parse_header),
				Some(Header::Find { .. } | Header::Block(BlockAction::Replace, _))
			) {
			Self::Closed
		} else {
			Self::Final
		}
	}
}

#[derive(Debug, Default)]
struct CompiledSection {
	path:     String,
	ir:       Vec<String>,
	warnings: Vec<String>,
	headers:  bool,
}

impl CompiledSection {
	fn into_ir(mut self) -> Vec<String> {
		if self.headers && !self.ir.is_empty() {
			self.ir.insert(0, HEADERS_LINE.to_owned());
		}
		self.ir
	}
}

pub(super) fn digest_body(body: &str) -> &str {
	body
		.strip_prefix(HEADERS_LINE)
		.map_or(body, |r| r.strip_prefix('\n').unwrap_or(r))
}

fn dec_str(value: &str) -> Option<String> {
	serde_json::from_str(value).ok()
}

fn header_word<'a>(text: &'a str, word: &str) -> Option<&'a str> {
	let rest = scan::keyword(text, word)?;
	(rest.is_empty() || rest.starts_with([':', ' ', '\t'])).then_some(rest)
}

fn header_gap(text: &str) -> Option<&str> {
	let rest = text.trim_start_matches([' ', '\t']);
	(rest.len() < text.len()).then_some(rest)
}

fn header_placement(text: &str) -> Option<(Placement, &str)> {
	let text = header_gap(text)?;
	header_word(text, "Before")
		.map(|r| (Placement::Before, r))
		.or_else(|| header_word(text, "After").map(|r| (Placement::After, r)))
}

fn strip_header_tail(tail: &str) -> &str {
	tail.strip_prefix(':').unwrap_or(tail).trim()
}

fn parse_header(line: &str) -> Option<Header<'_>> {
	let trimmed = line.trim_start();
	let text = trimmed.strip_prefix("***")?.trim_end();
	let trailing = trimmed.len() - "***".len() - text.len();
	let text = header_gap(text)?;
	if text.contains('\n') {
		return None;
	}
	let split = text.find([':', ' ', '\t']).unwrap_or(text.len());
	let (word, tail) = text.split_at(split);
	if word.eq_ignore_ascii_case("edit") {
		let rest = strip_header_tail(header_word(header_gap(tail)?, "File")?);
		let (path, all) = if rest.eq_ignore_ascii_case("all") {
			("", true)
		} else if let Some((p, flag)) = rest.rsplit_once(char::is_whitespace)
			&& flag.eq_ignore_ascii_case("all")
		{
			(p.trim_end(), true)
		} else {
			(rest, false)
		};
		let path = if path.is_empty() {
			None
		} else if path.starts_with('"') {
			dec_str(path).filter(|p| !p.is_empty())
		} else {
			Some(path.to_owned())
		};
		return Some(Header::Edit { path, all });
	}
	if word.eq_ignore_ascii_case("find") {
		let rest = strip_header_tail(tail);
		return if rest.eq_ignore_ascii_case("all") {
			Some(Header::Find { all: true })
		} else {
			rest.is_empty().then_some(Header::Find { all: false })
		};
	}
	if word.eq_ignore_ascii_case("block") {
		return Some(Header::InvalidBlock(OLD_BLOCK_ERROR));
	}
	let (action, block, tail) = if word.eq_ignore_ascii_case("replace") {
		(Some(Action::Replace), Ok(BlockAction::Replace), tail)
	} else if word.eq_ignore_ascii_case("cut") {
		(Some(Action::Cut), Ok(BlockAction::Cut), tail)
	} else if word.eq_ignore_ascii_case("delete") {
		(None, Ok(BlockAction::Delete), tail)
	} else if word.eq_ignore_ascii_case("paste") {
		let (at, t) = header_placement(tail)?;
		(Some(Action::Paste(at)), Ok(BlockAction::Paste(at)), t)
	} else if word.eq_ignore_ascii_case("insert") {
		match header_placement(tail) {
			Some((at, t)) => (Some(Action::Insert(at)), Ok(BlockAction::Insert(at)), t),
			None => (
				None,
				Err(
					"Invalid block edit: for insertion use *** Find followed by *** Insert Before or \
					 *** Insert After, or *** Insert Before Block: <opening-line prefix>.",
				),
				tail,
			),
		}
	} else {
		return None;
	};
	if let Some(tail) = header_gap(tail).and_then(|r| header_word(r, "Block")) {
		let action = match block {
			Ok(a) => a,
			Err(msg) => return Some(Header::InvalidBlock(msg)),
		};
		if let Some(sel) = tail.strip_prefix(':')
			&& !sel.trim().is_empty()
		{
			// One optional space belongs to the header; remaining spaces are
			// literal.
			let sel = &trimmed[trimmed.len() - trailing - sel.len()..];
			return Some(Header::Block(action, sel.strip_prefix(' ').unwrap_or(sel)));
		}
		return Some(Header::InvalidBlock(BLOCK_SELECTOR_ERROR));
	}
	strip_header_tail(tail)
		.is_empty()
		.then_some(Header::Action(action?))
}

fn envelope_label(text: &str) -> Option<&str> {
	let rest = scan::keyword(text, "Begin").or_else(|| scan::keyword(text, "End"))?;
	let rest = scan::space(rest)?;
	let rest = scan::keyword(rest, "of")
		.and_then(scan::space)
		.unwrap_or(rest);
	["patch", "edits", "edit", "file"]
		.into_iter()
		.find_map(|w| scan::keyword(rest, w))
}

fn envelope_words(line: &str) -> bool {
	envelope_label(line.trim_start()).is_some_and(scan::ends_word)
}

fn is_envelope_prefix(line: &str) -> bool {
	line.strip_prefix("***").is_some_and(|rest| {
		let rest = rest.trim_start();
		envelope_label(rest).is_some()
			|| ["Abort", "Update File:", "Add File:", "Delete File:"]
				.into_iter()
				.any(|w| scan::keyword(rest, w).is_some())
	})
}

fn is_envelope_end(line: &str) -> bool {
	line
		.strip_prefix("***")
		.and_then(|r| scan::keyword(r.trim_start(), "End"))
		.is_some_and(scan::ends_word)
}

fn is_fence_line(line: &str) -> bool {
	let rest = line.trim_start();
	rest.starts_with("```") || rest.starts_with("~~~")
}

/// Kept out of `parse_header` because these spellings collide with source text.
fn file_alias(line: &str) -> Option<&str> {
	let line = line.trim();
	if !line.starts_with("*** ") {
		return None;
	}
	[
		"*** Update File:",
		"*** Begin Edit File:",
		"*** Begin File:",
		"*** Input - File:",
		"*** Patch File:",
	]
	.iter()
	.find_map(|p| line.strip_prefix(p))
	.map(str::trim)
}

fn foreign_action(line: &str) -> bool {
	let line = line.trim();
	["*** Add File:", "*** Delete File:", "*** Move to:"]
		.iter()
		.any(|p| line.starts_with(p))
}

fn envelope_line(line: &str) -> bool {
	is_envelope_prefix(line) && file_alias(line).is_none() && !foreign_action(line)
}

pub fn strip_envelope_noise(lines: Vec<&str>) -> Vec<String> {
	clean_envelope(lines.into_iter().map(str::to_owned).collect())
}

fn clean_envelope(mut lines: Vec<String>) -> Vec<String> {
	let mut result = Vec::with_capacity(lines.len());
	let (mut skipping, mut inserting, mut writing, mut i) = (false, false, false, 0);
	while i < lines.len() {
		let mut line = std::mem::take(&mut lines[i]);
		let header = parse_header(&line);
		if let Some(h) = &header {
			inserting = !skipping
				&& matches!(
					h,
					Header::Action(Action::Insert(_))
						| Header::Block(BlockAction::Replace | BlockAction::Insert(_), _)
				);
			writing = inserting || !skipping && matches!(h, Header::Action(Action::Replace));
		} else if writing && is_envelope_end(line.trim()) {
			match lines[i + 1..]
				.iter()
				.find(|r| !r.trim().is_empty() && !is_fence_line(r))
			{
				None => break,
				Some(next) if parse_header(next).is_some() || envelope_line(next.trim()) => {
					i += 1;
					continue;
				},
				Some(_) => {},
			}
		}
		if inserting && header.is_none() {
			result.push(line);
			i += 1;
			continue;
		}
		if line.trim() == "***" && i + 1 < lines.len() && envelope_words(&lines[i + 1]) {
			line = format!("*** {}", lines[i + 1].trim());
			i += 1;
		}
		if envelope_line(line.trim()) {
			skipping = is_envelope_end(line.trim());
			i += 1;
			continue;
		}
		if skipping {
			if matches!(parse_header(&line), Some(Header::Edit { .. })) {
				skipping = false;
				result.push(line);
			}
			i += 1;
			continue;
		}
		result.push(line);
		i += 1;
	}
	result
}

fn trim_edges(lines: &mut Vec<String>) {
	while lines.first().is_some_and(|l| l.trim().is_empty()) {
		lines.remove(0);
	}
	while lines.last().is_some_and(|l| l.trim().is_empty()) {
		lines.pop();
	}
}

fn trim_blank(buffer: &[String]) -> Vec<String> {
	let start = buffer
		.iter()
		.position(|l| !l.trim().is_empty())
		.unwrap_or(buffer.len());
	let end = buffer
		.iter()
		.rposition(|l| !l.trim().is_empty())
		.map_or(start, |i| i + 1);
	buffer[start..end].to_vec()
}

fn finish_find(lines: &mut Vec<String>, streaming: bool) -> bool {
	if lines.iter().any(|l| l.contains(['⟪', '＋', '－'])) {
		let start = lines.iter().position(|l| !l.trim().is_empty()).unwrap_or(0);
		let source = normalize_block(&lines[start..], Side::Find);
		if has_inline_selection(&source) || has_marker_lines(&source) {
			lines.clear();
			lines.push(format!("{EMBEDDED_HEADER}{}", json_str(&source)));
			return true;
		}
	}
	if streaming {
		lines.clear();
	}
	streaming
}

fn current_section(sections: &mut Vec<CompiledSection>) -> &mut CompiledSection {
	if sections.is_empty() {
		sections.push(CompiledSection::default());
	}
	sections.last_mut().expect("section exists")
}

fn trailing_blank_count(lines: &[String]) -> usize {
	lines
		.iter()
		.rev()
		.take_while(|l| l.trim().is_empty())
		.count()
}

fn insert_line(at: Placement, lines: &[String]) -> String {
	let mut text = lines.join("\n");
	if !lines.is_empty() {
		text.push('\n');
	}
	format!("{}{}", insert_header(at), json_str(&text))
}

fn block_selector(encoded: &str) -> Result<Cow<'_, str>, EditError> {
	match encoded.strip_prefix(BLOCK_ROWS) {
		Some(rows) => unquote_json(rows, "block selector").map(Cow::Owned),
		None => Ok(Cow::Borrowed(encoded)),
	}
}

fn compile_block(
	sections: &mut Vec<CompiledSection>,
	action: BlockAction,
	selector: &str,
	body: &[String],
	end: Tail,
) -> Result<(), EditError> {
	let instruction = match action {
		BlockAction::Delete => format!("{BLOCK_REPLACE_HEADER}\"\""),
		BlockAction::Cut => CUT_LINE.to_owned(),
		BlockAction::Paste(at) => paste_line(at).to_owned(),
		BlockAction::Insert(at) => {
			if end == Tail::Streaming && body.iter().all(|l| l.trim().is_empty()) {
				return Ok(());
			}
			insert_line(at, body)
		},
		BlockAction::Replace => {
			let text = body.join("\n");
			if text.is_empty() {
				match end {
					Tail::Streaming => return Ok(()),
					Tail::Final => return Err(EditError::parse(BLOCK_REPLACE_EMPTY)),
					Tail::Closed => {},
				}
			}
			format!("{BLOCK_REPLACE_HEADER}{}", json_str(&text))
		},
	};
	let rows = match action {
		BlockAction::Replace | BlockAction::Insert(_) => Vec::new(),
		BlockAction::Delete | BlockAction::Cut | BlockAction::Paste(_) => trim_blank(body),
	};
	let selector = if rows.is_empty() {
		Cow::Borrowed(selector)
	} else {
		Cow::Owned(format!("{BLOCK_ROWS}{}", json_str(&format!("{selector}\n{}", rows.join("\n")))))
	};
	let ir = &mut current_section(sections).ir;
	ir.push(format!("{BLOCK_HEADER}{selector}"));
	ir.push(instruction);
	Ok(())
}

fn flush_compiled(
	sections: &mut Vec<CompiledSection>,
	all: bool,
	find_lines: &mut Vec<String>,
	put_lines: &mut Option<RewriteBody>,
) {
	let find_blanks = trailing_blank_count(find_lines);
	let find = trim_blank(find_lines);
	let put = put_lines.take();
	find_lines.clear();
	if find.is_empty()
		&& put.as_ref().is_none_or(|rw| {
			matches!(rw.action, Action::Replace) && rw.lines.iter().all(|l| l.trim().is_empty())
		}) {
		return;
	}
	let ir = &mut current_section(sections).ir;
	ir.push(format!("{OPENER}{}", if all { "*" } else { "" }));
	match &put {
		Some(RewriteBody { lines, action: Action::Insert(at) }) => {
			ir.extend(find);
			return ir.push(insert_line(*at, lines));
		},
		Some(RewriteBody { action: Action::Cut, .. }) => {
			ir.extend(find);
			return ir.push(CUT_LINE.to_owned());
		},
		Some(RewriteBody { action: Action::Paste(at), .. }) => {
			ir.extend(find);
			return ir.push(paste_line(*at).to_owned());
		},
		_ => {},
	}
	let put = put.map(|rw| (trim_blank(&rw.lines), trailing_blank_count(&rw.lines)));
	if find.is_empty() {
		if let Some((put, _)) = put {
			ir.extend(put);
		}
		return;
	}
	// Preserve trailing-blank-only edits that trimming would turn into
	// restatements.
	let blanks = put
		.as_ref()
		.filter(|(p, pb)| *p == find && *pb != find_blanks)
		.map(|(_, pb)| format!("{TRAILING_BLANKS}{find_blanks} {pb}"));
	ir.extend(find);
	if let Some((put, _)) = put {
		ir.push(REWRITE_HEADER.to_owned());
		ir.extend(put);
		ir.extend(blanks);
	}
}

fn file_applies(sections: &[CompiledSection], section: usize) -> bool {
	let path = &sections[section].path;
	sections.iter().any(|o| o.path == *path && !o.ir.is_empty())
}

fn ignore_stray_find(sections: &mut [CompiledSection]) -> bool {
	let Some(cur) = sections.len().checked_sub(1) else {
		return false;
	};
	let applies = file_applies(sections, cur);
	if applies {
		sections[cur].warnings.push(IGNORED_CLOSED_FIND.to_owned());
	}
	applies
}

fn compile_sections(
	lines: &[String],
	tail: Tail,
	recovered: bool,
) -> Result<Vec<CompiledSection>, EditError> {
	#[derive(Clone, Copy)]
	enum State<'a> {
		Idle,
		Legacy,
		Find,
		Put,
		Cut,
		Block { action: BlockAction, selector: &'a str, body_start: usize, restated: bool },
	}
	let cut = || Some(RewriteBody { lines: Vec::new(), action: Action::Cut });
	let (mut sections, mut all, mut find_all, mut state) = (Vec::new(), false, false, State::Idle);
	let (mut find_lines, mut put_lines, mut finds, mut dropped) =
		(Vec::new(), None::<RewriteBody>, 0, Vec::new());

	for (index, line) in lines.iter().enumerate() {
		let Some(header) = parse_header(line) else {
			match state {
				State::Put => put_lines
					.as_mut()
					.expect("put buffer exists")
					.lines
					.push(line.clone()),
				State::Find | State::Legacy | State::Cut => find_lines.push(line.clone()),
				State::Idle if !line.trim().is_empty() => {
					if recovered {
						return Err(EditError::parse(
							"Expected a *** Find or block selector before edit text.",
						));
					}
					state = State::Legacy;
					find_lines.push(line.clone());
				},
				State::Idle | State::Block { .. } => {},
			}
			continue;
		};
		if matches!(state, State::Cut) {
			put_lines = cut();
			flush_compiled(&mut sections, all || find_all, &mut find_lines, &mut put_lines);
			state = State::Idle;
			find_all = false;
		}
		if let State::Block { action, selector, body_start, restated } = state {
			let body = &lines[body_start..index];
			let replace = !restated
				&& matches!((action, &header), (BlockAction::Replace, Header::Action(Action::Replace)));
			if replace && body.iter().all(|r| r.trim().is_empty()) {
				state = State::Block { action, selector, body_start: index + 1, restated: true };
				continue;
			}
			if replace {
				let section = current_section(&mut sections);
				section.headers = true;
				section.warnings.push(QUOTED_BLOCK_BODY.to_owned());
				find_lines.push(selector.to_owned());
				find_lines.extend_from_slice(body);
				state = State::Find;
			} else {
				compile_block(&mut sections, action, selector, body, Tail::Closed)?;
				if let Header::Action(next) = header {
					return Err(EditError::parse(format!(
						"Invalid block edit: {} already names its action. Start a new selector before \
						 {}.",
						action.header(),
						next.header()
					)));
				}
			}
		} else if !matches!(header, Header::Action(_)) {
			if matches!(state, State::Find) && !finish_find(&mut find_lines, false) {
				if sections.is_empty() {
					return Err(missing_action(lines, finds));
				}
				find_lines.clear();
				dropped.push((sections.len() - 1, finds));
			}
			flush_compiled(&mut sections, all || find_all, &mut find_lines, &mut put_lines);
		}
		let action = match header {
			Header::Edit { path, all: next_all } => {
				state = State::Idle;
				if let Some(path) = path {
					sections.push(CompiledSection { path, ..CompiledSection::default() });
				}
				(all, find_all) = (next_all, false);
				continue;
			},
			Header::Find { all: next_all } => {
				finds += 1;
				current_section(&mut sections).headers = true;
				(state, find_all) = (State::Find, next_all);
				continue;
			},
			Header::Block(action, selector) => {
				if all {
					return Err(EditError::parse(BLOCK_ALL_ERROR));
				}
				state = State::Block { action, selector, body_start: index + 1, restated: false };
				find_all = false;
				continue;
			},
			Header::InvalidBlock(msg) => return Err(EditError::parse(msg)),
			Header::Action(action) => action,
		};
		let rest = &lines[index + 1..];
		if matches!(action, Action::Cut)
			&& rest
				.iter()
				.find(|r| !r.trim().is_empty())
				.is_some_and(|r| parse_header(r).is_none())
			&& (matches!(state, State::Idle | State::Put)
				|| matches!(state, State::Find) && find_lines.iter().all(|r| r.trim().is_empty()))
		{
			flush_compiled(&mut sections, all || find_all, &mut find_lines, &mut put_lines);
			current_section(&mut sections).headers = true;
			state = State::Cut;
			continue;
		}
		if let Some((staged, complete)) = put_lines
			.as_ref()
			.map(|s| (s.action, s.lines.iter().any(|r| !r.trim().is_empty())))
		{
			match (staged, action) {
				(Action::Insert(first), Action::Insert(second)) if first != second => {
					let anchor = find_lines.clone();
					flush_compiled(&mut sections, all || find_all, &mut find_lines, &mut put_lines);
					find_lines = anchor;
					state = State::Find;
				},
				(_, Action::Replace | Action::Insert(_))
					if complete
						&& rest
							.iter()
							.all(|r| r.trim().is_empty() || is_envelope_end(r.trim())) =>
				{
					current_section(&mut sections).warnings.push(format!(
						"Ignored the {} ending the payload: it had no text, and the operation before it \
						 already had its action.",
						action.header()
					));
					break;
				},
				_ => return Err(conflicting_operators(staged.header(), action.header())),
			}
		}
		if recovered
			&& (!matches!(state, State::Find) || find_lines.iter().all(|r| r.trim().is_empty()))
		{
			return Err(EditError::parse("An edit action needs its own nonempty *** Find selector."));
		}
		put_lines = Some(RewriteBody { lines: Vec::new(), action });
		if matches!(action, Action::Cut | Action::Paste(_)) {
			flush_compiled(&mut sections, all || find_all, &mut find_lines, &mut put_lines);
			(state, find_all) = (State::Idle, false);
		} else {
			state = State::Put;
		}
	}
	if matches!(state, State::Cut) {
		put_lines = cut();
	}
	if let State::Block { action, selector, body_start, .. } = state {
		compile_block(&mut sections, action, selector, &lines[body_start..], tail)?;
	} else {
		if matches!(state, State::Find) && !finish_find(&mut find_lines, tail == Tail::Streaming) {
			if tail != Tail::Closed || !ignore_stray_find(&mut sections) {
				if sections.is_empty() {
					return Err(missing_action(lines, finds));
				}
				dropped.push((sections.len() - 1, finds));
			}
			find_lines.clear();
		}
		flush_compiled(&mut sections, all || find_all, &mut find_lines, &mut put_lines);
	}
	for (section, ordinal) in dropped {
		if !file_applies(&sections, section) {
			return Err(missing_action(lines, ordinal));
		}
		let total = find_count(lines);
		sections[section].warnings.push(format!(
			"Ignored *** Find {ordinal} of {total}: it has no *** Replace or other action. The other \
			 operations were applied; to also change that text, send its *** Find again with an \
			 action."
		));
	}
	Ok(sections)
}

/// Only a tool payload opening in the recovered dialect opts into its aliases;
/// canonical bodies stay literal source text.
fn tool_lines(input: &str, partial: bool) -> Result<(Vec<String>, bool), EditError> {
	let mut lines: Vec<_> = input.lines().map(str::to_owned).collect();
	let Some(first) = lines.iter().position(|r| !r.trim().is_empty()) else {
		return Ok((lines, false));
	};
	if !lines[first].trim_start().starts_with("***") {
		return Ok((lines, false));
	}
	let wrapper = matches!(lines[first].trim(), "*** Begin" | "*** Input" | "*** Start Patch");
	let start = if wrapper || lines[first].trim() == "*** Begin Patch" {
		(first + 1..lines.len())
			.find(|&i| !lines[i].trim().is_empty())
			.unwrap_or(lines.len())
	} else {
		first
	};
	let recovered = wrapper || lines.get(start).is_some_and(|l| file_alias(l).is_some());
	let invalid = || {
		EditError::parse(
			"Expected an explicit file target followed by a sloppy selector. Use *** Edit File: path \
			 and *** Find.",
		)
	};
	let mixed = || {
		EditError::parse("Do not mix sloppy selectors and patch hunks or file actions in one edit.")
	};
	if recovered {
		if !lines.get(start).is_some_and(|l| {
			file_alias(l).is_some()
				|| matches!(parse_header(l), Some(Header::Edit { path: Some(_), .. }))
		}) {
			return Err(invalid());
		}
		if start != first {
			lines[first].clear();
		}
		if let Some(end) = lines.iter().rposition(|r| !r.trim().is_empty())
			&& matches!(lines[end].trim(), "*** End" | "*** End Patch")
		{
			lines.truncate(end);
		}
	}
	let (mut body_closers, mut literal_body) = (false, false);
	for i in start..lines.len() {
		let line = lines[i].trim();
		if recovered && line.starts_with("@@") {
			return Err(mixed());
		}
		if !line.starts_with("***") {
			continue;
		}
		if !recovered && let Some(h) = parse_header(line) {
			literal_body = matches!(
				h,
				Header::Action(Action::Insert(_))
					| Header::Block(BlockAction::Replace | BlockAction::Insert(_), _)
			);
			continue;
		}
		if recovered && matches!(line, "*** Begin" | "*** Input" | "*** Start Patch") {
			return Err(invalid());
		}
		let next = lines[i + 1..]
			.iter()
			.map(|r| r.trim())
			.find(|r| !r.is_empty());
		let selector =
			|| matches!(next.and_then(parse_header), Some(Header::Find { .. } | Header::Block(..)));
		if foreign_action(line) {
			if recovered
				|| selector()
				|| !literal_body && next.is_some_and(|r| r.starts_with(['+', '@']))
			{
				return Err(mixed());
			}
			continue;
		}
		let alias = file_alias(line);
		if !recovered {
			if alias.is_some()
				&& (selector() || !literal_body && next.is_some_and(|r| r.starts_with("@@")))
			{
				return Err(mixed());
			}
			continue;
		}
		if let Some(path) = alias {
			let path = if path.starts_with('"') {
				Cow::Owned(dec_str(path).ok_or_else(invalid)?)
			} else {
				Cow::Borrowed(path)
			};
			if path.is_empty() || !partial && !selector() {
				return Err(invalid());
			}
			lines[i] = format!("*** Edit File: {}", header_path(&path));
		} else if let Some(Header::Edit { path, .. }) = parse_header(line) {
			if path.is_none() || !partial && !selector() {
				return Err(invalid());
			}
		} else if matches!(line, "*** End" | "*** End Patch")
			&& selector()
			&& matches!(
				lines[..i].iter().rev().find_map(|r| parse_header(r)),
				Some(
					Header::Action(Action::Replace | Action::Insert(_))
						| Header::Block(BlockAction::Replace, _)
				)
			) {
			body_closers = true;
		} else if envelope_line(line) || is_envelope_end(line) {
			return Err(mixed());
		}
	}
	Ok((
		if recovered && !body_closers {
			lines
		} else {
			clean_envelope(lines)
		},
		recovered,
	))
}

pub fn split_sloppy_sections(input: &str) -> Result<Vec<SloppySection>, EditError> {
	split_sloppy_sections_for_preview(input, false)
}

pub(super) fn split_sloppy_sections_for_preview(
	input: &str,
	streaming: bool,
) -> Result<Vec<SloppySection>, EditError> {
	let mut sections = all_sections(input, streaming)?;
	sections.retain(|s| !s.body.is_empty());
	Ok(sections)
}

pub(super) fn all_sections(input: &str, streaming: bool) -> Result<Vec<SloppySection>, EditError> {
	let (mut lines, recovered) = tool_lines(input, streaming)?;
	while lines.first().is_some_and(|l| l.trim().is_empty()) {
		lines.remove(0);
	}
	if !matches!(
		parse_header(lines.first().map_or("", String::as_str)),
		Some(Header::Edit { path: Some(_), .. })
	) {
		return Ok(Vec::new());
	}
	let sections = compile_sections(&lines, Tail::of(input, streaming), recovered)?;
	let (mut merged, mut slots): (Vec<CompiledSection>, HashMap<String, usize>) =
		(Vec::with_capacity(sections.len()), HashMap::new());
	for s in sections {
		if s.path.is_empty() {
			continue;
		}
		if let Some(&slot) = slots.get(&s.path) {
			merged[slot].ir.extend(s.ir);
			merged[slot].warnings.extend(s.warnings);
			merged[slot].headers |= s.headers;
		} else {
			slots.insert(s.path.clone(), merged.len());
			merged.push(s);
		}
	}
	Ok(merged
		.into_iter()
		.map(|mut s| SloppySection {
			path:     std::mem::take(&mut s.path),
			warnings: std::mem::take(&mut s.warnings),
			body:     s.into_ir().join("\n"),
		})
		.collect())
}

pub(super) fn declared_paths(input: &str) -> Vec<String> {
	let (mut paths, mut seen) = (Vec::new(), HashSet::new());
	let Ok((lines, _)) = tool_lines(input, true) else {
		return paths;
	};
	let mut headers = lines.iter().skip_while(|l| l.trim().is_empty()).peekable();
	if !matches!(
		headers.peek().and_then(|l| parse_header(l)),
		Some(Header::Edit { path: Some(_), .. })
	) {
		return paths;
	}
	for line in headers {
		if let Some(Header::Edit { path: Some(path), .. }) = parse_header(line)
			&& seen.insert(path.clone())
		{
			paths.push(path);
		}
	}
	paths
}

/// Extract pathful sloppy payloads embedded in prose, using UTF-16 offsets.
pub fn extract_inline_sloppy_regions(text: &str) -> Vec<InlineSloppyRegion> {
	if !text.contains("***") {
		return Vec::new();
	}
	let lines: Vec<&str> = text.split('\n').collect();
	let mut starts = Vec::with_capacity(lines.len());
	let mut pos = 0;
	for line in &lines {
		starts.push(pos);
		pos += utf16_len(line) + 1;
	}
	let text_len = utf16_len(text);
	let (mut regions, mut in_fence, mut i) = (Vec::new(), false, 0);
	while i < lines.len() {
		if is_fence_line(lines[i]) {
			in_fence = !in_fence;
			i += 1;
			continue;
		}
		if in_fence || !matches!(parse_header(lines[i]), Some(Header::Edit { path: Some(_), .. })) {
			i += 1;
			continue;
		}
		let (mut last, mut collecting, mut scan) = (i, false, i + 1);
		while scan < lines.len() {
			if is_envelope_end(lines[scan].trim()) {
				break;
			}
			let Some(header) = parse_header(lines[scan]) else {
				if !collecting {
					if lines[scan].trim().is_empty() {
						scan += 1;
						continue;
					}
					break;
				}
				last = scan;
				scan += 1;
				continue;
			};
			collecting = !matches!(header, Header::Edit { .. } | Header::Action(Action::Paste(_)));
			last = scan;
			scan += 1;
		}
		let mut payload = lines[i..=last].join("\n");
		// Preserve a literal blank body row right before an envelope boundary.
		if collecting && last + 1 < lines.len() && matches!(lines[last], "" | "\r") {
			payload.push('\n');
		}
		let recognized = match split_sloppy_sections(&payload) {
			Ok(sections) => !sections.is_empty(),
			Err(err) => is_header_pair_error(&err),
		};
		if recognized {
			regions.push(InlineSloppyRegion {
				start: starts[i],
				end: (starts[last] + utf16_len(lines[last]) + 1).min(text_len),
				payload,
			});
		}
		i = scan.max(last + 1);
	}
	regions
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OpenerKind {
	Single,
	All,
	Block,
}

fn parse_opener(line: &str) -> Option<OpenerKind> {
	if line.starts_with(BLOCK_HEADER) {
		return Some(OpenerKind::Block);
	}
	match line.trim() {
		"«" => Some(OpenerKind::Single),
		"«*" => Some(OpenerKind::All),
		_ => None,
	}
}

fn control_ordinal<'a>(line: &'a str, marker: &str) -> Option<&'a str> {
	let ord = line.strip_prefix(marker)?;
	matches!(ord.as_bytes(), [b'1'..=b'9', rest @ ..] if rest.iter().all(u8::is_ascii_digit))
		.then_some(ord)
}

fn is_outer_fence(line: &str) -> bool {
	let Some(label) = line.strip_prefix("```").map(str::trim_end) else {
		return false;
	};
	label.is_empty()
		|| ["text", "xml", "html", "typescript", "ts", "tsx", "javascript", "js"]
			.into_iter()
			.any(|tag| label.eq_ignore_ascii_case(tag))
}

fn glued_control(line: &str) -> Option<(&'static str, &str)> {
	let line = line.trim_start_matches([' ', '\t']);
	let marker = ["«*", OPENER, REWRITE_HEADER]
		.into_iter()
		.find(|m| line.starts_with(m))?;
	let body = &line[marker.len()..];
	let text = header_gap(body)?;
	(!text.is_empty() && !text.starts_with(char::is_whitespace) && !text.contains('\n'))
		.then_some((marker, body))
}

pub fn normalize_input(input: &str) -> Result<String, EditError> {
	normalize_section(input, false)
}

fn normalize_section(input: &str, streaming: bool) -> Result<String, EditError> {
	let mut lines = clean_envelope(input.lines().map(str::to_owned).collect());
	while lines.first().is_some_and(|l| l.trim().is_empty()) {
		lines.remove(0);
	}
	if lines.first().is_some_and(|l| is_outer_fence(l.trim())) {
		lines.remove(0);
		while lines.last().is_some_and(|l| l.trim().is_empty()) {
			lines.pop();
		}
		lines.pop_if(|l| l.trim() == "```");
	}
	if lines.iter().any(|l| parse_header(l).is_some()) {
		let tail = if streaming {
			Tail::Streaming
		} else {
			Tail::Final
		};
		lines = compile_sections(&lines, tail, false)?
			.into_iter()
			.flat_map(CompiledSection::into_ir)
			.collect();
	} else {
		let mut split = Vec::with_capacity(lines.len());
		for mut line in lines {
			if let Some((marker, body)) = glued_control(&line) {
				let prefix = line.len() - body.len();
				line.replace_range(..prefix, "");
				split.push(marker.to_owned());
			}
			split.push(line);
		}
		lines = split;
	}
	trim_edges(&mut lines);
	Ok(lines.join("\n"))
}

#[derive(Clone, Copy)]
enum Side {
	Find,
	/// `numbered_find` keeps code like `0 || fallback` in Replace from looking
	/// numbered.
	Replace {
		numbered_find: bool,
	},
}

fn numbered_line(line: &str) -> Option<(&str, &str)> {
	let (number, rest) = scan::digits(line.trim_start())?;
	Some((number, rest.trim_start().strip_prefix([':', '|'])?))
}

fn copied_line_number(line: &str) -> Option<usize> {
	let (number, body) = numbered_line(line)?;
	if body.starts_with([':', '|', '=']) {
		return None;
	}
	number.parse().ok().filter(|&n| n > 0)
}

fn is_showing_lines(line: &str) -> bool {
	let Some(body) = line.strip_prefix('[').and_then(|r| r.strip_suffix(']')) else {
		return false;
	};
	let rest = scan::keyword(body, "Showing lines").or_else(|| {
		let count = body
			.strip_prefix(GAP)
			.or_else(|| body.strip_prefix("..."))?;
		scan::keyword(scan::digits(count)?.1, "ln elided")
	});
	rest.is_some_and(|r| scan::ends_word(r) && !r.contains('\n'))
}

fn is_elided_line(line: &str) -> bool {
	(|| {
		let (_, mut rest) = scan::digits(line)?;
		if let Some(last) = rest.strip_prefix('-') {
			rest = scan::digits(last)?.1;
		}
		Some(matches!(rest.strip_prefix(':')?.trim(), GAP | "..."))
	})()
	.unwrap_or(false)
}

fn notice_tail<'a>(line: &'a str, word: &str) -> Option<&'a str> {
	let (rest, tail) = line.split_at_checked(line.len().checked_sub(word.len())?)?;
	tail
		.eq_ignore_ascii_case(word)
		.then(|| rest.strip_suffix(char::is_whitespace))
		.flatten()
}

fn is_read_more_notice(line: &str) -> bool {
	(|| {
		let mut rest = line.strip_prefix('[')?.trim_start();
		if let Some((_, after)) = scan::digits(rest) {
			rest = scan::space(after)?;
		}
		rest = scan::space(scan::keyword(rest, "more")?)?;
		rest = scan::keyword(rest, "line")?;
		rest = scan::space(scan::keyword(rest, "s").unwrap_or(rest))?;
		rest = scan::keyword(rest, "in")?;
		let after_in = rest.strip_prefix(char::is_whitespace)?;
		let before_to = notice_tail(notice_tail(after_in, "continue]")?.trim_end(), "to")?;
		Some(before_to.match_indices('.').any(|(at, _)| {
			at > 0
				&& scan::space(&before_to[at + 1..])
					.and_then(|r| scan::keyword(r, "use"))
					.and_then(|r| r.strip_prefix(char::is_whitespace))
					.is_some_and(|op| !op.is_empty())
		}))
	})()
	.unwrap_or(false)
}

fn is_read_notice(line: &str) -> bool {
	let t = line.trim();
	is_showing_lines(t) || is_read_more_notice(t) || is_elided_line(t)
}

fn numbered_copy(lines: &[String]) -> bool {
	let nums = lines
		.iter()
		.filter(|l| !l.trim().is_empty() && !is_read_notice(l))
		.map(|l| copied_line_number(l))
		.collect::<Option<Vec<_>>>();
	nums.is_some_and(|n| !n.is_empty() && n.is_sorted_by(|a, b| a < b))
}

fn normalize_block(lines: &[String], side: Side) -> String {
	let rewrite = matches!(side, Side::Replace { .. });
	let mut cleaned: Vec<String> = lines
		.iter()
		.filter(|l| !is_read_notice(l))
		.cloned()
		.collect();
	if !rewrite {
		for l in &mut cleaned {
			if l.trim().is_empty() {
				l.clear();
			}
		}
	}
	while cleaned.last().is_some_and(|l| l.trim().is_empty()) {
		cleaned.pop();
	}
	let has_non_blank = cleaned.iter().any(|l| !l.trim().is_empty());
	let numbered_lines =
		!matches!(side, Side::Replace { numbered_find: false }) && numbered_copy(&cleaned);
	let numbered_literals = has_non_blank
		&& cleaned.iter().filter(|l| !l.trim().is_empty()).all(|l| {
			numbered_line(l).is_some_and(|(_, body)| {
				body
					.trim_start()
					.as_bytes()
					.first()
					.is_some_and(|&b| b.is_ascii_digit() || matches!(b, b'"' | b'\'' | b'`'))
			})
		});
	let all_plus = has_non_blank
		&& cleaned
			.iter()
			.filter(|l| !l.trim().is_empty())
			.all(|l| l.starts_with('+'));
	if numbered_lines && !numbered_literals {
		for l in &mut cleaned {
			if let Some((_, body)) = numbered_line(l) {
				let prefix = l.len() - body.len();
				l.replace_range(..prefix, "");
			}
		}
	}
	if rewrite {
		if cleaned.first().is_some_and(|l| l.trim() == "//") {
			cleaned.remove(0);
		}
		if cleaned
			.iter()
			.any(|l| marker_line_content(l, REMOVE_LINE).is_some())
			&& cleaned
				.iter()
				.any(|l| marker_line_content(l, ADD_LINE).is_some())
		{
			cleaned.retain(|l| marker_line_content(l, REMOVE_LINE).is_none());
		}
		for l in &mut cleaned {
			if let Some(s) = marker_line_content(l, ADD_LINE) {
				*l = s;
			}
		}
		let has_old = cleaned
			.iter()
			.any(|l| l.starts_with('-') && !l.starts_with("---"));
		let has_new = cleaned
			.iter()
			.any(|l| l.starts_with('+') && !l.starts_with("+++"));
		if has_old && has_new {
			return cleaned
				.into_iter()
				.filter(|l| !l.starts_with('-') && !l.starts_with("+++"))
				.map(|l| l.strip_prefix('+').unwrap_or(&l).to_owned())
				.collect::<Vec<_>>()
				.join("\n");
		}
		if all_plus {
			return cleaned
				.into_iter()
				.map(|l| l.strip_prefix('+').unwrap_or(&l).to_owned())
				.collect::<Vec<_>>()
				.join("\n");
		}
	}
	cleaned.join("\n")
}

fn recover_missing_separator(lines: &[String], content: &str) -> Option<(String, String)> {
	if is_diff_shaped(&lines.join("\n")) {
		return None;
	}
	let mut candidates = Vec::new();
	for split in 1..lines.len() {
		let mut rem = split;
		while lines.get(rem).is_some_and(|l| l.trim().is_empty()) {
			rem += 1;
		}
		if rem >= lines.len() {
			continue;
		}
		let pattern = normalize_block(&lines[..split], Side::Find);
		let rewrite = normalize_block(&lines[rem..], Side::Replace {
			numbered_find: numbered_copy(&lines[..split]),
		});
		if utf16_len(&pattern) < 4
			|| rewrite.replace(GAP, "").trim().is_empty()
			|| rewrite
				.split('\n')
				.any(|l| !l.trim().is_empty() && l.trim().replace(GAP, "").is_empty())
		{
			continue;
		}
		let occs: Vec<_> = content.match_indices(&pattern).map(|(at, _)| at).collect();
		if occs.len() != 1
			|| content[occs[0]..].starts_with(&normalize_block(&lines[..=rem], Side::Find))
		{
			continue;
		}
		if !candidates
			.iter()
			.any(|c: &(String, String)| c.0 == pattern && c.1 == rewrite)
		{
			candidates.push((pattern, rewrite));
		}
	}
	(candidates.len() == 1).then(|| candidates.remove(0))
}

fn emit_pairs(
	lines: &[String],
	spans: &[(usize, usize, usize, usize, usize)],
	content: &str,
) -> Option<Vec<String>> {
	let norm_content = normalize_text(content).text;
	let mut out = Vec::new();
	for &(opener, ms, me, rs, re) in spans {
		let (m_lines, r_lines) = (&lines[ms..me], &lines[rs..re]);
		let nm = normalize_text(&normalize_block(m_lines, Side::Find)).text;
		let nr = normalize_text(&normalize_block(r_lines, Side::Replace {
			numbered_find: numbered_copy(m_lines),
		}))
		.text;
		if nm.is_empty()
			|| nr.is_empty()
			|| r_lines.iter().any(|l| l.contains(SELECT_OPEN))
			|| !norm_content.contains(&nm)
			|| norm_content.contains(&nr)
		{
			return None;
		}
		out.push(lines[opener].clone());
		out.extend_from_slice(m_lines);
		out.push(REWRITE_HEADER.to_owned());
		out.extend_from_slice(r_lines);
	}
	Some(out)
}

fn recover_alternating_separators(lines: &[String], content: &str) -> Option<Vec<String>> {
	if lines.iter().any(|l| l.trim() == REWRITE_HEADER) {
		return None;
	}
	let headers: Vec<_> = lines
		.iter()
		.enumerate()
		.filter_map(|(i, l)| parse_opener(l).map(|_| i))
		.collect();
	if headers.len() < 2 || !headers.len().is_multiple_of(2) || headers[0] != 0 {
		return None;
	}
	let spans: Vec<_> = (0..headers.len())
		.step_by(2)
		.map(|p| {
			(
				headers[p],
				headers[p] + 1,
				headers[p + 1],
				headers[p + 1] + 1,
				headers.get(p + 2).copied().unwrap_or(lines.len()),
			)
		})
		.collect();
	emit_pairs(lines, &spans, content)
}

fn recover_bracket_pairs(lines: &[String], content: &str) -> Option<Vec<String>> {
	let (mut items, mut open) = (Vec::new(), None);
	for (i, line) in lines.iter().enumerate() {
		let t = line.trim();
		if parse_opener(line).is_some() {
			if open.replace(i).is_some() {
				return None;
			}
		} else if t == REWRITE_HEADER {
			items.push((open?, i));
			open = None;
		} else if open.is_none() && !t.is_empty() {
			return None;
		}
	}
	if open.is_some() || items.len() < 2 || !items.len().is_multiple_of(2) {
		return None;
	}
	let spans: Vec<_> = (0..items.len())
		.step_by(2)
		.map(|p| (items[p].0, items[p].0 + 1, items[p].1, items[p + 1].0 + 1, items[p + 1].1))
		.collect();
	emit_pairs(lines, &spans, content)
}

fn has_inline_selection(pattern: &str) -> bool {
	pattern.split(SELECT_OPEN).skip(1).any(|tail| {
		tail
			.split_once(SELECT_CLOSE)
			.map_or(tail, |(sel, _)| sel)
			.contains(SELECT_DIVIDER)
	})
}

fn validate_selection_markers(pattern: &str, op_num: usize) -> Result<(), EditError> {
	let (opens, closes) =
		(pattern.matches(SELECT_OPEN).count(), pattern.matches(SELECT_CLOSE).count());
	if opens == closes {
		return Ok(());
	}
	Err(EditError::parse(if opens > closes {
		format!("Operation {op_num} has an unclosed selection marker ⟪; add closing ⟫.")
	} else {
		format!("Operation {op_num} has an unmatched closing selection marker ⟫; add opening ⟪.")
	}))
}

fn resolve_literal_dividers(selected: &str, op_num: usize) -> (String, String, String) {
	let divs: Vec<_> = selected
		.match_indices(SELECT_DIVIDER)
		.map(|(at, _)| at)
		.collect();
	let last = *divs.last().expect("multiple dividers");
	let (old, new, detail) = if last + SELECT_DIVIDER.len() == selected.len() {
		(
			&selected[..last],
			"",
			format!(
				" and ended with one; it was read as a deletion of the selected text with the inner \
				 {SELECT_DIVIDER}s literal"
			),
		)
	} else if divs.len() % 2 == 1 {
		let mid = divs[(divs.len() - 1) / 2];
		(
			&selected[..mid],
			&selected[mid + SELECT_DIVIDER.len()..],
			"; the middle one was read as the divider and the others as literal text".to_owned(),
		)
	} else {
		(
			selected,
			"",
			" with no unambiguous divider; it was read as a deletion of the selected text".to_owned(),
		)
	};
	(
		old.to_owned(),
		new.to_owned(),
		format!(
			"Note: operation {op_num}'s selection contained {} {SELECT_DIVIDER} characters{detail}. \
			 Selections containing literal {SELECT_DIVIDER} are ambiguous; state those lines with a \
			 {REWRITE_HEADER} block rewrite instead.",
			divs.len()
		),
	)
}

fn parse_inline_pattern(
	pattern: &str,
	op_num: usize,
) -> Result<(String, Vec<String>, Vec<String>), EditError> {
	validate_selection_markers(pattern, op_num)?;
	let (mut out, mut repls, mut notes) = (String::new(), Vec::new(), Vec::new());
	let (mut saw_bare, mut saw_inline, mut i) = (false, false, 0);
	while i < pattern.len() {
		if pattern[i..].starts_with(SELECT_CLOSE) {
			return Err(EditError::parse(format!(
				"Operation {op_num} has an unmatched closing selection marker ⟫; add opening ⟪."
			)));
		}
		if !pattern[i..].starts_with(SELECT_OPEN) {
			let ch = pattern[i..].chars().next().expect("character at boundary");
			out.push(ch);
			i += ch.len_utf8();
			continue;
		}
		let sel_s = i + SELECT_OPEN.len();
		let close = sel_s
			+ pattern[sel_s..]
				.find(SELECT_CLOSE)
				.expect("validated close");
		let selected = &pattern[sel_s..close];
		if selected.contains(SELECT_OPEN) {
			return Err(EditError::parse(format!(
				"Operation {op_num} has nested selection markers; use one selection per replacement."
			)));
		}
		if let Some(div) = selected.find(SELECT_DIVIDER) {
			saw_inline = true;
			let (old, new) = if selected[div + SELECT_DIVIDER.len()..].contains(SELECT_DIVIDER) {
				let (old, new, note) = resolve_literal_dividers(selected, op_num);
				notes.push(note);
				(old, new)
			} else {
				(selected[..div].to_owned(), selected[div + SELECT_DIVIDER.len()..].to_owned())
			};
			out.push_str(SELECT_OPEN);
			out.push_str(&old);
			out.push_str(SELECT_CLOSE);
			repls.push(new);
		} else {
			saw_bare = true;
			out.push_str(&pattern[i..close + SELECT_CLOSE.len()]);
		}
		i = close + SELECT_CLOSE.len();
	}
	if saw_bare && saw_inline {
		return Err(EditError::parse(format!(
			"Operation {op_num} mixes inline and bare selections. Use \
			 {SELECT_OPEN}old{SELECT_DIVIDER}new{SELECT_CLOSE} for every selection, or use a \
			 {REWRITE_HEADER} rewrite for all bare selections."
		)));
	}
	Ok((out, repls, notes))
}

fn selection_only(line: &str) -> Option<&str> {
	let body = line.strip_prefix(SELECT_OPEN)?.strip_suffix(SELECT_CLOSE)?;
	(!body.contains(['⟪', '⟫'])).then_some(body)
}

fn relocate_selection_lines(pattern_text: &str) -> String {
	let mut lines: Vec<String> = pattern_text.split('\n').map(str::to_owned).collect();
	let mut i = 1;
	while i < lines.len() {
		let prev = lines[i - 1].clone();
		let Some(sel) = selection_only(lines[i].trim()) else {
			i += 1;
			continue;
		};
		if prev.contains(SELECT_OPEN) || prev.contains(GAP) || prev.trim().is_empty() {
			i += 1;
			continue;
		}
		let old = normalize_text(sel).text;
		let norm = normalize_text(&prev);
		let Some(first) = (!old.is_empty()).then(|| norm.text.find(&old)).flatten() else {
			i += 1;
			continue;
		};
		if norm.text[first + old.len()..].contains(&old) || norm.text == old {
			i += 1;
			continue;
		}
		let (rs, re) = (norm.start_at(first, 0), norm.end_at(first + old.len(), prev.len()));
		lines[i - 1] = format!("{}{}{}", &prev[..rs], lines[i].trim(), &prev[re..]);
		lines.remove(i);
		i = i.saturating_sub(1).max(1);
	}
	lines.join("\n")
}

fn register_reference(line: &str) -> Option<&str> {
	control_ordinal(line, REWRITE_HEADER)
}

fn pattern_reference(pattern: &str) -> Option<String> {
	pattern
		.split('\n')
		.find_map(|l| register_reference(l.trim()).map(str::to_owned))
}

fn bare_desired_starts(text: &str) -> impl Iterator<Item = usize> {
	text.match_indices(SELECT_OPEN).filter_map(|(at, _)| {
		let start = at + SELECT_OPEN.len();
		let content = &text[start..];
		let end = content.find(['⟪', '⟫', '│', '\n', '…'])?;
		(end > 0 && content[end..].starts_with(SELECT_CLOSE)).then_some(start)
	})
}

fn has_bare_desired(pattern: &str) -> bool {
	pattern.as_bytes().contains(&SELECT_OPEN.as_bytes()[0])
		&& bare_desired_starts(pattern).next().is_some()
}

fn embed_bare_desired(pattern: &str) -> String {
	let mut starts = bare_desired_starts(pattern);
	let Some(first) = starts.next() else {
		return pattern.to_owned();
	};
	let (mut out, mut from) =
		(String::with_capacity(pattern.len() + GAP.len() + SELECT_DIVIDER.len()), 0);
	for start in std::iter::once(first).chain(starts) {
		out.push_str(&pattern[from..start]);
		out.push_str(GAP);
		out.push_str(SELECT_DIVIDER);
		from = start;
	}
	out.push_str(&pattern[from..]);
	out
}

fn expand_echoed_line_selection(pattern_text: &str, rewrite_text: &str) -> Option<String> {
	let rw_lines: Vec<_> = rewrite_text
		.split('\n')
		.filter(|l| !l.trim().is_empty())
		.collect();
	if rw_lines.len() != 1 {
		return None;
	}
	let mut lines: Vec<String> = pattern_text.split('\n').map(str::to_owned).collect();
	let idx = lines.iter().position(|l| l.contains(SELECT_OPEN))?;
	let line = lines[idx].clone();
	let open = (!line.contains(GAP))
		.then(|| line.find(SELECT_OPEN))
		.flatten()?;
	let sel_s = open + SELECT_OPEN.len();
	let close = sel_s + line[sel_s..].find(SELECT_CLOSE)?;
	if line[sel_s..].contains(SELECT_OPEN)
		|| lines
			.iter()
			.enumerate()
			.any(|(a, e)| a != idx && e.contains(SELECT_OPEN))
	{
		return None;
	}
	let (prefix, suffix, selected) =
		(&line[..open], &line[close + SELECT_CLOSE.len()..], &line[sel_s..close]);
	if prefix.trim().is_empty()
		|| suffix.contains(SELECT_CLOSE)
		|| selected.contains(SELECT_DIVIDER)
		|| !normalize_text(rw_lines[0])
			.text
			.starts_with(&normalize_text(prefix).text)
	{
		return None;
	}
	lines[idx] = format!("{SELECT_OPEN}{prefix}{selected}{suffix}{SELECT_CLOSE}");
	Some(lines.join("\n"))
}

pub fn marker_line_content(line: &str, marker: &str) -> Option<String> {
	let indent = indent_width(line);
	line[indent..]
		.starts_with(marker)
		.then(|| format!("{}{}", &line[..indent], &line[indent + marker.len()..]))
}

pub fn has_marker_lines(pattern_text: &str) -> bool {
	(pattern_text.contains(ADD_LINE) || pattern_text.contains(REMOVE_LINE))
		&& pattern_text.split('\n').any(|l| {
			marker_line_content(l, ADD_LINE).is_some() || marker_line_content(l, REMOVE_LINE).is_some()
		})
}

pub(crate) fn missing_unmarked_lines(content: &str, source_pattern_text: &str) -> Vec<String> {
	let haystack = normalize_text(content).text;
	let mut missing = Vec::new();
	for line in source_pattern_text.split('\n') {
		if marker_line_content(line, ADD_LINE).is_some()
			|| marker_line_content(line, REMOVE_LINE).is_some()
			|| line.contains(SELECT_OPEN)
			|| line.contains(SELECT_CLOSE)
		{
			continue;
		}
		let frags: Vec<_> = line
			.split(GAP)
			.map(|f| normalize_text(f).text)
			.filter(|f| !f.is_empty())
			.collect();
		if !frags.is_empty() && frags.iter().any(|f| !haystack.contains(f)) {
			missing.push(line.trim().to_owned());
		}
	}
	missing
}

#[cold]
fn wide_token_char(c: char) -> bool {
	matches!(c.general_category_group(), GeneralCategoryGroup::Letter | GeneralCategoryGroup::Number)
}

fn is_token_char(c: char) -> bool {
	c.is_ascii_alphanumeric() || matches!(c, '$' | '_') || !c.is_ascii() && wide_token_char(c)
}

fn is_near_variant(anchor: &str, added: &str) -> bool {
	let (left, right) = (anchor.trim(), added.trim());
	if anchor.contains(SELECT_OPEN)
		|| left.is_empty()
		|| left == right
		|| utf16_len(left) < 4
		|| utf16_len(right) < 4
	{
		return false;
	}
	fn counts(s: &str) -> HashMap<&str, usize> {
		let mut map = HashMap::<&str, usize>::new();
		for tok in s.split(|c| !is_token_char(c)).filter(|t| !t.is_empty()) {
			*map.entry(tok).or_insert(0) += 1;
		}
		map
	}
	let (lc, rc) = (counts(left), counts(right));
	let (lt, rt): (usize, usize) = (lc.values().sum(), rc.values().sum());
	if lt == 0 || rt == 0 {
		return false;
	}
	let shared: usize = lc
		.iter()
		.map(|(t, c)| (*c).min(rc.get(t).copied().unwrap_or(0)))
		.sum();
	(2.0 * shared as f64) / (lt + rt) as f64 >= 0.8
}

fn encode_literal_markers(text: &str) -> String {
	text
		.replace(SELECT_OPEN, LITERAL_OPEN)
		.replace(SELECT_CLOSE, LITERAL_CLOSE)
		.replace(SELECT_DIVIDER, LITERAL_DIVIDER)
}

pub(super) fn decode_literal_markers(text: &str) -> String {
	text
		.replace(LITERAL_OPEN, SELECT_OPEN)
		.replace(LITERAL_CLOSE, SELECT_CLOSE)
		.replace(LITERAL_DIVIDER, SELECT_DIVIDER)
}

fn wrap_trailing_anchor(out: &mut [String], added: &[String]) -> bool {
	let Some(prev) = out.last().cloned() else {
		return false;
	};
	let (head, tail) = prev
		.rfind(SELECT_CLOSE)
		.map_or(("", prev.as_str()), |at| prev.split_at(at + SELECT_CLOSE.len()));
	if tail.trim().is_empty()
		|| tail.contains(GAP)
		|| tail.contains(SELECT_DIVIDER)
		|| tail.contains(SELECT_OPEN)
	{
		return false;
	}
	*out.last_mut().expect("non-empty output") = format!(
		"{head}{SELECT_OPEN}{tail}{SELECT_DIVIDER}{tail}\n{}{SELECT_CLOSE}",
		added.join("\n")
	);
	true
}

fn embed_marker_lines(pattern_text: &str) -> String {
	if !has_marker_lines(pattern_text) {
		return pattern_text.to_owned();
	}
	let lines: Vec<&str> = pattern_text.split('\n').collect();
	let (mut out, mut i) = (Vec::new(), 0);
	while i < lines.len() {
		let mut removed = Vec::new();
		while let Some(l) = lines
			.get(i)
			.and_then(|l| marker_line_content(l, REMOVE_LINE))
		{
			removed.push(l);
			i += 1;
		}
		let mut added = Vec::new();
		while let Some(l) = lines.get(i).and_then(|l| marker_line_content(l, ADD_LINE)) {
			added.push(encode_literal_markers(&l));
			i += 1;
		}
		if !removed.is_empty() {
			out.push(format!(
				"{SELECT_OPEN}{}{SELECT_DIVIDER}{}{SELECT_CLOSE}",
				removed.join("\n"),
				added.join("\n")
			));
		} else if added.is_empty() {
			out.push(lines[i].to_owned());
			i += 1;
		} else if added.len() == 1
			&& let Some(anchor) = out.pop_if(|a| is_near_variant(a, &added[0]))
		{
			out.push(format!("{SELECT_OPEN}{anchor}{SELECT_DIVIDER}{}{SELECT_CLOSE}", added[0]));
		} else {
			let gap_below = lines[i..]
				.iter()
				.find(|l| !l.trim().is_empty())
				.is_some_and(|l| l.trim() == GAP);
			if let Some(&next) = lines.get(i) {
				if gap_below && wrap_trailing_anchor(&mut out, &added) {
					out.push(next.to_owned());
				} else {
					out.push(format!(
						"{SELECT_OPEN}{SELECT_DIVIDER}{}\n{SELECT_CLOSE}{next}",
						added.join("\n")
					));
				}
				i += 1;
			} else {
				out.push(format!("{SELECT_OPEN}{SELECT_DIVIDER}{}\n{SELECT_CLOSE}", added.join("\n")));
			}
		}
	}
	out.join("\n")
}

fn recover_stray_close_divider(pattern: &str) -> Option<String> {
	if !pattern.as_bytes().contains(&SELECT_OPEN.as_bytes()[0]) {
		return None;
	}
	let (opens, closes) =
		(pattern.matches(SELECT_OPEN).count(), pattern.matches(SELECT_CLOSE).count());
	if closes <= opens || opens == 0 {
		return None;
	}
	let (mut surplus, mut repaired, mut from) =
		(closes - opens, String::with_capacity(pattern.len()), 0);
	for (at, _) in pattern.match_indices(SELECT_OPEN) {
		let content_at = at + SELECT_OPEN.len();
		let content = &pattern[content_at..];
		let first = content.find(['⟪', '⟫', '│', '\n'])?;
		let Some(after) = content[first..].strip_prefix(SELECT_CLOSE) else {
			continue;
		};
		let second = after.find(['⟪', '⟫', '│', '\n'])?;
		if after[second..].starts_with(SELECT_CLOSE) {
			surplus = surplus.checked_sub(1)?;
			repaired.push_str(&pattern[from..content_at + first]);
			repaired.push_str(SELECT_DIVIDER);
			from = content_at + first + SELECT_CLOSE.len();
		}
	}
	if surplus != 0 {
		return None;
	}
	repaired.push_str(&pattern[from..]);
	Some(repaired)
}

fn recover_directive_rewrite(
	pattern_text: &str,
	rewrite_text: &str,
	all: bool,
	op_num: usize,
) -> Result<Option<Operation>, EditError> {
	let lines: Vec<_> = rewrite_text
		.split('\n')
		.map(str::trim)
		.filter(|l| !l.is_empty())
		.collect();
	if lines.is_empty() {
		return Ok(None);
	}
	let (mut unique, mut seen) = (Vec::new(), HashSet::new());
	for line in lines {
		let Some((old, new)) = selection_only(line).and_then(|c| c.split_once(SELECT_DIVIDER)) else {
			return Ok(None);
		};
		if old.is_empty() || new.contains(SELECT_DIVIDER) {
			return Ok(None);
		}
		if seen.insert(old) {
			unique.push((old, new));
		}
	}
	unique.sort_by_key(|e| std::cmp::Reverse(utf16_len(e.0)));
	let (mut segs, mut matched) = (vec![(pattern_text.to_owned(), false)], false);
	for (old, next) in unique {
		let mut rewritten = Vec::new();
		for (seg, locked) in segs {
			if locked {
				rewritten.push((seg, true));
				continue;
			}
			let mut from = 0;
			while let Some(rel) = seg[from..].find(old) {
				let at = from + rel;
				if at > from {
					rewritten.push((seg[from..at].to_owned(), false));
				}
				rewritten
					.push((format!("{SELECT_OPEN}{old}{SELECT_DIVIDER}{next}{SELECT_CLOSE}"), true));
				matched = true;
				from = at + old.len();
			}
			if from < seg.len() {
				rewritten.push((seg[from..].to_owned(), false));
			}
		}
		segs = rewritten;
	}
	if !matched {
		return Ok(None);
	}
	let marked: String = segs.into_iter().map(|s| s.0).collect();
	let op = create_operation_text(&marked, "", all, op_num, false)?.with_note(Some(format!(
		"Note: operation {op_num}'s REWRITE listed ⟪old│new⟫ directives; they were applied to every \
		 occurrence inside the MATCH. Put selections in the MATCH itself, or state the final text \
		 in REWRITE."
	)));
	Ok(Some(op))
}

fn recover_mixed_rewrite_forms(
	source_pattern_text: &str,
	rewrite_text: &str,
	all: bool,
	op_num: usize,
) -> Result<Operation, EditError> {
	let (inline_pattern, repls, mut notes) = parse_inline_pattern(source_pattern_text, op_num)?;
	let (mut current, mut desired, mut ri, mut i) = (String::new(), String::new(), 0, 0);
	while let Some(rel) = inline_pattern[i..].find(SELECT_OPEN) {
		let open = i + rel;
		let sel_s = open + SELECT_OPEN.len();
		let close = sel_s
			+ inline_pattern[sel_s..]
				.find(SELECT_CLOSE)
				.expect("validated");
		let (between, sel) = (&inline_pattern[i..open], &inline_pattern[sel_s..close]);
		current.push_str(between);
		current.push_str(sel);
		desired.push_str(between);
		desired.push_str(repls.get(ri).map_or(sel, String::as_str));
		ri += 1;
		i = close + SELECT_CLOSE.len();
	}
	current.push_str(&inline_pattern[i..]);
	desired.push_str(&inline_pattern[i..]);
	let (norm_rw, norm_des) = (normalize_text(rewrite_text).text, normalize_text(&desired).text);
	let rw_lines: Vec<_> = rewrite_text
		.split('\n')
		.map(|l| normalize_text(l).text)
		.filter(|l| !l.is_empty())
		.collect();
	let echoes = !rw_lines.is_empty()
		&& rw_lines.len() == repls.len()
		&& rw_lines
			.iter()
			.zip(&repls)
			.all(|(l, r)| *l == normalize_text(r).text);
	let redundant = norm_rw.is_empty()
		|| norm_rw == norm_des
		|| norm_rw == normalize_text(&current).text
		|| norm_des.contains(&norm_rw)
		|| echoes;
	let lead = format!(
		"Note: operation {op_num} combined \
		 {SELECT_OPEN}current{SELECT_DIVIDER}desired{SELECT_CLOSE} replacements with a \
		 {REWRITE_HEADER} REWRITE"
	);
	let (op, tail) = if redundant {
		(
			create_operation_text(source_pattern_text, "", all, op_num, false)?,
			format!(
				"{lead}; the REWRITE only restated the inline result and was ignored. Use one form \
				 per operation."
			),
		)
	} else {
		(
			create_operation_text(&current, rewrite_text, all, op_num, true)?,
			format!(
				"{lead}; the {REWRITE_HEADER} REWRITE was applied as the final text for the match. \
				 Use one form per operation."
			),
		)
	};
	notes.push(tail);
	Ok(op.with_note(Some(notes.join("\n"))))
}

fn create_operation_text(
	source_pattern_text: &str,
	rewrite_text: &str,
	all: bool,
	op_num: usize,
	has_explicit_rewrite: bool,
) -> Result<Operation, EditError> {
	let mut embedded = embed_marker_lines(source_pattern_text);
	if let Some(repaired) = recover_stray_close_divider(&embedded) {
		let mut op =
			create_operation_text(&repaired, rewrite_text, all, op_num, has_explicit_rewrite)?;
		source_pattern_text.clone_into(&mut op.source_pattern_text);
		push_note(
			&mut op.recovery_note,
			format!(
				"Note: operation {op_num} wrote {SELECT_CLOSE} where the {SELECT_DIVIDER} divider \
				 belongs; {SELECT_OPEN}old{SELECT_CLOSE}new{SELECT_CLOSE} was read as \
				 {SELECT_OPEN}old{SELECT_DIVIDER}new{SELECT_CLOSE}."
			),
		);
		return Ok(op);
	}
	if !has_explicit_rewrite && has_bare_desired(&embedded) {
		embedded = embed_bare_desired(&embedded);
	}
	if !has_inline_selection(&embedded)
		&& has_explicit_rewrite
		&& let Some(op) = recover_directive_rewrite(&embedded, rewrite_text, all, op_num)?
	{
		return Ok(op);
	}
	if has_inline_selection(&embedded) {
		if has_explicit_rewrite {
			return recover_mixed_rewrite_forms(&embedded, rewrite_text, all, op_num);
		}
		let (inline_pattern, replacements, notes) = parse_inline_pattern(&embedded, op_num)?;
		let note = (!notes.is_empty()).then(|| notes.join("\n"));
		let (before, last) = inline_pattern
			.rsplit_once('\n')
			.unwrap_or(("", &inline_pattern));
		if replacements.len() == 1
			&& replacements[0].is_empty()
			&& last.trim_matches([' ', '\t']) == "⟪⟫"
			&& !normalize_text(before).text.is_empty()
		{
			return Ok(Operation::new(
				before,
				source_pattern_text,
				OperationRewrite::Explicit { text: String::new() },
				all,
				false,
			)
			.with_note(note));
		}
		if let Some(r) = pattern_reference(&inline_pattern) {
			return Err(EditError::parse(format!(
				"{REWRITE_HEADER}{r} is valid only inside an inline replacement or REWRITE, never \
				 MATCH."
			)));
		}
		return Ok(Operation::new(
			relocate_selection_lines(&inline_pattern),
			source_pattern_text,
			OperationRewrite::Inline { replacements },
			all,
			false,
		)
		.with_note(note));
	}
	if let Some(r) = pattern_reference(source_pattern_text) {
		return Err(EditError::parse(format!(
			"{REWRITE_HEADER}{r} is valid only in REWRITE, never MATCH."
		)));
	}
	if !rewrite_text.trim().is_empty()
		&& let Some(echoed) = expand_echoed_line_selection(source_pattern_text, rewrite_text)
	{
		return Ok(Operation::new(
			echoed,
			source_pattern_text,
			OperationRewrite::Explicit { text: rewrite_text.to_owned() },
			all,
			false,
		)
		.with_note(Some(format!(
			"Note: operation {op_num}'s REWRITE restated the whole selection-bearing line, so the \
			 full line was replaced. A REWRITE after a bare selection replaces only the selected \
			 span; state just the span's new text, or select the whole line."
		))));
	}
	Ok(Operation::new(
		source_pattern_text,
		source_pattern_text,
		OperationRewrite::Explicit { text: rewrite_text.to_owned() },
		all,
		false,
	))
}

pub fn create_operation(
	source_pattern_text: &str,
	rewrite: OperationRewrite,
	all: bool,
	_content: &str,
	op_num: usize,
) -> Result<Operation, EditError> {
	match rewrite {
		OperationRewrite::Explicit { text } => {
			create_operation_text(source_pattern_text, &text, all, op_num, true)
		},
		rewrite => literal_operation(source_pattern_text.to_owned(), rewrite, all, false, op_num),
	}
}

fn literal_operation(
	source: String,
	rewrite: OperationRewrite,
	all: bool,
	block: bool,
	num: usize,
) -> Result<Operation, EditError> {
	if let OperationRewrite::Insert { text, at } = &rewrite
		&& text.is_empty()
	{
		return Err(EditError::parse(format!(
			"Operation {num} has an empty {}; include the new lines to insert.",
			at.header()
		)));
	}
	Ok(Operation::new(source.clone(), source, rewrite, all, block))
}

fn keep_trailing_blanks(
	operations: &mut [Operation],
	blanks: Option<(usize, usize)>,
	content: &str,
) {
	let (Some((find_blanks, rw_blanks)), Some(op)) = (blanks, operations.last_mut()) else {
		return;
	};
	let OperationRewrite::Explicit { text } = &mut op.rewrite else {
		return;
	};
	if op.all || *text != op.pattern_text || op.pattern_text != op.source_pattern_text {
		return;
	}
	let padded = format!("{}{}", op.pattern_text, "\n".repeat(find_blanks));
	let whole_lines = content.match_indices(&padded).any(|(at, _)| {
		let after = &content[at + padded.len()..];
		content[..at]
			.rsplit('\n')
			.next()
			.is_none_or(|h| h.trim().is_empty())
			&& (find_blanks > 0 || after.is_empty() || after.starts_with('\n'))
	});
	if whole_lines {
		text.push_str(&"\n".repeat(rw_blanks));
		op.source_pattern_text.clone_from(&padded);
		op.pattern_text = padded;
	}
}

fn finish_operation(
	lines: &[String],
	end_index: usize,
	path: &str,
	pattern_lines: &[String],
	rewrite_lines: &[String],
	ref_sep: Option<&str>,
	all: bool,
	ops: &mut Vec<Operation>,
) -> Result<(), EditError> {
	let source = normalize_block(pattern_lines, Side::Find);
	let rewrite =
		normalize_block(rewrite_lines, Side::Replace { numbered_find: numbered_copy(pattern_lines) });
	if let Some(reference) = ref_sep.filter(|_| rewrite.trim().is_empty()) {
		if !has_inline_selection(&source) {
			let mut corrected = lines.to_vec();
			if let Some(sep_i) = corrected[..end_index]
				.iter()
				.rposition(|l| l.trim() == reference)
			{
				REWRITE_HEADER.clone_into(&mut corrected[sep_i]);
				corrected.insert(end_index, "{final text}".to_owned());
			}
			return Err(EditError::parse(format!(
				"{reference} after *** Find reads as the *** Replace separator, leaving *** Replace \
				 empty.\nCopy-ready corrected payload (fill in the final text):\n{}",
				ir_to_payload(&corrected.iter().map(String::as_str).collect::<Vec<_>>(), path)
			)));
		}
		ops.push(create_operation_text(&source, "", all, ops.len() + 1, false)?);
		return Ok(());
	}
	if !has_inline_selection(&source) && !has_marker_lines(&source) {
		let mut body = rewrite_lines.to_vec();
		trim_edges(&mut body);
		let add_only = !normalize_text(&source).text.is_empty()
			&& body
				.iter()
				.any(|l| marker_line_content(l, ADD_LINE).is_some())
			&& body
				.iter()
				.all(|l| l.trim().is_empty() || marker_line_content(l, ADD_LINE).is_some());
		if add_only {
			let ins: Vec<_> = body
				.iter()
				.map(|l| {
					if l.trim().is_empty() {
						ADD_LINE.to_owned()
					} else {
						l.clone()
					}
				})
				.collect();
			let num = ops.len() + 1;
			let mut op =
				create_operation_text(&format!("{source}\n{}", ins.join("\n")), "", all, num, false)?;
			push_note(
				&mut op.recovery_note,
				format!(
					"Note: operation {num}'s REWRITE contained only {ADD_LINE} add lines; they were \
					 inserted after the kept MATCH. Use *** Insert After with only the new lines to \
					 insert after *** Find; *** Replace replaces the match."
				),
			);
			ops.push(op);
			return Ok(());
		}
	}
	ops.push(create_operation_text(&source, &rewrite, all, ops.len() + 1, true)?);
	Ok(())
}

fn finish_pattern(
	lines: &[String],
	end_index: usize,
	content: &str,
	path: &str,
	pattern_lines: &[String],
	all: bool,
	streaming: bool,
	ops: &mut Vec<Operation>,
	pending: &mut Vec<(usize, String)>,
) -> Result<(), EditError> {
	let source = normalize_block(pattern_lines, Side::Find);
	let num = ops.len() + 1;
	if has_inline_selection(&source) || has_marker_lines(&source) || has_bare_desired(&source) {
		ops.push(create_operation_text(&source, "", all, num, false)?);
		return Ok(());
	}
	if streaming {
		return Ok(());
	}
	if let Some((pat, rw)) = recover_missing_separator(pattern_lines, content) {
		ops.push(create_operation_text(&pat, &rw, all, num, true)?);
		return Ok(());
	}
	let haystack = Haystack::new(content, false);
	let mut diff_fallback = None;
	for cand in diff_shaped_candidates(&source) {
		let Ok(op) = create_operation_text(&cand, "", all, num, false) else {
			continue;
		};
		let op = op.with_note(Some(format!(
			"Note: operation {num} was written as a unified diff and was applied as inline changes; \
			 state edits as *** Find / *** Replace pairs instead."
		)));
		if parse_pattern(&op.pattern_text, num)
			.and_then(|p| locate(&haystack, &p, &op, num, "", &[]))
			.is_ok()
		{
			ops.push(op);
			return Ok(());
		}
		diff_fallback.get_or_insert(op);
	}
	if let Some(op) = diff_fallback {
		ops.push(op);
		return Ok(());
	}
	let norm_pat = normalize_text(&source).text;
	let in_file = !norm_pat.is_empty() && haystack.normalized().text.contains(&norm_pat);
	if !source.contains(GAP) {
		let mut desired = create_operation_text(&source, &source, all, num, true)?;
		desired.desired_state = true;
		let desired_note = format!(
			"Note: operation {num} stated desired text without markers; the closest matching block \
			 was replaced with it. State the current text in *** Find and the new text in *** \
			 Replace."
		);
		if let Ok(pattern) = parse_pattern(&desired.pattern_text, num) {
			match locate(&haystack, &pattern, &desired, num, "", &[]) {
				Ok(located) => {
					if let Some(matched) = located.first() {
						let u16s = |s: &str| normalize_text(s).text.encode_utf16().collect::<Vec<_>>();
						let m_units = u16s(&content[matched.match_start..matched.match_end]);
						if m_units.len() >= 8 {
							let (before, after) = (
								u16s(&content[..matched.match_start]),
								u16s(&content[matched.match_end..]),
							);
							if (8..=m_units.len()).rev().any(|ov| {
								before.ends_with(&m_units[..ov])
									|| after.starts_with(&m_units[m_units.len() - ov..])
							}) {
								ops.push(desired.with_note(Some(desired_note)));
								return Ok(());
							}
						}
					}
				},
				Err(ambiguity) if ambiguity.to_string().contains(" is ambiguous: ") => {
					let mut every = desired.clone();
					every.all = true;
					if let Ok(mut matches) = locate(&haystack, &pattern, &every, num, "", &[])
						&& matches.len() == 2
					{
						matches.sort_by_key(|c| c.match_start);
						let (first, second) = (&matches[0], &matches[1]);
						if first.match_end > second.match_start {
							return Err(ambiguity);
						}
						if content[first.match_end..second.match_start]
							.trim()
							.is_empty()
						{
							let s = content[..first.match_start]
								.rfind('\n')
								.map_or(0, |a| a + 1);
							let collapse = create_operation_text(
								&content[s..second.match_end],
								&content[s..first.match_end],
								false,
								num,
								true,
							)?
							.with_note(Some(format!(
								"Note: operation {num} stated desired text that currently appears twice \
								 back-to-back; the duplicate copy was collapsed."
							)));
							ops.push(collapse);
							return Ok(());
						}
					}
				},
				Err(_) => {},
			}
		}
		if !in_file && let Some(closest) = closest_desired_block(content, &source) {
			ops.push(
				Operation::new(
					closest,
					&source,
					OperationRewrite::Explicit { text: source.clone() },
					false,
					false,
				)
				.with_note(Some(desired_note)),
			);
			return Ok(());
		}
	}
	let echo = if in_file {
		"\nIts lines already exist in the file unchanged — if this operation only restated context, \
		 delete it; anchors belong inside the operation that edits them."
	} else {
		""
	};
	let mut corrected = lines[..end_index].to_vec();
	corrected.extend([REWRITE_HEADER.to_owned(), "{new text}".to_owned()]);
	corrected.extend_from_slice(&lines[end_index..]);
	let needs_sep = format!(
		"Operation {num} has *** Find but no *** Replace.{echo}\nCopy-ready corrected payload (fill \
		 in the new text):\n{}",
		ir_to_payload(&corrected.iter().map(String::as_str).collect::<Vec<_>>(), path)
	);
	if !source.contains('\n') || utf16_len(&norm_pat) < 24 {
		return Err(EditError::parse(needs_sep));
	}
	let mut op = create_operation_text(&source, "", all, num, true)?;
	op.assumed_deletion = true;
	pending.push((ops.len(), needs_sep));
	ops.push(op);
	Ok(())
}

#[derive(Default)]
struct Rows {
	lines:       Vec<String>,
	opens:       usize,
	closes:      usize,
	has_content: bool,
}

impl Rows {
	fn push(&mut self, line: &str) {
		self.opens += line.matches(SELECT_OPEN).count();
		self.closes += line.matches(SELECT_CLOSE).count();
		self.has_content |= !line.trim().is_empty();
		self.lines.push(line.to_owned());
	}

	fn clear(&mut self) {
		self.lines.clear();
		(self.opens, self.closes, self.has_content) = (0, 0, false);
	}

	const fn balanced(&self) -> bool {
		self.opens == self.closes
	}
}

pub fn parse_operations(
	input: &str,
	content: &str,
	path: &str,
) -> Result<Vec<Operation>, EditError> {
	let mut parsed = parse_section(input, content, path, false)?;
	if parsed.rejected.is_empty() {
		Ok(parsed.operations)
	} else {
		Err(parsed.rejected.swap_remove(0).1)
	}
}

/// One section parsed leniently; rejected operations keep placeholder slots so
/// operation numbers (and `*** Cut`/`»N` references) stay as authored.
pub(super) struct ParsedSection {
	pub operations: Vec<Operation>,
	pub rejected:   Vec<(usize, EditError)>,
	pub notes:      Vec<String>,
}

#[derive(Default)]
struct Collected {
	operations: Vec<Operation>,
	rejected:   Vec<(usize, EditError)>,
	poisoned:   Option<EditError>,
}

impl Collected {
	fn placeholder() -> Operation {
		Operation::new("", "", OperationRewrite::Explicit { text: String::new() }, false, false)
	}

	fn reject(&mut self, error: EditError) {
		self.operations.push(Self::placeholder());
		self.rejected.push((self.operations.len(), error));
	}

	fn revoke(&mut self, number: usize, error: EditError) {
		self.operations[number - 1] = Self::placeholder();
		self.rejected.push((number, error));
	}

	fn settle(&mut self, finish: impl FnOnce(&mut Vec<Operation>) -> Result<(), EditError>) {
		if let Some(err) = self.poisoned.take() {
			return self.reject(err);
		}
		let before = self.operations.len();
		if let Err(err) = finish(&mut self.operations) {
			self.operations.truncate(before);
			self.reject(err);
		}
	}
}

pub(super) fn parse_section(
	input: &str,
	content: &str,
	path: &str,
	streaming: bool,
) -> Result<ParsedSection, EditError> {
	let mut collected = Collected::default();
	let outcome = collect_section(input, content, path, streaming, &mut collected);
	let Collected { operations, mut rejected, .. } = collected;
	let notes = match outcome {
		Ok(notes) if rejected.len() < operations.len() => notes,
		Ok(_) if operations.is_empty() => {
			return Err(EditError::parse(
				"Empty patch. Provide *** Find followed by *** Replace, *** Insert Before, or *** \
				 Insert After.",
			));
		},
		Ok(_) => return Err(rejected.swap_remove(0).1),
		Err(err) if rejected.is_empty() => return Err(err),
		Err(_) => return Err(rejected.swap_remove(0).1),
	};
	Ok(ParsedSection { operations, rejected, notes })
}

fn collect_section(
	input: &str,
	content: &str,
	path: &str,
	streaming: bool,
	collected: &mut Collected,
) -> Result<Vec<String>, EditError> {
	let mut lines: Vec<String> = normalize_section(input, streaming)?
		.split('\n')
		.map(str::to_owned)
		.collect();
	let headers = lines.iter().any(|l| l == HEADERS_LINE);
	if headers {
		lines.retain(|l| l != HEADERS_LINE);
	}
	let head = &lines[..lines
		.iter()
		.position(|l| parse_opener(l).is_some())
		.unwrap_or(lines.len())];
	if !head.is_empty()
		&& (head.iter().any(|l| {
			l.trim() == REWRITE_HEADER || l.contains(SELECT_OPEN) || l.contains(SELECT_CLOSE)
		}) || has_marker_lines(&head.join("\n")))
	{
		lines.insert(0, OPENER.to_owned());
	}
	if !headers
		&& !lines.iter().any(|l| {
			l.starts_with(BLOCK_HEADER)
				|| l.starts_with(EMBEDDED_HEADER)
				|| strip_insert_header(l).is_some()
		}) {
		lines = recover_alternating_separators(&lines, content).unwrap_or(lines);
		lines = recover_bracket_pairs(&lines, content).unwrap_or(lines);
	}
	#[derive(Clone, Copy, PartialEq, Eq)]
	enum State {
		Outside,
		Pattern,
		Rewrite,
	}
	let (mut state, mut all) = (State::Outside, false);
	let (mut pattern, mut rewrite) = (Rows::default(), Rows::default());
	let (mut ref_sep, mut pending, mut cut, mut block, mut blanks, mut stray) = (
		None::<String>,
		Vec::new(),
		None::<(usize, bool)>,
		None::<Cow<'_, str>>,
		None::<(usize, usize)>,
		None::<(usize, String, usize)>,
	);
	let settle_rw = |collected: &mut Collected,
	                 lines: &[String],
	                 idx,
	                 pat: &[String],
	                 rw: &[String],
	                 rsep: Option<&str>,
	                 all,
	                 blanks| {
		collected.settle(|ops| {
			finish_operation(lines, idx, path, pat, rw, rsep, all, ops)?;
			keep_trailing_blanks(ops, blanks, content);
			Ok(())
		});
	};
	for index in 0..lines.len() {
		let line = &lines[index];
		let selector = block.take();
		block = line
			.strip_prefix(BLOCK_HEADER)
			.map(block_selector)
			.transpose()?;
		if let Some(counts) = line.strip_prefix(TRAILING_BLANKS) {
			if state == State::Rewrite {
				blanks = counts
					.split_once(' ')
					.and_then(|(f, r)| Some((f.parse().ok()?, r.parse().ok()?)));
			}
			continue;
		}
		let parsed_opener = parse_opener(line);
		let trimmed = line.trim();
		let has_ref = register_reference(trimmed).is_some();
		let literal_action = strip_insert_header(line)
			.map(|(at, body)| (Action::Insert(at), body))
			.or_else(|| {
				line
					.strip_prefix(BLOCK_REPLACE_HEADER)
					.map(|body| (Action::Replace, body))
			})
			.or_else(|| bodyless_action(line).map(|a| (a, "")));
		if let Some((action, encoded)) = literal_action {
			let header = action.header();
			if state == State::Rewrite {
				settle_rw(
					collected,
					&lines,
					index,
					&pattern.lines,
					&rewrite.lines,
					ref_sep.as_deref(),
					all,
					blanks.take(),
				);
			}
			// Every new cut supersedes the previous one, even if rejected.
			if matches!(action, Action::Cut)
				&& let Some((unpasted, structural)) = cut.take()
			{
				collected.revoke(unpasted, unpasted_cut(unpasted, structural));
			}
			if state != State::Pattern || selector.is_none() && !pattern.has_content {
				let num = collected.operations.len() + 1;
				collected.poisoned = None;
				collected.reject(EditError::parse(format!(
					"Operation {num} needs a non-empty *** Find before {header}."
				)));
				state = State::Outside;
				continue;
			}
			if selector
				.as_deref()
				.is_some_and(|rows| rows.contains('\n') && opener_rows(content, rows).is_empty())
			{
				collected.reject(block_body_error(BlockAction::selected_by(action)));
				state = State::Outside;
				continue;
			}
			let num = collected.operations.len() + 1;
			let rw = match action {
				Action::Replace | Action::Insert(_) => {
					let text = unquote_json(encoded, &format!("{header} body"))?;
					if let Action::Insert(at) = action {
						Some(OperationRewrite::Insert { text, at })
					} else if selector.is_some() {
						Some(OperationRewrite::Explicit { text })
					} else {
						return Err(EditError::parse("Unexpected literal block replacement."));
					}
				},
				Action::Cut | Action::Paste(_) if all => {
					collected.reject(EditError::parse(format!(
						"Operation {num}: {header} moves one block; drop all."
					)));
					None
				},
				Action::Cut => Some(OperationRewrite::Cut),
				Action::Paste(at) => cut
					.take()
					.map(|(c, _)| OperationRewrite::Paste { cut: c, at })
					.or_else(|| {
						let msg = if selector.is_some() {
							format!(
								"Operation {num} has {} but nothing is cut. Use *** Cut Block: \
								 <opening-line prefix> first; each cut pastes once.",
								BlockAction::Paste(at).header()
							)
						} else {
							format!(
								"Operation {num} has {header} but nothing is cut. Quote the block to move \
								 in a *** Find followed by *** Cut first; each *** Cut pastes once."
							)
						};
						collected.reject(EditError::parse(msg));
						None
					}),
			};
			state = State::Outside;
			let Some(rw) = rw else { continue };
			if selector.as_deref().is_some_and(|o| o.trim().is_empty()) {
				collected.reject(EditError::parse(BLOCK_SELECTOR_ERROR));
				continue;
			}
			let is_block = selector.is_some();
			let source =
				selector.map_or_else(|| normalize_block(&pattern.lines, Side::Find), Cow::into_owned);
			collected.settle(|ops| {
				ops.push(literal_operation(source, rw, all, is_block, num)?);
				Ok(())
			});
			if matches!(action, Action::Cut)
				&& collected
					.operations
					.last()
					.is_some_and(|op| matches!(op.rewrite, OperationRewrite::Cut))
			{
				cut = Some((num, is_block));
			}
			continue;
		}
		if selector.is_some() {
			return Err(EditError::parse("Invalid internal block instruction."));
		}
		if let Some(encoded) = line.strip_prefix(EMBEDDED_HEADER) {
			if state != State::Pattern || pattern.has_content {
				return Err(EditError::parse("Unexpected embedded edit."));
			}
			let source = unquote_json(encoded, "embedded edit")?;
			collected.settle(|ops| {
				ops.push(create_operation_text(&source, "", all, ops.len() + 1, false)?);
				Ok(())
			});
			state = State::Outside;
			continue;
		}
		if control_ordinal(trimmed, OPENER).is_some() {
			return Err(EditError::parse(format!(
				"{trimmed} is not a valid opener. Use a *** Find that matches once — add context only \
				 the intended match has — or *** Edit File: path all to change every match."
			)));
		}
		if trimmed == format!("{OPENER}{REWRITE_HEADER}") {
			if state == State::Pattern && pattern.has_content {
				state = State::Rewrite;
			}
			continue;
		}
		if parsed_opener.is_none()
			&& (trimmed.starts_with(OPENER)
				|| (trimmed.starts_with(REWRITE_HEADER) && trimmed != REWRITE_HEADER && !has_ref))
		{
			return Err(EditError::parse(format!(
				"Invalid control line {}; use only {OPENER}, {OPENER}*, {REWRITE_HEADER}, or \
				 {REWRITE_HEADER}N in REWRITE.",
				json_str(trimmed)
			)));
		}
		match state {
			State::Outside => {
				if let Some(opener) = parsed_opener {
					all = opener == OpenerKind::All;
					pattern.clear();
					rewrite.clear();
					ref_sep = None;
					state = State::Pattern;
				} else if !trimmed.is_empty() {
					match &mut stray {
						Some((_, _, count)) => *count += 1,
						None => stray = Some((index + 1, trimmed.to_owned(), 1)),
					}
				}
			},
			State::Pattern => {
				let balanced = pattern.balanced();
				if trimmed == REWRITE_HEADER
					|| (matches!(trimmed, "***" | SELECT_CLOSE) && balanced && pattern.has_content)
				{
					state = State::Rewrite;
				} else if has_ref && balanced {
					if !pattern.has_content {
						collected.poisoned.get_or_insert_with(|| {
							EditError::parse(format!("{trimmed} is valid only in REWRITE, never MATCH."))
						});
					}
					(state, ref_sep) = (State::Rewrite, Some(trimmed.to_owned()));
				} else if let Some(opener) = parsed_opener {
					if pattern.has_content {
						collected.settle(|ops| {
							finish_pattern(
								&lines,
								index,
								content,
								path,
								&pattern.lines,
								all,
								false,
								ops,
								&mut pending,
							)
						});
					}
					all = opener == OpenerKind::All;
					pattern.clear();
					rewrite.clear();
					ref_sep = None;
				} else {
					pattern.push(line);
				}
			},
			State::Rewrite => {
				if let Some(opener) = parsed_opener {
					settle_rw(
						collected,
						&lines,
						index,
						&pattern.lines,
						&rewrite.lines,
						ref_sep.as_deref(),
						all,
						blanks.take(),
					);
					all = opener == OpenerKind::All;
					pattern.clear();
					rewrite.clear();
					ref_sep = None;
					state = State::Pattern;
				} else if trimmed == REWRITE_HEADER {
					if lines[index + 1..]
						.iter()
						.find(|e| !e.trim().is_empty())
						.is_some_and(|n| parse_opener(n).is_none())
					{
						let num = collected.operations.len() + 1;
						collected.poisoned.get_or_insert_with(|| {
							EditError::parse(format!(
								"Operation {num} has a second {REWRITE_HEADER} line."
							))
						});
					}
				} else if trimmed != "***" && !(trimmed == SELECT_CLOSE && rewrite.balanced()) {
					rewrite.push(line);
				}
			},
		}
	}
	match state {
		State::Rewrite => settle_rw(
			collected,
			&lines,
			lines.len(),
			&pattern.lines,
			&rewrite.lines,
			ref_sep.as_deref(),
			all,
			blanks,
		),
		State::Pattern => collected.settle(|ops| {
			finish_pattern(
				&lines,
				lines.len(),
				content,
				path,
				&pattern.lines,
				all,
				streaming,
				ops,
				&mut pending,
			)
		}),
		State::Outside => {},
	}
	if block.is_some() {
		return Err(EditError::parse("Invalid internal block instruction."));
	}
	if let Some((unpasted, structural)) = cut
		&& !streaming
	{
		collected.revoke(unpasted, unpasted_cut(unpasted, structural));
	}
	fn rewrite_texts(op: &Operation, with_insert: bool) -> Vec<&str> {
		match &op.rewrite {
			OperationRewrite::Explicit { text } => vec![text],
			OperationRewrite::Insert { text, .. } if with_insert => vec![text],
			OperationRewrite::Inline { replacements } => {
				replacements.iter().map(String::as_str).collect()
			},
			_ => Vec::new(),
		}
	}
	let mut forward = Vec::new();
	for (i, op) in collected.operations.iter().enumerate() {
		if op.block {
			continue;
		}
		if let Some(r) = rewrite_texts(op, false).iter().find_map(|rw| {
			rw.split('\n').find_map(|l| {
				register_reference(l.trim())
					.filter(|r| r.parse::<usize>().is_ok_and(|n| n > i))
					.map(str::to_owned)
			})
		}) {
			forward.push((
				i + 1,
				EditError::parse(format!(
					"{REWRITE_HEADER}{r} must reference an earlier operation, not self/forward."
				)),
			));
		}
	}
	for (num, err) in forward {
		collected.revoke(num, err);
	}
	let mut unjustified = Vec::new();
	for (idx, msg) in pending {
		let ops = &collected.operations;
		let norm_pat = normalize_text(&ops[idx].pattern_text).text;
		let ref_tag = format!("{REWRITE_HEADER}{}", idx + 1);
		let justified = ops.iter().enumerate().any(|(oi, other)| {
			oi != idx
				&& rewrite_texts(other, true).iter().any(|rw| {
					normalize_text(rw).text.contains(&norm_pat)
						|| rw.split('\n').any(|l| l.trim() == ref_tag)
				})
		});
		if !justified {
			unjustified.push((idx + 1, EditError::parse(msg)));
		}
	}
	for (num, err) in unjustified {
		collected.revoke(num, err);
	}
	Ok(stray.map_or_default(|(line, text, count)| {
		let mut snippet: String = text.chars().take(60).collect();
		if snippet.len() < text.len() {
			snippet.push('…');
		}
		let more = if count > 1 {
			format!(" and {} more line(s)", count - 1)
		} else {
			String::new()
		};
		vec![format!(
			"Note: ignored text outside any operation (input line {line}: {}{more}). Start every \
			 edit with *** Find.",
			json_str(&snippet)
		)]
	}))
}

fn render_inline_pattern(pattern_text: &str, repls: &[String]) -> String {
	let (mut out, mut ri, mut i) = (String::new(), 0, 0);
	while let Some(rel) = pattern_text[i..].find(SELECT_OPEN) {
		let open = i + rel;
		out.push_str(&pattern_text[i..open]);
		let sel_s = open + SELECT_OPEN.len();
		let close = pattern_text[sel_s..]
			.find(SELECT_CLOSE)
			.map_or(pattern_text.len(), |a| sel_s + a);
		out.push_str(&pattern_text[open..close]);
		out.push_str(SELECT_DIVIDER);
		out.push_str(&decode_literal_markers(repls.get(ri).map_or("", String::as_str)));
		out.push_str(SELECT_CLOSE);
		ri += 1;
		i = (close + SELECT_CLOSE.len()).min(pattern_text.len());
	}
	out.push_str(&pattern_text[i..]);
	out
}

fn unpasted_cut(num: usize, structural: bool) -> EditError {
	EditError::parse(if structural {
		format!(
			"Operation {num} has *** Cut Block but no paste follows it. Add *** Paste Before Block: \
			 <opening-line prefix> or *** Paste After Block: <opening-line prefix>. To delete the \
			 block instead, use *** Delete Block: <opening-line prefix>."
		)
	} else {
		format!(
			"Operation {num} has *** Cut but no *** Paste Before or *** Paste After follows it. To \
			 delete the block instead, use an empty *** Replace."
		)
	})
}

pub(crate) fn find_opener(path: &str, all: bool) -> String {
	format!("*** Edit File: {}\n*** Find{}", header_path(path), if all { " all" } else { "" })
}

fn header_path(path: &str) -> Cow<'_, str> {
	if path.trim() != path
		|| path.starts_with('"')
		|| path.contains(['\n', '\r'])
		|| path.eq_ignore_ascii_case("all")
		|| path
			.rsplit_once(char::is_whitespace)
			.is_some_and(|(_, f)| f.eq_ignore_ascii_case("all"))
	{
		Cow::Owned(json_str(path))
	} else {
		Cow::Borrowed(path)
	}
}

fn render_block(out: &mut String, path: &str, selector: &str, action: BlockAction, text: &str) {
	writeln!(out, "*** Edit File: {}\n{}: {selector}", header_path(path), action.header())
		.expect("write");
	if !text.is_empty() {
		out.push_str(text);
		out.push('\n');
	}
}

pub fn ir_to_payload(lines: &[&str], path: &str) -> String {
	let (mut out, mut in_find, mut rows) = (String::new(), false, lines.iter().copied());
	while let Some(line) = rows.next() {
		if line == HEADERS_LINE {
			continue;
		}
		if let Some(sel) = line.strip_prefix(BLOCK_HEADER) {
			let Ok(sel) = block_selector(sel) else {
				continue;
			};
			let instr = rows.next().unwrap_or_default();
			if let Some((at, text)) =
				strip_insert_header(instr).and_then(|(at, e)| Some((at, dec_str(e)?)))
			{
				render_block(
					&mut out,
					path,
					&sel,
					BlockAction::Insert(at),
					text.strip_suffix('\n').unwrap_or(&text),
				);
			} else if let Some(text) = instr.strip_prefix(BLOCK_REPLACE_HEADER).and_then(dec_str) {
				let action = if text.is_empty() {
					BlockAction::Delete
				} else {
					BlockAction::Replace
				};
				render_block(&mut out, path, &sel, action, &text);
			} else {
				let action = match bodyless_action(instr) {
					Some(Action::Cut) => BlockAction::Cut,
					Some(Action::Paste(at)) => BlockAction::Paste(at),
					_ => continue,
				};
				render_block(&mut out, path, &sel, action, "");
			}
			in_find = false;
		} else if let Some(opener) = parse_opener(line) {
			writeln!(out, "{}", find_opener(path, opener == OpenerKind::All)).expect("write");
			in_find = true;
		} else if let Some(pat) = line
			.strip_prefix(EMBEDDED_HEADER)
			.and_then(dec_str)
			.filter(|_| in_find)
		{
			writeln!(out, "{pat}").expect("write");
			in_find = false;
		} else if let Some(action) = bodyless_action(line).filter(|_| in_find) {
			writeln!(out, "{}", action.header()).expect("write");
			in_find = false;
		} else if let Some((at, text)) = strip_insert_header(line)
			.and_then(|(at, e)| Some((at, dec_str(e)?)))
			.filter(|_| in_find)
		{
			writeln!(out, "{}\n{text}", at.header()).expect("write");
			in_find = false;
		} else if line.trim() == REWRITE_HEADER && in_find {
			out.push_str("*** Replace\n");
			in_find = false;
		} else {
			writeln!(out, "{line}").expect("write");
		}
	}
	out
}

pub fn operation_payload(
	op: &Operation,
	path: &str,
	all: bool,
	pattern_text: Option<&str>,
) -> String {
	let pat = if op.block {
		Cow::Borrowed(op.source_pattern_text.as_str())
	} else {
		let p = pattern_text.unwrap_or(&op.pattern_text);
		match &op.rewrite {
			OperationRewrite::Inline { replacements } if p != op.pattern_text => {
				Cow::Owned(render_inline_pattern(p, replacements))
			},
			OperationRewrite::Inline { .. } => Cow::Borrowed(op.source_pattern_text.as_str()),
			_ => Cow::Borrowed(p),
		}
	};
	if op.block {
		let (action, text) = match &op.rewrite {
			OperationRewrite::Cut => (BlockAction::Cut, ""),
			OperationRewrite::Paste { at, .. } => (BlockAction::Paste(*at), ""),
			OperationRewrite::Explicit { text } if text.is_empty() => (BlockAction::Delete, ""),
			OperationRewrite::Explicit { text } => (BlockAction::Replace, text.as_str()),
			OperationRewrite::Insert { text, at } => {
				(BlockAction::Insert(*at), text.strip_suffix('\n').unwrap_or(text))
			},
			OperationRewrite::Inline { .. } => unreachable!("unsupported structural action"),
		};
		let mut out = String::new();
		render_block(&mut out, path, &pat, action, text);
		return out;
	}
	let open = find_opener(path, all);
	match &op.rewrite {
		OperationRewrite::Inline { .. } => format!("{open}\n{pat}\n"),
		OperationRewrite::Insert { text, at } => format!("{open}\n{pat}\n{}\n{text}", at.header()),
		OperationRewrite::Explicit { text } => format!("{open}\n{pat}\n*** Replace\n{text}"),
		OperationRewrite::Cut => format!("{open}\n{pat}\n*** Cut\n"),
		OperationRewrite::Paste { at, .. } => format!("{open}\n{pat}\n{}\n", at.paste_header()),
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn marker_lines_keep_indentation() {
		assert_eq!(marker_line_content("  ＋value", ADD_LINE).as_deref(), Some("  value"));
		assert!(has_marker_lines("anchor\n  －old"));
	}

	#[test]
	fn operation_payload_restores_inline_desired_text() {
		let operation =
			parse_operations("«\nconst \u{27ea}old\u{2502}new\u{27eb};", "const old;\n", "a.ts")
				.unwrap()
				.remove(0);
		let payload = operation_payload(&operation, "a.ts", true, None);
		let round_trip = parse_operations(&payload, "const old;\n", "a.ts").unwrap();
		assert_eq!(round_trip[0].rewrite, operation.rewrite);
		assert!(round_trip[0].all);
	}
}
