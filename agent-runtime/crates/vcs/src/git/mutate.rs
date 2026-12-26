//! In-process local Git mutations.

use std::{
	borrow::Cow,
	collections::{BTreeMap, BTreeSet, HashSet},
	ffi::{OsStr, OsString},
	fs,
	io::{self, ErrorKind, Read, Write},
	path::{Path, PathBuf},
	process::{Command, Stdio},
	sync::{
		OnceLock,
		atomic::{AtomicBool, AtomicU64, Ordering},
	},
	time::{Duration, SystemTime, UNIX_EPOCH},
};

use gix::{
	bstr::{BStr, BString, ByteSlice},
	dir::{
		entry::{Kind as DirKind, Status as DirStatus},
		walk::{EmissionMode, ForDeletionMode},
	},
	hash::ObjectId,
	index::{
		File as IndexFile, State as IndexState,
		entry::{Flags, Mode, Stage, Stat},
		fs::Metadata as IndexMeta,
		write::{Extensions, Options as WriteOpts},
	},
	objs::tree::{Entry as TreeEntry, EntryKind, EntryMode},
	refs::{
		Target,
		transaction::{Change, LogChange, PreviousValue, RefEdit, RefLog},
	},
	status::{
		UntrackedFiles,
		index_worktree::{Item as IwItem, RewriteSource},
	},
};

use super::{
	GitRepo,
	filter::WorktreeFilter,
	normalize_path,
	open::{
		load_index_at, load_index_or_empty, load_index_or_head, status_with_fresh_index,
		status_with_index,
	},
	path_matches,
	read::literal_pathspec,
};
use crate::{
	error::{Error, Result, be},
	types::{
		CleanOptions, CommitAuthor, CommitOptions, DetachGitDirResult, ResetMode, RestoreOptions,
		WorktreeAddOptions, WorktreeAddResult, WorktreeClone,
	},
};

const INDEX_WRITE: WriteOpts = WriteOpts { extensions: Extensions::None, skip_hash: false };
/// Hook env overlay for session commits (`OMPCODE`/`CLAUDECODE` match
/// `buildSpawnEnv` in `procmgr.ts`).
const SESSION_HOOK_ENV: [(&str, &str); 3] =
	[("GIT_EDITOR", ":"), ("OMPCODE", "1"), ("CLAUDECODE", "1")];

pub(super) struct InvalidateOnDrop<'a>(pub(super) &'a GitRepo);
impl Drop for InvalidateOnDrop<'_> {
	fn drop(&mut self) {
		self.0.invalidate_cache();
	}
}

fn now_unix() -> Duration {
	SystemTime::now()
		.duration_since(UNIX_EPOCH)
		.unwrap_or_default()
}
fn commit_head_label(head: Option<ObjectId>) -> String {
	head.map_or_else(|| "(unborn)".into(), |id| id.to_hex().to_string())
}
fn is_not_found<T>(r: &io::Result<T>) -> bool {
	matches!(r, Err(e) if e.kind() == ErrorKind::NotFound)
}
fn canonical_or_norm(p: &Path) -> PathBuf {
	fs::canonicalize(p).unwrap_or_else(|_| normalize_path(p))
}
fn ensure_parent(p: &Path) -> Result<()> {
	if let Some(d) = p.parent() {
		fs::create_dir_all(d)?;
	}
	Ok(())
}
fn git_metadata_path(p: &Path) -> Cow<'_, str> {
	let s = p.to_string_lossy();
	if cfg!(windows) {
		Cow::Owned(s.replace('\\', "/"))
	} else {
		s
	}
}

fn ref_update_edit(
	name: &str,
	id: ObjectId,
	expected: PreviousValue,
	message: &str,
	force_create_reflog: bool,
	deref: bool,
	op: &'static str,
) -> Result<RefEdit> {
	let log = LogChange { mode: RefLog::AndReference, force_create_reflog, message: message.into() };
	Ok(RefEdit {
		change: Change::Update { log, expected, new: Target::Object(id) },
		name: name.try_into().map_err(be(op))?,
		deref,
	})
}

/// Apply a ref update, synthesizing a committer when none is configured (only
/// `git commit` requires one).
pub(crate) fn update_reference(
	repo: &gix::Repository,
	op: &'static str,
	name: &str,
	id: ObjectId,
	expected: PreviousValue,
	message: &str,
	force_create_reflog: bool,
) -> Result<()> {
	let edit = ref_update_edit(name, id, expected, message, force_create_reflog, false, op)?;
	let now;
	let committer = if let Some(sig) = repo.committer().transpose().map_err(be(op))? {
		sig
	} else {
		now = format!("{} +0000", now_unix().as_secs());
		gix::actor::SignatureRef { name: "omp".into(), email: "omp@localhost".into(), time: &now }
	};
	repo
		.edit_references_as(Some(edit), Some(committer))
		.map_err(be(op))?;
	Ok(())
}

/// Translate a lost HEAD CAS into [`Error::HeadMoved`]; leave locks/IO/name
/// errors as backend errors.
fn head_moved_at_commit(expected: Option<ObjectId>, err: &gix::Error) -> Option<Error> {
	use gix::refs::file::transaction::prepare::{MustNotExist, ReferenceOutOfDate};
	let actual = if let Some(ReferenceOutOfDate { actual, .. }) = err.downcast_any_ref() {
		match actual {
			Target::Object(id) => Some(id.to_hex().to_string()),
			Target::Symbolic(_) => None,
		}
	} else if let Some(MustNotExist { actual: Target::Object(id), .. }) = err.downcast_any_ref() {
		Some(id.to_hex().to_string())
	} else if err
		.classify()
		.any(|c| c.class() == gix::error::Class::NotFound && c.io_kind().is_none())
	{
		None
	} else {
		return None;
	};
	Some(Error::HeadMoved { expected: commit_head_label(expected), actual })
}

impl GitRepo {
	/// Stage worktree files, or every change when `files` is empty (`git add
	/// -A`), with filters and precompose aliasing.
	pub fn stage_files(&self, files: &[String]) -> Result<()> {
		let _inv = InvalidateOnDrop(self);
		let repo = self.gix()?;
		let mut index = load_index_or_head(&repo, "git add")?;
		// Whole seconds before stat'ing so same-second files drop their stat
		// cache.
		let staging_started = now_unix().as_secs();
		let all = files.is_empty();
		let mut requested: BTreeSet<String> = files.iter().map(|p| normalize_stage_path(p)).collect();
		if repo
			.config_snapshot()
			.boolean("core.precomposeUnicode")
			.unwrap_or(false)
		{
			requested = remap_composed_index_paths(self.root(), &index, requested);
		}
		let untracked = if all || requested.contains("") {
			self.ls_files(true, true)?
		} else {
			self.ls_files_at_paths(true, true, &requested)?
		};
		let mut selected: BTreeSet<String> = untracked.into_iter().collect();
		let matches = |p: &str| all || requested.iter().any(|w| w.is_empty() || path_matches(p, w));
		for entry in index.entries() {
			let p = entry.path(&index).to_str_lossy().into_owned();
			if matches(&p) && fs::symlink_metadata(self.root().join(&p)).is_ok() {
				selected.insert(p);
			}
		}
		index.remove_entries(|_, p, _| {
			let p = p.to_str_lossy();
			matches(&p) && !selected.contains(p.as_ref())
		});
		let (mut filter, filter_index) = repo.filter_pipeline(None).map_err(be("git add"))?;
		// Hash first, then rewrite once (per-path removal rescans the whole
		// index).
		let (mut replaced, mut staged) = (HashSet::<BString>::new(), Vec::new());
		for p in selected {
			match stage_one(self.root(), &mut filter, &filter_index, &p, staging_started)? {
				Staged::Entry(stat, id, mode) => {
					let b = BString::from(p);
					replaced.insert(b.clone());
					staged.push((b, stat, id, mode));
				},
				Staged::Removed => {
					replaced.insert(p.into());
				},
				Staged::Kept => {},
			}
		}
		index.remove_entries(|_, p, _| replaced.contains(p));
		// Drop stats as new as the old index timestamp (git smudges racy entries
		// on write).
		let racy_from = index.timestamp();
		for entry in index.entries_mut() {
			if entry.stat.is_racy(racy_from, Default::default()) {
				entry.stat = Stat::default();
			}
		}
		for (p, stat, id, mode) in staged {
			index.dangerously_push_entry(stat, id, Flags::empty(), mode, p.as_bstr());
		}
		index.sort_entries();
		index.write(INDEX_WRITE).map_err(be("git add"))
	}

	/// Reset selected index entries to HEAD while preserving the worktree.
	pub fn unstage(&self, files: &[String]) -> Result<()> {
		let _inv = InvalidateOnDrop(self);
		let repo = self.gix()?;
		let head_index = index_for_tree(&repo, head_tree(&repo)?.as_ref())?;
		let mut current = load_index_or_head(&repo, "git reset")?;
		copy_index_paths(&mut current, &head_index, files);
		current.write(INDEX_WRITE).map_err(be("git reset"))
	}

	/// Create a commit and return its id (signing via `git commit-tree -S` when
	/// `commit.gpgSign` is set).
	pub fn commit_create(&self, message: &str, options: &CommitOptions) -> Result<String> {
		let _inv = InvalidateOnDrop(self);
		self
			.commit_with_index(message, options, None)
			.map(|(id, _)| id)
	}

	/// Publish a private-index commit and reconcile the shared index with
	/// `selection`.
	pub fn commit_reconciled(
		&self,
		message: &str,
		options: &CommitOptions,
		selection: &str,
	) -> Result<(String, Vec<String>)> {
		let _inv = InvalidateOnDrop(self);
		if options.index_path.is_none() || !options.files.is_empty() {
			return Err(Error::backend(
				"git commit",
				"reconciliation requires a complete private index",
			));
		}
		self.commit_with_index(message, options, Some(selection))
	}

