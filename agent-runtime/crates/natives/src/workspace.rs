//! Workspace discovery for startup context.
//!
//! Walks a project tree once in parallel and returns the bounded entries needed
//! to render the workspace tree plus directory-scoped AGENTS.md files.
//! AGENTS.md files are read from each traversed directory's listing with ignore
//! rules waived for that name, so a file-level gitignore rule cannot hide them,
//! while ignored directories are still pruned by the walk.

use std::{
	path::{Path, PathBuf},
	sync::Arc,
};

use napi::bindgen_prelude::*;
use napi_derive::napi;
use parking_lot::Mutex;

use crate::{
	glob::{FileType, GlobMatch, js_bool, js_str, set_prop, write_glob_matches},
	task,
};

const AGENTS_MD_FILENAME: &str = "AGENTS.md";
const AGENTS_MD_MIN_DEPTH: usize = 1;
const AGENTS_MD_MAX_DEPTH: usize = 4;
const AGENTS_MD_LIMIT: usize = 200;
const MAX_ENTRIES: usize = 100_000;

/// Directory names pruned during traversal unless `pruneExcludedDirs` is false.
const fn is_excluded_dir_name(name: &[u8]) -> bool {
	matches!(
		name,
		b"node_modules"
			| b".git"
			| b".next"
			| b"dist"
			| b"build"
			| b"target"
			| b".venv"
			| b".cache"
			| b".turbo"
			| b".parcel-cache"
			| b"coverage"
	)
}

/// Input options for `listWorkspace`, the single-pass workspace startup scan.
#[napi(object)]
pub struct ListWorkspaceOptions<'env> {
	/// Directory to scan.
	pub path:                    String,
	/// Maximum depth for returned tree entries. Root children are depth 1.
	pub max_depth:               u32,
	/// Include hidden files and directories. Default: false.
	pub hidden:                  Option<bool>,
	/// Respect .gitignore files. Default: true.
	pub gitignore:               Option<bool>,
	/// Prune dependency, VCS, build-output, and cache directory names
	/// (`node_modules`, `.git`, `dist`, `target`, …); `false` lists them too.
	/// Hidden entries still require `hidden: true`; ignored entries require
	/// `gitignore: false`. Default: true.
	pub prune_excluded_dirs:     Option<bool>,
	/// Also surface AGENTS.md files in directories at depth 1..=4, even when
	/// gitignore would otherwise hide the file. Walks deeper than `maxDepth`
	/// to find them. Default: false.
	pub collect_agents_md:       Option<bool>,
	/// Report unreadable directories instead of silently skipping them: an
	/// unreadable root fails the scan, and unreadable subdirectories are
	/// returned in `unreadableDirectories` while the walk continues. Default:
	/// false (startup discovery stays best-effort).
	pub report_directory_errors: Option<bool>,
	/// Timeout in milliseconds for the operation.
	pub timeout_ms:              Option<u32>,
	/// Abort signal for cancelling the operation.
	pub signal:                  Option<Unknown<'env>>,
}

/// Result payload returned by a workspace scan.
#[napi(object, object_from_js = false, object_to_js = false)]
pub struct ListWorkspaceResult {
	/// Entries within `maxDepth`, with mtime and regular-file size metadata.
	pub entries:                Vec<GlobMatch>,
	/// Directory-scoped AGENTS.md files within depth 1..=4 (capped at 200).
	/// Always empty when `collectAgentsMd` is false.
	pub agents_md_files:        Vec<String>,
	/// True when any output cap was hit.
	pub truncated:              bool,
	/// Subdirectories whose contents could not be listed. Always empty unless
	/// `reportDirectoryErrors` is set.
	pub unreadable_directories: Vec<WorkspaceDirectoryError>,
}

