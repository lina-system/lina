//! Section staging: prepare/commit split for hashline patches.

use std::{
	borrow::Cow,
	collections::{BTreeSet, HashMap},
	sync::Arc,
};

use super::{
	apply::{ApplyOptions, EmptyPaste, apply_edits, replacement_groups},
	block::{Unresolved, has_block_edit, resolve_block_edits},
	clipboard::validate_clipboard_sequence,
	input::{Parsed, Patch, PatchSection},
	messages::{RevealedLine, UnseenLinesReveal, format_line_ranges, unseen_lines_message},
	mismatch::{MismatchDetails, mismatch_context_lines, mismatch_error},
	parser::ParseFailure,
	recovery::{RecoveryArgs, Relocation, current_line_map, relocate_lines, try_recover},
	types::{ApplyResult, BlockOpKind, BlockResolution, Edit, FileOp},
};
use crate::{
	diff_string::{BlockContextSource, generate_diff_string},
	engine::{FileOp as EngineFileOp, HeaderKind, Location, Resolved, StagedFile},
	error::{EditError, Rejection},
	files::FileSource,
	store::{Clipboard, EditStore, Snapshot, file_hash, payload_hash},
};

fn parse_with_range_diagnostics(
	section: &PatchSection,
	files: &mut dyn FileSource,
) -> Result<Parsed, EditError> {
	match section.parse_body(false) {
		Ok(parsed) => Ok(parsed),
		Err(ParseFailure::InvalidAbsoluteRange(err)) => {
			let start_line = err.start_line;
			let enriched = files.read(&section.path).ok().and_then(|read| {
				super::block::native_block_resolver(&section.path, &read.text, start_line)
					.filter(|s| s.start == start_line && s.end > s.start)
					.map(|s| err.with_block(s))
			});
			Err(ParseFailure::InvalidAbsoluteRange(enriched.unwrap_or(err)).into())
		},
		Err(err) => Err(err.into()),
	}
}

pub fn no_change_diagnostic(path: &str) -> String {
	format!(
		"Edits to {path} parsed and applied cleanly, but produced no change: your body row(s) are \
		 byte-identical to the file at the targeted lines. The bug is somewhere else — re-read the \
		 file before issuing another edit. Do NOT widen the payload or add lines; verify the anchor \
		 first."
	)
}

pub fn no_change_loop_diagnostic(path: &str, count: u32) -> String {
	format!(
		"STOP. Edits to {path} have been a byte-identical no-op {count} times in a row — the patch \
		 body matches the file at the targeted lines and the soft hint did not break the cycle. \
		 Cease re-issuing this payload. Either the intended change is already on disk (move on), or \
		 your anchor is wrong (re-read the file with `read` to observe the current line numbers and \
		 tag, then author a different edit). This exact payload will keep being rejected until it \
		 changes."
	)
}

pub(crate) fn mismatch(
	section: &PatchSection,
	canonical: &Location,
	normalized: &str,
	expected: &str,
	store: &EditStore,
) -> EditError {
	let (actual, file_lines) = (
		file_hash(normalized),
		normalized
			.split('\n')
			.map(str::to_owned)
			.collect::<Vec<_>>(),
	);
	let authored = section.collect_anchor_lines().unwrap_or_default();
	let previous = store.by_hash(canonical, expected);
	let (mut anchor_lines, mut moved, mut changed, mut removed, mut withheld) =
		(Vec::new(), Vec::new(), Vec::new(), Vec::new(), BTreeSet::new());
	match &previous {
		Some(prev) => {
			for (&old, rel) in authored
				.iter()
				.zip(relocate_lines(&prev.text, normalized, &authored))
			{
				match rel {
					Relocation::Exact(new) => {
						anchor_lines.push(new);
						if new != old {
							moved.push((old, new));
							withheld.insert(old);
						}
					},
					Relocation::Changed(near) => {
						changed.push((old, near));
						if near != old {
							withheld.insert(old);
						}
					},
					Relocation::Removed(near) => {
						removed.push((old, near));
						withheld.insert(old);
					},
				}
			}
			anchor_lines.sort_unstable();
			anchor_lines.dedup();
			for l in &anchor_lines {
				withheld.remove(l);
			}
		},
		None => anchor_lines = authored,
	}
	record_reply_provenance(store, canonical, normalized, || {
		mismatch_context_lines(&anchor_lines, changed.iter().chain(&removed), file_lines.len())
			.difference(&withheld)
			.copied()
			.collect()
	});
	mismatch_error(&MismatchDetails {
		path: Some(section.path.clone()),
		expected_file_hash: expected.to_owned(),
		actual_file_hash: actual,
		file_lines,
		anchor_lines,
		moved_anchors: moved,
		changed_anchors: changed,
		removed_anchors: removed,
		hash_recognized: previous.is_some(),
		tag_origin_paths: tag_origin_paths(store, canonical, expected),
	})
}

fn tag_origin_paths(store: &EditStore, canonical: &Location, tag: &str) -> Vec<String> {
	let mut paths: Vec<_> = store
		.paths_with_hash(tag)
		.into_iter()
		.filter(|p| p != canonical)
		.map(|p| p.display().into_owned())
		.collect();
	paths.sort();
	paths.dedup();
	paths
}

pub fn header_only_error(path: &str, files: &mut dyn FileSource) -> EditError {
	let resolved = match files.resolve(path, false) {
		Ok(r) => r,
		Err(e) => return e,
	};
	match files.try_read(&resolved) {
		Ok(Some(read)) => EditError::rejected(
			Rejection::HeaderOnly,
			format!(
				"Edit rejected for {path}: no ops follow the header; put them under this file's \
				 current tag, #{}.",
				file_hash(&read.text)
			),
		),
		Ok(None) => EditError::rejected(
			Rejection::FileNotFound,
			format!("File not found: {path}. Use the write tool to create new files."),
		),
		Err(e) => e,
	}
}

fn shifted_images(old_text: &str, new_text: &str) -> Vec<Option<u32>> {
	let (old_lines, new_lines): (Vec<_>, Vec<_>) =
		(old_text.split('\n').collect(), new_text.split('\n').collect());
	let (old_ids, new_ids) = lina_agent_runtime_diff::intern(&old_lines, &new_lines);
	let (mut image, mut old_line, mut current) = (vec![None; new_lines.len()], 1_u32, 1_u32);
	for run in lina_agent_runtime_diff::myers_diff(&old_ids, &new_ids) {
		if run.added {
			current += run.count;
			continue;
		}
		if run.removed {
			old_line += run.count;
			continue;
		}
		for _ in 0..run.count {
			if let Some(slot) = image.get_mut(current as usize - 1) {
				*slot = Some(old_line);
			}
			current += 1;
			old_line += 1;
		}
	}
	image
}

type VersionMap = (Arc<BTreeSet<u32>>, bool, Vec<Option<u32>>);

fn version_maps(versions: &[Snapshot], current_text: &str) -> Vec<VersionMap> {
	versions
		.iter()
		.filter_map(|v| {
			let seen = v.seen_lines.clone().filter(|s| !s.is_empty())?;
			let same = &*v.text == current_text;
			Some((
				seen,
				same,
				if same {
					Vec::new()
				} else {
					shifted_images(&v.text, current_text)
				},
			))
		})
		.collect()
}

fn unique_evidence<'a>(current_lines: &[&'a str], line: u32) -> Option<&'a str> {
	let content = usize::try_from(line)
		.ok()
		.and_then(|n| n.checked_sub(1))
		.and_then(|n| current_lines.get(n))?
		.trim();
	(content.chars().count() >= 8
		&& current_lines.iter().filter(|o| o.trim() == content).count() == 1)
		.then_some(content)
}

fn line_carries(body_line: &str, evidence: &str) -> bool {
	let is_id = |c: char| c.is_alphanumeric() || c == '_';
	let (si, ei) = (evidence.starts_with(is_id), evidence.ends_with(is_id));
	body_line.match_indices(evidence).any(|(at, _)| {
		(!si || !body_line[..at].chars().next_back().is_some_and(is_id))
			&& (!ei
				|| !body_line[at + evidence.len()..]
					.chars()
					.next()
					.is_some_and(is_id))
	})
}

fn body_targets(
	body: &[String],
	current_lines: &[&str],
	first: u32,
	last: u32,
	replaced_through: u32,
) -> bool {
	let Some(head) = unique_evidence(current_lines, first) else {
		return false;
	};
	let Some(head_at) = body.iter().position(|l| line_carries(l, head)) else {
		return false;
	};
	if replaced_through
		.checked_add(1)
		.and_then(|l| unique_evidence(current_lines, l))
		.is_some_and(|n| body.iter().any(|l| line_carries(l, n)))
	{
		return false;
	}
	first == last
		|| unique_evidence(current_lines, last).is_some_and(|tail| {
			body
				.iter()
				.rposition(|l| line_carries(l, tail))
				.is_some_and(|at| at >= head_at)
		})
}

