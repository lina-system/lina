//! Model-facing diff rendering and unified-diff hunk parsing.

use std::collections::{BTreeMap, BTreeSet};

use lina_agent_runtime_ast::block::{
	EnclosingBoundaryOptions, LineRange, enclosing_block_boundaries,
};
use lina_agent_runtime_diff::HunkLine;

use crate::{
	error::EditError,
	modes::hashline::{format::push_u32, syntax::exceeds_parse_budget},
	scan::{digits, keyword, space},
	text::normalize_to_lf,
};

const EOF_MARKER: &str = "*** End of File";
const MULTI_FILE_MARKERS: [&str; 4] =
	["*** Update File:", "*** Add File:", "*** Delete File:", "diff --git "];
const DIFF_METADATA_PREFIXES: [&str; 15] = [
	"*** Update File:",
	"*** Add File:",
	"*** Delete File:",
	"diff --git ",
	"index ",
	"--- ",
	"+++ ",
	"new file mode ",
	"deleted file mode ",
	"rename from ",
	"rename to ",
	"similarity index ",
	"dissimilarity index ",
	"old mode ",
	"new mode ",
];
const PREVIEW_ELISION_MARKER: &str = "…";

/// Rendered diff plus the 1-indexed first changed line in the new text.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DiffOutput {
	pub diff:               String,
	pub first_changed_line: Option<u32>,
}

/// Where the source came from, so tree-sitter can pick a grammar.
#[derive(Debug, Clone, Default)]
pub struct BlockContextSource<'a> {
	pub path:      Option<&'a str>,
	pub lang:      Option<&'a str>,
	/// Set while streaming to skip full tree-sitter block-context parses.
	pub streaming: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DiffPrefix {
	Added,
	Removed,
	Context,
}

impl DiffPrefix {
	const fn ch(self) -> char {
		match self {
			Self::Added => '+',
			Self::Removed => '-',
			Self::Context => ' ',
		}
	}
}

#[derive(Debug, PartialEq, Eq)]
enum Row<'a> {
	Line(DiffPrefix, u32, &'a str),
	Gap,
	Header(String),
	NoNewline,
}

impl Row<'_> {
	const fn is_change(&self) -> bool {
		matches!(self, Self::Line(DiffPrefix::Added | DiffPrefix::Removed, _, _))
	}

	const fn source_line(&self) -> Option<u32> {
		match self {
			Self::Line(DiffPrefix::Removed | DiffPrefix::Context, n, _) => Some(*n),
			_ => None,
		}
	}
}

fn render_rows(rows: &[Row<'_>]) -> String {
	if rows.is_empty() {
		return String::new();
	}
	let cap: usize = rows
		.iter()
		.map(|r| match r {
			Row::Line(_, _, s) => s.len() + 12,
			Row::Gap => 1,
			Row::Header(h) => h.len() + 1,
			Row::NoNewline => 28,
		})
		.sum();
	let mut out = String::with_capacity(cap);
	for (i, row) in rows.iter().enumerate() {
		if i > 0 {
			out.push('\n');
		}
		match row {
			Row::Line(prefix, n, text) => {
				out.push(prefix.ch());
				push_u32(&mut out, *n);
				out.push('|');
				out.push_str(text);
			},
			Row::Gap => {},
			Row::Header(h) => out.push_str(h),
			Row::NoNewline => out.push_str("\\ No newline at end of file"),
		}
	}
	out
}

fn normalize_gap_rows(rows: &mut Vec<Row<'_>>) {
	let mut w = 0;
	for r in 0..rows.len() {
		if !matches!(rows[r], Row::Gap) {
			rows.swap(w, r);
			w += 1;
			continue;
		}
		if w == 0 || matches!(rows[w - 1], Row::Gap) {
			continue;
		}
		let before = rows[..w].iter().rev().find_map(Row::source_line);
		let after = rows[r + 1..].iter().find_map(Row::source_line);
		if matches!((before, after), (Some(l), Some(r)) if r > l + 1) {
			rows[w] = Row::Gap;
			w += 1;
		}
	}
	rows.truncate(w);
}

fn insert_context_rows<'a>(rows: &mut Vec<Row<'a>>, context_lines: Vec<(u32, &'a str)>) {
	for (line_number, text) in context_lines {
		let row = Row::Line(DiffPrefix::Context, line_number, text);
		if rows.contains(&row) {
			continue;
		}
		let (mut insert_idx, mut prev_src, mut next_src) = (rows.len(), None, None);
		for (i, cand) in rows.iter().enumerate() {
			let Some(src) = cand.source_line() else {
				continue;
			};
			if src < line_number {
				prev_src = Some(src);
			} else {
				next_src = Some(src);
				insert_idx = i;
				break;
			}
		}
		let (mut start, mut end) = (insert_idx, insert_idx);
		while start > 0 && rows[start - 1].is_change() {
			start -= 1;
		}
		while end < rows.len() && rows[end].is_change() {
			end += 1;
		}
		if insert_idx > start && insert_idx < end {
			insert_idx = end;
		}
		let mut chunk = Vec::with_capacity(3);
		if prev_src.is_some_and(|p| line_number > p + 1) {
			chunk.push(Row::Gap);
		}
		chunk.push(row);
		if next_src.is_some_and(|n| n > line_number + 1) {
			chunk.push(Row::Gap);
		}
		rows.splice(insert_idx..insert_idx, chunk);
	}
}

fn add_block_context<'a>(
	rows: &mut Vec<Row<'a>>,
	old: &'a str,
	new: &'a str,
	old_rows: &[&'a str],
	new_rows: &[&'a str],
	source: &BlockContextSource<'_>,
) {
	if !source.streaming && !rows.is_empty() {
		let (mut old_vis, mut new_vis, mut changes, mut offset) =
			(BTreeSet::new(), BTreeSet::new(), Vec::new(), 0_i64);
		for row in rows.iter() {
			match *row {
				Row::Line(DiffPrefix::Removed, n, _) => {
					old_vis.insert(n);
					changes.push((i64::from(n) + offset, -1_i64));
					offset -= 1;
				},
				Row::Line(DiffPrefix::Added, n, _) => {
					new_vis.insert(n);
					changes.push((i64::from(n), 1_i64));
					offset += 1;
				},
				Row::Line(DiffPrefix::Context, n, _) => {
					old_vis.insert(n);
					if let Ok(line) = u32::try_from(i64::from(n) + offset) {
						new_vis.insert(line);
					}
				},
				Row::Gap | Row::Header(_) | Row::NoNewline => {},
			}
		}
		let mut ctx = BTreeMap::<u32, &'a str>::new();
		for (line, text) in block_context_borrowed(old, old_rows, &old_vis, source) {
			ctx.insert(line, text);
		}
		for (line, text) in block_context_borrowed(new, new_rows, &new_vis, source) {
			let n = i64::from(line);
			let shift: i64 = changes
				.iter()
				.filter(|(p, _)| *p <= n)
				.map(|(_, d)| d)
				.sum();
			if let Ok(old_line) = u32::try_from(n - shift) {
				ctx.entry(old_line).or_insert(text);
			}
		}
		insert_context_rows(rows, ctx.into_iter().collect());
	}
	normalize_gap_rows(rows);
}

fn strip_newlines<'a>(tokens: &[&'a str]) -> Vec<&'a str> {
	tokens
		.iter()
		.map(|t| t.strip_suffix('\n').unwrap_or(t))
		.collect()
}

