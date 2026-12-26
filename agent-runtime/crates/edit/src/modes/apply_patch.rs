//! `apply_patch` mode: Codex `*** Begin Patch` envelopes expanded to per-file
//! patch entries.

use std::{
	collections::{HashMap, HashSet, hash_map::Entry},
	sync::Arc,
};

use super::patch::{Operation, PatchEngine, PatchInput, create_exists_error, stage_patch};
use crate::{
	engine::{
		EditMode, FileOp, FileOpIntent, Inspection, Location, ModeEngine, PreviewFile, Resolved,
		StagedFile,
	},
	error::{EditError, Rejection},
	files::{FileRead, FileSource},
	notebook::notebook_to_editable_text,
	path_policy::PathPolicy,
	scan::{keyword, space},
	store::EditStore,
	stream_json::{ArgSnapshot, EditEntry},
	text::{LineEnding, detect_line_ending, js_trim, normalize_to_lf, strip_bom},
};

const BEGIN_PATCH: &str = "*** Begin Patch";
const END_PATCH: &str = "*** End Patch";
const ADD_FILE: &str = "*** Add File: ";
const DELETE_FILE: &str = "*** Delete File: ";
const UPDATE_FILE: &str = "*** Update File: ";
const MOVE_TO: &str = "*** Move to: ";

fn strip_path_header<'a>(value: &'a str, verbs: &[&str], noun: &str) -> Option<&'a str> {
	let rest = value.trim_start().strip_prefix("***")?.trim_start();
	let rest = verbs.iter().find_map(|v| keyword(rest, v))?;
	Some(
		keyword(space(rest)?, noun)?
			.trim_start()
			.strip_prefix(':')?
			.trim_start(),
	)
}

/// Remove an accidentally nested apply-patch header from a path.
pub fn strip_apply_patch_path_noise(value: &str) -> String {
	let value = strip_path_header(value, &["Add", "Update", "Delete"], "File").unwrap_or(value);
	strip_path_header(value, &["Move"], "to")
		.unwrap_or(value)
		.to_owned()
}

fn is_file_header(line: &str) -> bool {
	["*** Add File:", "*** Delete File:", "*** Update File:"]
		.iter()
		.any(|h| line.starts_with(h))
}

fn envelope_path_start(line: &str) -> Option<&str> {
	let rest = space(line.strip_prefix("***")?)?;
	let rest = ["Add", "Update", "Delete"]
		.iter()
		.find_map(|v| rest.strip_prefix(v))?;
	let path = space(rest)?
		.strip_prefix("File")?
		.trim_start()
		.strip_prefix(':')?
		.trim_start();
	(!path.is_empty()).then_some(path)
}

fn envelope_paths(mut input: &str) -> impl Iterator<Item = &str> {
	std::iter::from_fn(move || {
		loop {
			let line = input.trim_start();
			if line.is_empty() {
				return None;
			}
			if let Some(path) = envelope_path_start(line) {
				let (path, rest) = path.split_once('\n').unwrap_or((path, ""));
				input = rest;
				return Some(path.trim_end());
			}
			input = line.split_once('\n')?.1;
		}
	})
}

/// One parsed Codex envelope entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplyPatchEntry {
	pub path:   String,
	pub op:     Operation,
	pub rename: Option<String>,
	pub diff:   Option<String>,
}

fn parse_error(msg: impl Into<String>, line: Option<usize>) -> EditError {
	let msg = msg.into();
	EditError::parse(line.map_or_else(|| msg.clone(), |n| format!("Line {n}: {msg}")))
}

