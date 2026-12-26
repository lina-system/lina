//! Sloppy matching and application: pattern parsing, candidate location,
//! rewrite planning, overlap reconciliation, echo recovery, and apply.

use std::{
	borrow::Cow,
	cell::OnceCell,
	collections::{BTreeMap, HashMap, HashSet},
	iter,
	path::Path,
};

use lina_agent_runtime_ast::{SupportLang, block::standalone_block_at};

use super::{
	parse::{
		ParsedSection, decode_literal_markers, find_opener, has_marker_lines, missing_unmarked_lines,
		operation_payload, parse_section,
	},
	types::{
		BlockGap, Candidate, CandidateResult, EdgeGaps, LiteralFallback, MAX_CANDIDATES,
		MAX_COMBINATIONS, NormalizedText, Occurrence, Operation, OperationRewrite,
		PARSE_FAILURE_NOTICE, ParsedPattern, PatternToken, Placement, PlannedEdit, SelectionPair,
		indent_width, is_hws, json_str, line_end, line_start,
		markers::{GAP, SELECT_CLOSE, SELECT_DIVIDER, SELECT_OPEN},
		strip_select_markers,
	},
};
use crate::{
	engine::Location,
	error::{EditError, Rejection},
	fuzzy::{PatternDistance, levenshtein_within},
	store::{EditStore, payload_hash},
	text::normalize_unicode,
};

/// What an apply is for: controls store writes and failure-explanation depth.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApplyPass {
	Stage,
	Preview,
	Streaming,
}

impl ApplyPass {
	pub const fn streaming(self) -> bool {
		matches!(self, Self::Streaming)
	}
}

pub struct ApplyContext<'a> {
	pub path:      &'a str,
	pub notes:     &'a mut Vec<String>,
	pub store:     &'a EditStore,
	pub canonical: &'a Location,
	pub pass:      ApplyPass,
}

/// Target text normalized at most once across all operations and recoveries.
pub(crate) struct Haystack<'a> {
	pub content: &'a str,
	normalized:  OnceCell<NormalizedText>,
	pub quick:   bool,
}

impl<'a> Haystack<'a> {
	pub(crate) const fn new(content: &'a str, quick: bool) -> Self {
		Self { content, normalized: OnceCell::new(), quick }
	}

	pub(crate) fn normalized(&self) -> &NormalizedText {
		self.normalized.get_or_init(|| normalize_text(self.content))
	}
}

/// Normalize matching text while retaining source byte boundaries.
pub fn normalize_text(source: &str) -> NormalizedText {
	let cap = source.len();
	let (mut text, mut starts, mut ends) =
		(String::with_capacity(cap), Vec::with_capacity(cap), Vec::with_capacity(cap));
	let mut buf = [0u8; 4];
	for (start, ch) in source.char_indices() {
		if ch.is_ascii_whitespace() {
			continue;
		}
		let end = start + ch.len_utf8();
		if ch.is_ascii() {
			text.push(ch);
			starts.push(start);
			ends.push(end);
		} else {
			let norm = normalize_unicode(ch.encode_utf8(&mut buf));
			text.push_str(&norm);
			starts.extend(iter::repeat_n(start, norm.len()));
			ends.extend(iter::repeat_n(end, norm.len()));
		}
	}
	NormalizedText { text, starts, ends }
}

fn is_ident_char(ch: char) -> bool {
	ch.is_alphanumeric() || matches!(ch, '_' | '$')
}

fn visible_identifier(text: &str) -> bool {
	text.chars().any(is_ident_char)
}

fn block_gap(pattern: &str, start: usize, end: usize) -> Option<BlockGap> {
	let opener = pattern[..start]
		.lines()
		.rev()
		.find(|l| !l.trim().is_empty())?;
	let closer = pattern[end..].lines().find(|l| !l.trim().is_empty())?;
	Some(BlockGap { opener_indent: indent_width(opener), closer_indent: indent_width(closer) })
}

fn capture_indices(tokens: &[PatternToken]) -> Vec<usize> {
	tokens
		.iter()
		.filter_map(|t| match t {
			PatternToken::Gap { capture_index, .. } => Some(*capture_index),
			PatternToken::Literal { .. } => None,
		})
		.collect()
}

fn literal_pattern(text: &str, number: usize) -> Result<ParsedPattern, EditError> {
	let normalized = normalize_text(text).text;
	if normalized.is_empty() {
		return Err(EditError::matched(format!("Operation {number} has no visible current text.")));
	}
	Ok(ParsedPattern {
		tokens:                   vec![PatternToken::Literal { text: text.to_owned(), normalized }],
		edge_gaps:                EdgeGaps::default(),
		selection_start:          0,
		selection_end:            1,
		insertion:                false,
		line_insertion:           false,
		selected_capture_indices: Vec::new(),
		selection_ranges:         Vec::new(),
		selection_pairs:          Vec::new(),
		literal_fallback:         None,
	})
}

pub(crate) fn parse_pattern(pattern: &str, op_num: usize) -> Result<ParsedPattern, EditError> {
	if pattern.trim().is_empty() {
		return Err(EditError::matched(format!("Operation {op_num} has an empty pattern.")));
	}
	let (opens, closes) =
		(pattern.matches(SELECT_OPEN).count(), pattern.matches(SELECT_CLOSE).count());
	if opens > closes {
		return Err(EditError::matched(format!(
			"Operation {op_num} has an unclosed selection marker {SELECT_OPEN}; add closing \
			 {SELECT_CLOSE}."
		)));
	}
	if closes > opens {
		return Err(EditError::matched(format!(
			"Operation {op_num} has an unmatched closing selection marker {SELECT_CLOSE}; add \
			 opening {SELECT_OPEN}."
		)));
	}
	if !pattern.contains(GAP) && !pattern.contains(SELECT_OPEN) {
		return literal_pattern(pattern, op_num);
	}
	let (mut tokens, mut literal, mut captures) = (Vec::new(), String::new(), 0);
	let (mut bounds, mut line_starts, mut raw_offsets) = (Vec::new(), Vec::new(), Vec::new());
	let flush = |tokens: &mut Vec<PatternToken>, literal: &mut String| {
		if !literal.is_empty() {
			let normalized = normalize_text(literal).text;
			if normalized.is_empty() {
				literal.clear();
			} else {
				tokens.push(PatternToken::Literal { text: std::mem::take(literal), normalized });
			}
		}
	};
	let mut i = 0;
	while i < pattern.len() {
		let rest = &pattern[i..];
		if rest.starts_with(GAP) {
			flush(&mut tokens, &mut literal);
			if matches!(tokens.last(), Some(PatternToken::Gap { .. })) {
				return Err(EditError::matched(format!(
					"Operation {op_num} has adjacent {GAP}; use one ellipsis."
				)));
			}
			let (ls, le) = (line_start(pattern, i), line_end(pattern, i + GAP.len()));
			let bt = strip_select_markers(&pattern[ls..i]).trim().is_empty();
			let at = strip_select_markers(&pattern[i + GAP.len()..le])
				.trim()
				.is_empty();
			tokens.push(PatternToken::Gap {
				capture_index: captures,
				line_bounded:  !bt && !at,
				block:         (bt && at).then(|| block_gap(pattern, ls, le)).flatten(),
			});
			captures += 1;
			i += GAP.len();
		} else if rest.starts_with(SELECT_OPEN) || rest.starts_with(SELECT_CLOSE) {
			let opening = rest.starts_with(SELECT_OPEN);
			flush(&mut tokens, &mut literal);
			bounds.push(tokens.len());
			raw_offsets.push(i);
			line_starts.push(opening && pattern[line_start(pattern, i)..i].trim().is_empty());
			i += if opening {
				SELECT_OPEN.len()
			} else {
				SELECT_CLOSE.len()
			};
		} else {
			let ch = rest.chars().next().expect("non-empty suffix");
			literal.push(ch);
			i += ch.len_utf8();
		}
	}
	flush(&mut tokens, &mut literal);

	let (mut lead, mut trail) = (0, 0);
	while matches!(tokens.first(), Some(PatternToken::Gap { .. })) {
		tokens.remove(0);
		lead += 1;
	}
	while matches!(tokens.last(), Some(PatternToken::Gap { .. })) {
		tokens.pop();
		trail += 1;
	}
	let edge_gaps = EdgeGaps { leading: lead > 0, trailing: trail > 0 };
	// Edge gaps span no matched text; drop the joining newline and renumber
	// captures.
	if edge_gaps.leading
		&& let Some(PatternToken::Literal { text, .. }) = tokens.first_mut()
		&& let Some(rest) = text.strip_prefix('\n')
	{
		*text = rest.strip_prefix('\r').unwrap_or(rest).to_owned();
	}
	if edge_gaps.trailing
		&& let Some(PatternToken::Literal { text, .. }) = tokens.last_mut()
		&& let Some(rest) = text.strip_suffix('\n')
	{
		*text = rest.strip_suffix('\r').unwrap_or(rest).to_owned();
	}
	for token in &mut tokens {
		if let PatternToken::Gap { capture_index, .. } = token {
			*capture_index -= lead;
		}
	}
	for b in &mut bounds {
		*b = b.saturating_sub(lead).min(tokens.len());
	}
	let has_lit = tokens
		.iter()
		.any(|t| matches!(t, PatternToken::Literal { .. }));
	if !has_lit {
		return Err(EditError::matched(format!("Operation {op_num} needs visible current text.")));
	}
	let distinctive = tokens.iter().any(|t| match t {
		PatternToken::Literal { normalized, .. } => visible_identifier(normalized),
		PatternToken::Gap { .. } => false,
	});
	if !distinctive {
		return Err(EditError::matched(format!(
			"Operation {op_num} pattern is too generic; include a distinctive name or statement."
		)));
	}
	let empty_double = bounds.len() == 2 && bounds[0] == bounds[1];
	let insertion = bounds.len() == 1 || empty_double;
	let explicit_single = bounds.len() == 2 && !empty_double;
	let (selection_start, selection_end) = if insertion {
		(bounds[0], bounds[0])
	} else if explicit_single {
		(bounds[0], bounds[1])
	} else {
		(0, tokens.len())
	};
	let mut selection_pairs = Vec::new();
	if !bounds.is_empty() && bounds.len().is_multiple_of(2) {
		for pair in 0..bounds.len() / 2 {
			let (start, end) = (bounds[pair * 2], bounds[pair * 2 + 1]);
			selection_pairs.push(SelectionPair {
				start,
				end,
				capture_indices: capture_indices(&tokens[start..end]),
				line_insertion: start == end && line_starts.get(pair * 2).copied().unwrap_or(false),
				gap_only: start < end
					&& tokens[start..end]
						.iter()
						.all(|t| matches!(t, PatternToken::Gap { .. })),
			});
		}
	}
	let selection_ranges = if selection_pairs.len() > 1 {
		selection_pairs.iter().map(|p| (p.start, p.end)).collect()
	} else {
		Vec::new()
	};
	let literal_fallback = (selection_ranges.is_empty() && pattern.contains(GAP)).then(|| {
		let normalized = normalize_text(&strip_select_markers(pattern)).text;
		let norm_off = |raw: usize| {
			normalize_text(&strip_select_markers(&pattern[..raw]))
				.text
				.len()
		};
		LiteralFallback {
			selection_start: if insertion || explicit_single {
				norm_off(raw_offsets[0])
			} else {
				0
			},
			selection_end: if insertion {
				norm_off(raw_offsets[0])
			} else if explicit_single {
				norm_off(raw_offsets[1])
			} else {
				normalized.len()
			},
			insertion,
			normalized,
		}
	});
	Ok(ParsedPattern {
		selected_capture_indices: capture_indices(&tokens[selection_start..selection_end]),
		tokens,
		edge_gaps,
		selection_start,
		selection_end,
		insertion,
		line_insertion: insertion && line_starts.first().copied().unwrap_or(false),
		selection_ranges,
		selection_pairs,
		literal_fallback,
	})
}

fn exact_occurrences(content: &str, pattern: &str) -> Vec<Occurrence> {
	if pattern.is_empty() {
		return Vec::new();
	}
	let (mut out, mut from) = (Vec::new(), 0);
	while from <= content.len().saturating_sub(pattern.len()) {
		let Some(rel) = content[from..].find(pattern) else {
			break;
		};
		let start = from + rel;
		out.push(Occurrence { start, end: start + pattern.len(), distance: 0, punctuation_edits: 0 });
		from = start + content[start..].chars().next().map_or(1, char::len_utf8);
	}
	out
}

fn operator_signature(text: &str) -> String {
	text.chars().filter(|&ch| !is_ident_char(ch)).collect()
}