/// Line diff of two texts, computed once and rendered in either format.
pub struct LineDiff<'a> {
	old:        &'a str,
	new:        &'a str,
	old_tokens: Vec<&'a str>,
	new_tokens: Vec<&'a str>,
	runs:       Vec<lina_agent_runtime_diff::Run>,
}

impl<'a> LineDiff<'a> {
	pub fn new(old: &'a str, new: &'a str) -> Self {
		Self::within(old, new, usize::MAX)
			.expect("a line diff always finishes within the total number of lines")
	}

	/// Skip a preview whose diff needs more than `max_edits` added or removed
	/// lines.
	pub fn within(old: &'a str, new: &'a str, max_edits: usize) -> Option<Self> {
		let old_tokens = lina_agent_runtime_diff::line_tokens_str(old);
		let new_tokens = lina_agent_runtime_diff::line_tokens_str(new);
		// Keep leading/trailing unchanged lines inside Myers so tie-breaking
		// alignment matches the un-trimmed sequence (blank lines / braces).
		let (old_ids, new_ids) = lina_agent_runtime_diff::intern(&old_tokens, &new_tokens);
		let runs = lina_agent_runtime_diff::myers_diff_within(&old_ids, &new_ids, max_edits)?;
		Some(Self { old, new, old_tokens, new_tokens, runs })
	}

	/// Numbered diff with nearby and enclosing-block context.
	pub fn numbered(
		&self,
		context_lines: Option<usize>,
		source: &BlockContextSource<'_>,
	) -> DiffOutput {
		let (old_rows, new_rows) =
			(strip_newlines(&self.old_tokens), strip_newlines(&self.new_tokens));
		let ctx = context_lines.unwrap_or(2);
		let mut out = Vec::new();
		let (mut old_ln, mut new_ln, mut old_pos, mut new_pos) = (1_u32, 1_u32, 0, 0);
		let (mut last_change, mut first_changed_line) = (false, None);

		for (i, run) in self.runs.iter().enumerate() {
			let count = run.count as usize;
			if run.added || run.removed {
				first_changed_line.get_or_insert(new_ln);
				let (prefix, slice, ln) = if run.added {
					new_pos += count;
					(DiffPrefix::Added, &new_rows[new_pos - count..new_pos], &mut new_ln)
				} else {
					old_pos += count;
					(DiffPrefix::Removed, &old_rows[old_pos - count..old_pos], &mut old_ln)
				};
				for &line in slice {
					out.push(Row::Line(prefix, *ln, line));
					*ln += 1;
				}
				last_change = true;
			} else {
				let raw = &new_rows[new_pos..new_pos + count];
				old_pos += count;
				new_pos += count;
				let next_change = self.runs.get(i + 1).is_some_and(|n| n.added || n.removed);
				if last_change || next_change {
					let emit = |out: &mut Vec<Row<'a>>, lines: &[&'a str], o: &mut u32, n: &mut u32| {
						for &line in lines {
							out.push(Row::Line(DiffPrefix::Context, *o, line));
							*o += 1;
							*n += 1;
						}
					};
					let skip = |k: usize, o: &mut u32, n: &mut u32| {
						let d = u32::try_from(k).unwrap_or(u32::MAX);
						*o += d;
						*n += d;
					};
					match (last_change, next_change) {
						(true, true) if raw.len() > ctx * 2 => {
							emit(&mut out, &raw[..ctx], &mut old_ln, &mut new_ln);
							skip(raw.len() - ctx * 2, &mut old_ln, &mut new_ln);
							emit(&mut out, &raw[raw.len() - ctx..], &mut old_ln, &mut new_ln);
						},
						(true, true) => emit(&mut out, raw, &mut old_ln, &mut new_ln),
						(false, true) => {
							let lead = raw.len().saturating_sub(ctx);
							skip(lead, &mut old_ln, &mut new_ln);
							emit(&mut out, &raw[lead..], &mut old_ln, &mut new_ln);
						},
						(true, false) => {
							let show = raw.len().min(ctx);
							emit(&mut out, &raw[..show], &mut old_ln, &mut new_ln);
							skip(raw.len() - show, &mut old_ln, &mut new_ln);
						},
						(false, false) => unreachable!(),
					}
				} else {
					let d = u32::try_from(count).unwrap_or(u32::MAX);
					old_ln += d;
					new_ln += d;
				}
				last_change = false;
			}
		}
		add_block_context(&mut out, self.old, self.new, &old_rows, &new_rows, source);
		DiffOutput { diff: render_rows(&out), first_changed_line }
	}

	/// Numbered unified hunks without file headers.
	pub fn unified(
		&self,
		context_lines: Option<usize>,
		source: &BlockContextSource<'_>,
	) -> DiffOutput {
		let ctx = u32::try_from(context_lines.unwrap_or(3)).unwrap_or(u32::MAX);
		let hunks = lina_agent_runtime_diff::structured_patch_hunk_rows(
			Some(ctx),
			&self.old_tokens,
			&self.new_tokens,
			&self.runs,
		);
		let mut out = Vec::new();
		let mut first_changed_line = None;
		for hunk in hunks {
			out.push(Row::Header(format!(
				"@@ -{},{} +{},{} @@",
				hunk.old_start, hunk.old_lines, hunk.new_start, hunk.new_lines
			)));
			let (mut o, mut n) = (hunk.old_start, hunk.new_start);
			for line in hunk.lines {
				match line {
					HunkLine::Removed(c) => {
						first_changed_line.get_or_insert(n);
						out.push(Row::Line(DiffPrefix::Removed, o, c));
						o += 1;
					},
					HunkLine::Added(c) => {
						first_changed_line.get_or_insert(n);
						out.push(Row::Line(DiffPrefix::Added, n, c));
						n += 1;
					},
					HunkLine::Context(c) => {
						out.push(Row::Line(DiffPrefix::Context, o, c));
						o += 1;
						n += 1;
					},
					HunkLine::NoNewlineAtEof => out.push(Row::NoNewline),
				}
			}
		}
		let (old_rows, new_rows) =
			(strip_newlines(&self.old_tokens), strip_newlines(&self.new_tokens));
		add_block_context(&mut out, self.old, self.new, &old_rows, &new_rows, source);
		DiffOutput { diff: render_rows(&out), first_changed_line }
	}
}

