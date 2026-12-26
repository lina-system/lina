//! Stale-tag anchor recovery.

use std::{
	collections::{HashMap, HashSet},
	ops::RangeInclusive,
	sync::Arc,
};

use super::{
	apply::{ApplyOptions, EmptyPaste, apply_edits, replacement_groups},
	clipboard::has_clipboard_edit,
	syntax::{node_chain, parses_cleanly},
	types::{Anchor, Cursor, Edit, ParsedRange, PasteTarget},
};
use crate::{
	engine::Location,
	error::EditError,
	fuzzy::similarity,
	store::{Clipboard, EditStore},
};

pub struct RecoveryArgs<'a> {
	pub path:         &'a Location,
	pub current_text: &'a str,
	pub file_hash:    &'a str,
	pub edits:        &'a [Edit],
	pub clipboard:    Option<&'a mut Clipboard>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryResult {
	pub text:               String,
	pub first_changed_line: Option<u32>,
	pub warnings:           Vec<String>,
}

struct UnchangedRun {
	old:   u32,
	new:   u32,
	count: u32,
}

fn unchanged_runs(previous: &str, current: &str) -> (Vec<UnchangedRun>, u32) {
	let (mut runs, mut old, mut new) = (Vec::new(), 1_u32, 1_u32);
	for run in lina_agent_runtime_diff::line_runs_str(previous, current) {
		if run.added {
			new += run.count;
		} else if run.removed {
			old += run.count;
		} else {
			runs.push(UnchangedRun { old, new, count: run.count });
			old += run.count;
			new += run.count;
		}
	}
	(runs, new - 1)
}