	fn commit_with_index(
		&self,
		message: &str,
		options: &CommitOptions,
		reconcile: Option<&str>,
	) -> Result<(String, Vec<String>)> {
		let _inv = InvalidateOnDrop(self);
		let repo = self.gix_commit()?;
		// Reject malformed `commit.gpgSign` instead of silently writing unsigned
		// commits.
		let sign = repo
			.config_snapshot()
			.try_boolean("commit.gpgSign")
			.map_err(be("git commit read commit.gpgSign"))?
			.unwrap_or(false);
		let index_path = options.index_path.as_deref();
		// Missing alternate index is a caller error, never a fallback to the
		// default index.
		let load_index = || match index_path {
			Some(p) => load_index_at(&repo, Some(p))?.ok_or_else(|| {
				Error::backend("git commit", format!("index file not found: {}", p.display()))
			}),
			None => load_index_or_head(&repo, "git commit"),
		};
		// Refuse unresolved stages before hooks and before pathspec slicing can
		// drop them.
		let mut index = load_index()?;
		reject_unmerged_index(&index, "git commit")?;
		let selected_tree = (reconcile.is_some() && !options.no_verify)
			.then(|| write_index_tree(&repo, &index))
			.transpose()?;
		if !options.no_verify {
			run_commit_hook(self, &repo, "pre-commit", &[], options)?;
			index = load_index()?;
			reject_unmerged_index(&index, "git commit")?;
		}
		let mut head = repo.head().map_err(be("git commit"))?;
		let old_commit = head
			.try_peel_to_id()
			.map_err(be("git commit"))?
			.map(|id| id.detach());
		let expected_head = options
			.expected_head
			.as_deref()
			.map(|s| {
				repo
					.rev_parse_single(s)
					.map_err(be("git commit resolve expected HEAD"))
					.map(|id| id.detach())
			})
			.transpose()?;
		if (expected_head.is_some() && old_commit != expected_head)
			|| (expected_head.is_none() && reconcile.is_some() && old_commit.is_some())
		{
			return Err(Error::HeadMoved {
				expected: commit_head_label(expected_head),
				actual:   old_commit.map(|id| id.to_hex().to_string()),
			});
		}
		let tree = if options.files.is_empty() {
			write_index_tree(&repo, &index)?
		} else {
			let base = old_commit
				.as_ref()
				.map(|id| commit_tree(&repo, id))
				.transpose()?;
			let mut partial = index_for_tree(&repo, base.as_ref())?;
			copy_index_paths(&mut partial, &index, &options.files);
			write_index_tree(&repo, &partial)?
		};
		let (parents, inherited_author) = if options.amend {
			let id = old_commit
				.ok_or_else(|| Error::backend("git commit", "cannot amend an unborn HEAD"))?;
			let commit = repo.find_commit(id).map_err(be("git commit"))?;
			(
				commit
					.parent_ids()
					.map(|id| id.detach())
					.collect::<Vec<_>>(),
				Some(
					commit
						.author()
						.map_err(be("git commit"))?
						.to_owned()
						.map_err(be("git commit"))?,
				),
			)
		} else {
			(old_commit.into_iter().collect(), None)
		};
		if !options.allow_empty {
			let unchanged = match parents.first() {
				Some(p) => commit_tree(&repo, p)? == tree,
				None => tree == repo.empty_tree().id,
			};
			if unchanged {
				return Err(Error::backend("git commit", "nothing to commit, working tree clean"));
			}
		}
		let committer = resolve_committer(&repo, "git commit")?;
		let override_author = options.author.as_ref().map(signature_for).transpose()?;
		let mut author_time = gix::date::parse::TimeBuf::default();
		let author = resolve_author(
			&repo,
			"git commit",
			override_author.as_ref().or(inherited_author.as_ref()),
			&mut author_time,
		)?;
		let git_like = options.hook_session.is_some();
		// Private per-call file so overlapping commits cannot overwrite each
		// other's message.
		let message_file = CommitMessageFile::create(&self.info().git_dir, message)?;
		let msg_arg = message_file.path.as_os_str();
		let commit_editmsg = self.info().git_dir.join("COMMIT_EDITMSG");
		let _ = fs::write(&commit_editmsg, message);
		if git_like {
			// Git runs `prepare-commit-msg` even under `--no-verify`.
			run_commit_hook(
				self,
				&repo,
				"prepare-commit-msg",
				&[msg_arg, OsStr::new("message")],
				options,
			)?;
			let _ = fs::copy(&message_file.path, &commit_editmsg);
		}
		if !options.no_verify {
			run_commit_hook(self, &repo, "commit-msg", &[msg_arg], options)?;
		}
		let mut message = fs::read_to_string(&message_file.path)
			.map_err(be("git commit read hook-edited message"))?;
		if git_like {
			// Differs from git: checks blanks only (ignores sign-off-only and
			// `commit.cleanup`).
			if message
				.bytes()
				.all(|b| matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
			{
				return Err(Error::backend(
					"git commit",
					"Aborting commit due to empty commit message.",
				));
			}
			if !message.ends_with('\n') {
				message.push('\n');
			}
			let _ = fs::write(&commit_editmsg, &message);
		}
		let id = if sign {
			sign_commit(self, &message, tree, &parents, author, committer)?
		} else {
			repo
				.new_commit_as(committer, author, message, tree, parents)
				.map_err(be("git commit"))?
				.id
		};
		let prepared_index = if let Some(selection) = reconcile {
			let hook_patch = match selected_tree {
				Some(sel) if sel != tree => {
					self.diff_tree(&sel.to_hex().to_string(), &tree.to_hex().to_string(), true)?
				},
				_ => String::new(),
			};
			Some(Self::prepare_commit_index(&repo, selection, &hook_patch, old_commit)?)
		} else {
			None
		};
		let expected = old_commit
			.map_or(PreviousValue::MustNotExist, |old| PreviousValue::MustExistAndMatch(old.into()));
		let edit = ref_update_edit(
			"HEAD",
			id,
			expected,
			if options.amend {
				"commit (amend)"
			} else {
				"commit"
			},
			false,
			true,
			"git commit",
		)?;
		if let Err(err) = repo.edit_reference(edit) {
			return Err(
				head_moved_at_commit(old_commit, &err)
					.unwrap_or_else(|| Error::backend("git commit", err)),
			);
		}
		let mut notes = Vec::new();
		if let Some((lock, mut n)) = prepared_index {
			notes.append(&mut n);
			if let Err(err) = lock.commit() {
				notes.push(format!(
					"Commit {id} was published, but the prepared shared index could not be installed \
					 ({}); inspect `git diff --cached` before committing again.",
					err.error
				));
			}
		}
		let _ = run_commit_hook(self, &repo, "post-commit", &[], options);
		Ok((id.to_hex().to_string(), notes))
	}

	/// Write a commit object for `tree` on top of `parents` without touching
	/// HEAD, index, or worktree.
	pub fn commit_tree(
		&self,
		tree: &str,
		parents: &[String],
		message: &str,
		author: Option<&CommitAuthor>,
	) -> Result<String> {
		let _inv = InvalidateOnDrop(self);
		let repo = self.gix()?;
		let tree = resolve_tree(&repo, tree)?;
		let parents = parents
			.iter()
			.map(|p| resolve_commit(&repo, p))
			.collect::<Result<Vec<_>>>()?;
		let committer = resolve_committer(&repo, "git commit-tree")?;
		let override_author = author.map(signature_for).transpose()?;
		let mut author_time = gix::date::parse::TimeBuf::default();
		let author =
			resolve_author(&repo, "git commit-tree", override_author.as_ref(), &mut author_time)?;
		Ok(repo
			.new_commit_as(committer, author, message, tree, parents)
			.map_err(be("git commit-tree"))?
			.id
			.to_hex()
			.to_string())
	}

	/// Checkout a branch or detached revision without overwriting local changes.
	pub fn checkout(&self, rev: &str) -> Result<()> {
		let _inv = InvalidateOnDrop(self);
		let repo = self.gix()?;
		let (target, symbolic) = resolve_checkout_target(&repo, rev)?;
		checkout_tree(self, &repo, target, false)?;
		write_head(&self.info().head_path, symbolic.as_deref(), target)?;
		Ok(())
	}

	/// Create or force-move a local branch.
	pub fn create_branch(&self, name: &str, start: &str, force: bool) -> Result<()> {
		let _inv = InvalidateOnDrop(self);
		let repo = self.gix()?;
		let id = resolve_commit(&repo, start)?;
		let full = format!("refs/heads/{name}");
		if force && branch_is_checked_out(&self.info().common_dir, &full) {
			return Err(Error::backend(
				"git branch",
				format!(
					"cannot force update the branch '{name}' checked out at '{}'",
					self.root().display()
				),
			));
		}
		let constraint = if force {
			PreviousValue::Any
		} else {
			PreviousValue::MustNotExist
		};
		let exists = force
			&& repo
				.try_find_reference(&full)
				.map_err(be("git branch"))?
				.is_some();
		let msg = if exists {
			format!("branch: Reset to {start}")
		} else {
			format!("branch: Created from {start}")
		};
		update_reference(&repo, "git branch", &full, id, constraint, &msg, false)?;
		Ok(())
	}

	/// Delete a local branch, returning false for missing or unsafe deletion.
	pub fn delete_branch(&self, name: &str, force: bool) -> Result<bool> {
		let _inv = InvalidateOnDrop(self);
		let repo = self.gix()?;
		let full = format!("refs/heads/{name}");
		if branch_is_checked_out(&self.info().common_dir, &full) {
			return Ok(false);
		}
		let Ok(mut reference) = repo.find_reference(&full) else {
			return Ok(false);
		};
		let Ok(id) = reference.peel_to_id().map(|id| id.detach()) else {
			return Ok(false);
		};
		if !force {
			let Ok(head) = repo.head_commit() else {
				return Ok(false);
			};
			if !head
				.ancestors()
				.all()
				.map_err(be("git branch"))?
				.any(|item| item.is_ok_and(|info| info.id == id))
			{
				return Ok(false);
			}
		}
		let change = Change::Delete {
			expected: PreviousValue::MustExistAndMatch(id.into()),
			log:      RefLog::AndReference,
		};
		let edit = RefEdit { change, name: full.try_into().map_err(be("git branch"))?, deref: false };
		Ok(repo.edit_reference(edit).is_ok())
	}

	/// Create a branch at HEAD and switch to it without touching files.
	pub fn checkout_new_branch(&self, name: &str) -> Result<()> {
		let _inv = InvalidateOnDrop(self);
		self.create_branch(name, "HEAD", false)?;
		fs::write(&self.info().head_path, format!("ref: refs/heads/{name}\n"))?;
		Ok(())
	}

	/// Restore index and/or worktree paths from a selected source.
	pub fn restore(&self, options: &RestoreOptions) -> Result<()> {
		let _inv = InvalidateOnDrop(self);
		let repo = self.gix()?;
		let restore_worktree = options.worktree || !options.staged;
		let mut index = load_index_or_head(&repo, "git restore")?;
		if options.staged {
			let source = resolve_tree(&repo, options.source.as_deref().unwrap_or("HEAD"))?;
			copy_index_paths(&mut index, &index_for_tree(&repo, Some(&source))?, &options.files);
			index.write(INDEX_WRITE).map_err(be("git restore"))?;
		}
		if restore_worktree {
			let src = match options.source.as_deref() {
				Some(s) => index_for_tree(&repo, Some(&resolve_tree(&repo, s)?))?,
				None => index,
			};
			restore_index_paths(self.root(), &repo, &src, &options.files)?;
		}
		Ok(())
	}

	/// Record uncommitted changes to tracked files as a stash commit without
	/// mutating state.
	pub fn stash_create(&self) -> Result<Option<String>> {
		let _inv = InvalidateOnDrop(self);
		let args = ["stash", "create"].map(str::to_owned);
		let out = super::cli::run_sync(self.root(), &args, super::cli::COMMAND_TIMEOUT)?
			.into_checked(&args)?;
		let id = out.stdout.trim();
		Ok((!id.is_empty()).then(|| id.to_owned()))
	}

	/// Point `reference` at `id`, recording `message` on its reflog.
	pub fn record_ref(&self, reference: &str, id: &str, message: &str) -> Result<()> {
		let _inv = InvalidateOnDrop(self);
		let args = ["update-ref", "--create-reflog", "-m", message, reference, id].map(str::to_owned);
		super::cli::run_sync(self.root(), &args, super::cli::COMMAND_TIMEOUT)?.into_checked(&args)?;
		Ok(())
	}

	/// Reset HEAD, index, and optionally the worktree to a target commit.
	pub fn reset(&self, mode: ResetMode, target: Option<&str>) -> Result<()> {
		let _inv = InvalidateOnDrop(self);
		let repo = self.gix()?;
		let id = resolve_commit(&repo, target.unwrap_or("HEAD"))?;
		if mode == ResetMode::Hard {
			checkout_tree(self, &repo, id, true)?;
		} else if mode == ResetMode::Mixed {
			self.read_tree(&id.to_hex().to_string(), None)?;
		}
		update_current_head(&repo, &self.info().head_path, id)?;
		Ok(())
	}

	/// Remove untracked files and directories according to ignore mode.
	pub fn clean(&self, options: &CleanOptions) -> Result<()> {
		let _inv = InvalidateOnDrop(self);
		self.clean_with(options, remove_existing)
	}

	fn clean_with(
		&self,
		options: &CleanOptions,
		remove: impl Fn(&Path) -> Result<()>,
	) -> Result<()> {
		let _inv = InvalidateOnDrop(self);
		// `.`/`./` normalize to "" ("everything"); a literally empty pathspec is
		// rejected like git.
		let mut paths = BTreeSet::new();
		for raw in &options.paths {
			if raw.is_empty() {
				return Err(Error::backend("git clean", "empty string is not a valid pathspec"));
			}
			let norm = normalize_stage_path(raw);
			if !norm.is_empty() {
				paths.insert(norm);
			}
		}
		// Fresh handle so a `core.excludesFile` set after open is observed.
		let repo = self.gix_fresh()?;
		let emit_ignored = options.include_ignored || options.ignored_only;
		let mode = if emit_ignored {
			ForDeletionMode::FindNonBareRepositoriesInIgnoredDirectories
		} else {
			ForDeletionMode::IgnoredDirectoriesCanHideNestedRepositories
		};
		let platform =
			status_with_index(&repo, "git clean", load_index_or_head(&repo, "git clean")?)?
				.untracked_files(UntrackedFiles::Files)
				.dirwalk_options(|o| {
					let o = o.emit_empty_directories(true).for_deletion(Some(mode));
					if emit_ignored {
						o.emit_ignored(Some(EmissionMode::Matching))
					} else {
						o
					}
				});
		let iter = platform
			.into_index_worktree_iter(
				paths
					.iter()
					.map(|p| literal_pathspec(p).into_bytes().into()),
			)
			.map_err(be("git clean"))?;
		for item in iter {
			let IwItem::DirectoryContents { entry, .. } = item.map_err(be("git clean"))? else {
				continue;
			};
			if entry.disk_kind == Some(DirKind::Repository) {
				continue;
			}
			let wanted = match entry.status {
				DirStatus::Ignored(_) => options.ignored_only || options.include_ignored,
				DirStatus::Untracked => !options.ignored_only,
				_ => false,
			};
			if !wanted {
				continue;
			}
			let full = self.root().join(entry.rela_path.to_str_lossy().as_ref());
			remove(&full)?;
			prune_empty_parents(self.root(), full.parent(), &paths)?;
		}
		Ok(())
	}

	/// Replace an index file with the entries from `treeish`.
	pub fn read_tree(&self, treeish: &str, index_path: Option<&Path>) -> Result<()> {
		let _inv = InvalidateOnDrop(self);
		self.write_tree_index(treeish, index_path, false)
	}

	/// Seed a private index from `treeish`, keeping the shared index's sparse
	/// exclusions.
	pub fn read_tree_keeping_sparse(&self, treeish: &str, index_path: &Path) -> Result<()> {
		let _inv = InvalidateOnDrop(self);
		self.write_tree_index(treeish, Some(index_path), true)
	}

	fn write_tree_index(
		&self,
		treeish: &str,
		index_path: Option<&Path>,
		keep_sparse: bool,
	) -> Result<()> {
		let _inv = InvalidateOnDrop(self);
		let repo = self.gix()?;
		let mut index = repo
			.index_from_tree(&resolve_tree(&repo, treeish)?)
			.map_err(be("git read-tree"))?;
		if keep_sparse {
			mark_skipped_like(&mut index, &*load_index_or_head(&repo, "git read-tree")?);
		}
		if let Some(p) = index_path {
			index.set_path(p);
		}
		index.write(INDEX_WRITE).map_err(be("git read-tree"))
	}

	/// Write an index as a tree object and return its object id.
	pub fn write_tree(&self, index_path: Option<&Path>) -> Result<String> {
		let _inv = InvalidateOnDrop(self);
		let repo = self.gix()?;
		let index = match index_path {
			Some(p) => IndexFile::at(p, repo.object_hash(), false, Default::default())
				.map_err(be("git write-tree"))?,
			None => repo.open_index().map_err(be("git write-tree"))?,
		};
		Ok(write_index_tree(&repo, &index)?.to_hex().to_string())
	}

	/// Create a linked worktree and materialize its checkout.
	pub fn worktree_add(
		&self,
		path: &Path,
		ref_name: &str,
		options: WorktreeAddOptions,
	) -> Result<WorktreeAddResult> {
		let _inv = InvalidateOnDrop(self);
		let repo = self.gix()?;
		let id = resolve_commit(&repo, ref_name)?;
		if path.exists() && fs::read_dir(path)?.next().is_some() {
			return Err(Error::backend(
				"git worktree add",
				"destination already exists and is not empty",
			));
		}
		if options.keep_changes && repo.head_id().map_err(be("git worktree add"))?.detach() != id {
			return Err(Error::backend(
				"git worktree add",
				"keeping uncommitted changes requires the target to be the source HEAD",
			));
		}
		let head = if options.detach {
			id.to_hex().to_string()
		} else {
			let full = if ref_name.starts_with("refs/heads/") {
				ref_name.to_owned()
			} else {
				format!("refs/heads/{ref_name}")
			};
			if branch_is_checked_out(&self.info().common_dir, &full) {
				return Err(Error::backend(
					"git worktree add",
					format!("'{full}' is already checked out"),
				));
			}
			if repo
				.try_find_reference(&full)
				.map_err(be("git worktree add"))?
				.is_none()
			{
				update_reference(
					&repo,
					"git worktree add",
					&full,
					id,
					PreviousValue::MustNotExist,
					"branch: Created from worktree add",
					false,
				)?;
			}
			format!("ref: {full}")
		};
		let preferred = match options.clone {
			WorktreeClone::Off => None,
			WorktreeClone::Auto => Some(None),
			WorktreeClone::Prefer(kind) => Some(Some(kind)),
		};
		let mut clone_error = None;
		if let Some(preferred) = preferred {
			for kind in lina_agent_runtime_iso::clone_candidates(preferred) {
				match self.worktree_add_cloned(path, id, &head, kind, options.keep_changes) {
					Ok(()) => return Ok(WorktreeAddResult { cloned_with: Some(kind), clone_error }),
					Err(err) => {
						clone_error = Some(err.to_string());
						cleanup_worktree_add(path, &self.info().common_dir);
					},
				}
			}
		}
		fs::create_dir_all(path)?;
		let admin = register_worktree(path, &self.info().common_dir, &head)?;
		let linked = Self::require(path)?;
		checkout_tree(&linked, &linked.gix()?, id, true)?;
		if options.keep_changes {
			self.seed_worktree_changes(path, &admin, id)?;
		}
		Ok(WorktreeAddResult { cloned_with: None, clone_error })
	}

	/// Copy uncommitted state onto a fresh checkout at source HEAD and install
	/// the source index.
	fn seed_worktree_changes(&self, path: &Path, admin: &Path, head_commit: ObjectId) -> Result<()> {
		let repo = self.gix()?;
		let (dirty_tracked, untracked) = collect_clone_reconciliation_paths(&repo)?;
		let source_index = self
			.info()
			.git_dir
			.join("index")
			.is_file()
			.then(|| load_index_or_empty(&repo, "git worktree add"))
			.transpose()?;
		let staged = match &source_index {
			Some(idx) => index_diff_paths(
				idx,
				&repo
					.index_from_tree(&commit_tree(&repo, &head_commit)?)
					.map_err(be("git worktree add"))?,
			),
			None => BTreeSet::new(),
		};
		for rel in dirty_tracked.iter().chain(&untracked).chain(&staged) {
			copy_worktree_path(self.root(), path, rel.as_bstr())?;
		}
		let Some(mut index) = source_index else {
			return Ok(());
		};
		// Rebase clean stats (filters such as `core.autocrlf` can alter file
		// sizes).
		refresh_clean_index_stats(&mut index, path, &dirty_tracked)?;
		index.set_path(admin.join("index"));
		index.write(INDEX_WRITE).map_err(be("git worktree add"))
	}

	fn worktree_add_cloned(
		&self,
		path: &Path,
		id: ObjectId,
		head: &str,
		kind: lina_agent_runtime_iso::BackendKind,
		keep_changes: bool,
	) -> Result<()> {
		let repo = self.gix()?;
		for key in ["core.sparseCheckout", "core.splitIndex"] {
			if repo
				.config_snapshot()
				.string(key)
				.is_some_and(|v| !matches!(v.to_str_lossy().as_ref(), "false" | "no" | "off" | "0"))
			{
				return Err(Error::backend("git worktree add", format!("{key} is enabled")));
			}
		}
		let source_index = self.info().git_dir.join("index");
		if !source_index.is_file() {
			return Err(Error::backend("git worktree add", "source index is missing"));
		}
		// Skip the destination and sibling worktrees when nested inside the
		// source root.
		let root = fs::canonicalize(self.root())?;
		let holes: Vec<_> = std::iter::once(canonical_target(path)?)
			.chain(
				self
					.worktrees()?
					.into_iter()
					.filter_map(|wt| fs::canonicalize(&wt.path).ok()),
			)
			.filter_map(|c| {
				c.strip_prefix(&root)
					.ok()
					.filter(|r| !r.as_os_str().is_empty())
					.map(Path::to_path_buf)
			})
			.collect();
		clone_tree_with_holes(lina_agent_runtime_iso::backend(kind), self.root(), path, &holes, true)
			.map_err(be("git worktree add"))?;
		let admin = register_worktree(path, &self.info().common_dir, head)?;
		fs::copy(&source_index, admin.join("index"))?;
		let (dirty_tracked, _) = collect_clone_reconciliation_paths(&repo)?;
		let linked = Self::require(path)?;
		let linked_repo = linked.gix()?;
		let mut current = load_index_or_empty(&linked_repo, "git worktree add")?;
		let excluded = prune_nonrelocatable_clone_dirs(path, &current)?;
		let under_excluded = |rel: &BStr| {
			!excluded.is_empty()
				&& rel
					.to_path_lossy()
					.ancestors()
					.any(|p| excluded.contains(p))
		};
		if keep_changes {
			for entry in current.entries() {
				let rel = entry.path(&current);
				if under_excluded(rel) {
					copy_worktree_path(self.root(), path, rel)?;
				}
			}
			refresh_clean_index_stats(&mut current, path, &dirty_tracked)?;
			return current.write(INDEX_WRITE).map_err(be("git worktree add"));
		}
		let mut target = linked_repo
			.index_from_tree(&commit_tree(&linked_repo, &id)?)
			.map_err(be("git worktree add"))?;
		let (mut write, mut delete): (BTreeSet<_>, BTreeSet<_>) = index_diff_paths(&current, &target)
			.into_iter()
			.partition(|p| target.entry_by_path(p.as_bstr()).is_some());
		for p in &dirty_tracked {
			if target.entry_by_path(p.as_bstr()).is_some() {
				write.insert(p.clone());
			} else {
				delete.insert(p.clone());
			}
		}
		if !excluded.is_empty() {
			write.extend(target.entries().iter().filter_map(|e| {
				let r = e.path(&target);
				under_excluded(r).then(|| r.to_owned())
			}));
		}
		// Unlock real ancestor dirs only; leave entries behind symlinks
		// untouched.
		let mut open = HashSet::new();
		for rel in &delete {
			let full = path.join(rel.to_path_lossy());
			if !unlock_parents(path, &full, &mut open)? {
				continue;
			}
			match fs::remove_file(&full) {
				Ok(()) => prune_empty_parents(path, full.parent(), &BTreeSet::new())?,
				Err(e) if e.kind() == ErrorKind::NotFound => {},
				Err(e) => return Err(e.into()),
			}
		}
		// Pre-clear non-gitlink targets so read-only files/dirs cannot block gix
		// checkout.
		for rel in &write {
			let gitlink = target
				.entry_by_path(rel.as_bstr())
				.is_some_and(|e| e.mode == Mode::COMMIT);
			let full = path.join(rel.to_path_lossy());
			if !gitlink && unlock_parents(path, &full, &mut open)? {
				force_remove(path, &full)?;
			}
		}
		// Skip checkout when `write` is empty (gix asserts empty entries match
		// empty path buffer).
		let changed = if write.is_empty() {
			None
		} else {
			let mut changed = target.clone();
			changed.remove_entries(|_, p, _| !write.contains(p));
			let outcome = run_gix_checkout(&linked_repo, &mut changed, path, "git worktree add")?;
			if !outcome.collisions.is_empty() || !outcome.errors.is_empty() {
				return Err(Error::backend(
					"git worktree add",
					format!(
						"checkout reported {} collisions and {} errors",
						outcome.collisions.len(),
						outcome.errors.len()
					),
				));
			}
			Some(changed)
		};
		for (entry, entry_path) in target.entries_mut_with_paths() {
			entry.stat = if let Some(w) = changed.as_ref().and_then(|c| c.entry_by_path(entry_path)) {
				w.stat
			} else {
				Stat::from_fs(&IndexMeta::from_path_no_follow(&path.join(entry_path.to_path_lossy()))?)
					.map_err(be("git worktree add"))?
			};
		}
		target.write(INDEX_WRITE).map_err(be("git worktree add"))?;
		linked.clean_with(&CleanOptions::default(), |full| force_remove(path, full))
	}

	/// Resolve executable hook `name` under `core.hooksPath` or shared `hooks/`.
	pub fn hook_path(&self, name: &str) -> Result<Option<PathBuf>> {
		Ok(self.hook_path_in(&self.gix()?, name))
	}

	fn hook_path_in(&self, repo: &gix::Repository, name: &str) -> Option<PathBuf> {
		let dir = repo.config_snapshot().string("core.hooksPath").map_or_else(
			|| self.info().common_dir.join("hooks"),
			|v| self.root().join(v.to_str_lossy().as_ref()),
		);
		let hook = dir.join(name);
		hook_is_executable(&hook).then_some(hook)
	}

	/// Remove a linked worktree, returning false when dirty and not forced.
	pub fn worktree_remove(&self, path: &Path, force: bool) -> Result<bool> {
		let _inv = InvalidateOnDrop(self);
		let Some(linked) = Self::discover(path)? else {
			return Ok(false);
		};
		if !force && tracked_worktree_dirty(&linked)? {
			return Ok(false);
		}
		let admin = linked.info().git_dir.clone();
		fs::remove_dir_all(path)?;
		if admin.starts_with(self.info().common_dir.join("worktrees")) {
			fs::remove_dir_all(admin)?;
		}
		Ok(true)
	}

	/// Prune dead `worktrees/<id>` entries, keeping locked, unreadable,
	/// non-directory, and symlinked targets.
	pub fn worktree_prune(&self) -> Result<()> {
		let _inv = InvalidateOnDrop(self);
		let Ok(entries) = fs::read_dir(self.info().common_dir.join("worktrees")) else {
			return Ok(());
		};
		for entry in entries {
			let p = entry?.path();
			if worktree_entry_is_dead(&p) {
				fs::remove_dir_all(p)?;
			}
		}
		Ok(())
	}
}

fn worktree_entry_is_dead(entry: &Path) -> bool {
	if !entry.is_dir() || !is_not_found(&fs::symlink_metadata(entry.join("locked"))) {
		return false;
	}
	let back = match fs::read_to_string(entry.join("gitdir")) {
		Ok(s) => s,
		Err(e) => return e.kind() == ErrorKind::NotFound,
	};
	let back = Path::new(back.trim());
	back.as_os_str().is_empty() || is_not_found(&fs::symlink_metadata(entry.join(back)))
}

/// Per-call isolated commit message file, unlinked on every exit.
#[must_use = "dropping the guard deletes the commit message file"]
struct CommitMessageFile {
	path: PathBuf,
}

impl CommitMessageFile {
	fn create(git_dir: &Path, message: &str) -> Result<Self> {
		static NEXT: AtomicU64 = AtomicU64::new(0);
		let path = git_dir.join(format!(
			".omp-commit-msg-{}-{}-{}",
			std::process::id(),
			now_unix().as_nanos(),
			NEXT.fetch_add(1, Ordering::Relaxed)
		));
		// Close before returning the guard so Windows can unlink on write
		// failure.
		let mut file = fs::OpenOptions::new()
			.write(true)
			.create_new(true)
			.open(&path)?;
		let written = file.write_all(message.as_bytes());
		drop(file);
		let guard = Self { path };
		written?;
		Ok(guard)
	}
}

impl Drop for CommitMessageFile {
	fn drop(&mut self) {
		let _ = fs::remove_file(&self.path);
	}
}

/// Run a commit hook, merging stdout into stderr like `git commit`.
fn run_commit_hook(
	repository: &GitRepo,
	repo: &gix::Repository,
	name: &str,
	args: &[&OsStr],
	options: &CommitOptions,
) -> Result<()> {
	let configured = repo
		.config_snapshot()
		.sections_by_name("hook")
		.into_iter()
		.flatten()
		.any(|s| s.values("event").iter().any(|e| e == name));
	let mut command = match repository.hook_path_in(repo, name) {
		// Windows CreateProcess cannot execute shebang scripts directly.
		Some(hook) if !configured && !cfg!(windows) => {
			let mut cmd = Command::new(hook);
			export_git_exec_path(&mut cmd, repository.root());
			cmd
		},
		None if !configured => return Ok(()),
		_ => {
			let mut cmd = Command::new("git");
			cmd.args(["hook", "run", "--ignore-missing", name, "--"]);
			cmd
		},
	};
	let cmd_name = || format!("git commit ({name} hook)");
	let io_failed = |err: io::Error| Error::Cli {
		command:   cmd_name(),
		exit_code: 1,
		stdout:    String::new(),
		stderr:    err.to_string(),
	};
	super::cli::detach_from_terminal(&mut command);
	if let Some(index_path) = &options.index_path {
		command.env("GIT_INDEX_FILE", index_path);
	}
	if let Some(s) = &options.hook_session {
		command
			.env("PI_SESSION_ID", &s.session_id)
			.env("PI_SESSION_FILE", &s.session_file)
			.env("PI_TOOL_CALL_ID", &s.tool_call_id)
			.envs(SESSION_HOOK_ENV);
	}
	let (mut reader, writer) = io::pipe().map_err(io_failed)?;
	let stderr = writer.try_clone().map_err(io_failed)?;
	let mut child = command
		.args(args)
		.current_dir(repository.root())
		.env("GIT_DIR", &repository.info().git_dir)
		.env("GIT_WORK_TREE", repository.root())
		.env("GIT_TERMINAL_PROMPT", "0")
		.stdin(Stdio::null())
		.stdout(writer)
		.stderr(stderr)
		.spawn()
		.map_err(io_failed)?;
	// Drop parent write ends so read_to_end sees EOF when the child exits.
	drop(command);
	let mut output = Vec::new();
	let read = reader.read_to_end(&mut output);
	let status = child.wait().map_err(io_failed)?;
	read.map_err(io_failed)?;
	if status.success() {
		return Ok(());
	}
	Err(Error::Cli {
		command:   cmd_name(),
		exit_code: status.code().unwrap_or(1),
		stdout:    String::new(),
		stderr:    String::from_utf8_lossy_owned(output),
	})
}

fn export_git_exec_path(command: &mut Command, cwd: &Path) {
	let exec_path = std::env::var_os("GIT_EXEC_PATH")
		.filter(|p| !p.is_empty())
		.or_else(|| {
			static BUILT_IN: OnceLock<Option<String>> = OnceLock::new();
			BUILT_IN
				.get_or_init(|| {
					let out =
						super::cli::run_sync(cwd, &["--exec-path".to_owned()], super::cli::SYNC_TIMEOUT)
							.ok()?;
					let p = out.stdout.trim_end_matches(['\r', '\n']);
					(out.exit_code == 0 && !p.is_empty() && !p.contains(char::REPLACEMENT_CHARACTER))
						.then(|| p.to_owned())
				})
				.as_ref()
				.map(OsString::from)
		});
	let Some(exec_path) = exec_path else { return };
	// Anchor PATH entry before starting the hook so chdir cannot break it.
	let mut path = cwd.join(&exec_path).into_os_string();
	if let Some(inherited) = std::env::var_os("PATH") {
		path.push(if cfg!(windows) { ";" } else { ":" });
		path.push(inherited);
	}
	command.env("GIT_EXEC_PATH", exec_path).env("PATH", path);
}

/// Write a signed commit via `git commit-tree -S` (gix cannot sign).
fn sign_commit(
	repository: &GitRepo,
	message: &str,
	tree: ObjectId,
	parents: &[ObjectId],
	author: gix::actor::SignatureRef<'_>,
	committer: gix::actor::SignatureRef<'_>,
) -> Result<ObjectId> {
	// `safe.directory=*` matches Trust::Full for host-mounted container
	// checkouts.
	let mut args = ["-c", "safe.directory=*", "commit-tree", "-S"]
		.map(str::to_owned)
		.to_vec();
	args.push(tree.to_hex().to_string());
	for p in parents {
		args.push("-p".to_owned());
		args.push(p.to_hex().to_string());
	}
	// `@` prefix avoids git's approximate parser rejecting pre-1973 timestamps.
	let (ad, cd) = (format!("@{}", author.time), format!("@{}", committer.time));
	let env: [(&str, &OsStr); 6] = [
		("GIT_AUTHOR_NAME", &author.name.to_os_str_lossy()),
		("GIT_AUTHOR_EMAIL", &author.email.to_os_str_lossy()),
		("GIT_AUTHOR_DATE", ad.as_ref()),
		("GIT_COMMITTER_NAME", &committer.name.to_os_str_lossy()),
		("GIT_COMMITTER_EMAIL", &committer.email.to_os_str_lossy()),
		("GIT_COMMITTER_DATE", cd.as_ref()),
	];
	let write = super::cli::SyncWrite { stdin: message.as_bytes(), env: &env };
	let out =
		super::cli::run_sync_write(repository.root(), &args, super::cli::COMMAND_TIMEOUT, &write)?
			.into_checked(&args)?;
	ObjectId::from_hex(out.stdout.trim().as_bytes()).map_err(be("git commit-tree"))
}

fn hook_is_executable(path: &Path) -> bool {
	let Ok(meta) = fs::metadata(path) else {
		return false;
	};
	#[cfg(unix)]
	{
		use std::os::unix::fs::PermissionsExt;
		meta.is_file() && meta.permissions().mode() & 0o111 != 0
	}
	#[cfg(not(unix))]
	{
		meta.is_file()
	}
}

fn read_optional_file(path: &Path) -> Result<Option<Vec<u8>>> {
	match fs::read(path) {
		Ok(b) => Ok(Some(b)),
		Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
		Err(e) => Err(e.into()),
	}
}

/// Sever a copied linked worktree from its source metadata without copying
/// objects.
pub fn detach_git_dir(
	worktree_root: &Path,
	source_common_dir: &Path,
) -> Result<DetachGitDirResult> {
	let git_entry = worktree_root.join(".git");
	let meta = match fs::symlink_metadata(&git_entry) {
		Ok(m) => m,
		Err(e) if e.kind() == ErrorKind::NotFound => return Ok(DetachGitDirResult::NoGit),
		Err(e) => return Err(e.into()),
	};
	let source_common = canonical_or_norm(source_common_dir);
	let original = GitRepo::require(worktree_root)?;
	if canonical_or_norm(&original.info().common_dir) != source_common {
		return Ok(DetachGitDirResult::Independent);
	}
	// Snapshot everything before mutating `.git` or its admin entry.
	let repo = original.gix()?;
	let git_dir = &original.info().git_dir;
	let (head, index) = (
		read_optional_file(&original.info().head_path)?,
		read_optional_file(&git_dir.join("index"))?,
	);
	let mut refs = Vec::new();
	for r in repo
		.references()
		.map_err(be("git detach"))?
		.all()
		.map_err(be("git detach"))?
	{
		let mut r = r.map_err(be("git detach"))?;
		let name = r.name().as_bstr().to_str_lossy().into_owned();
		if let Ok(id) = r.peel_to_id() {
			refs.push((name, id.detach()));
		}
	}
	let config_values: Vec<_> = [
		"user.name",
		"user.email",
		"core.fileMode",
		"core.splitIndex",
		"core.sparseCheckout",
		"core.sparseCheckoutCone",
	]
	.into_iter()
	.filter_map(|k| {
		repo
			.config_snapshot()
			.string(k)
			.map(|v| (k, v.to_str_lossy().into_owned()))
	})
	.collect();
	let mut shared = Vec::new();
	if let Ok(entries) = fs::read_dir(git_dir) {
		for entry in entries {
			let entry = entry?;
			let name = entry.file_name().to_string_lossy().into_owned();
			if name.starts_with("sharedindex.") {
				shared.push((name, fs::read(entry.path())?));
			}
		}
	}
	let sparse = read_optional_file(&git_dir.join("info/sparse-checkout"))?;
	let shallow = read_optional_file(&source_common.join("shallow"))?;
	let own_admin = if meta.is_file() {
		registered_admin(&git_entry)?
	} else {
		None
	};
	if meta.is_dir() {
		fs::remove_dir_all(&git_entry)?;
	} else {
		fs::remove_file(&git_entry)?;
	}
	if let Some(admin) = own_admin {
		fs::remove_dir_all(admin)?;
	}
	gix::init(worktree_root).map_err(be("git init"))?;
	let objects_info = git_entry.join("objects/info");
	fs::create_dir_all(&objects_info)?;
	let mut alternates = vec![source_common.join("objects")];
	if let Ok(chained) = fs::read_to_string(source_common.join("objects/info/alternates")) {
		alternates.extend(
			chained
				.lines()
				.map(str::trim)
				.filter(|l| !l.is_empty())
				.map(|l| {
					let p = Path::new(l);
					if p.is_absolute() {
						p.to_owned()
					} else {
						source_common.join("objects").join(p)
					}
				}),
		);
	}
	fs::write(
		objects_info.join("alternates"),
		alternates
			.iter()
			.map(|p| p.to_string_lossy())
			.collect::<Vec<_>>()
			.join("\n")
			+ "\n",
	)?;
	for (name, id) in refs {
		let p = git_entry.join(name);
		ensure_parent(&p)?;
		fs::write(p, format!("{}\n", id.to_hex()))?;
	}
	for (name, bytes) in [("HEAD", head), ("shallow", shallow)] {
		if let Some(b) = bytes {
			fs::write(git_entry.join(name), b)?;
		}
	}
	for (k, v) in config_values {
		set_config_file(&git_entry.join("config"), k, &v)?;
	}
	if let Some(bytes) = sparse {
		fs::create_dir_all(git_entry.join("info"))?;
		fs::write(git_entry.join("info/sparse-checkout"), bytes)?;
	}
	for (name, bytes) in shared {
		fs::write(git_entry.join(name), bytes)?;
	}
	if let Some(bytes) = index {
		fs::write(git_entry.join("index"), bytes)?;
	} else if let Ok(detached) = GitRepo::require(worktree_root)
		&& resolve_commit(&detached.gix()?, "HEAD").is_ok()
	{
		detached.read_tree("HEAD", None)?;
	}
	Ok(DetachGitDirResult::Detached)
}

fn signature_for(author: &CommitAuthor) -> Result<gix::actor::Signature> {
	let time = match &author.date {
		Some(d) => gix::date::parse(d, None).map_err(be("git commit"))?,
		None => gix::date::Time::now_local_or_utc(),
	};
	Ok(gix::actor::Signature {
		name: author.name.clone().into(),
		email: author.email.clone().into(),
		time,
	})
}

fn resolve_committer<'a>(
	repo: &'a gix::Repository,
	op: &'static str,
) -> Result<gix::actor::SignatureRef<'a>> {
	repo
		.committer()
		.ok_or_else(|| Error::backend(op, "committer identity is not configured"))?
		.map_err(be(op))
}

