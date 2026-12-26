//! Text/sequence matching primitives shared by `replace`, `patch`, and
//! `sloppy`.

use std::{cell::OnceCell, collections::HashMap};

use xutf::{Text, UnitSet, Utf8};

use crate::{
	error::EditError,
	text::{
		adjust_indentation, count_leading_whitespace, is_non_empty_line, js_trim, js_trim_end,
		js_trim_start, normalize_for_fuzzy, normalize_to_lf, normalize_unicode, utf16_len,
	},
};

pub const DEFAULT_FUZZY_THRESHOLD: f64 = 0.95;
pub const SEQUENCE_FUZZY_THRESHOLD: f64 = 0.92;
pub const FALLBACK_THRESHOLD: f64 = 0.8;
pub const CONTEXT_FUZZY_THRESHOLD: f64 = 0.8;
pub const PARTIAL_MATCH_MIN_LENGTH: usize = 6;
pub const PARTIAL_MATCH_MIN_RATIO: f64 = 0.3;
pub const OCCURRENCE_PREVIEW_CONTEXT: usize = 5;
pub const OCCURRENCE_PREVIEW_MAX_LEN: usize = 80;
pub const MAX_RECORDED_MATCHES: usize = 5;
pub const DOMINANT_FUZZY_MIN_CONFIDENCE: f64 = 0.97;
pub const DOMINANT_FUZZY_DELTA: f64 = 0.08;
pub const CHARACTER_MATCH_THRESHOLD: f64 = 0.92;

/// A located block of text.
#[derive(Debug, Clone, PartialEq)]
pub struct FuzzyMatch {
	pub actual_text: String,
	pub start_index: usize,
	pub start_line:  u32,
	pub confidence:  f64,
}

/// Outcome of [`find_match`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MatchOutcome {
	pub matched:             Option<FuzzyMatch>,
	pub closest:             Option<FuzzyMatch>,
	pub occurrences:         Option<usize>,
	pub occurrence_lines:    Option<Vec<u32>>,
	pub occurrence_previews: Option<Vec<String>>,
	pub fuzzy_matches:       Option<usize>,
	pub dominant_fuzzy:      Option<bool>,
}

/// A byte range excluded from matching.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExcludedRange {
	pub start_index: usize,
	pub end_index:   usize,
}

/// Knobs for [`find_match`].
#[derive(Debug, Clone, Default)]
pub struct FindMatchOptions<'a> {
	pub allow_fuzzy:     bool,
	pub threshold:       Option<f64>,
	pub excluded_ranges: &'a [ExcludedRange],
}

/// Strategy which located a line sequence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SequenceMatchStrategy {
	Exact,
	TrimTrailing,
	Trim,
	CommentPrefix,
	Unicode,
	Prefix,
	Substring,
	Fuzzy,
	FuzzyDominant,
	Character,
}

/// Result of a line-sequence search.
#[derive(Debug, Clone, PartialEq)]
pub struct SequenceSearchResult {
	pub index:         Option<usize>,
	pub confidence:    f64,
	pub match_count:   Option<usize>,
	pub match_indices: Option<Vec<usize>>,
	pub strategy:      Option<SequenceMatchStrategy>,
}

/// Strategy which located a context line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextMatchStrategy {
	Exact,
	Trim,
	Unicode,
	Prefix,
	Substring,
	Fuzzy,
}

/// Result of a context-line search.
#[derive(Debug, Clone, PartialEq)]
pub struct ContextLineResult {
	pub index:         Option<usize>,
	pub confidence:    f64,
	pub match_count:   Option<usize>,
	pub match_indices: Option<Vec<usize>>,
	pub strategy:      Option<ContextMatchStrategy>,
}

#[derive(Default)]
struct IndexedMatches {
	first:   Option<usize>,
	count:   usize,
	indices: Vec<usize>,
}

impl IndexedMatches {
	fn record(&mut self, index: usize) {
		self.first.get_or_insert(index);
		self.count += 1;
		if self.indices.len() < MAX_RECORDED_MATCHES {
			self.indices.push(index);
		}
	}

	fn collect(start: usize, end: usize, mut pred: impl FnMut(usize) -> bool) -> Self {
		let mut out = Self::default();
		for i in start..=end {
			if pred(i) {
				out.record(i);
			}
		}
		out
	}
}

const fn no_seq(confidence: f64, match_count: Option<usize>) -> SequenceSearchResult {
	SequenceSearchResult {
		index: None,
		confidence,
		match_count,
		match_indices: None,
		strategy: None,
	}
}

const fn no_ctx(confidence: f64) -> ContextLineResult {
	ContextLineResult {
		index: None,
		confidence,
		match_count: None,
		match_indices: None,
		strategy: None,
	}
}

pub(crate) fn trim_common<'a, T: PartialEq>(a: &'a [T], b: &'a [T]) -> (&'a [T], &'a [T]) {
	let p = a.iter().zip(b).take_while(|(x, y)| x == y).count();
	let (a, b) = (&a[p..], &b[p..]);
	let s = a
		.iter()
		.rev()
		.zip(b.iter().rev())
		.take_while(|(x, y)| x == y)
		.count();
	(&a[..a.len() - s], &b[..b.len() - s])
}

fn edit_distance_within<T: PartialEq + Copy>(a: &[T], b: &[T], max: usize) -> Option<usize> {
	if a == b {
		return Some(0);
	}
	let (a, b) = trim_common(a, b);
	let (longer, shorter) = if a.len() >= b.len() { (a, b) } else { (b, a) };
	let (rows, cols) = (longer.len(), shorter.len());
	if rows - cols > max {
		return None;
	}
	if cols == 0 {
		return Some(rows);
	}
	// Cap before adding 1 so `max == usize::MAX` cannot overflow.
	let max = max.min(rows);
	let over = max + 1;
	let mut prev: Vec<usize> = (0..=cols).map(|c| c.min(over)).collect();
	let mut curr = vec![over; cols + 1];
	for row in 1..=rows {
		let (low, high) = (row.saturating_sub(max).max(1), (row + max).min(cols));
		curr[0] = row.min(over);
		if low > 1 {
			curr[low - 1] = over;
		}
		let (mut row_min, ch) = (curr[0], longer[row - 1]);
		for col in low..=high {
			let sub = prev[col - 1] + usize::from(ch != shorter[col - 1]);
			let val = sub.min(prev[col] + 1).min(curr[col - 1] + 1).min(over);
			curr[col] = val;
			row_min = row_min.min(val);
		}
		if high < cols {
			curr[high + 1] = over;
		}
		if row_min > max {
			return None;
		}
		std::mem::swap(&mut prev, &mut curr);
	}
	(prev[cols] <= max).then_some(prev[cols])
}

fn dist_and_max(a: &str, b: &str) -> (usize, usize) {
	if a.is_ascii() && b.is_ascii() {
		return (
			edit_distance_within(a.as_bytes(), b.as_bytes(), usize::MAX).unwrap(),
			a.len().max(b.len()),
		);
	}
	let (ac, bc): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
	(edit_distance_within(&ac, &bc, usize::MAX).unwrap(), ac.len().max(bc.len()))
}

