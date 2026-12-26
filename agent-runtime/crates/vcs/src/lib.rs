//! In-process version control for the coding agent.
//!
//! Collapses the git and Jujutsu CLI wrappers into one Rust interface:
//! - **git** ([`git::GitRepo`]) runs primarily on gitoxide. The git binary
//!   handles credential-bound network transfers, reftable repositories,
//!   whole-worktree status/untracked walks whose resource failures must stay
//!   outside the driving process, and configured commit signing.
//! - **jj** ([`jj::JjWorkspace`]) runs on jj-lib, which shares the same
//!   gitoxide stack for its git backend. No subprocess at all.
//!
//! Discovery ([`GitRepo::discover`], [`JjWorkspace::discover`], [`detect`]) is
//! a pure filesystem walk, cheap enough to call from synchronous render paths.
//!
//! [`GitRepo::discover`]: git::GitRepo::discover
//! [`JjWorkspace::discover`]: jj::JjWorkspace::discover
#![cfg_attr(unix, feature(process_setsid))]

pub mod error;
pub mod git;
pub mod jj;
pub mod types;

use std::{
	path::{Path, PathBuf},
	sync::Arc,
};

pub use error::{Error, Result};
pub use types::*;

/// Capability points where the backends genuinely diverge. Everything else
/// on [`Repo`] is implemented by both backends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Feature {
	/// Index-relative diffs ([`DiffOptions::cached`]). Git only.
	StagedDiff,
	/// Two-revision diffs ([`DiffOptions::base`]/[`DiffOptions::head`]). Git
	/// only.
	RevDiff,
}

impl Feature {
	/// Parse the camelCase feature name used across the N-API boundary.
	pub fn parse(name: &str) -> Option<Self> {
		match name {
			"stagedDiff" => Some(Self::StagedDiff),
			"revDiff" => Some(Self::RevDiff),
			_ => None,
		}
	}
}

macro_rules! dispatch {
	($self:expr, $git:ident => $g:expr, $jj:ident => $j:expr) => {
		match $self {
			Self::Git($git) => $g,
			Self::Jj($jj) => $j,
		}
	};
}

/// A discovered repository, dispatching portable operations to its backend.
#[derive(Debug, Clone)]
pub enum Repo {
	Git(Arc<git::GitRepo>),
	Jj(Arc<jj::JjWorkspace>),
}

impl Repo {
	pub const fn kind(&self) -> VcsKind {
		dispatch!(self, _g => VcsKind::Git, _j => VcsKind::Jj)
	}

	pub fn root(&self) -> &Path {
		dispatch!(self, r => r.root(), w => w.root())
	}

	pub fn primary_root(&self) -> PathBuf {
		dispatch!(self, r => r.primary_root(), w => w.primary_root())
	}

	pub fn prefix_of(&self, dir: &Path) -> Option<String> {
		dispatch!(self, r => r.prefix_of(dir), w => git::relative_prefix(w.root(), dir))
	}

	pub const fn supports(&self, feature: Feature) -> bool {
		let _ = feature;
		matches!(self, Self::Git(_))
	}

	pub fn label(&self) -> Result<Option<String>> {
		dispatch!(self, r => r.current_branch(), w => w.working_copy_label())
	}

	pub fn status_summary(&self) -> Result<StatusSummary> {
		dispatch!(self, r => r.status_summary(), w => w.status_summary())
	}

	pub fn status_porcelain(&self, options: &StatusOptions) -> Result<String> {
		dispatch!(self, r => r.status_porcelain(options), w => w.status_porcelain(options))
	}

	pub fn diff_text(&self, options: &DiffOptions) -> Result<String> {
		match self {
			Self::Git(repo) => repo.diff_text(options),
			Self::Jj(ws) => {
				require_jj_diff_options(options)?;
				// jj-lib diff rendering has no byte budget; refuse instead of
				// ignoring.
				if options.max_bytes.is_some() {
					return Err(Error::Unsupported {
						operation: "diffMaxBytes",
						backend:   VcsKind::Jj,
					});
				}
				ws.diff_text(&options.files, true)
			},
		}
	}