/// Generate a numbered diff with nearby and enclosing-block context.
pub fn generate_diff_string(
	old: &str,
	new: &str,
	context_lines: Option<usize>,
	source: &BlockContextSource<'_>,
) -> DiffOutput {
	LineDiff::new(old, new).numbered(context_lines, source)
}

fn native_block_context_borrowed<'a>(
	code: &str,
	full_lines: &[&'a str],
	visible: &BTreeSet<u32>,
	source: &BlockContextSource<'_>,
) -> Option<Vec<(u32, &'a str)>> {
	if (source.path.is_none() && source.lang.is_none())
		|| code.len() > crate::modes::hashline::syntax::MAX_PARSED_SOURCE_BYTES
	{
		return None;
	}
	let mut ranges: Vec<LineRange> = Vec::new();
	for &line in visible {
		match ranges.last_mut() {
			Some(prev) if line <= prev.end_line.saturating_add(1) => prev.end_line = line,
			_ => ranges.push(LineRange { start_line: line, end_line: line }),
		}
	}
	if ranges.is_empty() {
		return Some(Vec::new());
	}
	let boundaries = enclosing_block_boundaries(EnclosingBoundaryOptions {
		code: code.to_owned(),
		lang: source.lang.map(str::to_owned),
		path: source.path.map(str::to_owned),
		ranges,
	})
	.ok()??;
	Some(
		boundaries
			.into_iter()
			.filter(|ln| !visible.contains(ln))
			.map(|ln| {
				let text = usize::try_from(ln - 1)
					.ok()
					.and_then(|i| full_lines.get(i))
					.copied()
					.unwrap_or_default();
				(ln, text)
			})
			.collect(),
	)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ScanMode {
	Code,
	Single,
	Double,
	Template,
	BlockComment,
}

fn lexical_bracket_context<'a>(
	full_lines: &[&'a str],
	visible: &BTreeSet<u32>,
) -> Vec<(u32, &'a str)> {
	let mut context = BTreeMap::new();
	let mut stack: Vec<(char, u32, &'a str, bool)> = Vec::new();
	let (mut mode, mut escaped) = (ScanMode::Code, false);
	for (i, &line) in full_lines.iter().enumerate() {
		let ln = u32::try_from(i + 1).unwrap_or(u32::MAX);
		let line_vis = visible.contains(&ln);
		let mut chars = line.char_indices().peekable();
		while let Some((bi, ch)) = chars.next() {
			let next = chars.peek().map(|(_, v)| *v);
			match mode {
				ScanMode::BlockComment => {
					if ch == '*' && next == Some('/') {
						mode = ScanMode::Code;
						chars.next();
					}
				},
				ScanMode::Single | ScanMode::Double | ScanMode::Template => {
					if escaped {
						escaped = false;
					} else if ch == '\\' {
						escaped = true;
					} else if matches!(
						(mode, ch),
						(ScanMode::Single, '\'') | (ScanMode::Double, '"') | (ScanMode::Template, '`')
					) {
						mode = ScanMode::Code;
					}
				},
				ScanMode::Code => match ch {
					'/' if next == Some('/') => break,
					'/' if next == Some('*') => {
						mode = ScanMode::BlockComment;
						chars.next();
					},
					'#' if line.as_bytes()[..bi]
						.iter()
						.all(|b| matches!(b, b' ' | b'\t')) =>
					{
						break;
					},
					'\'' => {
						mode = ScanMode::Single;
						escaped = false;
					},
					'"' => {
						mode = ScanMode::Double;
						escaped = false;
					},
					'`' => {
						mode = ScanMode::Template;
						escaped = false;
					},
					'(' | '[' | '{' => stack.push((ch, ln, line, line_vis)),
					')' | ']' | '}' => {
						let opener = match ch {
							')' => '(',
							']' => '[',
							_ => '{',
						};
						if let Some(m) = stack.iter().rposition(|e| e.0 == opener) {
							let (_, mln, mtext, mvis) = stack.remove(m);
							stack.truncate(m);
							if line_vis && !mvis {
								context.insert(mln, mtext);
							}
							if mvis && !line_vis {
								context.insert(ln, line);
							}
						}
					},
					_ => {},
				},
			}
		}
		if matches!(mode, ScanMode::Single | ScanMode::Double) {
			mode = ScanMode::Code;
			escaped = false;
		}
	}
	for ln in visible {
		context.remove(ln);
	}
	context.into_iter().collect()
}

fn block_context_borrowed<'a>(
	code: &str,
	full_lines: &[&'a str],
	visible: &BTreeSet<u32>,
	source: &BlockContextSource<'_>,
) -> Vec<(u32, &'a str)> {
	if visible.is_empty() || (!full_lines.is_empty() && visible.len() >= full_lines.len()) {
		return Vec::new();
	}
	native_block_context_borrowed(code, full_lines, visible, source)
		.unwrap_or_else(|| lexical_bracket_context(full_lines, visible))
}

/// Resolve off-window block-boundary lines for a visible window.
pub fn find_block_context_lines(
	full_lines: &[&str],
	visible: &[u32],
	source: &BlockContextSource<'_>,
) -> Vec<(u32, String)> {
	let visible: BTreeSet<u32> = visible.iter().copied().collect();
	if visible.is_empty() || (!full_lines.is_empty() && visible.len() >= full_lines.len()) {
		return Vec::new();
	}
	let joined =
		(source.path.is_some() || source.lang.is_some()) && !exceeds_parse_budget(full_lines);
	let rows = if joined {
		native_block_context_borrowed(&full_lines.join("\n"), full_lines, &visible, source)
	} else {
		None
	};
	rows
		.unwrap_or_else(|| lexical_bracket_context(full_lines, &visible))
		.into_iter()
		.map(|(ln, text)| (ln, text.to_owned()))
		.collect()
}

/// Compact preview of a numbered diff for the model-visible result.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CompactDiffPreview {
	pub preview:       String,
	pub added_lines:   usize,
	pub removed_lines: usize,
}

#[derive(Debug, Clone, Default)]
pub struct CompactDiffOptions {
	pub max_added_run_context: Option<usize>,
	pub max_unchanged_run:     Option<usize>,
}

fn push_preview_line(out: &mut Vec<String>, line: &str) {
	let norm = if matches!(line, "" | "..." | PREVIEW_ELISION_MARKER | "+…") {
		PREVIEW_ELISION_MARKER
	} else {
		line
	};
	if norm == PREVIEW_ELISION_MARKER && out.last().is_none_or(|last| last == PREVIEW_ELISION_MARKER)
	{
		return;
	}
	out.push(norm.to_owned());
}

fn flush_added(out: &mut Vec<String>, run: &mut Vec<String>, edge: usize) {
	if run.len() <= edge * 2 + 1 {
		for line in run.drain(..) {
			push_preview_line(out, &line);
		}
		return;
	}
	for line in &run[..edge] {
		push_preview_line(out, line);
	}
	push_preview_line(out, PREVIEW_ELISION_MARKER);
	for line in &run[run.len() - edge..] {
		push_preview_line(out, line);
	}
	run.clear();
}

fn parse_compact_line(line: &str) -> Option<(DiffPrefix, i64, &str)> {
	let (kind, body) = match line.as_bytes().first().copied()? {
		b'+' => (DiffPrefix::Added, &line[1..]),
		b'-' => (DiffPrefix::Removed, &line[1..]),
		b' ' => (DiffPrefix::Context, &line[1..]),
		_ => return None,
	};
	let (num_str, content) = body.split_once('|')?;
	let s = num_str.trim_start();
	let (neg, rest) = match s.as_bytes().first().copied() {
		Some(b'-') => (true, &s[1..]),
		Some(b'+') => (false, &s[1..]),
		_ => (false, s),
	};
	let (digits_str, _) = digits(rest)?;
	let mag = digits_str.parse::<i64>().ok()?;
	Some((kind, if neg { mag.checked_neg()? } else { mag }, content))
}

/// Build a compact current-file preview from numbered diff rows.
pub fn build_compact_diff_preview(diff: &str, options: &CompactDiffOptions) -> CompactDiffPreview {
	let edge = options
		.max_added_run_context
		.or(options.max_unchanged_run)
		.unwrap_or(2)
		.max(1);
	let (mut added_lines, mut removed_lines) = (0_usize, 0_usize);
	let (mut formatted, mut added_run) = (Vec::new(), Vec::new());
	for line in if diff.is_empty() {
		Vec::new()
	} else {
		diff.split('\n').collect()
	} {
		let Some((kind, num, content)) = parse_compact_line(line) else {
			flush_added(&mut formatted, &mut added_run, edge);
			push_preview_line(&mut formatted, line);
			continue;
		};
		match kind {
			DiffPrefix::Added => {
				added_lines += 1;
				added_run.push(format!("{num}:{content}"));
			},
			DiffPrefix::Removed => {
				flush_added(&mut formatted, &mut added_run, edge);
				removed_lines += 1;
			},
			DiffPrefix::Context => {
				flush_added(&mut formatted, &mut added_run, edge);
				let new_num = num + i64::try_from(added_lines).unwrap_or(i64::MAX)
					- i64::try_from(removed_lines).unwrap_or(i64::MAX);
				push_preview_line(&mut formatted, &format!("{new_num}:{content}"));
			},
		}
	}
	flush_added(&mut formatted, &mut added_run, edge);
	while formatted
		.last()
		.is_some_and(|l| l == PREVIEW_ELISION_MARKER)
	{
		formatted.pop();
	}
	CompactDiffPreview { preview: formatted.join("\n"), added_lines, removed_lines }
}

/// One hunk of a `patch`-mode diff body.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DiffHunk {
	pub change_context:    Option<String>,
	pub old_start_line:    Option<u32>,
	pub new_start_line:    Option<u32>,
	pub has_context_lines: bool,
	pub old_lines:         Vec<String>,
	pub new_lines:         Vec<String>,
	pub is_end_of_file:    bool,
}