/// Levenshtein edit distance over Unicode scalar values (not UTF-16 code
/// units).
pub fn levenshtein_distance(a: &str, b: &str) -> usize {
	if a == b {
		return 0;
	}
	if a.is_empty() {
		return b.chars().count();
	}
	if b.is_empty() {
		return a.chars().count();
	}
	dist_and_max(a, b).0
}

/// Banded [`levenshtein_distance`] over pre-collected chars, or `None` above
/// `max`.
pub fn levenshtein_within(a: &[char], b: &[char], max: usize) -> Option<usize> {
	edit_distance_within(a, b, max)
}

/// Myers/Hyyrö bit-parallel Levenshtein distance from one fixed pattern to many
/// texts.
pub struct PatternDistance {
	len:      usize,
	words:    usize,
	ascii:    Vec<u64>,
	other:    HashMap<char, Vec<u64>>,
	zeros:    Vec<u64>,
	last_bit: u64,
}

impl PatternDistance {
	pub fn new(pattern: &[char]) -> Self {
		let len = pattern.len();
		let words = len.div_ceil(64).max(1);
		let (mut ascii, mut other) = (vec![0; 128 * words], HashMap::<char, Vec<u64>>::new());
		for (row, &ch) in pattern.iter().enumerate() {
			let (word, bit) = (row / 64, 1u64 << (row % 64));
			if ch.is_ascii() {
				ascii[ch as usize * words + word] |= bit;
			} else {
				other.entry(ch).or_insert_with(|| vec![0; words])[word] |= bit;
			}
		}
		Self {
			len,
			words,
			ascii,
			other,
			zeros: vec![0; words],
			last_bit: 1u64 << (len.saturating_sub(1) % 64),
		}
	}

	/// Edit distance between the pattern and `text`.
	pub fn distance(&self, text: &[char]) -> usize {
		if self.len == 0 {
			return text.len();
		}
		let (words, mut pos, mut neg, mut score) =
			(self.words, vec![!0u64; self.words], vec![0u64; self.words], self.len);
		for &ch in text {
			let masks = if ch.is_ascii() {
				&self.ascii[ch as usize * words..][..words]
			} else {
				self.other.get(&ch).map_or(&self.zeros[..], Vec::as_slice)
			};
			let (mut carry_p, mut carry_n) = (true, false);
			for word in 0..words {
				let (vp, vn) = (pos[word], neg[word]);
				let mut eq = masks[word];
				let v = eq | vn;
				if carry_n {
					eq |= 1;
				}
				let xh = ((eq & vp).wrapping_add(vp) ^ vp) | eq;
				let (mut hp, mut hn) = (vn | !(xh | vp), vp & xh);
				let high = if word + 1 == words {
					self.last_bit
				} else {
					1 << 63
				};
				let (out_p, out_n) = (hp & high != 0, hn & high != 0);
				hp = (hp << 1) | u64::from(carry_p);
				hn = (hn << 1) | u64::from(carry_n);
				pos[word] = hn | !(v | hp);
				neg[word] = hp & v;
				(carry_p, carry_n) = (out_p, out_n);
			}
			score = if carry_p {
				score + 1
			} else if carry_n {
				score - 1
			} else {
				score
			};
		}
		score
	}
}

/// Similarity in `[0, 1]`: `1 - distance / max_len`.
pub fn similarity(a: &str, b: &str) -> f64 {
	if a == b {
		return 1.0;
	}
	if a.is_empty() || b.is_empty() {
		return 0.0;
	}
	let (dist, max_len) = dist_and_max(a, b);
	1.0 - dist as f64 / max_len as f64
}

pub(crate) fn splice(content: &str, start: usize, end: usize, replacement: &str) -> String {
	let mut out = String::with_capacity(content.len() - (end - start) + replacement.len());
	out.push_str(&content[..start]);
	out.push_str(replacement);
	out.push_str(&content[end..]);
	out
}

pub(crate) fn preview_window(lines: &[&str], center: usize, context: usize, utf16: bool) -> String {
	let (start, end) = (center.saturating_sub(context), lines.len().min(center + context + 1));
	lines[start..end]
		.iter()
		.enumerate()
		.map(|(off, line)| {
			let too_long = if utf16 {
				utf16_len(line)
			} else {
				line.chars().count()
			} > OCCURRENCE_PREVIEW_MAX_LEN;
			let text = if !too_long {
				(*line).to_owned()
			} else if utf16 {
				format!("{}…", &line[..line.unit_offset::<u16>(OCCURRENCE_PREVIEW_MAX_LEN - 1)])
			} else {
				let mut s: String = line.chars().take(OCCURRENCE_PREVIEW_MAX_LEN - 1).collect();
				s.push('…');
				s
			};
			format!("  {} | {text}", start + off + 1)
		})
		.collect::<Vec<_>>()
		.join("\n")
}

fn for_each_match(haystack: &str, needle: &str, mut f: impl FnMut(usize) -> bool) {
	if haystack.len() < 64 {
		for (i, _) in haystack.match_indices(needle) {
			if !f(i) {
				break;
			}
		}
	} else {
		for i in xutf::find_iter::<Utf8>(haystack.as_bytes(), needle.as_bytes()) {
			if !f(i) {
				break;
			}
		}
	}
}

fn overlaps_excluded(start: usize, end: usize, ranges: &[ExcludedRange]) -> bool {
	ranges
		.iter()
		.any(|r| start < r.end_index && end > r.start_index)
}

fn line_number_at(content: &str, byte_index: usize) -> u32 {
	UnitSet::new(b"\n").count::<Utf8>(&content.as_bytes()[..byte_index]) as u32 + 1
}

fn find_exact_match_outcome(
	content: &str,
	target: &str,
	excluded: &[ExcludedRange],
) -> Option<MatchOutcome> {
	let mut hits = IndexedMatches::default();
	for_each_match(content, target, |i| {
		if !overlaps_excluded(i, i + target.len(), excluded) {
			hits.record(i);
		}
		true
	});
	let first = hits.first?;
	if hits.count > 1 {
		let content_lines: Vec<&str> = content.split('\n').collect();
		let lines: Vec<u32> = hits
			.indices
			.iter()
			.map(|&i| line_number_at(content, i))
			.collect();
		let previews = lines
			.iter()
			.map(|&l| preview_window(&content_lines, l as usize - 1, OCCURRENCE_PREVIEW_CONTEXT, true))
			.collect();
		return Some(MatchOutcome {
			occurrences: Some(hits.count),
			occurrence_lines: Some(lines),
			occurrence_previews: Some(previews),
			..MatchOutcome::default()
		});
	}
	Some(MatchOutcome {
		matched: Some(FuzzyMatch {
			actual_text: target.to_owned(),
			start_index: first,
			start_line:  line_number_at(content, first),
			confidence:  1.0,
		}),
		..MatchOutcome::default()
	})
}

fn relative_indent_depths(lines: &[&str]) -> Vec<usize> {
	let indents: Vec<usize> = lines.iter().map(|l| count_leading_whitespace(l)).collect();
	let non_empty: Vec<usize> = lines
		.iter()
		.zip(&indents)
		.filter_map(|(l, &i)| is_non_empty_line(l).then_some(i))
		.collect();
	let min_indent = non_empty.iter().copied().min().unwrap_or(0);
	let unit = non_empty
		.iter()
		.filter_map(|&i| i.checked_sub(min_indent).filter(|&s| s > 0))
		.min()
		.unwrap_or(1);
	lines
		.iter()
		.zip(indents)
		.map(|(l, i)| {
			if !is_non_empty_line(l) || unit == 0 {
				0
			} else {
				((i - min_indent) as f64 / unit as f64).round() as usize
			}
		})
		.collect()
}