fn parse_with_options(
	patch_text: &str,
	streaming: bool,
) -> Result<Vec<ApplyPatchEntry>, EditError> {
	let normalized = normalize_to_lf(patch_text);
	let all: Vec<&str> = js_trim(&normalized).split('\n').collect();
	let lines = if all.len() >= 2
		&& matches!(all[0], "<<EOF" | "<<'EOF'" | "<<\"EOF\"")
		&& js_trim(all[all.len() - 1]) == "EOF"
	{
		&all[1..all.len() - 1]
	} else {
		&all
	};
	if lines.first().is_none_or(|l| js_trim(l) != BEGIN_PATCH) {
		return if streaming {
			Ok(Vec::new())
		} else {
			Err(parse_error("The first line of the patch must be '*** Begin Patch'", None))
		};
	}
	let has_end = lines.last().is_some_and(|l| js_trim(l) == END_PATCH);
	if !has_end && !streaming {
		return Err(parse_error("The last line of the patch must be '*** End Patch'", None));
	}
	let (end, mut i, mut out) = (lines.len() - usize::from(has_end), 1, Vec::new());
	let push = |out: &mut Vec<ApplyPatchEntry>, path: &str, op, rename, diff| {
		out.push(ApplyPatchEntry { path: path.to_owned(), op, rename, diff });
	};
	while i < end {
		let first = js_trim(lines[i]);
		if first.is_empty() {
			i += 1;
			continue;
		}
		if let Some(path) = first.strip_prefix(ADD_FILE) {
			i += 1;
			let mut body = String::new();
			while i < end
				&& let Some(line) = lines[i].strip_prefix('+')
			{
				body.push_str(line);
				body.push('\n');
				i += 1;
			}
			push(&mut out, path, Operation::Create, None, Some(body));
		} else if let Some(path) = first.strip_prefix(DELETE_FILE) {
			push(&mut out, path, Operation::Delete, None, None);
			i += 1;
		} else if let Some(path) = first.strip_prefix(UPDATE_FILE) {
			i += 1;
			let rename = if i < end
				&& let Some(dest) = lines[i].strip_prefix(MOVE_TO)
			{
				i += 1;
				Some(dest.to_owned())
			} else {
				None
			};
			let body_start = i;
			while i < end && !is_file_header(lines[i]) {
				i += 1;
			}
			if body_start == i && !streaming && rename.is_none() {
				return Err(parse_error(
					format!("Update file hunk for path '{path}' is empty"),
					Some(body_start + 1),
				));
			}
			push(&mut out, path, Operation::Update, rename, Some(lines[body_start..i].join("\n")));
		} else if streaming {
			break;
		} else {
			return Err(parse_error(
				format!(
					"'{first}' is not a valid hunk header. Valid hunk headers: '*** Add File: \
					 {{path}}', '*** Delete File: {{path}}', '*** Update File: {{path}}'"
				),
				Some(i + 1),
			));
		}
	}
	Ok(out)
}

/// Parse a complete Codex `apply_patch` envelope.
pub fn parse_apply_patch(patch_text: &str) -> Result<Vec<ApplyPatchEntry>, EditError> {
	parse_with_options(patch_text, false)
}

/// Best-effort parser for a partially streamed envelope.
pub fn parse_apply_patch_streaming(patch_text: &str) -> Result<Vec<ApplyPatchEntry>, EditError> {
	parse_with_options(patch_text, true)
}

/// Format the Codex A/M/D success summary.
pub fn format_apply_codex_patch_summary(
	added: &[String],
	modified: &[String],
	deleted: &[String],
) -> String {
	std::iter::once("Success. Updated the following files:".to_owned())
		.chain(added.iter().map(|p| format!("A {p}")))
		.chain(modified.iter().map(|p| format!("M {p}")))
		.chain(deleted.iter().map(|p| format!("D {p}")))
		.collect::<Vec<_>>()
		.join("\n")
}

fn wrap_file_error(path: &str, error: EditError, multiple: bool) -> EditError {
	if multiple && !matches!(error, EditError::UnresolvedUrl(_)) {
		EditError::InFile { path: path.to_owned(), source: Box::new(error) }
	} else {
		error
	}
}

enum VirtualFile {
	Raw(String),
	Read(Arc<FileRead>),
}

/// Read-through namespace keeping disk untouched until every section stages;
/// tombstones prevent suffix recovery from reviving deleted/moved paths.
struct VirtualFiles<'a> {
	source: &'a mut dyn FileSource,
	state:  HashMap<Location, Option<VirtualFile>>,
}

