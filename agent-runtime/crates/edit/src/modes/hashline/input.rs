//! Top-level parser for hashline file sections.

use std::{
	cell::OnceCell,
	collections::HashMap,
	path::{Component, Path, PathBuf},
};

use super::{
	clipboard::has_clipboard_edit,
	format::{HL_FILE_HASH_EXAMPLES, HL_FILE_HASH_LENGTH, is_snapshot_tag},
	messages::{ABORT_MARKER, BEGIN_PATCH_MARKER, END_PATCH_MARKER, json_quote},
	parser::{ParseFailure, is_unified_hunk_header, parse_section_body},
	tokenizer::{Token, Tokenizer, header_path_has_orphan_bracket},
	types::{Edit, FileOp},
};
use crate::{error::EditError, scan};

const ENVELOPE_MARKERS: [&str; 3] = [BEGIN_PATCH_MARKER, END_PATCH_MARKER, ABORT_MARKER];

fn strip_stars(path: &str) -> &str {
	path[path.bytes().take(3).take_while(|&b| b == b'*').count()..].trim_start()
}

fn path_after_label(path: &str) -> Option<&str> {
	let verb = match path.as_bytes().first()?.to_ascii_lowercase() {
		b'u' => "update",
		b'a' => "add",
		b'd' => "delete",
		b'm' => "move",
		_ => return None,
	};
	let label = scan::keyword(path, verb)?;
	let (sep, target) = label.split_at(
		label
			.find(|c: char| c.is_ascii_alphanumeric())
			.unwrap_or(label.len()),
	);
	if let Some(tail) = scan::keyword(target, "file").or_else(|| scan::keyword(target, "to")) {
		let end = tail
			.find(|c: char| c.is_ascii_alphanumeric())
			.unwrap_or(tail.len());
		if let Some(colon) = tail[..end].rfind(':') {
			return Some(&tail[colon + 1..]);
		}
	}
	Some(&label[sep.rfind(':')? + 1..])
}

fn strip_path_noise(path: &str) -> &str {
	let p = strip_stars(path);
	strip_stars(path_after_label(p).map_or(p, str::trim_start))
}

fn is_placeholder_tag(tag: &str) -> bool {
	if tag.len() > 16 * char::MAX_LEN_UTF8 {
		return false;
	}
	let mut chars = tag.chars();
	chars
		.by_ref()
		.take(16)
		.all(|c| !c.is_whitespace() && !matches!(c, '#' | '.' | '/' | '\\' | ':' | '[' | ']'))
		&& chars.next().is_none()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Parsed {
	pub edits:    Vec<Edit>,
	pub file_op:  Option<FileOp>,
	pub warnings: Vec<String>,
}

#[derive(Debug)]
pub struct PatchSection {
	pub path:      String,
	pub file_hash: Option<String>,
	pub diff:      String,
	parsed:        OnceCell<Result<Parsed, String>>,
	interleaved:   bool,
	boundaries:    Vec<u32>,
}

impl PatchSection {
	pub const fn new(path: String, file_hash: Option<String>, diff: String) -> Self {
		Self {
			path,
			file_hash,
			diff,
			parsed: OnceCell::new(),
			interleaved: false,
			boundaries: Vec::new(),
		}
	}

	pub fn parse_body(&self, streaming: bool) -> Result<Parsed, ParseFailure> {
		parse_section_body(&self.diff, &self.boundaries, streaming)
	}

	pub fn parse(&self) -> Result<&Parsed, EditError> {
		self
			.parsed
			.get_or_init(|| {
				let mut parsed = self.parse_body(false).map_err(|e| e.to_string())?;
				if self.interleaved && has_clipboard_edit(&parsed.edits) {
					return Err(
						"`CUT`/register-`PUT` ops cannot be used in a file whose sections are \
						 interleaved with another file's: same-path sections merge into the first \
						 occurrence, which would reorder the register sequence. Keep each file's ops \
						 under ONE `[path#TAG]` header."
							.to_string(),
					);
				}
				if let Some(FileOp::Move { dest }) = &mut parsed.file_op {
					*dest = normalize_hashline_path(dest, None);
				}
				Ok(parsed)
			})
			.as_ref()
			.map_err(|m| EditError::parse(m.clone()))
	}

	pub fn edits(&self) -> Result<&[Edit], EditError> {
		Ok(&self.parse()?.edits)
	}

	pub fn file_op(&self) -> Result<Option<&FileOp>, EditError> {
		Ok(self.parse()?.file_op.as_ref())
	}

	pub fn warnings(&self) -> Result<&[String], EditError> {
		Ok(&self.parse()?.warnings)
	}

	pub fn has_anchor_scoped_edit(&self) -> Result<bool, EditError> {
		Ok(self.edits()?.iter().any(Edit::is_anchor_scoped))
	}

	pub fn collect_anchor_lines(&self) -> Result<Vec<u32>, EditError> {
		let mut lines = Vec::new();
		for edit in self.edits()? {
			edit.push_anchors(&mut lines);
		}
		lines.sort_unstable();
		lines.dedup();
		Ok(lines)
	}

	#[must_use]
	pub fn with_path(&self, path: &str) -> Self {
		let next = Self {
			path:        path.to_string(),
			file_hash:   self.file_hash.clone(),
			diff:        self.diff.clone(),
			parsed:      OnceCell::new(),
			interleaved: self.interleaved,
			boundaries:  self.boundaries.clone(),
		};
		if let Some(p) = self.parsed.get() {
			let _ = next.parsed.set(p.clone());
		}
		next
	}
}

#[derive(Debug)]
pub struct Patch {
	pub sections: Vec<PatchSection>,
}

#[derive(Default)]
pub struct SplitOptions<'a> {
	pub cwd:  Option<&'a Path>,
	pub path: Option<&'a str>,
}