fn rescue_shifted_anchors(
	section: &PatchSection,
	store: &EditStore,
	canonical: &Location,
	current_text: &str,
	unseen: &[u32],
) -> Result<Vec<u32>, EditError> {
	let (pending, current_lines): (BTreeSet<u32>, Vec<&str>) =
		(unseen.iter().copied().collect(), current_text.split('\n').collect());
	let maps = version_maps(&store.versions(canonical), current_text);
	let mut rescued = Vec::new();
	for g in replacement_groups(section.edits()?) {
		let gu: Vec<u32> = (g.start..=g.end).filter(|l| pending.contains(l)).collect();
		let (Some(&first), Some(&last)) = (gu.first(), gu.last()) else {
			continue;
		};
		if body_targets(&g.payload, &current_lines, first, last, g.end)
			&& gu.iter().all(|&l| {
				maps.iter().any(|(seen, same, img)| {
					if *same {
						seen.contains(&l)
					} else {
						usize::try_from(l)
							.ok()
							.and_then(|n| n.checked_sub(1))
							.and_then(|n| img.get(n).copied().flatten())
							.is_some_and(|src| seen.contains(&src))
					}
				})
			}) {
			rescued.extend(gu);
		}
	}
	Ok(rescued)
}

fn guarded_lines(
	section: &PatchSection,
	blocks: &[BlockResolution],
) -> Result<Vec<u32>, EditError> {
	let mut lines: BTreeSet<u32> = section.collect_anchor_lines()?.into_iter().collect();
	for b in blocks {
		if matches!(b.op, BlockOpKind::Replace | BlockOpKind::Cut) {
			lines.extend(b.start..=b.end);
		}
	}
	Ok(lines.into_iter().collect())
}

#[allow(
	clippy::too_many_arguments,
	reason = "validation passes caller snapshot, store, and display cap directly"
)]
fn assert_seen_lines(
	section: &PatchSection,
	blocks: &[BlockResolution],
	expected: &str,
	canonical: &Location,
	store: &EditStore,
	text: &str,
	current: Option<&str>,
	max_columns: usize,
) -> Result<(), EditError> {
	let Some(snapshot) = store.by_content(canonical, text) else {
		if max_columns == 0 {
			return Ok(());
		}
		let mut anchors = guarded_lines(section, blocks)?.into_iter().peekable();
		let mut wide = Vec::new();
		for (n, line) in (1u32..).zip(text.split('\n')) {
			while anchors.next_if(|&a| a < n).is_some() {}
			if anchors.peek().is_none() {
				break;
			}
			if anchors.next_if_eq(&n).is_some() && line.len() > max_columns {
				wide.push(n);
			}
		}
		if wide.is_empty() {
			return Ok(());
		}
		let r = format_line_ranges(&wide);
		return Err(EditError::rejected(
			Rejection::UnseenLines,
			format!(
				"This edit anchors to lines {r} of {}, which exceed the display column cap, and no \
				 retained read shows them in full. Read `{}:{}:raw` for their full content, then \
				 re-issue the edit.",
				section.path,
				section.path,
				r.replace(", ", ",")
			),
		));
	};
	let Some(seen) = snapshot.seen_lines.filter(|s| !s.is_empty()) else {
		return Ok(());
	};
	let guarded = guarded_lines(section, blocks)?;
	let mut unseen: Vec<u32> = guarded
		.iter()
		.copied()
		.filter(|l| !seen.contains(l))
		.collect();
	if unseen.is_empty() {
		return Ok(());
	}
	let rescued: BTreeSet<u32> = rescue_shifted_anchors(section, store, canonical, text, &unseen)?
		.into_iter()
		.collect();
	if !rescued.is_empty() {
		unseen.retain(|l| !rescued.contains(l));
		if unseen.is_empty() {
			return Ok(());
		}
	}
	let source: Vec<&str> = snapshot.text.split('\n').collect();
	let mut cut = false;
	for &line in &unseen {
		let Some(val) = usize::try_from(line)
			.ok()
			.and_then(|n| n.checked_sub(1))
			.and_then(|n| source.get(n))
		else {
			continue;
		};
		cut |= max_columns != 0 && val.len() > max_columns;
		if val.chars().count() > 512 {
			return Err(if let Some(curr) = current {
				stale_unseen_rejection(
					section, &unseen, &guarded, expected, canonical, store, text, curr, true,
				)
			} else {
				let r = format_line_ranges(&unseen);
				EditError::rejected(
					Rejection::UnseenLines,
					format!(
						"This edit anchors to lines {r} of {} that were not fully displayed. Read \
						 `{}:{}:raw` for their full content, then re-issue the edit.",
						section.path,
						section.path,
						r.replace(", ", ",")
					),
				)
			});
		}
	}
	let revealed: Vec<_> = unseen
		.iter()
		.take(40)
		.filter_map(|&line| {
			Some(RevealedLine {
				line,
				text: (*source.get(usize::try_from(line).ok()?.checked_sub(1)?)?).to_owned(),
			})
		})
		.collect();
	let truncated = unseen.len() > revealed.len();
	if truncated && let Some(curr) = current {
		return Err(stale_unseen_rejection(
			section, &unseen, &guarded, expected, canonical, store, text, curr, cut,
		));
	}
	if !truncated {
		store.record_seen_lines(
			canonical,
			expected,
			&revealed.iter().map(|r| r.line).collect::<Vec<_>>(),
		);
	}
	Err(EditError::rejected(
		Rejection::UnseenLines,
		unseen_lines_message(
			&section.path,
			&unseen,
			expected,
			&UnseenLinesReveal { lines: revealed, truncated },
			cut,
		),
	))
}

#[allow(
	clippy::too_many_arguments,
	reason = "rejection builder forwards caller snapshot, current text, and store context"
)]
fn stale_unseen_rejection(
	section: &PatchSection,
	unseen: &[u32],
	guarded: &[u32],
	expected: &str,
	canonical: &Location,
	store: &EditStore,
	text: &str,
	current: &str,
	raw: bool,
) -> EditError {
	let map = current_line_map(text, current);
	let Some(live) = unseen
		.iter()
		.map(|l| map.get(l).copied())
		.collect::<Option<Vec<_>>>()
	else {
		return mismatch(section, canonical, current, expected, store);
	};
	let unseen_set: BTreeSet<u32> = unseen.iter().copied().collect();
	let live_tag = record_reply_provenance(store, canonical, current, || {
		guarded
			.iter()
			.filter(|l| !unseen_set.contains(l))
			.filter_map(|l| map.get(l).copied())
			.collect()
	});
	let (r, lr, raw_s) =
		(format_line_ranges(unseen), format_line_ranges(&live), if raw { ":raw" } else { "" });
	EditError::rejected(
		Rejection::UnseenLines,
		format!(
			"This edit anchors to lines {r} of {p} that [{p}#{expected}] never displayed in full. \
			 The file has changed since that tag: those lines are now lines {lr}, under \
			 [{p}#{live_tag}]. Read `{p}:{}{raw_s}` first, then re-issue the edit under \
			 [{p}#{live_tag}] with current line numbers.",
			lr.replace(", ", ","),
			p = section.path
		),
	)
}

fn record_reply_provenance(
	store: &EditStore,
	canonical: &Location,
	text: &str,
	displayed: impl FnOnce() -> Vec<u32>,
) -> String {
	if store
		.by_content(canonical, text)
		.is_some_and(|s| s.seen_lines.is_none_or(|seen| seen.is_empty()))
	{
		return store.record(canonical, text, None);
	}
	let mut lines = displayed();
	lines.push(0); // keeps seen set restrictive even when no rows printed
	store.record(canonical, text, Some(&lines))
}

pub(crate) fn apply_with_recovery(
	section: &PatchSection,
	canonical: &Location,
	normalized: &str,
	edits: &[Edit],
	clipboard: &mut Clipboard,
	store: &EditStore,
	seen_line_guard: Option<usize>,
) -> Result<ApplyResult, EditError> {
	let expected = section.file_hash.as_deref().unwrap_or_default();
	let live_matches = file_hash(normalized).eq_ignore_ascii_case(expected);
	if live_matches && !store.has_hash(canonical, expected) {
		let origins = tag_origin_paths(store, canonical, expected);
		if !origins.is_empty() {
			return Err(EditError::rejected(
				Rejection::OtherFileTag,
				format!(
					"Edit rejected for {}: the header resolves to {}, but hash #{expected} was issued \
					 in this session for {} (identical content shares a tag). Nothing was applied. To \
					 edit the file you read, put its full path in the header; to edit {}, read it \
					 first.",
					section.path,
					canonical.display(),
					origins.join(", "),
					canonical.display()
				),
			));
		}
	}
	let stored = store.by_hash(canonical, expected);
	let (mut block_resolutions, mut warnings) = (Vec::new(), Vec::new());
	let resolved = if has_block_edit(edits) {
		let base = if live_matches {
			normalized
		} else if let Some(s) = &stored {
			&s.text
		} else {
			return Err(mismatch(section, canonical, normalized, expected, store));
		};
		resolve_block_edits(
			edits,
			base,
			&section.path,
			Unresolved::Throw,
			&mut |r| block_resolutions.push(r),
			&mut |w| warnings.push(w),
		)?
	} else {
		Cow::Borrowed(edits)
	};
	validate_clipboard_sequence(&resolved, clipboard)?;
	if live_matches {
		if let Some(max_cols) = seen_line_guard {
			assert_seen_lines(
				section,
				&block_resolutions,
				expected,
				canonical,
				store,
				normalized,
				None,
				max_cols,
			)?;
		}
		let mut res = apply_edits(normalized, &resolved, ApplyOptions {
			clipboard:      Some(clipboard),
			path:           Some(canonical.display().as_ref()),
			on_empty_paste: EmptyPaste::Throw,
		})?;
		res.block_resolutions = block_resolutions;
		warnings.extend(res.warnings);
		res.warnings = warnings;
		return Ok(res);
	}
	if resolved.is_empty() {
		return Err(mismatch(section, canonical, normalized, expected, store));
	}
	if !resolved.iter().any(Edit::is_anchor_scoped) {
		let mut res = apply_edits(normalized, &resolved, ApplyOptions {
			clipboard:      Some(clipboard),
			path:           Some(canonical.display().as_ref()),
			on_empty_paste: EmptyPaste::Throw,
		})?;
		warnings.push(
			"Applied the `PUT <1:`/`PUT >$:` edit despite a stale snapshot tag (file changed since \
			 your read) — head/tail position is content-independent. Re-read if the drift was \
			 unexpected."
				.to_owned(),
		);
		warnings.extend(res.warnings);
		res.warnings = warnings;
		return Ok(res);
	}
	if let Some(rec) = try_recover(store, RecoveryArgs {
		path:         canonical,
		current_text: normalized,
		file_hash:    expected,
		edits:        &resolved,
		clipboard:    Some(clipboard),
	})? {
		if let (Some(max_cols), Some(snap)) = (seen_line_guard, &stored) {
			assert_seen_lines(
				section,
				&block_resolutions,
				expected,
				canonical,
				store,
				&snap.text,
				Some(normalized),
				max_cols,
			)?;
		}
		warnings.extend(rec.warnings);
		return Ok(ApplyResult {
			text: rec.text,
			first_changed_line: rec.first_changed_line,
			warnings,
			block_resolutions: Vec::new(),
		});
	}
	Err(mismatch(section, canonical, normalized, expected, store))
}