impl VirtualFiles<'_> {
	fn record(&mut self, file: &StagedFile) {
		if file.op == FileOp::Delete || file.move_to.is_some() {
			self.state.insert(file.location.canonical_key(), None);
		}
		if let Some(raw) = &file.persisted {
			let target = file
				.move_to
				.as_ref()
				.map_or(&file.location, |to| &to.location);
			self
				.state
				.insert(target.canonical_key(), Some(VirtualFile::Raw(raw.clone())));
		}
	}
}

impl FileSource for VirtualFiles<'_> {
	fn policy(&self) -> &PathPolicy {
		self.source.policy()
	}

	fn resolve(&mut self, authored: &str, must_exist: bool) -> Result<Resolved, EditError> {
		let resolved = self.source.resolve(authored, false)?;
		if !must_exist || self.state.contains_key(&resolved.location.canonical_key()) {
			return Ok(resolved);
		}
		self.source.resolve(authored, true)
	}

	fn exists(&mut self, location: &Location) -> bool {
		self
			.state
			.get(&location.canonical_key())
			.map_or_else(|| self.source.exists(location), Option::is_some)
	}

	fn read(&mut self, authored: &str) -> Result<Arc<FileRead>, EditError> {
		let resolved = self.resolve(authored, true)?;
		self.try_read(&resolved)?.ok_or_else(|| {
			EditError::rejected(
				Rejection::FileNotFound,
				format!("File not found: {}", resolved.display),
			)
		})
	}

	fn try_read(&mut self, resolved: &Resolved) -> Result<Option<Arc<FileRead>>, EditError> {
		let key = resolved.location.canonical_key();
		let Some(state) = self.state.remove(&key) else {
			return self.source.try_read(resolved);
		};
		let read = match state {
			None => {
				self.state.insert(key, None);
				return Ok(None);
			},
			Some(VirtualFile::Read(read)) => read,
			Some(VirtualFile::Raw(raw)) => {
				if let Some(msg) = self
					.policy()
					.auto_generated_message(&resolved.display, &raw.as_bytes()[..raw.len().min(1024)])
				{
					return Err(EditError::apply(msg));
				}
				let is_notebook = resolved.location.is_notebook();
				let (bom, body) = strip_bom(&raw);
				let ending = if is_notebook {
					LineEnding::Lf
				} else {
					detect_line_ending(body)
				};
				let (bom, text) = if is_notebook {
					(
						"",
						normalize_to_lf(
							&notebook_to_editable_text(&raw, &resolved.display)
								.map_err(|e| EditError::apply(e.to_string()))?,
						)
						.into_owned(),
					)
				} else {
					(bom, normalize_to_lf(body).into_owned())
				};
				Arc::new(FileRead {
					resolved: resolved.clone(),
					canonical: key.clone(),
					raw,
					bom,
					ending,
					text,
					is_notebook,
				})
			},
		};
		self
			.state
			.insert(key, Some(VirtualFile::Read(Arc::clone(&read))));
		Ok(Some(read))
	}

	fn clear(&mut self) {
		self.state.clear();
		self.source.clear();
	}
}