impl Patch {
	pub fn parse(input: &str, options: &SplitOptions<'_>) -> Result<Self, EditError> {
		Ok(Self { sections: merge_same_path_sections(split_raw_sections(input, options)?)? })
	}

	pub fn parse_single(input: &str, options: &SplitOptions<'_>) -> Result<PatchSection, EditError> {
		Self::parse(input, options)?
			.sections
			.into_iter()
			.next()
			.ok_or_else(|| EditError::parse("Patch input did not produce any sections."))
	}
}

pub fn contains_recognizable_hashline_operations(input: &str) -> bool {
	let tokenizer = Tokenizer::new();
	input
		.lines()
		.any(|l| tokenizer.is_op(l.trim_end_matches('\r')))
}

pub fn first_header_path(input: &str, options: &SplitOptions<'_>) -> Option<String> {
	input
		.strip_prefix('\u{feff}')
		.unwrap_or(input)
		.lines()
		.find_map(|l| Some(parse_header_line(l, options.cwd).ok()??.0.path))
}

/// Same path resolution [`Patch::parse`] uses for section headers.
pub(super) fn header_row_path(line: &str) -> Option<String> {
	Some(parse_header_line(line, None).ok()??.0.path)
}

fn normalize_hashline_path(raw: &str, cwd: Option<&Path>) -> String {
	let raw = raw.trim();
	let cleaned = strip_path_noise(
		raw.strip_circumfix('"', '"')
			.or_else(|| raw.strip_circumfix('\'', '\''))
			.unwrap_or(raw),
	);
	let path = Path::new(cleaned);
	let Some(cwd) = cwd.filter(|_| path.has_root()) else {
		return cleaned.to_owned();
	};
	let norm = |p: &Path| {
		p.components().fold(PathBuf::new(), |mut out, c| {
			match c {
				Component::CurDir => {},
				Component::ParentDir => {
					out.pop();
				},
				o => out.push(o.as_os_str()),
			}
			out
		})
	};
	if let Ok(rel) = norm(path).strip_prefix(norm(cwd)) {
		let text = rel
			.to_string_lossy()
			.replace(std::path::MAIN_SEPARATOR, "/");
		return if text.is_empty() { ".".into() } else { text };
	}
	cleaned.to_owned()
}

type RawHeader = (PatchSection, bool);

fn parse_header_line(line: &str, cwd: Option<&Path>) -> Result<Option<RawHeader>, EditError> {
	let trimmed = unbracket_envelope_markers(line.trim_end());
	if !trimmed.starts_with('[') {
		return Ok(None);
	}
	if let Token::Header { path, file_hash, .. } = Tokenizer::new().tokenize(trimmed, 0) {
		let path = normalize_hashline_path(&path, cwd);
		if path.is_empty() {
			return Err(EditError::parse("Input header \"[]\" is empty; provide a file path."));
		}
		return Ok(Some((PatchSection::new(path, file_hash, String::new()), false)));
	}
	if let Some(body) = trimmed
		.strip_circumfix('[', ']')
		.map(|b| strip_path_noise(b.trim()))
		.filter(|b| !b.is_empty())
	{
		let (path_text, file_hash, placeholder) = match body.trim_end().rsplit_once('#') {
			Some((p, tag)) if is_snapshot_tag(tag) => (p, Some(tag.to_ascii_uppercase()), false),
			Some((p, tag)) if is_placeholder_tag(tag) => (p, None, true),
			_ => (body.trim_end(), None, false),
		};
		if (file_hash.is_some() || !path_text.contains('#'))
			&& !header_path_has_orphan_bracket(path_text)
		{
			let path = normalize_hashline_path(path_text, cwd);
			if !path.is_empty() {
				return Ok(Some((PatchSection::new(path, file_hash, String::new()), placeholder)));
			}
		}
	}
	Err(EditError::parse(format!(
		"Input header must be [PATH#TAG] with a {HL_FILE_HASH_LENGTH}-hex content-hash tag; got {}.",
		json_quote(trimmed)
	)))
}

fn unbracket_envelope_markers(mut rest: &str) -> &str {
	while let Some(inner) = rest.strip_prefix('[').map(str::trim_start)
		&& let Some(marker) = ENVELOPE_MARKERS.iter().find(|m| inner.starts_with(**m))
	{
		let tail = inner[marker.len()..].trim_start();
		let tail = tail.strip_prefix(']').unwrap_or(tail).trim_start();
		if tail.is_empty() {
			return marker;
		}
		rest = tail;
	}
	rest
}

