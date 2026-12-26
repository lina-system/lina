//! Edit application. Body rows are applied verbatim; boundary, echo, and
//! landing checks either accept the patch as written or reject it with advice.

use std::collections::{HashMap, HashSet};

use super::{
	clipboard::resolve_clipboard_edits,
	syntax::{
		enclosing_boundaries, has_syntax_oracle, node_chain, parses_cleanly, syntax_error_spans,
	},
	types::{Anchor, ApplyResult, Cursor, Edit},
};
use crate::{
	error::{EditError, Rejection},
	scan,
	store::Clipboard,
};

pub fn is_structural_closer(line: &str) -> bool {
	let line = line.trim();
	let closers = line.strip_suffix([';', ',']).unwrap_or(line);
	!closers.is_empty() && closers.bytes().all(|b| matches!(b, b')' | b']' | b'}'))
}

fn is_preprocessor_directive(row: &str) -> bool {
	let Some(d) = row.trim_start().strip_prefix('#').map(str::trim_start) else {
		return false;
	};
	let end = d.bytes().take_while(u8::is_ascii_lowercase).count();
	matches!(
		&d[..end],
		"if"
			| "ifdef"
			| "ifndef"
			| "elif"
			| "elifdef"
			| "elifndef"
			| "else"
			| "endif"
			| "define"
			| "undef"
			| "include"
			| "pragma"
			| "error"
			| "warning"
			| "line"
			| "region"
			| "endregion"
	) && scan::ends_word(&d[end..])
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmptyPaste {
	Throw,
	Drop,
}

pub struct ApplyOptions<'a> {
	pub clipboard:      Option<&'a mut Clipboard>,
	pub path:           Option<&'a str>,
	pub on_empty_paste: EmptyPaste,
}

fn out_of_range(line: u32, count: usize) -> EditError {
	EditError::rejected(
		Rejection::OutOfRange,
		format!("Line {line} does not exist (file has {count} lines)"),
	)
}
fn line_span((a, b): (u32, u32)) -> String {
	if a == b {
		format!("line {a}")
	} else {
		format!("lines {a}-{b}")
	}
}

#[derive(Clone)]
pub(super) struct ReplacementGroup {
	insert_indices:            Vec<usize>,
	pub(super) delete_indices: Vec<usize>,
	pub(super) payload:        Vec<String>,
	pub(super) start:          u32,
	pub(super) end:            u32,
}

pub(super) fn replacement_groups(edits: &[Edit]) -> Vec<ReplacementGroup> {
	let (mut out, mut i) = (Vec::new(), 0);
	while i < edits.len() {
		let Some(Edit::Insert {
			cursor: Cursor::BeforeAnchor(anchor),
			line_num,
			replacement: true,
			..
		}) = edits.get(i)
		else {
			i += 1;
			continue;
		};
		let (anchor_line, op_line) = (anchor.line, *line_num);
		let (mut ins, mut payload) = (Vec::new(), Vec::new());
		while let Some(Edit::Insert {
			cursor: Cursor::BeforeAnchor(a),
			text,
			line_num,
			replacement: true,
			..
		}) = edits.get(i)
		{
			if a.line != anchor_line || *line_num != op_line {
				break;
			}
			ins.push(i);
			payload.push(text.clone());
			i += 1;
		}
		let (mut del, mut exp) = (Vec::new(), anchor_line);
		while let Some(Edit::Delete { anchor: a, line_num, .. }) = edits.get(i) {
			if a.line != exp || *line_num != op_line {
				break;
			}
			del.push(i);
			exp += 1;
			i += 1;
		}
		if !del.is_empty() {
			out.push(ReplacementGroup {
				insert_indices: ins,
				delete_indices: del,
				payload,
				start: anchor_line,
				end: exp - 1,
			});
		}
	}
	out
}

fn leading_indent(line: &str) -> &str {
	&line[..line
		.bytes()
		.take_while(|b| matches!(b, b' ' | b'\t'))
		.count()]
}
fn indent_deeper(a: &str, b: &str) -> bool {
	a.len() > b.len() && a.starts_with(b)
}
fn has_content(text: &str) -> bool {
	text.bytes().any(|b| !matches!(b, 9..=13 | 32))
}
fn source_deleted(edits: &[Edit], line: u32) -> bool {
	edits
		.iter()
		.any(|e| matches!(e, Edit::Delete { anchor, .. } if anchor.line == line))
}
fn indent_columns(line: &str) -> usize {
	line
		.bytes()
		.take_while(|b| matches!(b, b' ' | b'\t'))
		.fold(0, |c, b| if b == b' ' { c + 1 } else { c + 4 - c % 4 })
}
fn nearest_content<'a>(lines: &[&'a str], mut idx: isize, step: isize) -> Option<&'a str> {
	while idx >= 0 && (idx as usize) < lines.len() {
		if has_content(lines[idx as usize]) {
			return Some(lines[idx as usize]);
		}
		idx += step;
	}
	None
}