fn normalize_vec(lines: &[&str]) -> Vec<String> {
	lines.iter().map(|l| normalize_for_fuzzy(l)).collect()
}

fn tag_lines(raw: &[&str], norm: &[String], include_depth: bool) -> Vec<String> {
	let depths = include_depth.then(|| relative_indent_depths(raw));
	norm
		.iter()
		.enumerate()
		.map(|(i, n)| {
			depths
				.as_ref()
				.map_or_else(|| format!("|{n}"), |d| format!("{}|{n}", d[i]))
		})
		.collect()
}

fn line_offsets(lines: &[&str]) -> Vec<usize> {
	let mut offset = 0;
	lines
		.iter()
		.enumerate()
		.map(|(i, l)| {
			let start = offset;
			offset += l.len() + usize::from(i + 1 < lines.len());
			start
		})
		.collect()
}

fn update_top_two<T>(
	best: &mut Option<T>,
	best_score: &mut f64,
	second: &mut f64,
	score: f64,
	make: impl FnOnce() -> T,
) {
	if score > *best_score {
		(*second, *best_score, *best) = (*best_score, score, Some(make()));
	} else if score > *second {
		*second = score;
	}
}

const fn is_dominant(count: usize, best: f64, second: f64) -> bool {
	count > 1 && best >= DOMINANT_FUZZY_MIN_CONFIDENCE && best - second >= DOMINANT_FUZZY_DELTA
}

struct BestFuzzyMatch {
	best:   Option<FuzzyMatch>,
	count:  usize,
	second: f64,
}

fn best_fuzzy_match_core(
	content_lines: &[&str],
	target_lines: &[&str],
	content_norm: &[String],
	target_norm: &[String],
	offsets: &[usize],
	threshold: f64,
	include_depth: bool,
	excluded: &[ExcludedRange],
) -> BestFuzzyMatch {
	let target_tagged = tag_lines(target_lines, target_norm, include_depth);
	let flat = (!include_depth).then(|| tag_lines(content_lines, content_norm, false));
	let (mut best, mut best_score, mut second, mut count) = (None, -1.0, -1.0, 0);
	for start in 0..=content_lines.len() - target_lines.len() {
		let (start_index, end) = (offsets[start], start + target_lines.len());
		let end_index = (offsets[end - 1] + content_lines[end - 1].len()).max(start_index + 1);
		if overlaps_excluded(start_index, end_index, excluded) {
			continue;
		}
		let window = &content_lines[start..end];
		let owned = include_depth.then(|| tag_lines(window, &content_norm[start..end], true));
		let window_tagged = flat
			.as_deref()
			.map_or_else(|| owned.as_deref().unwrap(), |f| &f[start..end]);
		let score = target_tagged
			.iter()
			.zip(window_tagged)
			.map(|(t, a)| similarity(t, a))
			.sum::<f64>()
			/ target_lines.len() as f64;
		if score >= threshold {
			count += 1;
		}
		update_top_two(&mut best, &mut best_score, &mut second, score, || FuzzyMatch {
			actual_text: window.join("\n"),
			start_index,
			start_line: start as u32 + 1,
			confidence: score,
		});
	}
	BestFuzzyMatch { best, count, second }
}

fn best_fuzzy_match(
	content: &str,
	target: &str,
	threshold: f64,
	excluded: &[ExcludedRange],
) -> BestFuzzyMatch {
	let (content_lines, target_lines): (Vec<&str>, Vec<&str>) =
		(content.split('\n').collect(), target.split('\n').collect());
	if target.is_empty() || target_lines.len() > content_lines.len() {
		return BestFuzzyMatch { best: None, count: 0, second: 0.0 };
	}
	let (offsets, content_norm, target_norm) =
		(line_offsets(&content_lines), normalize_vec(&content_lines), normalize_vec(&target_lines));
	let mut result = BestFuzzyMatch { best: None, count: 0, second: 0.0 };
	for depth in [true, false] {
		let cand = best_fuzzy_match_core(
			&content_lines,
			&target_lines,
			&content_norm,
			&target_norm,
			&offsets,
			threshold,
			depth,
			excluded,
		);
		if cand.best.as_ref().is_some_and(|c| {
			result
				.best
				.as_ref()
				.is_none_or(|b| c.confidence > b.confidence)
		}) {
			result = cand;
		}
		if !result
			.best
			.as_ref()
			.is_some_and(|b| b.confidence < threshold && b.confidence >= FALLBACK_THRESHOLD)
		{
			break;
		}
	}
	result
}

/// Locate `target` in `content`: exact first, then fuzzy when allowed.
pub fn find_match(content: &str, target: &str, options: &FindMatchOptions<'_>) -> MatchOutcome {
	if target.is_empty() {
		return MatchOutcome::default();
	}
	if let Some(exact) = find_exact_match_outcome(content, target, options.excluded_ranges) {
		return exact;
	}
	let threshold = options.threshold.unwrap_or(DEFAULT_FUZZY_THRESHOLD);
	let result = best_fuzzy_match(content, target, threshold, options.excluded_ranges);
	let Some(best) = result.best else {
		return MatchOutcome::default();
	};
	let accepted = options.allow_fuzzy && best.confidence >= threshold;
	let dominant = accepted && is_dominant(result.count, best.confidence, result.second);
	if accepted && (result.count == 1 || dominant) {
		return MatchOutcome {
			matched: Some(best.clone()),
			closest: Some(best),
			fuzzy_matches: dominant.then_some(result.count),
			dominant_fuzzy: dominant.then_some(true),
			..MatchOutcome::default()
		};
	}
	MatchOutcome {
		closest: Some(best),
		fuzzy_matches: Some(result.count),
		..MatchOutcome::default()
	}
}

pub(crate) fn matches_at<T>(
	lines: &[T],
	pattern: &[T],
	index: usize,
	mut cmp: impl FnMut(&T, &T) -> bool,
) -> bool {
	pattern
		.iter()
		.enumerate()
		.all(|(off, exp)| cmp(&lines[index + off], exp))
}

fn fuzzy_score_at(lines: &[String], pattern: &[String], index: usize, min_score: f64) -> f64 {
	let (count, mut total) = (pattern.len(), 0.0);
	for (off, pat) in pattern.iter().enumerate() {
		let line = &lines[index + off];
		if line == pat {
			total += 1.0;
			continue;
		}
		let remaining = (count - off - 1) as f64;
		let (line_len, pat_len) = (line.chars().count(), pat.chars().count());
		let max_len = line_len.max(pat_len);
		let upper = if max_len == 0 {
			1.0
		} else {
			1.0 - line_len.abs_diff(pat_len) as f64 / max_len as f64
		};
		if (total + upper + remaining) / (count as f64) < min_score {
			return total / count as f64;
		}
		if upper > 0.0 {
			total += similarity(line, pat);
		}
		if (total + remaining) / (count as f64) < min_score {
			return total / count as f64;
		}
	}
	total / count as f64
}