fn format_block_resolution(r: &BlockResolution) -> String {
	let (op, suffix) = match r.op {
		BlockOpKind::Replace => (format!("PUT {}*:", r.anchor_line), String::new()),
		BlockOpKind::InsertAfter => {
			(format!("PUT >{}*:", r.anchor_line), format!("; body lands after line {}", r.end))
		},
		BlockOpKind::Cut => (format!("CUT {}*", r.anchor_line), String::new()),
		BlockOpKind::PasteAfter => {
			(format!("PUT >{}*", r.anchor_line), format!("; clipboard lands after line {}", r.end))
		},
	};
	let lines = r.end - r.start + 1;
	let span = if r.start == r.end {
		format!("line {}", r.start)
	} else {
		format!("lines {}-{}", r.start, r.end)
	};
	format!("{op} → resolved {span} ({lines} line{}){suffix}", if lines == 1 { "" } else { "s" })
}

pub(crate) fn recover_target(
	section: &PatchSection,
	initial: &Resolved,
	files: &mut dyn FileSource,
	store: &EditStore,
) -> Result<Option<(PatchSection, Resolved)>, EditError> {
	let Location::Disk(initial_path) = &initial.location;
	if files.exists(&initial.location) {
		return Ok(None);
	}
	let Some(tag) = section.file_hash.as_deref() else {
		return Ok(None);
	};
	let mut candidates: Vec<_> = store
		.paths_with_hash(tag)
		.into_iter()
		.map(|Location::Disk(p)| p)
		.filter(|p| p.file_name() == initial_path.file_name() && p != initial_path)
		.collect();
	candidates.sort();
	candidates.dedup();
	let [path] = candidates.as_slice() else {
		return Ok(None);
	};
	let display = path.to_string_lossy().into_owned();
	if !files.policy().allow_tag_path_recovery(&section.path, path) {
		return Err(EditError::rejected(
			Rejection::FileNotFound,
			format!(
				"File not found: {}. Hash #{tag} was issued in this session for {display}; if that is \
				 the file you mean, re-issue the edit under [{display}#{tag}]. Nothing was applied.",
				section.path
			),
		));
	}
	Ok(Some((section.with_path(&display), Resolved {
		location: Location::Disk(path.clone()),
		display,
	})))
}

fn claim_canonical(
	map: &mut HashMap<Location, String>,
	key: Location,
	path: &str,
) -> Result<(), EditError> {
	match map.insert(key, path.to_owned()) {
		Some(prev) => Err(EditError::apply(format!(
			"Multiple hashline sections resolve to the same file ({prev} and {path}). Merge their \
			 ops under one header before applying."
		))),
		None => Ok(()),
	}
}

pub fn stage_patch(
	patch: &Patch,
	raw_input: &str,
	enforce_seen_lines: bool,
	max_columns: usize,
	files: &mut dyn FileSource,
	store: &EditStore,
) -> Result<Vec<StagedFile>, EditError> {
	let (seen_guard, mut clipboard) =
		(enforce_seen_lines.then_some(max_columns), store.start_clipboard_batch());
	let (mut staged, mut canonical_paths, mut replies) =
		(Vec::with_capacity(patch.sections.len()), HashMap::new(), Vec::new());
	for orig in &patch.sections {
		match stage_section(orig, seen_guard, files, store, &mut clipboard, &mut canonical_paths) {
			Ok(item) => staged.push(item),
			Err(EditError::Rejected { reason: Rejection::UnseenLines, message }) => {
				replies.push(message);
			},
			Err(err) if replies.is_empty() => return Err(err),
			Err(err @ EditError::Rejected { .. }) => replies.push(format!("[{}]: {err}", orig.path)),
			Err(_) => {},
		}
	}
	if !replies.is_empty() {
		return Err(EditError::rejected(Rejection::UnseenLines, replies.join("\n\n")));
	}
	if let Some(item) = staged.iter_mut().find(|i| i.op == EngineFileOp::Noop) {
		let (count, escalate) =
			store.record_noop(&item.location.canonical_key(), payload_hash(raw_input));
		let [only] = patch.sections.as_slice() else {
			return Err(EditError::rejected(
				Rejection::NoChange,
				if escalate {
					no_change_loop_diagnostic(&item.display, count)
				} else {
					no_change_diagnostic(&item.display)
				},
			));
		};
		if escalate {
			return Err(EditError::rejected(
				Rejection::NoChange,
				no_change_loop_diagnostic(&only.path, count),
			));
		}
		item.text_override = Some(no_change_diagnostic(&only.path));
	}
	Ok(staged)
}