fn restated_edge(rows: &[String], boundary: u32, lines: &[&str], above: bool) -> usize {
	let max = rows.len().min(if above {
		boundary.saturating_sub(1) as usize
	} else {
		lines.len().saturating_sub(boundary as usize)
	});
	for count in (1..=max).rev() {
		let (cand, src) = if above {
			(&rows[..count], &lines[boundary as usize - 1 - count..boundary as usize - 1])
		} else {
			(&rows[rows.len() - count..], &lines[boundary as usize..boundary as usize + count])
		};
		if cand.iter().zip(src).all(|(a, b)| a == b) && cand.iter().any(|l| has_content(l)) {
			return count;
		}
	}
	0
}

fn duplicate_edges(g: &ReplacementGroup, edits: &[Edit], lines: &[&str]) -> (usize, usize) {
	(
		if g.start > 1 && source_deleted(edits, g.start - 1) {
			0
		} else {
			restated_edge(&g.payload, g.start, lines, true)
		},
		if source_deleted(edits, g.end + 1) {
			0
		} else {
			restated_edge(&g.payload, g.end, lines, false)
		},
	)
}

fn restated_edges(rows: &[String], lines: &[&str], start: u32, end: u32) -> (usize, usize) {
	let lands = |run: &[String], at: usize| {
		run.iter()
			.zip(&lines[at.min(lines.len())..])
			.all(|(r, l)| r == l)
	};
	let (l, t) = (restated_edge(rows, start, lines, true), restated_edge(rows, end, lines, false));
	(
		if lands(&rows[..l], (start - 1) as usize) {
			0
		} else {
			l
		},
		if lands(&rows[rows.len() - t..], (end as usize).saturating_sub(t)) {
			0
		} else {
			t
		},
	)
}

fn is_echo(
	g: &ReplacementGroup,
	lead: usize,
	trail: usize,
	lines: &[&str],
	path: Option<&str>,
) -> bool {
	let ann = |first: u32, last: u32| {
		path.is_some_and(|p| {
			(first..=last).all(|l| {
				node_chain(lines, p, l).iter().any(|n| {
					n.start_line == l
						&& n.end_line == l
						&& matches!(
							n.kind.as_str(),
							"attribute_item"
								| "inner_attribute_item"
								| "decorator"
								| "annotation"
								| "marker_annotation"
								| "attribute_list"
						)
				})
			})
		})
	};
	let len = g.delete_indices.len();
	if lead > 0 && trail > 0 {
		len > 1 || g.payload.len().checked_sub(lead + trail) == Some(len)
	} else if lead > 0 {
		len > 1 || ann(g.start - lead as u32, g.start - 1)
	} else {
		trail > 0 && (len > 1 || ann(g.end + 1, g.end + trail as u32))
	}
}

const ECHO_RETRY: &str = "Re-issue with the range covering exactly the lines that change and the \
                          body as their complete final content.";

fn short_echo_error(
	g: &ReplacementGroup,
	dj: usize,
	dk: usize,
	repeated: bool,
) -> Option<EditError> {
	let (len, between) = (g.delete_indices.len(), g.payload.len().checked_sub(dj + dk));
	let one = (dj == 0) != (dk == 0) && between.is_none_or(|k| k < len);
	let two = dj > 0 && dk > 0 && len > 1 && between.is_some_and(|k| k < len);
	if !one && !two {
		return None;
	}
	let (s, e, kept) = (g.start, g.end, between.unwrap_or(0) as u32);
	let msg = if two {
		let rep = if repeated { " more than once" } else { "" };
		format!(
			"`PUT {s}.={e}:` rejected: the body restates both the {dj} line(s) just above and the \
			 {dk} line(s) just below the range{rep}, and once the rows that restate lines outside \
			 the range are set aside, the rows left are too few to be the full final content of the \
			 selected range: they leave out {}, which this edit would delete. {ECHO_RETRY}",
			line_span((s + kept, e))
		)
	} else {
		let (edge, rel, c, lo) = if dj > 0 {
			("opens", "above", dj, (s + kept, e))
		} else {
			("ends", "below", dk, (s, e - kept))
		};
		if repeated {
			format!(
				"`PUT {s}.={e}:` rejected: the body {edge} by restating the {c} line(s) just {rel} \
				 the range more than once. With the rows that restate lines just outside the range \
				 read as those lines, the body is too short to be the full final content of the \
				 selected range: it leaves out {}, which this edit would delete. {ECHO_RETRY}",
				line_span(lo)
			)
		} else {
			format!(
				"`PUT {s}.={e}:` rejected: the body {edge} by restating the {c} line(s) just {rel} \
				 the range, but is too short to be the full final content of the selected range. If \
				 the range is off by those line(s), the body leaves out {}, which this edit would \
				 delete. {ECHO_RETRY}",
				line_span(lo)
			)
		}
	};
	Some(EditError::rejected(Rejection::AmbiguousBoundary, msg))
}