fn norm_starts_with(line: &str, pat: &str) -> bool {
	if pat.is_empty() {
		line.is_empty()
	} else {
		line.starts_with(pat)
	}
}

fn norm_includes(line: &str, pat: &str) -> bool {
	if pat.is_empty() {
		return line.is_empty();
	}
	let pat_len = pat.chars().count();
	pat_len >= PARTIAL_MATCH_MIN_LENGTH
		&& line.contains(pat)
		&& pat_len as f64 / line.chars().count().max(1) as f64 >= PARTIAL_MATCH_MIN_RATIO
}

fn strip_comment_prefix(line: &str) -> &str {
	let t = js_trim_start(line);
	js_trim_start(
		["/*", "*/", "//", "*", "#", ";", "/ "]
			.into_iter()
			.find_map(|p| t.strip_prefix(p))
			.unwrap_or(t),
	)
}

type SeqPass = (fn(&str, &str) -> bool, f64, SequenceMatchStrategy);

fn first_seq_pass<T: AsRef<str>>(
	lines: &[T],
	pattern: &[T],
	from: usize,
	to: usize,
	passes: &[SeqPass],
	ambiguous: bool,
) -> Option<SequenceSearchResult> {
	for &(cmp, confidence, strategy) in passes {
		let hits = IndexedMatches::collect(from, to, |i| {
			matches_at(lines, pattern, i, |a, b| cmp(a.as_ref(), b.as_ref()))
		});
		if let Some(index) = hits.first {
			return Some(SequenceSearchResult {
				index: Some(index),
				confidence,
				match_count: ambiguous.then_some(hits.count),
				match_indices: ambiguous.then_some(hits.indices),
				strategy: Some(strategy),
			});
		}
	}
	None
}

fn scan_ranges(start: usize, max_start: usize, eof: bool) -> (usize, Option<(usize, usize)>) {
	let first = if eof { max_start } else { start };
	(first, (eof && first > start).then(|| (start, first - 1)))
}

fn best_sequence_fuzzy(
	ln: &[String],
	pn: &[String],
	start: usize,
	eof: bool,
	fixed_bail: Option<f64>,
) -> (Option<usize>, f64, f64, IndexedMatches) {
	let max_start = ln.len() - pn.len();
	let (first, wrap) = scan_ranges(start, max_start, eof);
	let (mut best_index, mut best_score, mut second, mut hits) =
		(None, 0.0, 0.0, IndexedMatches::default());
	for (from, to) in std::iter::once((first, max_start)).chain(wrap) {
		for i in from..=to {
			let score = fuzzy_score_at(ln, pn, i, fixed_bail.unwrap_or(best_score));
			if fixed_bail.is_some() && score >= SEQUENCE_FUZZY_THRESHOLD {
				hits.record(i);
			}
			update_top_two(&mut best_index, &mut best_score, &mut second, score, || i);
		}
	}
	(best_index, best_score, second, hits)
}

/// Locate `pattern` lines through the exact-to-character fallback ladder.
pub fn seek_sequence(
	lines: &[&str],
	pattern: &[&str],
	start: usize,
	eof: bool,
	allow_fuzzy: bool,
) -> SequenceSearchResult {
	if pattern.is_empty() {
		return SequenceSearchResult {
			index:         Some(start),
			confidence:    1.0,
			match_count:   None,
			match_indices: None,
			strategy:      Some(SequenceMatchStrategy::Exact),
		};
	}
	if pattern.len() > lines.len() {
		return no_seq(0.0, None);
	}
	let raw_passes: &[SeqPass] = &[
		(|a, b| a == b, 1.0, SequenceMatchStrategy::Exact),
		(|a, b| js_trim_end(a) == js_trim_end(b), 0.99, SequenceMatchStrategy::TrimTrailing),
		(|a, b| js_trim(a) == js_trim(b), 0.98, SequenceMatchStrategy::Trim),
		(
			|a, b| strip_comment_prefix(a) == strip_comment_prefix(b),
			0.975,
			SequenceMatchStrategy::CommentPrefix,
		),
		(|a, b| normalize_unicode(a) == normalize_unicode(b), 0.97, SequenceMatchStrategy::Unicode),
	];
	let norm_passes: &[SeqPass] = &[
		(norm_starts_with, 0.965, SequenceMatchStrategy::Prefix),
		(norm_includes, 0.94, SequenceMatchStrategy::Substring),
	];
	let max_start = lines.len() - pattern.len();
	let (first, wrap) = scan_ranges(start, max_start, eof);
	let (lines_norm, pattern_norm) = (OnceCell::new(), OnceCell::new());
	for (from, to) in std::iter::once((first, max_start)).chain(wrap) {
		if let Some(res) = first_seq_pass(lines, pattern, from, to, raw_passes, false) {
			return res;
		}
		if allow_fuzzy {
			let ln = lines_norm.get_or_init(|| normalize_vec(lines));
			let pn = pattern_norm.get_or_init(|| normalize_vec(pattern));
			if let Some(res) = first_seq_pass(ln, pn, from, to, norm_passes, true) {
				return res;
			}
		}
	}
	if !allow_fuzzy {
		return no_seq(0.0, None);
	}
	let ln = lines_norm.get_or_init(|| normalize_vec(lines));
	let pn = pattern_norm.get_or_init(|| normalize_vec(pattern));
	let (best_index, best_score, second, hits) = best_sequence_fuzzy(
		ln,
		pn,
		start,
		eof,
		Some(SEQUENCE_FUZZY_THRESHOLD - DOMINANT_FUZZY_DELTA),
	);
	if let Some(index) = best_index.filter(|_| best_score >= SEQUENCE_FUZZY_THRESHOLD) {
		let dominant = is_dominant(hits.count, best_score, second);
		return SequenceSearchResult {
			index:         Some(index),
			confidence:    best_score,
			match_count:   Some(if dominant { 1 } else { hits.count }),
			match_indices: Some(hits.indices),
			strategy:      Some(if dominant {
				SequenceMatchStrategy::FuzzyDominant
			} else {
				SequenceMatchStrategy::Fuzzy
			}),
		};
	}
	let content_text = lines.get(start..).unwrap_or_default().join("\n");
	let outcome = find_match(&content_text, &pattern.join("\n"), &FindMatchOptions {
		allow_fuzzy:     true,
		threshold:       Some(CHARACTER_MATCH_THRESHOLD),
		excluded_ranges: &[],
	});
	if let Some(matched) = outcome.matched {
		let line_index = start
			+ content_text[..matched.start_index]
				.bytes()
				.filter(|&b| b == b'\n')
				.count();
		return SequenceSearchResult {
			index:         Some(line_index),
			confidence:    matched.confidence,
			match_count:   Some(outcome.occurrences.or(outcome.fuzzy_matches).unwrap_or(1)),
			match_indices: None,
			strategy:      Some(SequenceMatchStrategy::Character),
		};
	}
	no_seq(best_score, outcome.occurrences.or(outcome.fuzzy_matches))
}