impl ToNapiValue for ListWorkspaceResult {
	unsafe fn to_napi_value(env: sys::napi_env, val: Self) -> Result<sys::napi_value> {
		// SAFETY: `ToNapiValue::to_napi_value` is called with a valid active
		// `env`; every created handle lives in `env`'s current handle scope.
		unsafe {
			let mut obj = std::ptr::null_mut();
			napi::check_status!(
				sys::napi_create_object(env, &mut obj),
				"Failed to create ListWorkspaceResult"
			)?;
			set_prop(env, obj, js_str(env, "entries")?, write_glob_matches(env, &val.entries)?)?;
			let mut agents = std::ptr::null_mut();
			napi::check_status!(
				sys::napi_create_array_with_length(env, val.agents_md_files.len(), &mut agents),
				"Failed to create agentsMdFiles array"
			)?;
			for (i, path) in val.agents_md_files.iter().enumerate() {
				napi::check_status!(
					sys::napi_set_element(env, agents, i as u32, js_str(env, path)?),
					"Failed to set agentsMdFiles element"
				)?;
			}
			set_prop(env, obj, js_str(env, "agentsMdFiles")?, agents)?;
			set_prop(env, obj, js_str(env, "truncated")?, js_bool(env, val.truncated)?)?;
			let errs = ToNapiValue::to_napi_value(env, val.unreadable_directories)?;
			set_prop(env, obj, js_str(env, "unreadableDirectories")?, errs)?;
			Ok(obj)
		}
	}
}

/// A subdirectory the scan could not list.
#[napi(object)]
pub struct WorkspaceDirectoryError {
	/// Forward-slash path relative to the scan root.
	pub path:    String,
	/// Platform error, e.g. `Permission denied (os error 13)`.
	pub message: String,
}

struct WorkspaceConfig {
	root:                    PathBuf,
	max_depth:               usize,
	walk_max_depth:          usize,
	include_hidden:          bool,
	use_gitignore:           bool,
	prune_excluded_dirs:     bool,
	collect_agents_md:       bool,
	report_directory_errors: bool,
}

#[derive(Default)]
struct WorkspaceResults {
	entries:         Vec<GlobMatch>,
	agents_md_files: Vec<String>,
	truncated:       bool,
}

impl WorkspaceResults {
	fn finalize(&mut self) {
		self.entries.sort_unstable_by(|a, b| a.path.cmp(&b.path));
		self.entries.dedup_by(|a, b| a.path == b.path);
		if self.entries.len() > MAX_ENTRIES {
			self.entries.truncate(MAX_ENTRIES);
			self.truncated = true;
		}
		self.agents_md_files.sort_unstable();
		self.agents_md_files.dedup();
		if self.agents_md_files.len() > AGENTS_MD_LIMIT {
			self.agents_md_files.truncate(AGENTS_MD_LIMIT);
			self.truncated = true;
		}
	}
}

fn workspace_walk_options(config: &WorkspaceConfig) -> lina_agent_runtime_xfs::walk::Options {
	lina_agent_runtime_xfs::walk::Options {
		hidden: config.include_hidden,
		gitignore: config.use_gitignore,
		skip_git: config.prune_excluded_dirs,
		skip_node_modules: config.prune_excluded_dirs,
		follow_links: false,
		detail: lina_agent_runtime_xfs::Detail::Full,
		// Entries past `max_depth` are walked only to find AGENTS.md, so they
		// need names, not per-entry metadata syscalls.
		detail_max_depth: Some(config.max_depth),
		// File-level ignore rules must not hide AGENTS.md.
		unignored_name: config.collect_agents_md.then_some(AGENTS_MD_FILENAME),
		max_depth: Some(config.walk_max_depth),
		..Default::default()
	}
}

fn is_file_or_file_symlink(path: &Path, file_type: FileType) -> bool {
	match file_type {
		FileType::File => true,
		FileType::Symlink => std::fs::metadata(path).is_ok_and(|metadata| metadata.is_file()),
		FileType::Dir => false,
	}
}

/// Probe `<directory>/AGENTS.md` for a directory at the walk depth limit, whose
/// listing the walker never reads.
fn probe_agents_md_at_walk_limit(
	directory: &Path,
	relative: &[u8],
	directory_depth: usize,
	agents: &Mutex<Vec<String>>,
) {
	if !(AGENTS_MD_MIN_DEPTH..=AGENTS_MD_MAX_DEPTH).contains(&directory_depth) {
		return;
	}
	let candidate = directory.join(AGENTS_MD_FILENAME);
	if std::fs::metadata(&candidate).is_ok_and(|metadata| metadata.is_file()) {
		let rel = String::from_utf8_lossy(relative);
		agents.lock().push(format!("{rel}/{AGENTS_MD_FILENAME}"));
	}
}