fn is_diff_content_line(line: &str) -> bool {
	match line.as_bytes().first() {
		Some(b' ') => true,
		Some(b'+') => !line.starts_with("+++ "),
		Some(b'-') => !line.starts_with("--- "),
		_ => false,
	}
}

fn has_prefix(line: &str, prefixes: &[&str]) -> bool {
	prefixes.iter().any(|p| line.starts_with(p))
}

fn is_wrapper(line: &str) -> bool {
	matches!(line, "***" | "*** Begin Patch" | "*** End Patch")
		|| line.starts_with("*** Begin Patch")
		|| line.starts_with("*** End Patch")
}

/// Strip wrapper/metadata lines and trailing blank rows from a diff body.
pub fn normalize_diff(diff: &str) -> String {
	let mut lines: Vec<&str> = diff.split('\n').collect();
	while lines
		.pop_if(|l| l.is_empty() || (l.trim().is_empty() && !is_diff_content_line(l)))
		.is_some()
	{}
	if lines.first().is_some_and(|l| is_wrapper(l.trim())) {
		lines.remove(0);
	}
	lines.pop_if(|l| is_wrapper(l.trim()));
	lines.retain(|l| is_diff_content_line(l) || !has_prefix(l.trim(), &DIFF_METADATA_PREFIXES));
	lines.join("\n")
}

/// Strip a uniform `+` prefix from create-file content.
pub fn normalize_create_content(content: &str) -> String {
	let normalized = normalize_to_lf(content);
	let content = normalized.as_ref();
	let lines: Vec<&str> = content.split('\n').collect();
	if lines.iter().any(|l| !l.is_empty())
		&& lines.iter().all(|l| l.is_empty() || l.starts_with('+'))
	{
		return lines
			.into_iter()
			.map(|l| {
				l.strip_prefix("+ ")
					.or_else(|| l.strip_prefix('+'))
					.unwrap_or(l)
			})
			.collect::<Vec<_>>()
			.join("\n");
	}
	content.to_owned()
}

fn range_token(s: &str) -> Option<(&str, &str)> {
	let (start, rest) = digits(s)?;
	match rest.strip_prefix(',') {
		Some(count) => Some((start, digits(count)?.1)),
		None => Some((start, rest)),
	}
}

fn parse_unified_header(line: &str) -> Option<(u32, u32, Option<String>)> {
	let (old_s, rest) = range_token(line.strip_prefix("@@")?.trim_start().strip_prefix('-')?)?;
	let (new_s, rest) = range_token(space(rest)?.strip_prefix('+')?)?;
	let ctx = rest.trim_start().strip_prefix("@@")?.trim();
	Some((old_s.parse().ok()?, new_s.parse().ok()?, (!ctx.is_empty()).then(|| ctx.to_owned())))
}

