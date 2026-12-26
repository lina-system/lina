//! `patch` mode: JSON `edits[]` of `{op, rename?, diff?}` hunks against one
//! path.

use std::{
	cell::OnceCell,
	collections::{BTreeMap, HashMap, HashSet},
	fmt::Write,
	sync::Arc,
};

use crate::{
	diff_string::{
		BlockContextSource, DiffHunk, LineDiff, generate_diff_string, normalize_create_content,
		parse_apply_patch_hunks, parse_diff_hunks,
	},
	engine::{
		EditMode, FileOp, FileOpIntent, HeaderKind, Inspection, Location, ModeEngine, PreviewFile,
		Resolved, StagedFile,
	},
	error::{EditError, Rejection},
	files::{FileRead, FileSource, persist_new},
	fuzzy::{
		ContextLineResult, ContextMatchStrategy, FindMatchOptions, SequenceMatchStrategy,
		SequenceSearchResult, find_closest_sequence_match, find_context_line, find_match,
		format_occurrence_error, matches_at, preview_window, seek_sequence, splice, trim_common,
	},
	store::EditStore,
	stream_json::{ArgSnapshot, EditEntry},
	text::{
		adjust_indentation, convert_leading_tabs_to_spaces, count_leading_whitespace,
		get_leading_whitespace, js_trim, js_trim_end, normalize_for_fuzzy, normalize_to_lf,
		normalize_unicode,
	},
};

const AMBIGUITY_HINT_WINDOW: usize = 200;
const MATCH_PREVIEW_CONTEXT: usize = 2;

/// Patch operation selected by an entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operation {
	Create,
	Delete,
	Update,
}

impl Operation {
	fn parse(value: Option<&str>) -> Result<Self, EditError> {
		match value.unwrap_or("update") {
			"create" => Ok(Self::Create),
			"delete" => Ok(Self::Delete),
			"update" => Ok(Self::Update),
			other => Err(EditError::apply(format!("Invalid patch operation: {other}"))),
		}
	}

	pub(crate) const fn as_str(self) -> &'static str {
		match self {
			Self::Create => "create",
			Self::Delete => "delete",
			Self::Update => "update",
		}
	}

	const fn to_file_op(self) -> FileOp {
		match self {
			Self::Create => FileOp::Create,
			Self::Delete => FileOp::Delete,
			Self::Update => FileOp::Update,
		}
	}
}

/// One normalized single-file patch request.
pub struct PatchInput<'a> {
	pub path:        &'a str,
	pub op:          Operation,
	pub rename:      Option<&'a str>,
	pub diff:        Option<&'a str>,
	/// Codex `apply_patch` placement: strict normalization ladder, first match.
	pub first_match: bool,
}

/// JSON patch mode engine.
pub struct PatchEngine {
	pub allow_fuzzy:     bool,
	pub fuzzy_threshold: f64,
	pub first_match:     bool,
}