fn check_echoes(
	groups: &[ReplacementGroup],
	edits: &[Edit],
	lines: &[&str],
	path: Option<&str>,
	authored_parses: bool,
) -> Result<Vec<u32>, EditError> {
	let mut literal = Vec::new();
	for g in groups {
		let (lead, trail) = duplicate_edges(g, edits, lines);
		if !is_echo(g, lead, trail, lines, path) {
			continue;
		}
		let (len, mut drop_l, mut drop_t) = (g.delete_indices.len(), 0, 0);
		if lead > 0 && trail > 0 {
			if g.payload.len().checked_sub(lead + trail) == Some(len) {
				(drop_l, drop_t) = (lead, trail);
			} else if let Some(err) = short_echo_error(g, lead, trail, false) {
				return Err(err);
			}
		} else if lead > 0 {
			if g.payload.len().saturating_sub(lead) >= len {
				drop_l = lead;
			} else if let Some(err) = short_echo_error(g, lead, 0, false) {
				return Err(err);
			}
		} else if g.payload.len().saturating_sub(trail) >= len {
			drop_t = trail;
		} else if let Some(err) = short_echo_error(g, 0, trail, false) {
			return Err(err);
		}
		if drop_l == 0 && drop_t == 0 {
			continue;
		}
		let kept = &g.payload[drop_l..g.payload.len() - drop_t];
		let range = &lines[(g.start - 1) as usize..g.end as usize];
		let ins = &g.insert_indices;
		let dropped: HashSet<usize> = ins[..drop_l]
			.iter()
			.chain(&ins[ins.len() - drop_t..])
			.copied()
			.collect();
		let stripped: Vec<Edit> = edits
			.iter()
			.enumerate()
			.filter(|(i, _)| !dropped.contains(i))
			.map(|(_, e)| e.clone())
			.collect();
		if (kept.len() == range.len() && kept.iter().zip(range).all(|(r, l)| r == l))
			|| (authored_parses && !parses_cleanly(path, &render(lines, &stripped, None).0))
		{
			literal.push(g.start);
			continue;
		}
		let mut rest = g.clone();
		rest.payload.drain(..drop_l);
		rest.payload.truncate(rest.payload.len() - drop_t);
		let (mut j, mut k) = restated_edges(&rest.payload, lines, g.start, g.end);
		if g.start > 1 && source_deleted(edits, g.start - 1) {
			j = 0;
		}
		if source_deleted(edits, g.end + 1) {
			k = 0;
		}
		if len > 1
			&& let Some(err) = short_echo_error(&rest, j, k, true)
		{
			return Err(err);
		}
	}
	for g in groups {
		if literal.contains(&g.start) {
			continue;
		}
		let (lead, trail) = duplicate_edges(g, edits, lines);
		if !is_echo(g, lead, trail, lines, path) {
			continue;
		}
		let (mut above, mut below) = restated_edges(&g.payload, lines, g.start, g.end);
		if lead == 0 {
			above = 0;
		}
		if trail == 0 {
			below = 0;
		}
		let (supplied, len, s, e) =
			(g.payload.len().saturating_sub(above + below), g.delete_indices.len(), g.start, g.end);
		if above == 0 && below == 0 && supplied >= len {
			continue;
		}
		let mut effects = Vec::new();
		if above > 0 {
			effects.push(format!(
				"write {} (just above the range) a second time",
				line_span((s - above as u32, s - 1))
			));
		}
		if below > 0 {
			effects.push(format!(
				"write {} (just below the range) a second time",
				line_span((e + 1, e + below as u32))
			));
		}
		if supplied < len {
			effects.push(format!(
				"leave out {} of the range, deleting it",
				line_span((s + supplied as u32, e))
			));
		}
		let (ext_s, ext_e) = (
			if above > 0 { s - above as u32 } else { s },
			if below > 0 { e + below as u32 } else { e },
		);
		return Err(EditError::rejected(
			Rejection::AmbiguousBoundary,
			format!(
				"`PUT {s}.={e}:` rejected: the body restates lines next to the range, and as written \
				 the result would {}. Nothing was applied. Re-issue with the range covering exactly \
				 the lines that change and the body as their complete final content; if the repeated \
				 line is meant to appear twice, use `PUT {ext_s}.={ext_e}:` and write both copies.",
				effects.join(" and ")
			),
		));
	}
	Ok(literal)
}

#[derive(Clone)]
struct Variant {
	edits:   Vec<Edit>,
	kept:    usize,
	dropped: usize,
	keep:    Option<u32>,
	drop_l:  usize,
	drop_t:  usize,
}
#[derive(Clone, Copy)]
enum Undecided {
	Placement,
	TrailingComma,
}