fn one_punct_insertion(left: &str, right: &str) -> bool {
	let (l, r): (Vec<char>, Vec<char>) = (left.chars().collect(), right.chars().collect());
	if l.len().abs_diff(r.len()) != 1 {
		return false;
	}
	let (short, long) = if l.len() < r.len() {
		(&l, &r)
	} else {
		(&r, &l)
	};
	let (mut si, mut ins) = (0, None);
	for &ch in long {
		if short.get(si) == Some(&ch) {
			si += 1;
		} else if ins.replace(ch).is_some() {
			return false;
		}
	}
	ins.is_some_and(|ch| !matches!(ch, '{' | '}' | '(' | ')' | '[' | ']'))
}

fn fuzzy_occurrences(content: &str, pattern: &str, allow_punct: bool) -> Vec<Occurrence> {
	// Work limits inherited from JS UTF-16 lengths; byte lengths serve the same
	// guard.
	if content.is_empty() || content.len() > 50_000 {
		return Vec::new();
	}
	if pattern.len() < 6 {
		return exact_occurrences(content, pattern);
	}
	let limit = 3.min(1.max(((pattern.len() as f64) * 0.12).floor() as usize));
	let seed_len = 5.min(3.max(pattern.len().saturating_sub(limit)));
	let structural = operator_signature(pattern);
	let mut starts = Vec::new();
	for offset in [0, (pattern.len() - seed_len) / 2, pattern.len() - seed_len] {
		if !pattern.is_char_boundary(offset) || !pattern.is_char_boundary(offset + seed_len) {
			continue;
		}
		for occ in exact_occurrences(content, &pattern[offset..offset + seed_len]) {
			for delta in -(limit as isize)..=limit as isize {
				let start = occ.start as isize - offset as isize + delta;
				if start >= 0
					&& (start as usize) < content.len()
					&& content.is_char_boundary(start as usize)
				{
					starts.push(start as usize);
				}
			}
		}
	}
	starts.sort_unstable();
	starts.dedup();
	if starts.is_empty() && content.len() <= 10_000 {
		starts.extend(content.char_indices().map(|(i, _)| i));
	}
	let pat_chars: Vec<char> = pattern.chars().collect();
	let (mut cand_chars, mut raw) = (Vec::new(), Vec::new());
	for start in starts {
		let mut best: Option<Occurrence> = None;
		for len in pattern.len().saturating_sub(limit).max(1)..=pattern.len() + limit {
			let max = match best {
				Some(cur) if cur.distance == 0 => break,
				Some(cur) => limit.min(cur.distance - 1),
				None => limit,
			};
			let end = start + len;
			if end > content.len() || !content.is_char_boundary(end) {
				continue;
			}
			let sig = operator_signature(&content[start..end]);
			let punctuation_edits = usize::from(sig != structural);
			if punctuation_edits != 0 && (!allow_punct || !one_punct_insertion(&structural, &sig)) {
				continue;
			}
			cand_chars.clear();
			cand_chars.extend(content[start..end].chars());
			if let Some(distance) = levenshtein_within(&pat_chars, &cand_chars, max) {
				best = Some(Occurrence { start, end, distance, punctuation_edits });
			}
		}
		raw.extend(best);
	}
	raw.sort_by_key(|e| (e.distance, e.start));
	let mut distinct: Vec<Occurrence> = Vec::new();
	for c in raw {
		if !distinct.iter().any(|k| c.start < k.end && c.end > k.start) {
			distinct.push(c);
		}
	}
	distinct.sort_by_key(|e| e.start);
	distinct
}

/// Whether selection spans are ordered, non-overlapping, distinct-start
/// sub-ranges of `[start, end]`. Garbled `⟪…⟫` markers can otherwise splice
/// out of range or mid-char and panic instead of reporting a miss.
fn selection_spans_usable(spans: &[(usize, usize)], start: usize, end: usize) -> bool {
	let mut ordered = spans.to_vec();
	ordered.sort_unstable();
	let (mut cursor, mut prev) = (start, None);
	for (s, e) in ordered {
		if s < cursor || s > e || e > end || prev == Some(s) {
			return false;
		}
		prev = Some(s);
		cursor = e;
	}
	true
}

fn adj_literal(tokens: &[PatternToken], boundary: usize, backward: bool) -> Option<usize> {
	let is_lit = |&i: &usize| matches!(tokens[i], PatternToken::Literal { .. });
	if backward {
		(0..boundary).rev().find(is_lit)
	} else {
		(boundary..tokens.len()).find(is_lit)
	}
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MatchMode {
	Raw,
	Normalized,
	Fuzzy,
}

fn resolve_boundary(
	boundary: usize,
	kind: u8,
	pattern: &ParsedPattern,
	matches: &HashMap<usize, Occurrence>,
	norm: &NormalizedText,
	mode: MatchMode,
	content: Option<&str>,
) -> usize {
	let prev = adj_literal(&pattern.tokens, boundary, true).and_then(|i| matches.get(&i));
	let next = adj_literal(&pattern.tokens, boundary, false).and_then(|i| matches.get(&i));
	let imm_prev =
		boundary > 0 && matches!(pattern.tokens[boundary - 1], PatternToken::Literal { .. });
	let imm_next = boundary < pattern.tokens.len()
		&& matches!(pattern.tokens[boundary], PatternToken::Literal { .. });
	let fallback = content.map_or(norm.text.len(), str::len);
	let start_at = |o| {
		if mode == MatchMode::Raw {
			o
		} else {
			norm.start_at(o, fallback)
		}
	};
	let end_at = |o| {
		if mode == MatchMode::Raw {
			o
		} else {
			norm.end_at(o, fallback)
		}
	};
	if kind == 2 {
		if let Some(n) = next {
			return start_at(n.start);
		}
		if let Some(p) = prev {
			let off = end_at(p.end);
			if let Some(c) = content
				&& off > 0
				&& c.as_bytes().get(off - 1) != Some(&b'\n')
				&& let Some(nl) = c[off..].find('\n')
			{
				return off + nl + 1;
			}
			return off;
		}
	}
	if kind == 0
		&& imm_next
		&& let Some(n) = next
	{
		return start_at(n.start);
	}
	if (kind == 0 || imm_prev)
		&& let Some(p) = prev
	{
		return end_at(p.end);
	}
	next.map_or_else(|| prev.map_or(0, |p| end_at(p.end)), |n| start_at(n.start))
}

/// A comment continuation must not consume stars from a line-leading opener.
fn starts_in_comment_opener(content: &str, offset: usize) -> bool {
	let tail = &content[offset..];
	if !tail.starts_with(['*', '/']) {
		return false;
	}
	let before = content[line_start(content, offset)..offset].trim_ascii_start();
	if before.is_empty() {
		tail.starts_with("/*")
	} else {
		tail.starts_with('*')
			&& before
				.strip_prefix('/')
				.is_some_and(|p| p.bytes().all(|b| b == b'*'))
	}
}

fn collect_candidates(
	content: &str,
	normalized: &NormalizedText,
	pattern: &ParsedPattern,
	mode: MatchMode,
	allow_punct: bool,
	strict_blocks: bool,
) -> CandidateResult {
	let lit_indices: Vec<usize> = pattern
		.tokens
		.iter()
		.enumerate()
		.filter_map(|(i, t)| matches!(t, PatternToken::Literal { .. }).then_some(i))
		.collect();
	let mut occurrences = HashMap::new();
	for &idx in &lit_indices {
		let PatternToken::Literal { text, normalized: needle } = &pattern.tokens[idx] else {
			unreachable!()
		};
		let mut vals = match mode {
			MatchMode::Raw => exact_occurrences(content, text),
			MatchMode::Normalized => exact_occurrences(&normalized.text, needle),
			MatchMode::Fuzzy => fuzzy_occurrences(&normalized.text, needle, allow_punct),
		};
		if mode != MatchMode::Raw
			&& text
				.trim_ascii_start()
				.strip_prefix('*')
				.is_some_and(|r| r.starts_with([' ', '\t']))
		{
			vals.retain(|o| {
				!starts_in_comment_opener(content, normalized.start_at(o.start, content.len()))
			});
		}
		if vals.is_empty() {
			return CandidateResult { candidates: Vec::new(), overflow: false };
		}
		occurrences.insert(idx, vals);
	}
	struct Search<'a> {
		content:       &'a str,
		normalized:    &'a NormalizedText,
		pattern:       &'a ParsedPattern,
		mode:          MatchMode,
		lit_indices:   &'a [usize],
		occurrences:   &'a HashMap<usize, Vec<Occurrence>>,
		allow_punct:   bool,
		strict_blocks: bool,
		chosen:        HashMap<usize, Occurrence>,
		candidates:    Vec<Candidate>,
		combinations:  usize,
		overflow:      bool,
	}
	impl Search<'_> {
		fn start_at(&self, o: usize) -> usize {
			if self.mode == MatchMode::Raw {
				o
			} else {
				self.normalized.start_at(o, self.content.len())
			}
		}

		fn end_at(&self, o: usize) -> usize {
			if self.mode == MatchMode::Raw {
				o
			} else {
				self.normalized.end_at(o, self.content.len())
			}
		}

		fn visible_span(&self, occ: Occurrence) -> (usize, usize) {
			if self.mode == MatchMode::Raw {
				let t = &self.content[occ.start..occ.end];
				(occ.end - t.trim_start().len(), occ.start + t.trim_end().len())
			} else {
				(self.start_at(occ.start), self.end_at(occ.end))
			}
		}

		/// Holds the closing line of a block range to line-start, optional
		/// line-end, and authored indentation relative to the opener.
		fn closes_block(
			&self,
			tok: usize,
			block: BlockGap,
			opener: Occurrence,
			closer: Occurrence,
		) -> bool {
			let c = self.content;
			let (cs, ce) = self.visible_span(closer);
			let cl = line_start(c, cs);
			if !is_hws(&c[cl..cs]) {
				return false;
			}
			let PatternToken::Literal { text, .. } = &self.pattern.tokens[tok] else {
				return true;
			};
			let ends_find = tok + 1 == self.pattern.tokens.len() && !self.pattern.edge_gaps.trailing;
			if ends_find && !text.trim().contains('\n') && !c[ce..line_end(c, ce)].trim().is_empty() {
				return false;
			}
			let (_, oe) = self.visible_span(opener);
			let (oi, ci) = (indent_width(&c[line_start(c, oe)..]), cs - cl);
			block.closer_indent.cmp(&block.opener_indent) == ci.cmp(&oi)
				|| (block.closer_indent > 0 && block.closer_indent == ci)
		}

		fn bound(&self, at: usize, kind: u8, line_ins: bool) -> usize {
			let c = line_ins.then_some(self.content);
			resolve_boundary(at, kind, self.pattern, &self.chosen, self.normalized, self.mode, c)
		}

		fn record(&mut self) {
			if self.allow_punct
				&& self
					.lit_indices
					.iter()
					.map(|i| self.chosen[i].punctuation_edits)
					.sum::<usize>()
					> 1
			{
				return;
			}
			self.combinations += 1;
			let ins = self.pattern.insertion;
			let start = self.bound(
				self.pattern.selection_start,
				if ins { 2 } else { 0 },
				self.pattern.line_insertion,
			);
			let end = self.bound(
				self.pattern.selection_end,
				if ins { 2 } else { 1 },
				self.pattern.line_insertion,
			);
			if start > end {
				return;
			}
			let gap_count = self
				.pattern
				.tokens
				.iter()
				.filter(|t| matches!(t, PatternToken::Gap { .. }))
				.count();
			let mut captures = vec![String::new(); gap_count];
			for (ti, tok) in self.pattern.tokens.iter().enumerate() {
				let PatternToken::Gap { capture_index, .. } = tok else {
					continue;
				};
				let (Some(bi), Some(ai)) = (
					adj_literal(&self.pattern.tokens, ti, true),
					adj_literal(&self.pattern.tokens, ti + 1, false),
				) else {
					return;
				};
				let (cs, ce) =
					(self.end_at(self.chosen[&bi].end), self.start_at(self.chosen[&ai].start));
				self.content[cs..ce].clone_into(&mut captures[*capture_index]);
			}
			let selection_spans: Vec<_> = self
				.pattern
				.selection_pairs
				.iter()
				.map(|p| {
					let i = p.start == p.end;
					(
						self.bound(p.start, if i { 2 } else { 0 }, p.line_insertion),
						self.bound(p.end, if i { 2 } else { 1 }, p.line_insertion),
					)
				})
				.collect();
			if !selection_spans_usable(&selection_spans, start, end) {
				return;
			}
			let (first, last) =
				(self.chosen[&self.lit_indices[0]], self.chosen[self.lit_indices.last().unwrap()]);
			let candidate = Candidate {
				start,
				end,
				match_start: self.start_at(first.start),
				match_end: self.end_at(last.end),
				captures,
				selection_spans,
				tuple: self
					.lit_indices
					.iter()
					.map(|i| self.chosen[i].start)
					.collect(),
				literal_gaps: false,
			};
			if let Some(ex) = self.candidates.iter_mut().find(|e| {
				e.start == candidate.start
					&& e.end == candidate.end
					&& self
						.pattern
						.selected_capture_indices
						.iter()
						.all(|&i| e.captures[i] == candidate.captures[i])
			}) {
				if candidate.match_end - candidate.match_start < ex.match_end - ex.match_start {
					*ex = candidate;
				}
			} else {
				self.candidates.push(candidate);
			}
		}

		fn visit(&mut self, pos: usize) {
			if self.overflow {
				return;
			}
			if self.candidates.len() >= MAX_CANDIDATES || self.combinations >= MAX_COMBINATIONS {
				self.overflow = true;
				return;
			}
			if pos == self.lit_indices.len() {
				return self.record();
			}
			let tok = self.lit_indices[pos];
			let prev_tok = pos.checked_sub(1).map(|p| self.lit_indices[p]);
			let prev = prev_tok.and_then(|i| self.chosen.get(&i).copied());
			let between = prev_tok.map_or(&[][..], |i| &self.pattern.tokens[i + 1..tok]);
			let has_gap = between
				.iter()
				.any(|t| matches!(t, PatternToken::Gap { .. }));
			let line_bounded = between
				.iter()
				.any(|t| matches!(t, PatternToken::Gap { line_bounded: true, .. }));
			let block = between.iter().find_map(|t| match t {
				PatternToken::Gap { block, .. } => *block,
				PatternToken::Literal { .. } => None,
			});
			for &occ in &self.occurrences[&tok] {
				if let Some(p) = prev {
					if if has_gap {
						occ.start < p.end
					} else {
						occ.start != p.end
					} {
						continue;
					}
					if line_bounded
						&& self.content[self.end_at(p.end)..self.start_at(occ.start)].contains('\n')
					{
						continue;
					}
					if self.strict_blocks
						&& let Some(b) = block
						&& !self.closes_block(tok, b, p, occ)
					{
						continue;
					}
				}
				self.chosen.insert(tok, occ);
				self.visit(pos + 1);
				self.chosen.remove(&tok);
			}
		}
	}
	let mut search = Search {
		content,
		normalized,
		pattern,
		mode,
		lit_indices: &lit_indices,
		occurrences: &occurrences,
		allow_punct,
		strict_blocks,
		chosen: HashMap::new(),
		candidates: Vec::new(),
		combinations: 0,
		overflow: false,
	};
	search.visit(0);
	let mut min_end = HashMap::<usize, usize>::new();
	for c in &search.candidates {
		min_end
			.entry(c.match_start)
			.and_modify(|e| *e = (*e).min(c.match_end))
			.or_insert(c.match_end);
	}
	search
		.candidates
		.retain(|c| c.match_end == min_end[&c.match_start]);
	search.candidates.sort_by(|l, r| {
		(l.start, l.match_start, l.match_end, &l.tuple).cmp(&(
			r.start,
			r.match_start,
			r.match_end,
			&r.tuple,
		))
	});
	CandidateResult { candidates: search.candidates, overflow: search.overflow }
}