struct Replacement {
	start_index: usize,
	old_len:     usize,
	new_lines:   Vec<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HunkVariantKind {
	TrimCommon,
	DedupeShared,
	CollapseRepeated,
	SingleLine,
}

#[derive(Clone)]
struct HunkVariant {
	old_lines: Vec<String>,
	new_lines: Vec<String>,
	kind:      HunkVariantKind,
}

fn is_blank(line: &str) -> bool {
	js_trim(line).is_empty()
}
fn as_strs(lines: &[String]) -> Vec<&str> {
	lines.iter().map(String::as_str).collect()
}

pub(crate) fn create_exists_error(path: &str) -> EditError {
	EditError::apply(format!(
		"Cannot create {path}: file already exists. Use *** Update File to modify it in place."
	))
}

fn shift_line(line: &str, delta: isize, indent: char) -> String {
	if is_blank(line) {
		return line.to_owned();
	}
	if delta > 0 {
		let mut out = String::with_capacity(line.len() + delta as usize);
		out.extend(std::iter::repeat_n(indent, delta as usize));
		out.push_str(line);
		return out;
	}
	line[((-delta) as usize).min(count_leading_whitespace(line))..].to_owned()
}

fn ws_flags(lines: &[&str]) -> (bool, bool, bool) {
	let (mut space_only, mut tab_only, mut mixed) = (true, true, false);
	for &line in lines {
		let ws = get_leading_whitespace(line);
		let (has_sp, has_tab) = (ws.contains(' '), ws.contains('\t'));
		mixed |= has_sp && has_tab;
		if !is_blank(line) {
			space_only &= !has_tab;
			tab_only &= !has_sp;
		}
	}
	(space_only, tab_only, mixed)
}

fn linear_tab_fit(samples: &BTreeMap<usize, usize>) -> Option<(usize, isize)> {
	if samples.len() == 1 {
		let (&tabs, &spaces) = samples.first_key_value()?;
		return spaces
			.is_multiple_of(tabs)
			.then_some((spaces / tabs, 0))
			.filter(|&(w, _)| w > 0);
	}
	let mut it = samples.iter();
	let ((&ta, &sa), (&tb, &sb)) = (it.next()?, it.next()?);
	let (dt, ds) = (tb as isize - ta as isize, sb as isize - sa as isize);
	if dt == 0 || ds <= 0 || ds % dt != 0 {
		return None;
	}
	let (width, offset) = (ds / dt, sa as isize - ta as isize * (ds / dt));
	(width > 0
		&& samples
			.iter()
			.all(|(&t, &s)| t as isize * width + offset == s as isize))
	.then_some((width as usize, offset))
}

fn adjust_lines_indentation(
	pattern: &[String],
	actual: &[&str],
	new_lines: &[String],
) -> Vec<String> {
	if pattern.is_empty()
		|| actual.is_empty()
		|| new_lines.is_empty()
		|| pattern
			.iter()
			.map(String::as_str)
			.eq(actual.iter().copied())
		|| (pattern.len() == new_lines.len()
			&& pattern
				.iter()
				.zip(new_lines)
				.all(|(a, b)| js_trim(a) == js_trim(b)))
	{
		return new_lines.to_vec();
	}
	let pat_refs = as_strs(pattern);
	let ((pat_sp, pat_tab, pat_mix), (act_sp, act_tab, act_mix)) =
		(ws_flags(&pat_refs), ws_flags(actual));
	let pairs = || {
		pattern
			.iter()
			.zip(actual)
			.filter(|(o, f)| !is_blank(o) && !is_blank(f))
	};
	if !pat_mix && !act_mix && pat_tab && act_sp {
		let (mut ratio, mut ok) = (None, true);
		for (old, found) in pairs() {
			let (oi, fi) = (count_leading_whitespace(old), count_leading_whitespace(found));
			if oi == 0 {
				continue;
			}
			if !fi.is_multiple_of(oi) || ratio.is_some_and(|r| r != fi / oi) {
				ok = false;
				break;
			}
			ratio = Some(fi / oi);
		}
		if ok && let Some(ratio) = ratio.filter(|&r| r > 0) {
			return convert_leading_tabs_to_spaces(&new_lines.join("\n"), ratio)
				.split('\n')
				.map(str::to_owned)
				.collect();
		}
	}
	if !pat_mix && !act_mix && pat_sp && act_tab {
		let (mut samples, mut ok) = (BTreeMap::new(), true);
		for (old, found) in pairs() {
			let (spaces, tabs) = (count_leading_whitespace(old), count_leading_whitespace(found));
			if tabs != 0 && samples.insert(tabs, spaces).is_some_and(|p| p != spaces) {
				ok = false;
				break;
			}
		}
		if ok && let Some((width, offset)) = linear_tab_fit(&samples) {
			return new_lines
				.iter()
				.map(|line| {
					let spaces = count_leading_whitespace(line);
					let adjusted = spaces as isize - offset;
					if is_blank(line) || spaces == 0 || adjusted < 0 {
						return line.clone();
					}
					let tabs = adjusted as usize / width;
					format!(
						"{}{}{}",
						"\t".repeat(tabs),
						" ".repeat(adjusted as usize - tabs * width),
						&line[spaces..]
					)
				})
				.collect();
		}
	}
	let mut deltas = pairs()
		.map(|(a, b)| count_leading_whitespace(b) as isize - count_leading_whitespace(a) as isize);
	let delta = deltas.next().filter(|first| deltas.all(|v| v == *first));
	let pattern_min = pattern
		.iter()
		.filter(|l| !is_blank(l))
		.map(|l| count_leading_whitespace(l))
		.min()
		.unwrap_or(0);
	let mut by_content = HashMap::<&str, Vec<&str>>::new();
	for &line in actual.iter().filter(|l| !is_blank(l)) {
		by_content.entry(js_trim(line)).or_default().push(line);
	}
	let (mut used, indent) = (
		HashMap::<&str, usize>::new(),
		actual
			.iter()
			.find_map(|l| get_leading_whitespace(l).chars().next())
			.unwrap_or(' '),
	);
	new_lines
		.iter()
		.enumerate()
		.map(|(i, line)| {
			if is_blank(line) {
				return line.clone();
			}
			let (trimmed, line_ws) = (js_trim(line), count_leading_whitespace(line));
			if let Some(matches) = by_content.get(trimmed) {
				if matches.len() == 1 {
					return matches[0].to_owned();
				}
				if matches.contains(&line.as_str()) {
					return line.clone();
				}
				let slot = used.entry(trimmed).or_default();
				if let Some(&found) = matches.get(*slot) {
					*slot += 1;
					return found.to_owned();
				}
			}
			if pattern.len() == new_lines.len()
				&& let (Some(p), Some(&a)) = (pattern.get(i), actual.get(i))
				&& !is_blank(p)
				&& !is_blank(a)
			{
				let local = count_leading_whitespace(a) as isize - count_leading_whitespace(p) as isize;
				if local != 0 && line_ws == count_leading_whitespace(p) {
					return shift_line(line, local, indent);
				}
			}
			if let Some(d) = delta.filter(|&v| v != 0)
				&& line_ws == pattern_min
			{
				return shift_line(line, d, indent);
			}
			line.clone()
		})
		.collect()
}

fn fallback_variants(hunk: &DiffHunk, aggressive: bool) -> Vec<HunkVariant> {
	let mut variants = Vec::new();
	let (t_old, t_new) = trim_common(&hunk.old_lines, &hunk.new_lines);
	let trimmed = ((t_old.len() != hunk.old_lines.len() || t_new.len() != hunk.new_lines.len())
		&& (!t_old.is_empty() || !t_new.is_empty()))
	.then(|| HunkVariant {
		old_lines: t_old.to_vec(),
		new_lines: t_new.to_vec(),
		kind:      HunkVariantKind::TrimCommon,
	});
	variants.extend(trimmed.iter().cloned());
	let (base_old, base_new) = trimmed
		.as_ref()
		.map_or((hunk.old_lines.as_slice(), hunk.new_lines.as_slice()), |v| {
			(v.old_lines.as_slice(), v.new_lines.as_slice())
		});
	let new_set: HashSet<&str> = base_new.iter().map(String::as_str).collect();
	let shared: HashSet<&str> = base_old
		.iter()
		.map(String::as_str)
		.filter(|l| new_set.contains(l))
		.collect();
	let dedupe = |lines: &[String]| {
		lines
			.chunk_by(|a, b| a == b && shared.contains(a.as_str()))
			.map(|r| r[0].clone())
			.collect::<Vec<_>>()
	};
	let (d_old, d_new) = (dedupe(base_old), dedupe(base_new));
	let deduped =
		(d_old.len() != base_old.len() || d_new.len() != base_new.len()).then_some(HunkVariant {
			old_lines: d_old,
			new_lines: d_new,
			kind:      HunkVariantKind::DedupeShared,
		});
	variants.extend(deduped.iter().cloned());
	let (col_old, col_new) = deduped
		.as_ref()
		.map_or((base_old, base_new), |v| (v.old_lines.as_slice(), v.new_lines.as_slice()));
	let collapse = |lines: &[String]| {
		let (mut out, mut changed, mut i) = (lines.to_vec(), false, 0);
		while i < out.len() {
			let mut hit = false;
			if shared.contains(out[i].as_str()) {
				for size in (2..=(out.len() - i) / 2).rev() {
					if (0..size)
						.all(|o| out[i + o] == out[i + size + o] && shared.contains(out[i + o].as_str()))
					{
						out.drain(i + size..i + size * 2);
						(changed, hit) = (true, true);
						break;
					}
				}
			}
			if !hit {
				i += 1;
			}
		}
		(changed, out)
	};
	let ((oc, c_old), (nc, c_new)) = (collapse(col_old), collapse(col_new));
	if oc || nc {
		variants.push(HunkVariant {
			old_lines: c_old,
			new_lines: c_new,
			kind:      HunkVariantKind::CollapseRepeated,
		});
	}
	if !base_old.is_empty() && base_old.len() == base_new.len() {
		let changed: Vec<usize> = base_old
			.iter()
			.zip(base_new)
			.enumerate()
			.filter_map(|(i, (a, b))| (a != b).then_some(i))
			.collect();
		if changed.len() == 1 {
			variants.push(HunkVariant {
				old_lines: vec![base_old[changed[0]].clone()],
				new_lines: vec![base_new[changed[0]].clone()],
				kind:      HunkVariantKind::SingleLine,
			});
		}
	}
	let mut seen = HashSet::new();
	variants.retain(|v| {
		(aggressive
			|| !matches!(v.kind, HunkVariantKind::CollapseRepeated | HunkVariantKind::SingleLine))
			&& seen.insert(format!("{}||{}", v.old_lines.join("\n"), v.new_lines.join("\n")))
	});
	variants
}

const fn seq_label(s: SequenceMatchStrategy) -> &'static str {
	match s {
		SequenceMatchStrategy::Exact => "exact",
		SequenceMatchStrategy::TrimTrailing => "trim-trailing",
		SequenceMatchStrategy::Trim => "trim",
		SequenceMatchStrategy::CommentPrefix => "comment-prefix",
		SequenceMatchStrategy::Unicode => "unicode",
		SequenceMatchStrategy::Prefix => "prefix",
		SequenceMatchStrategy::Substring => "substring",
		SequenceMatchStrategy::Fuzzy => "fuzzy",
		SequenceMatchStrategy::FuzzyDominant => "fuzzy-dominant",
		SequenceMatchStrategy::Character => "character",
	}
}