pub(crate) fn current_line_map(previous: &str, current: &str) -> HashMap<u32, u32> {
	unchanged_runs(previous, current)
		.0
		.into_iter()
		.flat_map(|r| (0..r.count).map(move |off| (r.old + off, r.new + off)))
		.collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Relocation {
	Exact(u32),
	Changed(u32),
	Removed(u32),
}

pub(crate) fn relocate_lines(previous: &str, current: &str, lines: &[u32]) -> Vec<Relocation> {
	let (runs, line_count) = unchanged_runs(previous, current);
	let lc = i64::from(line_count);
	lines
		.iter()
		.map(|&line| {
			if line == 0 {
				return Relocation::Exact(0);
			}
			let idx = runs.partition_point(|r| r.old + r.count <= line);
			let next = runs.get(idx);
			if let Some(r) = next
				&& r.old <= line
			{
				return Relocation::Exact(r.new + (line - r.old));
			}
			let above = idx.checked_sub(1).map(|i| &runs[i]);
			let nearest = match (above, next) {
				(Some(a), Some(b)) if line - (a.old + a.count - 1) > b.old - line => b,
				(Some(r), _) | (None, Some(r)) => r,
				(None, None) => return Relocation::Changed(line),
			};
			let (lo, hi) = (
				above.map_or(1, |r| i64::from(r.new + r.count)),
				next.map_or(lc, |r| i64::from(r.new) - 1),
			);
			let removed = lo > hi;
			let (lo, hi) = if removed { (hi, lo) } else { (lo, hi) };
			let est = u32::try_from(
				(i64::from(line) + i64::from(nearest.new) - i64::from(nearest.old))
					.clamp(lo, hi)
					.clamp(1, lc.max(1)),
			)
			.unwrap_or(u32::MAX);
			if removed {
				Relocation::Removed(est)
			} else {
				Relocation::Changed(est)
			}
		})
		.collect()
}

fn duplicated_values(lines: &[&str]) -> HashSet<String> {
	let (mut seen, mut dup) = (HashSet::new(), HashSet::new());
	for &line in lines {
		if !seen.insert(line) {
			dup.insert(line.to_owned());
		}
	}
	dup
}

fn validate_context(
	previous: &str,
	current: &str,
	line_map: &HashMap<u32, u32>,
	edits: &[Edit],
) -> bool {
	let (prev_lines, curr_lines): (Vec<_>, Vec<_>) =
		(previous.split('\n').collect(), current.split('\n').collect());
	let mut sorted = Vec::new();
	for edit in edits {
		edit.push_anchors(&mut sorted);
	}
	sorted.sort_unstable();
	sorted.dedup();
	let (prev_dup, curr_dup) = (duplicated_values(&prev_lines), duplicated_values(&curr_lines));
	for run in sorted.chunk_by(|&a, &b| b == a + 1) {
		let (before, after) = (
			(run[0] > 1).then_some(run[0] - 1),
			((run[run.len() - 1] as usize) < prev_lines.len()).then_some(run[run.len() - 1] + 1),
		);
		for &line in run {
			let Some(&mapped) = line_map.get(&line) else {
				return false;
			};
			let pv = prev_lines.get((line - 1) as usize).copied().unwrap_or("");
			let cv = curr_lines.get((mapped - 1) as usize).copied().unwrap_or("");
			if !prev_dup.contains(pv) && !curr_dup.contains(cv) {
				let off = i64::from(mapped) - i64::from(line);
				let ok = |n: Option<u32>| {
					n.is_some_and(|n| {
						line_map
							.get(&n)
							.is_some_and(|&v| i64::from(v) == i64::from(n) + off)
					})
				};
				if !ok(after) && !ok(before) {
					return false;
				}
			} else if (before.is_none() && after.is_none())
				|| before.is_some_and(|b| line_map.get(&b).copied() != mapped.checked_sub(line - b))
				|| after.is_some_and(|a| line_map.get(&a).copied() != Some(mapped + (a - line)))
			{
				return false;
			}
		}
	}
	true
}

fn map_line(map: &HashMap<u32, u32>, line: u32, offsets: &mut Vec<i64>) -> Option<u32> {
	let m = *map.get(&line)?;
	offsets.push(i64::from(m) - i64::from(line));
	Some(m)
}

fn map_range(
	map: &HashMap<u32, u32>,
	r: ParsedRange,
	offsets: &mut Vec<i64>,
) -> Option<ParsedRange> {
	let start = map_line(map, r.start.line, offsets)?;
	let mut end = start;
	for l in r.start.line + 1..=r.end.line {
		end = map_line(map, l, offsets)?;
	}
	Some(ParsedRange { start: Anchor { line: start }, end: Anchor { line: end } })
}

fn map_cursor(map: &HashMap<u32, u32>, c: Cursor, offsets: &mut Vec<i64>) -> Option<Cursor> {
	Some(match c {
		Cursor::BeforeAnchor(a) => {
			Cursor::BeforeAnchor(Anchor { line: map_line(map, a.line, offsets)? })
		},
		Cursor::AfterAnchor(a) => {
			Cursor::AfterAnchor(Anchor { line: map_line(map, a.line, offsets)? })
		},
		other => other,
	})
}

fn remap_edits(previous: &str, current: &str, edits: &[Edit]) -> Option<(Vec<Edit>, i64)> {
	let lm = current_line_map(previous, current);
	if !validate_context(previous, current, &lm, edits) {
		return None;
	}
	let (mut offsets, mut remapped) = (Vec::new(), Vec::with_capacity(edits.len()));
	for edit in edits {
		remapped.push(match edit {
			Edit::Delete { anchor, line_num, index, old_assertion } => Edit::Delete {
				anchor:        Anchor { line: map_line(&lm, anchor.line, &mut offsets)? },
				line_num:      *line_num,
				index:         *index,
				old_assertion: old_assertion.clone(),
			},
			Edit::Block { anchor, payloads, mode, register, line_num, index } => Edit::Block {
				anchor:   Anchor { line: map_line(&lm, anchor.line, &mut offsets)? },
				payloads: payloads.clone(),
				mode:     *mode,
				register: register.clone(),
				line_num: *line_num,
				index:    *index,
			},
			Edit::Cut { range, register, line_num, index } => Edit::Cut {
				range:    map_range(&lm, *range, &mut offsets)?,
				register: register.clone(),
				line_num: *line_num,
				index:    *index,
			},
			Edit::Paste { at, register, line_num, index, block_start } => Edit::Paste {
				at:          match at {
					PasteTarget::Span { range } => {
						PasteTarget::Span { range: map_range(&lm, *range, &mut offsets)? }
					},
					PasteTarget::Gap { cursor } => {
						PasteTarget::Gap { cursor: map_cursor(&lm, *cursor, &mut offsets)? }
					},
				},
				register:    register.clone(),
				line_num:    *line_num,
				index:       *index,
				block_start: block_start
					.map(|l| map_line(&lm, l, &mut offsets))
					.map_or(Some(None), |v| v.map(Some))?,
			},
			Edit::Insert { cursor, text, line_num, index, replacement, block_start } => Edit::Insert {
				cursor:      map_cursor(&lm, *cursor, &mut offsets)?,
				text:        text.clone(),
				line_num:    *line_num,
				index:       *index,
				replacement: *replacement,
				block_start: block_start
					.map(|l| map_line(&lm, l, &mut offsets))
					.map_or(Some(None), |v| v.map(Some))?,
			},
		});
	}
	let (&first, rest) = offsets.split_first()?;
	rest
		.iter()
		.all(|&o| o == first)
		.then_some((remapped, first))
}

fn context_preserved(
	previous: &str,
	current: &str,
	path: Option<&str>,
	authored: &[Edit],
	remapped: &[Edit],
) -> bool {
	let Some(path) = path else { return true };
	let (prev_lines, curr_lines): (Vec<_>, Vec<_>) =
		(previous.split('\n').collect(), current.split('\n').collect());
	let ctx = |lines: &[&str], line| {
		node_chain(lines, path, line)
			.into_iter()
			.filter_map(|s| Some((s.kind, lines.get((s.start_line - 1) as usize)?.trim().to_owned())))
			.collect::<Vec<_>>()
	};
	let mut checked = HashSet::new();
	for (a, r) in authored.iter().zip(remapped) {
		let (mut aa, mut rr) = (Vec::new(), Vec::new());
		a.push_anchors(&mut aa);
		r.push_anchors(&mut rr);
		for edge in [(aa.first(), rr.first()), (aa.last(), rr.last())] {
			if let (Some(&al), Some(&rl)) = edge
				&& checked.insert((al, rl))
				&& ctx(&prev_lines, al) != ctx(&curr_lines, rl)
			{
				return false;
			}
		}
	}
	true
}

fn identifies(line: &str) -> bool {
	line.trim().chars().count() >= 8
}

fn kept_share(
	window: &[&str],
	body: &[&str],
	verbatim: &HashSet<&str>,
	budget: &mut usize,
) -> Option<f64> {
	let cost = window
		.iter()
		.map(|l| l.trim().chars().count())
		.sum::<usize>()
		.saturating_mul(body.iter().map(|r| r.chars().count()).sum());
	if window.is_empty() || cost > *budget {
		return None;
	}
	*budget -= cost;
	Some(
		window
			.iter()
			.map(|l| {
				let l = l.trim();
				if !identifies(l) {
					0.0
				} else if verbatim.contains(l) {
					1.0
				} else {
					body.iter().map(|r| similarity(l, r)).fold(0.0, f64::max)
				}
			})
			.sum::<f64>()
			/ window.len() as f64,
	)
}

fn aimed_at_authored_lines(current: &str, authored: &[Edit], offset: i64) -> bool {
	let groups: Vec<_> = replacement_groups(authored)
		.into_iter()
		.filter(|g| g.payload.iter().any(|r| !r.trim().is_empty()))
		.collect();
	if groups.is_empty() {
		return false;
	}
	let lines: Vec<_> = current.split('\n').collect();
	let window = |range: RangeInclusive<u32>, shift: i64| -> Vec<&str> {
		range
			.map(|l| {
				usize::try_from(i64::from(l) + shift - 1)
					.ok()
					.and_then(|i| lines.get(i).copied())
					.unwrap_or("")
			})
			.collect()
	};
	let mut budget = 1 << 23;
	for g in &groups {
		let body: Vec<_> = g
			.payload
			.iter()
			.map(|r| r.trim())
			.filter(|r| !r.is_empty())
			.collect();
		let target = window(g.start..=g.end, offset);
		if !target.iter().any(|l| identifies(l)) {
			continue;
		}
		let verbatim: HashSet<_> = body.iter().copied().collect();
		let Some(kept) = kept_share(&window(g.start..=g.end, 0), &body, &verbatim, &mut budget)
		else {
			return false;
		};
		if kept < 0.5 {
			continue;
		}
		let Some(target_kept) = kept_share(&target, &body, &verbatim, &mut budget) else {
			return false;
		};
		if kept > target_kept + 0.3 {
			return true;
		}
	}
	false
}

pub fn try_recover(
	store: &EditStore,
	args: RecoveryArgs<'_>,
) -> Result<Option<RecoveryResult>, EditError> {
	let Some(snapshot) = store.by_hash(args.path, args.file_hash) else {
		return Ok(None);
	};
	let warning = if store
		.head(args.path)
		.is_some_and(|h| Arc::ptr_eq(&h.text, &snapshot.text))
	{
		"Recovered from a stale file hash using a previous read snapshot (file changed externally \
		 between read and edit)."
	} else {
		"Recovered from a stale file hash using an earlier in-session snapshot (a prior edit in this \
		 session advanced the hash)."
	};
	let Some((edits, offset)) = remap_edits(&snapshot.text, args.current_text, args.edits) else {
		return Ok(None);
	};
	if !context_preserved(&snapshot.text, args.current_text, args.path.as_text(), args.edits, &edits)
	{
		return Ok(None);
	}
	if offset != 0 && aimed_at_authored_lines(args.current_text, args.edits, offset) {
		return Ok(None);
	}
	let mut clipboard = args
		.clipboard
		.as_deref()
		.filter(|_| has_clipboard_edit(&edits))
		.map(Clipboard::fork);
	let path = args.path.as_text();
	let Ok(applied) = apply_edits(args.current_text, &edits, ApplyOptions {
		clipboard: clipboard.as_mut(),
		path,
		on_empty_paste: EmptyPaste::Throw,
	}) else {
		return Ok(None);
	};
	if applied.text == args.current_text
		|| (offset != 0
			&& parses_cleanly(path, args.current_text)
			&& !parses_cleanly(path, &applied.text))
	{
		return Ok(None);
	}
	if let (Some(target), Some(cb)) = (args.clipboard, clipboard) {
		*target = cb;
	}
	let mut warnings = vec![
		if offset == 0 {
			warning
		} else {
			"Recovered by remapping stale line anchors to unchanged current lines (file changed since \
			 the tagged read). Verify the diff matches your intent."
		}
		.to_owned(),
	];
	warnings.extend(applied.warnings);
	Ok(Some(RecoveryResult {
		text: applied.text,
		first_changed_line: applied.first_changed_line,
		warnings,
	}))
}

#[cfg(test)]
mod tests {
	use super::{Relocation::*, relocate_lines};

	fn numbered(lines: &[&str]) -> String {
		lines.join("\n")
	}

	#[test]
	fn relocate_lines_follows_untouched_lines_and_estimates_changed_ones() {
		let previous = numbered(&["a", "b", "c", "d", "e", "f"]);
		// Two lines inserted above `b`, `d` rewritten in place.
		let current = numbered(&["a", "x", "y", "b", "c", "D", "e", "f"]);
		assert_eq!(relocate_lines(&previous, &current, &[1, 2, 4, 6]), [
			Exact(1),
			Exact(4),
			Changed(6),
			Exact(8)
		]);
	}

	#[test]
	fn relocate_lines_brackets_a_removed_line_with_its_neighbours() {
		let previous = numbered(&["a", "b", "c", "d", "e"]);
		// `c` removed and two lines inserted at the top: `b` sits at 4, `d` at 5.
		// The removed line ties between its neighbours and takes the shift of
		// the one above, clamped to the row after it.
		let current = numbered(&["x", "y", "a", "b", "d", "e"]);
		assert_eq!(relocate_lines(&previous, &current, &[3]), [Removed(5)]);
	}

	#[test]
	fn relocate_lines_reports_a_removed_line_whose_neighbour_slid_into_its_number() {
		let previous = numbered(&["a", "b", "c", "d"]);
		// `c` removed: `d` now holds number 3. That row is not the line.
		let current = numbered(&["a", "b", "d"]);
		assert_eq!(relocate_lines(&previous, &current, &[3]), [Removed(3)]);
	}

	#[test]
	fn relocate_lines_reports_trailing_lines_removed_before_a_final_newline() {
		// The final newline ends `b`; it opens no row the removal could land
		// in, so `c` is bracketed by `b` alone.
		assert_eq!(relocate_lines("a\nb\nc\n", "a\nb\n", &[3]), [Removed(2)]);
	}

	#[test]
	fn relocate_lines_passes_numbers_through_without_any_untouched_line() {
		assert_eq!(relocate_lines("a\nb", "x\ny\nz", &[0, 2]), [Exact(0), Changed(2)]);
	}
}
