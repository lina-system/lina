//! Snapshot-tag mismatch diagnostics.

use std::collections::BTreeSet;

use super::messages::{anchored_context_lines, format_context_rows, format_line_runs};
use crate::error::{EditError, Rejection};

pub struct MismatchDetails {
	pub path:               Option<String>,
	pub expected_file_hash: String,
	pub actual_file_hash:   String,
	pub file_lines:         Vec<String>,
	pub anchor_lines:       Vec<u32>,
	pub moved_anchors:      Vec<(u32, u32)>,
	pub changed_anchors:    Vec<(u32, u32)>,
	pub removed_anchors:    Vec<(u32, u32)>,
	pub hash_recognized:    bool,
	pub tag_origin_paths:   Vec<String>,
}

pub fn format_mismatch_message(d: &MismatchDetails) -> String {
	let path = d.path.as_ref().map_or_default(|p| format!(" for {p}"));
	let display = mismatch_context_lines(
		&d.anchor_lines,
		d.changed_anchors.iter().chain(&d.removed_anchors),
		d.file_lines.len(),
	);
	let context = format_context_rows(&display, &d.anchor_lines, &d.file_lines);
	let mut lines = if d.hash_recognized {
		let mut out = vec![
			format!("Edit rejected{path}: file changed between read and edit."),
			format!(
				"Section is bound to #{}, but the current file hashes to #{}. If a prior edit in this \
				 session modified this file, copy the [path#newhash] header from that edit's \
				 response; otherwise re-read the file with `read` to refresh the tag before retrying.",
				d.expected_file_hash, d.actual_file_hash
			),
		];
		if !d.moved_anchors.is_empty() {
			let mut sorted = d.moved_anchors.clone();
			sorted.sort_unstable();
			let moves = sorted
				.chunk_by(|&(oa, na), &(ob, nb)| ob == oa + 1 && nb == na + 1)
				.map(|r| {
					let ((fo, fn_), (lo, ln)) = (r[0], r[r.len() - 1]);
					if r.len() == 1 {
						format!("{fo}→{fn_}")
					} else {
						format!("{fo}-{lo}→{fn_}-{ln}")
					}
				})
				.collect::<Vec<_>>()
				.join(", ");
			out.push(format!(
				"Lines moved since #{}: {moves}. The rows below use the current numbers; anchors at \
				 the old numbers now name other lines.",
				d.expected_file_hash
			));
		}
		for (label, anchors) in [("Changed", &d.changed_anchors), ("Removed", &d.removed_anchors)] {
			if !anchors.is_empty() {
				let (mut authored, mut nearest): (Vec<_>, Vec<_>) = (
					anchors.iter().map(|&(o, _)| o).collect(),
					anchors.iter().map(|&(_, n)| n).collect(),
				);
				authored.sort_unstable();
				authored.dedup();
				nearest.sort_unstable();
				nearest.dedup();
				out.push(format!(
					"{label} since #{}: line {} (nearest current {} {}). Check what now stands there \
					 before anchoring an edit on it.",
					d.expected_file_hash,
					format_line_runs(&authored),
					if nearest.len() == 1 { "row" } else { "rows" },
					format_line_runs(&nearest)
				));
			}
		}
		out
	} else {
		let mut out = vec![if d.expected_file_hash.is_empty() {
			format!(
				"Edit rejected{path}: the header needs this file's current tag, #{}.",
				d.actual_file_hash
			)
		} else {
			format!("Edit rejected{path}: hash #{} is not from this session.", d.expected_file_hash)
		}];
		for origin in &d.tag_origin_paths {
			out.push(format!(
				"Hash #{} was issued in this session for {origin}.",
				d.expected_file_hash
			));
		}
		// Never suggest resending a tag issued for another file (wrong-tree write
		// guard).
		out.push(if !context.is_empty() && d.tag_origin_paths.is_empty() {
			format!(
				"The current file hashes to #{0}. If the rows below are the ones you mean, resend the \
				 edit under #{0}; otherwise re-read the file with `read` and copy its [path#tag] \
				 header verbatim.",
				d.actual_file_hash
			)
		} else {
			format!(
				"The current file hashes to #{}. Re-read the file with `read` and copy its [path#tag] \
				 header verbatim.",
				d.actual_file_hash
			)
		});
		out
	};
	if !context.is_empty() {
		lines.push(String::new());
		lines.extend(context);
	}
	lines.join("\n")
}

pub fn mismatch_context_lines<'a>(
	anchor_lines: &[u32],
	estimates: impl IntoIterator<Item = &'a (u32, u32)>,
	line_count: usize,
) -> BTreeSet<u32> {
	let mut centers = anchor_lines.to_vec();
	centers.extend(estimates.into_iter().map(|&(_, near)| near));
	anchored_context_lines(&centers, line_count)
}

pub fn mismatch_error(d: &MismatchDetails) -> EditError {
	let reason = if d.hash_recognized {
		Rejection::StaleTag
	} else if d.expected_file_hash.is_empty() {
		Rejection::MissingTag
	} else if d.tag_origin_paths.is_empty() {
		Rejection::UnknownTag
	} else {
		Rejection::OtherFileTag
	};
	EditError::rejected(reason, format_mismatch_message(d))
}