const fn ctx_label(s: ContextMatchStrategy) -> &'static str {
	match s {
		ContextMatchStrategy::Exact => "exact",
		ContextMatchStrategy::Trim => "trim",
		ContextMatchStrategy::Unicode => "unicode",
		ContextMatchStrategy::Prefix => "prefix",
		ContextMatchStrategy::Substring => "substring",
		ContextMatchStrategy::Fuzzy => "fuzzy",
	}
}

fn seq_preview(lines: &[&str], index: usize) -> String {
	preview_window(lines, index, MATCH_PREVIEW_CONTEXT, false)
}

fn seq_previews(lines: &[&str], indices: Option<&[usize]>, count: Option<usize>) -> Option<String> {
	let indices = indices.filter(|v| !v.is_empty())?;
	let mut out = indices
		.iter()
		.map(|&i| seq_preview(lines, i))
		.collect::<Vec<_>>()
		.join("\n\n");
	if let Some(count) = count
		&& count > indices.len()
	{
		let _ = write!(out, " (showing first {} of {})", indices.len(), count);
	}
	Some(out)
}

fn ambiguity_error<S: Copy>(
	label: fn(S) -> &'static str,
	lines: &[&str],
	subject: &str,
	path: &str,
	count: usize,
	strategy: Option<S>,
	indices: Option<&[usize]>,
) -> EditError {
	let strategy = strategy
		.map(label)
		.map_or_default(|v| format!(" Matching strategy: {v}."));
	let preview = seq_previews(lines, indices, Some(count)).map_or_default(|v| format!("\n\n{v}"));
	EditError::apply(format!(
		"Found {count} matches for {subject} in {path}.{strategy}{preview}\n\nAdd more surrounding \
		 context or additional @@ anchors to make it unique."
	))
}

fn dominant_warning(path: &str, line: usize, confidence: f64) -> String {
	format!(
		"Dominant fuzzy match selected in {path} near line {line} ({:.0}% similar).",
		confidence * 100.0
	)
}

fn find_sequence_with_hint(
	lines: &[&str],
	pattern: &[&str],
	current: usize,
	hint: Option<usize>,
	eof: bool,
	allow_fuzzy: bool,
) -> SequenceSearchResult {
	let hit = |r: &SequenceSearchResult| r.index.is_some() || r.match_count.is_some_and(|c| c > 1);
	let primary = seek_sequence(lines, pattern, current, eof, allow_fuzzy);
	if (primary.match_count.is_some_and(|c| c > 1) || !hit(&primary))
		&& let Some(h) = hint.filter(|&v| v != current)
	{
		let hinted = seek_sequence(lines, pattern, h, eof, allow_fuzzy);
		if hit(&hinted) {
			return hinted;
		}
	}
	if hit(&primary) {
		return primary;
	}
	if current != 0 {
		let from_start = seek_sequence(lines, pattern, 0, eof, allow_fuzzy);
		if hit(&from_start) {
			return from_start;
		}
	}
	primary
}

fn attempt_sequence_fallback(
	lines: &[&str],
	hunk: &DiffHunk,
	current: usize,
	hint: Option<usize>,
	allow_fuzzy: bool,
	aggressive: bool,
	variants: &OnceCell<Vec<HunkVariant>>,
) -> Option<usize> {
	if hunk.old_lines.is_empty() {
		return None;
	}
	let pattern = as_strs(&hunk.old_lines);
	let res = find_sequence_with_hint(lines, &pattern, current, hint, false, allow_fuzzy);
	if let Some(found) = res.index.filter(|_| res.match_count.unwrap_or(1) <= 1) {
		let next = found + 1;
		return (next > lines.len().saturating_sub(pattern.len())
			|| seek_sequence(lines, &pattern, next, false, allow_fuzzy)
				.index
				.is_none())
		.then_some(found);
	}
	for v in variants
		.get_or_init(|| fallback_variants(hunk, aggressive))
		.iter()
		.filter(|v| !v.old_lines.is_empty())
	{
		let res =
			find_sequence_with_hint(lines, &as_strs(&v.old_lines), current, hint, false, allow_fuzzy);
		if res.match_count.unwrap_or(1) <= 1 && res.index.is_some() {
			return res.index;
		}
	}
	None
}

fn pin_context(r: ContextLineResult) -> ContextLineResult {
	ContextLineResult {
		match_count: Some(1),
		match_indices: r.index.map(|i| vec![i]).or(r.match_indices),
		..r
	}
}

fn is_multi(r: &ContextLineResult) -> bool {
	r.match_count.is_some_and(|c| c > 1)
}
fn has_ctx_hit(r: &ContextLineResult) -> bool {
	r.index.is_some() || is_multi(r)
}

fn space_hierarchy(
	lines: &[&str],
	parts: &[&str],
	start: usize,
	allow_fuzzy: bool,
) -> Option<ContextLineResult> {
	if parts.len() < 2 {
		return None;
	}
	let outer_res =
		find_context_line(lines, &parts[..parts.len() - 1].join(" "), start, allow_fuzzy, false);
	if is_multi(&outer_res) {
		return Some(ContextLineResult { index: None, ..outer_res });
	}
	let inner_res =
		find_context_line(lines, parts[parts.len() - 1], outer_res.index? + 1, allow_fuzzy, false);
	Some(if is_multi(&inner_res) {
		pin_context(inner_res)
	} else {
		inner_res
	})
}

fn find_hierarchical_context(
	lines: &[&str],
	context: &str,
	start: usize,
	hint: Option<usize>,
	allow_fuzzy: bool,
) -> ContextLineResult {
	let parts: Vec<&str> = context
		.split('\n')
		.map(js_trim)
		.filter(|p| !p.is_empty())
		.collect();
	if parts.len() > 1 {
		let mut current = start;
		for (i, part) in parts.iter().enumerate() {
			let last = i + 1 == parts.len();
			let res = find_context_line(lines, part, current, allow_fuzzy, false);
			if last
				&& (res.index.is_none() || is_multi(&res))
				&& let Some(hs) = hint.map(|v| v.saturating_sub(1)).filter(|&v| v >= current)
			{
				let hinted = find_context_line(lines, part, hs, allow_fuzzy, false);
				if hinted.index.is_some() {
					return pin_context(hinted);
				}
			}
			let Some(found) = res.index else {
				return res;
			};
			if is_multi(&res) {
				return ContextLineResult { index: None, ..res };
			}
			if last {
				return res;
			}
			current = found + 1;
		}
	}
	let space_parts: Vec<&str> = context.split_whitespace().collect();
	let has_sig = context
		.chars()
		.any(|c| matches!(c, '(' | ')' | '{' | '}' | '[' | ']'));
	if !has_sig
		&& space_parts.len() > 2
		&& let Some(res) = space_hierarchy(lines, &space_parts, start, allow_fuzzy)
		&& has_ctx_hit(&res)
	{
		return res;
	}
	let result = find_context_line(lines, context, start, allow_fuzzy, false);
	if (result.index.is_none() || is_multi(&result))
		&& let Some(h) = hint
	{
		let hinted = find_context_line(lines, context, h.saturating_sub(1), allow_fuzzy, false);
		if hinted.index.is_some() {
			return pin_context(hinted);
		}
	}
	if has_ctx_hit(&result) {
		return result;
	}
	if start != 0 {
		let from_start = find_context_line(lines, context, 0, allow_fuzzy, false);
		if has_ctx_hit(&from_start) {
			return from_start;
		}
	}
	if !has_sig
		&& space_parts.len() > 1
		&& let Some(h) = space_hierarchy(lines, &space_parts, start, allow_fuzzy)
	{
		return h;
	}
	result
}