	pub fn changed_files(&self, options: &DiffOptions) -> Result<Vec<String>> {
		match self {
			Self::Git(repo) => repo.changed_files(options),
			Self::Jj(ws) => {
				require_jj_diff_options(options)?;
				ws.changed_files(&options.files, true)
			},
		}
	}

	pub fn numstat(&self, options: &DiffOptions) -> Result<Vec<NumstatEntry>> {
		match self {
			Self::Git(repo) => repo.numstat(options),
			Self::Jj(ws) => {
				require_jj_diff_options(options)?;
				ws.numstat(&options.files)
			},
		}
	}

	pub fn uncommitted_diff(&self, files: &[String]) -> Result<String> {
		match self {
			Self::Git(repo) => {
				if repo.head_sha()?.is_none() {
					let f = files.to_vec();
					let u = repo.diff_text(&DiffOptions { files: f.clone(), ..Default::default() })?;
					let s =
						repo.diff_text(&DiffOptions { cached: true, files: f, ..Default::default() })?;
					Ok(git::join_patches(&[u, s]))
				} else {
					repo.diff_text(&DiffOptions {
						base: Some("HEAD".into()),
						files: files.to_vec(),
						..Default::default()
					})
				}
			},
			Self::Jj(ws) => ws.diff_text(files, true),
		}
	}

	pub fn log_onelines(&self, count: usize) -> Result<Vec<String>> {
		dispatch!(self, r => r.log_onelines(count), w => w.log_onelines(count))
	}

	pub fn commit_details(&self, rev: &str) -> Result<CommitDetails> {
		dispatch!(self, r => r.commit_details(rev), w => w.commit_details(rev))
	}

	pub fn ls_files(&self, others: bool, exclude_standard: bool) -> Result<Vec<String>> {
		dispatch!(self, r => r.ls_files(others, exclude_standard), w => w.ls_files(others))
	}

	pub const fn as_git(&self) -> Option<&Arc<git::GitRepo>> {
		dispatch!(self, r => Some(r), _w => None)
	}

	pub const fn as_jj(&self) -> Option<&Arc<jj::JjWorkspace>> {
		dispatch!(self, _r => None, w => Some(w))
	}
}

/// Options rejected on every Jujutsu operation: staged diffs and revision
/// ranges have no jj-lib equivalent this backend implements. `max_bytes` is
/// deliberately excluded — it only constrains rendering, so `diff_text`
/// checks it itself and `changed_files`/`numstat` (non-rendering, sharing
/// this validator) must not reject a `DiffOptions` that merely happens to
/// carry a cap meant for a sibling `diff_text` call.
const fn require_jj_diff_options(options: &DiffOptions) -> Result<()> {
	if options.cached {
		return Err(Error::Unsupported { operation: "stagedDiff", backend: VcsKind::Jj });
	}
	if options.base.is_some() || options.head.is_some() {
		return Err(Error::Unsupported { operation: "revDiff", backend: VcsKind::Jj });
	}
	Ok(())
}

/// Detect which VCS owns `dir`.
///
/// Both lookups walk upward; the deeper root wins because it is the tree the
/// user actually works in.
///
/// Colocated jj-git workspaces (same root) resolve to [`Repo::Git`] — git
/// automation is safe there. Returns `Ok(None)` for directories backed by
/// neither tool.
pub fn detect(dir: &Path) -> Result<Option<Repo>> {
	let jj = jj::JjWorkspace::discover(dir)?;
	let Some(jj) = jj else {
		return Ok(git::GitRepo::discover(dir)?.map(|repo| Repo::Git(Arc::new(repo))));
	};
	match git::GitRepo::discover(dir)? {
		Some(repo) if !is_strict_descendant(jj.root(), repo.root()) => {
			Ok(Some(Repo::Git(Arc::new(repo))))
		},
		_ => Ok(Some(Repo::Jj(Arc::new(jj)))),
	}
}