fn resolve_author<'a>(
	repo: &'a gix::Repository,
	op: &'static str,
	explicit: Option<&'a gix::actor::Signature>,
	buf: &'a mut gix::date::parse::TimeBuf,
) -> Result<gix::actor::SignatureRef<'a>> {
	if let Some(author) = explicit {
		return Ok(author.to_ref(buf));
	}
	repo
		.author()
		.ok_or_else(|| Error::backend(op, "author identity is not configured"))?
		.map_err(be(op))
}

fn resolve_object<'a>(repo: &'a gix::Repository, spec: &str) -> Result<gix::Object<'a>> {
	let nf = |_| Error::ObjectNotFound { spec: spec.to_owned() };
	repo
		.rev_parse_single(spec)
		.map_err(nf)?
		.object()
		.map_err(nf)
}

fn resolve_commit(repo: &gix::Repository, spec: &str) -> Result<ObjectId> {
	resolve_object(repo, spec)?
		.peel_to_commit()
		.map(|c| c.id)
		.map_err(|_| Error::ObjectNotFound { spec: spec.to_owned() })
}

fn resolve_tree(repo: &gix::Repository, spec: &str) -> Result<ObjectId> {
	resolve_object(repo, spec)?
		.peel_to_tree()
		.map(|t| t.id)
		.map_err(|_| Error::ObjectNotFound { spec: spec.to_owned() })
}

/// Mirror `SKIP_WORKTREE` files and sparse-directory prefixes from `shared`
/// onto `index`.
fn mark_skipped_like(index: &mut IndexState, shared: &IndexState) {
	let (mut files, mut dirs) = (HashSet::new(), Vec::new());
	for entry in shared
		.entries()
		.iter()
		.filter(|e| e.flags.contains(Flags::SKIP_WORKTREE))
	{
		let p = entry.path(shared);
		if entry.mode == Mode::DIR {
			debug_assert!(p.ends_with(b"/"));
			dirs.push(p);
		} else {
			files.insert(p);
		}
	}
	if files.is_empty() && dirs.is_empty() {
		return;
	}
	for (entry, p) in index.entries_mut_with_paths() {
		let enclosing = dirs
			.partition_point(|d| *d <= p)
			.checked_sub(1)
			.map(|i| dirs[i]);
		if files.contains(p) || enclosing.is_some_and(|d| p.starts_with(d)) {
			entry.flags.insert(Flags::EXTENDED | Flags::SKIP_WORKTREE);
		}
	}
}

pub(super) fn commit_tree(repo: &gix::Repository, id: &ObjectId) -> Result<ObjectId> {
	repo
		.find_commit(*id)
		.map_err(be("git commit"))?
		.tree_id()
		.map(|id| id.detach())
		.map_err(be("git commit"))
}

fn head_tree(repo: &gix::Repository) -> Result<Option<ObjectId>> {
	let Some(id) = repo
		.head()
		.map_err(be("git reset"))?
		.try_peel_to_id()
		.map_err(be("git reset"))?
	else {
		return Ok(None);
	};
	Ok(Some(
		id.object()
			.map_err(be("git reset"))?
			.peel_to_commit()
			.map_err(be("git reset"))?
			.tree_id()
			.map_err(be("git reset"))?
			.detach(),
	))
}

fn index_for_tree(repo: &gix::Repository, tree: Option<&ObjectId>) -> Result<IndexFile> {
	match tree {
		Some(t) => repo.index_from_tree(t).map_err(be("git index")),
		None => Ok(IndexFile::from_state(IndexState::new(repo.object_hash()), repo.index_path())),
	}
}

fn normalize_stage_path(path: &str) -> String {
	let normalized = path.replace('\\', "/");
	let mut rel = normalized.as_str();
	while let Some(stripped) = rel.strip_prefix("./") {
		rel = stripped;
	}
	if rel == "." {
		String::new()
	} else {
		rel.trim_end_matches('/').to_owned()
	}
}

fn remap_composed_index_paths(
	root: &Path,
	index: &IndexFile,
	selected: BTreeSet<String>,
) -> BTreeSet<String> {
	let (mut exact, mut by_composed, mut dir_by_composed) =
		(BTreeSet::new(), BTreeMap::new(), BTreeMap::new());
	fn precompose(s: &str) -> Cow<'_, str> {
		gix_utils::str::precompose(Cow::Borrowed(s))
	}
	for entry in index.entries() {
		let Ok(name) = entry.path(index).to_str() else {
			continue;
		};
		exact.insert(name.to_owned());
		by_composed
			.entry(precompose(name).into_owned())
			.or_insert_with(|| name.to_owned());
		let mut start = 0;
		while let Some(slash) = name[start..].find('/') {
			let dir = &name[..start + slash];
			if !dir.is_empty() {
				dir_by_composed
					.entry(precompose(dir).into_owned())
					.or_insert_with(|| dir.to_owned());
			}
			start += slash + 1;
		}
	}
	selected
		.into_iter()
		.map(|path| {
			if exact.contains(&path) {
				return path;
			}
			let composed = precompose(&path);
			for map in [&by_composed, &dir_by_composed] {
				if let Some(alias) = map.get(composed.as_ref()).filter(|a| a.as_str() != path) {
					let (Ok(meta), Ok(imeta)) =
						(fs::symlink_metadata(root.join(&path)), fs::symlink_metadata(root.join(alias)))
					else {
						return path;
					};
					if same_worktree_file(&meta, &imeta) {
						return alias.clone();
					}
				}
			}
			path
		})
		.collect()
}

#[cfg(unix)]
fn same_worktree_file(left: &fs::Metadata, right: &fs::Metadata) -> bool {
	use std::os::unix::fs::MetadataExt;
	left.dev() == right.dev() && left.ino() == right.ino()
}
#[cfg(not(unix))]
#[allow(clippy::missing_const_for_fn, reason = "matches non-const unix signature")]
fn same_worktree_file(_: &fs::Metadata, _: &fs::Metadata) -> bool {
	false
}

enum Staged {
	Entry(Stat, ObjectId, Mode),
	Removed,
	Kept,
}

fn stage_one(
	root: &Path,
	filter: &mut gix::filter::Pipeline<'_>,
	filter_index: &IndexState,
	path: &str,
	staging_started: u64,
) -> Result<Staged> {
	// Stat before reading; drop mtimes from the second staging started so later
	// edits re-hash.
	let stat = IndexMeta::from_path_no_follow(&root.join(path))
		.ok()
		.and_then(|m| Stat::from_fs(&m).ok())
		.filter(|s| u64::from(s.mtime.secs) < staging_started)
		.unwrap_or_default();
	let Some((id, kind, _)) = filter
		.worktree_file_to_object(path.as_bytes().as_bstr(), filter_index)
		.map_err(be("git add"))?
	else {
		return Ok(Staged::Removed);
	};
	let mode = match kind {
		EntryKind::Blob => Mode::FILE,
		EntryKind::BlobExecutable => Mode::FILE_EXECUTABLE,
		EntryKind::Link => Mode::SYMLINK,
		EntryKind::Commit => Mode::COMMIT,
		EntryKind::Tree => return Ok(Staged::Kept),
	};
	Ok(Staged::Entry(stat, id, mode))
}

fn copy_index_paths(dest: &mut IndexFile, source: &IndexFile, files: &[String]) {
	let matches =
		|p: &BStr| files.is_empty() || files.iter().any(|w| path_matches(&p.to_str_lossy(), w));
	dest.remove_entries(|_, p, _| matches(p));
	for e in source.entries() {
		let p = e.path(source);
		if matches(p) {
			dest.dangerously_push_entry(e.stat, e.id, e.flags, e.mode, p);
		}
	}
	dest.sort_entries();
}

#[derive(Default)]
struct TreeNode {
	files: Vec<(BString, Mode, ObjectId)>,
	dirs:  BTreeMap<BString, Self>,
}

/// Refuse to serialize `index` while any entry is at a conflict stage (1-3).
pub(super) fn reject_unmerged_index(index: &IndexFile, context: &'static str) -> Result<()> {
	let paths: BTreeSet<_> = index
		.entries()
		.iter()
		.filter(|e| e.stage() != Stage::Unconflicted)
		.map(|e| e.path(index).to_str_lossy().into_owned())
		.collect();
	if paths.is_empty() {
		return Ok(());
	}
	Err(Error::backend(
		context,
		format!(
			"the index has unmerged entries: {}",
			paths.into_iter().collect::<Vec<_>>().join(", ")
		),
	))
}

fn write_index_tree(repo: &gix::Repository, index: &IndexFile) -> Result<ObjectId> {
	reject_unmerged_index(index, "git write-tree")?;
	let mut root = TreeNode::default();
	for entry in index
		.entries()
		.iter()
		.filter(|e| e.stage() == Stage::Unconflicted)
	{
		let raw = entry.path(index).as_bytes();
		// Keep sparse-directory entries collapsed (strip trailing `/`).
		let mut rest = if entry.mode == Mode::DIR {
			raw.strip_suffix(b"/").unwrap_or(raw)
		} else {
			raw
		};
		let mut node = &mut root;
		while let Some(slash) = rest.iter().position(|&b| b == b'/') {
			node = node.dirs.entry(BString::from(&rest[..slash])).or_default();
			rest = &rest[slash + 1..];
		}
		node.files.push((BString::from(rest), entry.mode, entry.id));
	}
	write_tree_node(repo, root)
}

fn write_tree_node(repo: &gix::Repository, node: TreeNode) -> Result<ObjectId> {
	let mut entries = Vec::with_capacity(node.files.len() + node.dirs.len());
	for (filename, mode, oid) in node.files {
		let mode = EntryMode::try_from(mode.bits())
			.map_err(|m| Error::backend("git write-tree", format!("invalid mode {m:o}")))?;
		entries.push(TreeEntry { mode, filename, oid });
	}
	for (filename, child) in node.dirs {
		entries.push(TreeEntry {
			mode: EntryKind::Tree.into(),
			filename,
			oid: write_tree_node(repo, child)?,
		});
	}
	entries.sort();
	repo
		.write_object(&gix::objs::Tree { entries })
		.map(|id| id.detach())
		.map_err(be("git write-tree"))
}

fn resolve_checkout_target(
	repo: &gix::Repository,
	rev: &str,
) -> Result<(ObjectId, Option<String>)> {
	let branch = if rev.starts_with("refs/heads/") {
		Some(rev.to_owned())
	} else {
		let full = format!("refs/heads/{rev}");
		repo
			.try_find_reference(&full)
			.map_err(be("git checkout"))?
			.map(|_| full)
	};
	Ok((resolve_commit(repo, branch.as_deref().unwrap_or(rev))?, branch))
}

fn run_gix_checkout(
	repo: &gix::Repository,
	index: &mut IndexFile,
	root: &Path,
	op: &'static str,
) -> Result<gix::worktree::state::checkout::Outcome> {
	let mut opts = repo
		.checkout_options(gix::worktree::stack::state::attributes::Source::IdMapping)
		.map_err(be(op))?;
	opts.overwrite_existing = true;
	let progress = gix::progress::Discard;
	let interrupt = AtomicBool::new(false);
	gix::worktree::state::checkout(
		index,
		root,
		repo.objects.clone().into_arc().map_err(be(op))?,
		&progress,
		&progress,
		&interrupt,
		opts,
	)
	.map_err(|err| Error::backend(op, with_causes(&err)))
}

fn checkout_tree(
	owner: &GitRepo,
	repo: &gix::Repository,
	commit: ObjectId,
	overwrite: bool,
) -> Result<()> {
	let mut target = repo
		.index_from_tree(&commit_tree(repo, &commit)?)
		.map_err(be("git checkout"))?;
	let current = load_index_or_head(repo, "git checkout")?;
	let conflicts = checkout_conflicts(owner.root(), repo, &current, &target)?;
	if !overwrite && !conflicts.is_empty() {
		return Err(Error::Conflict { paths: conflicts });
	}
	let collisions: Vec<_> = target
		.entries()
		.iter()
		.filter_map(|e| {
			let p = e.path(&target);
			(current.entry_by_path(p).is_none()
				&& fs::symlink_metadata(owner.root().join(p.to_path_lossy())).is_ok())
			.then(|| p.to_str_lossy().into_owned())
		})
		.collect();
	if !collisions.is_empty() {
		return Err(Error::Conflict { paths: collisions });
	}
	for entry in current.entries() {
		let p = entry.path(&current);
		if target.entry_by_path(p).is_none() {
			let full = owner.root().join(p.to_path_lossy());
			if full.is_file() || fs::symlink_metadata(&full).is_ok() {
				fs::remove_file(full)?;
			}
		}
	}
	run_gix_checkout(repo, &mut target, owner.root(), "git checkout")?;
	target.write(INDEX_WRITE).map_err(be("git checkout"))
}