fn parse_line_hint(line: &str) -> Option<u32> {
	let rest = keyword(line, "line")?;
	let rest = keyword(rest, "s").unwrap_or(rest);
	let (start, rest) = digits(space(rest)?)?;
	let rest = match rest.trim_start().strip_prefix('-') {
		Some(end) => digits(end.trim_start())?.1,
		None => rest,
	};
	(rest.is_empty() || rest.trim_start() == "@@").then(|| start.parse().unwrap_or(0))
}

fn is_top_of_file_hint(line: &str) -> bool {
	["top", "start", "beginning"].iter().any(|w| {
		keyword(line, w)
			.and_then(space)
			.and_then(|r| keyword(r, "of"))
			.and_then(space)
			.is_some_and(|r| r.eq_ignore_ascii_case("file"))
	})
}

fn numbered_line(line: &str) -> Option<(u32, usize)> {
	let (num, rest) = digits(line.trim_start())?;
	if num.len() > 6 {
		return None;
	}
	let body = space(rest)?;
	let offset = if body.is_empty() {
		let (last, _) = rest.char_indices().next_back()?;
		if last == 0 {
			return None;
		}
		line.len() - rest.len() + last
	} else {
		line.len() - body.len()
	};
	Some((num.parse().ok()?, offset))
}

fn parse_error(msg: impl AsRef<str>, line_number: u32) -> EditError {
	EditError::Parse {
		message: format!("Line {line_number}: {}", msg.as_ref()),
		line:    Some(line_number),
	}
}

fn strip_line_number_prefixes(hunk: &mut DiffHunk) {
	let (mut nonempty, mut sequential, mut prev, mut prefixes) = (0_usize, 0, None, Vec::new());
	for (i, line) in hunk.old_lines.iter().chain(&hunk.new_lines).enumerate() {
		if line.trim().is_empty() {
			continue;
		}
		nonempty += 1;
		if let Some((num, offset)) = numbered_line(line) {
			sequential += usize::from(prev.is_some_and(|v| num == v + 1));
			prev = Some(num);
			prefixes.push((i, offset));
		}
	}
	let matched = prefixes.len();
	if matched < 2_usize.max((nonempty * 6).div_ceil(10)) || sequential < matched - 2 {
		return;
	}
	let old_len = hunk.old_lines.len();
	for (i, offset) in prefixes {
		let line = if i < old_len {
			&mut hunk.old_lines[i]
		} else {
			&mut hunk.new_lines[i - old_len]
		};
		line.replace_range(..offset, "");
	}
}

fn parse_one_hunk(
	lines: &[&str],
	line_number: u32,
	allow_missing_context: bool,
	recover_line_numbers: bool,
) -> Result<(DiffHunk, usize), EditError> {
	if lines.is_empty() {
		return Err(parse_error("Diff does not contain any lines", line_number));
	}
	let mut contexts = Vec::new();
	let (mut old_start, mut new_start) = (None, None);
	let mut start_idx = 1;
	let trimmed = lines[0].trim_end();
	let is_header = lines[0].starts_with("@@");
	if is_header
		&& (trimmed == "@@"
			|| trimmed
				.strip_circumfix("@@", "@@")
				.is_some_and(|m| m.trim().is_empty()))
	{
	} else if let Some((o, n, ctx)) = is_header.then(|| parse_unified_header(trimmed)).flatten() {
		if o < 1 || n < 1 {
			return Err(parse_error("Line numbers in @@ header must be >= 1", line_number));
		}
		if let Some(c) = ctx {
			contexts.push(c);
		}
		old_start = Some(o);
		new_start = Some(n);
	} else if let Some(ctx_val) = is_header.then(|| trimmed.strip_prefix("@@ ")).flatten() {
		let norm = ctx_val
			.trim()
			.strip_prefix("@@")
			.map_or_else(|| ctx_val.trim(), str::trim_start);
		if let Some(v) = parse_line_hint(norm) {
			if v < 1 {
				return Err(parse_error("Line hint must be >= 1", line_number));
			}
			old_start = Some(v);
			new_start = Some(v);
		} else if is_top_of_file_hint(norm) {
			old_start = Some(1);
			new_start = Some(1);
		} else if !ctx_val.trim().is_empty() {
			contexts.push(ctx_val.to_owned());
		}
	} else if is_header {
		let ctx_val = trimmed[2..].trim();
		if !ctx_val.is_empty() {
			contexts.push(ctx_val.to_owned());
		}
	} else if allow_missing_context {
		start_idx = 0;
	} else {
		return Err(parse_error(
			format!("Expected hunk to start with @@ context marker, got: '{}'", lines[0]),
			line_number,
		));
	}
	while start_idx < lines.len() {
		let next = lines[start_idx].trim_end();
		if let Some(nested) = next.strip_prefix("@@ ") {
			if !nested.trim().is_empty() {
				contexts.push(nested.to_owned());
			}
		} else if next != "@@" {
			break;
		}
		start_idx += 1;
	}
	if start_idx >= lines.len() {
		return Err(parse_error("Hunk does not contain any lines", line_number + 1));
	}
	let mut hunk = DiffHunk {
		change_context: (!contexts.is_empty()).then(|| contexts.join("\n")),
		old_start_line: old_start,
		new_start_line: new_start,
		..DiffHunk::default()
	};
	let mut parsed = 0_usize;
	for i in start_idx..lines.len() {
		let line = lines[i];
		if line.is_empty()
			&& parsed > 0
			&& lines
				.get(i + 1)
				.is_some_and(|n| n.trim_start().starts_with("@@"))
		{
			break;
		}
		if !is_diff_content_line(line)
			&& line.trim_end() == EOF_MARKER
			&& line.starts_with(EOF_MARKER)
		{
			if parsed == 0 {
				return Err(parse_error("Hunk does not contain any lines", line_number + 1));
			}
			hunk.is_end_of_file = true;
			parsed += 1;
			break;
		}
		if matches!(line.trim(), "..." | "…") {
			hunk.has_context_lines = true;
			parsed += 1;
			continue;
		}
		match line.as_bytes().first().copied() {
			None => {
				hunk.has_context_lines = true;
				hunk.old_lines.push(String::new());
				hunk.new_lines.push(String::new());
			},
			Some(b' ') => {
				hunk.has_context_lines = true;
				hunk.old_lines.push(line[1..].to_owned());
				hunk.new_lines.push(line[1..].to_owned());
			},
			Some(b'+') => hunk.new_lines.push(line[1..].to_owned()),
			Some(b'-') => hunk.old_lines.push(line[1..].to_owned()),
			_ if !line.starts_with("@@") => {
				hunk.has_context_lines = true;
				hunk.old_lines.push(line.to_owned());
				hunk.new_lines.push(line.to_owned());
			},
			_ if parsed == 0 => {
				return Err(parse_error(
					format!(
						"Unexpected line in hunk: '{line}'. Lines must start with ' ' (context), '+' \
						 (add), or '-' (remove)"
					),
					line_number + 1,
				));
			},
			_ => break,
		}
		parsed += 1;
	}
	if parsed == 0 {
		return Err(parse_error(
			"Hunk does not contain any lines",
			line_number + u32::try_from(start_idx).unwrap_or(u32::MAX),
		));
	}
	if recover_line_numbers {
		strip_line_number_prefixes(&mut hunk);
	}
	Ok((hunk, parsed + start_idx))
}