fn stage_section(
	orig: &PatchSection,
	seen_guard: Option<usize>,
	files: &mut dyn FileSource,
	store: &EditStore,
	clipboard: &mut Clipboard,
	canonical_paths: &mut HashMap<Location, String>,
) -> Result<StagedFile, EditError> {
	let parsed = parse_with_range_diagnostics(orig, files)?;
	let (tag, initial) = (orig.file_hash.as_deref(), files.resolve(&orig.path, false)?);
	let recovered = recover_target(orig, &initial, files, store)?;
	let (section, resolved) = recovered.as_ref().map_or((orig, &initial), |(s, r)| (s, r));
	let undecodable_del = tag.filter(|_| matches!(parsed.file_op, Some(FileOp::Rem)));
	let read = match files.try_read(resolved) {
		Ok(read) => read,
		Err(err) if err.is_invalid_utf8() && undecodable_del.is_some() => None,
		Err(err) => return Err(err),
	};
	let mut warnings = parsed.warnings.clone();
	let Some(read) = read else {
		if let Some(tag) = undecodable_del
			&& files.exists(&resolved.location)
		{
			if section.path != orig.path {
				warnings.push(format!(
					"Path \"{}\" does not exist; matched its filename and snapshot tag #{tag} to {} \
					 (read earlier this session). Anchor future edits on [{}#TAG].",
					orig.path, section.path, section.path
				));
			}
			claim_canonical(canonical_paths, resolved.location.canonical_key(), &orig.path)?;
			let mut item =
				StagedFile::new(section.path.clone(), resolved.location.clone(), EngineFileOp::Delete);
			item.header = HeaderKind::HashlineTag;
			item.warnings = warnings;
			item.record_snapshot = true;
			item.clipboard_after = Some(clipboard.fork());
			return Ok(item);
		}
		return Err(EditError::rejected(
			Rejection::FileNotFound,
			format!("File not found: {}. Use the write tool to create new files.", section.path),
		));
	};
	let Some(tag) = tag else {
		return Err(mismatch(section, &read.canonical, &read.text, "", store));
	};
	claim_canonical(canonical_paths, read.canonical.clone(), &orig.path)?;
	let move_to = if let Some(FileOp::Move { dest }) = &parsed.file_op {
		let dst = files.resolve(dest, false)?;
		if dst.location.canonical_key() == read.canonical {
			return Err(EditError::apply(format!("MV destination is the same as {}.", section.path)));
		}
		Some(dst)
	} else {
		None
	};
	let mut apply = apply_with_recovery(
		section,
		&read.canonical,
		&read.text,
		&parsed.edits,
		clipboard,
		store,
		seen_guard,
	)?;
	if matches!(parsed.file_op, Some(FileOp::Rem)) {
		apply.text.clone_from(&read.text);
		apply.first_changed_line = None;
	}
	if section.path != orig.path {
		warnings.push(format!(
			"Path \"{}\" does not exist; matched its filename and snapshot tag #{tag} to {} (read \
			 earlier this session). Anchor future edits on [{}#TAG].",
			orig.path, section.path, section.path
		));
	}
	warnings.extend(apply.warnings.clone());
	let engine_op = match parsed.file_op {
		Some(FileOp::Rem) => EngineFileOp::Delete,
		_ if apply.text == read.text && parsed.file_op.is_none() => EngineFileOp::Noop,
		_ => EngineFileOp::Update,
	};
	let diff = generate_diff_string(&read.text, &apply.text, None, &BlockContextSource {
		path:      Some(&section.path),
		lang:      None,
		streaming: false,
	});
	let persisted = (!matches!(engine_op, EngineFileOp::Delete | EngineFileOp::Noop))
		.then(|| read.persist(&apply.text))
		.transpose()?;
	let mut item = StagedFile::new(section.path.clone(), read.resolved.location.clone(), engine_op);
	item.move_to = move_to;
	item.before_raw = Some(read.raw.clone());
	item.before.clone_from(&read.text);
	item.after = apply.text;
	item.persisted = persisted;
	item.diff = diff.diff;
	item.first_changed_line = apply.first_changed_line.or(diff.first_changed_line);
	item.header = HeaderKind::HashlineTag;
	item.before_preview = apply
		.block_resolutions
		.iter()
		.map(format_block_resolution)
		.collect();
	item.warnings = warnings;
	item.record_snapshot = true;
	item.clipboard_after = Some(clipboard.fork());
	Ok(item)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn shifted_images_maps_through_insertions() {
		let image = shifted_images("a\nb\nc\nd", "a\nX\nY\nb\nc\nd");
		assert_eq!(image.as_slice(), &[Some(1), None, None, Some(2), Some(3), Some(4)]);
	}

	#[test]
	fn shifted_images_maps_through_replacements() {
		let image = shifted_images("a\nb\nc", "a\nB1\nB2\nc");
		assert_eq!(image.as_slice(), &[Some(1), None, None, Some(3)]);
	}

	fn body(lines: &[&str]) -> Vec<String> {
		lines.iter().map(|line| (*line).to_owned()).collect()
	}

	#[test]
	fn body_targets_single_anchor_needs_substantial_unique_token_bounded_content() {
		let file = ["let v0060 = 60;", "}", "foo(bar);", "dup_line();", "dup_line();"];
		// Edited line carrying the current content plus an appended comment.
		assert!(body_targets(&body(&["let v0060 = 60; // replay edit"]), &file, 1, 1, 1));
		// Stale anchor: the body carries another line's content.
		assert!(!body_targets(&body(&["let v0058 = 58; // edit"]), &file, 1, 1, 1));
		// Prefix of a longer number / identifier is not the same line.
		assert!(!body_targets(&body(&["let v0060 = 600;"]), &["let v0060 = 60"], 1, 1, 1));
		assert!(!body_targets(&body(&["process(items);"]), &["process(item"], 1, 1, 1));
		assert!(body_targets(&body(&["process(item); // edit"]), &["process(item"], 1, 1, 1));
		// Short closers repeat everywhere and prove nothing.
		assert!(!body_targets(&body(&["}", "x();"]), &file, 2, 2, 2));
		// Repeated content cannot name which copy is meant.
		assert!(!body_targets(&body(&["dup_line(); // edit"]), &file, 4, 4, 4));
	}

	#[test]
	fn body_targets_range_needs_both_ends_in_order() {
		let file = ["let v0001 = 1;", "let v0002 = 2;", "let v0003 = 3;", "let v0004 = 4;"];
		let faithful = body(&["let v0001 = 1;", "let v0002 = 20;", "let v0004 = 4; // edit"]);
		assert!(body_targets(&faithful, &file, 1, 4, 4));
		// Lines shifted up: a stale range ends one line past what the body
		// carries.
		let stale = body(&["let v0001 = 1;", "let v0002 = 2;", "let v0003 = 30;"]);
		assert!(!body_targets(&stale, &file, 1, 4, 4));
		// Tail carried only before the head is not this range.
		let reversed = body(&["let v0004 = 4;", "let v0001 = 1;"]);
		assert!(!body_targets(&reversed, &file, 1, 4, 4));
		// Lines shifted down with an echoed row above: the stale range's head
		// is the echo and the intended last line sits just below the range.
		let echoed = body(&["let v0001 = 1;", "let v0002 = 2; // e", "let v0003 = 3; // e"]);
		assert!(!body_targets(&echoed, &file, 1, 2, 2));
		assert!(!body_targets(&body(&["let v0001 = 1;", "let v0002 = 2; // e"]), &file, 1, 1, 1));
	}
}

#[cfg(test)]
mod lifecycle {
	use std::{fmt::Write as _, path::PathBuf};

	use async_trait::async_trait;
	use tempfile::TempDir;

	use crate::{
		EditMode, EditResult, EditWriter, Location, WriteRequest, WriteResponse,
		path_policy::{PathPolicy, canonical_key},
		session::{ApplyRequest, Session, SessionConfig},
		store::EditStore,
	};

	/// The host's default: grep's 512-byte cap, under read's 768 columns.
	const MAX_COLUMNS: usize = 512;

	struct DiskWriter;

	#[async_trait]
	impl EditWriter for DiskWriter {
		async fn write(&self, request: WriteRequest) -> EditResult<WriteResponse> {
			match request.content {
				Some(content) => {
					if let Some(parent) = request.absolute.parent() {
						std::fs::create_dir_all(parent).unwrap();
					}
					std::fs::write(&request.absolute, &content).unwrap();
					Ok(WriteResponse { written: content, diagnostics_json: None })
				},
				None => Ok(WriteResponse::default()),
			}
		}
	}

	struct Lifecycle {
		dir:    TempDir,
		policy: PathPolicy,
		store:  EditStore,
	}

	impl Lifecycle {
		fn new(file: &str, lines: usize) -> Self {
			let dir = TempDir::new().unwrap();
			let mut text = String::new();
			for i in 1..=lines {
				use std::fmt::Write as _;
				writeln!(text, "let v{i:04} = {i};").unwrap();
			}
			std::fs::write(dir.path().join(file), &text).unwrap();
			let policy = PathPolicy {
				cwd:                  dir.path().to_owned(),
				home_dir:             dir.path().to_owned(),
				url_schemes:          Vec::new(),
				url_alias_schemes:    Vec::new(),
				plan_writable_roots:  Vec::new(),
				plan_active:          false,
				block_auto_generated: false,
			};
			Self { dir, policy, store: EditStore::new() }
		}

		fn canonical(&self, file: &str) -> PathBuf {
			canonical_key(&self.dir.path().join(file))
		}

		fn text(&self, file: &str) -> String {
			std::fs::read_to_string(self.dir.path().join(file)).unwrap()
		}

		fn write_text(&self, file: &str, text: &str) {
			std::fs::write(self.dir.path().join(file), text).unwrap();
		}

		fn read(&self, file: &str, seen: &[u32]) -> String {
			self
				.store
				.record(&Location::Disk(self.canonical(file)), &self.text(file), Some(seen))
		}

		fn head_tag(&self, file: &str) -> String {
			self
				.store
				.head(&Location::Disk(self.canonical(file)))
				.unwrap()
				.hash
		}

		/// A resumed process: the on-disk tag still matches, read provenance is
		/// gone.
		fn forget_reads(&mut self) {
			self.store = EditStore::new();
		}

		async fn edit(&self, patch: &str) -> Result<(), String> {
			let mut session = Session::new(
				SessionConfig {
					mode:               EditMode::Hashline,
					policy:             self.policy.clone(),
					allow_fuzzy:        false,
					fuzzy_threshold:    0.0,
					enforce_seen_lines: true,
					max_columns:        MAX_COLUMNS,
					raw_input:          true,
				},
				self.store.clone(),
			);
			session.push(patch);
			session.finish();
			session
				.apply(ApplyRequest::default(), &DiskWriter)
				.await
				.map(|_| ())
				.map_err(|err| err.to_string())
		}
	}

	fn all_seen(lines: usize) -> Vec<u32> {
		(1..=lines as u32).collect()
	}

	/// Full read, two inserted lines above, then a replace at the shifted
	/// number carrying the line's content: the vardorvis shape. Applies.
	#[tokio::test]
	async fn faithful_shifted_replace_applies() {
		let ctx = Lifecycle::new("case-a.ts", 30);
		let tag0 = ctx.read("case-a.ts", &all_seen(30));
		ctx.edit(&format!("[case-a.ts#{tag0}]\nPUT >5:\n+// ins a\n+// ins b\n"))
			.await
			.unwrap();
		let tag1 = ctx.head_tag("case-a.ts");
		ctx.edit(&format!("[case-a.ts#{tag1}]\nPUT 20.=20:\n+let v0018 = 18; // edited\n"))
			.await
			.unwrap();
		let text = ctx.text("case-a.ts");
		assert_eq!(text.lines().count(), 32);
		assert!(text.lines().nth(19).unwrap().contains("// edited"));
	}

	#[tokio::test]
	async fn shifted_range_with_a_seen_tail_checks_the_neighbor_below_the_whole_range() {
		for (tail, faithful) in [("let v0019 = 19;", true), ("let v0020 = 20;", false)] {
			let file = "sparse.ts";
			let ctx = Lifecycle::new(file, 30);
			ctx.read(file, &[18]);
			let shifted = format!("// inserted\n{}", ctx.text(file));
			ctx.write_text(file, &shifted);
			// Current line 19 was seen only at its old number; line 20 is seen
			// now.
			let tag = ctx.read(file, &[20]);
			let result = ctx
				.edit(&format!("[{file}#{tag}]\nPUT 19.=20:\n+let v0018 = 18; // edited\n+{tail}\n"))
				.await;
			if faithful {
				result.unwrap();
				assert_eq!(
					ctx.text(file),
					shifted.replace("let v0018 = 18;", "let v0018 = 18; // edited")
				);
			} else {
				let err = result.unwrap_err();
				assert!(err.contains("never displayed"), "{err}");
				assert_eq!(ctx.text(file), shifted);
			}
		}
	}