fn group_variants(
	g: &ReplacementGroup,
	edits: &[Edit],
	lines: &[&str],
	path: &str,
) -> (Vec<Variant>, Option<Undecided>) {
	let inserts: Vec<_> = g.insert_indices.iter().map(|&i| edits[i].clone()).collect();
	let deletes: Vec<_> = g.delete_indices.iter().map(|&i| edits[i].clone()).collect();
	let (mut trailing, mut surv) = (g.end, g.end + 1);
	while trailing > g.start
		&& surv as usize <= lines.len()
		&& !source_deleted(edits, surv)
		&& lines[(trailing - 1) as usize] == lines[(surv - 1) as usize]
	{
		trailing -= 1;
		surv += 1;
	}
	let essential = |line: u32| {
		!parses_cleanly(
			Some(path),
			&lines[..(line - 1) as usize]
				.iter()
				.chain(&lines[line as usize..])
				.copied()
				.collect::<Vec<_>>()
				.join("\n"),
		)
	};
	let first_ess = essential(g.start);
	let last_ess = if trailing == g.start {
		first_ess
	} else {
		essential(trailing)
	};
	let leading_struct = g.start < trailing
		&& enclosing_boundaries(lines, path, g.start + 1, trailing).contains(&g.start);
	let (dj, dk) = duplicate_edges(g, edits, lines);
	let (mut variants, mut ambiguous) = (Vec::new(), None);
	let (dl_opts, dt_opts) = ([0, dj], [0, dk]);
	for &dl in if dj > 0 { &dl_opts[..] } else { &dl_opts[..1] } {
		for &dt in if dk > 0 { &dt_opts[..] } else { &dt_opts[..1] } {
			let dropped = dl + dt;
			if dropped >= inserts.len() {
				continue;
			}
			let payload = &g.payload[dl..g.payload.len() - dt];
			let (Some(lead), Some(trail)) = (
				payload.iter().find(|l| has_content(l)),
				payload.iter().rev().find(|l| has_content(l)),
			) else {
				continue;
			};
			let (first, last) = (
				lines.get((g.start - 1) as usize).copied().unwrap_or(""),
				lines.get((trailing - 1) as usize).copied().unwrap_or(""),
			);
			let mut plans = vec![(None, None, 0)];
			if g.start == trailing {
				let fits = nearest_content(lines, g.start as isize - 2, -1)
					.is_none_or(|l| indent_columns(l) == indent_columns(trail));
				if first_ess && fits && indent_columns(trail) > indent_columns(first) {
					plans.push((None, Some(g.start), 1));
				} else if first_ess && indent_columns(trail) == indent_columns(first) {
					let replaced = [inserts.clone(), deletes.clone()].concat();
					if !parses_cleanly(Some(path), &render(lines, &replaced, None).0) {
						let mut stripped = replaced;
						let no_comma = stripped
							.iter_mut()
							.rev()
							.find_map(|e| match e {
								Edit::Insert { text, .. } if has_content(text) => Some(text),
								_ => None,
							})
							.and_then(|t| {
								let c = t.trim_end().strip_suffix(',')?.len();
								t.remove(c);
								Some(())
							})
							.is_some_and(|()| {
								parses_cleanly(Some(path), &render(lines, &stripped, None).0)
							});
						ambiguous = Some(if no_comma {
							Undecided::TrailingComma
						} else {
							Undecided::Placement
						});
					}
				}
			} else {
				let (next, prev, before_first) = (
					nearest_content(lines, g.start as isize, 1),
					nearest_content(lines, trailing as isize - 2, -1),
					nearest_content(lines, g.start as isize - 2, -1),
				);
				let sel_boundary =
					enclosing_boundaries(lines, path, g.start + 1, g.end).contains(&g.start);
				let struct_edge = is_structural_closer(first)
					&& indent_columns(first) == indent_columns(lead)
					&& indent_columns(first)
						== indent_columns(lines.get((g.end - 1) as usize).copied().unwrap_or(""));
				let underfilled = trailing < g.end && payload.len() < (g.end - g.start + 1) as usize;
				let keeps_lead = first_ess
					&& (leading_struct || sel_boundary || struct_edge || underfilled)
					&& next.is_none_or(|l| {
						if struct_edge {
							indent_columns(lead) >= indent_columns(first)
						} else {
							indent_columns(l) == indent_columns(lead)
						}
					});
				let keeps_trail = (last_ess || underfilled)
					&& !keeps_lead
					&& indent_columns(trail) > indent_columns(last)
					&& prev.is_none_or(|l| indent_columns(l) == indent_columns(trail));
				if keeps_lead {
					plans.push((Some(g.start), None, 1));
				}
				if keeps_trail {
					plans.push((None, Some(trailing), 1));
				}
				if first_ess
					&& before_first.is_some_and(|l| indent_columns(first) < indent_columns(l))
					&& indent_columns(lead) > indent_columns(first)
				{
					ambiguous = Some(Undecided::Placement);
				}
			}
			for (before, after, kept) in plans {
				if (kept == 0 && dropped == 0)
					|| (kept > 0 && g.delete_indices.len() > 1 && payload.len() > g.delete_indices.len())
				{
					continue;
				}
				let mut result = inserts[dl..inserts.len() - dt].to_vec();
				if let Some(line) = before {
					let cursor = if line as usize >= lines.len() {
						Cursor::Eof
					} else {
						Cursor::BeforeAnchor(Anchor { line: line + 1 })
					};
					for e in &mut result {
						if let Edit::Insert { cursor: c, .. } = e {
							*c = cursor;
						}
					}
				}
				result.extend(deletes.iter().filter(|e| !matches!(e, Edit::Delete { anchor, .. } if Some(anchor.line) == before || Some(anchor.line) == after)).cloned());
				variants.push(Variant {
					edits: result,
					kept,
					dropped,
					keep: before.or(after),
					drop_l: dl,
					drop_t: dt,
				});
			}
		}
	}
	variants.sort_by_key(|v| (v.kept, v.dropped));
	(variants, ambiguous)
}