fn checkout_conflicts(
	root: &Path,
	repo: &gix::Repository,
	current: &IndexFile,
	target: &IndexFile,
) -> Result<Vec<String>> {
	let (mut conflicts, mut filter) = (Vec::new(), WorktreeFilter::staging(repo, "git checkout")?);
	for entry in current.entries() {
		let p = entry.path(current).to_str_lossy().into_owned();
		if target
			.entry_by_path(p.as_bytes().as_bstr())
			.is_some_and(|e| e.id == entry.id && e.mode == entry.mode)
		{
			continue;
		}
		if worktree_id(repo, &mut filter, root, &p, entry.mode)? != Some(entry.id) {
			conflicts.push(p);
		}
	}
	conflicts.sort();
	conflicts.dedup();
	Ok(conflicts)
}

/// Clean-filtered blob id for repo-relative `path`, or `None` if absent.
fn worktree_id(
	repo: &gix::Repository,
	filter: &mut WorktreeFilter<'_>,
	root: &Path,
	path: &str,
	mode: Mode,
) -> Result<Option<ObjectId>> {
	let abs = root.join(path);
	if !abs.exists() && fs::symlink_metadata(&abs).is_err() {
		return Ok(None);
	}
	let data = if mode == Mode::SYMLINK {
		fs::read_link(&abs)?
			.to_string_lossy()
			.into_owned()
			.into_bytes()
	} else {
		filter.worktree_to_git(path, fs::read(&abs)?)?
	};
	Ok(Some(
		gix::objs::compute_hash(repo.object_hash(), gix::objs::Kind::Blob, &data)
			.map_err(be("git checkout"))?,
	))
}

fn write_head(path: &Path, symbolic: Option<&str>, id: ObjectId) -> Result<()> {
	Ok(fs::write(
		path,
		symbolic.map_or_else(|| format!("{}\n", id.to_hex()), |n| format!("ref: {n}\n")),
	)?)
}

fn update_current_head(repo: &gix::Repository, path: &Path, id: ObjectId) -> Result<()> {
	let content = fs::read_to_string(path).unwrap_or_default();
	if let Some(name) = content.trim().strip_prefix("ref: ") {
		update_reference(
			repo,
			"git reset",
			name,
			id,
			PreviousValue::Any,
			"reset: moving to target",
			false,
		)
	} else {
		Ok(fs::write(path, format!("{}\n", id.to_hex()))?)
	}
}

fn restore_index_paths(
	root: &Path,
	repo: &gix::Repository,
	index: &IndexFile,
	files: &[String],
) -> Result<()> {
	let mut filter = WorktreeFilter::staging(repo, "git restore")?;
	for entry in index.entries() {
		let p = entry.path(index).to_str_lossy();
		if files.is_empty() || files.iter().any(|w| path_matches(&p, w)) {
			let mut blob = repo
				.find_object(entry.id)
				.map_err(be("git restore"))?
				.try_into_blob()
				.map_err(be("git restore"))?;
			let full = root.join(p.as_ref());
			ensure_parent(&full)?;
			fs::write(full, filter.git_to_worktree(&p, blob.take_data())?)?;
		}
	}
	Ok(())
}

fn set_config_file(path: &Path, key: &str, value: &str) -> Result<()> {
	let mut config = if path.exists() {
		gix::config::File::from_path_no_includes(path.to_owned(), gix::config::Source::Local)
			.map_err(be("git config"))?
	} else {
		gix::config::File::default()
	};
	config.set_raw_value(key, value).map_err(be("git config"))?;
	let mut bytes = Vec::new();
	config.write_to(&mut bytes)?;
	Ok(fs::write(path, bytes)?)
}

fn index_diff_paths(left: &IndexFile, right: &IndexFile) -> BTreeSet<BString> {
	let mut paths = BTreeSet::new();
	for e in left.entries() {
		let p = e.path(left);
		if right
			.entry_by_path(p)
			.is_none_or(|o| o.id != e.id || o.mode != e.mode)
		{
			paths.insert(p.to_owned());
		}
	}
	for e in right.entries() {
		let p = e.path(right);
		if left.entry_by_path(p).is_none() {
			paths.insert(p.to_owned());
		}
	}
	paths
}

fn refresh_clean_index_stats(
	index: &mut IndexFile,
	root: &Path,
	dirty: &BTreeSet<BString>,
) -> Result<()> {
	for (entry, p) in index.entries_mut_with_paths() {
		if dirty.contains(p) {
			continue;
		}
		if let Ok(meta) = IndexMeta::from_path_no_follow(&root.join(p.to_path_lossy())) {
			entry.stat = Stat::from_fs(&meta).map_err(be("git worktree add"))?;
		}
	}
	Ok(())
}

fn collect_clone_reconciliation_paths(
	repo: &gix::Repository,
) -> Result<(BTreeSet<BString>, BTreeSet<BString>)> {
	let iter = status_with_fresh_index(repo, "git worktree add")?
		.untracked_files(UntrackedFiles::Files)
		.into_iter(std::iter::empty::<BString>())
		.map_err(be("git worktree add"))?;
	let (mut dirty, mut untracked) = (BTreeSet::new(), BTreeSet::new());
	for item in iter {
		let gix::status::Item::IndexWorktree(change) = item.map_err(be("git worktree add"))? else {
			continue;
		};
		match change {
			IwItem::Modification { rela_path, status, .. }
				if !matches!(
					status,
					gix::status::plumbing::index_as_worktree::EntryStatus::NeedsUpdate(_)
				) =>
			{
				dirty.insert(rela_path);
			},
			IwItem::DirectoryContents { entry, .. } if entry.status == DirStatus::Untracked => {
				untracked.insert(entry.rela_path);
			},
			IwItem::Rewrite { source, dirwalk_entry, .. } => {
				dirty.insert(dirwalk_entry.rela_path);
				match source {
					RewriteSource::RewriteFromIndex { source_rela_path, .. } => {
						dirty.insert(source_rela_path);
					},
					RewriteSource::CopyFromDirectoryEntry { source_dirwalk_entry, .. } => {
						untracked.insert(source_dirwalk_entry.rela_path);
					},
				}
			},
			_ => {},
		}
	}
	Ok((dirty, untracked))
}

/// Resolve symlinks via the nearest existing ancestor for paths that may not
/// exist yet.
fn canonical_target(path: &Path) -> Result<PathBuf> {
	let absolute = std::path::absolute(path)?;
	let (mut existing, mut rest) = (absolute.as_path(), Vec::new());
	loop {
		match fs::canonicalize(existing) {
			Ok(canon) => return Ok(rest.iter().rev().fold(canon, |acc, part| acc.join(part))),
			Err(e) if e.kind() == ErrorKind::NotFound => {
				let (Some(parent), Some(name)) = (existing.parent(), existing.file_name()) else {
					return Err(e.into());
				};
				rest.push(name.to_os_string());
				existing = parent;
			},
			Err(e) => return Err(e.into()),
		}
	}
}

/// Clone `source` into `target`, omitting `holes` (and top-level `.git`).
fn clone_tree_with_holes(
	backend: &dyn lina_agent_runtime_iso::IsolationBackend,
	source: &Path,
	target: &Path,
	holes: &[PathBuf],
	top: bool,
) -> lina_agent_runtime_iso::IsoResult<()> {
	let mut skip: Vec<&OsStr> = if top {
		vec![OsStr::new(".git")]
	} else {
		Vec::new()
	};
	let (mut nested, mut whole): (BTreeMap<&OsStr, Vec<PathBuf>>, HashSet<&OsStr>) =
		(BTreeMap::new(), HashSet::new());
	for hole in holes {
		let mut comps = hole.components();
		let Some(std::path::Component::Normal(first)) = comps.next() else {
			continue;
		};
		if !skip.contains(&first) {
			skip.push(first);
		}
		let rest = comps.as_path();
		if rest.as_os_str().is_empty() {
			whole.insert(first);
		} else {
			nested.entry(first).or_default().push(rest.to_path_buf());
		}
	}
	backend.clone_tree(source, target, &skip)?;
	for (name, rest) in nested {
		let src = source.join(name);
		if !whole.contains(name) && fs::symlink_metadata(&src).is_ok_and(|m| m.is_dir()) {
			clone_tree_with_holes(backend, &src, &target.join(name), &rest, false)?;
		}
	}
	Ok(())
}

/// Drop `pyvenv.cfg`/`CMakeCache.txt` environments and untracked `.env*` files
/// from a fresh clone.
fn prune_nonrelocatable_clone_dirs(root: &Path, index: &IndexFile) -> Result<BTreeSet<PathBuf>> {
	let (mut excluded, mut pending) = (BTreeSet::new(), vec![root.to_path_buf()]);
	while let Some(dir) = pending.pop() {
		let marked = dir.join("pyvenv.cfg").is_file() || dir.join("CMakeCache.txt").is_file();
		if marked && dir != root {
			force_remove(root, &dir)?;
			excluded.insert(
				dir.strip_prefix(root)
					.expect("cloned directory is under root")
					.to_path_buf(),
			);
			continue;
		}
		for entry in fs::read_dir(&dir)? {
			let entry = entry?;
			let name = entry.file_name();
			if name == ".git" {
				continue;
			}
			let p = entry.path();
			if marked {
				force_remove(root, &p)?;
			} else if entry.file_type()?.is_dir() {
				pending.push(p);
			} else if name
				.to_str()
				.is_some_and(|s| s == ".env" || s.starts_with(".env."))
			{
				let rel = p.strip_prefix(root).expect("cloned entry is under root");
				if !gix::path::into_bstr(rel).is_ok_and(|k| {
					index
						.entry_by_path(&gix::path::to_unix_separators_on_windows(k))
						.is_some()
				}) {
					force_remove(root, &p)?;
				}
			}
		}
		if marked {
			excluded.insert(PathBuf::new());
		}
	}
	Ok(excluded)
}

/// Mirror one source file/symlink or deletion onto `target` without following
/// symlinks.
fn copy_worktree_path(source: &Path, target: &Path, relative: &BStr) -> Result<()> {
	let rel = relative.to_path_lossy();
	let (src, dst) = (source.join(&rel), target.join(&rel));
	match fs::symlink_metadata(&src) {
		Ok(meta) if meta.file_type().is_symlink() || meta.is_file() => {
			remove_existing(&dst)?;
			ensure_parent(&dst)?;
			if meta.file_type().is_symlink() {
				let link = fs::read_link(&src)?;
				#[cfg(unix)]
				std::os::unix::fs::symlink(&link, &dst)?;
				#[cfg(not(unix))]
				fs::write(&dst, link.to_string_lossy().as_bytes())?;
			} else {
				fs::copy(&src, &dst)?;
			}
		},
		Ok(_) => {},
		Err(e) if e.kind() == ErrorKind::NotFound => {
			remove_existing(&dst)?;
			prune_empty_parents(target, dst.parent(), &BTreeSet::new())?;
		},
		Err(e) => return Err(e.into()),
	}
	Ok(())
}

fn with_causes(err: &dyn std::error::Error) -> String {
	let (mut msg, mut cause) = (err.to_string(), err.source());
	while let Some(err) = cause {
		msg.push_str(": ");
		msg.push_str(&err.to_string());
		cause = err.source();
	}
	msg
}

fn register_worktree(path: &Path, common: &Path, head: &str) -> Result<PathBuf> {
	fs::create_dir_all(path)?;
	let base = path
		.file_name()
		.and_then(OsStr::to_str)
		.filter(|s| !s.is_empty())
		.unwrap_or("worktree");
	let (mut name, mut n) = (base.to_owned(), 1);
	while common.join("worktrees").join(&name).exists() {
		name = format!("{base}{n}");
		n += 1;
	}
	let admin = common.join("worktrees").join(name);
	fs::create_dir_all(&admin)?;
	fs::write(path.join(".git"), format!("gitdir: {}\n", git_metadata_path(&admin)))?;
	fs::write(admin.join("gitdir"), format!("{}\n", git_metadata_path(&path.join(".git"))))?;
	fs::write(admin.join("commondir"), "../..\n")?;
	fs::write(admin.join("HEAD"), format!("{head}\n"))?;
	Ok(admin)
}

/// Add owner rwx to real ancestor dirs under `root`; false at the first
/// missing/non-dir.
fn unlock_parents(root: &Path, path: &Path, open: &mut HashSet<PathBuf>) -> Result<bool> {
	let pending: Vec<_> = path
		.ancestors()
		.skip(1)
		.take_while(|d| d.starts_with(root) && !open.contains(*d))
		.collect();
	for dir in pending.into_iter().rev() {
		if !unlock_dir(dir)? {
			return Ok(false);
		}
		open.insert(dir.to_path_buf());
	}
	Ok(true)
}

/// Remove inside a clone, unlocking owner bits once on `PermissionDenied`.
fn force_remove(root: &Path, path: &Path) -> Result<()> {
	let err = match remove_existing(path) {
		Err(Error::Io(e)) if e.kind() == ErrorKind::PermissionDenied => e,
		result => return result,
	};
	if !unlock_parents(root, path, &mut HashSet::new())? {
		return Err(err.into());
	}
	unlock_tree(path)?;
	remove_existing(path)
}

fn unlock_tree(dir: &Path) -> Result<()> {
	if unlock_dir(dir)? {
		for entry in fs::read_dir(dir)? {
			let entry = entry?;
			if entry.file_type()?.is_dir() {
				unlock_tree(&entry.path())?;
			}
		}
	}
	Ok(())
}

fn unlock_dir(path: &Path) -> Result<bool> {
	match fs::symlink_metadata(path) {
		Ok(meta) if meta.is_dir() => {
			#[cfg(unix)]
			{
				use std::os::unix::fs::PermissionsExt;
				let mode = meta.permissions().mode();
				if mode & 0o700 != 0o700 {
					fs::set_permissions(path, fs::Permissions::from_mode(mode | 0o700))?;
				}
			}
			Ok(true)
		},
		Ok(_) => Ok(false),
		Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
		Err(e) => Err(e.into()),
	}
}

fn cleanup_worktree_add(path: &Path, common: &Path) {
	let admin = registered_admin(&path.join(".git")).ok().flatten();
	let _ = force_remove(path, path);
	if let Some(a) = admin.filter(|a| a.starts_with(common.join("worktrees"))) {
		let _ = fs::remove_dir_all(a);
	}
}

fn remove_existing(path: &Path) -> Result<()> {
	match fs::symlink_metadata(path) {
		Ok(meta) if meta.is_dir() => fs::remove_dir_all(path)?,
		Ok(_) => fs::remove_file(path)?,
		Err(e) if e.kind() == ErrorKind::NotFound => {},
		Err(e) => return Err(e.into()),
	}
	Ok(())
}

/// Remove empty ancestor dirs from `parent` up to `root` (staying inside
/// `scope` when non-empty).
fn prune_empty_parents(
	root: &Path,
	mut parent: Option<&Path>,
	scope: &BTreeSet<String>,
) -> Result<()> {
	while let Some(dir) = parent {
		if dir == root {
			break;
		}
		if !scope.is_empty() {
			let Ok(rel) = dir.strip_prefix(root) else {
				break;
			};
			let rel = rel.to_string_lossy().replace('\\', "/");
			if !scope.iter().any(|p| {
				*p == rel
					|| rel
						.strip_prefix(p.as_str())
						.is_some_and(|r| r.starts_with('/'))
			}) {
				break;
			}
		}
		match fs::remove_dir(dir) {
			Ok(()) => parent = dir.parent(),
			Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::DirectoryNotEmpty) => break,
			Err(e) => return Err(e.into()),
		}
	}
	Ok(())
}

fn branch_is_checked_out(common: &Path, full_ref: &str) -> bool {
	let expected = format!("ref: {full_ref}");
	fs::read_to_string(common.join("HEAD")).is_ok_and(|h| h.trim() == expected)
		|| fs::read_dir(common.join("worktrees")).is_ok_and(|es| {
			es.filter_map(std::result::Result::ok)
				.any(|e| fs::read_to_string(e.path().join("HEAD")).is_ok_and(|h| h.trim() == expected))
		})
}

fn tracked_worktree_dirty(repo: &GitRepo) -> Result<bool> {
	let gix = repo.gix()?;
	let index = load_index_or_head(&gix, "git worktree remove")?;
	let mut filter = WorktreeFilter::staging(&gix, "git worktree remove")?;
	for entry in index.entries() {
		let p = entry.path(&index).to_str_lossy();
		if worktree_id(&gix, &mut filter, repo.root(), &p, entry.mode)? != Some(entry.id) {
			return Ok(true);
		}
	}
	Ok(false)
}

fn registered_admin(git_entry: &Path) -> Result<Option<PathBuf>> {
	let text = fs::read_to_string(git_entry)?;
	let Some(raw) = text.trim().strip_prefix("gitdir:") else {
		return Ok(None);
	};
	let admin = normalize_path(
		&git_entry
			.parent()
			.unwrap_or_else(|| Path::new("."))
			.join(raw.trim()),
	);
	let back = fs::read_to_string(admin.join("gitdir")).unwrap_or_default();
	Ok((canonical_or_norm(Path::new(back.trim())) == canonical_or_norm(git_entry)).then_some(admin))
}

#[cfg(test)]
mod tests {
	use std::process::Command;

	use tempfile::TempDir;

	use super::*;
	use crate::types::CommitAuthor;
	#[cfg(unix)]
	use crate::types::CommitHookSession;

	fn git(dir: &Path, args: &[&str]) -> String {
		let output = Command::new("git")
			.arg("-C")
			.arg(dir)
			.args(args)
			.output()
			.unwrap();
		assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
		String::from_utf8(output.stdout)
			.unwrap()
			.trim_end()
			.to_owned()
	}

	fn fixture() -> (TempDir, GitRepo) {
		let temp = tempfile::tempdir().unwrap();
		git(temp.path(), &["init", "-q", "-b", "main"]);
		git(temp.path(), &["config", "user.name", "Test"]);
		git(temp.path(), &["config", "user.email", "test@example.com"]);
		// gix reads the developer's `~/.gitconfig`, where a global
		// `core.hooksPath` would redirect hook lookup away from this fixture.
		git(temp.path(), &["config", "core.hooksPath", ".git/hooks"]);
		// Assertions compare exact worktree bytes; Git for Windows' system
		// `core.autocrlf=true` would check them out as CRLF. Tests covering
		// line-ending conversion opt back in explicitly.
		git(temp.path(), &["config", "core.autocrlf", "false"]);
		fs::write(temp.path().join("a"), "one\n").unwrap();
		fs::write(temp.path().join("b"), "two\n").unwrap();
		git(temp.path(), &["add", "."]);
		git(temp.path(), &["commit", "-qm", "base"]);
		let repo = GitRepo::require(temp.path()).unwrap();
		(temp, repo)
	}

	#[test]
	fn mutate_stage_commit_amend_and_empty() {
		let (temp, repo) = fixture();
		fs::write(temp.path().join("a"), "changed\n").unwrap();
		fs::write(temp.path().join("new"), "new\n").unwrap();
		repo.stage_files(&["a".into()]).unwrap();
		assert_eq!(git(temp.path(), &["status", "--porcelain"]), "M  a\n?? new");
		let first = repo
			.commit_create("change", &CommitOptions {
				author: Some(CommitAuthor {
					name:  "Other".into(),
					email: "other@example.com".into(),
					date:  Some("2020-01-02T03:04:05Z".into()),
				}),
				..Default::default()
			})
			.unwrap();
		assert_eq!(git(temp.path(), &["rev-parse", "HEAD"]), first);
		assert_eq!(
			git(temp.path(), &["show", "-s", "--format=%an <%ae>", "HEAD"]),
			"Other <other@example.com>"
		);
		assert!(
			repo
				.commit_create("empty", &CommitOptions::default())
				.is_err()
		);
		fs::write(temp.path().join("a"), "amended\n").unwrap();
		repo.stage_files(&["a".into()]).unwrap();
		let amended = repo
			.commit_create("amended", &CommitOptions { amend: true, ..Default::default() })
			.unwrap();
		assert_ne!(first, amended);
		assert_eq!(git(temp.path(), &["rev-list", "--count", "HEAD"]), "2");
		repo.stage_files(&[]).unwrap();
		assert_eq!(git(temp.path(), &["status", "--porcelain"]), "A  new");
		repo.unstage(&[]).unwrap();
		assert_eq!(git(temp.path(), &["status", "--porcelain"]), "?? new");
	}