fn line_number_at(content: &str, offset: usize) -> usize {
	content[..offset.min(content.len())]
		.bytes()
		.filter(|&b| b == b'\n')
		.count()
		+ 1
}

fn numbered_preview(content: &str, offset: usize) -> String {
	let lines: Vec<_> = content.split('\n').collect();
	let anchor = line_number_at(content, offset) - 1;
	let mut start = anchor.saturating_sub(4);
	if lines.len().saturating_sub(start) < 10 {
		start = lines.len().saturating_sub(10);
	}
	lines[start..lines.len().min(start + 10)]
		.iter()
		.enumerate()
		.map(|(i, line)| format!("{}: {line}", start + i + 1))
		.collect::<Vec<_>>()
		.join("\n")
}

fn display_fragment(text: &str) -> String {
	if text.contains('\n') && text.split('\n').count() <= 8 {
		return format!("\n{text}");
	}
	let compact = text.split_whitespace().collect::<Vec<_>>().join(" ");
	let compact = if compact.chars().count() > 80 {
		format!("{}…", compact.chars().take(77).collect::<String>())
	} else {
		compact
	};
	json_str(&compact)
}

fn no_match_error(
	haystack: &Haystack<'_>,
	pattern: &ParsedPattern,
	op: &Operation,
	op_num: usize,
	path: &str,
) -> EditError {
	let (content, normalized) = (haystack.content, haystack.normalized());
	let mut literals: Vec<(&str, &str)> = pattern
		.tokens
		.iter()
		.filter_map(|t| match t {
			PatternToken::Literal { text, normalized } => Some((text.as_str(), normalized.as_str())),
			PatternToken::Gap { .. } => None,
		})
		.collect();
	if literals.is_empty() {
		literals.push((&op.pattern_text, &op.pattern_text));
	}
	let shown = |text: &str| display_fragment(text.trim_matches(['\n', '\r']));
	let found: Vec<_> = literals
		.iter()
		.map(|(_, n)| exact_occurrences(&normalized.text, n))
		.collect();
	let (idx, failed) = if let Some(missing) = found.iter().position(Vec::is_empty) {
		(missing, "has 0 occurrences".to_owned())
	} else {
		let mut floor = 0;
		let stuck = found.iter().position(|occs| {
			let next = occs.iter().find(|o| o.start >= floor);
			if let Some(n) = next {
				floor = n.end;
			}
			next.is_none()
		});
		let last = literals.len() - 1;
		match stuck {
			Some(i) => (i, format!("never follows {}", shown(literals[i - 1].0))),
			None if literals.len() == 1 => (0, "could not align".to_owned()),
			None
				if pattern
					.tokens
					.iter()
					.any(|t| matches!(t, PatternToken::Gap { block: Some(_), .. })) =>
			{
				let repeats = match found[last].len() {
					1 => String::new(),
					n => format!(", and its {n} occurrences leave the range's end open"),
				};
				(
					last,
					format!(
						"could not align: after {}, it is never the whole line closing the block that \
						 line opens{repeats}",
						shown(literals[0].0)
					),
				)
			},
			None => (
				last,
				"could not align: every fragment occurs in order, but not as one span this Find \
				 describes (a … inside a line never crosses lines)"
					.to_owned(),
			),
		}
	};
	let (literal, needle) = literals[idx];
	let occs = if found[idx].is_empty() {
		&found[idx]
	} else {
		&found[0]
	};
	let reason = format!("Failed fragment: {} {failed}.", shown(literal));
	let first = if op.all {
		format!("Operation {op_num} (all) found 0 matches in {path}. {reason}")
	} else {
		format!("Operation {op_num} did not match {path}. {reason}")
	};
	if haystack.quick {
		return EditError::matched(first);
	}
	let closest = closest_fragment(content, needle);
	let offset = occs
		.first()
		.map_or(closest.1, |o| normalized.start_at(o.start, 0));
	let missing = if has_marker_lines(&op.source_pattern_text) {
		let lines = missing_unmarked_lines(content, &op.source_pattern_text);
		if lines.is_empty() {
			String::new()
		} else {
			let listed = lines
				.iter()
				.take(3)
				.map(|l| display_fragment(l))
				.collect::<Vec<_>>()
				.join(", ");
			let more = if lines.len() > 3 { ", …" } else { "" };
			let verb = if lines.len() == 1 { "does" } else { "do" };
			format!(
				"\nUnmarked MATCH lines must already exist in the file; {listed}{more} {verb} not. \
				 Copy real lines from the file, and mark new lines to insert with ＋."
			)
		}
	} else {
		String::new()
	};
	let correction = if occs.is_empty() && closest.2 < 0.35 && !closest.0.is_empty() {
		let corrected = op.pattern_text.replacen(literal, &closest.0, 1);
		format!(
			"Copy-ready corrected operation:\n{}",
			operation_payload(op, path, op.all, Some(&corrected))
		)
	} else {
		"No copy-ready correction — the closest current text is only a fuzzy match. Re-read the \
		 region above and rebuild *** Find from the exact current text."
			.to_owned()
	};
	EditError::matched(format!(
		"{first}{missing}\nCurrent file content near the closest match (no re-read \
		 needed):\n{}\n{correction}",
		numbered_preview(content, offset)
	))
}

fn closest_fragment(content: &str, pattern: &str) -> (String, usize, f64) {
	let pat_chars: Vec<char> = pattern.chars().collect();
	let dist = PatternDistance::new(&pat_chars);
	let (mut cand_chars, mut ranked, mut offset) = (Vec::new(), Vec::new(), 0);
	for line in content.split('\n') {
		let norm = normalize_text(line);
		if !norm.text.is_empty() {
			let denom = pattern.len().max(norm.text.len()).max(1);
			cand_chars.clear();
			cand_chars.extend(norm.text.chars());
			let score = dist.distance(&cand_chars) as f64 / denom as f64;
			ranked.push((line, offset, norm, score));
			ranked.sort_by(|l, r| l.3.total_cmp(&r.3));
			ranked.truncate(3);
		}
		offset += line.len() + 1;
	}
	let Some(first) = ranked.first() else {
		return (pattern.to_owned(), 0, 1.0);
	};
	let mut best = (first.0.to_owned(), first.1, first.3);
	if pattern.len() <= 160 {
		for (line, line_off, norm, _) in ranked {
			let width = pattern.len().min(norm.text.len());
			// Only include the tail offset when it lands on a UTF-8 char boundary.
			let tail = norm.text.len().saturating_sub(width);
			let tail = norm.text.is_char_boundary(tail).then_some(tail);
			for start in norm.text.char_indices().map(|(i, _)| i).chain(tail) {
				let end = start + width;
				if end > norm.text.len() || !norm.text.is_char_boundary(end) {
					continue;
				}
				let denom = pattern.len().max(width).max(1);
				cand_chars.clear();
				cand_chars.extend(norm.text[start..end].chars());
				let score = dist.distance(&cand_chars) as f64 / denom as f64;
				if score < best.2 {
					let (rs, re) = (norm.start_at(start, 0), norm.end_at(end, line.len()));
					best = (line[rs..re].to_owned(), line_off + rs, score);
				}
			}
		}
	}
	best
}

fn same_rewrite_for_all(pattern: &ParsedPattern, op: &Operation, cands: &[Candidate]) -> bool {
	let same_caps = |indices: &[usize], text: &str| {
		indices
			.iter()
			.take(text.matches(GAP).count())
			.all(|&i| cands.iter().all(|c| c.captures[i] == cands[0].captures[i]))
	};
	match &op.rewrite {
		OperationRewrite::Insert { .. } | OperationRewrite::Cut | OperationRewrite::Paste { .. } => {
			true
		},
		OperationRewrite::Explicit { text } => same_caps(&pattern.selected_capture_indices, text),
		OperationRewrite::Inline { replacements } => replacements.iter().enumerate().all(|(i, r)| {
			pattern
				.selection_pairs
				.get(i)
				.is_some_and(|pair| same_caps(&pair.capture_indices, r))
		}),
	}
}

/// For `all` ops whose Find is one bare identifier, drop matches inside a
/// longer one.
fn retain_whole_words(content: &str, find: &str, cands: &mut Vec<Candidate>) {
	let mut chars = find.trim().chars();
	if !chars
		.next()
		.is_some_and(|ch| ch.is_alphabetic() || matches!(ch, '_' | '$'))
		|| !chars.all(is_ident_char)
	{
		return;
	}
	cands.retain(|c| {
		let m = &content[c.match_start..c.match_end];
		let (s, e) = (c.match_end - m.trim_start().len(), c.match_start + m.trim_end().len());
		!content[..s].chars().next_back().is_some_and(is_ident_char)
			&& !content[e..].chars().next().is_some_and(is_ident_char)
	});
}

fn same_deletion(content: &str, (a, b): (usize, usize), (c, d): (usize, usize)) -> bool {
	b - a == d - c && content[a.min(c)..a.max(c)] == content[b.min(d)..b.max(d)]
}

