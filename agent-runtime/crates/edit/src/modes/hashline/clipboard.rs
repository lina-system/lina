//! Clipboard edit resolution.

use std::borrow::Cow;

use super::{
	apply::EmptyPaste,
	messages::{EMPTY_PASTE, empty_register_paste_warning, with_registers},
	types::{Anchor, BlockMode, Cursor, Edit, ParsedRange, PasteTarget},
};
use crate::{
	error::{EditError, Rejection},
	store::Clipboard,
};

fn describe_cut(range: ParsedRange, register: Option<&str>) -> String {
	let span = if range.start.line == range.end.line {
		range.start.line.to_string()
	} else {
		format!("{}.={}", range.start.line, range.end.line)
	};
	register.map_or_else(|| format!("CUT {span}"), |r| format!("CUT {span} @{r}"))
}

pub fn has_clipboard_edit(edits: &[Edit]) -> bool {
	edits.iter().any(|edit| {
		matches!(
			edit,
			Edit::Cut { .. }
				| Edit::Paste { .. }
				| Edit::Block { mode: Some(BlockMode::Cut | BlockMode::PasteAfter), .. }
				| Edit::Block { register: Some(_), .. }
		)
	})
}

fn known_registers(clipboard: &Clipboard) -> Vec<&str> {
	let mut known: Vec<_> = clipboard
		.named
		.as_ref()
		.into_iter()
		.flat_map(|r| r.keys().map(String::as_str))
		.collect();
	known.sort_unstable();
	known
}

fn out_of_range(line_num: u32, op: String, total: usize) -> EditError {
	EditError::rejected(
		Rejection::OutOfRange,
		format!("line {line_num}: `{op}` is out of range (file has {total} lines)."),
	)
}

fn write_cut(
	clipboard: &mut Clipboard,
	range: ParsedRange,
	register: Option<&str>,
	captured: Vec<String>,
) {
	if let Some(name) = register {
		clipboard
			.named
			.get_or_insert_default()
			.insert(name.to_owned(), captured);
	} else {
		clipboard.lines = Some(captured);
		clipboard
			.pending_anon_cuts
			.get_or_insert_default()
			.push(describe_cut(range, None));
	}
}

fn read_register(
	register: Option<&str>,
	span: bool,
	clipboard: &mut Clipboard,
	line_num: u32,
	on_empty: EmptyPaste,
	on_warning: &mut dyn FnMut(String),
) -> Result<Option<Vec<String>>, EditError> {
	if let Some(name) = register {
		if let Some(lines) = clipboard.named.as_ref().and_then(|n| n.get(name)) {
			return Ok(Some(lines.clone()));
		}
		if on_empty == EmptyPaste::Drop {
			return Ok(None);
		}
		let known = known_registers(clipboard);
		if span {
			return Err(EditError::apply(format!(
				"line {line_num}: {}",
				with_registers(
					format!(
						"`@{name}` is empty — no `CUT … @{name}` precedes this op in this call and no \
						 persisted register has that name — so pasting it over a range would delete \
						 those lines and write nothing back. Capture the register first (`CUT … \
						 @{name}`), or use `CUT` if deleting the range is what you meant."
					),
					&known
				)
			)));
		}
		on_warning(format!("line {line_num}: {}", empty_register_paste_warning(name, &known)));
		return Ok(Some(Vec::new()));
	}
	let pending = clipboard.pending_anon_cuts.as_deref().unwrap_or_default();
	if pending.len() > 1 {
		if on_empty == EmptyPaste::Drop {
			return Ok(None);
		}
		return Err(EditError::apply(format!(
			"line {line_num}: {} unlabeled `CUT`s are pending ({}) — an unlabeled paste cannot tell \
			 which one you meant. Label the moves (`CUT … @name` → `PUT … @name`), or keep at most \
			 one unlabeled `CUT` before each unlabeled paste.",
			pending.len(),
			pending.join(", ")
		)));
	}
	let Some(lines) = clipboard.lines.clone() else {
		return if on_empty == EmptyPaste::Drop {
			Ok(None)
		} else {
			Err(EditError::apply(format!("line {line_num}: {EMPTY_PASTE}")))
		};
	};
	clipboard.pending_anon_cuts = Some(Vec::new());
	Ok(Some(lines))
}

pub fn resolve_clipboard_edits<'e>(
	edits: &'e [Edit],
	file_lines: &[&str],
	clipboard: &mut Clipboard,
	on_empty: EmptyPaste,
	on_warning: &mut dyn FnMut(String),
) -> Result<Cow<'e, [Edit]>, EditError> {
	if !has_clipboard_edit(edits) {
		return Ok(Cow::Borrowed(edits));
	}
	let (mut resolved, mut synth_index) = (Vec::new(), 0);
	for edit in edits {
		match edit {
			Edit::Cut { range, register, line_num, .. } => {
				if range.start.line == 0 || range.end.line as usize > file_lines.len() {
					return Err(out_of_range(
						*line_num,
						describe_cut(*range, register.as_deref()),
						file_lines.len(),
					));
				}
				let captured = file_lines[(range.start.line - 1) as usize..range.end.line as usize]
					.iter()
					.map(|l| (*l).to_owned())
					.collect();
				write_cut(clipboard, *range, register.as_deref(), captured);
			},
			Edit::Paste { at, register, line_num, block_start, .. } => {
				let Some(lines) = read_register(
					register.as_deref(),
					matches!(at, PasteTarget::Span { .. }),
					clipboard,
					*line_num,
					on_empty,
					on_warning,
				)?
				else {
					continue;
				};
				match at {
					PasteTarget::Gap { cursor } => {
						for text in lines {
							resolved.push(Edit::Insert {
								cursor: *cursor,
								text,
								line_num: *line_num,
								index: synth_index,
								replacement: false,
								block_start: *block_start,
							});
							synth_index += 1;
						}
					},
					PasteTarget::Span { range } => {
						if range.start.line == 0 || range.end.line as usize > file_lines.len() {
							let reg = register.as_ref().map_or_default(|v| format!(" @{v}"));
							return Err(out_of_range(
								*line_num,
								format!("PUT {}.={}{reg}", range.start.line, range.end.line),
								file_lines.len(),
							));
						}
						for text in lines {
							resolved.push(Edit::Insert {
								cursor: Cursor::BeforeAnchor(range.start),
								text,
								line_num: *line_num,
								index: synth_index,
								replacement: true,
								block_start: None,
							});
							synth_index += 1;
						}
						for line in range.start.line..=range.end.line {
							resolved.push(Edit::Delete {
								anchor:        Anchor { line },
								line_num:      *line_num,
								index:         synth_index,
								old_assertion: None,
							});
							synth_index += 1;
						}
					},
				}
			},
			_ => resolved.push(edit.clone()),
		}
	}
	Ok(Cow::Owned(resolved))
}

pub fn validate_clipboard_sequence(edits: &[Edit], clipboard: &Clipboard) -> Result<(), EditError> {
	let mut fork = clipboard.fork();
	for edit in edits {
		match edit {
			Edit::Cut { range, register, .. } => {
				write_cut(&mut fork, *range, register.as_deref(), Vec::new());
			},
			Edit::Paste { at, register, line_num, .. } => {
				read_register(
					register.as_deref(),
					matches!(at, PasteTarget::Span { .. }),
					&mut fork,
					*line_num,
					EmptyPaste::Throw,
					&mut |_| {},
				)?;
			},
			_ => {},
		}
	}
	Ok(())
}