	/// Build `<git_dir>/alt-index` from HEAD plus a changed `a`, leaving the
	/// repository's own index untouched.
	fn alternate_index(temp: &TempDir) -> PathBuf {
		let alt = temp.path().join(".git").join("alt-index");
		let alt_str = alt.to_str().unwrap();
		let blob = {
			fs::write(temp.path().join("a.tmp"), "alt\n").unwrap();
			let id = git(temp.path(), &["hash-object", "-w", "a.tmp"]);
			fs::remove_file(temp.path().join("a.tmp")).unwrap();
			id
		};
		let run = |args: &[&str]| {
			let output = Command::new("git")
				.arg("-C")
				.arg(temp.path())
				.args(args)
				.env("GIT_INDEX_FILE", alt_str)
				.output()
				.unwrap();
			assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
		};
		run(&["read-tree", "HEAD"]);
		run(&["update-index", "--cacheinfo", &format!("100644,{blob},a")]);
		alt
	}

	#[test]
	fn commit_from_alternate_index_leaves_real_index_untouched() {
		let (temp, repo) = fixture();
		fs::write(temp.path().join("b"), "staged\n").unwrap();
		git(temp.path(), &["add", "b"]);
		let real_index = temp.path().join(".git").join("index");
		let before = fs::read(&real_index).unwrap();
		let alt = alternate_index(&temp);
		let head = git(temp.path(), &["rev-parse", "HEAD"]);
		let id = repo
			.commit_create("alt", &CommitOptions {
				index_path: Some(alt),
				expected_head: Some(head),
				..Default::default()
			})
			.unwrap();
		assert_eq!(git(temp.path(), &["rev-parse", "HEAD"]), id);
		assert_eq!(git(temp.path(), &["show", "HEAD:a"]), "alt");
		assert_eq!(git(temp.path(), &["show", "HEAD:b"]), "two");
		assert_eq!(fs::read(&real_index).unwrap(), before);
		let missing = repo.commit_create("missing", &CommitOptions {
			index_path: Some(temp.path().join(".git").join("nope")),
			allow_empty: true,
			..Default::default()
		});
		assert!(missing.is_err());
		assert_eq!(git(temp.path(), &["rev-parse", "HEAD"]), id);
	}

	#[test]
	fn commit_expected_head_mismatch_is_head_moved() {
		let (temp, repo) = fixture();
		let base = git(temp.path(), &["rev-parse", "HEAD"]);
		git(temp.path(), &["commit", "-q", "--allow-empty", "-m", "moved"]);
		let moved = git(temp.path(), &["rev-parse", "HEAD"]);
		let alt = alternate_index(&temp);
		for amend in [false, true] {
			let err = repo
				.commit_create("stale", &CommitOptions {
					index_path: Some(alt.clone()),
					expected_head: Some(base.clone()),
					amend,
					..Default::default()
				})
				.unwrap_err();
			assert_eq!(err.kind(), "HeadMoved");
			assert!(matches!(&err, Error::HeadMoved { expected, actual }
				if *expected == base && actual.as_deref() == Some(moved.as_str())));
			assert_eq!(git(temp.path(), &["rev-parse", "HEAD"]), moved);
		}
	}

	#[cfg(unix)]
	#[test]
	fn commit_hooks_see_alternate_index() {
		use std::os::unix::fs::PermissionsExt;
		let (temp, repo) = fixture();
		let hook = temp.path().join(".git").join("hooks").join("pre-commit");
		fs::create_dir_all(hook.parent().unwrap()).unwrap();
		let seen = temp.path().join(".git").join("seen-index");
		fs::write(
			&hook,
			format!("#!/bin/sh\nprintf %s \"$GIT_INDEX_FILE\" > '{}'\n", seen.display()),
		)
		.unwrap();
		fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
		let alt = alternate_index(&temp);
		repo
			.commit_create("hooked", &CommitOptions {
				index_path: Some(alt.clone()),
				..Default::default()
			})
			.unwrap();
		assert_eq!(fs::read_to_string(&seen).unwrap(), alt.to_str().unwrap());
	}

	#[cfg(unix)]
	#[test]
	fn commit_no_verify_skips_rejecting_hooks() {
		use std::os::unix::fs::PermissionsExt;
		let (temp, repo) = fixture();
		let hooks = temp.path().join(".git").join("hooks");
		fs::create_dir_all(&hooks).unwrap();
		for name in ["pre-commit", "commit-msg"] {
			let hook = hooks.join(name);
			fs::write(&hook, "#!/bin/sh\nexit 1\n").unwrap();
			fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
		}
		let head = git(temp.path(), &["rev-parse", "HEAD"]);
		let options = CommitOptions { allow_empty: true, ..Default::default() };
		repo.commit_create("verified", &options).unwrap_err();
		assert_eq!(git(temp.path(), &["rev-parse", "HEAD"]), head);
		let id = repo
			.commit_create("unverified", &CommitOptions { no_verify: true, ..options })
			.unwrap();
		assert_eq!(git(temp.path(), &["rev-parse", "HEAD"]), id);
	}

	#[cfg(unix)]
	fn install_hook(temp: &TempDir, name: &str, body: &str) {
		let hooks = temp.path().join(".git").join("hooks");
		fs::create_dir_all(&hooks).unwrap();
		write_hook(&hooks.join(name), body, true);
	}

	#[cfg(unix)]
	fn session(id: &str) -> Option<CommitHookSession> {
		Some(CommitHookSession {
			session_id:   id.into(),
			session_file: "/tmp/sess.jsonl".into(),
			tool_call_id: "call".into(),
		})
	}

	/// With a hook session, `prepare-commit-msg` runs after `pre-commit` and
	/// before `commit-msg` with `<file> message`, its edit reaches the commit
	/// and `.git/COMMIT_EDITMSG`, and `--no-verify` skips the other two but not
	/// this one, as under `git commit -m`.
	#[cfg(unix)]
	#[test]
	fn session_commit_runs_prepare_commit_msg_like_git_commit() {
		let (temp, repo) = fixture();
		let log = temp.path().join(".git").join("order");
		let editmsg = temp.path().join(".git").join("COMMIT_EDITMSG");
		install_hook(&temp, "pre-commit", &format!("echo pre-commit >> '{}'", log.display()));
		install_hook(
			&temp,
			"commit-msg",
			&format!(
				"echo \"commit-msg $(grep -c Trailer '{}')\" >> '{}'\nprintf 'X: y' >> \"$1\"",
				editmsg.display(),
				log.display()
			),
		);
		install_hook(
			&temp,
			"prepare-commit-msg",
			&format!(
				"echo \"prepare-commit-msg $2\" >> '{}'\nprintf 'Trailer: yes\\n' >> \"$1\"",
				log.display()
			),
		);
		let options =
			CommitOptions { allow_empty: true, hook_session: session("s"), ..Default::default() };
		repo.commit_create("subject\n\n", &options).unwrap();
		assert_eq!(
			fs::read_to_string(&log).unwrap(),
			"pre-commit\nprepare-commit-msg message\ncommit-msg 1\n"
		);
		assert_eq!(git(temp.path(), &["log", "-1", "--format=%B"]), "subject\n\nTrailer: yes\nX: y");
		assert_eq!(fs::read_to_string(&editmsg).unwrap(), "subject\n\nTrailer: yes\nX: y\n");

		fs::remove_file(&log).unwrap();
		repo
			.commit_create("again\n\n", &CommitOptions { no_verify: true, ..options })
			.unwrap();
		assert_eq!(fs::read_to_string(&log).unwrap(), "prepare-commit-msg message\n");
	}

	/// Callers without a hook session keep the base behaviour: no
	/// `prepare-commit-msg`, the message untouched.
	#[cfg(unix)]
	#[test]
	fn commit_without_hook_session_skips_prepare_commit_msg() {
		let (temp, repo) = fixture();
		install_hook(&temp, "prepare-commit-msg", "exit 1");
		repo
			.commit_create("plain", &CommitOptions { allow_empty: true, ..Default::default() })
			.unwrap();
		assert_eq!(git(temp.path(), &["log", "-1", "--format=%B"]), "plain");
	}

	#[cfg(unix)]
	#[test]
	fn rejecting_prepare_commit_msg_aborts_the_session_commit() {
		let (temp, repo) = fixture();
		install_hook(&temp, "prepare-commit-msg", "exit 1");
		let head = git(temp.path(), &["rev-parse", "HEAD"]);
		repo
			.commit_create("rejected", &CommitOptions {
				allow_empty: true,
				hook_session: session("s"),
				..Default::default()
			})
			.unwrap_err();
		assert_eq!(git(temp.path(), &["rev-parse", "HEAD"]), head);
	}

	/// A trailer stamper keyed on `GIT_EDITOR=:` and `PI_SESSION_ID` gets its
	/// trailer into the committed message.
	#[cfg(unix)]
	#[test]
	fn session_commit_gets_trailer_from_editor_keyed_hook() {
		let (temp, repo) = fixture();
		install_hook(
			&temp,
			"prepare-commit-msg",
			"[ \"$GIT_EDITOR\" = : ] && [ -n \"$PI_SESSION_ID\" ] && printf '\\nAgent-Session: x\\n' \
			 >> \"$1\"\nexit 0",
		);
		repo
			.commit_create("subject\n", &CommitOptions {
				allow_empty: true,
				hook_session: session("s"),
				..Default::default()
			})
			.unwrap();
		assert_eq!(git(temp.path(), &["log", "-1", "--format=%B"]), "subject\n\nAgent-Session: x");
	}

	/// A hook that leaves the message without its final newline still yields
	/// a commit object ending in one, as git writes it.
	#[cfg(unix)]
	#[test]
	fn session_commit_ends_hook_edited_message_with_newline() {
		let (temp, repo) = fixture();
		install_hook(&temp, "prepare-commit-msg", "printf 'rewritten' > \"$1\"");
		repo
			.commit_create("subject\n", &CommitOptions {
				allow_empty: true,
				hook_session: session("s"),
				..Default::default()
			})
			.unwrap();
		let raw = Command::new("git")
			.arg("-C")
			.arg(temp.path())
			.args(["cat-file", "commit", "HEAD"])
			.output()
			.unwrap()
			.stdout;
		assert!(raw.ends_with(b"rewritten\n"), "commit object: {:?}", String::from_utf8_lossy(&raw));
	}

	#[cfg(unix)]
	#[test]
	fn session_commit_refuses_message_emptied_by_hook() {
		let (temp, repo) = fixture();
		let head = git(temp.path(), &["rev-parse", "HEAD"]);
		for body in [": > \"$1\"", "printf ' \\t\\r\\n\\n' > \"$1\""] {
			install_hook(&temp, "prepare-commit-msg", body);
			let err = repo
				.commit_create("subject", &CommitOptions {
					allow_empty: true,
					hook_session: session("s"),
					..Default::default()
				})
				.unwrap_err();
			assert!(
				err.to_string()
					.contains("Aborting commit due to empty commit message.")
			);
			assert_eq!(git(temp.path(), &["rev-parse", "HEAD"]), head);
		}
	}

	/// A hook session reaches every commit hook with `GIT_EDITOR=:` and the
	/// agent markers. The parent's own values differ: the test re-runs itself
	/// with `parent` in all three, so it fails without the overlay whatever
	/// environment the runner has.
	#[cfg(unix)]
	#[test]
	fn commit_hooks_see_hook_session_env() {
		const TEST: &str = "git::mutate::tests::commit_hooks_see_hook_session_env";
		if std::env::var_os("OMP_VCS_HOOK_ENV_CHILD").is_none() {
			let output = Command::new(std::env::current_exe().unwrap())
				.args(["--exact", TEST])
				.env("OMP_VCS_HOOK_ENV_CHILD", "1")
				.env("OMPCODE", "parent")
				.env("CLAUDECODE", "parent")
				.env("GIT_EDITOR", "parent")
				.output()
				.unwrap();
			let stdout = String::from_utf8_lossy(&output.stdout);
			// A renamed test would run nothing and pass.
			assert!(
				output.status.success() && stdout.contains(" 1 passed;"),
				"{stdout}{}",
				String::from_utf8_lossy(&output.stderr)
			);
			return;
		}
		let (temp, repo) = fixture();
		let log = temp.path().join(".git").join("env");
		let names = ["pre-commit", "prepare-commit-msg", "commit-msg", "post-commit"];
		for name in names {
			install_hook(
				&temp,
				name,
				&format!(
					"echo \"{name} $PI_SESSION_ID $GIT_EDITOR $OMPCODE $CLAUDECODE\" >> '{}'",
					log.display()
				),
			);
		}
		repo
			.commit_create("hooked", &CommitOptions {
				allow_empty: true,
				hook_session: session("sess"),
				..Default::default()
			})
			.unwrap();
		let expected: String = names
			.iter()
			.map(|name| format!("{name} sess : 1 1\n"))
			.collect();
		assert_eq!(fs::read_to_string(&log).unwrap(), expected);
	}

	/// Compare native and helper hook environments with an unset, relative, or
	/// non-UTF-8 `GIT_EXEC_PATH`. The PATH entry must work even after the hook
	/// changes directories, and the exported bytes must stay intact.
	#[cfg(unix)]
	#[test]
	fn commit_hooks_see_git_exec_path_like_git_commit() {
		use std::os::unix::ffi::OsStrExt;
		const TEST: &str = "git::mutate::tests::commit_hooks_see_git_exec_path_like_git_commit";
		if std::env::var_os("OMP_VCS_HOOK_EXEC_PATH_CHILD").is_none() {
			let relative = OsStr::new("relative-git-exec");
			let non_utf8 = OsStr::from_bytes(b"/tmp/git-exec-\xff");
			for exec_path in [None, Some(relative), Some(non_utf8)] {
				let mut command = Command::new(std::env::current_exe().unwrap());
				command
					.args(["--exact", TEST])
					.env("OMP_VCS_HOOK_EXEC_PATH_CHILD", "1")
					.env_remove("GIT_EXEC_PATH");
				if let Some(exec_path) = exec_path {
					command.env("GIT_EXEC_PATH", exec_path);
				}
				let output = command.output().unwrap();
				let stdout = String::from_utf8_lossy(&output.stdout);
				// A renamed test would run nothing and pass.
				assert!(
					output.status.success() && stdout.contains(" 1 passed;"),
					"GIT_EXEC_PATH={exec_path:?}: {stdout}{}",
					String::from_utf8_lossy(&output.stderr)
				);
			}
			return;
		}
		let (temp, _) = fixture();
		// Git can spell a symlinked temp root (such as /var on macOS)
		// differently.
		let root = fs::canonicalize(temp.path()).unwrap();
		let repo = GitRepo::require(&root).unwrap();
		let log = temp.path().join(".git").join("env");
		install_hook(
			&temp,
			"pre-commit",
			&format!(
				"printf '%s\\n%s\\n' \"${{GIT_EXEC_PATH-unset}}\" \"$PATH\" > '{}'",
				log.display()
			),
		);
		git(&root, &["commit", "-q", "--allow-empty", "-m", "native"]);
		let native = fs::read(&log).unwrap();
		assert!(!native.starts_with(b"unset\n"), "{}", String::from_utf8_lossy(&native));
		let alt = alternate_index(&temp);
		repo
			.commit_create("helper", &CommitOptions {
				allow_empty: true,
				index_path: Some(alt),
				..Default::default()
			})
			.unwrap();
		assert_eq!(fs::read(&log).unwrap(), native);
	}

	/// Config-defined hooks (`hook.<id>.event`, git 2.54+) run exactly when
	/// `git commit` runs them; older git ignores them on both paths.
	#[cfg(unix)]
	#[test]
	fn commit_runs_config_defined_hooks_like_git_commit() {
		let (temp, repo) = fixture();
		let options = CommitOptions { allow_empty: true, ..Default::default() };
		git(temp.path(), &["config", "hook.trailer.event", "commit-msg"]);
		git(temp.path(), &["config", "hook.trailer.command", "printf '\\nHook: ran\\n' >> \"$1\""]);
		git(temp.path(), &["commit", "-q", "--allow-empty", "-m", "subject"]);
		let expected = git(temp.path(), &["log", "-1", "--format=%B"]);
		repo.commit_create("subject\n", &options).unwrap();
		assert_eq!(git(temp.path(), &["log", "-1", "--format=%B"]), expected);

		git(temp.path(), &["config", "hook.policy.event", "pre-commit"]);
		git(temp.path(), &["config", "hook.policy.command", "exit 1"]);
		let git_rejects = !Command::new("git")
			.arg("-C")
			.arg(temp.path())
			.args(["commit", "-q", "--allow-empty", "-m", "policy"])
			.status()
			.unwrap()
			.success();
		let head = git(temp.path(), &["rev-parse", "HEAD"]);
		// The cached gix handle snapshots config at first use.
		let repo = GitRepo::require(temp.path()).unwrap();
		assert_eq!(repo.commit_create("policy", &options).is_err(), git_rejects);
		assert_eq!(git(temp.path(), &["rev-parse", "HEAD"]) == head, git_rejects);
	}

	#[cfg(unix)]
	#[test]
	fn rejecting_hook_reports_stdout_and_stderr_in_order() {
		use std::os::unix::fs::PermissionsExt;
		let (temp, repo) = fixture();
		let hooks = temp.path().join(".git").join("hooks");
		fs::create_dir_all(&hooks).unwrap();
		let hook = hooks.join("pre-commit");
		fs::write(
			&hook,
			"#!/bin/sh\necho start >&2\necho 'some-hook....Failed'\necho 'files were modified' \
			 >&2\nexit 3\n",
		)
		.unwrap();
		fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
		let err = repo
			.commit_create("rejected", &CommitOptions { allow_empty: true, ..Default::default() })
			.unwrap_err();
		let Error::Cli { exit_code, ref stderr, .. } = err else {
			panic!("expected a hook failure, got {err:?}");
		};
		assert_eq!(exit_code, 3);
		assert_eq!(stderr, "start\nsome-hook....Failed\nfiles were modified\n");
		assert_eq!(err.to_string(), "start\nsome-hook....Failed\nfiles were modified");
	}

	#[cfg(unix)]
	#[test]
	fn commit_respects_configured_signing_and_refuses_failed_signatures() {
		let (temp, _) = fixture();
		// A pre-1973 author date: git rejects a bare `<seconds> <offset>` under
		// nine digits, so the amend below proves the raw date reaches the
		// signed commit intact.
		git(temp.path(), &["commit", "-q", "--amend", "--no-edit", "--date=@86400 +0130"]);
		let key = temp.path().join("signing-key");
		let output = Command::new("ssh-keygen")
			.args(["-q", "-t", "ed25519", "-N", "", "-f"])
			.arg(&key)
			.output()
			.unwrap();
		assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
		let signers = temp.path().join("allowed-signers");
		fs::write(
			&signers,
			format!("test@example.com {}\n", fs::read_to_string(key.with_extension("pub")).unwrap()),
		)
		.unwrap();
		git(temp.path(), &["config", "gpg.format", "ssh"]);
		git(temp.path(), &["config", "user.signingkey", key.to_str().unwrap()]);
		git(temp.path(), &["config", "gpg.ssh.allowedSignersFile", signers.to_str().unwrap()]);
		git(temp.path(), &["config", "commit.gpgsign", "true"]);
		let repo = GitRepo::require(temp.path()).unwrap();
		let identity = |rev: &str| {
			git(temp.path(), &["log", "-1", "--date=raw", "--format=%an|%ae|%ad|%cn|%ce", rev])
		};

		fs::write(temp.path().join("a"), "amended\n").unwrap();
		repo.stage_files(&["a".into()]).unwrap();
		let amended = repo
			.commit_create("signed amend", &CommitOptions { amend: true, ..Default::default() })
			.unwrap();
		assert_eq!(git(temp.path(), &["rev-parse", "HEAD"]), amended);
		git(temp.path(), &["verify-commit", "HEAD"]);
		assert_eq!(identity("HEAD"), "Test|test@example.com|86400 +0130|Test|test@example.com");
		assert_eq!(git(temp.path(), &["rev-list", "--count", "HEAD"]), "1");

		let message = "subject ünïcode\n\nbody line\n";
		fs::write(temp.path().join("b"), "signed\n").unwrap();
		repo.stage_files(&["b".into()]).unwrap();
		let signed = repo
			.commit_create(message, &CommitOptions::default())
			.unwrap();
		assert_eq!(git(temp.path(), &["rev-parse", "HEAD"]), signed);
		git(temp.path(), &["verify-commit", "HEAD"]);
		assert_eq!(git(temp.path(), &["rev-parse", "HEAD^"]), amended);
		let raw = git(temp.path(), &["cat-file", "commit", "HEAD"]);
		assert!(raw.ends_with(&format!("\n\n{}", message.trim_end())), "{raw}");

		git(temp.path(), &["config", "user.signingkey", "/no-such-signing-key"]);
		fs::write(temp.path().join("a"), "must not commit\n").unwrap();
		repo.stage_files(&["a".into()]).unwrap();
		let error = repo
			.commit_create("failed signer", &CommitOptions::default())
			.unwrap_err();
		assert!(matches!(error, Error::Cli { .. }), "{error:?}");
		assert_eq!(git(temp.path(), &["rev-parse", "HEAD"]), signed);

		// Git refuses a malformed boolean; committing unsigned instead would
		// silently drop the signature the user asked for.
		git(temp.path(), &["config", "commit.gpgsign", "sometimes"]);
		let repo = GitRepo::require(temp.path()).unwrap();
		assert!(
			repo
				.commit_create("malformed config", &CommitOptions::default())
				.is_err()
		);
		assert_eq!(git(temp.path(), &["rev-parse", "HEAD"]), signed);

		git(temp.path(), &["config", "commit.gpgsign", "false"]);
		let repo = GitRepo::require(temp.path()).unwrap();
		repo
			.commit_create("unsigned by choice", &CommitOptions::default())
			.unwrap();
		assert!(!git(temp.path(), &["cat-file", "-p", "HEAD"]).contains("\ngpgsig "));
	}