pub(crate) fn locate(
	haystack: &Haystack<'_>,
	pattern: &ParsedPattern,
	op: &Operation,
	op_num: usize,
	path: &str,
	exclusions: &[(usize, usize)],
) -> Result<Vec<Candidate>, EditError> {
	let (content, norm) = (haystack.content, haystack.normalized());
	let too_broad = || {
		EditError::matched(format!(
			"Operation {op_num} pattern is too broad; add another distinctive {GAP} fragment."
		))
	};
	let marker_op = has_marker_lines(&op.source_pattern_text);
	let has_block = pattern
		.tokens
		.iter()
		.any(|t| matches!(t, PatternToken::Gap { block: Some(_), .. }));
	// Never relax a three-line range past strict closing-line checks unless
	// its closer is distinctive text appearing once in the file.
	let short_block = has_block
		&& !marker_op
		&& pattern.selection_pairs.is_empty()
		&& matches!(
			pattern.tokens.as_slice(),
			[PatternToken::Literal { text: f, .. }, PatternToken::Gap { .. }, PatternToken::Literal { text: l, .. }]
				if !pattern.edge_gaps.leading && !pattern.edge_gaps.trailing
					&& !f.trim().contains('\n') && !l.trim().contains('\n')
		);
	let unique_closer = short_block
		&& matches!(
			pattern.tokens.last(),
			Some(PatternToken::Literal { normalized: closer, .. })
				if closer.len() >= 8 && visible_identifier(closer) && exact_occurrences(&norm.text, closer).len() == 1
		);
	let mut result = CandidateResult { candidates: Vec::new(), overflow: false };
	for strict_blocks in [true, false] {
		if strict_blocks && !has_block {
			continue;
		}
		let collect =
			|mode, punct| collect_candidates(content, norm, pattern, mode, punct, strict_blocks);
		let raw = collect(MatchMode::Raw, false);
		if raw.overflow {
			return Err(too_broad());
		}
		if raw.candidates.is_empty()
			&& !short_block
			&& let Some(fb) = &pattern.literal_fallback
		{
			let exact = exact_occurrences(&norm.text, &fb.normalized);
			if !exact.is_empty() && (op.all || exact.len() == 1) {
				let cands: Vec<_> = exact
					.into_iter()
					.map(|o| {
						let (ms, me) = (norm.start_at(o.start, 0), norm.end_at(o.end, content.len()));
						let start = if fb.selection_start == fb.normalized.len() {
							me
						} else {
							norm.start_at(o.start + fb.selection_start, me)
						};
						let end = if fb.selection_end == fb.normalized.len() {
							me
						} else if fb.insertion {
							norm.start_at(o.start + fb.selection_end, me)
						} else {
							norm.end_at(o.start + fb.selection_end, me)
						};
						Candidate {
							start,
							end,
							match_start: ms,
							match_end: me,
							captures: Vec::new(),
							selection_spans: if pattern.selection_pairs.len() == 1 {
								vec![(start, end)]
							} else {
								Vec::new()
							},
							tuple: vec![o.start],
							literal_gaps: true,
						}
					})
					.collect();
				return Ok(if op.all {
					cands
				} else {
					vec![cands[0].clone()]
				});
			}
		}
		result = if raw.candidates.is_empty() {
			collect(MatchMode::Normalized, false)
		} else {
			raw
		};
		if result.candidates.is_empty() && !result.overflow && !marker_op {
			result = collect(MatchMode::Fuzzy, false);
			if result.candidates.is_empty() && !result.overflow && !op.all {
				let punct = collect(MatchMode::Fuzzy, true);
				if !punct.overflow && punct.candidates.len() == 1 {
					result = punct;
				}
			}
		}
		if result.overflow {
			return Err(too_broad());
		}
		if (short_block && !unique_closer) || !result.candidates.is_empty() {
			break;
		}
	}
	let mut cands = result.candidates;
	if !exclusions.is_empty() && cands.len() > 1 {
		let free: Vec<_> = cands
			.iter()
			.filter(|c| {
				!exclusions
					.iter()
					.any(|&(s, e)| c.match_start < e && s < c.match_end)
			})
			.cloned()
			.collect();
		if !free.is_empty() {
			cands = free;
		}
	}
	if op.all {
		if !op.desired_state {
			retain_whole_words(content, &op.pattern_text, &mut cands);
		}
		if !cands.is_empty() {
			return Ok(cands);
		}
	}
	if cands.len() == 1 {
		return Ok(cands);
	}
	if cands.is_empty() {
		return Err(no_match_error(haystack, pattern, op, op_num, path));
	}
	let deletion = match &op.rewrite {
		OperationRewrite::Explicit { text } => text.trim().is_empty() && !pattern.insertion,
		OperationRewrite::Inline { replacements } => replacements.iter().all(String::is_empty),
		_ => false,
	};
	if deletion && cands.len() <= 4 && !op.desired_state {
		if pattern.selection_pairs.len() <= 1
			&& !pattern
				.selection_pairs
				.iter()
				.any(|p| p.gap_only || p.line_insertion)
		{
			let span = |c: &Candidate| full_line_deletion(content, c.start, c.end);
			let first = span(&cands[0]);
			if cands[1..]
				.iter()
				.all(|o| same_deletion(content, first, span(o)))
			{
				cands.truncate(1);
				return Ok(cands);
			}
		}
	} else if cands.len() <= 4
		&& !op.desired_state
		&& matches!(op.rewrite, OperationRewrite::Explicit { .. } | OperationRewrite::Inline { .. })
	{
		let outcomes: HashSet<_> = cands
			.iter()
			.filter_map(|c| {
				Some(match &op.rewrite {
					OperationRewrite::Explicit { text } => {
						format!("{}{}{}", &content[..c.start], text, &content[c.end..])
					},
					OperationRewrite::Inline { replacements } => {
						let mut out = content.to_owned();
						let mut spans: Vec<_> = c
							.selection_spans
							.iter()
							.copied()
							.zip(replacements)
							.collect();
						spans.sort_by_key(|((s, _), _)| std::cmp::Reverse(*s));
						for ((s, e), r) in spans {
							out.replace_range(s..e, r);
						}
						out
					},
					_ => return None,
				})
			})
			.map(|o| normalize_text(&o).text)
			.collect();
		if outcomes.len() == 1 {
			return Ok(vec![cands[0].clone()]);
		}
	}
	let retries = cands
		.iter()
		.take(2)
		.map(|c| {
			format!(
				"Near line {}:\n{}",
				line_number_at(content, c.start),
				operation_payload(op, path, false, None)
			)
		})
		.collect::<Vec<_>>()
		.join("\n\n");
	let all_retry = if same_rewrite_for_all(pattern, op, &cands) {
		format!(
			"\n\nAll candidates receive the same rewrite; retry every match:\n{}",
			operation_payload(op, path, true, None)
		)
	} else {
		String::new()
	};
	Err(EditError::matched(format!(
		"Operation {op_num} is ambiguous: {} ordered tuples match.\n\nAdd context that only the \
		 intended match has — one of these:\n\n{retries}{all_retry}",
		cands.len()
	)))
}

pub(crate) fn closest_desired_block(content: &str, stated_text: &str) -> Option<String> {
	let stated = normalize_text(stated_text).text;
	if !(12..=1000).contains(&stated.len()) {
		return None;
	}
	let (count, lines): (usize, Vec<_>) =
		(stated_text.split('\n').count(), content.split('\n').collect());
	if lines.len() < count {
		return None;
	}
	let (mut norm, mut starts) =
		(String::with_capacity(content.len()), Vec::with_capacity(lines.len() + 1));
	for line in &lines {
		starts.push(norm.len());
		norm.push_str(&normalize_text(line).text);
	}
	starts.push(norm.len());
	let dist = PatternDistance::new(&stated.chars().collect::<Vec<_>>());
	let (mut cur_chars, mut scores) = (Vec::new(), Vec::new());
	for i in 0..=lines.len() - count {
		let cur = &norm[starts[i]..starts[i + count]];
		let max = stated.len().max(cur.len()).max(1);
		let affix = stated.starts_with(cur)
			|| cur.starts_with(&stated)
			|| stated.ends_with(cur)
			|| cur.ends_with(&stated);
		let score = if cur.is_empty()
			|| affix
			|| cur.len().abs_diff(stated.len()) as f64 / max as f64 > 0.35
		{
			1.0
		} else {
			cur_chars.clear();
			cur_chars.extend(cur.chars());
			dist.distance(&cur_chars) as f64 / max as f64
		};
		scores.push((i, score));
	}
	let best = scores.iter().min_by(|l, r| l.1.total_cmp(&r.1))?;
	if best.1 == 0.0
		|| best.1 > 0.35
		|| scores
			.iter()
			.any(|o| o.0.abs_diff(best.0) >= count && o.1 - best.1 < 0.1)
	{
		return None;
	}
	Some(lines[best.0..best.0 + count].join("\n"))
}

pub(crate) fn is_diff_shaped(pattern_text: &str) -> bool {
	if pattern_text.contains(SELECT_OPEN)
		|| pattern_text
			.lines()
			.any(|l| l.trim_start().starts_with(['＋', '－']))
	{
		return false;
	}
	pattern_text
		.lines()
		.any(|l| l.starts_with('-') && !l.starts_with("---"))
		&& pattern_text.lines().any(|l| {
			(l.starts_with('+') && !l.starts_with("+++"))
				|| l.trim().starts_with("@@")
				|| l.starts_with(' ') && l.chars().nth(1).is_some_and(|c| !c.is_whitespace())
		})
}

pub(crate) fn diff_shaped_candidates(pattern_text: &str) -> Vec<String> {
	if !is_diff_shaped(pattern_text) {
		return Vec::new();
	}
	let lines: Vec<_> = pattern_text.lines().collect();
	let build = |strip_space: bool| {
		let (mut out, mut i) = (Vec::new(), 0);
		let take = |i: &mut usize, p: char, skip: &str| {
			let mut run = Vec::new();
			while *i < lines.len() && lines[*i].starts_with(p) && !lines[*i].starts_with(skip) {
				run.push(&lines[*i][1..]);
				*i += 1;
			}
			run
		};
		while i < lines.len() {
			let line = lines[i];
			if line.starts_with("---") || line.starts_with("+++") {
				i += 1;
			} else if line.trim().starts_with("@@") {
				out.push(GAP.to_owned());
				i += 1;
			} else if line.starts_with('-') {
				let rem = take(&mut i, '-', "---");
				let add = take(&mut i, '+', "+++");
				out.push(format!(
					"{SELECT_OPEN}{}{SELECT_DIVIDER}{}{SELECT_CLOSE}",
					rem.join("\n"),
					add.join("\n")
				));
			} else if line.starts_with('+') {
				let add = take(&mut i, '+', "+++");
				if let Some(prev) = out.last_mut()
					&& prev != GAP
					&& !prev.contains(SELECT_OPEN)
					&& !prev.trim().is_empty()
				{
					let old = prev.clone();
					*prev = format!(
						"{SELECT_OPEN}{old}{SELECT_DIVIDER}{}{SELECT_CLOSE}",
						iter::once(old.as_str())
							.chain(add)
							.collect::<Vec<_>>()
							.join("\n")
					);
				} else {
					out.extend(add.into_iter().map(|e| format!("＋{e}")));
				}
			} else {
				out.push(if strip_space {
					line.strip_prefix(' ').unwrap_or(line).to_owned()
				} else {
					line.to_owned()
				});
				i += 1;
			}
		}
		out.join("\n")
	};
	let (spaced, plain) = (build(true), build(false));
	if spaced == plain {
		vec![spaced]
	} else {
		vec![spaced, plain]
	}
}

fn strip_edge_gaps(rewrite: &str, edges: EdgeGaps, inner: usize) -> Cow<'_, str> {
	let mut text = Cow::Borrowed(rewrite);
	if edges.leading {
		let at = text.len() - text.trim_start().len();
		if text[at..].starts_with(GAP) {
			let after = at + GAP.len();
			let end = line_end(&text, after);
			let stripped = if text[after..end].trim().is_empty() {
				format!("{}{}", &text[..line_start(&text, at)], &text[(end + 1).min(text.len())..])
			} else {
				format!("{}{}", &text[..at], &text[after..])
			};
			if !stripped.trim().is_empty() {
				text = Cow::Owned(stripped);
			}
		}
	}
	if edges.trailing && text.matches(GAP).count() > inner {
		let end = text.trim_end().len();
		if text[..end].ends_with(GAP) {
			let at = end - GAP.len();
			let start = line_start(&text, at);
			let cut = if text[start..at].trim().is_empty() {
				text[..start]
					.strip_suffix('\n')
					.map_or(start, |r| r.strip_suffix('\r').map_or(r.len(), str::len))
			} else {
				at
			};
			let stripped = text[..cut].to_owned();
			if !stripped.trim().is_empty() {
				text = Cow::Owned(stripped);
			}
		}
	}
	text
}