fn find_context_relative(
	lines: &[&str],
	pattern: &str,
	context: usize,
	prefer_second: bool,
) -> Option<usize> {
	let pat = js_trim(pattern);
	let fwd: Vec<usize> = (context + 1..lines.len())
		.filter(|&i| js_trim(lines[i]) == pat)
		.collect();
	if !fwd.is_empty() {
		return Some(if prefer_second && fwd.len() > 1 {
			fwd[1]
		} else {
			fwd[0]
		});
	}
	(0..context).rev().find(|&i| js_trim(lines[i]) == pat)
}

fn character_match(
	content: &str,
	path: &str,
	hunk: &DiffHunk,
	threshold: f64,
	allow_fuzzy: bool,
) -> Result<(String, Vec<String>), EditError> {
	let (old_text, new_text) = (hunk.old_lines.join("\n"), hunk.new_lines.join("\n"));
	let mut outcome = find_match(content, &old_text, &FindMatchOptions {
		allow_fuzzy,
		threshold: Some(threshold),
		excluded_ranges: &[],
	});
	if outcome.matched.is_none() && allow_fuzzy && threshold > 0.92 {
		let next = find_match(content, &old_text, &FindMatchOptions {
			allow_fuzzy,
			threshold: Some(0.92),
			excluded_ranges: &[],
		});
		if next.matched.is_some() {
			outcome = next;
		}
	}
	if outcome.occurrences.is_some_and(|c| c > 1) {
		return Err(EditError::apply(format_occurrence_error(path, &outcome)));
	}
	if let Some(count) = outcome.fuzzy_matches.filter(|&c| c > 1) {
		return Err(EditError::apply(format!(
			"Found {count} high-confidence matches in {path}. The text must be unique. Please \
			 provide more context to make it unique."
		)));
	}
	let Some(found) = outcome.matched else {
		return Err(EditError::apply(outcome.closest.map_or_else(
			|| format!("Failed to find expected lines in {path}:\n{old_text}"),
			|c| {
				format!(
					"Could not find a close enough match in {path}. Closest match ({:.0}% similar) at \
					 line {}.",
					c.confidence * 100.0,
					c.start_line
				)
			},
		)));
	};
	let adjusted = adjust_indentation(&old_text, &found.actual_text, &new_text);
	let warnings = if outcome.dominant_fuzzy == Some(true) {
		vec![dominant_warning(path, found.start_line as usize, found.confidence)]
	} else {
		Vec::new()
	};
	Ok((
		splice(content, found.start_index, found.start_index + found.actual_text.len(), &adjusted),
		warnings,
	))
}

fn assert_partial_match(
	path: &str,
	pattern: &[String],
	matched: &[&str],
	new_lines: &[String],
	start: usize,
) -> Result<(), EditError> {
	let new_norm = new_lines
		.iter()
		.map(|l| normalize_for_fuzzy(l))
		.collect::<Vec<_>>()
		.join("\n");
	for (offset, (expected, actual)) in pattern.iter().zip(matched).enumerate() {
		let (actual, expected) = (normalize_for_fuzzy(actual), normalize_for_fuzzy(expected));
		let Some(at) = (actual != expected)
			.then(|| actual.find(&expected))
			.flatten()
		else {
			continue;
		};
		for discarded in [&actual[..at], &actual[at + expected.len()..]] {
			let discarded = discarded.trim();
			if !discarded.is_empty() && !new_norm.contains(discarded) {
				return Err(EditError::apply(format!(
					"Refusing partial-line match in {path} at line {}: the file line also contains \
					 {discarded:?}, which the replacement would silently drop. Provide the complete \
					 line in the hunk.",
					start + offset + 1
				)));
			}
		}
	}
	Ok(())
}

