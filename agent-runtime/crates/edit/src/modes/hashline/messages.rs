//! Shared error/warning helpers and sentinels for hashline.

use std::{
	collections::{BTreeSet, HashSet},
	fmt::{self, Write},
};

use super::format::format_numbered_line;
pub use super::types::BlockSpan;

pub const MISMATCH_CONTEXT: u32 = 2;
pub const BEGIN_PATCH_MARKER: &str = "*** Begin Patch";
pub const END_PATCH_MARKER: &str = "*** End Patch";
pub const ABORT_MARKER: &str = "*** Abort";
pub const EMPTY_PASTE: &str = "Nothing to paste: no unlabeled `CUT` precedes this `PUT` in this \
                               call, and the anonymous register never carries across calls. Put \
                               `CUT N.=M` / `CUT N*` above it, or use named registers (`CUT … \
                               @name` → `PUT … @name`) for cross-call moves.";

/// Tiny JS-compatible `JSON.stringify(str)` escaping `"`, `\`, and control
/// chars.
pub fn json_quote(s: &str) -> String {
	let mut out = String::with_capacity(s.len() + 2);
	out.push('"');
	for c in s.chars() {
		match c {
			'"' => out.push_str("\\\""),
			'\\' => out.push_str("\\\\"),
			'\n' => out.push_str("\\n"),
			'\r' => out.push_str("\\r"),
			'\t' => out.push_str("\\t"),
			'\x08' => out.push_str("\\b"),
			'\x0C' => out.push_str("\\f"),
			c if (c as u32) < 0x20 => {
				let _ = write!(out, "\\u{:04x}", c as u32);
			},
			c => out.push(c),
		}
	}
	out.push('"');
	out
}

pub fn anchored_context_lines(anchor_lines: &[u32], line_count: usize) -> BTreeSet<u32> {
	let mut display = BTreeSet::new();
	for &line in anchor_lines {
		if line >= 1 && (line as usize) <= line_count {
			display.extend(
				line.saturating_sub(MISMATCH_CONTEXT).max(1)
					..=(line + MISMATCH_CONTEXT).min(line_count as u32),
			);
		}
	}
	display
}

pub fn format_anchored_context<S: AsRef<str>>(
	anchor_lines: &[u32],
	file_lines: &[S],
) -> Vec<String> {
	format_context_rows(
		&anchored_context_lines(anchor_lines, file_lines.len()),
		anchor_lines,
		file_lines,
	)
}

pub fn format_context_rows<S: AsRef<str>>(
	display_lines: &BTreeSet<u32>,
	marked: &[u32],
	file_lines: &[S],
) -> Vec<String> {
	let anchor_set: HashSet<u32> = marked.iter().copied().collect();
	let (mut rows, mut prev) = (Vec::new(), None);
	for &n in display_lines {
		if prev.is_some_and(|p| n > p + 1) {
			rows.push("...".to_string());
		}
		prev = Some(n);
		let marker = if anchor_set.contains(&n) { "*" } else { " " };
		rows.push(format!(
			"{marker}{}",
			format_numbered_line(n, file_lines.get((n - 1) as usize).map_or("", AsRef::as_ref))
		));
	}
	rows
}

/// `3, 7-9` from ascending deduplicated line numbers.
pub(super) fn format_line_runs(lines: &[u32]) -> String {
	lines
		.chunk_by(|&a, &b| b == a + 1)
		.map(|r| match (r[0], r[r.len() - 1]) {
			(a, b) if a == b => a.to_string(),
			(a, b) => format!("{a}-{b}"),
		})
		.collect::<Vec<_>>()
		.join(", ")
}

pub(super) fn format_line_ranges(lines: &[u32]) -> String {
	format_line_runs(
		&lines
			.iter()
			.copied()
			.collect::<BTreeSet<_>>()
			.into_iter()
			.collect::<Vec<_>>(),
	)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AbsoluteRangeOp {
	Replace,
	Cut,
}

impl fmt::Display for AbsoluteRangeOp {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(match self {
			Self::Replace => "replace",
			Self::Cut => "cut",
		})
	}
}

pub(super) fn range_syntax(op: AbsoluteRangeOp, body: &str, register: Option<&str>) -> String {
	match (op, register) {
		(AbsoluteRangeOp::Replace, Some(r)) => format!("PUT {body} @{r}"),
		(AbsoluteRangeOp::Replace, None) => format!("PUT {body}:"),
		(AbsoluteRangeOp::Cut, Some(r)) => format!("CUT {body} @{r}"),
		(AbsoluteRangeOp::Cut, None) => format!("CUT {body}"),
	}
}