fn split_raw_sections(
	input: &str,
	options: &SplitOptions<'_>,
) -> Result<Vec<RawHeader>, EditError> {
	let input = normalize_fallback(input, options)?;
	let stripped = input.strip_prefix('\u{feff}').unwrap_or(&input);
	let tokenizer = Tokenizer::new();
	let all_lines: Vec<&str> = stripped
		.split('\n')
		.map(|l| l.strip_suffix('\r').unwrap_or(l))
		.collect();
	let start = all_lines
		.iter()
		.position(|l| {
			let c = unbracket_envelope_markers(l.trim_end());
			!c.trim().is_empty() && !matches!(tokenizer.tokenize(c, 0), Token::EnvelopeBegin { .. })
		})
		.unwrap_or(all_lines.len());
	let lines = &all_lines[start..];
	let first = lines.first().copied().unwrap_or("");
	if parse_header_line(first, options.cwd)?.is_none() {
		if is_unified_hunk_header(first.trim_end()) {
			return Err(EditError::parse(
				"unified-diff hunk header (`@@ -N,M +N,M @@`) is not valid in hashline. File sections \
				 start with `[path#HASH]`; use `replace`, `delete`, or `insert` ops.",
			));
		}
		return Err(EditError::parse(format!(
			"input must begin with \"[PATH#HASH]\" on the first non-blank line for anchored edits; \
			 got: {}. Example: \"[src/foo.ts#{}]\" then edit ops.",
			json_quote(&first.chars().take(120).collect::<String>()),
			HL_FILE_HASH_EXAMPLES[0]
		)));
	}
	let (mut sections, mut current, mut body) =
		(Vec::new(), None::<RawHeader>, Vec::<String>::new());
	for &line in lines {
		let clean = unbracket_envelope_markers(line.trim_end());
		match tokenizer.tokenize(clean, 0) {
			Token::EnvelopeEnd { .. } | Token::Abort { .. } => break,
			Token::EnvelopeBegin { .. } => continue,
			_ => {},
		}
		if clean.starts_with('[')
			&& let Some(header) = parse_header_line(clean, options.cwd)?
		{
			flush_section(&mut sections, &mut current, &mut body);
			current = Some(header);
			continue;
		}
		body.push(line.to_string());
	}
	flush_section(&mut sections, &mut current, &mut body);
	Ok(sections)
}

fn normalize_fallback(input: &str, options: &SplitOptions<'_>) -> Result<String, EditError> {
	for line in input.strip_prefix('\u{feff}').unwrap_or(input).lines() {
		if parse_header_line(line, options.cwd)?.is_some() {
			return Ok(input.to_string());
		}
	}
	let Some(path) = options
		.path
		.filter(|_| contains_recognizable_hashline_operations(input))
	else {
		return Ok(input.to_string());
	};
	let path = normalize_hashline_path(path, options.cwd);
	Ok(if path.is_empty() {
		input.to_string()
	} else {
		format!("[{path}]\n{input}")
	})
}

fn flush_section(
	sections: &mut Vec<RawHeader>,
	current: &mut Option<RawHeader>,
	body: &mut Vec<String>,
) {
	if let Some((mut section, placeholder)) = current.take()
		&& body.iter().any(|l| !l.trim().is_empty())
	{
		section.diff = body.join("\n");
		sections.push((section, placeholder));
	}
	body.clear();
}

fn merge_same_path_sections(sections: Vec<RawHeader>) -> Result<Vec<PatchSection>, EditError> {
	let (mut result, mut flags, mut positions, mut prev) = (
		Vec::<PatchSection>::new(),
		Vec::<bool>::new(),
		HashMap::<String, usize>::new(),
		None::<String>,
	);
	for (section, placeholder) in sections {
		if let Some(&idx) = positions.get(&section.path) {
			let ex = &mut result[idx];
			if let (Some(a), Some(b)) = (&ex.file_hash, &section.file_hash)
				&& a != b
			{
				return Err(EditError::parse(format!(
					"Conflicting hashline snapshot tags for {}: #{a} and #{b}. Re-read the file and \
					 retry with one current header.",
					section.path
				)));
			}
			if ex.file_hash.is_none() {
				ex.file_hash = section.file_hash;
			}
			// A placeholder never borrows another header's tag.
			if placeholder || flags[idx] {
				flags[idx] = true;
				ex.file_hash = None;
			}
			if prev.as_deref() != Some(&section.path) {
				ex.interleaved = true;
			}
			ex.boundaries
				.push(u32::try_from(ex.diff.matches('\n').count() + 2).unwrap_or(u32::MAX));
			ex.diff.push('\n');
			ex.diff.push_str(&section.diff);
			prev = Some(section.path);
			continue;
		}
		positions.insert(section.path.clone(), result.len());
		prev = Some(section.path.clone());
		result.push(section);
		flags.push(placeholder);
	}
	Ok(result)
}