fn selection_edges(pattern: &ParsedPattern, cand: &Candidate, pair: &SelectionPair) -> EdgeGaps {
	if cand.literal_gaps {
		EdgeGaps::default()
	} else {
		EdgeGaps {
			leading:  pattern.edge_gaps.leading && pair.start == 0,
			trailing: pattern.edge_gaps.trailing && pair.end == pattern.tokens.len(),
		}
	}
}

fn render_rewrite(
	rewrite: &str,
	indices: &[usize],
	captures: &[String],
	edges: EdgeGaps,
	op_num: usize,
) -> Result<String, EditError> {
	if rewrite.contains(SELECT_OPEN) || rewrite.contains(SELECT_CLOSE) {
		return Err(EditError::matched(format!(
			"Operation {op_num} has selection markers in *** Replace; *** Find is current text, *** \
			 Replace is final text."
		)));
	}
	let stripped = strip_edge_gaps(rewrite, edges, indices.len());
	let rw = stripped.as_ref();
	let (mut rendered, mut marker, mut i) = (String::new(), 0, 0);
	while i < rw.len() {
		if rw[i..].starts_with(GAP) {
			let (ls, le) = (line_start(rw, i), line_end(rw, i + GAP.len()));
			let line = &rw[ls..le];
			if marker >= indices.len() {
				if line.trim() == GAP {
					return Err(EditError::matched(format!(
						"Operation {op_num} *** Replace has a whole-line {GAP} with no *** Find gap to \
						 re-emit. *** Replace is final text written verbatim: type the elided lines \
						 out, or add a matching {GAP} gap to *** Find. To write a literal {GAP} line, \
						 use the write tool."
					)));
				}
				rendered.push_str(GAP);
			} else {
				let cap = captures.get(indices[marker]).map_or("", String::as_str);
				let open_ended = line.trim() == GAP || rw[i + GAP.len()..le].trim().is_empty();
				if cap.contains('\n') && !open_ended {
					rendered.push_str(GAP);
				} else {
					rendered.push_str(cap);
					marker += 1;
				}
			}
			i += GAP.len();
		} else {
			let ch = rw[i..].chars().next().expect("non-empty suffix");
			rendered.push(ch);
			i += ch.len_utf8();
		}
	}
	Ok(decode_literal_markers(&rendered))
}

fn align_boundary_echoes(content: &str, cand: &Candidate, replacement: &str) -> String {
	if replacement.is_empty() || cand.start == cand.match_start && cand.end == cand.match_end {
		return replacement.to_owned();
	}
	let (prefix, suffix) =
		(&content[cand.match_start..cand.start], &content[cand.end..cand.match_end]);
	let (norm_r, norm_p, norm_s) =
		(normalize_text(replacement), normalize_text(prefix).text, normalize_text(suffix).text);
	let p_echo = norm_p.len() >= 3 && norm_r.text.starts_with(&norm_p);
	let s_echo =
		!norm_s.is_empty() && norm_r.text.ends_with(&norm_s) && (norm_s.len() >= 3 || p_echo);
	if !p_echo && !s_echo {
		return replacement.to_owned();
	}
	let from = if p_echo {
		replacement.strip_prefix(prefix).map_or_else(
			|| norm_r.end_at(norm_p.len(), replacement.len()),
			|r| replacement.len() - r.len(),
		)
	} else {
		0
	};
	let to = if s_echo {
		replacement.strip_suffix(suffix).map_or_else(
			|| norm_r.start_at(norm_r.text.len() - norm_s.len(), replacement.len()),
			str::len,
		)
	} else {
		replacement.len()
	};
	if from > to {
		return replacement.to_owned();
	}
	let mut aligned = &replacement[from..to];
	if prefix.ends_with(char::is_whitespace) {
		aligned = aligned.trim_start_matches(char::is_whitespace);
	}
	if suffix.starts_with(char::is_whitespace) {
		aligned = aligned.trim_end_matches(char::is_whitespace);
	}
	aligned.to_owned()
}

fn full_line_deletion(content: &str, start: usize, end: usize) -> (usize, usize) {
	if start == end {
		return (start, end);
	}
	let (ls, nl) = (line_start(content, start), content[end..].find('\n').map(|a| end + a));
	let le = nl.unwrap_or(content.len());
	if !is_hws(&content[ls..start]) || !is_hws(&content[end..le]) {
		return (start, end);
	}
	let (mut s, mut e) = (ls, nl.map_or(le, |a| a + 1));
	let prev_blank = (ls > 0).then(|| {
		let ps = line_start(content, ls - 1);
		(ps, content[ps..ls - 1].trim().is_empty(), &content[ps..ls - 1])
	});
	let next_blank = (e < content.len()).then(|| {
		let ne = line_end(content, e);
		(ne, content[e..ne].trim().is_empty(), &content[e..ne])
	});
	match (prev_blank, next_blank) {
		(Some((_, true, _)), Some((ne, true, _))) => e = (ne + 1).min(content.len()),
		(Some((ps, true, _)), Some((_, false, nt)))
			if nt.trim_start().starts_with([')', ']', '}']) =>
		{
			s = ps;
		},
		(Some((_, false, pt)), Some((ne, true, _))) if pt.trim_end().ends_with(['(', '{', '[']) => {
			e = (ne + 1).min(content.len());
		},
		(Some((ps, true, _)), None) => s = ps,
		(None, Some((ne, true, _))) => e = (ne + 1).min(content.len()),
		_ => {},
	}
	(s, e)
}

fn snap_line_insertion_offset(content: &str, offset: usize, hop_blank: bool) -> usize {
	let mut ls = line_start(content, offset);
	if !is_hws(&content[ls..offset]) {
		return offset;
	}
	while hop_blank && ls > 0 {
		let ps = line_start(content, ls - 1);
		if !is_hws(&content[ps..ls - 1]) {
			break;
		}
		ls = ps;
	}
	ls
}

fn frame_line_insertion(content: &str, offset: usize, desired: &str, blank_sep: bool) -> String {
	if desired.is_empty() {
		return String::new();
	}
	if offset > 0 && offset == content.len() && content.as_bytes()[offset - 1] != b'\n' {
		return if desired.starts_with('\n') {
			desired.to_owned()
		} else {
			format!("\n{desired}")
		};
	}
	let mut framed = if desired.ends_with('\n') {
		desired.to_owned()
	} else {
		format!("{desired}\n")
	};
	if blank_sep && content.as_bytes().get(offset) != Some(&b'\n') && !framed.ends_with("\n\n") {
		framed.push('\n');
	}
	framed
}

fn rewrite_proves_whole_span(content: &str, cand: &Candidate, rewrite: &str) -> bool {
	let norm_rw = normalize_text(rewrite).text;
	let contexts: Vec<_> = cand
		.selection_spans
		.array_windows()
		.filter_map(|&[(_, e), (s, _)]| {
			Some(normalize_text(&content[e..s]).text).filter(|t| !t.is_empty())
		})
		.collect();
	if contexts.is_empty() {
		return false;
	}
	let mut from = 0;
	for ctx in contexts {
		let Some(found) = norm_rw[from..].find(&ctx) else {
			return false;
		};
		from += found + ctx.len();
	}
	true
}

fn rewrite_selection_spans(content: &str, cand: &Candidate, repls: &[String]) -> String {
	let mut out = content[cand.start..cand.end].to_owned();
	let mut indexed: Vec<_> = cand.selection_spans.iter().copied().zip(repls).collect();
	indexed.sort_by_key(|((s, _), _)| std::cmp::Reverse(*s));
	for ((s, e), r) in indexed {
		out.replace_range(s - cand.start..e - cand.start, r);
	}
	out
}

fn positional_rewrite_segments(rewrite: &str, count: usize, has_gaps: bool) -> Option<Vec<String>> {
	let lines: Vec<_> = rewrite.split('\n').collect();
	if lines.iter().any(|l| l.trim() == GAP) {
		if has_gaps {
			return None;
		}
		let groups: Vec<_> = lines
			.split(|l| l.trim() == GAP)
			.map(|g| g.join("\n"))
			.collect();
		return (groups.len() == count).then_some(groups);
	}
	if lines.len() == count {
		return Some(lines.into_iter().map(str::to_owned).collect());
	}
	(!rewrite.contains('\n')).then(|| {
		let segs: Vec<_> = rewrite.split(GAP).map(str::to_owned).collect();
		(segs.len() == count).then_some(segs)
	})?
}

type PreparedInline = ((usize, usize), String, Option<String>);

fn prepare_inline(
	content: &str,
	span: (usize, usize),
	sel: &SelectionPair,
	captures: &[String],
	rewrite: &str,
	edges: EdgeGaps,
	op_num: usize,
	lenient: bool,
) -> Result<PreparedInline, EditError> {
	let (mut start, mut end) = span;
	if sel.gap_only {
		end = line_end(content, start).min(end);
		while start < end && matches!(content.as_bytes()[start], b' ' | b'\t') {
			start += 1;
		}
		while end > start && matches!(content.as_bytes()[end - 1], b' ' | b'\t') {
			end -= 1;
		}
	}
	if sel.line_insertion && start == end && lenient {
		start = snap_line_insertion_offset(content, start, !rewrite.starts_with('\n'));
		end = start;
	}
	let stripped_blank = start == end
		&& rewrite.starts_with('\n')
		&& content.as_bytes().get(start.wrapping_sub(1)) == Some(&b'\n');
	let desired = if stripped_blank {
		&rewrite[1..]
	} else {
		rewrite
	};
	let blank_sep = stripped_blank && start >= 2 && content.as_bytes()[start - 2] == b'\n';
	let framed = if sel.line_insertion {
		frame_line_insertion(content, start, desired, blank_sep)
	} else {
		desired.to_owned()
	};
	let replacement = render_rewrite(&framed, &sel.capture_indices, captures, edges, op_num)?;
	if replacement.is_empty() && start != end {
		let deleted = content[start..end].to_owned();
		return Ok((full_line_deletion(content, start, end), replacement, Some(deleted)));
	}
	Ok(((start, end), replacement, None))
}

fn drop_selection_echoes(pattern: &str) -> Option<String> {
	let (mut out, mut run_start, mut changed, mut i) = (String::new(), 0, false, 0);
	while i < pattern.len() {
		if pattern[i..].starts_with(GAP) {
			out.push_str(&pattern[run_start..i + GAP.len()]);
			i += GAP.len();
			run_start = i;
		} else if pattern[i..].starts_with(SELECT_OPEN) {
			let sel_start = i + SELECT_OPEN.len();
			let close = pattern[sel_start..].find(SELECT_CLOSE)? + sel_start;
			let run = &pattern[run_start..i];
			let (norm_run, old) =
				(normalize_text(run), normalize_text(&pattern[sel_start..close]).text);
			if !old.is_empty() && norm_run.text.ends_with(&old) {
				let cut = norm_run.starts[norm_run.text.len() - old.len()];
				out.push_str(&pattern[run_start..run_start + cut]);
				changed = true;
			} else {
				out.push_str(run);
			}
			i = close + SELECT_CLOSE.len();
			out.push_str(&pattern[sel_start - SELECT_OPEN.len()..i]);
			run_start = i;
		} else {
			i += pattern[i..].chars().next().expect("suffix").len_utf8();
		}
	}
	out.push_str(&pattern[run_start..]);
	changed.then_some(out)
}

fn trailing_selection_candidate(pattern: &str) -> Option<String> {
	let mut changed = false;
	let lines: Vec<_> = pattern
		.split('\n')
		.map(|line| {
			let Some(open) = line.rfind(SELECT_OPEN) else {
				return line.to_owned();
			};
			let sel_s = open + SELECT_OPEN.len();
			let Some(rel) = line[sel_s..].find(SELECT_CLOSE) else {
				return line.to_owned();
			};
			let close = sel_s + rel;
			let head = &line[..open];
			if !line[close + SELECT_CLOSE.len()..].trim().is_empty()
				|| head.trim().is_empty()
				|| head.contains(SELECT_OPEN)
				|| head.contains(GAP)
			{
				return line.to_owned();
			}
			let (norm, old) = (normalize_text(head), normalize_text(&line[sel_s..close]).text);
			let Some(found) = norm.text.find(&old) else {
				return line.to_owned();
			};
			if norm.text[found + old.len()..].contains(&old) {
				return line.to_owned();
			}
			let (rs, re) = (norm.starts[found], norm.ends[found + old.len() - 1]);
			changed = true;
			format!(
				"{}{SELECT_OPEN}{}{SELECT_CLOSE}{}{}",
				&line[..rs],
				&line[rs..re],
				&line[re..open],
				&line[close + SELECT_CLOSE.len()..]
			)
		})
		.collect();
	changed.then(|| lines.join("\n"))
}