	/// Staged entries record the file's stat so later status calls can skip
	/// re-hashing them; a zeroed stat would force a content check every time.
	/// A file changed in the second staging began could change again within
	/// that second without its stat changing, so it records none.
	#[test]
	fn stage_files_records_the_stat_cache_unless_racy() {
		let (temp, repo) = fixture();
		let set_mtime = |path: &str, when: std::time::SystemTime| {
			fs::OpenOptions::new()
				.write(true)
				.open(temp.path().join(path))
				.and_then(|file| file.set_modified(when))
				.unwrap();
		};
		let now = std::time::SystemTime::now();
		fs::write(temp.path().join("a"), "changed content\n").unwrap();
		set_mtime("a", now - std::time::Duration::from_secs(30));
		set_mtime("b", now + std::time::Duration::from_secs(60));
		repo.stage_files(&[]).unwrap();
		let index = gix::open(temp.path()).unwrap().open_index().unwrap();
		let stat = |path: &str| index.entry_by_path(path.into()).unwrap().stat;
		let size = fs::metadata(temp.path().join("a")).unwrap().len();
		assert_eq!(u64::from(stat("a").size), size, "a records its size");
		assert_ne!(stat("a").mtime, gix::index::entry::stat::Time::default(), "a records its mtime");
		assert_eq!(stat("b"), gix::index::entry::Stat::default(), "a racy stat is not recorded");
		assert_eq!(git(temp.path(), &["status", "--porcelain"]), "M  a");
	}

	#[test]
	fn stage_applies_worktree_to_git_filters() {
		// Regression: staging stored raw worktree bytes, so under
		// `*.cmd text eol=crlf` a CRLF checkout staged a CRLF blob over the LF
		// HEAD blob. `stage_files(&[])` re-stages every tracked path, so every
		// untouched .cmd file surfaced as modified in both index and worktree.
		let (temp, repo) = fixture();
		fs::write(temp.path().join(".gitattributes"), "*.cmd text eol=crlf\n").unwrap();
		fs::write(temp.path().join("run.cmd"), "echo one\r\necho two\r\n").unwrap();
		git(temp.path(), &["add", "."]);
		git(temp.path(), &["commit", "-qm", "crlf"]);
		assert_eq!(git(temp.path(), &["status", "--porcelain"]), "");

		repo.stage_files(&[]).unwrap();
		assert_eq!(git(temp.path(), &["status", "--porcelain"]), "");

		fs::write(temp.path().join("run.cmd"), "echo one\r\necho three\r\n").unwrap();
		repo.stage_files(&["run.cmd".into()]).unwrap();
		assert_eq!(git(temp.path(), &["status", "--porcelain"]), "M  run.cmd");
		assert_eq!(git(temp.path(), &["show", ":run.cmd"]), "echo one\necho three");
	}

	#[test]
	fn stage_all_skips_nested_gitignore_like_git_add() {
		let (temp, repo) = fixture();
		fs::create_dir_all(temp.path().join("tests/e2e/screenshots")).unwrap();
		fs::write(temp.path().join("tests/e2e/.gitignore"), "screenshots/\ntest-results/\n").unwrap();
		fs::write(temp.path().join("tests/e2e/screenshots/homepage.png"), "png").unwrap();
		fs::write(temp.path().join("tests/e2e/visible.txt"), "ok\n").unwrap();
		repo.stage_files(&[]).unwrap();
		let status = git(temp.path(), &["status", "--porcelain"]);
		assert!(!status.contains("screenshots"), "nested-ignored screenshot was staged:\n{status}");
		assert!(
			status.contains("tests/e2e/.gitignore"),
			"gitignore itself should be staged:\n{status}"
		);
		assert!(
			status.contains("tests/e2e/visible.txt"),
			"unignored sibling should be staged:\n{status}"
		);
	}

	#[test]
	fn stage_explicit_ignored_file_is_skipped() {
		let (temp, repo) = fixture();
		fs::write(temp.path().join(".gitignore"), "secret\n").unwrap();
		fs::write(temp.path().join("secret"), "x\n").unwrap();
		fs::write(temp.path().join("visible"), "y\n").unwrap();
		repo
			.stage_files(&["secret".into(), "visible".into()])
			.unwrap();
		let status = git(temp.path(), &["status", "--porcelain"]);
		assert!(!status.contains("secret"), "explicit ignored path was staged:\n{status}");
		assert!(status.contains("visible"), "explicit unignored path should be staged:\n{status}");
	}

	#[test]
	fn stage_dot_pathspec_matches_repository_root() {
		let (temp, repo) = fixture();
		fs::write(temp.path().join("a"), "changed\n").unwrap();
		fs::write(temp.path().join(".gitignore"), "secret\n").unwrap();
		fs::write(temp.path().join("visible"), "visible\n").unwrap();
		fs::write(temp.path().join("secret"), "secret\n").unwrap();

		repo.stage_files(&[".".into()]).unwrap();
		let status = git(temp.path(), &["status", "--porcelain"]);
		assert!(status.contains("M  a"), "tracked root file should be staged:\n{status}");
		assert!(status.contains("A  visible"), "untracked root file should be staged:\n{status}");
		assert!(
			!git(temp.path(), &["ls-files"])
				.lines()
				.any(|path| path == "secret"),
			"ignored root file must stay untracked"
		);
	}

	#[test]
	fn stage_dot_prefixed_directory_pathspec_is_scoped() {
		let (temp, repo) = fixture();
		fs::create_dir(temp.path().join("dir")).unwrap();
		fs::write(temp.path().join("dir/tracked"), "base\n").unwrap();
		git(temp.path(), &["add", "--", "dir/tracked"]);
		git(temp.path(), &["commit", "-qm", "directory"]);
		fs::write(temp.path().join("dir/tracked"), "changed\n").unwrap();
		fs::write(temp.path().join("dir/new"), "new\n").unwrap();
		fs::write(temp.path().join("outside"), "outside\n").unwrap();

		repo.stage_files(&["./dir".into()]).unwrap();
		let status = git(temp.path(), &["status", "--porcelain"]);
		assert!(status.contains("M  dir/tracked"), "tracked child should be staged:\n{status}");
		assert!(status.contains("A  dir/new"), "untracked child should be staged:\n{status}");
		assert!(status.contains("?? outside"), "unrequested path should stay untracked:\n{status}");
	}

	#[test]
	fn stage_explicit_metachar_directory_is_literal() {
		let (temp, repo) = fixture();
		fs::create_dir(temp.path().join("[x]")).unwrap();
		fs::create_dir(temp.path().join("x")).unwrap();
		fs::write(temp.path().join("[x]/selected"), "selected\n").unwrap();
		fs::write(temp.path().join("x/unselected"), "unselected\n").unwrap();

		repo.stage_files(&["[x]".into()]).unwrap();
		let status = git(temp.path(), &["status", "--porcelain"]);
		assert!(
			status.contains("A  [x]/selected"),
			"literal metacharacter directory should be staged:\n{status}"
		);
		assert!(
			status.contains("?? x/"),
			"pattern lookalike directory should stay untracked:\n{status}"
		);
	}

	#[cfg(target_os = "macos")]
	#[test]
	fn stage_all_does_not_add_nfd_duplicate_of_nfc_index_path() {
		let (temp, repo) = fixture();
		let nfc = "caf\u{e9}.txt";
		let nfd = "cafe\u{301}.txt";
		fs::write(temp.path().join(nfc), "hello\n").unwrap();
		git(temp.path(), &["add", "--", nfc]);
		git(temp.path(), &["commit", "-qm", "accent"]);
		let before = git(temp.path(), &["ls-files", "-z"]);
		assert!(
			before.split('\0').filter(|p| p.contains("caf")).count() == 1,
			"setup should track one NFC path, got {before:?}"
		);
		assert!(!before.contains('\u{301}'), "git add should store NFC, got {before:?}");

		repo.stage_files(&[]).unwrap();
		assert_eq!(git(temp.path(), &["status", "--porcelain"]), "");
		let after = git(temp.path(), &["ls-files", "-z"]);
		let cafe: Vec<_> = after.split('\0').filter(|p| p.contains("caf")).collect();
		assert_eq!(cafe, [nfc], "native add created a unicode duplicate: {after:?}");

		repo.stage_files(&[nfd.to_owned()]).unwrap();
		assert_eq!(git(temp.path(), &["status", "--porcelain"]), "");
		let after_explicit = git(temp.path(), &["ls-files", "-z"]);
		let cafe: Vec<_> = after_explicit
			.split('\0')
			.filter(|p| p.contains("caf"))
			.collect();
		assert_eq!(cafe, [nfc], "explicit NFD add created a unicode duplicate: {after_explicit:?}");
	}

	#[cfg(unix)]
	#[test]
	fn stage_explicit_hardlink_keeps_unrelated_name() {
		let (temp, repo) = fixture();
		fs::hard_link(temp.path().join("a"), temp.path().join("link")).unwrap();
		repo.stage_files(&["link".into()]).unwrap();
		let files = git(temp.path(), &["ls-files"]);
		assert!(files.contains('a'), "tracked original must remain:\n{files}");
		assert!(
			files.contains("link"),
			"unrelated hardlink name must be staged as its own path:\n{files}"
		);
	}

	#[test]
	fn stage_keeps_distinct_nfc_and_nfd_when_precompose_is_off() {
		let temp = tempfile::tempdir().unwrap();
		git(temp.path(), &["init", "-q", "-b", "main"]);
		git(temp.path(), &["config", "user.name", "Test"]);
		git(temp.path(), &["config", "user.email", "test@example.com"]);
		git(temp.path(), &["config", "core.precomposeunicode", "false"]);
		fs::write(temp.path().join("tracked"), "base\n").unwrap();
		git(temp.path(), &["add", "."]);
		git(temp.path(), &["commit", "-qm", "base"]);
		let repo = GitRepo::require(temp.path()).unwrap();

		let nfc = "caf\u{e9}.txt";
		let nfd = "cafe\u{301}.txt";
		fs::write(temp.path().join(nfc), "nfc\n").unwrap();
		fs::write(temp.path().join(nfd), "nfd\n").unwrap();
		let nfc_body = fs::read_to_string(temp.path().join(nfc)).unwrap();
		let nfd_body = fs::read_to_string(temp.path().join(nfd)).unwrap();
		if nfc_body == nfd_body {
			return;
		}

		git(temp.path(), &["add", "--", nfc]);
		git(temp.path(), &["commit", "-qm", "nfc"]);
		repo.stage_files(&[nfd.to_owned()]).unwrap();
		let files = git(temp.path(), &["ls-files", "-z"]);
		let cafe: Vec<_> = files.split('\0').filter(|p| p.contains("caf")).collect();
		assert_eq!(cafe.len(), 2, "NFC and NFD must stay distinct when precompose is off: {files:?}");
		assert!(cafe.contains(&nfc), "{cafe:?}");
		assert!(cafe.contains(&nfd), "{cafe:?}");
	}

	#[cfg(unix)]
	fn write_hook(path: &Path, body: &str, executable: bool) {
		use std::os::unix::fs::PermissionsExt;
		fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
		let mode = if executable { 0o755 } else { 0o644 };
		fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
	}

	#[cfg(windows)]
	fn write_hook(path: &Path, body: &str, _executable: bool) {
		fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
	}

	#[test]
	fn stage_commit_survives_unadvanced_index_mtime() {
		// Regression: a commit right after staging on the same cached handle used
		// to read a stale in-memory index snapshot when the on-disk index mtime
		// did not advance past the snapshot's (sub-second writes / coarse mtime
		// filesystems), failing with "nothing to commit, working tree clean".
		let (temp, repo) = fixture();
		// Pin the mtime so the snapshot captured while staging and the index the
		// write leaves behind collide on the exact same tick.
		crate::git::pin_index_mtime(&repo);

		fs::write(temp.path().join("a"), "changed\n").unwrap();
		repo.stage_files(&["a".into()]).unwrap();
		// Staging bumped the mtime; forcing it back reproduces the same-tick
		// collision that made gix serve the pre-stage index.
		crate::git::pin_index_mtime(&repo);

		let sha = repo
			.commit_create("change", &CommitOptions::default())
			.unwrap();
		assert_eq!(git(temp.path(), &["rev-parse", "HEAD"]), sha);
		// The commit must carry the staged content, not the stale base index.
		assert_eq!(git(temp.path(), &["show", "HEAD:a"]), "changed");
	}

	#[test]
	fn commit_hooks_match_git_commit_behavior() {
		let (temp, repo) = fixture();
		let hooks = temp.path().join(".git/hooks");
		let pre_commit = hooks.join("pre-commit");
		write_hook(&pre_commit, "echo 'policy says no' >&2\nexit 1", true);
		fs::write(temp.path().join("a"), "blocked\n").unwrap();
		repo.stage_files(&["a".into()]).unwrap();
		let before = git(temp.path(), &["rev-parse", "HEAD"]);
		let error = repo
			.commit_create("blocked", &CommitOptions::default())
			.unwrap_err();
		assert!(matches!(
			&error,
			Error::Cli { stderr, .. } if stderr.contains("policy says no")
		));
		assert_eq!(git(temp.path(), &["rev-parse", "HEAD"]), before);

		fs::remove_file(&pre_commit).unwrap();
		write_hook(
			&hooks.join("commit-msg"),
			"printf 'rewritten subject\\n\\nrewritten body\\n' > \"$1\"",
			true,
		);
		repo
			.commit_create("original", &CommitOptions::default())
			.unwrap();
		assert_eq!(
			git(temp.path(), &["log", "-1", "--pretty=%B"]),
			"rewritten subject\n\nrewritten body"
		);

		fs::write(temp.path().join("b"), "changed again\n").unwrap();
		repo.stage_files(&["b".into()]).unwrap();
		fs::remove_file(hooks.join("commit-msg")).unwrap();
		repo
			.commit_create("missing hook is skipped", &CommitOptions::default())
			.unwrap();

		#[cfg(unix)]
		{
			fs::write(temp.path().join("b"), "one more\n").unwrap();
			repo.stage_files(&["b".into()]).unwrap();
			write_hook(&pre_commit, "echo should-not-run >&2\nexit 1", false);
			repo
				.commit_create("non-executable hook is skipped", &CommitOptions::default())
				.unwrap();
		}
		#[cfg(unix)]
		fs::remove_file(&pre_commit).unwrap();
		repo
			.commit_create("subject\n\nbody\n\n", &CommitOptions {
				allow_empty: true,
				..CommitOptions::default()
			})
			.unwrap();
		assert_eq!(repo.commit_details("HEAD").unwrap().message, "subject\n\nbody\n");
	}

	#[test]
	fn mutate_checkout_branches_and_resets() {
		let (temp, repo) = fixture();
		repo.create_branch("other", "HEAD", false).unwrap();
		fs::write(temp.path().join("a"), "main\n").unwrap();
		repo.stage_files(&["a".into()]).unwrap();
		let main = repo
			.commit_create("main", &CommitOptions::default())
			.unwrap();
		fs::write(temp.path().join("a"), "dirty\n").unwrap();
		assert!(matches!(repo.checkout("other"), Err(Error::Conflict { .. })));
		fs::write(temp.path().join("a"), "main\n").unwrap();
		repo.checkout("other").unwrap();
		assert_eq!(git(temp.path(), &["symbolic-ref", "--short", "HEAD"]), "other");
		repo.checkout("main").unwrap();
		repo.reset(ResetMode::Soft, Some("HEAD^")).unwrap();
		assert!(git(temp.path(), &["status", "--porcelain"]).starts_with("M  a"));
		repo.reset(ResetMode::Hard, Some(&main)).unwrap();
		assert_eq!(git(temp.path(), &["status", "--porcelain"]), "");
		fs::write(temp.path().join("a"), "mixed\n").unwrap();
		repo.stage_files(&["a".into()]).unwrap();
		repo.reset(ResetMode::Mixed, Some("HEAD^")).unwrap();
		assert_eq!(git(temp.path(), &["status", "--porcelain"]), " M a");
		repo.reset(ResetMode::Hard, Some(&main)).unwrap();
		assert!(repo.delete_branch("other", true).unwrap());
		assert!(!repo.delete_branch("missing", true).unwrap());
	}

	#[test]
	fn checkout_restore_and_worktree_remove_honor_autocrlf() {
		// Regression: conflict and dirty checks hashed raw worktree bytes, so a
		// CRLF checkout under `core.autocrlf=true` (the Git for Windows default)
		// read as modified and blocked the next checkout or a non-forced
		// worktree removal, and restore wrote LF where git writes CRLF.
		let (temp, repo) = fixture();
		git(temp.path(), &["config", "core.autocrlf", "true"]);
		repo.create_branch("other", "HEAD", false).unwrap();
		fs::write(temp.path().join("a"), "main\n").unwrap();
		repo.stage_files(&["a".into()]).unwrap();
		repo
			.commit_create("main", &CommitOptions::default())
			.unwrap();
		repo.checkout("other").unwrap();
		assert_eq!(fs::read_to_string(temp.path().join("a")).unwrap(), "one\r\n");
		repo.checkout("main").unwrap();
		assert_eq!(fs::read_to_string(temp.path().join("a")).unwrap(), "main\r\n");
		assert_eq!(git(temp.path(), &["status", "--porcelain"]), "");

		fs::write(temp.path().join("a"), "dirty\r\n").unwrap();
		assert!(matches!(repo.checkout("other"), Err(Error::Conflict { .. })));
		repo
			.restore(&RestoreOptions { files: vec!["a".into()], ..Default::default() })
			.unwrap();
		assert_eq!(fs::read_to_string(temp.path().join("a")).unwrap(), "main\r\n");
		assert_eq!(git(temp.path(), &["status", "--porcelain"]), "");

		let linked = temp.path().join("../linked-autocrlf");
		let _ = fs::remove_dir_all(&linked);
		repo
			.worktree_add(&linked, "main", WorktreeAddOptions {
				detach:       true,
				clone:        WorktreeClone::Off,
				keep_changes: false,
			})
			.unwrap();
		assert_eq!(fs::read_to_string(linked.join("a")).unwrap(), "main\r\n");
		assert!(repo.worktree_remove(&linked, false).unwrap(), "clean CRLF checkout is not dirty");
	}

	#[test]
	fn mutate_clean_and_alternate_index() {
		let (temp, repo) = fixture();
		fs::write(temp.path().join(".gitignore"), "ignored\n").unwrap();
		repo.stage_files(&[".gitignore".into()]).unwrap();
		repo
			.commit_create("ignore", &CommitOptions::default())
			.unwrap();
		fs::write(temp.path().join("ignored"), "x").unwrap();
		fs::write(temp.path().join("untracked"), "x").unwrap();
		repo.clean(&CleanOptions::default()).unwrap();
		assert!(temp.path().join("ignored").exists());
		assert!(!temp.path().join("untracked").exists());
		repo
			.clean(&CleanOptions { ignored_only: true, ..Default::default() })
			.unwrap();
		assert!(!temp.path().join("ignored").exists());
		fs::write(temp.path().join("ignored"), "x").unwrap();
		fs::write(temp.path().join("untracked"), "x").unwrap();
		repo
			.clean(&CleanOptions { include_ignored: true, ..Default::default() })
			.unwrap();
		assert!(!temp.path().join("ignored").exists());
		assert!(!temp.path().join("untracked").exists());
		let alternate = temp.path().join("alternate-index");
		repo.read_tree("HEAD", Some(&alternate)).unwrap();
		assert_eq!(
			repo.write_tree(Some(&alternate)).unwrap(),
			git(temp.path(), &["rev-parse", "HEAD^{tree}"])
		);
	}