fn boundary_fix_rejection(
	groups: &[ReplacementGroup],
	edits: &[Edit],
	lines: &[&str],
	path: &str,
	authored: &str,
	literal: &[u32],
) -> Option<EditError> {
	let (mut active, mut ambiguous) = (Vec::new(), None);
	for g in groups {
		if literal.contains(&g.start) {
			continue;
		}
		let (vs, amb) = group_variants(g, edits, lines, path);
		if let Some(k) = amb
			&& ambiguous.is_none()
		{
			ambiguous = Some((g.start, g.end, k));
		}
		if !vs.is_empty() {
			active.push((g, vs));
		}
	}
	let err_line = || {
		syntax_error_spans(Some(path), authored)
			.first()
			.map(|&(s, _)| s)
	};
	let undecided = |reason: Option<Undecided>| {
		ambiguous.map(|(s, e, k)| {
			EditError::rejected(Rejection::AmbiguousBoundary, match reason.unwrap_or(k) {
				Undecided::Placement => format!(
					"`PUT {s}.={e}:` rejected: as written the file would no longer parse{}. A selected \
					 boundary row is required for the file to parse, but the body indentation does not \
					 establish whether it belongs before or after that row. Re-read the region and \
					 re-issue with a range that excludes every unchanged boundary row.",
					err_line().map_or_default(|l| format!(" (first syntax error near line {l})"))
				),
				Undecided::TrailingComma => format!(
					"`PUT {s}.={e}:` rejected: the body's last non-blank row ends with a comma that \
					 does not parse in place (e.g. a trailing comma before a closing `]` or `}}`); \
					 without that comma this replacement parses. Drop the comma, or include the rows \
					 that should follow it in the same body."
				),
			})
		})
	};
	if active.is_empty() {
		return undecided(None);
	}
	type VariantCombo = (Vec<Option<usize>>, usize, usize, usize);
	let mut combos: Vec<VariantCombo> = vec![(Vec::new(), 0, 0, 0)];
	for (_, vs) in &active {
		let mut next = Vec::new();
		for (c, t, k, d) in &combos {
			let mut none = c.clone();
			none.push(None);
			next.push((none, *t, *k, *d));
			for (idx, v) in vs.iter().enumerate() {
				let mut one = c.clone();
				one.push(Some(idx));
				next.push((one, t + 1, k + v.kept, d + v.dropped));
			}
		}
		next.sort_by_key(|x| (x.1, x.2, x.3));
		next.truncate(512);
		combos = next;
	}
	combos.retain(|x| x.1 > 0);
	combos.sort_by_key(|x| (x.1, x.2, x.3));
	type BestCombo = ((usize, usize, usize), Vec<Option<usize>>, String);
	let mut best: Option<BestCombo> = None;
	for (choices, t, k, d) in combos {
		let key = (t, k, d);
		if best.as_ref().is_some_and(|(bk, ..)| key > *bk) {
			break;
		}
		let chosen: HashMap<usize, &Variant> = active
			.iter()
			.zip(&choices)
			.filter_map(|((g, vs), c)| c.map(|i| (g.insert_indices[0], &vs[i])))
			.collect();
		let (mut cand, mut i) = (Vec::new(), 0);
		while i < edits.len() {
			if let Some(g) = groups.iter().find(|g| g.insert_indices[0] == i) {
				if let Some(v) = chosen.get(&i) {
					cand.extend(v.edits.clone());
				} else {
					cand.extend(
						g.insert_indices
							.iter()
							.chain(&g.delete_indices)
							.map(|&idx| {
								let mut e = edits[idx].clone();
								e.set_index(idx as u32);
								e
							}),
					);
				}
				i = g.delete_indices.last().copied().unwrap() + 1;
			} else {
				let mut e = edits[i].clone();
				e.set_index(i as u32);
				cand.push(e);
				i += 1;
			}
		}
		let text = render(lines, &cand, None).0;
		if text == authored || !parses_cleanly(Some(path), &text) {
			continue;
		}
		if let Some((_, _, bt)) = &best {
			if *bt != text {
				return undecided(Some(Undecided::Placement));
			}
		} else {
			best = Some((key, choices, text));
		}
	}
	let (_, choices, _) = best?;
	let clauses = active
		.iter()
		.zip(&choices)
		.filter_map(|((g, vs), c)| {
			let v = &vs[(*c)?];
			let (s, e, mut parts) = (g.start, g.end, Vec::new());
			if let Some(line) = v.keep {
				let form = if s == e {
					Some(format!("PUT <{s}:"))
				} else if line == s {
					Some(format!("PUT {}.={e}:", s + 1))
				} else if line == e {
					Some(format!("PUT {s}.={}:", e - 1))
				} else {
					None
				};
				parts.push(form.map_or_else(
					|| format!("line {line} stays after the body"),
					|f| format!("line {line} stays (use `{f}`)"),
				));
			}
			if v.drop_l > 0 {
				parts.push(format!(
					"its first {} body row(s), which repeat the line(s) just above the range, are \
					 dropped",
					v.drop_l
				));
			}
			if v.drop_t > 0 {
				parts.push(format!(
					"its last {} body row(s), which repeat the line(s) just below the range, are \
					 dropped",
					v.drop_t
				));
			}
			Some(format!("for `PUT {s}.={e}:` {}", parts.join(" and ")))
		})
		.collect::<Vec<_>>()
		.join("; ");
	let at = err_line().map_or_default(|l| format!(" (first syntax error near line {l})"));
	Some(EditError::rejected(
		Rejection::AmbiguousBoundary,
		format!(
			"Edit rejected: the file parses now but would not after this edit as written{at}. It \
			 parses if, {clauses}. Nothing was applied. If that is what you meant, re-issue it that \
			 way; otherwise correct the body so the result parses."
		),
	))
}