pub fn invalid_absolute_range_message(
	patch_line: u32,
	start: u32,
	end: u32,
	op: AbsoluteRangeOp,
	block: Option<BlockSpan>,
	register: Option<&str>,
) -> String {
	let mut msg = format!(
		"line {patch_line}: Invalid absolute range: start {start}, end {end}. The value after `.=` \
		 is an absolute source line, not a line count or replacement length. For one line use `{}`.",
		range_syntax(op, &start.to_string(), register)
	);
	if let Some(c) = start
		.checked_add(end)
		.and_then(|s| s.checked_sub(1))
		.filter(|&c| c >= start)
	{
		let _ = write!(
			msg,
			" For {end} lines starting at {start}, use `{}`.",
			range_syntax(op, &format!("{start}.={c}"), register)
		);
	}
	if let Some(b) = block
		&& b.start == start
		&& b.end > start
	{
		let _ = write!(
			msg,
			" The syntactic block beginning at {start} ends at {}, so `{}` is also valid.",
			b.end,
			range_syntax(op, &format!("{start}*"), register)
		);
	}
	msg
}

pub(super) fn with_registers(base: String, known: &[&str]) -> String {
	if known.is_empty() {
		return base;
	}
	format!(
		"{base} Available registers: {}.",
		known
			.iter()
			.map(|k| format!("`@{k}`"))
			.collect::<Vec<_>>()
			.join(", ")
	)
}