fn recover_pattern_candidates(pattern: &str, inline: bool) -> Vec<String> {
	let mut result = Vec::new();
	let mut push = |c: String| {
		if c != pattern && !result.contains(&c) {
			result.push(c);
		}
	};
	if let Some(c) = drop_selection_echoes(pattern) {
		push(c);
	}
	let lines: Vec<_> = pattern.split('\n').collect();
	for (i, &[prev, line]) in lines.array_windows().enumerate() {
		if line.contains(SELECT_OPEN)
			&& !prev.contains(SELECT_OPEN)
			&& !prev.contains(GAP)
			&& !prev.trim().is_empty()
			&& normalize_text(&strip_select_markers(line)).text == normalize_text(prev).text
		{
			let mut cand = lines.clone();
			cand.remove(i);
			push(cand.join("\n"));
		}
	}
	let trailing = trailing_selection_candidate(pattern);
	for candidate in [Some(pattern), trailing.as_deref()].into_iter().flatten() {
		if candidate != pattern {
			push(candidate.to_owned());
		}
		if inline && !candidate.contains(GAP) {
			let kept: Vec<_> = candidate.lines().filter(|l| !l.trim().is_empty()).collect();
			if kept.len() >= 2 && kept.iter().any(|l| l.contains(SELECT_OPEN)) {
				push(kept.join(&format!("\n{GAP}\n")));
			}
		}
	}
	result
}

fn punctuation_pair_variants(op: &Operation) -> Vec<Operation> {
	let OperationRewrite::Inline { replacements } = &op.rewrite else {
		return Vec::new();
	};
	let is_punct =
		|t: &str| !t.is_empty() && t.chars().all(|c| !is_ident_char(c) && !c.is_whitespace());
	let (mut variants, mut from, mut sel_idx) = (Vec::new(), 0, 0);
	while let Some(rel) = op.pattern_text[from..].find(SELECT_OPEN) {
		let sel_s = from + rel + SELECT_OPEN.len();
		let Some(cr) = op.pattern_text[sel_s..].find(SELECT_CLOSE) else {
			break;
		};
		let close = sel_s + cr;
		let (old, next) =
			(&op.pattern_text[sel_s..close], replacements.get(sel_idx).map_or("", String::as_str));
		if is_punct(old) && is_punct(next) {
			let mut chars: Vec<_> = old.chars().chain(next.chars()).collect();
			chars.sort_unstable();
			chars.dedup();
			if chars.len() == 2 {
				for len in [2, 1, 3] {
					for (l, r) in [(chars[0], chars[1]), (chars[1], chars[0])] {
						let (old_run, next_run) = (l.to_string().repeat(len), r.to_string().repeat(len));
						if old_run == old && next_run == next {
							continue;
						}
						let mut v = op.clone();
						v.pattern_text.replace_range(sel_s..close, &old_run);
						let mut next_repls = replacements.clone();
						next_repls[sel_idx] = next_run;
						v.rewrite = OperationRewrite::Inline { replacements: next_repls };
						variants.push(v);
					}
				}
			}
		}
		sel_idx += 1;
		from = close + SELECT_CLOSE.len();
	}
	variants
}

/// Reads a trailing `all` line in `*** Replace` as the every-match flag on
/// ambiguous operations only, so it replaces an error rather than another edit.
fn trailing_all_flag(op: &Operation, number: usize) -> Option<Operation> {
	let OperationRewrite::Explicit { text } = &op.rewrite else {
		return None;
	};
	let (replacement, flag) = text.trim_end().rsplit_once('\n')?;
	if op.all || !flag.trim().eq_ignore_ascii_case("all") {
		return None;
	}
	let mut every = op.clone();
	every.all = true;
	every.rewrite = OperationRewrite::Explicit { text: replacement.to_owned() };
	every.recovery_note = Some(format!(
		"Note: operation {number}'s *** Replace ended with a line `all`; it was read as the \
		 every-match flag, not text. Write *** Find all."
	));
	Some(every)
}

/// Rows where a block selector opens: first line prefixes the row, subsequent
/// lines match trimmed rows in turn (last may be a prefix).
pub(crate) fn opener_rows(content: &str, selector: &str) -> Vec<usize> {
	let mut wanted = selector.lines().map(str::trim);
	let prefix = wanted.next().unwrap_or_default();
	let cont: Vec<_> = wanted.collect();
	let lines: Vec<_> = content.lines().collect();
	(0..lines.len())
		.filter(|&row| {
			lines[row].trim_start().starts_with(prefix)
				&& cont.iter().enumerate().all(|(off, w)| {
					lines.get(row + 1 + off).is_some_and(|l| {
						let l = l.trim();
						l == *w || off + 1 == cont.len() && l.starts_with(w)
					})
				})
		})
		.collect()
}

/// Block openers are literal, case-sensitive, and line-local (no fuzzy ladder).
fn locate_block(
	content: &str,
	path: &str,
	op: &Operation,
	num: usize,
) -> Result<Candidate, EditError> {
	if SupportLang::from_path(Path::new(path)).is_none() {
		return Err(EditError::matched(format!(
			"Operation {num}: block operations need a syntax grammar, and {path} has none. Use *** \
			 Find with the block's first line, …, and its last line."
		)));
	}
	let prefix = op.pattern_text.trim();
	let mut matches = opener_rows(content, &op.pattern_text).into_iter();
	let missing = || {
		EditError::matched(format!(
			"Operation {num}: no line starts with {prefix:?} in {path}. Use *** Find for a text \
			 range."
		))
	};
	let span_at = |row: usize| {
		let line = u32::try_from(row + 1).map_err(|_| missing())?;
		standalone_block_at(content, path, line)
			.map_err(|err| EditError::matched(format!("{path}:{line}: {err}")))?
			.ok_or_else(|| {
				EditError::matched(format!(
					"Operation {num}: {path}:{line} does not open a standalone multiline syntax block. \
					 Use *** Find with its first line, …, and its last line."
				))
			})
	};
	let span = span_at(matches.next().ok_or_else(missing)?)?;
	let delete = matches!(&op.rewrite, OperationRewrite::Explicit { text } if text.is_empty());
	let (start, end) = if let Some(next) = matches.next() {
		let ambiguous = || {
			EditError::matched(format!(
				"Operation {num}: more than one line in {path} starts with {prefix:?}. Use a longer \
				 opener or *** Find with distinctive context."
			))
		};
		if !delete || matches.next().is_some() {
			return Err(ambiguous());
		}
		let other = span_at(next)?;
		if other.start < span.end
			|| !content[span.end..other.start].trim().is_empty()
			|| content[span.clone()] != content[other.clone()]
		{
			return Err(ambiguous());
		}
		(span.end, other.end)
	} else if delete {
		full_line_deletion(content, span.start, span.end)
	} else {
		(span.start, span.end)
	};
	Ok(Candidate {
		start,
		end,
		match_start: span.start,
		match_end: span.end,
		captures: Vec::new(),
		selection_spans: Vec::new(),
		tuple: Vec::new(),
		literal_gaps: false,
	})
}

fn locate_with_recovery(
	haystack: &Haystack<'_>,
	op: &Operation,
	num: usize,
	path: &str,
	exclusions: &[(usize, usize)],
) -> Result<(Operation, ParsedPattern, Vec<Candidate>), EditError> {
	let content = haystack.content;
	if op.block {
		return Ok((op.clone(), literal_pattern(&op.pattern_text, num)?, vec![locate_block(
			content, path, op, num,
		)?]));
	}
	let pattern = parse_pattern(&op.pattern_text, num)?;
	let original = match locate(haystack, &pattern, op, num, path, exclusions) {
		Ok(cands) => {
			let mut resolved = op.clone();
			if has_marker_lines(&op.source_pattern_text) {
				let norm = haystack.normalized();
				resolved.whitespace_matched =
					collect_candidates(content, norm, &pattern, MatchMode::Raw, false, false)
						.candidates
						.is_empty()
						&& !collect_candidates(
							content,
							norm,
							&pattern,
							MatchMode::Normalized,
							false,
							false,
						)
						.candidates
						.is_empty();
			}
			return Ok((resolved, pattern, cands));
		},
		Err(err) => err,
	};
	if original.to_string().contains(" is ambiguous: ")
		&& let Some(every) = trailing_all_flag(op, num)
		&& let Ok(cands) = locate(haystack, &pattern, &every, num, path, exclusions)
	{
		return Ok((every, pattern, cands));
	}
	for cand in recover_pattern_candidates(
		&op.pattern_text,
		matches!(op.rewrite, OperationRewrite::Inline { .. }),
	) {
		let Ok(pat) = parse_pattern(&cand, num) else {
			continue;
		};
		let mut rec = op.clone();
		rec.pattern_text = cand;
		if let Ok(cands) = locate(haystack, &pat, &rec, num, path, exclusions) {
			return Ok((rec, pat, cands));
		}
	}
	for mut var in punctuation_pair_variants(op) {
		let Ok(pat) = parse_pattern(&var.pattern_text, num) else {
			continue;
		};
		let Ok(cands) = locate(haystack, &pat, &var, num, path, exclusions) else {
			continue;
		};
		let partial_run = cands.iter().any(|c| {
			c.selection_spans.iter().any(|&(s, e)| {
				s < e && {
					let ch = content[s..].chars().next().expect("selected character");
					content[..s].ends_with(ch) || content[e..].starts_with(ch)
				}
			})
		});
		if !partial_run {
			var.recovery_note = Some(format!(
				"Note: operation {num}'s punctuation selection was garbled by its own marker glyphs \
				 and was resolved against the file. Include a neighboring character next time (e.g. \
				 i{SELECT_OPEN}++){SELECT_DIVIDER}--){SELECT_CLOSE})."
			));
			return Ok((var, pat, cands));
		}
	}
	Err(original)
}

fn duplicate_collapse_span(
	haystack: &Haystack<'_>,
	cand: &Candidate,
	replacement: &str,
) -> Option<(usize, usize)> {
	const MIN_OVERLAP: usize = 8;
	let rewrite = normalize_text(replacement).text;
	if !(MIN_OVERLAP..=5000).contains(&rewrite.len()) {
		return None;
	}
	let (content, norm) = (haystack.content, haystack.normalized());
	let (ms, me) = (norm.index_at(cand.start), norm.index_at(cand.end));
	for ov in (MIN_OVERLAP..=rewrite.len().min(ms)).rev() {
		if norm
			.text
			.get(ms - ov..ms)
			.is_some_and(|p| rewrite.starts_with(p))
		{
			let mut start = norm.start_at(ms - ov, cand.start);
			let ls = line_start(content, start);
			if is_hws(&content[ls..start]) {
				start = ls;
			}
			return Some((start, cand.end));
		}
	}
	for ov in (MIN_OVERLAP..=rewrite.len().min(norm.text.len().saturating_sub(me))).rev() {
		if norm
			.text
			.get(me..me + ov)
			.is_some_and(|s| rewrite.ends_with(s))
		{
			let mut end = norm.end_at(me + ov, cand.end);
			let le = line_end(content, end);
			if is_hws(&content[end..le]) {
				end = le;
			}
			return Some((cand.start, end));
		}
	}
	None
}

fn resolve_references(rewrite: &str, removed: &[Option<String>]) -> Result<String, EditError> {
	let mut lines = Vec::new();
	for line in rewrite.split('\n') {
		if let Some(num) = line
			.trim()
			.strip_prefix('»')
			.and_then(|v| v.parse::<usize>().ok())
		{
			let Some(Some(val)) = removed.get(num.saturating_sub(1)) else {
				return Err(EditError::matched(format!(
					"»{num} must reference an earlier deletion operation."
				)));
			};
			lines.push(val.as_str());
		} else {
			lines.push(line);
		}
	}
	Ok(lines.join("\n"))
}

/// Records one apply's no-op in the store at most once so a payload never
/// counts as a repeat of itself. Previews only peek the count.
struct NoopTally<'a> {
	store:     &'a EditStore,
	canonical: &'a Location,
	payload:   u64,
	pass:      ApplyPass,
	recorded:  OnceCell<(u32, bool)>,
}

impl<'a> NoopTally<'a> {
	const fn new(
		store: &'a EditStore,
		canonical: &'a Location,
		payload: u64,
		pass: ApplyPass,
	) -> Self {
		Self { store, canonical, payload, pass, recorded: OnceCell::new() }
	}