fn body_indent(rows: &[&str]) -> Option<String> {
	let nb: Vec<_> = rows
		.iter()
		.copied()
		.filter(|r| has_content(r) && !is_preprocessor_directive(r))
		.collect();
	if nb.iter().copied().all(is_structural_closer) {
		return None;
	}
	let mut target = leading_indent(nb[0]).to_owned();
	for row in nb {
		let indent = leading_indent(row);
		if target.starts_with(indent) {
			indent.clone_into(&mut target);
		} else if !indent.starts_with(&target) {
			return None;
		}
	}
	Some(target)
}

fn body_relocatable(rows: &[&str], path: &str) -> bool {
	let Some(last) = rows.iter().rposition(|r| has_content(r)).map(|i| i + 1) else {
		return false;
	};
	let mut line = 1_usize;
	while line <= last {
		if !has_content(rows[line - 1]) {
			line += 1;
			continue;
		}
		let end = node_chain(rows, path, line as u32)
			.into_iter()
			.filter(|s| s.start_line == line as u32)
			.map(|s| s.end_line)
			.max()
			.unwrap_or(0) as usize;
		if end == 0 {
			return false;
		}
		if end >= last {
			return end > line;
		}
		line = end + 1;
	}
	false
}

fn landing_rejection(edits: &[Edit], lines: &[&str], path: &str) -> Option<EditError> {
	type LandingGroup = ((u32, u32), Vec<usize>, Option<u32>);
	let mut groups: Vec<LandingGroup> = Vec::new();
	let mut targeted = Vec::new();
	for (idx, edit) in edits.iter().enumerate() {
		edit.push_anchors(&mut targeted);
		if let Edit::Insert {
			cursor: Cursor::AfterAnchor(a),
			line_num,
			replacement: false,
			block_start,
			..
		} = edit
		{
			if let Some(g) = groups.iter_mut().find(|g| g.0 == (a.line, *line_num)) {
				g.1.push(idx);
			} else {
				groups.push(((a.line, *line_num), vec![idx], *block_start));
			}
		}
	}
	let targeted: HashSet<u32> = targeted.into_iter().collect();
	let parses_at = |members: &[usize], landing: u32| {
		let mut trial = edits.to_vec();
		for &idx in members {
			if let Edit::Insert { cursor, .. } = &mut trial[idx] {
				*cursor = Cursor::AfterAnchor(Anchor { line: landing });
			}
		}
		parses_cleanly(Some(path), &render(lines, &trial, None).0)
	};
	for &((anchor, _), ref members, block_start) in &groups {
		let rows: Vec<_> = members
			.iter()
			.filter_map(|&i| {
				if let Edit::Insert { text, .. } = &edits[i] {
					Some(text.as_str())
				} else {
					None
				}
			})
			.collect();
		let Some(target) = body_indent(&rows) else {
			continue;
		};
		let anchor_text = lines.get((anchor - 1) as usize).copied().unwrap_or("");
		if has_content(anchor_text) && indent_deeper(leading_indent(anchor_text), &target) {
			let (mut landing, mut crossed, mut blocked) = (anchor, 0, false);
			for line in anchor + 1..=lines.len() as u32 {
				let text = lines[(line - 1) as usize];
				if !has_content(text) {
					continue;
				}
				if !is_structural_closer(text) || !leading_indent(text).starts_with(&target) {
					break;
				}
				if targeted.contains(&line) {
					blocked = true;
					break;
				}
				landing = line;
				crossed += 1;
				if leading_indent(text).len() == target.len() {
					break;
				}
			}
			if !blocked && landing != anchor && parses_at(members, landing) {
				return Some(EditError::rejected(
					Rejection::AmbiguousBoundary,
					format!(
						"`PUT >{anchor}:` rejected: with the body after line {anchor} the file would no \
						 longer parse. The body is indented shallower than line {anchor} and parses \
						 after line {landing}, past {crossed} closing line{}. Nothing was applied. If \
						 it belongs there, re-issue as `PUT >{landing}:`; for the deeper position \
						 inside the block, indent the body to match.",
						if crossed == 1 { "" } else { "s" }
					),
				));
			}
		}
		if let Some(bs) = block_start {
			if is_structural_closer(anchor_text) && indent_deeper(&target, leading_indent(anchor_text))
			{
				let (mut landing, mut blocked) = (anchor, false);
				for line in (bs + 1..=anchor).rev() {
					let text = lines[(line - 1) as usize];
					if !has_content(text) {
						landing = line - 1;
						continue;
					}
					if !is_structural_closer(text) || !indent_deeper(&target, leading_indent(text)) {
						break;
					}
					if line != anchor && targeted.contains(&line) {
						blocked = true;
						break;
					}
					landing = line - 1;
				}
				if !blocked && landing != anchor && parses_at(members, landing) {
					return Some(EditError::rejected(
						Rejection::AmbiguousBoundary,
						format!(
							"`PUT >{bs}*:` rejected: it lands after the block's closing line {anchor}, \
							 where the file would no longer parse. The body is indented deeper than that \
							 closer and parses inside the block, after line {landing}. Nothing was \
							 applied. If inside was intended, re-issue as `PUT >{landing}:`; otherwise \
							 indent the body to sibling depth."
						),
					));
				}
			}
		} else if indent_columns(&target) < indent_columns(anchor_text) {
			let chain = node_chain(lines, path, anchor);
			if chain
				.iter()
				.any(|n| n.start_line == anchor && n.end_line > anchor)
				&& body_relocatable(&rows, path)
			{
				let mut cands: Vec<_> = chain
					.into_iter()
					.filter(|n| {
						n.end_line > anchor
							&& indent_columns(lines[(n.start_line - 1) as usize])
								<= indent_columns(&target)
					})
					.map(|n| n.end_line)
					.collect();
				cands.sort_unstable();
				cands.dedup();
				for landing in cands {
					if targeted.iter().any(|&l| l > anchor && l <= landing) {
						break;
					}
					if parses_at(members, landing) {
						return Some(EditError::rejected(
							Rejection::AmbiguousBoundary,
							format!(
								"`PUT >{anchor}:` rejected: line {anchor} opens a block, so the body \
								 would land inside it, where the file would no longer parse. The body's \
								 indentation points outside the block, and it parses after line \
								 {landing}, past the whole construct. Nothing was applied. If it belongs \
								 there, re-issue as `PUT >{landing}:` or `PUT >{anchor}*:`.",
							),
						));
					}
				}
			}
		}
	}
	None
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Slot {
	Before,
	Replacement,
	After,
	Delete,
}

fn render(
	original: &[&str],
	edits: &[Edit],
	mut spans: Option<&mut Vec<(u32, u32)>>,
) -> (String, Option<u32>) {
	let (mut first, mut bof, mut eof, mut anchored) = (None, Vec::new(), Vec::new(), Vec::new());
	for edit in edits {
		anchored.push(match edit {
			Edit::Insert { cursor: Cursor::Bof, text, .. } => {
				bof.push(text.as_str());
				continue;
			},
			Edit::Insert { cursor: Cursor::Eof, text, .. } => {
				eof.push(text.as_str());
				continue;
			},
			Edit::Insert { cursor: Cursor::AfterAnchor(a), text, .. } => {
				(a.line, Slot::After, text.as_str())
			},
			Edit::Insert { cursor: Cursor::BeforeAnchor(a), text, replacement, .. } => (
				a.line,
				if *replacement {
					Slot::Replacement
				} else {
					Slot::Before
				},
				text.as_str(),
			),
			Edit::Delete { anchor: a, .. } => (a.line, Slot::Delete, ""),
			_ => continue,
		});
	}
	anchored.sort_by_key(|&(line, ..)| line);
	let (mut lines, mut copied) =
		(Vec::with_capacity(original.len() + anchored.len() + bof.len() + eof.len()), 0);
	for group in anchored.chunk_by(|a, b| a.0 == b.0) {
		let (line, index) = (group[0].0, (group[0].0 - 1) as usize);
		lines.extend_from_slice(
			&original[copied.min(index.min(original.len()))..index.min(original.len())],
		);
		let before = lines.len();
		for slot in [Slot::Before, Slot::Replacement] {
			lines.extend(group.iter().filter(|e| e.1 == slot).map(|e| e.2));
		}
		if !group.iter().any(|e| e.1 == Slot::Delete) {
			lines.push(original.get(index).copied().unwrap_or(""));
		}
		lines.extend(group.iter().filter(|e| e.1 == Slot::After).map(|e| e.2));
		if let Some(sp) = spans.as_deref_mut() {
			sp.push(if lines.len() > before {
				(before as u32 + 1, lines.len() as u32)
			} else {
				((before as u32).max(1), before as u32 + 1)
			});
		}
		copied = index + 1;
		first.get_or_insert(line);
	}
	if let Some(rest) = original.get(copied..) {
		lines.extend_from_slice(rest);
	}
	if !bof.is_empty() {
		let count = bof.len() as u32;
		if lines.len() == 1 && lines[0].is_empty() {
			lines = bof;
		} else {
			lines.splice(0..0, bof);
		}
		if let Some(sp) = spans.as_deref_mut() {
			for s in sp.iter_mut() {
				*s = (s.0 + count, s.1 + count);
			}
			sp.push((1, count));
		}
		first = Some(1);
	}
	if !eof.is_empty() {
		let count = eof.len();
		let at = if lines.len() == 1 && lines[0].is_empty() {
			lines = eof;
			1
		} else {
			let idx = if lines.last().is_some_and(|l| l.is_empty()) {
				lines.len() - 1
			} else {
				lines.len()
			};
			lines.splice(idx..idx, eof);
			idx + 1
		};
		if let Some(sp) = spans {
			sp.push((at as u32, (at + count - 1) as u32));
		}
		first = Some(first.map_or(at as u32, |old| old.min(at as u32)));
	}
	(lines.join("\n"), first)
}

pub fn apply_edits(
	text: &str,
	edits: &[Edit],
	mut options: ApplyOptions<'_>,
) -> Result<ApplyResult, EditError> {
	if edits.is_empty() {
		return Ok(ApplyResult { text: text.to_owned(), ..ApplyResult::default() });
	}
	let (lines, mut local_cb, mut warnings) =
		(text.split('\n').collect::<Vec<_>>(), Clipboard::default(), Vec::new());
	let concrete = resolve_clipboard_edits(
		edits,
		&lines,
		options.clipboard.as_deref_mut().unwrap_or(&mut local_cb),
		options.on_empty_paste,
		&mut |w| warnings.push(w),
	)?;
	let mut target = Vec::new();
	for edit in concrete.into_owned() {
		match edit {
			Edit::Block { .. } => {
				return Err(EditError::apply(
					"internal error: unresolved block edit reached the applier (resolveBlockEdits was \
					 not run).",
				));
			},
			Edit::Cut { .. } | Edit::Paste { .. } => {
				return Err(EditError::apply(
					"internal error: unresolved clipboard edit reached the applier \
					 (resolveClipboardEdits was not run).",
				));
			},
			_ => target.push(edit),
		}
	}
	if lines.len() > 1 && lines.last().is_some_and(|l| l.is_empty()) {
		let phantom = lines.len() as u32;
		if target.iter().any(|e| matches!(e, Edit::Insert { cursor: Cursor::BeforeAnchor(a), replacement: true, .. } if a.line == phantom)) { return Err(out_of_range(phantom, lines.len() - 1)); }
		target.retain(|e| !matches!(e, Edit::Delete { anchor, .. } if anchor.line == phantom));
	}
	let mut all_anchors = Vec::new();
	for (idx, edit) in target.iter_mut().enumerate() {
		edit.set_index(idx as u32);
		edit.push_anchors(&mut all_anchors);
	}
	for line in all_anchors {
		if line < 1 || line as usize > lines.len() {
			return Err(out_of_range(line, lines.len()));
		}
	}
	let mut changed = Vec::new();
	let (result, first_changed_line) = render(&lines, &target, Some(&mut changed));
	let (baseline, authored_parses) =
		(parses_cleanly(options.path, text), parses_cleanly(options.path, &result));
	let groups = replacement_groups(&target);
	let literal = check_echoes(&groups, &target, &lines, options.path, authored_parses)?;
	if baseline
		&& !authored_parses
		&& let Some(path) = options.path.filter(|p| has_syntax_oracle(p))
	{
		if let Some(err) = landing_rejection(&target, &lines, path) {
			return Err(err);
		}
		if let Some(err) = boundary_fix_rejection(&groups, &target, &lines, path, &result, &literal) {
			return Err(err);
		}
		if let Some(line) = syntax_error_spans(Some(path), &result)
			.into_iter()
			.find_map(|(es, ee)| {
				changed
					.iter()
					.find_map(|&(s, e)| (es <= e + 1 && ee + 1 >= s).then(|| es.max(s)))
			}) {
			warnings.push(format!(
				"Tree-sitter parsed this file before the edit but reports a syntax error near line \
				 {line} after it, within the edited lines. Re-read that region and fix it if the edit \
				 broke it; if the code is valid, this is a parser limitation and needs no action."
			));
		}
	}
	Ok(ApplyResult { text: result, first_changed_line, warnings, block_resolutions: Vec::new() })
}
