//! Block-op resolution via tree-sitter.

use std::{
	borrow::Cow,
	collections::{HashMap, VecDeque},
	fmt::Write as _,
	path::Path,
	sync::{LazyLock, Mutex},
};

use lina_agent_runtime_ast::{
	SupportLang,
	block::{BlockRangeOptions, block_range_at},
};
use xxhash_rust::xxh64::xxh64;

use super::{
	apply::is_structural_closer,
	messages::{
		AbsoluteRangeOp, BlockOp, block_single_line_message, format_anchored_context, range_syntax,
	},
	types::{
		Anchor, BlockMode, BlockOpKind, BlockResolution, BlockSpan, Cursor, Edit, ParsedRange,
		PasteTarget,
	},
};
use crate::error::EditError;

const SCAN_LIMIT: u32 = 64;
const CACHE_MAX: usize = 512;
type CacheKey = (u64, usize, u32, String);
type Cache = (HashMap<CacheKey, Option<BlockSpan>>, VecDeque<CacheKey>);
static CACHE: LazyLock<Mutex<Cache>> =
	LazyLock::new(|| Mutex::new((HashMap::new(), VecDeque::new())));

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unresolved {
	Throw,
	Drop,
}

pub fn has_block_edit(edits: &[Edit]) -> bool {
	edits.iter().any(|e| matches!(e, Edit::Block { .. }))
}

const fn block_mode(mode: Option<BlockMode>) -> (BlockOp, BlockOpKind) {
	match mode {
		None => (BlockOp::Replace, BlockOpKind::Replace),
		Some(BlockMode::InsertAfter) => (BlockOp::InsertAfter, BlockOpKind::InsertAfter),
		Some(BlockMode::Cut) => (BlockOp::Cut, BlockOpKind::Cut),
		Some(BlockMode::PasteAfter) => (BlockOp::PasteAfter, BlockOpKind::PasteAfter),
	}
}

fn scan_block(
	anchor: u32,
	lines: &[&str],
	path: &str,
	text: &str,
	forward: bool,
) -> Option<BlockSpan> {
	let max_end = (lines.len() as u32).min(anchor.saturating_add(SCAN_LIMIT));
	let first = anchor.saturating_sub(SCAN_LIMIT).max(1);
	let mut line = if forward {
		anchor.saturating_add(1)
	} else {
		anchor.saturating_sub(1)
	};
	while if forward {
		line <= max_end
	} else {
		line >= first && line < anchor
	} {
		if lines
			.get((line - 1) as usize)
			.is_some_and(|v| !v.trim().is_empty())
			&& let Some(span) = native_block_resolver(path, text, line)
			&& span.start == line
			&& span.end > line
			&& (forward || span.end >= anchor)
		{
			return Some(span);
		}
		if forward {
			line = line.saturating_add(1);
		} else if line == 1 {
			break;
		} else {
			line -= 1;
		}
	}
	None
}

fn unresolved_message(
	line: u32,
	op: AbsoluteRangeOp,
	lines: &[&str],
	next: Option<BlockSpan>,
	enc: Option<BlockSpan>,
	reg: Option<&str>,
	path: &str,
) -> String {
	let blank = lines
		.get((line.saturating_sub(1)) as usize)
		.is_some_and(|t| t.trim().is_empty());
	let mut msg = if let (true, Some(n)) = (blank, next) {
		format!(
			"Line {line} is blank; no syntactic block can begin there. The next multi-line block \
			 begins at line {} and ends at line {}. Retry `{}`.",
			n.start,
			n.end,
			range_syntax(op, &format!("{}*", n.start), reg)
		)
	} else {
		let reason = match SupportLang::from_path(Path::new(path)) {
			None => "(block locators need a tree-sitter grammar, and this file type has none)",
			Some(SupportLang::Vue | SupportLang::Svelte | SupportLang::Astro) => {
				"(blank/closer line, parse error, or a line inside an embedded `<script>`/`<style>` \
				 section, which block locators do not reach)"
			},
			Some(_) => "(blank/closer line, or parse error)",
		};
		format!(
			"`{}` could not resolve a syntactic block beginning on line {line} {reason}. Use `{}` \
			 with explicit lines.",
			range_syntax(op, &format!("{line}*"), reg),
			range_syntax(op, &format!("{line}.=M"), reg)
		)
	};
	if let Some(e) = enc {
		let _ = write!(
			msg,
			" The nearest enclosing multi-line block begins at line {} and ends at line {}; use `{}` \
			 to target it.",
			e.start,
			e.end,
			range_syntax(op, &format!("{}*", e.start), reg)
		);
	}
	let ctx = format_anchored_context(&[line], lines);
	if !ctx.is_empty() {
		msg.push_str("\n\n");
		msg.push_str(&ctx.join("\n"));
	}
	msg
}