	#[test]
	fn clean_respects_nested_ignores_and_preserves_submodules() {
		let (temp, repo) = fixture();
		let outside = tempfile::tempdir().unwrap();
		// 1. Nested gitignore
		let nested = temp.path().join("nested");
		fs::create_dir_all(&nested).unwrap();
		fs::write(nested.join(".gitignore"), "secret.env\n").unwrap();
		repo.stage_files(&["nested/.gitignore".into()]).unwrap();
		repo
			.commit_create("add nested gitignore", &CommitOptions::default())
			.unwrap();
		fs::write(nested.join("secret.env"), "secret\n").unwrap();
		fs::write(nested.join("untracked.txt"), "delete\n").unwrap();

		// 2. Checked-out submodule
		let sub = temp.path().join("sub-repo");
		fs::create_dir_all(&sub).unwrap();
		git(&sub, &["init", "-q", "-b", "main"]);
		git(&sub, &["config", "user.email", "test@example.com"]);
		git(&sub, &["config", "user.name", "test"]);
		fs::write(sub.join("sub-file.txt"), "committed-in-sub\n").unwrap();
		git(&sub, &["add", "."]);
		git(&sub, &["commit", "-qm", "sub init"]);

		git(temp.path(), &[
			"-c",
			"protocol.file.allow=always",
			"submodule",
			"-q",
			"add",
			sub.to_str().unwrap(),
			"my-submodule",
		]);
		git(temp.path(), &["commit", "-qm", "add submodule"]);

		let checked_out_sub = temp.path().join("my-submodule");
		fs::write(checked_out_sub.join("dirty-untracked.txt"), "sub untracked\n").unwrap();
		fs::write(checked_out_sub.join("sub-file.txt"), "sub modified\n").unwrap();

		// 3. Parent untracked file
		fs::write(temp.path().join("parent-untracked.txt"), "delete\n").unwrap();

		// 4. Global excludesfile (core.excludesFile), configured *after* `repo`'s
		//    cached gix handle was opened by the staging calls above. The clean
		//    below must observe it or `global.env` is deleted.
		let global_exclude = outside.path().join("global-excludes");
		fs::write(&global_exclude, "global.env\n").unwrap();
		git(temp.path(), &["config", "core.excludesFile", global_exclude.to_str().unwrap()]);
		fs::write(temp.path().join("global.env"), "global-secret\n").unwrap();

		// 4b. Repository-local `.git/info/exclude`
		let info_dir = repo.info().git_dir.join("info");
		fs::create_dir_all(&info_dir).unwrap();
		fs::write(info_dir.join("exclude"), "info-excluded.env\n").unwrap();
		fs::write(temp.path().join("info-excluded.env"), "info-secret\n").unwrap();

		// 5. Untracked nested repository
		let untracked_repo = temp.path().join("untracked-nested-repo");
		fs::create_dir_all(&untracked_repo).unwrap();
		git(&untracked_repo, &["init", "-q", "-b", "main"]);
		fs::write(untracked_repo.join("nested.txt"), "nested content\n").unwrap();

		// 6. Symlink to directory (must unlink the symlink, not delete the target
		//    directory)
		#[cfg(unix)]
		let target_dir = outside.path().join("target-dir");
		#[cfg(unix)]
		{
			fs::create_dir_all(&target_dir).unwrap();
			fs::write(target_dir.join("important.txt"), "keep this\n").unwrap();
			std::os::unix::fs::symlink(&target_dir, temp.path().join("symlink-to-dir")).unwrap();
		}

		// 7. Untracked directory with file inside: empty directory gets pruned
		let to_prune = temp.path().join("untracked-dir/subdir");
		fs::create_dir_all(&to_prune).unwrap();
		fs::write(to_prune.join("leaf.txt"), "leaf\n").unwrap();

		// 8. Untracked directory initially empty: pruned (-d contract)
		let initially_empty = temp.path().join("initially-empty-dir");
		fs::create_dir_all(&initially_empty).unwrap();

		// 9. Ignored empty directory: MUST SURVIVE
		let ignored_empty = temp.path().join("ignored-empty-dir");
		fs::create_dir_all(&ignored_empty).unwrap();
		let sub_gitignore = temp.path().join(".gitignore");
		let mut current_gitignore = fs::read_to_string(&sub_gitignore).unwrap_or_default();
		current_gitignore.push_str("ignored-empty-dir/\n");
		fs::write(&sub_gitignore, current_gitignore).unwrap();

		repo
			.clean(&CleanOptions { paths: vec!["nested".into()], ..Default::default() })
			.unwrap();
		assert!(
			!nested.join("untracked.txt").exists(),
			"pathspec-scoped clean removes matches under the path"
		);
		assert!(
			nested.join("secret.env").exists(),
			"pathspec-scoped clean still honors nested ignores"
		);
		assert!(
			temp.path().join("parent-untracked.txt").exists(),
			"pathspec-scoped clean leaves paths outside the pathspec"
		);
		assert!(
			initially_empty.exists(),
			"pathspec-scoped clean leaves directories outside the pathspec"
		);
		// 10. Pathspec scoping: cleaning with a pathspec prunes empty dirs inside
		//     the pathspec but preserves the parent
		let pathspec_dir = temp.path().join("pathspec-parent/child/grandchild");
		fs::create_dir_all(&pathspec_dir).unwrap();
		fs::write(pathspec_dir.join("leaf.txt"), "leaf\n").unwrap();
		repo
			.clean(&CleanOptions { paths: vec!["pathspec-parent/child".into()], ..Default::default() })
			.unwrap();
		assert!(
			!temp.path().join("pathspec-parent/child").exists(),
			"empty dir inside pathspec must be pruned"
		);
		assert!(
			temp.path().join("pathspec-parent").exists(),
			"parent directory outside pathspec must not be pruned"
		);

		repo.clean(&CleanOptions::default()).unwrap();

		// Untracked files deleted and parent directories pruned
		assert!(!temp.path().join("parent-untracked.txt").exists());
		assert!(!nested.join("untracked.txt").exists());
		assert!(!temp.path().join("untracked-dir").exists());
		assert!(!temp.path().join("pathspec-parent").exists());
		assert!(!initially_empty.exists(), "empty untracked directory must be pruned by -d");

		// Ignored empty directory MUST SURVIVE
		assert!(ignored_empty.exists(), "ignored empty directory must survive clean");

		// Nested ignored file MUST SURVIVE
		assert!(nested.join("secret.env").exists());
		assert_eq!(fs::read_to_string(nested.join("secret.env")).unwrap(), "secret\n");

		// Global excluded file MUST SURVIVE (config set after the handle was
		// cached)
		assert!(temp.path().join("global.env").exists());
		assert_eq!(fs::read_to_string(temp.path().join("global.env")).unwrap(), "global-secret\n");

		// `.git/info/exclude` file MUST SURVIVE
		assert_eq!(
			fs::read_to_string(temp.path().join("info-excluded.env")).unwrap(),
			"info-secret\n"
		);

		// Submodule files and .git MUST SURVIVE
		assert!(checked_out_sub.join(".git").exists());
		assert!(checked_out_sub.join("sub-file.txt").exists());
		assert_eq!(
			fs::read_to_string(checked_out_sub.join("sub-file.txt")).unwrap(),
			"sub modified\n"
		);
		assert!(checked_out_sub.join("dirty-untracked.txt").exists());

		// Untracked nested repo MUST SURVIVE
		assert!(untracked_repo.join(".git").exists());
		assert!(untracked_repo.join("nested.txt").exists());
		// Symlink to directory: symlink is removed, target directory content
		// survives
		#[cfg(unix)]
		{
			assert!(!temp.path().join("symlink-to-dir").exists());
			assert!(target_dir.join("important.txt").exists());
		}
	}

	#[test]
	fn clean_rejects_empty_pathspec_and_treats_dot_as_everything() {
		let (temp, repo) = fixture();
		fs::write(temp.path().join("untracked.txt"), "x").unwrap();

		let err = repo
			.clean(&CleanOptions { paths: vec![String::new()], ..Default::default() })
			.unwrap_err();
		assert!(
			err.to_string()
				.contains("empty string is not a valid pathspec"),
			"{err}"
		);
		assert!(
			temp.path().join("untracked.txt").exists(),
			"an empty pathspec must not widen to the whole worktree"
		);

		repo
			.clean(&CleanOptions { paths: vec!["./".into()], ..Default::default() })
			.unwrap();
		assert!(!temp.path().join("untracked.txt").exists(), "`.` selects everything like git");
	}

	#[cfg(unix)]
	#[test]
	fn detach_git_dir_does_not_mutate_when_index_snapshot_fails() {
		use std::os::unix::fs::PermissionsExt;

		let (temp, repo) = fixture();
		let linked = temp.path().join("../linked-unreadable-index");
		let _ = fs::remove_dir_all(&linked);
		repo
			.worktree_add(&linked, "main", WorktreeAddOptions {
				detach:       true,
				clone:        WorktreeClone::Off,
				keep_changes: false,
			})
			.unwrap();
		let common = fs::canonicalize(repo.info().common_dir.clone()).unwrap();
		let linked_repo = GitRepo::require(&linked).unwrap();
		let index_path = linked_repo.info().git_dir.join("index");
		let original_mode = fs::metadata(&index_path).unwrap().permissions().mode();
		let pointer_before = fs::read(linked.join(".git")).unwrap();
		fs::set_permissions(&index_path, fs::Permissions::from_mode(0o000)).unwrap();

		let result = detach_git_dir(&linked, &common);
		fs::set_permissions(&index_path, fs::Permissions::from_mode(original_mode)).unwrap();
		assert!(matches!(
			&result,
			Err(Error::Io(err)) if err.kind() == std::io::ErrorKind::PermissionDenied
		));
		assert_eq!(fs::read(linked.join(".git")).unwrap(), pointer_before);
		assert_eq!(git(temp.path(), &["rev-parse", "HEAD"]), git(&linked, &["rev-parse", "HEAD"]));
		let _ = fs::remove_dir_all(linked);
	}

	#[test]
	fn worktree_registration_paths_are_accepted_by_git() {
		let (temp, repo) = fixture();
		let linked_dir = tempfile::tempdir().unwrap();
		let linked = linked_dir.path().to_path_buf();
		repo
			.worktree_add(&linked, "main", WorktreeAddOptions {
				detach:       true,
				clone:        WorktreeClone::Off,
				keep_changes: false,
			})
			.unwrap();

		let admin = registered_admin(&linked.join(".git")).unwrap().unwrap();
		assert_eq!(
			fs::read_to_string(linked.join(".git")).unwrap(),
			format!("gitdir: {}\n", git_metadata_path(&admin))
		);
		assert_eq!(
			fs::read_to_string(admin.join("gitdir")).unwrap(),
			format!("{}\n", git_metadata_path(&linked.join(".git")))
		);

		let listed = git(temp.path(), &["worktree", "list", "--porcelain"]);
		let expected = format!("worktree {}", git_metadata_path(&linked));
		assert!(listed.lines().any(|line| line == expected), "{listed}");
		git(temp.path(), &["worktree", "repair", linked.to_str().unwrap()]);
	}

	/// `worktree_prune` drops only an entry whose checkout is known to be
	/// gone and that nobody locked. As `git worktree prune`, it keeps a
	/// locked entry (a worktree on a disk that is not mounted here) and
	/// reads a relative `gitdir` from the entry's directory. It does not
	/// follow a final symlink: a dangling `locked`, or a dangling `.git`
	/// where the checkout's `.git` was, keeps the entry (git keeps both as
	/// well for an absolute `gitdir`). Stricter than git, it also keeps an
	/// entry it cannot judge: a `gitdir` it cannot read, a target it cannot
	/// check, or a file in place of the entry's directory.
	#[test]
	fn worktree_prune_keeps_locked_and_unsure_entries() {
		let (_temp, repo) = fixture();
		let add = |name: &str| {
			let dir = tempfile::tempdir().unwrap();
			let linked = dir.path().join(name);
			repo
				.worktree_add(&linked, "main", WorktreeAddOptions {
					detach:       true,
					clone:        WorktreeClone::Off,
					keep_changes: false,
				})
				.unwrap();
			let admin = registered_admin(&linked.join(".git")).unwrap().unwrap();
			// Set the lock state here, whatever an add-time wrapper did.
			let _ = fs::remove_file(admin.join("locked"));
			(dir, linked, admin)
		};
		let (_live_dir, _live, live) = add("live");
		let (dead_dir, _dead, dead) = add("dead");
		let (locked_dir, _locked, locked) = add("locked");
		fs::write(locked.join("locked"), "on a disk that is not mounted\n").unwrap();
		drop(dead_dir);
		drop(locked_dir);
		#[cfg(unix)]
		let (dangling_lock, dangling_git, _dangling_git_dir) = {
			let nowhere = tempfile::tempdir().unwrap().path().join("nowhere");
			let (dangling_lock_dir, _, dangling_lock) = add("dangling-lock");
			std::os::unix::fs::symlink(&nowhere, dangling_lock.join("locked")).unwrap();
			drop(dangling_lock_dir);
			let (dangling_git_dir, dangling_git_worktree, dangling_git) = add("dangling-git");
			fs::remove_file(dangling_git_worktree.join(".git")).unwrap();
			std::os::unix::fs::symlink(&nowhere, dangling_git_worktree.join(".git")).unwrap();
			(dangling_lock, dangling_git, dangling_git_dir)
		};
		let worktrees = repo.info().common_dir.join("worktrees");
		let relative = worktrees.join("relative");
		fs::create_dir_all(&relative).unwrap();
		fs::write(relative.join("gitdir"), "../../elsewhere/.git\n").unwrap();
		// A relative `gitdir` that names, from the entry's directory, a
		// checkout which is there.
		let relative_live = worktrees.join("relative-live");
		fs::create_dir_all(&relative_live).unwrap();
		let relative_checkout = repo.info().common_dir.join("relative-checkout");
		fs::create_dir_all(&relative_checkout).unwrap();
		fs::write(relative_checkout.join(".git"), "gitdir: elsewhere\n").unwrap();
		fs::write(relative_live.join("gitdir"), "../../relative-checkout/.git\n").unwrap();
		let no_gitdir = worktrees.join("no-gitdir");
		fs::create_dir_all(&no_gitdir).unwrap();
		let empty_gitdir = worktrees.join("empty-gitdir");
		fs::create_dir_all(&empty_gitdir).unwrap();
		fs::write(empty_gitdir.join("gitdir"), "\n").unwrap();
		// A directory in place of the `gitdir` file cannot be read as one.
		let unreadable_gitdir = worktrees.join("unreadable-gitdir");
		fs::create_dir_all(unreadable_gitdir.join("gitdir")).unwrap();
		let not_a_directory = worktrees.join("not-a-directory");
		fs::write(&not_a_directory, "").unwrap();
		#[cfg(unix)]
		let (unknowable, _loop_dir) = {
			// A lookup through a link to itself fails with ELOOP, not "not found".
			let loop_dir = tempfile::tempdir().unwrap();
			let looped = loop_dir.path().join("loop");
			std::os::unix::fs::symlink(&looped, &looped).unwrap();
			let unknowable = worktrees.join("unknowable-target");
			fs::create_dir_all(&unknowable).unwrap();
			let target = looped.join("checkout/.git");
			fs::write(unknowable.join("gitdir"), format!("{}\n", target.display())).unwrap();
			(unknowable, loop_dir)
		};

		repo.worktree_prune().unwrap();

		assert!(live.exists(), "a live worktree's entry was pruned");
		assert!(!dead.exists(), "a dead worktree's entry was kept");
		assert!(locked.exists(), "a locked dead worktree's entry was pruned");
		assert!(!relative.exists(), "an entry whose relative gitdir names nothing was kept");
		assert!(relative_live.exists(), "an entry whose relative gitdir names a checkout was pruned");
		assert!(!no_gitdir.exists(), "an entry with no gitdir file was kept");
		assert!(!empty_gitdir.exists(), "an entry with an empty gitdir was kept");
		assert!(unreadable_gitdir.exists(), "an entry whose gitdir cannot be read was pruned");
		assert!(not_a_directory.exists(), "a file in place of an entry was pruned");
		#[cfg(unix)]
		{
			assert!(
				dangling_lock.exists(),
				"a dead worktree's entry whose `locked` is a dangling link was pruned"
			);
			assert!(
				dangling_git.exists(),
				"an entry whose checkout's `.git` is a dangling link was pruned"
			);
			assert!(unknowable.exists(), "an entry whose target cannot be checked was pruned");
		}
	}

	#[test]
	fn clone_first_worktree_reconciles_source_state_to_target_tree() {
		let (temp, repo) = fixture();
		fs::write(temp.path().join(".gitignore"), "build/\n").unwrap();
		git(temp.path(), &["add", ".gitignore"]);
		git(temp.path(), &["commit", "-qm", "ignore build"]);
		git(temp.path(), &["checkout", "-qb", "target"]);
		fs::write(temp.path().join("a"), "target\n").unwrap();
		fs::remove_file(temp.path().join("b")).unwrap();
		fs::write(temp.path().join("c"), "added\n").unwrap();
		git(temp.path(), &["add", "-A"]);
		git(temp.path(), &["commit", "-qm", "target tree"]);
		git(temp.path(), &["checkout", "-q", "main"]);
		fs::write(temp.path().join("a"), "dirty\n").unwrap();
		fs::write(temp.path().join("untracked"), "untracked\n").unwrap();
		fs::create_dir_all(temp.path().join("build")).unwrap();
		fs::write(temp.path().join("build/out.txt"), "ignored\n").unwrap();

		let linked = temp.path().join("../linked-clone-first");
		let _ = fs::remove_dir_all(&linked);
		let result = repo
			.worktree_add(&linked, "target", WorktreeAddOptions {
				detach:       false,
				clone:        WorktreeClone::Auto,
				keep_changes: false,
			})
			.unwrap();

		assert_eq!(fs::read_to_string(linked.join("a")).unwrap(), "target\n");
		assert_eq!(fs::read_to_string(linked.join("c")).unwrap(), "added\n");
		assert!(!linked.join("b").exists());
		assert!(!linked.join("untracked").exists());
		assert!(
			fs::read_to_string(linked.join(".git"))
				.unwrap()
				.starts_with("gitdir: ")
		);
		let linked_repo = GitRepo::require(&linked).unwrap();
		assert_eq!(
			fs::read_to_string(&linked_repo.info().head_path).unwrap(),
			"ref: refs/heads/target\n"
		);
		let gix = linked_repo.gix().unwrap();
		let mut status = status_with_fresh_index(&gix, "git status")
			.unwrap()
			.untracked_files(gix::status::UntrackedFiles::Files)
			.into_iter(std::iter::empty::<BString>())
			.unwrap();
		assert!(status.next().is_none());

		if result.cloned_with.is_some() {
			assert_eq!(fs::read_to_string(linked.join("build/out.txt")).unwrap(), "ignored\n");
		} else {
			assert!(!linked.join("build/out.txt").exists());
			assert!(
				result.clone_error.is_some()
					|| lina_agent_runtime_iso::clone_candidates(None).is_empty(),
				"a failed clone attempt must surface its reason"
			);
		}
		let _ = repo.worktree_remove(&linked, true);
	}

	#[cfg(unix)]
	#[test]
	fn clone_first_worktree_handles_read_only_entries_copied_from_the_source() {
		use std::os::unix::fs::PermissionsExt;
		let chmod = |path: &Path, mode: u32| {
			fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
		};
		let (temp, repo) = fixture();
		if !clone_works_on(temp.path()) {
			return;
		}
		fs::write(temp.path().join(".gitignore"), "kept/\n").unwrap();
		fs::write(temp.path().join("c"), "three\n").unwrap();
		git(temp.path(), &["add", "c"]);
		git(temp.path(), &["add", ".gitignore"]);
		git(temp.path(), &["commit", "-qm", "ignore kept"]);
		git(temp.path(), &["branch", "target"]);
		fs::write(temp.path().join("a"), "newer\n").unwrap();
		fs::write(temp.path().join("b"), "newer\n").unwrap();
		git(temp.path(), &["rm", "-q", "c"]);
		git(temp.path(), &["commit", "-qam", "newer a and b, no c"]);
		chmod(&temp.path().join("a"), 0o444);
		// Group and other may write, the owner may not.
		chmod(&temp.path().join("b"), 0o464);
		// `c` collides with the file the target tracks there.
		for name in ["c", "cache", "kept"] {
			let dir = temp.path().join(name);
			fs::create_dir(&dir).unwrap();
			fs::write(dir.join("data"), "generated\n").unwrap();
			chmod(&dir.join("data"), 0o444);
			chmod(&dir, 0o555);
		}

		let destination = tempfile::tempdir().unwrap();
		let linked = destination.path().join("linked");
		let result = repo
			.worktree_add(&linked, "target", WorktreeAddOptions {
				detach:       false,
				clone:        WorktreeClone::Auto,
				keep_changes: false,
			})
			.unwrap();

		assert_eq!(result.clone_error, None);
		assert!(result.cloned_with.is_some());
		assert_eq!(fs::read_to_string(linked.join("a")).unwrap(), "one\n");
		assert_ne!(fs::metadata(linked.join("a")).unwrap().permissions().mode() & 0o200, 0);
		assert_eq!(fs::read_to_string(linked.join("b")).unwrap(), "two\n");
		assert_eq!(fs::read_to_string(linked.join("c")).unwrap(), "three\n");
		assert!(!linked.join("cache").exists());
		assert_eq!(fs::read_to_string(linked.join("kept/data")).unwrap(), "generated\n");
		let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
		assert_eq!(mode(&linked.join("kept")), 0o555);
		// Only the clone is unlocked; the source keeps its permissions.
		assert_eq!(mode(&temp.path().join("a")), 0o444);
		assert_eq!(mode(&temp.path().join("b")), 0o464);
		assert_eq!(mode(&temp.path().join("cache")), 0o555);

		chmod(&temp.path().join("c"), 0o755);
		chmod(&temp.path().join("cache"), 0o755);
		chmod(&temp.path().join("kept"), 0o755);
		chmod(&linked.join("kept"), 0o755);
	}