	/// Same setup, but the follow-up reuses the stale pre-shift number.
	/// The body belongs to another line, so the guard still rejects and
	/// the file is untouched.
	#[tokio::test]
	async fn stale_shifted_replace_stays_rejected() {
		let ctx = Lifecycle::new("case-b.ts", 30);
		let tag0 = ctx.read("case-b.ts", &all_seen(30));
		ctx.edit(&format!("[case-b.ts#{tag0}]\nPUT >5:\n+// ins a\n+// ins b\n"))
			.await
			.unwrap();
		let before = ctx.text("case-b.ts");
		let tag1 = ctx.head_tag("case-b.ts");
		let err = ctx
			.edit(&format!("[case-b.ts#{tag1}]\nPUT 18.=18:\n+let v0018 = 18; // edited\n"))
			.await
			.unwrap_err();
		assert!(err.contains("never displayed"), "unexpected error: {err}");
		assert_eq!(ctx.text("case-b.ts"), before);
	}

	/// Another writer inserts lines above the anchor and changes the anchored
	/// line. The stale rejection names the line as changed and shows, unmarked,
	/// the row it became; under the live tag a resend at the old number (now an
	/// unrelated line) is refused, and one at the shown row applies.
	#[tokio::test]
	async fn stale_conflict_shows_the_moved_line_not_the_old_number() {
		let ctx = Lifecycle::new("case-m.ts", 30);
		let tag0 = ctx.read("case-m.ts", &all_seen(30));
		let shifted = ctx
			.text("case-m.ts")
			.replacen("let v0001 = 1;\n", "let v0001 = 1;\n// a\n// b\n// c\n// d\n// e\n", 1)
			.replace("let v0020 = 20;", "let v0020 = 2020;");
		ctx.write_text("case-m.ts", &shifted);
		let err = ctx
			.edit(&format!("[case-m.ts#{tag0}]\nPUT 20.=20:\n+let v0020 = 21;\n"))
			.await
			.unwrap_err();
		assert!(err.contains("file changed between read and edit"), "unexpected error: {err}");
		assert!(err.contains("\n 25:let v0020 = 2020;"), "nearest row not shown unmarked: {err}");
		assert!(err.contains("Changed since #"), "change not named: {err}");
		assert!(err.contains(": line 20 (nearest current row 25)."), "changed line not named: {err}");
		assert!(!err.contains("20:let v0015 = 15;"), "old-number row shown: {err}");

		let live = crate::store::file_hash(&shifted);
		let err = ctx
			.edit(&format!("[case-m.ts#{live}]\nPUT 20.=20:\n+let v0020 = 21;\n"))
			.await
			.unwrap_err();
		assert!(err.contains("never displayed"), "unexpected error: {err}");
		assert_eq!(ctx.text("case-m.ts"), shifted);

		ctx.edit(&format!("[case-m.ts#{live}]\nPUT 25.=25:\n+let v0020 = 21;\n"))
			.await
			.unwrap();
		assert_eq!(ctx.text("case-m.ts"), shifted.replace("let v0020 = 2020;", "let v0020 = 21;"));
	}

	/// Another writer rewrites the anchored line in place. The stale rejection
	/// prints that row's current text, so a resend under the live tag at the
	/// same number applies without another round trip.
	#[tokio::test]
	async fn stale_conflict_on_a_line_rewritten_in_place_accepts_the_same_number() {
		let ctx = Lifecycle::new("case-r.ts", 30);
		let tag0 = ctx.read("case-r.ts", &all_seen(30));
		let rewritten = ctx
			.text("case-r.ts")
			.replace("let v0020 = 20;", "let v0020 = 2020;");
		ctx.write_text("case-r.ts", &rewritten);
		let err = ctx
			.edit(&format!("[case-r.ts#{tag0}]\nPUT 20.=20:\n+let v0020 = 21;\n"))
			.await
			.unwrap_err();
		assert!(err.contains(": line 20 (nearest current row 20)."), "change not named: {err}");
		assert!(err.contains("\n 20:let v0020 = 2020;"), "rewritten row not shown: {err}");

		let live = crate::store::file_hash(&rewritten);
		ctx.edit(&format!("[case-r.ts#{live}]\nPUT 20.=20:\n+let v0020 = 21;\n"))
			.await
			.unwrap();
		assert_eq!(ctx.text("case-r.ts"), rewritten.replace("let v0020 = 2020;", "let v0020 = 21;"));
	}

	/// Another writer deletes the anchored line, so the line below slides into
	/// its number. The stale rejection names the line as removed; under the
	/// live tag a resend at that number (now the unrelated line below) is
	/// refused and the file is left alone.
	#[tokio::test]
	async fn stale_conflict_on_a_removed_line_refuses_the_number_its_neighbour_took() {
		let ctx = Lifecycle::new("case-d.ts", 30);
		let tag0 = ctx.read("case-d.ts", &all_seen(30));
		let removed = ctx.text("case-d.ts").replace("let v0020 = 20;\n", "");
		ctx.write_text("case-d.ts", &removed);
		let err = ctx
			.edit(&format!("[case-d.ts#{tag0}]\nPUT 20.=20:\n+let v0020 = 21;\n"))
			.await
			.unwrap_err();
		assert!(err.contains("Removed since #"), "removal not named: {err}");
		assert!(err.contains(": line 20 (nearest current row 20)."), "removal not located: {err}");
		assert!(err.contains("\n 20:let v0021 = 21;"), "bracketing row not shown unmarked: {err}");

		let live = crate::store::file_hash(&removed);
		let err = ctx
			.edit(&format!("[case-d.ts#{live}]\nPUT 20.=20:\n+let v0020 = 21;\n"))
			.await
			.unwrap_err();
		assert!(err.contains("never displayed"), "unexpected error: {err}");
		assert_eq!(ctx.text("case-d.ts"), removed);
	}

	/// Another writer deletes the file's last line. The final newline opens no
	/// row in its place, so the stale rejection reports it removed next to the
	/// new last line (not changed, at a row past the end), and a resend at the
	/// old number under the live tag is refused.
	#[tokio::test]
	async fn stale_conflict_on_a_removed_last_line_refuses_its_old_number() {
		let ctx = Lifecycle::new("case-e.ts", 30);
		let tag0 = ctx.read("case-e.ts", &all_seen(30));
		let removed = ctx.text("case-e.ts").replace("let v0030 = 30;\n", "");
		ctx.write_text("case-e.ts", &removed);
		let err = ctx
			.edit(&format!("[case-e.ts#{tag0}]\nPUT 30.=30:\n+let v0030 = 31;\n"))
			.await
			.unwrap_err();
		assert!(err.contains("Removed since #"), "removal not named: {err}");
		assert!(err.contains(": line 30 (nearest current row 29)."), "removal not located: {err}");

		let live = crate::store::file_hash(&removed);
		let result = ctx
			.edit(&format!("[case-e.ts#{live}]\nPUT 30.=30:\n+let v0030 = 31;\n"))
			.await;
		assert!(result.is_err(), "stale edit applied at the old number");
		assert_eq!(ctx.text("case-e.ts"), removed);
	}

	/// The anchored lines survive untouched but shift by `shift`, and their
	/// neighbours change, so recovery refuses. The rejection marks the lines at
	/// their new numbers; for a shift of one or two the old numbers fall inside
	/// the printed window, yet a resend at them under the live tag is refused
	/// (it would overwrite the line above) while one at the new numbers
	/// applies. With two anchors and a shift of one, the second anchor's old
	/// number is the first anchor's new one and stays editable.
	async fn untouched_shifted_anchors_reject_old_numbers(shift: u32, first: u32, last: u32) {
		let file = format!("case-s{shift}-{first}-{last}.ts");
		let ctx = Lifecycle::new(&file, 30);
		let tag0 = ctx.read(&file, &all_seen(30));
		let mut inserted = String::new();
		for i in 0..shift {
			writeln!(inserted, "// ins {i}").unwrap();
		}
		let before = first - 1;
		let after = last + 1;
		let shifted = ctx
			.text(&file)
			.replacen("let v0001 = 1;\n", &format!("let v0001 = 1;\n{inserted}"), 1)
			.replace(&format!("let v{before:04} = {before};"), &format!("let v{before:04} = 0;"))
			.replace(&format!("let v{after:04} = {after};"), &format!("let v{after:04} = 0;"));
		ctx.write_text(&file, &shifted);
		let mut body = String::new();
		for n in first..=last {
			writeln!(body, "+let v{n:04} = -{n};").unwrap();
		}
		let err = ctx
			.edit(&format!("[{file}#{tag0}]\nPUT {first}.={last}:\n{body}"))
			.await
			.unwrap_err();
		assert!(err.contains("file changed between read and edit"), "unexpected error: {err}");
		let (new_first, new_last) = (first + shift, last + shift);
		let moves = if first == last {
			format!("{first}→{new_first}")
		} else {
			format!("{first}-{last}→{new_first}-{new_last}")
		};
		assert!(err.contains(&moves), "move not named: {err}");
		assert!(
			err.contains(&format!("*{new_first}:let v{first:04} = {first};")),
			"moved line not marked: {err}"
		);

		let live = crate::store::file_hash(&shifted);
		let err = ctx
			.edit(&format!("[{file}#{live}]\nPUT {first}.={last}:\n{body}"))
			.await
			.unwrap_err();
		assert!(err.contains("never displayed"), "unexpected error: {err}");
		assert_eq!(ctx.text(&file), shifted);

		ctx.edit(&format!("[{file}#{live}]\nPUT {new_first}.={new_last}:\n{body}"))
			.await
			.unwrap();
		let mut expected = shifted.clone();
		for n in first..=last {
			expected =
				expected.replace(&format!("let v{n:04} = {n};"), &format!("let v{n:04} = -{n};"));
		}
		assert_eq!(ctx.text(&file), expected);
	}