fn compute_replacements(
	lines: &[&str],
	path: &str,
	hunks: &[DiffHunk],
	allow_fuzzy: bool,
) -> Result<(Vec<Replacement>, Vec<String>), EditError> {
	let (mut replacements, mut warnings, mut line_index) = (Vec::new(), Vec::new(), 0);
	for hunk in hunks {
		if hunk.old_start_line == Some(0) || hunk.new_start_line == Some(0) {
			return Err(EditError::apply(format!(
				"Line hint 0 is out of range for {path} (line numbers start at 1)"
			)));
		}
		let line_hint = hunk.old_start_line;
		let aggressive = hunk.change_context.is_some() || line_hint.is_some() || hunk.is_end_of_file;
		let variants = OnceCell::new();
		let lazy_variants = || variants.get_or_init(|| fallback_variants(hunk, aggressive));
		if let Some(hint) = line_hint
			&& hunk.change_context.is_none()
			&& !hunk.has_context_lines
		{
			line_index = (hint.saturating_sub(1) as usize).min(lines.len().saturating_sub(1));
		}
		let mut context_index = None;
		if let Some(context) = &hunk.change_context {
			let res = find_hierarchical_context(
				lines,
				context,
				line_index,
				line_hint.map(|v| v as usize),
				allow_fuzzy,
			);
			context_index = res.index;
			if let Some(found) = res.index
				&& res.match_count.is_none_or(|c| c <= 1)
			{
				let hierarchical = context.contains('\n') || context.split_whitespace().count() > 2;
				let same_end = hunk.old_lines.first().map(|l| js_trim(l))
					== context.split('\n').next_back().map(js_trim);
				line_index = if same_end || hierarchical {
					found
				} else {
					found + 1
				};
			} else if let Some(found) = attempt_sequence_fallback(
				lines,
				hunk,
				line_index,
				line_hint.map(|v| v.saturating_sub(1) as usize),
				allow_fuzzy,
				aggressive,
				&variants,
			) {
				line_index = found;
			} else if let Some(count) = res.match_count.filter(|&c| c > 1) {
				let display = context.split('\n').next_back().unwrap_or(context);
				return Err(ambiguity_error(
					ctx_label,
					lines,
					&format!("context '{display}'"),
					path,
					count,
					res.strategy,
					res.match_indices.as_deref(),
				));
			} else {
				return Err(EditError::apply(format!(
					"Failed to find context '{}' in {path}",
					context.replace('\n', " > ")
				)));
			}
		}
		if hunk.old_lines.is_empty() {
			let insertion = if hunk.change_context.is_some() {
				line_index
			} else if let Some(hint) = hunk.old_start_line.or(hunk.new_start_line) {
				if hint < 1 {
					return Err(EditError::apply(format!(
						"Line hint {hint} is out of range for insertion in {path} (line numbers start \
						 at 1)"
					)));
				}
				if hint as usize > lines.len() + 1 {
					return Err(EditError::apply(format!(
						"Line hint {hint} is out of range for insertion in {path} (file has {} lines)",
						lines.len()
					)));
				}
				hint.saturating_sub(1) as usize
			} else {
				lines.len() - usize::from(lines.last() == Some(&""))
			};
			replacements.push(Replacement {
				start_index: insertion,
				old_len:     0,
				new_lines:   hunk.new_lines.clone(),
			});
			continue;
		}
		let (mut pattern, mut new_lines) = (hunk.old_lines.clone(), hunk.new_lines.clone());
		let match_hint = hunk
			.old_start_line
			.map(|v| v.saturating_sub(1) as usize)
			.filter(|&v| v >= line_index);
		let search = |pat: &[String]| {
			find_sequence_with_hint(
				lines,
				&as_strs(pat),
				line_index,
				match_hint,
				hunk.is_end_of_file,
				allow_fuzzy,
			)
		};
		let mut result = search(&pattern);
		if result.index.is_none() && pattern.pop_if(|l| l.is_empty()).is_some() {
			new_lines.pop_if(|l| l.is_empty());
			result = search(&pattern);
		}
		if result.index.is_none() || result.match_count.is_some_and(|c| c > 1) {
			for v in lazy_variants().iter().filter(|v| !v.old_lines.is_empty()) {
				let cand = search(&v.old_lines);
				if cand.index.is_some() && cand.match_count.unwrap_or(1) <= 1 {
					pattern.clone_from(&v.old_lines);
					new_lines.clone_from(&v.new_lines);
					result = cand;
					break;
				}
			}
		}
		let prefer_second = |s: &str| hunk.new_lines.iter().any(|l| js_trim(l) == js_trim(s));
		if result.index.is_none()
			&& let Some(ctx) = context_index
		{
			for v in lazy_variants()
				.iter()
				.filter(|v| v.old_lines.len() == 1 && v.new_lines.len() == 1)
			{
				if let Some(found) =
					find_context_relative(lines, &v.old_lines[0], ctx, prefer_second(&v.old_lines[0]))
				{
					pattern.clone_from(&v.old_lines);
					new_lines.clone_from(&v.new_lines);
					(result.index, result.confidence) = (Some(found), 0.95);
					break;
				}
			}
		}
		if result.index.is_some()
			&& let Some(ctx) = context_index
			&& pattern.len() == 1
			&& lines
				.iter()
				.filter(|l| js_trim(l) == js_trim(&pattern[0]))
				.count()
				> 1
			&& let Some(found) =
				find_context_relative(lines, &pattern[0], ctx, prefer_second(&pattern[0]))
		{
			result.index = Some(found);
		}
		if result.match_count.is_some_and(|c| c > 1)
			&& let Some(hint) = match_hint.or_else(|| line_hint.map(|v| v.saturating_sub(1) as usize))
		{
			let near: Vec<usize> = result
				.match_indices
				.as_deref()
				.unwrap_or_default()
				.iter()
				.copied()
				.filter(|&v| v.abs_diff(hint) <= AMBIGUITY_HINT_WINDOW)
				.collect();
			if near.len() == 1 {
				(result.index, result.match_count) = (Some(near[0]), Some(1));
			}
		}
		let Some(found) = result.index else {
			if let Some(count) = result.match_count.filter(|&c| c > 1) {
				return Err(ambiguity_error(
					seq_label,
					lines,
					"the text",
					path,
					count,
					result.strategy,
					result.match_indices.as_deref(),
				));
			}
			let (closest, conf, _) = find_closest_sequence_match(
				lines,
				&as_strs(&pattern),
				Some(line_index),
				hunk.is_end_of_file,
			);
			return Err(EditError::apply(match closest.filter(|_| conf > 0.0) {
				Some(c) => format!(
					"Failed to find expected lines in {path}:\n{}\n\nClosest match ({:.0}% similar) \
					 near line {}:\n{}",
					hunk.old_lines.join("\n"),
					conf * 100.0,
					c + 1,
					seq_preview(lines, c)
				),
				None => {
					format!("Failed to find expected lines in {path}:\n{}", hunk.old_lines.join("\n"))
				},
			}));
		};
		if let Some(s) = result.strategy {
			if s == SequenceMatchStrategy::FuzzyDominant {
				warnings.push(dominant_warning(path, found + 1, result.confidence));
			} else if matches!(
				s,
				SequenceMatchStrategy::CommentPrefix
					| SequenceMatchStrategy::Prefix
					| SequenceMatchStrategy::Substring
					| SequenceMatchStrategy::Fuzzy
					| SequenceMatchStrategy::Character
			) {
				warnings.push(format!(
					"Inexact match in {path} near line {}: matched via {} strategy ({:.0}% similar). \
					 Re-read the file if the result is not what you intended.",
					found + 1,
					seq_label(s),
					result.confidence * 100.0
				));
			}
		}
		if hunk.change_context.is_none()
			&& !hunk.has_context_lines
			&& !hunk.is_end_of_file
			&& line_hint.is_none()
		{
			// Fuzzy pass returns best-scoring candidate, so check match_count
			// first.
			if let Some(count) = result.match_count.filter(|&c| c > 1) {
				let preview = seq_previews(lines, result.match_indices.as_deref(), result.match_count)
					.map_or_default(|v| format!(":\n\n{v}"));
				return Err(EditError::apply(format!(
					"Found {count} occurrences in {path}{preview}\n\nAdd more context lines to \
					 disambiguate."
				)));
			}
			if let Some(second) =
				seek_sequence(lines, &as_strs(&pattern), found + 1, false, allow_fuzzy).index
			{
				return Err(EditError::apply(format!(
					"Found 2 occurrences in {path}:\n\n{}\n\n{}\n\nAdd more context lines to \
					 disambiguate.",
					seq_preview(lines, found),
					seq_preview(lines, second)
				)));
			}
		}
		if pattern != new_lines {
			let matched = &lines[found..(found + pattern.len()).min(lines.len())];
			if matches!(
				result.strategy,
				Some(SequenceMatchStrategy::Prefix | SequenceMatchStrategy::Substring)
			) {
				assert_partial_match(path, &pattern, matched, &new_lines, found)?;
			}
			replacements.push(Replacement {
				start_index: found,
				old_len:     pattern.len(),
				new_lines:   adjust_lines_indentation(&pattern, matched, &new_lines),
			});
		}
		line_index = found + pattern.len();
	}
	replacements.sort_by_key(|r| r.start_index);
	for [l, r] in replacements.array_windows() {
		if r.start_index < l.start_index + l.old_len {
			let fmt_range = |x: &Replacement| {
				if x.old_len == 0 {
					format!("{} (insertion)", x.start_index + 1)
				} else {
					format!("{}-{}", x.start_index + 1, x.start_index + x.old_len)
				}
			};
			return Err(EditError::apply(format!(
				"Overlapping hunks detected in {path} at lines {} and {}. Split hunks or add more \
				 context to avoid overlap.",
				fmt_range(l),
				fmt_range(r)
			)));
		}
	}
	Ok((replacements, warnings))
}