	#[cfg(unix)]
	#[test]
	fn clone_first_worktree_leaves_read_only_files_behind_a_symlinked_parent() {
		use std::os::unix::fs::PermissionsExt;
		let (temp, repo) = fixture();
		if !clone_works_on(temp.path()) {
			return;
		}
		fs::create_dir(temp.path().join("dir")).unwrap();
		fs::write(temp.path().join("dir/file"), "tracked\n").unwrap();
		git(temp.path(), &["add", "dir"]);
		git(temp.path(), &["commit", "-qm", "add dir"]);
		git(temp.path(), &["branch", "target"]);
		git(temp.path(), &["rm", "-rq", "dir"]);
		git(temp.path(), &["commit", "-qm", "drop dir"]);
		// An untracked symlink where the target tracks a directory; the clone
		// copies it, so `dir/file` resolves outside the clone.
		let outside = tempfile::tempdir().unwrap();
		let outside_file = outside.path().join("file");
		fs::write(&outside_file, "outside\n").unwrap();
		fs::set_permissions(&outside_file, fs::Permissions::from_mode(0o444)).unwrap();
		std::os::unix::fs::symlink(outside.path(), temp.path().join("dir")).unwrap();

		let destination = tempfile::tempdir().unwrap();
		let linked = destination.path().join("linked");
		let result = repo
			.worktree_add(&linked, "target", WorktreeAddOptions {
				detach:       false,
				clone:        WorktreeClone::Auto,
				keep_changes: false,
			})
			.unwrap();

		assert_eq!(result.clone_error, None);
		assert!(result.cloned_with.is_some());
		assert_eq!(fs::read_to_string(&outside_file).unwrap(), "outside\n");
		assert!(fs::symlink_metadata(linked.join("dir")).unwrap().is_dir());
		assert_eq!(fs::read_to_string(linked.join("dir/file")).unwrap(), "tracked\n");
	}

	#[cfg(unix)]
	#[test]
	fn clone_first_worktree_never_deletes_through_a_symlinked_parent() {
		let (temp, repo) = fixture();
		if !clone_works_on(temp.path()) {
			return;
		}
		git(temp.path(), &["branch", "target"]);
		fs::create_dir(temp.path().join("dir")).unwrap();
		fs::write(temp.path().join("dir/file"), "tracked\n").unwrap();
		git(temp.path(), &["add", "dir"]);
		git(temp.path(), &["commit", "-qm", "add dir"]);
		// The tracked directory replaced by a symlink: the clone copies it, so
		// `dir/file`, which the target drops, resolves outside the clone.
		let outside = tempfile::tempdir().unwrap();
		let outside_file = outside.path().join("file");
		fs::write(&outside_file, "outside\n").unwrap();
		fs::remove_dir_all(temp.path().join("dir")).unwrap();
		std::os::unix::fs::symlink(outside.path(), temp.path().join("dir")).unwrap();

		let destination = tempfile::tempdir().unwrap();
		let linked = destination.path().join("linked");
		let result = repo
			.worktree_add(&linked, "target", WorktreeAddOptions {
				detach:       false,
				clone:        WorktreeClone::Auto,
				keep_changes: false,
			})
			.unwrap();

		assert_eq!(result.clone_error, None);
		assert!(result.cloned_with.is_some());
		assert_eq!(fs::read_to_string(&outside_file).unwrap(), "outside\n");
		assert!(fs::symlink_metadata(linked.join("dir")).is_err());
	}

	#[cfg(unix)]
	#[test]
	fn failed_clone_cleanup_leaves_no_read_only_tree_for_the_fallback() {
		use std::os::unix::fs::PermissionsExt;
		let temp = tempfile::tempdir().unwrap();
		let linked = temp.path().join("linked");
		let nested = linked.join("cache/nested");
		fs::create_dir_all(&nested).unwrap();
		fs::write(nested.join("data"), "generated\n").unwrap();
		for dir in [&nested, &linked.join("cache")] {
			fs::set_permissions(dir, fs::Permissions::from_mode(0o555)).unwrap();
		}

		cleanup_worktree_add(&linked, &temp.path().join("common"));

		assert!(!linked.exists());
	}

	/// Whether any host-available clone backend can actually clone a tree
	/// on `dir`'s filesystem. `lina_agent_runtime_iso::clone_candidates` is a
	/// host-level probe only: Linux reports reflink support even when the temp
	/// dir sits on ext4, where `FICLONE` fails with `EOPNOTSUPP`.
	fn clone_works_on(dir: &Path) -> bool {
		let source = dir.join("clone-probe-src");
		let target = dir.join("clone-probe-dst");
		fs::create_dir_all(&source).unwrap();
		fs::write(source.join("file"), b"probe\n").unwrap();
		let works = lina_agent_runtime_iso::clone_candidates(None)
			.into_iter()
			.any(|kind| {
				let _ = fs::remove_dir_all(&target);
				lina_agent_runtime_iso::backend(kind)
					.clone_tree(&source, &target, &[])
					.is_ok()
			});
		let _ = fs::remove_dir_all(&source);
		let _ = fs::remove_dir_all(&target);
		works
	}

	#[test]
	fn clone_first_worktree_inside_the_source_skips_itself_other_worktrees_and_dotenv() {
		let (temp, repo) = fixture();
		fs::write(temp.path().join(".gitignore"), ".worktrees/\n.env\nbuild/\n").unwrap();
		fs::write(temp.path().join(".env.example"), "KEY=\n").unwrap();
		git(temp.path(), &["add", ".gitignore", ".env.example"]);
		git(temp.path(), &["commit", "-qm", "ignores"]);
		fs::write(temp.path().join(".env"), "KEY=secret\n").unwrap();
		fs::create_dir_all(temp.path().join("build")).unwrap();
		fs::write(temp.path().join("build/out.txt"), "ignored\n").unwrap();
		fs::create_dir_all(temp.path().join(".worktrees")).unwrap();
		fs::write(temp.path().join(".worktrees/notes"), "kept\n").unwrap();
		git(temp.path(), &["worktree", "add", "-q", "-b", "other", ".worktrees/other"]);
		git(temp.path(), &["branch", "new"]);
		let clone_works = clone_works_on(temp.path());

		let linked = temp.path().join(".worktrees/new");
		let result = repo
			.worktree_add(&linked, "new", WorktreeAddOptions {
				detach:       false,
				clone:        WorktreeClone::Auto,
				keep_changes: false,
			})
			.unwrap();

		assert_eq!(result.cloned_with.is_some(), clone_works, "{:?}", result.clone_error);
		assert!(!linked.join(".worktrees/new").exists());
		assert!(!linked.join(".worktrees/other").exists());
		assert!(!linked.join(".env").exists());
		assert_eq!(fs::read_to_string(linked.join(".env.example")).unwrap(), "KEY=\n");
		if clone_works {
			assert_eq!(fs::read_to_string(linked.join(".worktrees/notes")).unwrap(), "kept\n");
			assert_eq!(fs::read_to_string(linked.join("build/out.txt")).unwrap(), "ignored\n");
		}
		let listed = git(temp.path(), &["worktree", "list", "--porcelain"]);
		assert!(listed.contains(".worktrees/new"), "{listed}");
	}

	#[test]
	fn clone_first_worktree_at_source_head_needs_no_checkout() {
		let (temp, repo) = fixture();
		git(temp.path(), &["branch", "same-as-head"]);
		let linked = temp.path().join("../linked-clone-noop");
		let _ = fs::remove_dir_all(&linked);
		let clone_works = clone_works_on(temp.path());
		let result = repo
			.worktree_add(&linked, "same-as-head", WorktreeAddOptions {
				detach:       false,
				clone:        WorktreeClone::Auto,
				keep_changes: false,
			})
			.unwrap();
		if clone_works {
			assert!(
				result.cloned_with.is_some(),
				"an identical tree must not fail the clone path: {:?}",
				result.clone_error
			);
		} else {
			assert!(
				result.clone_error.is_some()
					|| lina_agent_runtime_iso::clone_candidates(None).is_empty(),
				"a failed clone attempt must surface its reason"
			);
		}
		assert_eq!(git(&linked, &["rev-parse", "HEAD"]), git(temp.path(), &["rev-parse", "HEAD"]));
		assert_eq!(git(&linked, &["status", "--porcelain"]), "");
		let _ = repo.worktree_remove(&linked, true);
	}

	#[test]
	fn worktree_add_keep_changes_carries_dirty_state_on_both_paths() {
		for clone in [WorktreeClone::Auto, WorktreeClone::Off] {
			let (temp, repo) = fixture();
			fs::write(temp.path().join(".gitignore"), "build/\n").unwrap();
			git(temp.path(), &["add", ".gitignore"]);
			git(temp.path(), &["commit", "-qm", "ignore build"]);
			fs::write(temp.path().join("a"), "staged\n").unwrap();
			git(temp.path(), &["add", "a"]);
			fs::write(temp.path().join("a"), "staged then edited\n").unwrap();
			fs::remove_file(temp.path().join("b")).unwrap();
			fs::create_dir_all(temp.path().join("new/dir")).unwrap();
			fs::write(temp.path().join("new/dir/untracked"), "untracked\n").unwrap();
			fs::create_dir_all(temp.path().join("build")).unwrap();
			fs::write(temp.path().join("build/out.txt"), "ignored\n").unwrap();
			git(temp.path(), &["branch", "kept"]);

			let linked = temp.path().join(format!("../linked-keep-{clone:?}"));
			let _ = fs::remove_dir_all(&linked);
			let result = repo
				.worktree_add(&linked, "kept", WorktreeAddOptions {
					detach: false,
					clone,
					keep_changes: true,
				})
				.unwrap();
			if clone == WorktreeClone::Off {
				assert!(result.cloned_with.is_none());
			}

			assert_eq!(fs::read_to_string(linked.join("a")).unwrap(), "staged then edited\n");
			assert!(!linked.join("b").exists());
			assert_eq!(fs::read_to_string(linked.join("new/dir/untracked")).unwrap(), "untracked\n");
			assert_eq!(
				linked.join("build/out.txt").exists(),
				result.cloned_with.is_some(),
				"ignored files ride along only with a clone"
			);
			assert_eq!(
				git(&linked, &["status", "--porcelain"]),
				git(temp.path(), &["status", "--porcelain"]),
				"linked worktree must report the same staged/unstaged/untracked set"
			);
			assert_eq!(git(&linked, &["rev-parse", "HEAD"]), git(temp.path(), &["rev-parse", "HEAD"]));
			assert_eq!(git(&linked, &["symbolic-ref", "HEAD"]), "refs/heads/kept");
			// The source keeps its own dirty state untouched.
			assert_eq!(fs::read_to_string(temp.path().join("a")).unwrap(), "staged then edited\n");

			let rejected = repo.worktree_add(
				&temp.path().join("../linked-keep-rejected"),
				"HEAD~1",
				WorktreeAddOptions { detach: true, clone, keep_changes: true },
			);
			assert!(rejected.is_err(), "keep_changes must require the source HEAD as target");
			let _ = repo.worktree_remove(&linked, true);
		}
	}

	#[test]
	fn worktree_add_keep_changes_carries_staged_only_state_without_phantom_edits() {
		for clone in [WorktreeClone::Auto, WorktreeClone::Off] {
			let (temp, repo) = fixture();
			fs::write(temp.path().join("c"), "three\n").unwrap();
			git(temp.path(), &["add", "c"]);
			git(temp.path(), &["commit", "-qm", "add c"]);
			// The source keeps its LF files; a plain checkout under autocrlf
			// writes CRLF, so clean files land at a different size.
			git(temp.path(), &["config", "core.autocrlf", "true"]);
			fs::write(temp.path().join("a"), "staged only\n").unwrap();
			git(temp.path(), &["add", "a"]);
			git(temp.path(), &["rm", "-q", "b"]);
			fs::write(temp.path().join("added"), "staged add\n").unwrap();
			git(temp.path(), &["add", "added"]);
			let source_status = git(temp.path(), &["status", "--porcelain"]);
			assert_eq!(source_status, "M  a\nA  added\nD  b");
			git(temp.path(), &["branch", "kept-staged"]);

			let linked = temp.path().join(format!("../linked-keep-staged-{clone:?}"));
			let _ = fs::remove_dir_all(&linked);
			let result = repo
				.worktree_add(&linked, "kept-staged", WorktreeAddOptions {
					detach: false,
					clone,
					keep_changes: true,
				})
				.unwrap();
			if clone == WorktreeClone::Off {
				assert!(result.cloned_with.is_none());
			}

			assert_eq!(fs::read_to_string(linked.join("a")).unwrap(), "staged only\n");
			assert_eq!(fs::read_to_string(linked.join("added")).unwrap(), "staged add\n");
			assert!(!linked.join("b").exists());
			assert_eq!(
				git(&linked, &["status", "--porcelain"]),
				source_status,
				"clean and staged-only files must not read as unstaged edits"
			);
			let _ = repo.worktree_remove(&linked, true);
		}
	}

	#[test]
	fn mutate_worktree_and_detach() {
		let (temp, repo) = fixture();
		let linked = temp.path().join("../linked-mut");
		let _ = fs::remove_dir_all(&linked);
		repo
			.worktree_add(&linked, "main", WorktreeAddOptions {
				detach:       true,
				clone:        WorktreeClone::Off,
				keep_changes: false,
			})
			.unwrap();
		assert!(
			git(temp.path(), &["worktree", "list", "--porcelain"])
				.contains(git_metadata_path(&linked).as_ref())
		);
		assert!(repo.worktree_remove(&linked, true).unwrap());

		let linked = temp.path().join("../linked-detach");
		let _ = fs::remove_dir_all(&linked);
		repo
			.worktree_add(&linked, "main", WorktreeAddOptions {
				detach:       true,
				clone:        WorktreeClone::Off,
				keep_changes: false,
			})
			.unwrap();
		let common = fs::canonicalize(repo.info().common_dir.clone()).unwrap();
		let source_head = git(temp.path(), &["rev-parse", "HEAD"]);
		assert_eq!(detach_git_dir(&linked, &common).unwrap(), DetachGitDirResult::Detached);
		let alternates = fs::read_to_string(linked.join(".git/objects/info/alternates")).unwrap();
		assert!(alternates.contains(common.join("objects").to_string_lossy().as_ref()));
		assert_eq!(git(&linked, &["rev-parse", "HEAD"]), git(temp.path(), &["rev-parse", "HEAD"]));
		assert_eq!(git(temp.path(), &["rev-parse", "HEAD"]), source_head);
		assert!(
			!git(temp.path(), &["worktree", "list", "--porcelain"])
				.contains(git_metadata_path(&linked).as_ref())
		);
		assert!(repo.worktree_prune().is_ok());
		let _ = fs::remove_dir_all(linked);
	}

	#[test]
	fn private_commit_index_keeps_sparse_checkout_paths_out_of_hook_diff() {
		for sparse_index in [false, true] {
			let (temp, repo) = fixture();
			for path in
				["kept/inside", "away-kept/inside", "awayfile", "away/outside", "away/deep/outside"]
			{
				let file = temp.path().join(path);
				fs::create_dir_all(file.parent().unwrap()).unwrap();
				fs::write(file, "content\n").unwrap();
			}
			git(temp.path(), &["add", "."]);
			git(temp.path(), &["commit", "-qm", "sparse paths"]);
			git(temp.path(), &[
				"sparse-checkout",
				"init",
				"--cone",
				if sparse_index {
					"--sparse-index"
				} else {
					"--no-sparse-index"
				},
			]);
			git(temp.path(), &["sparse-checkout", "set", "kept", "away-kept"]);
			assert!(!temp.path().join("away").exists());

			let shared = temp.path().join(".git/index");
			let private = temp.path().join(".git/private.index");
			repo.read_tree_keeping_sparse("HEAD", &private).unwrap();
			let git_on = |index: &Path, args: &[&str]| {
				let output = Command::new("git")
					.arg("-C")
					.arg(temp.path())
					.env("GIT_INDEX_FILE", index)
					.args(args)
					.output()
					.unwrap();
				assert!(
					output.status.success(),
					"git {args:?}: {}",
					String::from_utf8_lossy(&output.stderr)
				);
				String::from_utf8(output.stdout).unwrap()
			};
			assert_eq!(git_on(&private, &["diff", "--name-only"]), "", "sparse index: {sparse_index}");
			assert_eq!(
				git_on(&private, &["ls-files", "-t"]),
				git_on(&shared, &["ls-files", "-t"]),
				"sparse index: {sparse_index}; excluded paths must stay skipped without excluding \
				 prefix neighbors"
			);
		}
	}

	#[cfg(unix)]
	#[test]
	fn halfway_mutation_error_invalidates_repo_cache() {
		use std::os::unix::fs::PermissionsExt;

		use crate::types::DiffOptions;

		// Root bypasses DAC mode checks, so skip permission-denied setup if euid
		// == 0.
		// SAFETY: `libc::geteuid` has no preconditions and cannot fail.
		if unsafe { libc::geteuid() } == 0 {
			return;
		}

		struct RestoreMode(Vec<(PathBuf, u32)>);
		impl Drop for RestoreMode {
			fn drop(&mut self) {
				for (path, mode) in self.0.iter().rev() {
					let _ = fs::set_permissions(path, fs::Permissions::from_mode(*mode));
				}
			}
		}

		let (temp, repo) = fixture();
		git(temp.path(), &["config", "core.ignoreCase", "false"]);
		git(temp.path(), &["config", "core.precomposeUnicode", "false"]);
		git(temp.path(), &["config", "core.symlinks", "true"]);
		let open_dir = temp.path().join("a_open");
		let locked_dir = temp.path().join("z_locked");
		let locked_file = locked_dir.join("z");
		fs::create_dir_all(&open_dir).unwrap();
		fs::create_dir_all(&locked_dir).unwrap();
		fs::write(&locked_file, "base z\n").unwrap();
		git(temp.path(), &["add", "z_locked/z"]);
		git(temp.path(), &["commit", "-qm", "add z_locked/z"]);

		// Modify both `a` (earlier in index order) and `z_locked/z`, plus two
		// untracked files (`a_open/u1` earlier in sorted dirwalk order than
		// `z_locked/u2`).
		fs::write(temp.path().join("a"), "dirty a\n").unwrap();
		fs::write(&locked_file, "dirty z\n").unwrap();
		let u_open = open_dir.join("u1");
		let u_locked = locked_dir.join("u2");
		fs::write(&u_open, "u1\n").unwrap();
		fs::write(&u_locked, "u2\n").unwrap();

		// Warm `RepoCache` on `repo` before the partial failure.
		let before = repo.status_summary().unwrap();
		assert_eq!(before.unstaged, 2);
		assert_eq!(before.untracked, 2);
		let diff_before = repo.diff_text(&DiffOptions::default()).unwrap();
		assert!(diff_before.contains("dirty a"));
		assert!(diff_before.contains("dirty z"));

		// Make `z_locked/z` read-only and `z_locked/` unwritable so `restore`
		// fixes `a` on disk first and then fails with EACCES on `z_locked/z`,
		// and `clean` removes `a_open/u1` first and then fails with EACCES on
		// `z_locked/u2`.
		let _guard = RestoreMode(vec![
			(locked_dir.clone(), 0o755),
			(locked_file.clone(), 0o644),
			(u_locked.clone(), 0o644),
		]);
		fs::set_permissions(&locked_file, fs::Permissions::from_mode(0o444)).unwrap();
		fs::set_permissions(&locked_dir, fs::Permissions::from_mode(0o555)).unwrap();

		let restore_err = repo.restore(&RestoreOptions {
			staged:   false,
			worktree: true,
			source:   None,
			files:    vec!["a".into(), "z_locked/z".into()],
		});
		assert!(restore_err.is_err(), "restore should fail halfway on z_locked/z");
		assert_eq!(
			fs::read_to_string(temp.path().join("a")).unwrap(),
			"one\n",
			"a should have been restored before z_locked/z failed"
		);

		// Query the SAME `GitRepo` handle immediately: cache must not be stale.
		let after_restore = repo.status_summary().unwrap();
		assert_eq!(after_restore.unstaged, 1);
		assert_eq!(after_restore.untracked, 2);
		let diff_after_restore = repo.diff_text(&DiffOptions::default()).unwrap();
		assert!(!diff_after_restore.contains("dirty a"));
		assert!(diff_after_restore.contains("dirty z"));

		let clean_err = repo.clean(&CleanOptions::default());
		assert!(clean_err.is_err(), "clean should fail halfway on z_locked/u2");
		assert!(!u_open.exists(), "a_open/u1 should have been removed before z_locked/ failed");
		assert!(u_locked.exists(), "z_locked/u2 should remain after EACCES");

		// Query the SAME `GitRepo` handle immediately again: untracked count must
		// reflect the partial deletion without stale cache entries.
		let after_clean = repo.status_summary().unwrap();
		assert_eq!(after_clean.unstaged, 1);
		assert_eq!(after_clean.untracked, 1);
	}
}