	#[tokio::test]
	async fn stale_conflict_withholds_an_old_number_one_row_off() {
		untouched_shifted_anchors_reject_old_numbers(1, 20, 20).await;
	}

	#[tokio::test]
	async fn stale_conflict_withholds_an_old_number_two_rows_off() {
		untouched_shifted_anchors_reject_old_numbers(2, 20, 20).await;
	}

	#[tokio::test]
	async fn stale_conflict_withholds_old_numbers_overlapping_moved_anchors() {
		untouched_shifted_anchors_reject_old_numbers(1, 20, 21).await;
	}

	/// Pure insertions carry no replaced content to evidence the boundary
	/// against, so an insert after a shifted line stays rejected.
	#[tokio::test]
	async fn insert_after_shifted_line_stays_rejected() {
		let ctx = Lifecycle::new("case-c.ts", 30);
		let tag0 = ctx.read("case-c.ts", &all_seen(30));
		ctx.edit(&format!("[case-c.ts#{tag0}]\nPUT >5:\n+// ins a\n+// ins b\n"))
			.await
			.unwrap();
		let tag1 = ctx.head_tag("case-c.ts");
		let err = ctx
			.edit(&format!("[case-c.ts#{tag1}]\nPUT >18:\n+// later insert\n"))
			.await
			.unwrap_err();
		assert!(err.contains("never displayed"), "unexpected error: {err}");
	}

	/// Cuts capture no payload body, so a cut on a shifted line stays
	/// rejected.
	#[tokio::test]
	async fn cut_on_shifted_line_stays_rejected() {
		let ctx = Lifecycle::new("case-d.ts", 30);
		let tag0 = ctx.read("case-d.ts", &all_seen(30));
		ctx.edit(&format!("[case-d.ts#{tag0}]\nPUT >5:\n+// ins a\n+// ins b\n"))
			.await
			.unwrap();
		let tag1 = ctx.head_tag("case-d.ts");
		let err = ctx
			.edit(&format!("[case-d.ts#{tag1}]\nCUT 20.=20\n"))
			.await
			.unwrap_err();
		assert!(err.contains("never displayed"), "unexpected error: {err}");
	}

	/// Full read, two lines inserted after 5, then the top two lines cut: rows
	/// from the old line 6 on are back at the numbers the read showed, but a
	/// model that tracked only the insert numbers them two higher. Inserts and
	/// cuts carry no payload to tell the two readings apart, so each op on a
	/// restored row stays rejected and leaves the file unchanged. Each op gets
	/// a fresh history because a rejection reveals the line.
	#[tokio::test]
	async fn ops_on_restored_row_stay_rejected() {
		for op in ["CUT 22", "PUT <22:\n+// before", "PUT >22:\n+// after"] {
			let ctx = Lifecycle::new("case-r1.ts", 30);
			let tag0 = ctx.read("case-r1.ts", &all_seen(30));
			ctx.edit(&format!("[case-r1.ts#{tag0}]\nPUT >5:\n+// ins a\n+// ins b\n"))
				.await
				.unwrap();
			let tag1 = ctx.head_tag("case-r1.ts");
			ctx.edit(&format!("[case-r1.ts#{tag1}]\nCUT 1.=2\n"))
				.await
				.unwrap();
			let tag = ctx.head_tag("case-r1.ts");
			let before = ctx.text("case-r1.ts");
			let err = ctx
				.edit(&format!("[case-r1.ts#{tag}]\n{op}\n"))
				.await
				.expect_err(op);
			assert!(err.contains("never displayed"), "{op}: unexpected error: {err}");
			assert_eq!(ctx.text("case-r1.ts"), before, "{op} changed the file");
		}
	}

	/// Body evidence alone is not enough: with no shifting edit in the
	/// file's history, an unseen anchor stays rejected even when the
	/// payload guesses its content exactly.
	#[tokio::test]
	async fn unseen_anchor_without_shift_history_stays_rejected() {
		let ctx = Lifecycle::new("case-e.ts", 30);
		let seen: Vec<u32> = (1..=10).collect();
		let tag0 = ctx.read("case-e.ts", &seen);
		let err = ctx
			.edit(&format!("[case-e.ts#{tag0}]\nPUT 25.=25:\n+let v0025 = 25; // edited\n"))
			.await
			.unwrap_err();
		assert!(err.contains("never displayed"), "unexpected error: {err}");
	}

	/// One section, two ops: the faithful op is rescued while the stale
	/// op is still rejected — and the rejection names only the stale
	/// lines.
	#[tokio::test]
	async fn mixed_section_rejects_only_the_stale_op() {
		let ctx = Lifecycle::new("case-f.ts", 30);
		let tag0 = ctx.read("case-f.ts", &all_seen(30));
		ctx.edit(&format!("[case-f.ts#{tag0}]\nPUT >5:\n+// ins a\n+// ins b\n"))
			.await
			.unwrap();
		let tag1 = ctx.head_tag("case-f.ts");
		let err = ctx
			.edit(&format!(
				"[case-f.ts#{tag1}]\nPUT 20.=20:\n+let v0018 = 18; // edited\nPUT 18.=18:\n+let v0018 \
				 = 18; // edited\n"
			))
			.await
			.unwrap_err();
		assert!(err.contains("never displayed"), "unexpected error: {err}");
		assert!(
			!err.lines().any(|line| line.starts_with("  20:")),
			"faithful line leaked into reveal: {err}"
		);
		assert!(err.contains("  18:let v0016 = 16;"), "stale line missing from reveal: {err}");
	}
	/// A file whose old lines 16 and 18 carry identical content, for the
	/// repeated-content ambiguity probes below.
	fn duplicate_fixture(ctx: &Lifecycle, file: &str) {
		use std::fmt::Write as _;
		let mut text = String::new();
		for i in 1..=30 {
			if i == 16 || i == 18 {
				text.push_str("    return unchanged;\n");
			} else {
				writeln!(text, "let v{i:04} = {i};").unwrap();
			}
		}
		ctx.write_text(file, &text);
	}

	/// Blocking review thread: with duplicated content, a stale anchor images
	/// a *different* line whose identical text also occurs in the payload.
	/// Accepting would silently edit the wrong line, so ambiguity rejects.
	#[tokio::test]
	async fn stale_duplicate_content_stays_rejected() {
		let ctx = Lifecycle::new("case-g.ts", 30);
		duplicate_fixture(&ctx, "case-g.ts");
		let tag0 = ctx.read("case-g.ts", &all_seen(30));
		ctx.edit(&format!("[case-g.ts#{tag0}]\nPUT >5:\n+// ins a\n+// ins b\n"))
			.await
			.unwrap();
		let before = ctx.text("case-g.ts");
		let tag1 = ctx.head_tag("case-g.ts");
		// Stale number for old line 18 (now line 20): line 18 now holds old
		// line 16's identical text, which the payload also carries.
		let err = ctx
			.edit(&format!("[case-g.ts#{tag1}]\nPUT 18.=18:\n+    return unchanged; // edited\n"))
			.await
			.unwrap_err();
		assert!(err.contains("never displayed"), "unexpected error: {err}");
		assert_eq!(ctx.text("case-g.ts"), before);
	}

	/// Conservative companion: even the correctly shifted anchor on repeated
	/// content rejects, because the evidence cannot name which copy is meant.
	#[tokio::test]
	async fn faithful_duplicate_content_stays_rejected() {
		let ctx = Lifecycle::new("case-h.ts", 30);
		duplicate_fixture(&ctx, "case-h.ts");
		let tag0 = ctx.read("case-h.ts", &all_seen(30));
		ctx.edit(&format!("[case-h.ts#{tag0}]\nPUT >5:\n+// ins a\n+// ins b\n"))
			.await
			.unwrap();
		let tag1 = ctx.head_tag("case-h.ts");
		let err = ctx
			.edit(&format!("[case-h.ts#{tag1}]\nPUT 20.=20:\n+    return unchanged; // edited\n"))
			.await
			.unwrap_err();
		assert!(err.contains("never displayed"), "unexpected error: {err}");
	}

	/// Lines shift *up* (a cut above), then a range reuses the stale
	/// pre-shift numbers while restating most of the intended lines. The
	/// first anchor's current content (old line 20) is in the payload, but
	/// the last anchor's (old line 23) is not, so the guard rejects instead
	/// of duplicating old 18-19 and dropping old 22-23.
	#[tokio::test]
	async fn stale_range_after_upward_shift_stays_rejected() {
		let ctx = Lifecycle::new("case-i.ts", 30);
		let tag0 = ctx.read("case-i.ts", &all_seen(30));
		ctx.edit(&format!("[case-i.ts#{tag0}]\nCUT 3.=4\n"))
			.await
			.unwrap();
		let before = ctx.text("case-i.ts");
		let tag1 = ctx.head_tag("case-i.ts");
		let err = ctx
			.edit(&format!(
				"[case-i.ts#{tag1}]\nPUT 18.=21:\n+let v0018 = 180;\n+let v0019 = 19;\n+let v0020 = \
				 20;\n+let v0021 = 210;\n"
			))
			.await
			.unwrap_err();
		assert!(err.contains("never displayed"), "unexpected error: {err}");
		assert_eq!(ctx.text("case-i.ts"), before);
	}