fn count_multi_file_markers(diff: &str) -> usize {
	let mut counts = BTreeMap::<&str, usize>::new();
	let mut paths = BTreeSet::new();
	for line in diff.split('\n') {
		if is_diff_content_line(line) {
			continue;
		}
		let trimmed = line.trim();
		for marker in MULTI_FILE_MARKERS {
			if let Some(rest) = trimmed.strip_prefix(marker) {
				let path = if marker == "diff --git " {
					let mut parts = rest.split_whitespace();
					let first = parts.next();
					parts.next().or(first).map(|c| {
						c.strip_prefix("a/")
							.or_else(|| c.strip_prefix("b/"))
							.unwrap_or(c)
					})
				} else {
					Some(rest.trim())
				};
				if let Some(p) = path.filter(|p| !p.is_empty()) {
					paths.insert(p);
				}
				*counts.entry(marker).or_default() += 1;
				break;
			}
		}
	}
	if paths.is_empty() {
		counts.values().copied().max().unwrap_or_default()
	} else {
		paths.len()
	}
}

/// Parse JSON patch hunks, recovering numbered read output when present.
pub fn parse_diff_hunks(diff: &str) -> Result<Vec<DiffHunk>, EditError> {
	parse_hunks(diff, true)
}

/// Codex `apply_patch` preserves numeric prefixes as literal content.
pub(crate) fn parse_apply_patch_hunks(diff: &str) -> Result<Vec<DiffHunk>, EditError> {
	parse_hunks(diff, false)
}