	fn record(&self) -> (u32, bool) {
		*self.recorded.get_or_init(|| {
			if self.pass == ApplyPass::Stage {
				self.store.record_noop(self.canonical, self.payload)
			} else {
				self.store.peek_noop(self.canonical, self.payload)
			}
		})
	}
}

fn no_op_error(
	path: &str,
	noop: &NoopTally<'_>,
	op: Option<usize>,
	preview: Option<(&str, usize)>,
	matches: Option<usize>,
	hint: Option<&str>,
) -> EditError {
	let (count, escalated) = noop.record();
	let base = if escalated {
		format!(
			"STOP: identical no-op repeated {count} times for {path}. Re-read current code and send \
			 a changed payload, or move on."
		)
	} else if let Some(op) = op {
		match matches {
			Some(m) => format!(
				"Operation {op} (all) matched {m} occurrences but all make no change to {path}."
			),
			None => format!("Operation {op} makes no change to {path}."),
		}
	} else {
		format!("Edits to {path} made no change.")
	};
	let grounding = preview
		.filter(|_| !noop.pass.streaming())
		.map_or_default(|(c, off)| {
			format!(
				"\nYour rewrite normalized to text identical to these lines. Indentation-only changes \
				 are applied verbatim; adjust the authored *** Replace if another whitespace change \
				 was intended.\nCurrent file content near the closest match (no re-read needed):\n{}",
				numbered_preview(c, off)
			)
		});
	let hint = hint.map_or_default(|h| format!("\n{h}"));
	EditError::rejected(Rejection::NoChange, format!("{base}{grounding}{hint}"))
}

fn reconcile_overlap(
	content: &str,
	left: &PlannedEdit,
	right: &PlannedEdit,
	absorb: bool,
) -> Option<PlannedEdit> {
	let (start, end) = (left.start.min(right.start), left.end.max(right.end));
	let container = |outer: &PlannedEdit, inner: &PlannedEdit| {
		(outer.replacement.is_empty()
			&& !inner.replacement.is_empty()
			&& inner.start >= outer.start
			&& inner.end <= outer.end)
			.then(|| PlannedEdit {
				start:            outer.start,
				end:              outer.end,
				replacement:      if content.as_bytes().get(outer.end.wrapping_sub(1)) == Some(&b'\n')
					&& !inner.replacement.ends_with('\n')
				{
					format!("{}\n", inner.replacement)
				} else {
					inner.replacement.clone()
				},
				operation_number: inner.operation_number,
			})
	};
	if absorb && let Some(res) = container(left, right).or_else(|| container(right, left)) {
		return Some(res);
	}
	let project = |e: &PlannedEdit| {
		format!("{}{}{}", &content[start..e.start], e.replacement, &content[e.end..end])
	};
	let left_proj = project(left);
	(left_proj == project(right)).then_some(PlannedEdit {
		start,
		end,
		replacement: left_proj,
		operation_number: left.operation_number,
	})
}

fn insertion_offset(content: &str, cand: &Candidate, at: Placement) -> usize {
	match at {
		Placement::Before => line_start(content, cand.match_start),
		Placement::After if cand.match_end > 0 && content.as_bytes()[cand.match_end - 1] == b'\n' => {
			cand.match_end - 1
		},
		Placement::After => line_end(content, cand.match_end),
	}
}

fn frame_paste(
	content: &str,
	offset: usize,
	moved: &str,
	at: Placement,
	paragraph: bool,
) -> String {
	let above = content[..offset].lines().next_back();
	let below = content[offset..]
		.lines()
		.nth(usize::from(at == Placement::After));
	let gap = |ok: bool| if ok { "\n" } else { "" };
	let apart_above = paragraph
		&& above.is_some_and(|l| !l.trim().is_empty() && !l.trim_end().ends_with(['(', '[', '{']));
	let apart_below = paragraph
		&& below
			.is_some_and(|l| !l.trim().is_empty() && !l.trim_start().starts_with([')', ']', '}']));
	match at {
		Placement::Before => format!("{}{moved}\n{}", gap(apart_above), gap(apart_below)),
		Placement::After => format!("\n{}{moved}{}", gap(apart_above), gap(apart_below)),
	}
}

#[derive(Default)]
struct Plan {
	edits:      Vec<PlannedEdit>,
	notes:      Vec<(usize, String)>,
	deletions:  BTreeMap<usize, String>,
	last_match: usize,
	rejected:   Vec<(usize, EditError)>,
	applied:    Vec<(usize, String)>,
}

fn already_applied(
	haystack: &Haystack<'_>,
	op: &Operation,
	num: usize,
	path: &str,
) -> Option<String> {
	let OperationRewrite::Explicit { text } = &op.rewrite else {
		return None;
	};
	if op.block
		|| op.all
		|| op.desired_state
		|| has_marker_lines(&op.source_pattern_text)
		|| [GAP, SELECT_OPEN, SELECT_DIVIDER, SELECT_CLOSE]
			.iter()
			.any(|m| text.contains(m) || op.pattern_text.contains(m))
	{
		return None;
	}
	let norm = haystack.normalized();
	let (repl, find) = (normalize_text(text).text, normalize_text(&op.pattern_text).text);
	if repl.len() < 12
		|| !visible_identifier(&repl)
		|| find.contains(&repl)
		|| !exact_occurrences(&norm.text, &find).is_empty()
	{
		return None;
	}
	let [only] = exact_occurrences(&norm.text, &repl)[..] else {
		return None;
	};
	let line = line_number_at(haystack.content, norm.start_at(only.start, 0));
	Some(format!(
		"Operation {num} is already applied: its *** Find text is not in {path}, and its *** \
		 Replace text is, at line {line}. Nothing changed for it."
	))
}

struct OpEnv<'a, 'h, 'n> {
	haystack: &'a Haystack<'h>,
	ops:      &'a [Operation],
	removed:  &'a mut [Option<String>],
	path:     &'a str,
	noop:     &'a NoopTally<'n>,
	plan:     &'a mut Plan,
}

fn plan_operations(
	content: &str,
	ops: &[Operation],
	indices: &[usize],
	removed: &mut [Option<String>],
	path: &str,
	noop: &NoopTally<'_>,
) -> Plan {
	let haystack = Haystack::new(content, noop.pass.streaming());
	let mut plan = Plan::default();
	let (mut queue, mut retried, mut cursor) = (indices.to_vec(), HashSet::new(), 0);
	while cursor < queue.len() {
		let index = queue[cursor];
		cursor += 1;
		let number = index + 1;
		if matches!(ops[index].rewrite, OperationRewrite::Cut) {
			continue;
		}
		let exclusions: Vec<_> = if retried.contains(&index) {
			plan.edits.iter().map(|e| (e.start, e.end)).collect()
		} else {
			Vec::new()
		};
		let (op, pattern, cands) =
			match locate_with_recovery(&haystack, &ops[index], number, path, &exclusions) {
				Ok(v) => v,
				Err(err)
					if !retried.contains(&index) && err.to_string().contains(" is ambiguous: ") =>
				{
					retried.insert(index);
					queue.push(index);
					continue;
				},
				Err(err) => {
					match already_applied(&haystack, &ops[index], number, path) {
						Some(msg) => plan.applied.push((number, msg)),
						None => plan.rejected.push((number, err)),
					}
					continue;
				},
			};
		let (edits, notes, last_match) = (plan.edits.len(), plan.notes.len(), plan.last_match);
		if let Some(note) = &op.recovery_note {
			plan.notes.push((number, note.clone()));
		}
		let mut env =
			OpEnv { haystack: &haystack, ops, removed: &mut *removed, path, noop, plan: &mut plan };
		if let Err(err) = plan_operation(&mut env, index, &op, &pattern, cands) {
			plan.edits.truncate(edits);
			plan.notes.truncate(notes);
			plan.last_match = last_match;
			plan.deletions.remove(&number);
			removed[index] = None;
			plan.rejected.push((number, err));
		}
	}
	plan
}

fn plan_operation(
	env: &mut OpEnv<'_, '_, '_>,
	index: usize,
	op: &Operation,
	pattern: &ParsedPattern,
	mut cands: Vec<Candidate>,
) -> Result<(), EditError> {
	let (content, number) = (env.haystack.content, index + 1);
	if op.whitespace_matched {
		env.plan.notes.push((
			number,
			format!(
				"Note: operation {number}'s *** Find differed from the file in whitespace only and \
				 was matched leniently. Inserted lines are written exactly as authored — verify their \
				 indentation."
			),
		));
	}
	if op.all {
		cands.sort_by_key(|c| std::cmp::Reverse(c.start));
	}
	let push_edit = |plan: &mut Plan, start, end, replacement| {
		plan
			.edits
			.push(PlannedEdit { start, end, replacement, operation_number: number });
	};
	let noop_at = |env: &OpEnv<'_, '_, '_>, off, all_matches, hint| {
		no_op_error(env.path, env.noop, Some(number), Some((content, off)), all_matches, hint)
	};
	match &op.rewrite {
		OperationRewrite::Cut => env.plan.last_match = cands[0].match_start,
		OperationRewrite::Paste { cut, at } => {
			let anchor = &cands[0];
			let (_, _, located) =
				locate_with_recovery(env.haystack, &env.ops[*cut - 1], *cut, env.path, &[])?;
			let (lines_start, lines_end) = (
				insertion_offset(content, &located[0], Placement::Before),
				insertion_offset(content, &located[0], Placement::After),
			);
			let (start, end) = full_line_deletion(content, lines_start, lines_end);
			let paragraph = start < lines_start || end > (lines_end + 1).min(content.len());
			let offset = insertion_offset(content, anchor, *at);
			if (anchor.match_start < lines_end && lines_start < anchor.match_end)
				|| (offset > start && offset < end)
			{
				return Err(EditError::matched(format!(
					"Operation {number}: the {} anchor lies inside the block operation {cut} cuts. \
					 Anchor on a line outside that block.",
					at.paste_header()
				)));
			}
			push_edit(env.plan, start, end, String::new());
			push_edit(
				env.plan,
				offset,
				offset,
				frame_paste(content, offset, &content[lines_start..lines_end], *at, paragraph),
			);
			env.plan.last_match = anchor.match_start;
		},
		OperationRewrite::Insert { text, at } => {
			let body = text.strip_suffix('\n').unwrap_or(text);
			let replacement = match at {
				Placement::Before => format!("{body}\n"),
				Placement::After => format!("\n{body}"),
			};
			for c in &cands {
				let off = insertion_offset(content, c, *at);
				push_edit(env.plan, off, off, replacement.clone());
				env.plan.last_match = c.match_start;
			}
		},
		OperationRewrite::Inline { replacements } => {
			let repls = replacements
				.iter()
				.map(|r| resolve_references(r, env.removed))
				.collect::<Result<Vec<_>, _>>()?;
			if pattern.selection_pairs.len() != repls.len() {
				return Err(EditError::matched(format!(
					"Operation {number} inline replacements do not align with its selections."
				)));
			}
			let mut changes = 0;
			for c in &cands {
				let mut sels: Vec<_> = c.selection_spans.iter().copied().enumerate().collect();
				sels.sort_by_key(|(_, (s, _))| std::cmp::Reverse(*s));
				for (si, span) in sels {
					let pair = &pattern.selection_pairs[si];
					let ((s, e), repl, deleted) = prepare_inline(
						content,
						span,
						pair,
						&c.captures,
						&repls[si],
						selection_edges(pattern, c, pair),
						number,
						op.whitespace_matched,
					)?;
					if content[s..e] == repl {
						continue;
					}
					if cands.len() == 1
						&& pattern.selection_pairs.len() == 1
						&& let Some(del) = deleted
					{
						env.removed[index] = Some(del);
					}
					push_edit(env.plan, s, e, repl);
					changes += 1;
				}
				env.plan.last_match = c.match_start;
			}
			if changes == 0 {
				return Err(noop_at(
					env,
					cands[0].match_start,
					op.all.then_some(cands.len()),
					Some(
						"The stated text equals the current text and never changes the file. Restate \
						 the edit with the actual change; do not drop the operation.",
					),
				));
			}
		},
		OperationRewrite::Explicit { text } if op.block => {
			let (start, end) = (cands[0].start, cands[0].end);
			if &content[start..end] == text {
				return Err(noop_at(env, start, None, None));
			}
			push_edit(env.plan, start, end, text.clone());
			env.plan.last_match = start;
		},
		OperationRewrite::Explicit { text } => {
			let resolved = resolve_references(text, env.removed)?;
			let base = if resolved.trim().is_empty() {
				if pattern.insertion {
					"\n".to_owned()
				} else {
					String::new()
				}
			} else {
				resolved
			};
			if pattern.selection_ranges.len() > 1 {
				let has_gaps = pattern
					.tokens
					.iter()
					.any(|t| matches!(t, PatternToken::Gap { .. }));
				if let Some(segs) =
					positional_rewrite_segments(&base, pattern.selection_ranges.len(), has_gaps)
				{
					let mut changes = 0;
					for c in &cands {
						for ((s, e), r) in c.selection_spans.iter().copied().zip(&segs).rev() {
							if content[s..e] != *r {
								push_edit(env.plan, s, e, r.clone());
								changes += 1;
							}
						}
						env.plan.last_match = c.match_start;
					}
					return if changes == 0 {
						Err(noop_at(env, cands[0].match_start, op.all.then_some(cands.len()), None))
					} else {
						Ok(())
					};
				}
				if !cands
					.iter()
					.all(|c| rewrite_proves_whole_span(content, c, &base))
				{
					let one_line = base.split_whitespace().collect::<Vec<_>>().join(" ");
					let repeated = vec![one_line; pattern.selection_ranges.len()];
					let header = find_opener(env.path, op.all);
					return Err(EditError::matched(
						[
							format!(
								"Operation {number} has {} selections, but *** Replace proves neither \
								 positional substitution nor whole-span replacement.",
								pattern.selection_ranges.len()
							),
							"Copy-ready per-selection interpretation:".to_owned(),
							format!("{header}\n{}\n*** Replace\n{}", op.pattern_text, repeated.join("\n")),
							"Copy-ready whole-span interpretation:".to_owned(),
							format!(
								"{header}\n{}\n*** Replace\n{}",
								op.pattern_text,
								rewrite_selection_spans(content, &cands[0], &repeated)
							),
						]
						.join("\n"),
					));
				}
			}
			let mut changes = 0;
			for located in &cands {
				let mut c = located.clone();
				if c.start == c.end && op.whitespace_matched && pattern.line_insertion {
					let snapped = snap_line_insertion_offset(content, c.start, !base.starts_with('\n'));
					(c.start, c.end) = (snapped, snapped);
				}
				let rewrite = if pattern.line_insertion {
					frame_line_insertion(content, c.start, &base, false)
				} else {
					base.clone()
				};
				// Replace leading indentation too when Find started after indent
				// and Replace is indented.
				if c.start == c.match_start
					&& rewrite.starts_with([' ', '\t'])
					&& !op.pattern_text.starts_with([' ', '\t'])
					&& !pattern.edge_gaps.leading
					&& pattern.selection_pairs.is_empty()
				{
					let ls = line_start(content, c.start);
					if is_hws(&content[ls..c.start]) {
						(c.start, c.match_start) = (ls, ls);
					}
				}
				let rendered = render_rewrite(
					&rewrite,
					if c.captures.is_empty() {
						&[]
					} else {
						&pattern.selected_capture_indices
					},
					&c.captures,
					if c.literal_gaps {
						EdgeGaps::default()
					} else {
						pattern.edge_gaps
					},
					number,
				)?;
				let repl = align_boundary_echoes(content, &c, &rendered);
				let deleted = repl.is_empty().then(|| content[c.start..c.end].to_owned());
				if let Some(del) = &deleted {
					(c.start, c.end) = full_line_deletion(content, c.start, c.end);
					if cands.len() == 1 {
						env.removed[index] = Some(del.clone());
					}
					let lines = del.lines().filter(|l| !l.trim().is_empty()).count();
					let note = if op.assumed_deletion {
						format!(
							"Note: operation {number} had no *** Replace and was applied as a move \
							 deletion (a later operation re-emits its block)."
						)
					} else {
						format!(
							"Note: operation {number} deleted {lines} line(s); an empty *** Replace \
							 means deletion — resend with the final text if you meant to replace."
						)
					};
					env.plan.deletions.insert(number, note);
				}
				env.plan.last_match = c.match_start;
				let same = content[c.start..c.end] == repl
					|| op.desired_state
						&& normalize_text(&repl).text == normalize_text(&content[c.start..c.end]).text;
				if same {
					if op.all {
						continue;
					}
					if let Some((s, e)) = duplicate_collapse_span(env.haystack, &c, &repl) {
						push_edit(env.plan, s, e, repl);
						changes += 1;
					} else if op.desired_state {
						env.plan.notes.push((
							number,
							format!(
								"Note: operation {number} already matches the file; no change was needed \
								 there."
							),
						));
						changes += 1;
					} else {
						return Err(noop_at(env, c.match_start, None, None));
					}
				} else {
					push_edit(env.plan, c.start, c.end, repl);
					changes += 1;
				}
			}
			if op.all && changes == 0 {
				return Err(noop_at(env, cands[0].match_start, Some(cands.len()), None));
			}
		},
	}
	Ok(())
}