/// Best-scoring placement of `pattern` regardless of threshold.
pub fn find_closest_sequence_match(
	lines: &[&str],
	pattern: &[&str],
	start: Option<usize>,
	eof: bool,
) -> (Option<usize>, f64, SequenceMatchStrategy) {
	let start = start.unwrap_or(0);
	if pattern.is_empty() {
		return (Some(start), 1.0, SequenceMatchStrategy::Exact);
	}
	if pattern.len() > lines.len() {
		return (None, 0.0, SequenceMatchStrategy::Fuzzy);
	}
	let (ln, pn) = (normalize_vec(lines), normalize_vec(pattern));
	let (best_index, best_score, ..) = best_sequence_fuzzy(&ln, &pn, start, eof, None);
	(best_index, best_score, SequenceMatchStrategy::Fuzzy)
}

/// Locate a single `@@ context` line at or after `start_from`.
pub fn find_context_line(
	lines: &[&str],
	context: &str,
	start_from: usize,
	allow_fuzzy: bool,
	skip_function_fallback: bool,
) -> ContextLineResult {
	if lines.is_empty() || start_from >= lines.len() {
		return no_ctx(0.0);
	}
	let (end, trimmed_ctx, unicode_ctx) =
		(lines.len() - 1, js_trim(context), normalize_unicode(context));
	type ContextCheck<'a> = (f64, ContextMatchStrategy, fn(&str, &str) -> bool, &'a str);
	let raw_checks: [ContextCheck<'_>; 3] = [
		(1.0, ContextMatchStrategy::Exact, |a, b| a == b, context),
		(0.99, ContextMatchStrategy::Trim, |a, b| js_trim(a) == b, trimmed_ctx),
		(0.98, ContextMatchStrategy::Unicode, |a, b| normalize_unicode(a) == b, &unicode_ctx),
	];
	for (confidence, strategy, cmp, needle) in raw_checks {
		let hits = IndexedMatches::collect(start_from, end, |i| cmp(lines[i], needle));
		if let Some(index) = hits.first {
			return ContextLineResult {
				index: Some(index),
				confidence,
				match_count: Some(hits.count),
				match_indices: Some(hits.indices),
				strategy: Some(strategy),
			};
		}
	}
	if !allow_fuzzy {
		return no_ctx(0.0);
	}
	let (ctx_norm, tail_norm) = (normalize_for_fuzzy(context), normalize_vec(&lines[start_from..]));
	if !ctx_norm.is_empty() {
		let hits = IndexedMatches::collect(start_from, end, |i| {
			tail_norm[i - start_from].starts_with(&ctx_norm)
		});
		if let Some(index) = hits.first {
			return ContextLineResult {
				index:         Some(index),
				confidence:    0.96,
				match_count:   Some(hits.count),
				match_indices: Some(hits.indices),
				strategy:      Some(ContextMatchStrategy::Prefix),
			};
		}
	}
	let ctx_len = ctx_norm.chars().count();
	if ctx_len >= PARTIAL_MATCH_MIN_LENGTH {
		let subs: Vec<(usize, f64)> = tail_norm
			.iter()
			.enumerate()
			.filter(|(_, n)| n.contains(&ctx_norm))
			.map(|(off, n)| (start_from + off, ctx_len as f64 / n.chars().count().max(1) as f64))
			.collect();
		if !subs.is_empty() {
			let qualifying: Vec<usize> = subs
				.iter()
				.filter_map(|&(i, r)| (r >= PARTIAL_MATCH_MIN_RATIO).then_some(i))
				.collect();
			let (index, count) = if subs.len() > 1 && !qualifying.is_empty() {
				(qualifying[0], qualifying.len())
			} else {
				(subs[0].0, subs.len())
			};
			return ContextLineResult {
				index:         Some(index),
				confidence:    0.94,
				match_count:   Some(count),
				match_indices: Some(
					subs
						.iter()
						.take(MAX_RECORDED_MATCHES)
						.map(|&(i, _)| i)
						.collect(),
				),
				strategy:      Some(ContextMatchStrategy::Substring),
			};
		}
	}
	let (mut best_index, mut best_score, mut hits) = (None, 0.0, IndexedMatches::default());
	for (off, norm) in tail_norm.iter().enumerate() {
		let score = similarity(norm, &ctx_norm);
		if score >= CONTEXT_FUZZY_THRESHOLD {
			hits.record(start_from + off);
		}
		if score > best_score {
			(best_score, best_index) = (score, Some(start_from + off));
		}
	}
	if let Some(index) = best_index.filter(|_| best_score >= CONTEXT_FUZZY_THRESHOLD) {
		return ContextLineResult {
			index:         Some(index),
			confidence:    best_score,
			match_count:   Some(hits.count),
			match_indices: Some(hits.indices),
			strategy:      Some(ContextMatchStrategy::Fuzzy),
		};
	}
	if !skip_function_fallback && let Some(base) = trimmed_ctx.strip_suffix("()") {
		let res = find_context_line(lines, &format!("{base}("), start_from, allow_fuzzy, true);
		if res.index.is_some() || res.match_count.unwrap_or(0) > 0 {
			return res;
		}
		return find_context_line(lines, base, start_from, allow_fuzzy, true);
	}
	no_ctx(best_score)
}

fn first_different_line<'a>(old_lines: &'a [&str], new_lines: &'a [&str]) -> (&'a str, &'a str) {
	for i in 0..old_lines.len().max(new_lines.len()) {
		let (old, new) =
			(old_lines.get(i).copied().unwrap_or(""), new_lines.get(i).copied().unwrap_or(""));
		if old != new {
			return (old, new);
		}
	}
	(old_lines.first().copied().unwrap_or(""), new_lines.first().copied().unwrap_or(""))
}

/// Format `EditMatchError.formatMessage` byte-for-byte.
pub fn format_match_error(
	path: &str,
	search_text: &str,
	closest: Option<&FuzzyMatch>,
	allow_fuzzy: bool,
	threshold: f64,
	fuzzy_matches: Option<usize>,
) -> String {
	let Some(closest) = closest else {
		return if allow_fuzzy {
			format!("Could not find a close enough match in {path}.")
		} else {
			format!(
				"Could not find the exact text in {path}. The old text must match exactly including \
				 all whitespace and newlines."
			)
		};
	};
	let (sim_pct, thresh_pct) =
		((closest.confidence * 100.0).round() as i64, (threshold * 100.0).round() as i64);
	let (search_lines, actual_lines): (Vec<&str>, Vec<&str>) =
		(search_text.split('\n').collect(), closest.actual_text.split('\n').collect());
	let (old_line, new_line) = first_different_line(&search_lines, &actual_lines);
	let (heading, hint) = if allow_fuzzy {
		let hint = if let Some(count) = fuzzy_matches.filter(|&c| c > 1) {
			format!("Found {count} high-confidence matches. Provide more context to make it unique.")
		} else {
			format!("Closest match was below the {thresh_pct}% similarity threshold.")
		};
		(format!("Could not find a close enough match in {path}."), hint)
	} else {
		(
			format!("Could not find the exact text in {path}."),
			"Fuzzy matching is disabled. Enable 'Edit fuzzy match' in settings to accept \
			 high-confidence matches."
				.to_owned(),
		)
	};
	format!(
		"{heading}\n\nClosest match ({sim_pct}% similar) at line {}:\n  - {old_line}\n  + \
		 {new_line}\n{hint}",
		closest.start_line
	)
}