	/// The same edit at the correctly shifted numbers carries both ends'
	/// current content and applies.
	#[tokio::test]
	async fn faithful_range_after_upward_shift_applies() {
		let ctx = Lifecycle::new("case-j.ts", 30);
		let tag0 = ctx.read("case-j.ts", &all_seen(30));
		ctx.edit(&format!("[case-j.ts#{tag0}]\nCUT 3.=4\n"))
			.await
			.unwrap();
		let tag1 = ctx.head_tag("case-j.ts");
		ctx.edit(&format!(
			"[case-j.ts#{tag1}]\nPUT 16.=19:\n+let v0018 = 18; // a\n+let v0019 = 19;\n+let v0020 = \
			 20;\n+let v0021 = 21; // b\n"
		))
		.await
		.unwrap();
		let text = ctx.text("case-j.ts");
		let window: Vec<&str> = text.lines().skip(14).take(6).collect();
		assert_eq!(window, [
			"let v0017 = 17;",
			"let v0018 = 18; // a",
			"let v0019 = 19;",
			"let v0020 = 20;",
			"let v0021 = 21; // b",
			"let v0022 = 22;",
		]);
	}

	/// A wide line the read cut is not promoted by the guard's own column-capped
	/// reveal: every retry names the `:raw` selector until the full line is
	/// seen.
	#[tokio::test]
	async fn wide_unseen_line_requires_full_read() {
		let ctx = Lifecycle::new("wide.txt", 1);
		let wide = format!("note: {} END-OF-LINE-TAIL", "abcdefghij".repeat(80));
		let original = format!("{wide}\nshort\n");
		ctx.write_text("wide.txt", &original);
		let tag = ctx.read("wide.txt", &[2]);
		let patch = format!("[wide.txt#{tag}]\nPUT 1.=1:\n+NOTE: {}\n", &wide[6..768]);
		for _ in 0..2 {
			let err = ctx.edit(&patch).await.unwrap_err();
			assert!(err.contains("wide.txt:1:raw"), "unexpected error: {err}");
			assert_eq!(ctx.text("wide.txt"), original);
		}
		ctx.store
			.record_seen_lines(&Location::Disk(ctx.canonical("wide.txt")), &tag, &[1]);
		let full = original.replace("note:", "NOTE:");
		ctx.edit(&format!("[wide.txt#{tag}]\nPUT 1.=1:\n+{wide}\n").replace("note:", "NOTE:"))
			.await
			.unwrap();
		assert_eq!(ctx.text("wide.txt"), full);
	}

	/// After a restart, a replace of a line wider than the display cap may come
	/// from a cut view: it rejects until a full read records the line.
	#[tokio::test]
	async fn resumed_wide_anchor_requires_full_read() {
		let mut ctx = Lifecycle::new("resumed.txt", 1);
		let wide = format!("note: {} END-OF-LINE-TAIL", "abcdefghij".repeat(80));
		let original = format!("first\n{wide}\n");
		ctx.write_text("resumed.txt", &original);
		let tag = ctx.read("resumed.txt", &[1]);
		ctx.forget_reads();
		let err = ctx
			.edit(&format!("[resumed.txt#{tag}]\nPUT 2.=2:\n+NOTE: {}\n", &wide[6..MAX_COLUMNS]))
			.await
			.unwrap_err();
		assert!(err.contains("resumed.txt:2:raw"), "unexpected error: {err}");
		assert_eq!(ctx.text("resumed.txt"), original);

		ctx.read("resumed.txt", &[2]);
		ctx.edit(&format!(
			"[resumed.txt#{tag}]\nPUT 2.=2:\n+{}\n",
			wide.replacen("note:", "NOTE:", 1)
		))
		.await
		.unwrap();
		assert_eq!(ctx.text("resumed.txt"), original.replacen("note:", "NOTE:", 1));
	}

	/// A resumed block op guards every line it replaces, not just its anchor:
	/// a wide interior line may have been shown cut.
	#[tokio::test]
	async fn resumed_block_over_wide_line_requires_full_read() {
		let mut ctx = Lifecycle::new("block.ts", 1);
		let wide = format!("note: {} END-OF-LINE-TAIL", "abcdefghij".repeat(80));
		let original = format!("function f() {{\n\tconst x = \"{wide}\";\n\treturn x;\n}}\n");
		ctx.write_text("block.ts", &original);
		let tag = ctx.read("block.ts", &[1]);
		ctx.forget_reads();
		let err = ctx
			.edit(&format!("[block.ts#{tag}]\nCUT 1*\n"))
			.await
			.unwrap_err();
		assert!(err.contains("block.ts:2:raw"), "unexpected error: {err}");
		assert_eq!(ctx.text("block.ts"), original);
	}

	/// Lines within the display cap were shown whole wherever they were shown,
	/// so a resumed edit anchored on them applies even beside a wide line.
	#[tokio::test]
	async fn resumed_short_anchor_applies() {
		let mut ctx = Lifecycle::new("short.txt", 1);
		let wide = "x".repeat(MAX_COLUMNS + 1);
		ctx.write_text("short.txt", &format!("first\n{wide}\nlast\n"));
		let tag = ctx.read("short.txt", &[1, 3]);
		ctx.forget_reads();
		ctx.edit(&format!("[short.txt#{tag}]\nPUT 3.=3:\n+LAST\nPUT <1:\n+head\n"))
			.await
			.unwrap();
		assert_eq!(ctx.text("short.txt"), format!("head\nfirst\n{wide}\nLAST\n"));
	}

	/// A stale tag still names what its read displayed. After another edit
	/// changes the file, an anchor on a line that read never showed gets the
	/// reveal and the file is untouched; the identical retry then recovers.
	/// An anchor the read showed recovers at once.
	#[tokio::test]
	async fn stale_tag_anchor_outside_its_read_gets_the_reveal() {
		let ctx = Lifecycle::new("stale.ts", 30);
		let tag0 = ctx.read("stale.ts", &(18..=22).collect::<Vec<_>>());
		ctx.edit(&format!("[stale.ts#{tag0}]\nPUT 20.=20:\n+let v0020 = 200;\n"))
			.await
			.unwrap();
		let before = ctx.text("stale.ts");
		let unseen = format!("[stale.ts#{tag0}]\nPUT 3.=3:\n+let v0003 = 300;\n");
		let err = ctx.edit(&unseen).await.unwrap_err();
		assert!(err.contains("never displayed"), "unexpected error: {err}");
		assert!(err.contains("3:let v0003 = 3;"), "unexpected reveal: {err}");
		assert_eq!(ctx.text("stale.ts"), before);
		ctx.edit(&unseen).await.unwrap();
		assert_eq!(ctx.text("stale.ts").lines().nth(2), Some("let v0003 = 300;"));
		ctx.edit(&format!("[stale.ts#{tag0}]\nPUT 21.=21:\n+let v0021 = 210;\n"))
			.await
			.unwrap();
		let text = ctx.text("stale.ts");
		assert_eq!(text.lines().nth(19), Some("let v0020 = 200;"));
		assert_eq!(text.lines().nth(20), Some("let v0021 = 210;"));
	}

	/// A multi-file patch whose files each anchor an unseen line gets one
	/// rejection that reveals both, and nothing is written; the identical
	/// resend then applies. An anchor on `two.ts:26`, which neither the reads
	/// nor that reply displayed, is still rejected.
	#[tokio::test]
	async fn multi_file_reveal_lets_the_identical_resend_apply() {
		let ctx = Lifecycle::new("one.ts", 30);
		ctx.write_text("two.ts", &ctx.text("one.ts").replace("let ", "var "));
		let seen: Vec<u32> = (1..=10).collect();
		let one = ctx.read("one.ts", &seen);
		let two = ctx.read("two.ts", &seen);
		let before = (ctx.text("one.ts"), ctx.text("two.ts"));
		let patch = format!(
			"[one.ts#{one}]\nPUT 20.=20:\n+let v0020 = 200;\n[two.ts#{two}]\nPUT 25.=25:\n+var v0025 \
			 = 250;\n"
		);
		let err = ctx.edit(&patch).await.unwrap_err();
		assert!(err.contains("  20:let v0020 = 20;"), "one.ts not revealed: {err}");
		assert!(err.contains("  25:var v0025 = 25;"), "two.ts not revealed: {err}");
		assert_eq!((ctx.text("one.ts"), ctx.text("two.ts")), before);

		let err = ctx
			.edit(&format!("[two.ts#{two}]\nPUT 26.=26:\n+var v0026 = 260;\n"))
			.await
			.unwrap_err();
		assert!(err.contains("never displayed"), "unexpected error: {err}");
		assert_eq!(ctx.text("two.ts"), before.1);

		ctx.edit(&patch).await.unwrap();
		assert_eq!(ctx.text("one.ts").lines().nth(19), Some("let v0020 = 200;"));
		assert_eq!(ctx.text("two.ts").lines().nth(24), Some("var v0025 = 250;"));
	}