/// Codex's line-oriented ladder excludes comment-prefix, substring, fuzzy, and
/// narrowed recovery.
fn seek_apply_patch_sequence(
	lines: &[&str],
	pattern: &[&str],
	start: usize,
	eof: bool,
) -> Option<usize> {
	let end = lines.len().checked_sub(pattern.len())?;
	if start > end {
		return None;
	}
	let compares: [fn(&str, &str) -> bool; 4] = [
		|a, b| a == b,
		|a, b| js_trim_end(a) == js_trim_end(b),
		|a, b| js_trim(a) == js_trim(b),
		|a, b| normalize_unicode(a) == normalize_unicode(b),
	];
	let preferred = if eof { end } else { start };
	for from in [preferred, start] {
		for cmp in compares {
			if let Some(found) =
				(from..=end).find(|&i| matches_at(lines, pattern, i, |a, b| cmp(a, b)))
			{
				return Some(found);
			}
		}
		if preferred == start {
			break;
		}
	}
	None
}

fn compute_apply_patch_replacements(
	lines: &[&str],
	path: &str,
	hunks: &[DiffHunk],
) -> Result<Vec<Replacement>, EditError> {
	let (mut replacements, mut cursor) = (Vec::with_capacity(hunks.len()), 0);
	for hunk in hunks {
		if let Some(hint) = hunk.old_start_line.or(hunk.new_start_line) {
			if hint < 1 || hint as usize > lines.len() + 1 {
				return Err(EditError::apply(format!("Line hint {hint} is out of range for {path}")));
			}
			cursor = cursor.max(hint.saturating_sub(1) as usize);
		}
		if let Some(context) = &hunk.change_context {
			for anchor in context.split('\n') {
				cursor =
					seek_apply_patch_sequence(lines, &[anchor], cursor, false).ok_or_else(|| {
						EditError::apply(format!("Failed to find context '{anchor}' in {path}"))
					})? + 1;
			}
		}
		let found = if hunk.old_lines.is_empty() {
			if hunk.change_context.is_some() || hunk.old_start_line.or(hunk.new_start_line).is_some() {
				cursor
			} else {
				lines.len()
			}
		} else {
			seek_apply_patch_sequence(lines, &as_strs(&hunk.old_lines), cursor, hunk.is_end_of_file)
				.ok_or_else(|| {
					EditError::apply(format!(
						"Failed to find expected lines in {path}:\n{}",
						hunk.old_lines.join("\n")
					))
				})?
		};
		let matched = &lines[found..found + hunk.old_lines.len()];
		replacements.push(Replacement {
			start_index: found,
			old_len:     hunk.old_lines.len(),
			new_lines:   adjust_lines_indentation(&hunk.old_lines, matched, &hunk.new_lines),
		});
		cursor = found + hunk.old_lines.len();
	}
	Ok(replacements)
}

fn restore_trailing_nl(mut text: String, had_newline: bool) -> String {
	if had_newline && !text.ends_with('\n') {
		text.push('\n');
	} else if !had_newline {
		text.truncate(text.trim_end_matches('\n').len());
	}
	text
}

fn apply_hunks(
	content: &str,
	path: &str,
	hunks: &[DiffHunk],
	threshold: f64,
	allow_fuzzy: bool,
	first_match: bool,
) -> Result<(String, Vec<String>), EditError> {
	let had_newline = content.ends_with('\n');
	if !first_match && hunks.len() == 1 {
		let h = &hunks[0];
		if h.change_context.is_none()
			&& !h.has_context_lines
			&& !h.old_lines.is_empty()
			&& h.old_start_line.is_none()
			&& !h.is_end_of_file
		{
			let (next, warnings) = character_match(content, path, h, threshold, allow_fuzzy)?;
			return Ok((restore_trailing_nl(next, had_newline), warnings));
		}
	}
	let mut lines: Vec<&str> = content.split('\n').collect();
	if first_match && content.is_empty() {
		lines.clear();
	}
	let stripped = had_newline && lines.pop_if(|l| l.is_empty()).is_some();
	let (replacements, warnings) = if first_match {
		(compute_apply_patch_replacements(&lines, path, hunks)?, Vec::new())
	} else {
		compute_replacements(&lines, path, hunks, allow_fuzzy)?
	};
	let (mut out, mut copied) = (Vec::with_capacity(lines.len() + 1), 0);
	for r in &replacements {
		out.extend_from_slice(&lines[copied..r.start_index]);
		out.extend(r.new_lines.iter().map(String::as_str));
		copied = r.start_index + r.old_len;
	}
	out.extend_from_slice(&lines[copied..]);
	if first_match && out.is_empty() {
		return Ok((String::new(), warnings));
	}
	if stripped {
		out.push("");
	}
	Ok((restore_trailing_nl(out.join("\n"), had_newline), warnings))
}

fn validate_rename_path(
	path: &str,
	source: &Location,
	rename: Option<&str>,
	files: &mut dyn FileSource,
) -> Result<Option<Resolved>, EditError> {
	let Some(rename) = rename else {
		return Ok(None);
	};
	let dest = files.resolve(rename, false)?;
	if dest.location == *source {
		return Err(EditError::apply("rename path is the same as source path"));
	}
	if files.exists(&dest.location) {
		return Err(EditError::apply(format!(
			"Cannot rename {path} to {rename}: destination already exists."
		)));
	}
	Ok(Some(dest))
}

fn create_content(diff: Option<&str>) -> Result<String, EditError> {
	let norm = normalize_create_content(
		diff.ok_or_else(|| EditError::apply("Create operation requires diff (file content)"))?,
	);
	Ok(if norm.ends_with('\n') {
		norm
	} else {
		format!("{norm}\n")
	})
}

fn apply_update_diff(
	content: &str,
	path: &str,
	diff: Option<&str>,
	threshold: f64,
	allow_fuzzy: bool,
	first_match: bool,
) -> Result<(String, Vec<String>), EditError> {
	let diff = diff.ok_or_else(|| EditError::apply("Update operation requires diff (hunks)"))?;
	let hunks = if first_match {
		parse_apply_patch_hunks(diff)?
	} else {
		parse_diff_hunks(diff)?
	};
	if hunks.is_empty() {
		return Err(EditError::apply("Diff contains no hunks"));
	}
	apply_hunks(content, path, &hunks, threshold, allow_fuzzy, first_match)
}