async fn run_list_workspace(
	fs: &lina_agent_runtime_vfs::Fs,
	config: WorkspaceConfig,
) -> Result<ListWorkspaceResult> {
	if config.walk_max_depth == 0 {
		return Ok(ListWorkspaceResult {
			entries:                Vec::new(),
			agents_md_files:        Vec::new(),
			truncated:              false,
			unreadable_directories: Vec::new(),
		});
	}
	let layer = lina_agent_runtime_xfs::Fs::new(fs, &config.root);
	let wopts = workspace_walk_options(&config);
	let agents = Arc::new(Mutex::new(Vec::<String>::new()));
	let agents_collector = Arc::clone(&agents);
	let prune_excluded_dirs = config.prune_excluded_dirs;
	let collect_agents_md = config.collect_agents_md;
	let max_depth = config.max_depth;
	let walk_max_depth = config.walk_max_depth;

	let collection = lina_agent_runtime_xfs::walk::collect(
		&layer,
		&config.root,
		&wopts,
		false,
		move |worker, entry| {
			let name = entry.name();
			if name == b".DS_Store" {
				return lina_agent_runtime_xfs::walk::Action::SkipDir;
			}
			let file_type = entry.file_type;
			if prune_excluded_dirs
				&& file_type == lina_agent_runtime_xfs::FileType::Dir
				&& is_excluded_dir_name(name)
			{
				return lina_agent_runtime_xfs::walk::Action::SkipDir;
			}
			if file_type == lina_agent_runtime_xfs::FileType::Dir {
				if collect_agents_md && entry.depth == walk_max_depth {
					probe_agents_md_at_walk_limit(
						worker.abs(entry),
						entry.path,
						entry.depth,
						&agents_collector,
					);
				}
			} else if collect_agents_md
				&& name == AGENTS_MD_FILENAME.as_bytes()
				// AGENTS.md directory depth: root AGENTS.md is depth 0, child dir
				// AGENTS.md is depth 1, and so on. Only depths 1..=4 are surfaced.
				&& (AGENTS_MD_MIN_DEPTH..=AGENTS_MD_MAX_DEPTH).contains(&(entry.depth - 1))
				&& is_file_or_file_symlink(worker.abs(entry), FileType::from(file_type))
			{
				agents_collector
					.lock()
					.push(entry.path_lossy().into_owned());
			}
			if entry.depth <= max_depth {
				lina_agent_runtime_xfs::walk::Action::Continue
			} else {
				lina_agent_runtime_xfs::walk::Action::Skip
			}
		},
	)
	.await
	.map_err(task::walk_failure)?;

	let unreadable_directories = if config.report_directory_errors {
		let mut errors = Vec::with_capacity(collection.errors().len());
		for error in collection.errors() {
			let relative = error
				.path
				.strip_prefix(&config.root)
				.map_or_else(|_| error.path.to_string_lossy(), Path::to_string_lossy)
				.replace('\\', "/");
			if relative.is_empty() {
				return Err(Error::from_reason(format!(
					"Native directory scan failed for {}: {}",
					error.path.display(),
					error.error
				)));
			}
			errors
				.push(WorkspaceDirectoryError { path: relative, message: error.error.to_string() });
		}
		errors
	} else {
		Vec::new()
	};

	let mut results = WorkspaceResults {
		entries:         collection
			.iter()
			.map(|entry| GlobMatch {
				path:      entry.path_lossy().into_owned(),
				file_type: FileType::from(entry.file_type),
				mtime:     entry.mtime.map(GlobMatch::millis),
				size:      entry.size.map(|size| size as f64),
			})
			.collect(),
		agents_md_files: std::mem::take(&mut *agents.lock()),
		truncated:       false,
	};
	results.finalize();

	Ok(ListWorkspaceResult {
		entries: results.entries,
		agents_md_files: results.agents_md_files,
		truncated: results.truncated,
		unreadable_directories,
	})
}