pub fn empty_register_paste_warning(name: &str, known: &[&str]) -> String {
	with_registers(
		format!(
			"`@{name}` was empty — no `CUT … @{name}` precedes this op in this call and no persisted \
			 register has that name — so nothing was pasted."
		),
		known,
	)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevealedLine {
	pub line: u32,
	pub text: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UnseenLinesReveal {
	pub lines:     Vec<RevealedLine>,
	pub truncated: bool,
}

pub fn unseen_lines_message(
	path: &str,
	unseen: &[u32],
	tag: &str,
	reveal: &UnseenLinesReveal,
	raw: bool,
) -> String {
	let ranges = format_line_ranges(unseen);
	let (sel, raw) = (ranges.replace(", ", ","), if raw { ":raw" } else { "" });
	let header = format!(
		"This edit anchors to lines {ranges} of {path} that [{path}#{tag}] never displayed (it \
		 showed a partial range, a search hit, or a folded summary)."
	);
	if reveal.lines.is_empty() {
		return format!(
			"{header} Read `{path}:{sel}{raw}` first, then re-issue the edit. A plain re-read folds \
			 them again."
		);
	}
	let preview = reveal
		.lines
		.iter()
		.map(|r| format!("  {}", format_numbered_line(r.line, &r.text)))
		.collect::<Vec<_>>()
		.join("\n");
	if reveal.truncated {
		format!(
			"{header} Preview of the actual file content at the first {} unseen \
			 line(s):\n{preview}\nThe preview is capped: read `{path}:{sel}{raw}` first, then \
			 re-issue the edit.",
			reveal.lines.len()
		)
	} else {
		format!(
			"{header} Actual file content at those lines:\n{preview}\nVerify the content matches \
			 what you intend to touch, then re-issue the edit with the same [path#tag] header — a \
			 straight retry now succeeds without a re-read. If the content does NOT match, fix your \
			 line numbers."
		)
	}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BlockOp {
	Replace,
	InsertAfter,
	Cut,
	PasteAfter,
}

pub fn block_single_line_message(line: u32, op: BlockOp, enclosing: Option<BlockSpan>) -> String {
	let fmt = |n, star| {
		let s = if star { "*" } else { "" };
		match op {
			BlockOp::Replace => format!("PUT {n}{s}:"),
			BlockOp::InsertAfter => format!("PUT >{n}{s}:"),
			BlockOp::Cut => format!("CUT {n}{s}"),
			BlockOp::PasteAfter => format!("PUT >{n}{s}"),
		}
	};
	let mut msg = format!(
		"`{}` resolved a single-line block — line {line} is a bare statement, not the opening line \
		 of a multi-line construct. For only this statement use `{}`.",
		fmt(line, true),
		fmt(line, false)
	);
	if let Some(enc) = enclosing {
		let _ = write!(
			msg,
			" The nearest enclosing multi-line block begins at line {} and ends at line {}; use `{}` \
			 to target it.",
			enc.start,
			enc.end,
			fmt(enc.start, true)
		);
	}
	msg
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn test_format_anchored_context() {
		let lines = [
			"alpha", "bravo", "charlie", "delta", "echo", "foxtrot", "golf", "hotel", "india",
			"juliet",
		];
		// Anchors at line 2 and 8 with a gap between 4 and 6.
		let context = format_anchored_context(&[2, 8], &lines);
		assert_eq!(context, vec![
			" 1:alpha",
			"*2:bravo",
			" 3:charlie",
			" 4:delta",
			"...",
			" 6:foxtrot",
			" 7:golf",
			"*8:hotel",
			" 9:india",
			" 10:juliet",
		]);

		// Out-of-range anchor ignored.
		let context_oor = format_anchored_context(&[999], &lines);
		assert!(context_oor.is_empty());
	}

	#[test]
	fn test_invalid_absolute_range_message() {
		// Replace with block span and no register
		let msg = invalid_absolute_range_message(
			12,
			5,
			3,
			AbsoluteRangeOp::Replace,
			Some(BlockSpan { start: 5, end: 10 }),
			None,
		);
		assert_eq!(
			msg,
			"line 12: Invalid absolute range: start 5, end 3. The value after `.=` is an absolute \
			 source line, not a line count or replacement length. For one line use `PUT 5:`. For 3 \
			 lines starting at 5, use `PUT 5.=7:`. The syntactic block beginning at 5 ends at 10, so \
			 `PUT 5*:` is also valid."
		);

		// Cut with register and no block
		let msg_cut =
			invalid_absolute_range_message(10, 4, 1, AbsoluteRangeOp::Cut, None, Some("clip"));
		assert_eq!(
			msg_cut,
			"line 10: Invalid absolute range: start 4, end 1. The value after `.=` is an absolute \
			 source line, not a line count or replacement length. For one line use `CUT 4 @clip`. \
			 For 1 lines starting at 4, use `CUT 4.=4 @clip`."
		);
	}

	#[test]
	fn test_empty_register_paste_warning() {
		// 0 known registers
		let msg_empty = empty_register_paste_warning("temp", &[]);
		assert_eq!(
			msg_empty,
			"`@temp` was empty — no `CUT … @temp` precedes this op in this call and no persisted \
			 register has that name — so nothing was pasted."
		);

		// N known registers
		let msg_known = empty_register_paste_warning("temp", &["foo", "bar"]);
		assert_eq!(
			msg_known,
			"`@temp` was empty — no `CUT … @temp` precedes this op in this call and no persisted \
			 register has that name — so nothing was pasted. Available registers: `@foo`, `@bar`."
		);
	}

	#[test]
	fn test_unseen_lines_message() {
		// Empty reveal
		let msg_empty = unseen_lines_message(
			"src/foo.ts",
			&[5, 6, 7, 10],
			"AB12",
			&UnseenLinesReveal::default(),
			false,
		);
		assert_eq!(
			msg_empty,
			"This edit anchors to lines 5-7, 10 of src/foo.ts that [src/foo.ts#AB12] never displayed \
			 (it showed a partial range, a search hit, or a folded summary). Read \
			 `src/foo.ts:5-7,10` first, then re-issue the edit. A plain re-read folds them again."
		);

		// Non-empty reveal, not truncated
		let reveal = UnseenLinesReveal {
			lines:     vec![RevealedLine { line: 5, text: "let x = 1;".to_string() }],
			truncated: false,
		};
		let msg_reveal = unseen_lines_message("src/foo.ts", &[5], "AB12", &reveal, false);
		assert_eq!(
			msg_reveal,
			"This edit anchors to lines 5 of src/foo.ts that [src/foo.ts#AB12] never displayed (it \
			 showed a partial range, a search hit, or a folded summary). Actual file content at \
			 those lines:\n  5:let x = 1;\nVerify the content matches what you intend to touch, then \
			 re-issue the edit with the same [path#tag] header — a straight retry now succeeds \
			 without a re-read. If the content does NOT match, fix your line numbers."
		);

		// Truncated reveal
		let reveal_trunc = UnseenLinesReveal {
			lines:     vec![RevealedLine { line: 5, text: "let x = 1;".to_string() }],
			truncated: true,
		};
		let msg_trunc = unseen_lines_message("src/foo.ts", &[5, 6], "AB12", &reveal_trunc, false);
		assert_eq!(
			msg_trunc,
			"This edit anchors to lines 5-6 of src/foo.ts that [src/foo.ts#AB12] never displayed (it \
			 showed a partial range, a search hit, or a folded summary). Preview of the actual file \
			 content at the first 1 unseen line(s):\n  5:let x = 1;\nThe preview is capped: read \
			 `src/foo.ts:5-6` first, then re-issue the edit."
		);
	}

	#[test]
	fn test_block_single_line_message() {
		// Without enclosing block
		let msg = block_single_line_message(15, BlockOp::Replace, None);
		assert_eq!(
			msg,
			"`PUT 15*:` resolved a single-line block — line 15 is a bare statement, not the opening \
			 line of a multi-line construct. For only this statement use `PUT 15:`."
		);

		// With enclosing block
		let msg_enc = block_single_line_message(
			15,
			BlockOp::InsertAfter,
			Some(BlockSpan { start: 10, end: 20 }),
		);
		assert_eq!(
			msg_enc,
			"`PUT >15*:` resolved a single-line block — line 15 is a bare statement, not the opening \
			 line of a multi-line construct. For only this statement use `PUT >15:`. The nearest \
			 enclosing multi-line block begins at line 10 and ends at line 20; use `PUT >10*:` to \
			 target it."
		);
	}

	#[test]
	fn test_json_quote() {
		assert_eq!(json_quote("hello \"world\"\n\t\\"), "\"hello \\\"world\\\"\\n\\t\\\\\"");
	}
}