/// Format `formatOccurrenceError` byte-for-byte.
pub fn format_occurrence_error(path: &str, outcome: &MatchOutcome) -> String {
	let occurrences = outcome.occurrences.unwrap_or(0);
	let previews = outcome
		.occurrence_previews
		.as_ref()
		.map_or_default(|items| items.join("\n\n"));
	let more = if occurrences > MAX_RECORDED_MATCHES {
		format!(" (showing first {MAX_RECORDED_MATCHES} of {occurrences})")
	} else {
		String::new()
	};
	format!(
		"Found {occurrences} occurrences in {path}{more}:\n\n{previews}\n\nAdd more context lines \
		 to disambiguate."
	)
}

/// Result of [`replace_text`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplaceResult {
	pub content: String,
	pub count:   usize,
}

/// What [`replace_text`] did.
#[derive(Debug, Clone, PartialEq)]
pub enum ReplaceOutcome {
	Replaced(ReplaceResult),
	Missed(MatchOutcome),
}

struct Replacement {
	start: usize,
	end:   usize,
	text:  String,
}

/// Find and replace text using the same exact/fuzzy behavior as `replaceText`.
pub fn replace_text(
	content: &str,
	old_text: &str,
	new_text: &str,
	fuzzy: bool,
	all: bool,
	threshold: Option<f64>,
) -> Result<ReplaceOutcome, EditError> {
	if old_text.is_empty() {
		return Err(EditError::apply("oldText must not be empty."));
	}
	let threshold = threshold.unwrap_or(DEFAULT_FUZZY_THRESHOLD);
	let (content, old, new) =
		(normalize_to_lf(content), normalize_to_lf(old_text), normalize_to_lf(new_text));
	if all {
		let (mut out, mut pos, mut count) = (String::new(), 0, 0);
		for_each_match(&content, &old, |at| {
			if count == 0 {
				out.reserve(content.len());
			}
			out.push_str(&content[pos..at]);
			out.push_str(&new);
			pos = at + old.len();
			count += 1;
			true
		});
		if count > 0 {
			out.push_str(&content[pos..]);
			return Ok(ReplaceOutcome::Replaced(ReplaceResult { content: out, count }));
		}
		let mut replacements = Vec::<Replacement>::new();
		let last_miss = loop {
			let excluded: Vec<ExcludedRange> = replacements
				.iter()
				.map(|r| ExcludedRange { start_index: r.start, end_index: r.end })
				.collect();
			let outcome = find_match(&content, &old, &FindMatchOptions {
				allow_fuzzy:     fuzzy,
				threshold:       Some(threshold),
				excluded_ranges: &excluded,
			});
			let use_closest = fuzzy
				&& outcome
					.closest
					.as_ref()
					.is_some_and(|m| m.confidence >= threshold)
				&& outcome.fuzzy_matches.is_none_or(|c| c <= 1);
			let Some(matched) = outcome
				.matched
				.as_ref()
				.or_else(|| outcome.closest.as_ref().filter(|_| use_closest))
			else {
				break Some(outcome);
			};
			let adjusted = adjust_indentation(&old, &matched.actual_text, &new);
			let (start, end, same) = (
				matched.start_index,
				matched.start_index + matched.actual_text.len().max(1),
				adjusted == matched.actual_text,
			);
			if same {
				break Some(outcome);
			}
			replacements.push(Replacement { start, end, text: adjusted });
		};
		if replacements.is_empty() {
			return Ok(ReplaceOutcome::Missed(last_miss.unwrap()));
		}
		replacements.sort_by_key(|r| r.start);
		let (mut out, mut pos) = (String::with_capacity(content.len()), 0);
		for r in &replacements {
			out.push_str(&content[pos..r.start]);
			out.push_str(&r.text);
			pos = r.end;
		}
		// Clamp synthetic EOF byte only when slicing, not when excluding matches.
		out.push_str(&content[pos.min(content.len())..]);
		return Ok(ReplaceOutcome::Replaced(ReplaceResult {
			content: out,
			count:   replacements.len(),
		}));
	}
	let (mut first, mut dup) = (None, false);
	for_each_match(&content, &old, |at| {
		if first.is_some() {
			dup = true;
			return false;
		}
		first = Some(at);
		true
	});
	if let Some(at) = first
		&& !dup
	{
		return Ok(ReplaceOutcome::Replaced(ReplaceResult {
			content: splice(&content, at, at + old.len(), &new),
			count:   1,
		}));
	}
	let outcome = find_match(&content, &old, &FindMatchOptions {
		allow_fuzzy:     fuzzy,
		threshold:       Some(threshold),
		excluded_ranges: &[],
	});
	let Some(m) = outcome
		.matched
		.as_ref()
		.filter(|_| outcome.occurrences.is_none_or(|c| c <= 1))
	else {
		return Ok(ReplaceOutcome::Missed(outcome));
	};
	let adjusted = adjust_indentation(&old, &m.actual_text, &new);
	let content = splice(&content, m.start_index, m.start_index + m.actual_text.len(), &adjusted);
	Ok(ReplaceOutcome::Replaced(ReplaceResult { content, count: 1 }))
}

#[cfg(test)]
fn levenshtein_chars(a: &[char], b: &[char]) -> usize {
	edit_distance_within(a, b, usize::MAX).unwrap()
}