fn merge_edits<'a>(
	content: &str,
	edits: &'a [PlannedEdit],
	deferred: &BTreeMap<usize, usize>,
) -> Result<Vec<Cow<'a, PlannedEdit>>, (usize, usize)> {
	let mut planned = HashMap::<usize, usize>::new();
	for edit in edits {
		*planned.entry(edit.operation_number).or_default() += 1;
	}
	let mut merged: Vec<Cow<'a, PlannedEdit>> = Vec::new();
	for cur in edits
		.iter()
		.filter(|e| !deferred.contains_key(&e.operation_number))
	{
		let Some(prev) = merged.last_mut() else {
			merged.push(Cow::Borrowed(cur));
			continue;
		};
		let overlaps = cur.start < prev.end
			|| cur.start == prev.start && cur.end == cur.start && prev.end == prev.start;
		if !overlaps {
			merged.push(Cow::Borrowed(cur));
			continue;
		}
		let absorb = planned[&prev.operation_number] == 1 && planned[&cur.operation_number] == 1;
		if let Some(reconciled) = reconcile_overlap(content, prev, cur, absorb) {
			*prev = Cow::Owned(reconciled);
		} else if prev.operation_number != cur.operation_number {
			let (l, r) = (prev.operation_number, cur.operation_number);
			return Err((l.min(r), l.max(r)));
		}
	}
	Ok(merged)
}

pub(super) fn remessage(error: EditError, rewrite: impl FnOnce(String) -> String) -> EditError {
	let reason = match &error {
		EditError::Rejected { reason, .. } => Some(*reason),
		_ => None,
	};
	let message = rewrite(error.to_string());
	match reason {
		Some(reason) => EditError::rejected(reason, message),
		None => EditError::matched(message),
	}
}

pub(super) fn join_failures(failures: impl IntoIterator<Item = EditError>) -> Option<EditError> {
	let mut failures = failures.into_iter();
	let first = failures.next()?;
	let mut messages = vec![first.to_string()];
	for f in failures {
		let msg = f.to_string();
		if !messages.contains(&msg) {
			messages.push(msg);
		}
	}
	Some(remessage(first, |_| messages.join("\n\n")))
}

const RESTATED_FIND: &str = "Its *** Replace repeats its *** Find exactly, so it was not located. \
                             To add lines next to that text, use *** Insert After or *** Insert \
                             Before with only the new lines; otherwise drop the operation.";

fn restates_find(op: &Operation) -> bool {
	let OperationRewrite::Explicit { text } = &op.rewrite else {
		return false;
	};
	!op.block
		&& !op.desired_state
		&& !op.assumed_deletion
		&& op.recovery_note.is_none()
		&& !text.trim().is_empty()
		&& *text == op.pattern_text
		&& op.pattern_text == op.source_pattern_text
		&& !has_marker_lines(&op.source_pattern_text)
		&& ![GAP, SELECT_OPEN, SELECT_DIVIDER, SELECT_CLOSE]
			.iter()
			.any(|m| text.contains(m))
}

#[derive(Debug)]
pub enum Applied {
	Changed { text: String, rejected: Option<EditError> },
	Unchanged(EditError),
}

fn apply_operations(
	content: &str,
	input: &str,
	ctx: &mut ApplyContext<'_>,
) -> Result<Applied, EditError> {
	let ParsedSection { operations, rejected: unparsed, notes: parse_notes } =
		parse_section(input, content, ctx.path, ctx.pass.streaming())?;
	let noop = NoopTally::new(ctx.store, ctx.canonical, payload_hash(input), ctx.pass);
	let overlap_note = |later: usize, earlier: usize| {
		format!(
			"Note: operation {later} overlaps operation {earlier}, so it was located in the file as \
			 operation {earlier} left it."
		)
	};
	let (mut removed, mut text, mut notes, mut deletions) =
		(vec![None; operations.len()], content.to_owned(), Vec::new(), BTreeMap::new());
	let mut rejected: BTreeMap<_, _> = unparsed.into_iter().collect();
	let mut already = BTreeMap::new();
	for (i, op) in operations.iter().enumerate() {
		if !rejected.contains_key(&(i + 1)) && restates_find(op) {
			let at = content.find(&op.pattern_text).map(|off| (content, off));
			rejected.insert(
				i + 1,
				no_op_error(ctx.path, &noop, Some(i + 1), at, None, Some(RESTATED_FIND)),
			);
		}
	}
	let settled: HashSet<_> = rejected.keys().copied().collect();
	let mut last_match = None;
	let mut pending: Vec<_> = (0..operations.len())
		.filter(|i| !settled.contains(&(i + 1)))
		.collect();
	let mut overlapped = BTreeMap::<usize, usize>::new();
	while !pending.is_empty() {
		let mut plan = plan_operations(&text, &operations, &pending, &mut removed, ctx.path, &noop);
		for (num, err) in plan.rejected.drain(..) {
			let err = match overlapped.get(&num) {
				Some(&earlier) => remessage(err, |m| format!("{}\n{m}", overlap_note(num, earlier))),
				None => err,
			};
			rejected.insert(num, err);
		}
		already.extend(plan.applied.drain(..));
		last_match.get_or_insert(plan.last_match);
		plan.edits.sort_by_key(|e| (e.start, e.end));
		let mut deferred = BTreeMap::new();
		let merged = loop {
			match merge_edits(&text, &plan.edits, &deferred) {
				Ok(m) => break m,
				Err((earlier, later)) => {
					deferred.insert(later, earlier);
				},
			}
		};
		for edit in merged.iter().rev() {
			text.replace_range(edit.start..edit.end, &edit.replacement);
		}
		let applied = |n: &usize| !deferred.contains_key(n);
		notes.extend(plan.notes.into_iter().filter(|(n, _)| applied(n)));
		deletions.extend(plan.deletions.into_iter().filter(|(n, _)| applied(n)));
		notes.extend(
			overlapped
				.iter()
				.filter(|(l, _)| applied(l))
				.map(|(&l, &e)| (l, overlap_note(l, e))),
		);
		pending = deferred.keys().map(|n| n - 1).collect();
		overlapped = deferred;
	}
	if text == content {
		for (num, msg) in already {
			rejected.insert(num, EditError::rejected(Rejection::NoChange, msg));
		}
		let error = join_failures(rejected.into_values()).unwrap_or_else(|| {
			no_op_error(
				ctx.path,
				&noop,
				None,
				Some((content, last_match.unwrap_or_default())),
				None,
				None,
			)
		});
		return Ok(Applied::Unchanged(error));
	}
	if ctx.pass != ApplyPass::Stage {
		return Ok(Applied::Changed { text, rejected: None });
	}
	// Re-locate failures in the final text so reports quote the file as written.
	let rejected = join_failures(rejected.into_iter().map(|(num, err)| {
		if settled.contains(&num) {
			return err;
		}
		plan_operations(&text, &operations, &[num - 1], &mut removed.clone(), ctx.path, &noop)
			.rejected
			.pop()
			.map_or(err, |(_, e)| e)
	}));
	ctx.store.reset_noop(ctx.canonical);
	ctx.notes.extend(parse_notes);
	ctx.notes.extend(notes.into_iter().map(|(_, n)| n));
	ctx.notes.extend(deletions.into_values());
	ctx.notes.extend(
		already
			.into_values()
			.map(|m| format!("Note: {}", m.replacen("Operation", "operation", 1))),
	);
	Ok(Applied::Changed { text, rejected })
}

pub fn apply_sloppy(
	content: &str,
	input: &str,
	mut ctx: ApplyContext<'_>,
) -> Result<Applied, EditError> {
	apply_operations(content, input, &mut ctx)
		.map_err(|err| remessage(err, |m| format!("{PARSE_FAILURE_NOTICE}\n{m}")))
}

pub(super) fn apply_section(content: &str, input: &str, mut ctx: ApplyContext<'_>) -> Applied {
	apply_operations(content, input, &mut ctx).unwrap_or_else(Applied::Unchanged)
}