/// Walk the workspace once and return tree entries plus AGENTS.md candidates.
///
/// File-level ignore rules for AGENTS.md are bypassed by checking each
/// traversed directory directly when `collectAgentsMd` is enabled, but ignored
/// directories are still pruned by the walk and are not searched.
#[napi(js_name = "listWorkspace")]
pub fn list_workspace<'env>(
	env: &'env Env,
	options: ListWorkspaceOptions<'_>,
) -> Result<PromiseRaw<'env, ListWorkspaceResult>> {
	let ListWorkspaceOptions {
		path,
		max_depth,
		hidden,
		gitignore,
		prune_excluded_dirs,
		collect_agents_md,
		report_directory_errors,
		timeout_ms,
		signal,
	} = options;

	let ct = task::CancelToken::new(timeout_ms, signal);
	task::filesystem_future(
		env,
		"listWorkspace",
		ct,
		lina_agent_runtime_vfs::Fs::native(),
		move |fs| async move {
			let max_depth = max_depth as usize;
			let collect_agents_md = collect_agents_md.unwrap_or(false);
			let report_directory_errors = report_directory_errors.unwrap_or(false);
			let walk_max_depth = if collect_agents_md {
				max_depth.max(AGENTS_MD_MAX_DEPTH)
			} else if report_directory_errors {
				// A depth-0 walk never opens the root, so an unreadable root would
				// resolve empty. Walk one level so its listing error surfaces; the
				// returned entries stay bounded by `max_depth`.
				max_depth.max(1)
			} else {
				max_depth
			};
			let root = lina_agent_runtime_xfs::fs::resolve_dir(&fs, Path::new(&path))
				.await
				.map_err(task::walk_failure)?;
			run_list_workspace(&fs, WorkspaceConfig {
				root,
				max_depth,
				walk_max_depth,
				include_hidden: hidden.unwrap_or(false),
				use_gitignore: gitignore.unwrap_or(true),
				prune_excluded_dirs: prune_excluded_dirs.unwrap_or(true),
				collect_agents_md,
				report_directory_errors,
			})
			.await
		},
	)
}

#[cfg(test)]
mod tests {
	use super::*;

	fn file(path: String) -> GlobMatch {
		GlobMatch { path, file_type: FileType::File, mtime: None, size: None }
	}

	#[test]
	fn workspace_entry_cap_deduplicates_and_keeps_late_lexical_winners() {
		let mut results = WorkspaceResults::default();
		for index in (1..=MAX_ENTRIES).rev() {
			let path = format!("{index:06}");
			results.entries.push(file(path.clone()));
			results.entries.push(file(path));
		}
		results.finalize();
		assert!(!results.truncated);
		results.entries.push(file("000000".to_owned()));
		results.finalize();
		assert!(results.truncated);
		assert_eq!(results.entries.len(), MAX_ENTRIES);
		assert_eq!(results.entries.first().unwrap().path, "000000");
		assert_eq!(results.entries.last().unwrap().path, "099999");
		results.entries.push(file("zzzzzz".to_owned()));
		results.finalize();
		assert_eq!(results.entries.len(), MAX_ENTRIES);
		assert_eq!(results.entries.last().unwrap().path, "099999");
	}

	#[test]
	fn workspace_agents_cap_deduplicates_and_keeps_late_lexical_winners() {
		let mut results = WorkspaceResults::default();
		for index in (1..=AGENTS_MD_LIMIT).rev() {
			let path = format!("{index:03}/AGENTS.md");
			results.agents_md_files.push(path.clone());
			results.agents_md_files.push(path);
		}
		results.finalize();
		assert!(!results.truncated);
		results.agents_md_files.push("000/AGENTS.md".to_owned());
		results.finalize();
		assert!(results.truncated);
		assert_eq!(results.agents_md_files.len(), AGENTS_MD_LIMIT);
		assert_eq!(results.agents_md_files.first().unwrap(), "000/AGENTS.md");
		assert_eq!(results.agents_md_files.last().unwrap(), "199/AGENTS.md");
	}
}