fn stage_entries(
	entries: &[ApplyPatchEntry],
	files: &mut dyn FileSource,
	allow_fuzzy: bool,
	threshold: f64,
) -> Result<Vec<StagedFile>, EditError> {
	if entries.is_empty() {
		return Err(EditError::apply("No files were modified."));
	}
	let multiple = entries
		.iter()
		.map(|e| e.path.as_str())
		.collect::<HashSet<_>>()
		.len()
		> 1;
	let mut files = VirtualFiles { source: files, state: HashMap::new() };
	let engine = PatchEngine { allow_fuzzy, fuzzy_threshold: threshold, first_match: true };
	let (mut staged, mut i) = (Vec::with_capacity(entries.len()), 0);
	while i < entries.len() {
		let (start, path) = (i, &entries[i].path);
		i += 1;
		// Coalesce only adjacent non-moving sections so moves publish state
		// first.
		if entries[start].rename.is_none() {
			while i < entries.len() && entries[i].path == *path && entries[i].rename.is_none() {
				i += 1;
			}
		}
		let group = &entries[start..i];
		let result = if group.len() == 1 {
			let e = &group[0];
			let input = PatchInput {
				path:        &e.path,
				op:          e.op,
				rename:      e.rename.as_deref(),
				diff:        e.diff.as_deref(),
				first_match: true,
			};
			stage_patch(input, &mut files, allow_fuzzy, threshold, false).map(|f| vec![f])
		} else {
			let resolved = files
				.resolve(path, group[0].op != Operation::Create)
				.map_err(|e| wrap_file_error(path, e, multiple))?;
			let mut exists = files.exists(&resolved.location);
			for e in group {
				match e.op {
					Operation::Create if exists => {
						return Err(wrap_file_error(path, create_exists_error(path), multiple));
					},
					Operation::Create => exists = true,
					Operation::Delete => exists = false,
					Operation::Update => {},
				}
			}
			let edits = group
				.iter()
				.map(|e| EditEntry {
					op: Some(e.op.as_str().to_owned()),
					rename: e.rename.clone(),
					diff: e.diff.clone(),
					closed: true,
					..EditEntry::default()
				})
				.collect();
			let args = ArgSnapshot {
				path: Some(path.clone()),
				edits,
				has_edits: true,
				complete: true,
				..ArgSnapshot::default()
			};
			engine.stage(&args, &mut files, &EditStore::new())
		};
		match result {
			Ok(mut next) => {
				if i < entries.len() {
					for f in &next {
						files.record(f);
					}
				}
				staged.append(&mut next);
			},
			Err(e) => return Err(wrap_file_error(path, e, multiple)),
		}
	}
	Ok(staged)
}

fn natural_order_previews(input: &str) -> Vec<PreviewFile> {
	let normalized = normalize_to_lf(input);
	let (mut order, mut groups, mut current) =
		(Vec::new(), HashMap::<String, Vec<String>>::new(), None);
	for raw in normalized.split('\n') {
		let trimmed = raw.trim_end();
		if matches!(trimmed, BEGIN_PATCH | END_PATCH | "*** Abort Patch")
			|| trimmed.starts_with("*** Move to:")
			|| trimmed.starts_with("*** End of File")
		{
			continue;
		}
		if let Some(path) = [ADD_FILE, DELETE_FILE, UPDATE_FILE]
			.into_iter()
			.find_map(|m| trimmed.strip_prefix(m))
		{
			if let Entry::Vacant(v) = groups.entry(path.to_owned()) {
				order.push(path.to_owned());
				v.insert(Vec::new());
			}
			current = Some(path.to_owned());
		} else if let Some(path) = &current
			&& (matches!(raw.as_bytes().first(), Some(b'+' | b'-' | b' ')) || raw.starts_with("@@"))
		{
			groups.get_mut(path).unwrap().push(raw.to_owned());
		}
	}
	order
		.into_iter()
		.filter_map(|path| {
			let body = groups.remove(&path).unwrap_or_default();
			(!body.is_empty()).then(|| PreviewFile {
				display: path,
				diff: Some(body.join("\n")),
				..PreviewFile::default()
			})
		})
		.collect()
}

fn inspect_entries(input: &str) -> (Vec<String>, Vec<(String, String)>, Vec<FileOpIntent>) {
	let paths = envelope_paths(input).map(str::to_owned).collect();
	let entries = parse_apply_patch(input)
		.or_else(|_| parse_apply_patch_streaming(input))
		.unwrap_or_default();
	let (mut order, mut digests, mut file_ops) =
		(Vec::new(), HashMap::<String, String>::new(), Vec::new());
	for entry in entries {
		if let Some(diff) = &entry.diff
			&& let Some(added) = super::added_lines(diff.split('\n'))
			&& !added.is_empty()
		{
			match digests.entry(entry.path.clone()) {
				Entry::Vacant(v) => {
					order.push(entry.path.clone());
					v.insert(added);
				},
				Entry::Occupied(mut o) => {
					o.get_mut().push('\n');
					o.get_mut().push_str(&added);
				},
			}
		}
		if entry.op == Operation::Delete {
			file_ops.push(FileOpIntent::Delete { path: entry.path.clone() });
		}
		if let Some(rename) = entry.rename {
			file_ops.push(FileOpIntent::Move { from: entry.path, to: rename });
		}
	}
	let matcher_entries = order
		.into_iter()
		.map(|p| {
			let d = digests.remove(&p).unwrap();
			(p, d)
		})
		.collect();
	(paths, matcher_entries, file_ops)
}