fn stage_from_parts(
	input: &PatchInput<'_>,
	resolved: Resolved,
	read: Option<Arc<FileRead>>,
	after: Option<String>,
	warnings: Vec<String>,
	move_to: Option<Resolved>,
	use_new_encoding: bool,
) -> Result<StagedFile, EditError> {
	let before = read.as_ref().map_or_default(|v| v.text.clone());
	let source_path = move_to.as_ref().map_or(input.path, |v| v.display.as_str());
	let source =
		BlockContextSource { path: Some(source_path), lang: None, streaming: false };
	let line_diff = LineDiff::new(&before, after.as_deref().unwrap_or(""));
	let (unified, preview) = (line_diff.unified(None, &source), line_diff.numbered(None, &source));
	let persisted = match after.as_deref() {
		Some(text) if use_new_encoding || read.is_none() => Some(persist_new(&resolved, text)?),
		Some(text) if move_to.is_some() && read.as_ref().is_some_and(|r| r.text == text) => {
			Some(read.as_ref().unwrap().raw.clone())
		},
		Some(text) => Some(read.as_ref().unwrap().persist(text)?),
		None => None,
	};
	let mut staged =
		StagedFile::new(resolved.display.clone(), resolved.location, input.op.to_file_op());
	(staged.move_to, staged.existed, staged.before_raw) =
		(move_to, read.is_some(), read.as_ref().map(|v| v.raw.clone()));
	staged.before = before;
	staged.after = after.unwrap_or_else(|| staged.before.clone());
	(staged.persisted, staged.diff, staged.preview_diff, staged.first_changed_line) =
		(persisted, unified.diff, Some(preview.diff), unified.first_changed_line);
	(staged.header, staged.warnings) = (HeaderKind::Path, warnings);
	Ok(staged)
}

#[derive(Default)]
struct AppliedEntry {
	resolved:         Option<Resolved>,
	read:             Option<Arc<FileRead>>,
	after:            Option<String>,
	warnings:         Vec<String>,
	move_to:          Option<Resolved>,
	use_new_encoding: bool,
	undecodable:      bool,
}

fn apply_entry(
	input: &PatchInput<'_>,
	files: &mut dyn FileSource,
	allow_fuzzy: bool,
	threshold: f64,
	allow_create_overwrite: bool,
) -> Result<AppliedEntry, EditError> {
	let resolved = files.resolve(input.path, input.op != Operation::Create)?;
	let move_to = validate_rename_path(input.path, &resolved.location, input.rename, files)?;
	match input.op {
		Operation::Create => {
			let content = create_content(input.diff)?;
			// `try_read` runs the generated-file guard before decoding; invalid
			// UTF-8 means it exists.
			let exists = match files.try_read(&resolved) {
				Ok(read) => read.is_some(),
				Err(err) if err.is_invalid_utf8() => true,
				Err(err) => return Err(err),
			};
			if exists && !allow_create_overwrite {
				return Err(create_exists_error(input.path));
			}
			Ok(AppliedEntry {
				resolved: Some(resolved),
				after: Some(content),
				use_new_encoding: true,
				..AppliedEntry::default()
			})
		},
		Operation::Delete => match files.try_read(&resolved) {
			Ok(Some(read)) => Ok(AppliedEntry {
				resolved: Some(read.resolved.clone()),
				read: Some(read),
				..AppliedEntry::default()
			}),
			Ok(None) => Err(EditError::rejected(
				Rejection::FileNotFound,
				format!("File not found: {}", resolved.display),
			)),
			// Delete only needs existence, not decodable text.
			Err(err) if err.is_invalid_utf8() => Ok(AppliedEntry {
				resolved: Some(resolved),
				undecodable: true,
				..AppliedEntry::default()
			}),
			Err(err) => Err(err),
		},
		Operation::Update => {
			let diff = input
				.diff
				.ok_or_else(|| EditError::apply("Update operation requires diff (hunks)"))?;
			let read = files.read(input.path)?;
			let (after, warnings) =
				if input.first_match && move_to.is_some() && js_trim(diff).is_empty() {
					(read.text.clone(), Vec::new())
				} else {
					apply_update_diff(
						&read.text,
						input.path,
						Some(diff),
						threshold,
						allow_fuzzy,
						input.first_match,
					)?
				};
			Ok(AppliedEntry {
				resolved: Some(read.resolved.clone()),
				read: Some(read),
				after: Some(after),
				warnings,
				move_to,
				..AppliedEntry::default()
			})
		},
	}
}

/// Stage one patch entry without writing to disk.
pub fn stage_patch(
	input: PatchInput<'_>,
	files: &mut dyn FileSource,
	allow_fuzzy: bool,
	threshold: f64,
	allow_create_overwrite: bool,
) -> Result<StagedFile, EditError> {
	let e = apply_entry(&input, files, allow_fuzzy, threshold, allow_create_overwrite)?;
	let mut staged = stage_from_parts(
		&input,
		e.resolved.unwrap(),
		e.read,
		e.after,
		e.warnings,
		e.move_to,
		e.use_new_encoding,
	)?;
	staged.existed |= e.undecodable;
	Ok(staged)
}

/// Preview one patch entry, returning its error as model-facing text.
pub fn preview_patch(
	input: PatchInput<'_>,
	files: &mut dyn FileSource,
	allow_fuzzy: bool,
	threshold: f64,
	allow_create_overwrite: bool,
	streaming: bool,
) -> PreviewFile {
	let (display, rename) = (input.path.to_owned(), input.rename.map(str::to_owned));
	apply_entry(&input, files, allow_fuzzy, threshold, allow_create_overwrite)
		.and_then(|e| preview_entry(&input, e, streaming))
		.unwrap_or_else(|e| PreviewFile {
			display,
			error: Some(e.to_string()),
			rename,
			..PreviewFile::default()
		})
}

fn preview_entry(
	input: &PatchInput<'_>,
	entry: AppliedEntry,
	streaming: bool,
) -> Result<PreviewFile, EditError> {
	let resolved = entry.resolved.unwrap();
	if let Some(text) = entry.after.as_deref() {
		match &entry.read {
			Some(read) if !entry.use_new_encoding && read.is_notebook => {
				read.persist(text)?;
			},
			Some(_) if !entry.use_new_encoding => {},
			_ if resolved.location.is_notebook() => {
				persist_new(&resolved, text)?;
			},
			_ => {},
		}
	}
	let before = entry.read.as_ref().map_or("", |r| r.text.as_str());
	let source_path = entry
		.move_to
		.as_ref()
		.map_or(input.path, |v| v.display.as_str());
	let diff = generate_diff_string(
		before,
		entry.after.as_deref().unwrap_or(""),
		None,
		&BlockContextSource { path: Some(source_path), lang: None, streaming },
	);
	Ok(PreviewFile {
		display:            resolved.display,
		diff:               Some(diff.diff),
		first_changed_line: diff.first_changed_line,
		error:              None,
		op:                 Some(input.op.to_file_op()),
		rename:             entry.move_to.map(|v| v.display),
	})
}