#[cfg(test)]
fn format_preview_window(lines: &[&str], center_index: usize) -> String {
	preview_window(lines, center_index, OCCURRENCE_PREVIEW_CONTEXT, true)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn fast_distances_match_reference_across_block_boundaries() {
		// Patterns straddling the 64-row word boundaries of the bit-parallel
		// distance, with non-ASCII rows and texts shorter, equal and longer.
		let mut state = 0x5eed_u64;
		let mut next = |bound: usize| {
			state = state
				.wrapping_mul(6_364_136_223_846_793_005)
				.wrapping_add(1);
			((state >> 33) as usize) % bound
		};
		let alphabet = ['a', 'b', 'é', '界'];
		for pattern_len in [0, 1, 63, 64, 65, 127, 128, 129] {
			for _ in 0..40 {
				let pattern: Vec<char> = (0..pattern_len).map(|_| alphabet[next(4)]).collect();
				let mut text = pattern.clone();
				for _ in 0..next(12) {
					let at = next(text.len() + 1);
					match next(3) {
						0 => text.insert(at, alphabet[next(4)]),
						1 if at < text.len() => drop(text.remove(at)),
						_ if at < text.len() => text[at] = alphabet[next(4)],
						_ => {},
					}
				}
				let expected = levenshtein_chars(&pattern, &text);
				assert_eq!(PatternDistance::new(&pattern).distance(&text), expected);
				for max in [0, expected.saturating_sub(1), expected, expected + 3] {
					assert_eq!(
						levenshtein_within(&pattern, &text, max),
						(expected <= max).then_some(expected),
						"len {pattern_len} max {max}"
					);
				}
			}
		}
	}

	fn options(allow_fuzzy: bool) -> FindMatchOptions<'static> {
		FindMatchOptions { allow_fuzzy, threshold: None, excluded_ranges: &[] }
	}

	#[test]
	fn preview_truncation_uses_utf16_units_without_splitting_surrogates() {
		let line = format!("{}😀xx", "a".repeat(78));
		assert_eq!(format_preview_window(&[&line], 0), format!("  1 | {}…", "a".repeat(78)));
		let line = format!("{}😀", "a".repeat(78));
		assert_eq!(format_preview_window(&[&line], 0), format!("  1 | {line}"));
	}

	#[test]
	fn exact_match_and_multiple_occurrences() {
		let found = find_match("line1\nline2\nline3", "line2", &options(false));
		assert_eq!(found.matched.as_ref().map(|matched| matched.start_line), Some(2));
		assert_eq!(found.matched.as_ref().map(|matched| matched.confidence), Some(1.0));

		let multiple = find_match("foo\nbar\nfoo", "foo", &options(false));
		assert!(multiple.matched.is_none());
		assert_eq!(multiple.occurrences, Some(2));
		assert_eq!(multiple.occurrence_lines, Some(vec![1, 3]));
		assert_eq!(multiple.occurrence_previews.as_ref().map(Vec::len), Some(2));
	}

	#[test]
	fn tab_space_and_internal_whitespace_normalization() {
		for (content, target) in [
			("\tfoo\n\t\tbar\n\tbaz", "  foo\n    bar\n  baz"),
			("  foo\n    bar\n  baz", "\tfoo\n\t\tbar\n\tbaz"),
			("   foo\n      bar\n   baz", "  foo\n    bar\n  baz"),
			("foo   bar    baz", "foo bar baz"),
		] {
			let outcome = find_match(content, target, &options(true));
			assert!(outcome.matched.is_some(), "failed to match {target:?}");
			assert!(outcome.matched.unwrap().confidence >= DEFAULT_FUZZY_THRESHOLD);
		}
	}

	#[test]
	fn fallback_ignores_inconsistent_indentation() {
		let outcome = find_match(
			"\t\t\tline1\n\t\t\tline2\n\t\tline3\n\t\t\tline4",
			"      line1\n      line2\n      line3\n      line4",
			&options(true),
		);
		assert!(outcome.matched.is_some());

		let varied =
			find_match("  a\n    b\n   c\n    d", "  a\n    b\n    c\n    d", &options(true));
		assert!(varied.matched.is_some());
	}

	#[test]
	fn single_line_trailing_space_and_empty_line_cases() {
		let single =
			find_match("prefix\n\t\t\t\"value\",\nsuffix", "          \"value\",", &options(true));
		assert!(single.matched.is_some());
		let trailing = find_match("line1  \nline2\t", "line1\nline2", &options(true));
		assert!(trailing.matched.is_some());
		let empty_line = find_match("line1\n\nline3", "line1\n\nline3", &options(false));
		assert_eq!(
			empty_line
				.matched
				.as_ref()
				.map(|matched| matched.confidence),
			Some(1.0)
		);
		assert_eq!(find_match("some content", "", &options(true)), MatchOutcome::default());
		assert!(
			find_match("short", "this is much longer than the content", &options(true))
				.matched
				.is_none()
		);
	}

	#[test]
	fn threshold_and_dominant_fuzzy_match() {
		let strict = FindMatchOptions {
			allow_fuzzy:     true,
			threshold:       Some(0.99),
			excluded_ranges: &[],
		};
		assert!(
			find_match("function foo() {}", "function bar() {}", &strict)
				.matched
				.is_none()
		);
		let lenient = FindMatchOptions {
			allow_fuzzy:     true,
			threshold:       Some(0.7),
			excluded_ranges: &[],
		};
		assert!(
			find_match("function foo() {}", "function bar() {}", &lenient)
				.matched
				.is_some()
		);

		let target = "a".repeat(50);
		let content = format!("{}b\n{}cccccc", "a".repeat(49), "a".repeat(44));
		let dominant = find_match(&content, &target, &FindMatchOptions {
			allow_fuzzy:     true,
			threshold:       Some(0.8),
			excluded_ranges: &[],
		});
		assert_eq!(dominant.dominant_fuzzy, Some(true));
		assert_eq!(dominant.fuzzy_matches, Some(2));
	}

	#[test]
	fn excluded_ranges_hide_exact_and_fuzzy_candidates() {
		let range = ExcludedRange { start_index: 0, end_index: 3 };
		let exact = find_match("foo\nfoo", "foo", &FindMatchOptions {
			allow_fuzzy:     false,
			threshold:       None,
			excluded_ranges: &[range],
		});
		assert_eq!(exact.matched.as_ref().map(|matched| matched.start_index), Some(4));

		let fuzzy = find_match("food\nfool", "foox", &FindMatchOptions {
			allow_fuzzy:     true,
			threshold:       Some(0.7),
			excluded_ranges: &[ExcludedRange { start_index: 0, end_index: 4 }],
		});
		assert_eq!(fuzzy.matched.as_ref().map(|matched| matched.start_line), Some(2));
	}

	#[test]
	fn sequence_matching_ladder() {
		assert_eq!(
			seek_sequence(&["foo", "bar", "baz"], &["bar", "baz"], 0, false, true).index,
			Some(1)
		);
		assert_eq!(
			seek_sequence(&["foo   ", "bar\t\t"], &["foo", "bar"], 0, false, true).strategy,
			Some(SequenceMatchStrategy::TrimTrailing)
		);
		assert_eq!(
			seek_sequence(&["    foo   ", "   bar\t"], &["foo", "bar"], 0, false, true).strategy,
			Some(SequenceMatchStrategy::Trim)
		);
		assert_eq!(
			seek_sequence(&["a", "b", "c", "d", "e"], &["d", "e"], 0, true, true).index,
			Some(3)
		);
		assert_eq!(
			seek_sequence(
				&["import asyncio  # local import – avoids top‑level dep"],
				&["import asyncio  # local import - avoids top-level dep"],
				0,
				false,
				true
			)
			.strategy,
			Some(SequenceMatchStrategy::Unicode)
		);
		assert_eq!(seek_sequence(&["foo", "bar"], &[], 5, false, true).index, Some(5));
		assert_eq!(seek_sequence(&["one"], &["too", "many"], 0, false, true).index, None);
		let minor = seek_sequence(
			&["function greet() {", "  console.log(\"Hello!\");", "}"],
			&["function greet() {", "  console.log(\"Hello!\")  ", "}"],
			0,
			false,
			true,
		);
		assert_eq!(minor.index, Some(0));
		assert!(minor.confidence >= SEQUENCE_FUZZY_THRESHOLD);
	}

	#[test]
	fn sequence_fuzzy_and_character_fallback() {
		let lines = [
			"function calculateTotal(items) {",
			"  let sum = 0;",
			"  for (const item of items) {",
			"    sum += item.price * item.quantity;",
			"  }",
			"  return sum;",
			"}",
		];
		let result = seek_sequence(
			&lines,
			&["  for (const item of items)  {", "    sum += item.price*item.quantity;"],
			0,
			false,
			true,
		);
		assert_eq!(result.index, Some(2));
		assert!(result.confidence > 0.9);
	}

	#[test]
	fn context_matching_ladder() {
		assert_eq!(
			find_context_line(&["function foo() {"], "function foo() {", 0, true, false).strategy,
			Some(ContextMatchStrategy::Exact)
		);
		assert_eq!(
			find_context_line(&["  function foo()  {"], "function foo() {", 0, true, false).strategy,
			Some(ContextMatchStrategy::Prefix)
		);
		assert_eq!(
			find_context_line(
				&["const msg = \"Hello – World\";"],
				"const msg = \"Hello - World\";",
				0,
				true,
				false
			)
			.index,
			Some(0)
		);
		assert_eq!(
			find_context_line(
				&["function calculateTotalWithTax(items, taxRate) {"],
				"function calculateTotalWithTax(items",
				0,
				true,
				false
			)
			.strategy,
			Some(ContextMatchStrategy::Prefix)
		);
		assert_eq!(
			find_context_line(&["// comment: calculateTotal here"], "calculateTotal", 0, true, false)
				.strategy,
			Some(ContextMatchStrategy::Substring)
		);
		let fuzzy = find_context_line(
			&["functoin calclateTotal(itms) {"],
			"function calculateTotal(items) {",
			0,
			true,
			false,
		);
		assert_eq!(fuzzy.strategy, Some(ContextMatchStrategy::Fuzzy));
		assert!(fuzzy.confidence > 0.8);
	}

	#[test]
	fn match_error_matches_typescript_formatter() {
		let closest = FuzzyMatch {
			actual_text: "alpha\ngamma".to_owned(),
			start_index: 10,
			start_line:  4,
			confidence:  0.874,
		};
		assert_eq!(
			format_match_error("src/a.ts", "alpha\nbeta", Some(&closest), true, 0.95, None),
			"Could not find a close enough match in src/a.ts.\n\nClosest match (87% similar) at line \
			 4:\n  - beta\n  + gamma\nClosest match was below the 95% similarity threshold."
		);
		assert_eq!(
			format_match_error("src/a.ts", "x", None, false, 0.95, None),
			"Could not find the exact text in src/a.ts. The old text must match exactly including \
			 all whitespace and newlines."
		);
		assert_eq!(
			format_match_error("src/a.ts", "alpha\nbeta", Some(&closest), true, 0.95, Some(3)),
			"Could not find a close enough match in src/a.ts.\n\nClosest match (87% similar) at line \
			 4:\n  - beta\n  + gamma\nFound 3 high-confidence matches. Provide more context to make \
			 it unique."
		);
		assert_eq!(
			format_match_error("src/a.ts", "alpha\nbeta", Some(&closest), false, 0.95, None),
			"Could not find the exact text in src/a.ts.\n\nClosest match (87% similar) at line 4:\n  \
			 - beta\n  + gamma\nFuzzy matching is disabled. Enable 'Edit fuzzy match' in settings to \
			 accept high-confidence matches."
		);
		assert_eq!(
			format_match_error("src/a.ts", "x", None, true, 0.95, None),
			"Could not find a close enough match in src/a.ts."
		);
	}

	#[test]
	fn occurrence_error_includes_preview_limit_suffix() {
		let outcome = MatchOutcome {
			occurrences: Some(7),
			occurrence_previews: Some(vec!["preview".to_owned()]),
			..MatchOutcome::default()
		};
		assert_eq!(
			format_occurrence_error("a.ts", &outcome),
			"Found 7 occurrences in a.ts (showing first 5 of 7):\n\npreview\n\nAdd more context \
			 lines to disambiguate."
		);
	}

	fn replaced(outcome: ReplaceOutcome) -> ReplaceResult {
		match outcome {
			ReplaceOutcome::Replaced(result) => result,
			ReplaceOutcome::Missed(outcome) => panic!("expected a replacement, missed: {outcome:?}"),
		}
	}

	#[test]
	fn replace_text_adjusts_indentation() {
		let result = replaced(
			replace_text("    foo\n    bar", "foo\nbar", "foo\nbaz\nbar", true, false, None).unwrap(),
		);
		assert_eq!(result, ReplaceResult {
			content: "    foo\n    baz\n    bar".to_owned(),
			count:   1,
		});

		let deindented = replaced(
			replace_text(
				"    foo\n    bar",
				"        foo\n        bar",
				"        foo\n        baz",
				true,
				false,
				Some(0.9),
			)
			.unwrap(),
		);
		assert_eq!(deindented.content, "    foo\n    baz");
	}

	#[test]
	fn replace_text_all_exact_and_fuzzy() {
		assert_eq!(
			replaced(replace_text("foo foo", "foo", "bar", false, true, None).unwrap()),
			ReplaceResult { content: "bar bar".to_owned(), count: 2 }
		);
		let old = "a".repeat(50);
		let first = format!("{}b", "a".repeat(49));
		let second = format!("{}cccccc", "a".repeat(44));
		let new = format!("{old}\nexpanded");
		assert_eq!(
			replaced(
				replace_text(&format!("{first}\n{second}"), &old, &new, true, true, Some(0.8)).unwrap()
			),
			ReplaceResult { content: format!("{new}\n{new}"), count: 2 }
		);
	}

	#[test]
	fn fuzzy_replace_all_preserves_legacy_blank_line_behavior() {
		for (content, expected) in [("", "x"), ("a\n", "a\nx"), ("\n🦀", "x🦀")] {
			let result = replaced(replace_text(content, "\t", "x", true, true, None).unwrap());
			assert_eq!(result.content, expected, "{content:?}");
			assert_eq!(result.count, 1, "{content:?}");
		}
	}

	#[test]
	fn replace_text_misses_on_ambiguity_and_normalizes_line_endings() {
		let ReplaceOutcome::Missed(ambiguous) =
			replace_text("foo\nbar\nfoo", "foo", "x", false, false, None).unwrap()
		else {
			panic!("two exact occurrences must not be replaced");
		};
		assert_eq!(ambiguous.occurrences, Some(2));
		assert_eq!(
			replaced(replace_text("a\r\nb", "a\r\nb", "c\r\nd", false, false, None).unwrap()),
			ReplaceResult { content: "c\nd".to_owned(), count: 1 }
		);
		let ReplaceOutcome::Missed(missing) =
			replace_text("abc", "missing", "x", false, false, None).unwrap()
		else {
			panic!("an absent string must not be replaced");
		};
		assert!(missing.matched.is_none());
	}

	#[test]
	fn empty_old_text_is_an_apply_error() {
		assert_eq!(
			replace_text("x", "", "y", false, false, None)
				.unwrap_err()
				.to_string(),
			"oldText must not be empty."
		);
	}

	#[test]
	fn levenshtein_and_similarity_fast_paths_match_unicode_fallback() {
		// Equal strings (including empty) take the O(1) equality fast path.
		assert_eq!(levenshtein_distance("hello", "hello"), 0);
		assert_eq!(similarity("", ""), 1.0);

		// Empty vs non-empty counts Unicode scalar values, not UTF-8 byte length.
		assert_eq!(levenshtein_distance("", "世界"), 2);
		assert_eq!(levenshtein_distance("世界", ""), 2);
		assert_eq!(similarity("abc", ""), 0.0);

		// Pure ASCII uses the byte-slice path without Vec<char> allocation.
		assert_eq!(levenshtein_distance("kitten", "sitting"), 3);
		assert!((similarity("kitten", "sitting") - (1.0 - 3.0 / 7.0)).abs() < 1e-9);

		// Non-ASCII falls back to char-level comparison across UTF-8 byte
		// lengths.
		assert_eq!(levenshtein_distance("café", "cafe"), 1);
		assert!((similarity("café", "cafe") - 0.75).abs() < 1e-9);
		assert_eq!(levenshtein_distance("世界", "世間"), 1);
		assert!((similarity("世界", "世間") - 0.5).abs() < 1e-9);
	}
}