/// Codex envelope mode engine.
pub struct ApplyPatchEngine {
	pub allow_fuzzy:     bool,
	pub fuzzy_threshold: f64,
}

impl ModeEngine for ApplyPatchEngine {
	fn mode(&self) -> EditMode {
		EditMode::ApplyPatch
	}

	fn preview(
		&self,
		args: &ArgSnapshot,
		streaming: bool,
		files: &mut dyn FileSource,
		_store: &EditStore,
	) -> Vec<PreviewFile> {
		let Some(input) = args.input.as_deref().filter(|s| !s.is_empty()) else {
			return Vec::new();
		};
		if streaming {
			return input
				.rfind('\n')
				.map_or_else(Vec::new, |at| natural_order_previews(&input[..=at]));
		}
		let entries = match parse_apply_patch(input)
			.ok()
			.filter(|e| !e.is_empty())
			.map_or_else(|| parse_apply_patch_streaming(input), Ok)
		{
			Ok(e) if !e.is_empty() => e,
			Ok(_) => return Vec::new(),
			Err(e) => {
				return vec![PreviewFile { error: Some(e.to_string()), ..PreviewFile::default() }];
			},
		};
		match stage_entries(&entries, files, self.allow_fuzzy, self.fuzzy_threshold) {
			Ok(staged) => staged
				.into_iter()
				.map(|f| PreviewFile {
					display:            f.display,
					diff:               f.preview_diff.or(Some(f.diff)),
					first_changed_line: f.first_changed_line,
					error:              None,
					op:                 Some(f.op),
					rename:             f.move_to.map(|d| d.display),
				})
				.collect(),
			Err(e) => vec![PreviewFile { error: Some(e.to_string()), ..PreviewFile::default() }],
		}
	}

	fn stage(
		&self,
		args: &ArgSnapshot,
		files: &mut dyn FileSource,
		_store: &EditStore,
	) -> Result<Vec<StagedFile>, EditError> {
		let input = args.input.as_deref().ok_or_else(|| {
			EditError::parse("The first line of the patch must be '*** Begin Patch'")
		})?;
		stage_entries(&parse_apply_patch(input)?, files, self.allow_fuzzy, self.fuzzy_threshold)
	}

	fn inspect(&self, args: &ArgSnapshot) -> Inspection {
		let Some(input) = args.input.as_deref() else {
			return Inspection::default();
		};
		let (paths, entries, file_ops) = inspect_entries(input);
		Inspection { paths, entries, file_ops }
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn parses_heredoc_wrapper() {
		let parsed = parse_apply_patch(
			"<<'EOF'\n*** Begin Patch\n*** Add File: a.txt\n+hello\n*** End Patch\nEOF",
		)
		.unwrap();
		assert_eq!(parsed, vec![ApplyPatchEntry {
			path:   "a.txt".into(),
			op:     Operation::Create,
			rename: None,
			diff:   Some("hello\n".into()),
		}]);
	}

	#[test]
	fn requires_envelope_markers() {
		assert_eq!(
			parse_apply_patch("*** Add File: a")
				.unwrap_err()
				.to_string(),
			"The first line of the patch must be '*** Begin Patch'"
		);
		assert_eq!(
			parse_apply_patch("*** Begin Patch\n*** Add File: a\n+x")
				.unwrap_err()
				.to_string(),
			"The last line of the patch must be '*** End Patch'"
		);
	}

	#[test]
	fn summary_orders_operations() {
		assert_eq!(
			format_apply_codex_patch_summary(&["a".into()], &["m".into()], &["d".into()]),
			"Success. Updated the following files:\nA a\nM m\nD d"
		);
	}
}