/// Detect which VCS should present `dir` in the status line and footer.
///
/// Same as [`detect`], except equal-root jj+git ties prefer Jujutsu:
/// colocated workspaces resolve to [`Repo::Jj`]. A strictly deeper nested
/// git checkout still wins (it is the tree the user works in), and
/// [`is_pure_jj`] keeps using [`detect`], so git-mutating automation policy
/// is unchanged. Existing [`Repo`] dispatch serves both detectors without a
/// colocated variant: presentation reads the label through the returned
/// backend (status counts stay on the operational handle), while automation
/// keeps the [`detect`] result.
pub fn detect_for_display(dir: &Path) -> Result<Option<Repo>> {
	let jj = jj::JjWorkspace::discover(dir)?;
	let Some(jj) = jj else {
		return Ok(git::GitRepo::discover(dir)?.map(|repo| Repo::Git(Arc::new(repo))));
	};
	match git::GitRepo::discover(dir)? {
		Some(repo) if is_strict_descendant(repo.root(), jj.root()) => {
			Ok(Some(Repo::Git(Arc::new(repo))))
		},
		_ => Ok(Some(Repo::Jj(Arc::new(jj)))),
	}
}

/// Detect a "pure" Jujutsu workspace — one where git-mutating automation has
/// no safe target because jj is the nearest (or only) VCS ancestor.
///
/// Colocated
/// workspaces and git checkouts nested under a jj tree return `false`.
pub fn is_pure_jj(dir: &Path) -> Result<bool> {
	Ok(matches!(detect(dir)?, Some(Repo::Jj(_))))
}

/// Whether `child` is a strict descendant of `ancestor` (equal paths are not).
/// Both must be absolute; the comparison is lexical.
fn is_strict_descendant(child: &Path, ancestor: &Path) -> bool {
	child != ancestor && child.starts_with(ancestor)
}
#[cfg(test)]
mod tests {
	use std::{fs, path::Path, process::Command};

	use super::*;

	// Diff oracles pass `--no-ext-diff`: a developer's `diff.external` (e.g.
	// difftastic) would otherwise replace git's patch with its own output.
	fn run_git(root: &Path, args: &[&str]) -> String {
		let output = Command::new("git")
			.current_dir(root)
			.args(args)
			.output()
			.unwrap();
		assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
		String::from_utf8(output.stdout).unwrap()
	}

	fn init_git(root: &Path) {
		run_git(root, &["init", "-q"]);
		run_git(root, &["config", "user.name", "VCS Test"]);
		run_git(root, &["config", "user.email", "vcs@example.com"]);
	}

	#[test]
	fn repo_reports_backend_capabilities() {
		let git_dir = tempfile::tempdir().unwrap();
		init_git(git_dir.path());
		let git = detect(git_dir.path()).unwrap().unwrap();
		assert!(git.supports(Feature::StagedDiff));
		assert!(git.supports(Feature::RevDiff));

		let jj_dir = tempfile::tempdir().unwrap();
		fs::create_dir_all(jj_dir.path().join(".jj/repo")).unwrap();
		let jj = detect(jj_dir.path()).unwrap().unwrap();
		assert!(!jj.supports(Feature::StagedDiff));
		assert!(!jj.supports(Feature::RevDiff));
	}

	#[test]
	fn jj_rejects_git_only_diff_options() {
		let temp = tempfile::tempdir().unwrap();
		fs::create_dir_all(temp.path().join(".jj/repo")).unwrap();
		let repo = detect(temp.path()).unwrap().unwrap();

		let staged = repo
			.diff_text(&DiffOptions { cached: true, ..DiffOptions::default() })
			.unwrap_err();
		assert_eq!(staged.kind(), "Unsupported");
		assert!(matches!(staged, Error::Unsupported {
			operation: "stagedDiff",
			backend:   VcsKind::Jj,
		}));

		let revision = repo
			.diff_text(&DiffOptions { base: Some("main".to_owned()), ..DiffOptions::default() })
			.unwrap_err();
		assert_eq!(revision.kind(), "Unsupported");
		assert!(matches!(revision, Error::Unsupported {
			operation: "revDiff",
			backend:   VcsKind::Jj,
		}));

		let capped = repo
			.diff_text(&DiffOptions { max_bytes: Some(1), ..DiffOptions::default() })
			.unwrap_err();
		assert_eq!(capped.kind(), "Unsupported");
		assert!(matches!(capped, Error::Unsupported {
			operation: "diffMaxBytes",
			backend:   VcsKind::Jj,
		}));
	}