fn entry_input<'a>(
	path: &'a str,
	entry: &'a EditEntry,
	first_match: bool,
) -> Result<PatchInput<'a>, EditError> {
	Ok(PatchInput {
		path,
		op: Operation::parse(entry.op.as_deref())?,
		rename: entry.rename.as_deref(),
		diff: entry.diff.as_deref(),
		first_match,
	})
}

impl ModeEngine for PatchEngine {
	fn mode(&self) -> EditMode {
		EditMode::Patch
	}

	fn preview(
		&self,
		args: &ArgSnapshot,
		streaming: bool,
		files: &mut dyn FileSource,
		_store: &EditStore,
	) -> Vec<PreviewFile> {
		let Some(path) = args.path.as_deref() else {
			return Vec::new();
		};
		let Some(entry) = args.edits.iter().find(|e| !streaming || e.closed) else {
			return Vec::new();
		};
		match entry_input(path, entry, self.first_match) {
			Ok(input) => vec![preview_patch(
				input,
				files,
				self.allow_fuzzy,
				self.fuzzy_threshold,
				true,
				streaming,
			)],
			Err(e) => vec![PreviewFile {
				display: path.to_owned(),
				error: Some(e.to_string()),
				..PreviewFile::default()
			}],
		}
	}

	fn stage(
		&self,
		args: &ArgSnapshot,
		files: &mut dyn FileSource,
		_store: &EditStore,
	) -> Result<Vec<StagedFile>, EditError> {
		let path = args
			.path
			.as_deref()
			.ok_or_else(|| EditError::parse("Patch path is required"))?;
		let entries: Vec<&EditEntry> = args
			.edits
			.iter()
			.filter(|e| e.closed || args.complete)
			.collect();
		if entries.is_empty() {
			return Err(EditError::apply("No files were modified."));
		}
		if entries.len() == 1 {
			return Ok(vec![stage_patch(
				entry_input(path, entries[0], self.first_match)?,
				files,
				self.allow_fuzzy,
				self.fuzzy_threshold,
				true,
			)?]);
		}
		let first = entry_input(path, entries[0], self.first_match)?;
		let resolved = files.resolve(path, first.op != Operation::Create)?;
		let needs_content = first.op == Operation::Update;
		let (initial, initially_existed) = match files.try_read(&resolved) {
			Ok(read) => {
				let existed = read.is_some();
				(read, existed)
			},
			Err(err) if err.is_invalid_utf8() && !needs_content => (None, true),
			Err(err) => return Err(err),
		};
		let (mut current, mut exists, mut final_op) = (
			initial.as_ref().map_or_default(|r| r.text.clone()),
			initially_existed,
			Operation::Update,
		);
		let (mut warnings, mut move_to, mut use_new_encoding) = (Vec::new(), None, false);
		for entry in entries {
			let input = entry_input(path, entry, self.first_match)?;
			if let Some(dest) = validate_rename_path(path, &resolved.location, input.rename, files)?
				&& input.op == Operation::Update
			{
				move_to = Some(dest);
			}
			match input.op {
				Operation::Create => {
					(current, exists, use_new_encoding) = (create_content(input.diff)?, true, true);
				},
				Operation::Delete if !exists => {
					return Err(EditError::rejected(
						Rejection::FileNotFound,
						format!("File not found: {path}"),
					));
				},
				Operation::Delete => exists = false,
				Operation::Update if !exists => {
					return Err(EditError::rejected(
						Rejection::FileNotFound,
						format!("File not found: {path}"),
					));
				},
				Operation::Update => {
					let (next, mut next_w) = apply_update_diff(
						&current,
						path,
						input.diff,
						self.fuzzy_threshold,
						self.allow_fuzzy,
						self.first_match,
					)?;
					current = next;
					warnings.append(&mut next_w);
				},
			}
			final_op = input.op;
		}
		let synthetic =
			PatchInput { path, op: final_op, rename: None, diff: None, first_match: self.first_match };
		let mut staged = stage_from_parts(
			&synthetic,
			resolved,
			initial,
			exists.then_some(current),
			warnings,
			move_to,
			use_new_encoding,
		)?;
		if !needs_content && initially_existed {
			staged.existed = true;
		}
		Ok(vec![staged])
	}

	fn inspect(&self, args: &ArgSnapshot) -> Inspection {
		let Some(path) = args.path.as_ref().filter(|p| !p.is_empty()) else {
			return Inspection::default();
		};
		let (mut digest, mut file_ops) = (None::<String>, Vec::new());
		for entry in &args.edits {
			if let Some(diff) = &entry.diff {
				let norm = normalize_to_lf(diff);
				let added = super::added_lines(norm.split('\n')).unwrap_or_else(|| {
					if entry.op.as_deref() == Some("create") {
						norm.into_owned()
					} else {
						String::new()
					}
				});
				match &mut digest {
					Some(cur) => {
						cur.push('\n');
						cur.push_str(&added);
					},
					None => digest = Some(added),
				}
			}
			if entry.op.as_deref() == Some("delete") {
				file_ops.push(FileOpIntent::Delete { path: path.clone() });
			}
			if let Some(rename) = &entry.rename
				&& entry.op.as_deref().is_none_or(|op| op == "update")
			{
				file_ops.push(FileOpIntent::Move { from: path.clone(), to: rename.clone() });
			}
		}
		Inspection {
			paths: vec![path.clone()],
			entries: digest.map_or_default(|v| vec![(path.clone(), v)]),
			file_ops,
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn inspect_digest_strips_create_prefixes() {
		let inspect = |diff: &str| {
			let args = ArgSnapshot {
				path: Some("a.txt".into()),
				edits: vec![EditEntry {
					op: Some("create".into()),
					diff: Some(diff.into()),
					..EditEntry::default()
				}],
				..ArgSnapshot::default()
			};
			PatchEngine { allow_fuzzy: false, fuzzy_threshold: 0.95, first_match: false }
				.inspect(&args)
				.entries
		};
		assert_eq!(inspect("+one\n+two"), vec![("a.txt".to_owned(), "one\ntwo".to_owned())]);
		assert_eq!(inspect("one\ntwo"), vec![("a.txt".to_owned(), "one\ntwo".to_owned())]);
	}

	#[test]
	fn trailing_newline_policy_is_preserved() {
		let hunk = DiffHunk {
			change_context:    None,
			old_start_line:    None,
			new_start_line:    None,
			has_context_lines: false,
			old_lines:         vec!["one".into()],
			new_lines:         vec!["two".into()],
			is_end_of_file:    false,
		};
		assert_eq!(
			apply_hunks("one\n", "a.txt", std::slice::from_ref(&hunk), 0.95, true, false)
				.unwrap()
				.0,
			"two\n"
		);
		assert_eq!(
			apply_hunks("one", "a.txt", &[hunk], 0.95, true, false)
				.unwrap()
				.0,
			"two"
		);
	}
}
