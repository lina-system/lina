//! `sloppy` mode: tolerant-match edits inside `*** Edit File:` sections.

pub mod apply;
pub mod parse;
pub mod types;
mod update_patch;

pub use types::{InlineSloppyRegion, SloppySection};

use self::{
	apply::{
		Applied, ApplyContext, ApplyPass, apply_section, apply_sloppy, join_failures, remessage,
	},
	parse::split_sloppy_sections,
	types::PARTIAL_NOTICE,
};
use crate::{
	diff_string::{BlockContextSource, DiffOutput, generate_diff_string},
	engine::{EditMode, FileOp, Inspection, ModeEngine, PreviewFile, StagedFile},
	error::EditError,
	files::{FileRead, FileSource},
	store::EditStore,
	stream_json::ArgSnapshot,
};

const MISSING_TARGET: &str =
	"Missing file target: start the payload with *** Edit File: relative/path.ts.";

fn update_diff(read: &FileRead, after: &str, streaming: bool) -> DiffOutput {
	generate_diff_string(&read.text, after, None, &BlockContextSource {
		path: Some(&read.resolved.display),
		lang: None,
		streaming,
	})
}

fn preview_update(read: &FileRead, after: &str, streaming: bool) -> PreviewFile {
	let output = update_diff(read, after, streaming);
	PreviewFile {
		display: read.resolved.display.clone(),
		diff: Some(output.diff),
		first_changed_line: output.first_changed_line,
		op: Some(FileOp::Update),
		..PreviewFile::default()
	}
}

fn staged_file(read: &FileRead, op: FileOp) -> StagedFile {
	let mut file =
		StagedFile::new(read.resolved.display.clone(), read.resolved.location.clone(), op);
	file.before_raw = Some(read.raw.clone());
	file.before.clone_from(&read.text);
	file
}

fn stage_update(read: &FileRead, text: String) -> Result<StagedFile, EditError> {
	let output = update_diff(read, &text, false);
	let mut file = staged_file(read, FileOp::Update);
	file.persisted = Some(read.persist(&text)?);
	file.after = text;
	file.diff = output.diff;
	file.first_changed_line = output.first_changed_line;
	Ok(file)
}

fn preview_err(display: String, error: &EditError, op: Option<FileOp>) -> PreviewFile {
	PreviewFile { display, error: Some(error.to_string()), op, ..PreviewFile::default() }
}

pub struct SloppyEngine {
	/// Retained for the mode-neutral constructor; sloppy owns its ladder.
	pub allow_fuzzy:     bool,
	/// Retained for the mode-neutral constructor; sloppy owns its thresholds.
	pub fuzzy_threshold: f64,
}

impl ModeEngine for SloppyEngine {
	fn mode(&self) -> EditMode {
		EditMode::Sloppy
	}

	fn preview(
		&self,
		args: &ArgSnapshot,
		streaming: bool,
		files: &mut dyn FileSource,
		store: &EditStore,
	) -> Vec<PreviewFile> {
		let _ = (self.allow_fuzzy, self.fuzzy_threshold);
		let raw = args.input.as_deref();
		if let Some(result) = raw.and_then(update_patch::parse) {
			return match result.and_then(|updates| {
				update_patch::map_files(&updates, files, |read, after| {
					Ok(preview_update(read, &after, streaming))
				})
			}) {
				Ok(previews) => previews,
				Err(_) if streaming => Vec::new(),
				Err(error) => vec![preview_err(String::new(), &error, None)],
			};
		}
		let input = raw.map_or("", |input| {
			if streaming {
				input.rfind('\n').map_or("", |end| &input[..=end])
			} else {
				input
			}
		});
		let sections = match parse::split_sloppy_sections_for_preview(input, streaming) {
			Ok(sections) => sections,
			Err(error) => return vec![preview_err(String::new(), &error, None)],
		};
		if sections.is_empty() {
			let missing = !streaming
				&& raw.is_some_and(|text| {
					!text.trim().is_empty() && split_sloppy_sections(text).is_ok_and(|s| s.is_empty())
				});
			return if missing {
				vec![PreviewFile { error: Some(MISSING_TARGET.to_owned()), ..PreviewFile::default() }]
			} else {
				Vec::new()
			};
		}
		let last = sections.len() - 1;
		sections
			.into_iter()
			.enumerate()
			.filter_map(|(index, section)| {
				// Only the last section can still stream; the next header closes
				// earlier ones.
				let streaming = streaming && index == last;
				let read = match files.read(&section.path) {
					Ok(read) => read,
					Err(_) if streaming => return None,
					Err(error) => return Some(preview_err(section.path, &error, None)),
				};
				let mut notes = Vec::new();
				let pass = if streaming {
					ApplyPass::Streaming
				} else {
					ApplyPass::Preview
				};
				let ctx = ApplyContext {
					path: &read.resolved.display,
					notes: &mut notes,
					store,
					canonical: &read.canonical,
					pass,
				};
				match apply_sloppy(&read.text, &section.body, ctx) {
					Ok(Applied::Changed { text: after, .. }) => {
						Some(preview_update(&read, &after, streaming))
					},
					Ok(Applied::Unchanged(_)) | Err(_) if streaming => None,
					Ok(Applied::Unchanged(error)) | Err(error) => {
						Some(preview_err(read.resolved.display.clone(), &error, Some(FileOp::Update)))
					},
				}
			})
			.collect()
	}