fn parse_hunks(diff: &str, recover_line_numbers: bool) -> Result<Vec<DiffHunk>, EditError> {
	// Normalize CRLF so rows match LF files and never write `\r` as content.
	let diff = normalize_to_lf(diff);
	let multi = count_multi_file_markers(&diff);
	if multi > 1 {
		return Err(EditError::Apply(format!(
			"Diff contains {multi} file markers. Single-file patches cannot contain multi-file \
			 markers."
		)));
	}
	let normalized = normalize_diff(&diff);
	let lines: Vec<&str> = normalized.split('\n').collect();
	let (mut hunks, mut i) = (Vec::new(), 0);
	while i < lines.len() {
		let line = lines[i];
		let trimmed = line.trim();
		if trimmed.is_empty() {
			i += 1;
			continue;
		}
		if !matches!(line.as_bytes().first(), Some(b' ' | b'+' | b'-'))
			&& DIFF_METADATA_PREFIXES
				.iter()
				.filter(|p| !p.starts_with("*** "))
				.any(|p| trimmed.starts_with(p))
		{
			i += 1;
			continue;
		}
		if trimmed.starts_with("@@") && lines[i + 1..].iter().all(|n| n.trim().is_empty()) {
			break;
		}
		let (hunk, consumed) = parse_one_hunk(
			&lines[i..],
			u32::try_from(i + 1).unwrap_or(u32::MAX),
			true,
			recover_line_numbers,
		)?;
		hunks.push(hunk);
		i += consumed;
	}
	Ok(hunks)
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::modes::hashline::syntax::MAX_PARSED_SOURCE_BYTES;

	fn source(path: &str) -> BlockContextSource<'_> {
		BlockContextSource { path: Some(path), lang: None, streaming: false }
	}

	#[test]
	fn collapses_unchanged_lines_between_distant_edits() {
		let old_lines = (1..=20)
			.map(|line| format!("line {line}"))
			.collect::<Vec<_>>();
		let mut new_lines = old_lines.clone();
		new_lines[1] = "line 2 changed".to_owned();
		new_lines[17] = "line 18 changed".to_owned();
		let result = generate_diff_string(
			&old_lines.join("\n"),
			&new_lines.join("\n"),
			Some(2),
			&BlockContextSource::default(),
		);
		let lines = result.diff.split('\n').collect::<Vec<_>>();
		assert!(
			!lines
				.iter()
				.any(|line| line.ends_with("|...") || line.ends_with("|…"))
		);
		let line_four = lines.iter().position(|line| *line == " 4|line 4").unwrap();
		assert_eq!(lines[line_four + 1], " 16|line 16");
		assert!(lines.contains(&"-2|line 2"));
		assert!(lines.contains(&"+2|line 2 changed"));
		assert!(lines.contains(&"-18|line 18"));
		assert!(lines.contains(&"+18|line 18 changed"));
		assert!(!lines.contains(&" 8|line 8"));
		assert!(!lines.contains(&" 12|line 12"));
	}

	#[test]
	fn adds_matching_bracket_line_beyond_context() {
		let old = [
			"function outer() {",
			"  const value = 1;",
			"  const two = 2;",
			"  const three = 3;",
			"  const four = 4;",
			"  return value + two + three + four;",
			"}",
		];
		let mut new = old;
		new[0] = "function renamed() {";
		let result =
			generate_diff_string(&old.join("\n"), &new.join("\n"), Some(1), &source("sample.ts"));
		let lines = result.diff.split('\n').collect::<Vec<_>>();
		assert!(lines.contains(&"-1|function outer() {"));
		assert!(lines.contains(&"+1|function renamed() {"));
		assert!(lines.contains(&""));
		assert!(!lines.contains(&"..."));
		assert!(lines.contains(&" 7|}"));
		assert!(!lines.contains(&" 5|  const four = 4;"));
		assert!(!lines.contains(&" 6|  return value + two + three + four;"));
	}

	#[test]
	fn normalizes_gap_rows_around_block_context() {
		let old = [
			"function alpha() {",
			"  const a1 = 1;",
			"  const a2 = 2;",
			"  const a3 = 3;",
			"  const a4 = 4;",
			"  return a1;",
			"}",
			"// spacer",
			"function beta() {",
			"  const b1 = 1;",
			"  const b2 = 2;",
			"  const b3 = 3;",
			"  const b4 = 4;",
			"  return b1;",
			"}",
		];
		let mut new = old;
		new[1] = "  const a1 = 100;";
		new[13] = "  return b1 + 1;";
		let result =
			generate_diff_string(&old.join("\n"), &new.join("\n"), Some(1), &source("sample.ts"));
		let lines = result.diff.split('\n').collect::<Vec<_>>();
		let closer = lines.iter().position(|line| *line == " 7|}").unwrap();
		let opener = lines
			.iter()
			.position(|line| *line == " 9|function beta() {")
			.unwrap();
		assert!(opener > closer);
		assert_eq!(lines[closer - 1], "");
		assert_eq!(lines[closer + 1], "");
		assert_eq!(lines[opener - 1], "");
		assert_eq!(lines[opener + 1], "");
		assert!(!lines.windows(2).any(|pair| pair == ["", ""]));
		assert_ne!(lines.first(), Some(&""));
		assert_ne!(lines.last(), Some(&""));
	}

	#[test]
	fn drops_gap_between_contiguous_boundaries() {
		let old = [
			"function alpha() {",
			"  const a1 = 1;",
			"  const a2 = 2;",
			"  const a3 = 3;",
			"  const a4 = 4;",
			"  return a1;",
			"}",
			"function beta() {",
			"  const b1 = 1;",
			"  const b2 = 2;",
			"  const b3 = 3;",
			"  const b4 = 4;",
			"  return b1;",
			"}",
		];
		let mut new = old;
		new[1] = "  const a1 = 100;";
		new[12] = "  return b1 + 1;";
		let result =
			generate_diff_string(&old.join("\n"), &new.join("\n"), Some(1), &source("sample.ts"));
		let lines = result.diff.split('\n').collect::<Vec<_>>();
		let closer = lines.iter().position(|line| *line == " 7|}").unwrap();
		let opener = lines
			.iter()
			.position(|line| *line == " 8|function beta() {")
			.unwrap();
		assert_eq!(opener, closer + 1);
	}

	#[test]
	fn translates_new_block_context_to_old_line_numbers() {
		let old = [
			"function outer() {",
			"  const a = 1;",
			"  const keep = 2;",
			"  const b = 3;",
			"  return a + keep + b;",
			"}",
		];
		let new = [
			"function outer() {",
			"  const a = 10;",
			"  const a2 = 11;",
			"  const keep = 2;",
			"  const b = 30;",
			"  const b2 = 31;",
			"  return a + keep + b;",
			"}",
		];
		let result =
			generate_diff_string(&old.join("\n"), &new.join("\n"), Some(1), &source("sample.ts"));
		let lines = result.diff.split('\n').collect::<Vec<_>>();
		assert_eq!(
			lines
				.iter()
				.filter(|line| line.ends_with("|}"))
				.copied()
				.collect::<Vec<_>>(),
			[" 6|}"]
		);
		let context_numbers = lines
			.iter()
			.filter(|line| line.starts_with(' '))
			.map(|line| line[1..].split('|').next().unwrap().parse::<u32>().unwrap())
			.collect::<Vec<_>>();
		let mut sorted = context_numbers.clone();
		sorted.sort_unstable();
		assert_eq!(context_numbers, sorted);
		assert_eq!(
			lines
				.iter()
				.filter(|line| line.contains("|  const keep = 2;"))
				.copied()
				.collect::<Vec<_>>(),
			[" 3|  const keep = 2;"]
		);
	}

	#[test]
	fn oversized_source_keeps_bracket_context_without_parsing() {
		let filler = format!("    \"{}\",", "x".repeat(500));
		let mut old = vec![
			"{",
			"  \"head\": {",
			"    \"a\": 1,",
			"    \"b\": 2,",
			"    \"c\": 3,",
			"    \"d\": 4",
			"  },",
		];
		old.push("  \"filler\": [");
		old.extend(std::iter::repeat_n(filler.as_str(), 10_000));
		old.extend(["    \"end\"", "  ]", "}"]);
		let mut new = old.clone();
		new[2] = "    \"a\": 10,";
		let (old, new) = (old.join("\n"), new.join("\n"));
		assert!(old.len() > MAX_PARSED_SOURCE_BYTES);
		let result = generate_diff_string(&old, &new, Some(1), &source("data.json"));
		let lines = result.diff.split('\n').collect::<Vec<_>>();
		assert!(lines.contains(&"+3|    \"a\": 10,"));
		assert!(lines.contains(&" 7|  },"));
	}

	#[test]
	fn compact_preview_counts_and_renumbers() {
		let diff = [" 1|alpha", "-2|beta", "+2|DELTA", "+3|EPSILON", " 3|gamma"].join("\n");
		let preview = build_compact_diff_preview(&diff, &CompactDiffOptions::default());
		assert_eq!(preview.preview, "1:alpha\n2:DELTA\n3:EPSILON\n4:gamma");
		assert_eq!(preview.added_lines, 2);
		assert_eq!(preview.removed_lines, 1);
	}

	#[test]
	fn compact_preview_renumbers_after_range_expansion() {
		let diff =
			[" 1|a1", " 2|a2", "-3|a3", "-4|a4", "+3|X", "+4|Y", "+5|Z", " 5|a5", " 6|a6", " 7|a7"]
				.join("\n");
		let preview = build_compact_diff_preview(&diff, &CompactDiffOptions::default());
		assert_eq!(preview.preview.split('\n').collect::<Vec<_>>(), [
			"1:a1", "2:a2", "3:X", "4:Y", "5:Z", "6:a5", "7:a6", "8:a7"
		]);
	}

	#[test]
	fn compact_preview_collapses_long_added_runs() {
		let diff = (0..7)
			.map(|index| format!("+{}|line {}", 10 + index, index + 1))
			.collect::<Vec<_>>()
			.join("\n");
		let preview = build_compact_diff_preview(&diff, &CompactDiffOptions::default());
		assert_eq!(preview.preview, "10:line 1\n11:line 2\n…\n15:line 6\n16:line 7");
		assert_eq!((preview.added_lines, preview.removed_lines), (7, 0));
	}

	#[test]
	fn compact_preview_honors_added_run_options() {
		let diff = (0..8)
			.map(|index| format!("+{}|line {}", 1 + index, index + 1))
			.collect::<Vec<_>>()
			.join("\n");
		let options =
			CompactDiffOptions { max_added_run_context: Some(1), max_unchanged_run: Some(3) };
		assert_eq!(build_compact_diff_preview(&diff, &options).preview, "1:line 1\n…\n8:line 8");
		let alias =
			CompactDiffOptions { max_added_run_context: None, max_unchanged_run: Some(1) };
		assert_eq!(build_compact_diff_preview(&diff, &alias).preview, "1:line 1\n…\n8:line 8");
	}

	#[test]
	fn compact_preview_normalizes_separators() {
		let preview = build_compact_diff_preview(
			" 1|alpha\n...\n...\n…\n 20|omega",
			&CompactDiffOptions::default(),
		);
		assert_eq!(preview.preview, "1:alpha\n…\n20:omega");
		let preview = build_compact_diff_preview(
			"\n 1|alpha\n\n-5|beta\n\n 9|gamma\n\n-12|omitted",
			&CompactDiffOptions::default(),
		);
		assert_eq!(preview.preview, "1:alpha\n…\n8:gamma");
		assert_eq!(preview.removed_lines, 2);
	}

	#[test]
	fn parses_simple_and_multiple_hunks() {
		let hunks = parse_diff_hunks("@@ def f():\n-    pass\n+    return 123").unwrap();
		assert_eq!(hunks.len(), 1);
		assert_eq!(hunks[0].change_context.as_deref(), Some("def f():"));
		assert_eq!(hunks[0].old_lines, ["    pass"]);
		assert_eq!(hunks[0].new_lines, ["    return 123"]);
		assert_eq!(
			parse_diff_hunks("@@\n-bar\n+BAR\n@@\n-qux\n+QUX")
				.unwrap()
				.len(),
			2
		);
	}

	#[test]
	fn parses_context_and_eof_markers() {
		let hunks = parse_diff_hunks("@@\n foo\n-bar\n+baz\n qux").unwrap();
		assert_eq!(hunks[0].old_lines, ["foo", "bar", "qux"]);
		assert_eq!(hunks[0].new_lines, ["foo", "baz", "qux"]);
		assert!(
			parse_diff_hunks("@@\n+new line").unwrap()[0]
				.change_context
				.is_none()
		);
		assert!(parse_diff_hunks("@@\n+line\n*** End of File").unwrap()[0].is_end_of_file);
	}

	#[test]
	fn parses_headers_hints_and_wrappers() {
		let hunk = parse_diff_hunks(
			"*** Begin Patch\n*** Update File: a.txt\n@@ -12,2 +13,3 @@ name\n-old\n+new\n*** End \
			 Patch",
		)
		.unwrap()
		.remove(0);
		assert_eq!((hunk.old_start_line, hunk.new_start_line), (Some(12), Some(13)));
		assert_eq!(hunk.change_context.as_deref(), Some("name"));
		let hint = parse_diff_hunks("@@ lines 7-9\n-a\n+b").unwrap().remove(0);
		assert_eq!((hint.old_start_line, hint.new_start_line), (Some(7), Some(7)));
		let top = parse_diff_hunks("@@ top of file\n-a\n+b")
			.unwrap()
			.remove(0);
		assert_eq!((top.old_start_line, top.new_start_line), (Some(1), Some(1)));
	}

	#[test]
	fn normalizes_diff_and_create_content() {
		assert_eq!(
			normalize_diff("*** Begin Patch\n*** Update File: a\n@@\n-old\n+new\n*** End Patch\n"),
			"@@\n-old\n+new"
		);
		assert_eq!(normalize_create_content("+ one\n+two\n"), "one\ntwo\n");
		assert_eq!(normalize_create_content("one\n+two"), "one\n+two");
	}

	#[test]
	fn rejects_multi_file_diff() {
		let error =
			parse_diff_hunks("diff --git a/a b/a\n@@\n-a\n+b\ndiff --git a/b b/b\n@@\n-c\n+d")
				.unwrap_err();
		assert_eq!(
			error.to_string(),
			"Diff contains 2 file markers. Single-file patches cannot contain multi-file markers."
		);
	}

	#[test]
	fn generates_numbered_unified_diff() {
		let result =
			LineDiff::new("a\nb\nc\n", "a\nB\nc\n").unified(Some(1), &BlockContextSource::default());
		assert_eq!(result.diff, "@@ -1,3 +1,3 @@\n 1|a\n-2|b\n+2|B\n 3|c");
		assert_eq!(result.first_changed_line, Some(2));
	}

	#[test]
	fn unified_diff_omits_duplicate_and_boundary_gap_rows() {
		let old = [
			"function alpha() {",
			"  const a1 = 1;",
			"  const a2 = 2;",
			"  const a3 = 3;",
			"  const a4 = 4;",
			"  return a1;",
			"}",
			"// spacer",
			"function beta() {",
			"  const b1 = 1;",
			"  const b2 = 2;",
			"  const b3 = 3;",
			"  const b4 = 4;",
			"  return b1;",
			"}",
		];
		let mut new = old;
		new[1] = "  const a1 = 100;";
		new[13] = "  return b1 + 1;";

		let result =
			LineDiff::new(&old.join("\n"), &new.join("\n")).unified(Some(1), &source("sample.ts"));
		let lines = result.diff.split('\n').collect::<Vec<_>>();
		let closer = lines.iter().position(|line| *line == " 7|}").unwrap();
		let opener = lines
			.iter()
			.position(|line| *line == " 9|function beta() {")
			.unwrap();
		assert!(opener > closer);
		assert_eq!(lines[closer - 1], "");
		assert_eq!(lines[closer + 1], "");
		assert_eq!(lines[opener - 1], "");
		assert_eq!(lines[opener + 1], "");
		assert!(!lines.windows(2).any(|pair| pair == ["", ""]));
		assert_ne!(lines.first(), Some(&""));
		assert_ne!(lines.last(), Some(&""));

		let contiguous_old = [
			"function alpha() {",
			"  const a1 = 1;",
			"  const a2 = 2;",
			"  const a3 = 3;",
			"  const a4 = 4;",
			"  return a1;",
			"}",
			"function beta() {",
			"  const b1 = 1;",
			"  const b2 = 2;",
			"  const b3 = 3;",
			"  const b4 = 4;",
			"  return b1;",
			"}",
		];
		let mut contiguous_new = contiguous_old;
		contiguous_new[1] = "  const a1 = 100;";
		contiguous_new[12] = "  return b1 + 1;";

		let contiguous_result = LineDiff::new(&contiguous_old.join("\n"), &contiguous_new.join("\n"))
			.unified(Some(1), &source("sample.ts"));
		let contiguous_lines = contiguous_result.diff.split('\n').collect::<Vec<_>>();
		let contiguous_closer = contiguous_lines
			.iter()
			.position(|line| *line == " 7|}")
			.unwrap();
		let contiguous_opener = contiguous_lines
			.iter()
			.position(|line| *line == " 8|function beta() {")
			.unwrap();
		assert_eq!(contiguous_opener, contiguous_closer + 1);
	}
}