	#[test]
	fn git_uncommitted_diff_matches_head_with_staged_and_unstaged_changes() {
		let temp = tempfile::tempdir().unwrap();
		init_git(temp.path());
		fs::write(temp.path().join("tracked.txt"), "base\n").unwrap();
		run_git(temp.path(), &["add", "tracked.txt"]);
		run_git(temp.path(), &["commit", "-q", "-m", "base"]);

		fs::write(temp.path().join("tracked.txt"), "base\nunstaged\n").unwrap();
		fs::write(temp.path().join("staged.txt"), "staged\n").unwrap();
		run_git(temp.path(), &["add", "staged.txt"]);

		let expected = run_git(temp.path(), &["diff", "--no-ext-diff", "HEAD"]);
		let actual = detect(temp.path())
			.unwrap()
			.unwrap()
			.uncommitted_diff(&[])
			.unwrap();

		assert_eq!(actual, expected);
	}

	#[test]
	fn display_prefers_jj_on_equal_root_ties() {
		let temp = tempfile::tempdir().unwrap();
		init_git(temp.path());
		fs::create_dir_all(temp.path().join(".jj/repo")).unwrap();
		assert!(matches!(detect(temp.path()).unwrap(), Some(Repo::Git(_))));
		assert!(matches!(detect_for_display(temp.path()).unwrap(), Some(Repo::Jj(_))));
	}

	#[test]
	fn display_matches_detect_for_pure_and_nested_roots() {
		// Pure git.
		let git_dir = tempfile::tempdir().unwrap();
		init_git(git_dir.path());
		assert!(matches!(detect(git_dir.path()).unwrap(), Some(Repo::Git(_))));
		assert!(matches!(detect_for_display(git_dir.path()).unwrap(), Some(Repo::Git(_))));

		// Pure jj.
		let jj_dir = tempfile::tempdir().unwrap();
		fs::create_dir_all(jj_dir.path().join(".jj/repo")).unwrap();
		assert!(matches!(detect(jj_dir.path()).unwrap(), Some(Repo::Jj(_))));
		assert!(matches!(detect_for_display(jj_dir.path()).unwrap(), Some(Repo::Jj(_))));

		// Nested git checkout under an outer jj workspace: the strictly
		// deeper git root still wins in both detectors.
		let outer = tempfile::tempdir().unwrap();
		fs::create_dir_all(outer.path().join(".jj/repo")).unwrap();
		let inner = outer.path().join("sub");
		fs::create_dir_all(&inner).unwrap();
		init_git(&inner);
		assert!(matches!(detect(&inner).unwrap(), Some(Repo::Git(_))));
		assert!(matches!(detect_for_display(&inner).unwrap(), Some(Repo::Git(_))));

		// Jj nested inside an unrelated git checkout: the deeper root wins
		// in both detectors.
		let git_outer = tempfile::tempdir().unwrap();
		init_git(git_outer.path());
		let jj_inner = git_outer.path().join("sub");
		fs::create_dir_all(jj_inner.join(".jj/repo")).unwrap();
		assert!(matches!(detect(&jj_inner).unwrap(), Some(Repo::Jj(_))));
		assert!(matches!(detect_for_display(&jj_inner).unwrap(), Some(Repo::Jj(_))));
	}

	#[test]
	fn git_uncommitted_diff_matches_both_unborn_head_comparisons() {
		let temp = tempfile::tempdir().unwrap();
		init_git(temp.path());
		fs::write(temp.path().join("new.txt"), "staged\n").unwrap();
		run_git(temp.path(), &["add", "new.txt"]);
		fs::write(temp.path().join("new.txt"), "staged\nunstaged\n").unwrap();

		let expected = git::join_patches(&[
			run_git(temp.path(), &["diff", "--no-ext-diff"]),
			run_git(temp.path(), &["diff", "--no-ext-diff", "--cached"]),
		]);
		let actual = detect(temp.path())
			.unwrap()
			.unwrap()
			.uncommitted_diff(&[])
			.unwrap();
		assert_eq!(actual, expected);
	}
}