	/// After a seen-line rejection, a later file's tag rejection joins the same
	/// reply under its path, and nothing is written.
	#[tokio::test]
	async fn multi_file_reveal_carries_a_later_tag_rejection() {
		let ctx = Lifecycle::new("one.ts", 30);
		ctx.write_text("two.ts", &ctx.text("one.ts").replace("let ", "var "));
		let one = ctx.read("one.ts", &(1..=10).collect::<Vec<_>>());
		let before = (ctx.text("one.ts"), ctx.text("two.ts"));
		let err = ctx
			.edit(&format!(
				"[one.ts#{one}]\nPUT 20.=20:\n+let v0020 = 200;\n[two.ts#BAD0]\nPUT 5.=5:\n+var v0005 \
				 = 50;\n"
			))
			.await
			.unwrap_err();
		assert!(err.contains("  20:let v0020 = 20;"), "one.ts not revealed: {err}");
		assert!(err.contains("[two.ts]: "), "two.ts rejection missing: {err}");
		assert_eq!((ctx.text("one.ts"), ctx.text("two.ts")), before);
	}

	/// A paste whose cut sits in a section the guard rejected fails only because
	/// that cut never ran. The reply reveals the cut lines without an
	/// empty-paste error about the valid paste, and the identical resend moves
	/// the line.
	#[tokio::test]
	async fn multi_file_reveal_omits_a_paste_of_a_rejected_cut() {
		let ctx = Lifecycle::new("one.ts", 30);
		ctx.write_text("two.ts", &ctx.text("one.ts").replace("let ", "var "));
		let seen: Vec<u32> = (1..=10).collect();
		let one = ctx.read("one.ts", &seen);
		let two = ctx.read("two.ts", &seen);
		let patch = format!("[one.ts#{one}]\nCUT 20.=20\n[two.ts#{two}]\nPUT <1\n");
		let err = ctx.edit(&patch).await.unwrap_err();
		assert!(err.contains("  20:let v0020 = 20;"), "one.ts not revealed: {err}");
		assert!(!err.contains(super::super::messages::EMPTY_PASTE), "bogus paste error: {err}");

		ctx.edit(&patch).await.unwrap();
		assert_eq!(ctx.text("one.ts").lines().nth(19), Some("let v0021 = 21;"));
		assert_eq!(ctx.text("two.ts").lines().next(), Some("let v0020 = 20;"));
	}

	/// The column-cut form: the read cut line 1, so it is not seen, and an edit
	/// built from the cut text under a stale tag asks for a `:raw` read instead
	/// of replacing the line and dropping its tail.
	#[tokio::test]
	async fn stale_tag_edit_of_a_cut_line_requires_full_read() {
		let ctx = Lifecycle::new("cut.txt", 1);
		let wide = format!("note: {} END-OF-LINE-TAIL", "abcdefghij".repeat(80));
		ctx.write_text("cut.txt", &format!("{wide}\ntwo\nthree\nfour\nfive\nsix\n"));
		let tag0 = ctx.read("cut.txt", &[0, 2, 3, 4, 5, 6]);
		ctx.edit(&format!("[cut.txt#{tag0}]\nPUT 6.=6:\n+SIX\n"))
			.await
			.unwrap();
		let before = ctx.text("cut.txt");
		let err = ctx
			.edit(&format!("[cut.txt#{tag0}]\nPUT 1.=1:\n+NOTE: {}\n", &wide[6..768]))
			.await
			.unwrap_err();
		assert!(err.contains("cut.txt:1:raw"), "unexpected error: {err}");
		assert_eq!(ctx.text("cut.txt"), before);
	}

	/// The column-cut form after rows were inserted above the cut line: the
	/// stale tag's line 1 is now line 3, so the reply asks for a `:raw` read
	/// of line 3 under the current tag, and the edit re-issued that way
	/// applies to the wide line.
	#[tokio::test]
	async fn shifted_stale_tag_cut_line_reads_its_current_number() {
		let ctx = Lifecycle::new("cut.txt", 1);
		let wide = format!("note: {} END-OF-LINE-TAIL", "abcdefghij".repeat(80));
		ctx.write_text("cut.txt", &format!("{wide}\ntwo\nthree\nfour\nfive\nsix\n"));
		let tag0 = ctx.read("cut.txt", &[0, 2, 3, 4, 5, 6]);
		ctx.edit(&format!("[cut.txt#{tag0}]\nPUT <1:\n+head a\n+head b\n"))
			.await
			.unwrap();
		let before = ctx.text("cut.txt");
		assert_eq!(before.lines().nth(2), Some(wide.as_str()));
		let live_tag = ctx.head_tag("cut.txt");
		let err = ctx
			.edit(&format!("[cut.txt#{tag0}]\nPUT 1.=1:\n+NOTE: {}\n", &wide[6..768]))
			.await
			.unwrap_err();
		assert!(err.contains("cut.txt:3:raw"), "unexpected error: {err}");
		assert!(!err.contains("cut.txt:1:raw"), "unexpected error: {err}");
		assert!(err.contains(&format!("#{live_tag}]")), "unexpected error: {err}");
		assert_eq!(ctx.text("cut.txt"), before);

		assert_eq!(ctx.read("cut.txt", &[3]), live_tag);
		let full = wide.replacen("note:", "NOTE:", 1);
		ctx.edit(&format!("[cut.txt#{live_tag}]\nPUT 3.=3:\n+{full}\n"))
			.await
			.unwrap();
		assert_eq!(ctx.text("cut.txt"), before.replacen("note:", "NOTE:", 1));
	}

	/// More unseen lines than the inline reveal holds, after rows were
	/// inserted above them: the reply names their current numbers and the
	/// current tag, not the stale tag's numbers.
	#[tokio::test]
	async fn shifted_stale_tag_over_reveal_cap_reads_current_numbers() {
		let ctx = Lifecycle::new("long.ts", 60);
		let tag0 = ctx.read("long.ts", &(1..=5).collect::<Vec<_>>());
		ctx.edit(&format!("[long.ts#{tag0}]\nPUT >3:\n+// ins a\n+// ins b\n"))
			.await
			.unwrap();
		let before = ctx.text("long.ts");
		let live_tag = ctx.head_tag("long.ts");
		let err = ctx
			.edit(&format!("[long.ts#{tag0}]\nCUT 10.=55\n"))
			.await
			.unwrap_err();
		assert!(err.contains("`long.ts:12-57`"), "unexpected error: {err}");
		assert!(!err.contains("long.ts:10-55"), "unexpected error: {err}");
		assert!(err.contains(&format!("#{live_tag}]")), "unexpected error: {err}");
		assert_eq!(ctx.text("long.ts"), before);
	}

	/// After an out-of-band write, the live content has no snapshot. The
	/// read-first reply hands back its tag, so it records that content as
	/// shown nowhere: the edit resent under that tag without the read meets
	/// the guard instead of applying blind, and applies after the read.
	#[tokio::test]
	async fn external_change_live_tag_needs_the_requested_read() {
		let ctx = Lifecycle::new("ext.ts", 60);
		let tag0 = ctx.read("ext.ts", &(1..=5).collect::<Vec<_>>());
		let original = ctx.text("ext.ts");
		ctx.write_text("ext.ts", &format!("// ext a\n// ext b\n{original}"));
		let before = ctx.text("ext.ts");
		let err = ctx
			.edit(&format!("[ext.ts#{tag0}]\nCUT 10.=55\n"))
			.await
			.unwrap_err();
		assert!(err.contains("`ext.ts:12-57`"), "unexpected error: {err}");
		// The tag the reply gives the caller, not one the test assumes.
		let live_tag = err
			.rsplit("[ext.ts#")
			.next()
			.and_then(|rest| rest.split(']').next())
			.expect("reply names a tag")
			.to_owned();
		assert_eq!(ctx.text("ext.ts"), before);

		let resend = format!("[ext.ts#{live_tag}]\nCUT 12.=57\n");
		let err = ctx.edit(&resend).await.unwrap_err();
		assert!(err.contains("never displayed"), "unexpected error: {err}");
		assert_eq!(ctx.text("ext.ts"), before);

		assert_eq!(ctx.read("ext.ts", &(12..=57).collect::<Vec<_>>()), live_tag);
		ctx.edit(&resend).await.unwrap();
		assert_eq!(ctx.text("ext.ts").lines().count(), 16);
	}

	/// A cut whose range mixes rows the old read showed with more unseen rows
	/// than the reveal holds. The reply asks for the unseen rows only, so the
	/// live snapshot must carry the shown ones: after that one read, the cut
	/// reissued at the live numbers applies.
	#[tokio::test]
	async fn stale_cut_carries_its_seen_anchors_onto_the_live_tag() {
		let ctx = Lifecycle::new("carry.ts", 60);
		let tag0 = ctx.read("carry.ts", &[54, 55]);
		let original = ctx.text("carry.ts");
		ctx.write_text("carry.ts", &format!("// ext a\n// ext b\n{original}"));
		let before = ctx.text("carry.ts");
		let err = ctx
			.edit(&format!("[carry.ts#{tag0}]\nCUT 10.=55\n"))
			.await
			.unwrap_err();
		assert!(err.contains("`carry.ts:12-55`"), "unexpected error: {err}");
		// The tag the reply gives the caller, not one the test assumes.
		let live_tag = err
			.rsplit("[carry.ts#")
			.next()
			.and_then(|rest| rest.split(']').next())
			.expect("reply names a tag")
			.to_owned();
		assert_eq!(ctx.text("carry.ts"), before);

		// Exactly the read the reply asked for: rows 56 and 57, which the
		// first read displayed at 54 and 55, are not in it.
		assert_eq!(ctx.read("carry.ts", &(12..=55).collect::<Vec<_>>()), live_tag);
		ctx.edit(&format!("[carry.ts#{live_tag}]\nCUT 12.=57\n"))
			.await
			.unwrap();
		assert_eq!(ctx.text("carry.ts").lines().count(), 16);
	}
}