pub fn resolve_block_edits<'e>(
	edits: &'e [Edit],
	text: &str,
	path: &str,
	on_unresolved: Unresolved,
	on_resolved: &mut dyn FnMut(BlockResolution),
	on_warning: &mut dyn FnMut(String),
) -> Result<Cow<'e, [Edit]>, EditError> {
	if !has_block_edit(edits) {
		return Ok(Cow::Borrowed(edits));
	}
	let (lines, mut resolved, mut synth_index) =
		(text.split('\n').collect::<Vec<_>>(), Vec::new(), 0);
	for edit in edits {
		let Edit::Block { anchor, payloads, mode, register, line_num, .. } = edit else {
			resolved.push(edit.clone());
			continue;
		};
		let (msg_op, res_op) = block_mode(*mode);
		let Some(span) = native_block_resolver(path, text, anchor.line) else {
			if matches!(mode, Some(BlockMode::InsertAfter | BlockMode::PasteAfter)) {
				let closer = lines
					.get(anchor.line.saturating_sub(1) as usize)
					.is_some_and(|l| is_structural_closer(l));
				let (paste, l) = (*mode == Some(BlockMode::PasteAfter), anchor.line);
				let c = if paste { "" } else { ":" };
				on_warning(if closer {
					format!(
						"`PUT >{l}*{c}` anchors on a closing delimiter, so it was applied as plain `PUT \
						 >{l}{c}`. Anchor on the line that OPENS the construct."
					)
				} else {
					format!(
						"`PUT >{l}*{c}` could not resolve a syntactic block on line {l}, so it was \
						 applied as plain `PUT >{l}{c}`. Verify the landing line; anchor on a line that \
						 OPENS a construct."
					)
				});
				let cursor = Cursor::AfterAnchor(*anchor);
				if paste {
					resolved.push(Edit::Paste {
						at:          PasteTarget::Gap { cursor },
						register:    register.clone(),
						line_num:    *line_num,
						index:       synth_index,
						block_start: None,
					});
					synth_index += 1;
				} else {
					for p in payloads {
						resolved.push(Edit::Insert {
							cursor,
							text: p.clone(),
							line_num: *line_num,
							index: synth_index,
							replacement: false,
							block_start: None,
						});
						synth_index += 1;
					}
				}
				continue;
			}
			if on_unresolved == Unresolved::Drop {
				continue;
			}
			let is_blank = lines
				.get(anchor.line.saturating_sub(1) as usize)
				.is_some_and(|l| l.trim().is_empty());
			let next = is_blank
				.then(|| scan_block(anchor.line, &lines, path, text, true))
				.flatten();
			let enc = next
				.is_none()
				.then(|| scan_block(anchor.line, &lines, path, text, false))
				.flatten();
			let range_op = if msg_op == BlockOp::Cut {
				AbsoluteRangeOp::Cut
			} else {
				AbsoluteRangeOp::Replace
			};
			return Err(EditError::apply(format!(
				"line {line_num}: {}",
				unresolved_message(anchor.line, range_op, &lines, next, enc, register.as_deref(), path)
			)));
		};
		if span.start == span.end {
			if on_unresolved == Unresolved::Drop {
				continue;
			}
			return Err(EditError::apply(format!(
				"line {line_num}: {}",
				block_single_line_message(
					anchor.line,
					msg_op,
					scan_block(anchor.line, &lines, path, text, false)
				)
			)));
		}
		on_resolved(BlockResolution {
			anchor_line: anchor.line,
			start:       span.start,
			end:         span.end,
			op:          res_op,
		});
		let range =
			ParsedRange { start: Anchor { line: span.start }, end: Anchor { line: span.end } };
		let mut emit_deletes = true;
		match mode {
			Some(BlockMode::PasteAfter) => {
				emit_deletes = false;
				resolved.push(Edit::Paste {
					at:          PasteTarget::Gap { cursor: Cursor::AfterAnchor(range.end) },
					register:    register.clone(),
					line_num:    *line_num,
					index:       synth_index,
					block_start: Some(span.start),
				});
				synth_index += 1;
			},
			Some(BlockMode::InsertAfter) => {
				emit_deletes = false;
				for p in payloads {
					resolved.push(Edit::Insert {
						cursor:      Cursor::AfterAnchor(range.end),
						text:        p.clone(),
						line_num:    *line_num,
						index:       synth_index,
						replacement: false,
						block_start: Some(span.start),
					});
					synth_index += 1;
				}
			},
			Some(BlockMode::Cut) => {
				resolved.push(Edit::Cut {
					range,
					register: register.clone(),
					line_num: *line_num,
					index: synth_index,
				});
				synth_index += 1;
			},
			None if register.is_some() => {
				emit_deletes = false;
				resolved.push(Edit::Paste {
					at:          PasteTarget::Span { range },
					register:    register.clone(),
					line_num:    *line_num,
					index:       synth_index,
					block_start: None,
				});
				synth_index += 1;
			},
			None => {
				for p in payloads {
					resolved.push(Edit::Insert {
						cursor:      Cursor::BeforeAnchor(range.start),
						text:        p.clone(),
						line_num:    *line_num,
						index:       synth_index,
						replacement: true,
						block_start: None,
					});
					synth_index += 1;
				}
			},
		}
		if emit_deletes {
			for line in span.start..=span.end {
				resolved.push(Edit::Delete {
					anchor:        Anchor { line },
					line_num:      *line_num,
					index:         synth_index,
					old_assertion: None,
				});
				synth_index += 1;
			}
		}
	}
	Ok(Cow::Owned(resolved))
}

pub fn native_block_resolver(path: &str, text: &str, line: u32) -> Option<BlockSpan> {
	let key = (xxh64(text.as_bytes(), 0), text.len(), line, path.to_owned());
	if let Ok(guard) = CACHE.lock()
		&& let Some(cached) = guard.0.get(&key)
	{
		return *cached;
	}
	let result = block_range_at(BlockRangeOptions {
		code: text.to_owned(),
		lang: None,
		path: Some(path.to_owned()),
		line,
	})
	.ok()
	.flatten()
	.map(|r| BlockSpan { start: r.start_line, end: r.end_line });
	if let Ok(mut guard) = CACHE.lock() {
		if guard.0.len() >= CACHE_MAX
			&& let Some(oldest) = guard.1.pop_front()
		{
			guard.0.remove(&oldest);
		}
		guard.1.push_back(key.clone());
		guard.0.insert(key, result);
	}
	result
}