	fn stage(
		&self,
		args: &ArgSnapshot,
		files: &mut dyn FileSource,
		store: &EditStore,
	) -> Result<Vec<StagedFile>, EditError> {
		let _ = (self.allow_fuzzy, self.fuzzy_threshold);
		let input = args.input.as_deref().unwrap_or_default();
		if let Some(result) = update_patch::parse(input) {
			return update_patch::map_files(&result?, files, stage_update);
		}
		let sections = split_sloppy_sections(input)?;
		if sections.is_empty() {
			return Err(EditError::parse(MISSING_TARGET));
		}
		let multi_file = sections.len() > 1;
		let mut staged = Vec::with_capacity(sections.len());
		let mut unchanged = Vec::new();
		for section in sections {
			let read = files.read(&section.path).map_err(|error| {
				// Keep unresolved internal URLs typed so the host can resolve and
				// retry.
				if multi_file && !matches!(error, EditError::UnresolvedUrl(_)) {
					EditError::InFile { path: section.path.clone(), source: Box::new(error) }
				} else {
					error
				}
			})?;
			let mut notes = Vec::new();
			let ctx = ApplyContext {
				path: &read.resolved.display,
				notes: &mut notes,
				store,
				canonical: &read.canonical,
				pass: ApplyPass::Stage,
			};
			// In a multi-file payload a parse failure rejects only that file.
			let applied = if multi_file {
				apply_section(&read.text, &section.body, ctx)
			} else {
				apply_sloppy(&read.text, &section.body, ctx)?
			};
			let mut file = match applied {
				Applied::Changed { text, rejected } => {
					let mut file = stage_update(&read, text)?;
					file.after_preview = notes;
					file
						.after_preview
						.extend(rejected.map(|e| format!("{PARTIAL_NOTICE}\n{e}")));
					file
				},
				Applied::Unchanged(error) => {
					let mut file = staged_file(&read, FileOp::Noop);
					file.after.clone_from(&read.text);
					file
						.after_preview
						.push(format!("{PARTIAL_NOTICE}\n{error}"));
					unchanged.push(if multi_file {
						remessage(error, |msg| format!("[{}]: {msg}", read.resolved.display))
					} else {
						error
					});
					file
				},
			};
			file.warnings = section.warnings;
			staged.push(file);
		}
		let changed = staged.iter().any(|file| file.op != FileOp::Noop);
		match join_failures(unchanged) {
			Some(error) if !changed => Err(error),
			_ => Ok(staged),
		}
	}

	fn inspect(&self, args: &ArgSnapshot) -> Inspection {
		let input = args.input.as_deref().unwrap_or_default();
		if let Some(result) = update_patch::parse(input) {
			return update_patch::inspect(input, result);
		}
		let Ok(sections) = parse::all_sections(input, false) else {
			return Inspection { paths: parse::declared_paths(input), ..Inspection::default() };
		};
		let mut inspection = Inspection::default();
		for section in sections {
			inspection.paths.push(section.path.clone());
			if !section.body.is_empty() {
				inspection
					.entries
					.push((section.path, parse::digest_body(&section.body).to_owned()));
			}
		}
		inspection
	}
}
