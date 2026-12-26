//! Patch application, hunk staging, stash, and cherry-pick for
//! [`GitRepo`](super::GitRepo).
//!
//! Patch joins deliberately preserve binary-patch terminators (issue #8899).
//! Cherry-picks are fail-clean: unlike `git cherry-pick`, conflicts do not put
//! markers or unmerged entries in the checkout, and only the picked paths are
//! rewritten — the pick is refused when one of them carries local changes,
//! while unrelated dirty paths stay as they are. Stash pop is likewise
//! preflighted so a rejected restore leaves no trace (issue #4175).

use std::{
	collections::{BTreeMap, BTreeSet},
	fs, io,
	path::{Component, Path},
	time::Duration,
};

use gix::{
	ObjectId as Oid,
	bstr::{BStr, ByteSlice},
	dir::entry::{Kind as DirKind, Status as DirStatus},
	index::{
		entry::{Flags, Mode, Stage, Stat},
		write::Options as IndexWriteOpts,
	},
	merge::{blob::builtin_driver::text::Labels, tree::TreatAsUnresolved},
	objs::tree::EntryKind,
	refs::{Target, transaction::PreviousValue},
	status::{
		UntrackedFiles, index_worktree::Item as WtItem,
		plumbing::index_as_worktree::EntryStatus::NeedsUpdate,
	},
	zlib::{Inflate, Status as ZStatus},
};

use super::{
	GitRepo,
	filter::WorktreeFilter,
	mutate::{InvalidateOnDrop, update_reference},
	open::{load_index_at, load_index_or_head, status_with_index},
};
use crate::{
	error::{Error, Result, be},
	types::{ApplyOptions, DiffOptions, HunkSelection, HunkSelectionError, HunkSpec},
};

type PResult<T> = std::result::Result<T, ApplyFailure>;
type EntryMap = BTreeMap<String, FileEntry>;
type PathSet = BTreeSet<String>;

const INDEX_LOCK_WAIT: Duration = Duration::from_secs(2);
const C_ESCAPES: &[(u8, u8)] = &[
	(b'a', 7),
	(b'b', 8),
	(b'f', 12),
	(b'n', b'\n'),
	(b'r', b'\r'),
	(b't', b'\t'),
	(b'v', 11),
	(b'"', b'"'),
	(b'\\', b'\\'),
];

#[derive(Clone, Debug, PartialEq, Eq)]
struct FileEntry {
	id:            Oid,
	mode:          Mode,
	/// Index entry carries `git add -N` (promised, no staged content yet).
	intent_to_add: bool,
}
impl FileEntry {
	const fn new(id: Oid, mode: Mode) -> Self {
		Self { id, mode, intent_to_add: false }
	}
}

#[derive(Clone, Debug)]
struct FilePatch {
	old_path: Option<String>,
	new_path: Option<String>,
	old_mode: Option<Mode>,
	new_mode: Option<Mode>,
	old_oid:  Option<String>,
	new_oid:  Option<String>,
	hunks:    Vec<Hunk>,
	binary:   Vec<BinaryBlock>,
	raw:      String,
}

#[derive(Clone, Debug)]
struct Hunk {
	old_start: usize,
	old_count: usize,
	new_start: usize,
	new_count: usize,
	lines:     Vec<HunkLine>,
	raw:       String,
}

#[derive(Clone, Debug)]
struct HunkLine {
	kind:       u8,
	data:       Vec<u8>,
	no_newline: bool,
}

#[derive(Clone, Debug)]
struct BinaryBlock {
	kind:    BinaryKind,
	size:    usize,
	encoded: Vec<String>,
}

#[derive(Clone, Copy, Debug)]
enum BinaryKind {
	Literal,
	Delta,
}

#[derive(Debug)]
enum ApplyFailure {
	Context(String),
	Invalid(String),
}
impl ApplyFailure {
	fn into_error(self) -> Error {
		let (Self::Context(message) | Self::Invalid(message)) = self;
		Error::PatchFailed { message }
	}
}
fn inv(msg: impl Into<String>) -> ApplyFailure {
	ApplyFailure::Invalid(msg.into())
}
fn ctx(msg: impl Into<String>) -> ApplyFailure {
	ApplyFailure::Context(msg.into())
}
fn err_patch(msg: impl Into<String>) -> Error {
	Error::PatchFailed { message: msg.into() }
}

struct Worktree<'a> {
	repo:   &'a GitRepo,
	gix:    &'a gix::Repository,
	filter: WorktreeFilter<'a>,
}
impl<'a> Worktree<'a> {
	const fn new(repo: &'a GitRepo, gix: &'a gix::Repository, filter: WorktreeFilter<'a>) -> Self {
		Self { repo, gix, filter }
	}

	fn read_blob(
		&mut self,
		rela: &str,
		index_mode: Mode,
		op: &'static str,
	) -> Result<Option<FileEntry>> {
		read_wt_blob(self.repo, self.gix, &mut self.filter, rela, index_mode, op)
	}

	fn write_entry(&mut self, path: &str, entry: &FileEntry) -> Result<()> {
		validate_repo_path(path).map_err(ApplyFailure::into_error)?;
		let abs = self.repo.root().join(path);
		if let Some(parent) = abs.parent() {
			fs::create_dir_all(parent)?;
		}
		let bytes = blob_bytes(self.gix, entry.id)?;
		if entry.mode == Mode::SYMLINK {
			let _ = fs::remove_file(&abs);
			#[cfg(unix)]
			{
				use std::os::unix::{ffi::OsStrExt, fs::symlink};
				symlink(std::ffi::OsStr::from_bytes(&bytes), &abs)?;
			}
			#[cfg(not(unix))]
			fs::write(&abs, bytes)?;
			return Ok(());
		}
		fs::write(&abs, self.filter.git_to_worktree(path, bytes)?)?;
		#[cfg(unix)]
		{
			use std::os::unix::fs::PermissionsExt;
			let mode = if entry.mode == Mode::FILE_EXECUTABLE {
				0o755
			} else {
				0o644
			};
			fs::set_permissions(&abs, fs::Permissions::from_mode(mode))?;
		}
		Ok(())
	}

	fn write_map(&mut self, prev: &EntryMap, next: &EntryMap) -> Result<()> {
		for p in prev.keys().filter(|p| !next.contains_key(*p)) {
			remove_wt(self.repo, p)?;
		}
		for (p, e) in next {
			if prev.get(p) != Some(e) || !self.repo.root().join(p).exists() {
				self.write_entry(p, e)?;
			}
		}
		Ok(())
	}

	/// Blob-form worktree map of only the paths `patches` touch; directories
	/// read as gitlinks, tracked entries keep their index mode.
	fn patch_map(&mut self, patches: &[FilePatch], reverse: bool) -> Result<EntryMap> {
		let (index, mut state) = (index_map(self.gix)?, EntryMap::new());
		for patch in patches {
			let (src, dst, src_mode, dst_mode) = patch_sides(patch, reverse);
			let Some(path) = src.or(dst) else { continue };
			if state.contains_key(path) {
				continue;
			}
			if src == Some(path)
				&& fs::symlink_metadata(self.repo.root().join(path)).is_ok_and(|m| m.is_dir())
			{
				// Worktree application never reads the commit (see
				// `apply_patches_to_map`).
				state.insert(
					path.to_owned(),
					FileEntry::new(Oid::null(self.gix.object_hash()), Mode::COMMIT),
				);
				continue;
			}
			let mode = index
				.get(path)
				.map(|e| e.mode)
				.or(src_mode)
				.or(dst_mode)
				.unwrap_or(Mode::FILE);
			if let Some(e) = self.read_blob(path, mode, "git hash patch source")? {
				state.insert(path.to_owned(), e);
			}
		}
		Ok(state)
	}

	fn tracked_map(&mut self, index: &EntryMap) -> Result<EntryMap> {
		let mut map = EntryMap::new();
		for (p, e) in index {
			if let Some(entry) = self.read_blob(p, e.mode, "git hash worktree blob")? {
				map.insert(p.clone(), entry);
			}
		}
		Ok(map)
	}

	fn untracked_map(&mut self, index: &EntryMap) -> Result<EntryMap> {
		let mut walk_idx = load_index_or_head(self.gix, "git read index for untracked files")?;
		for e in walk_idx.entries_mut() {
			e.flags.insert(Flags::UPTODATE);
		}
		let opts = self
			.gix
			.dirwalk_options()
			.map_err(be("git untracked options"))?;
		let walk = self
			.gix
			.dirwalk_iter(walk_idx, std::iter::empty::<gix::bstr::BString>(), Default::default(), opts)
			.map_err(be("git untracked walk"))?;
		let mut map = EntryMap::new();
		for item in walk {
			let item = item.map_err(be("git untracked walk"))?;
			if item.entry.status != DirStatus::Untracked
				|| !matches!(item.entry.disk_kind, Some(DirKind::File | DirKind::Symlink))
			{
				continue;
			}
			let path = item.entry.rela_path.to_str_lossy().into_owned();
			if !index.contains_key(&path)
				&& let Some(e) = read_wt_blob(
					self.repo,
					self.gix,
					&mut self.filter,
					&path,
					Mode::FILE,
					"git hash untracked blob",
				)? {
				map.insert(path, e);
			}
		}
		Ok(map)
	}
}

fn read_wt_blob(
	repo: &GitRepo,
	gix: &gix::Repository,
	filter: &mut WorktreeFilter<'_>,
	rela: &str,
	index_mode: Mode,
	op: &'static str,
) -> Result<Option<FileEntry>> {
	let path = repo.root().join(rela);
	let meta = match fs::symlink_metadata(&path) {
		Ok(meta) => meta,
		Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
		Err(e) => return Err(e.into()),
	};
	let (bytes, mode) = if meta.file_type().is_symlink() {
		let target = fs::read_link(&path)?;
		#[cfg(unix)]
		let bytes = {
			use std::os::unix::ffi::OsStrExt;
			target.as_os_str().as_bytes().to_vec()
		};
		#[cfg(not(unix))]
		let bytes = target.to_string_lossy().as_bytes().to_vec();
		(bytes, Mode::SYMLINK)
	} else if meta.is_file() {
		#[cfg(unix)]
		let mode = {
			use std::os::unix::fs::PermissionsExt;
			if meta.permissions().mode() & 0o111 != 0 {
				Mode::FILE_EXECUTABLE
			} else {
				Mode::FILE
			}
		};
		#[cfg(not(unix))]
		let mode = index_mode;
		(filter.worktree_to_git(rela, fs::read(&path)?)?, mode)
	} else {
		return Ok(None);
	};
	#[cfg(unix)]
	let _ = index_mode;
	Ok(Some(FileEntry::new(write_blob(gix, &bytes, op)?, mode)))
}

impl GitRepo {
	/// Apply a git-format patch to the worktree or index.
	pub fn apply_patch(&self, patch_text: &str, options: &ApplyOptions) -> Result<()> {
		let _inv = InvalidateOnDrop(self);
		if patch_text.trim().is_empty() {
			return Ok(());
		}
		let patches = parse_patch(patch_text).map_err(ApplyFailure::into_error)?;
		let repo = self.gix()?;
		if options.cached {
			// Lock before reading so another git writer's entries are not
			// clobbered.
			let index_path = options.index_path.as_deref();
			let lock = lock_index(&repo, index_path)?;
			let mut state = index_map_at(&repo, index_path)?;
			apply_patches_to_map(&repo, &mut state, &patches, options)?;
			return write_index_map_at(&repo, &state, index_path, lock);
		}
		let mut wt = Worktree::new(self, &repo, apply_filter(&repo, &patches, options.reverse)?);
		let mut state = wt.patch_map(&patches, options.reverse)?;
		apply_patches_to_map(&repo, &mut state, &patches, options)?;
		for patch in &patches {
			let (src, dst, ..) = patch_sides(patch, options.reverse);
			if let Some(src) = src
				&& dst != Some(src)
			{
				remove_wt(self, src)?;
			}
			if let Some(dst) = dst {
				let entry = state
					.get(dst)
					.ok_or_else(|| err_patch(format!("missing applied path {dst}")))?;
				if entry.mode == Mode::COMMIT {
					// Gitlinks only ensure their directory; initialized submodules
					// stay untouched.
					validate_repo_path(dst).map_err(ApplyFailure::into_error)?;
					fs::create_dir_all(self.root().join(dst))?;
				} else {
					wt.write_entry(dst, entry)?;
				}
			}
		}
		Ok(())
	}

	/// Check whether a patch applies without changing the index or worktree.
	pub fn can_apply_patch(&self, patch_text: &str, options: &ApplyOptions) -> Result<bool> {
		if patch_text.trim().is_empty() {
			return Ok(true);
		}
		let Ok(patches) = parse_patch(patch_text) else {
			return Ok(false);
		};
		let repo = self.gix()?.with_object_memory();
		let mut state = if options.cached {
			index_map_at(&repo, options.index_path.as_deref())?
		} else {
			let mut wt = Worktree::new(self, &repo, apply_filter(&repo, &patches, options.reverse)?);
			wt.patch_map(&patches, options.reverse)?
		};
		try_apply(&repo, &mut state, &patches, options)
	}

	/// Prepare the shared index before publishing a selective commit. The
	/// caller holds the returned lock across the HEAD compare-and-swap.
	pub(super) fn prepare_commit_index(
		repo: &gix::Repository,
		selection: &str,
		hook_patch: &str,
		parent_commit: Option<gix::hash::ObjectId>,
	) -> Result<(gix::lock::File, Vec<String>)> {
		let selection = parse_patch(selection).map_err(ApplyFailure::into_error)?;
		let hook_patches = if hook_patch.is_empty() {
			Vec::new()
		} else {
			parse_patch(hook_patch).map_err(ApplyFailure::into_error)?
		};
		let lock = lock_index(repo, None)
			.map_err(be("git commit: could not lock the shared index; commit not published"))?;
		let index = load_index_or_head(repo, "git commit read shared index")?;
		super::mutate::reject_unmerged_index(&index, "git commit")?;
		let mut state = index_state_map(&index);
		// Loaded lazily only on patches failing both apply probes: rename
		// evidence must come from the untouched index and parent tree.
		let (mut orig_idx, mut parent_tree, mut kept) = (None, None, BTreeSet::new());
		let fwd = ApplyOptions { cached: true, ..Default::default() };
		let rev = ApplyOptions { cached: true, reverse: true, ..Default::default() };
		for patch in selection.iter().chain(&hook_patches) {
			let paths = [patch.old_path.as_deref(), patch.new_path.as_deref()];
			if paths.iter().flatten().any(|p| kept.contains(p)) {
				continue;
			}
			let slice = std::slice::from_ref(patch);
			if try_apply(repo, &mut state, slice, &fwd)? {
				continue;
			}
			let mut affected = paths
				.into_iter()
				.flatten()
				.filter_map(|p| state.get_key_value(p).map(|(k, v)| (k.clone(), v.clone())))
				.collect();
			if try_apply(repo, &mut affected, slice, &rev)? {
				continue;
			}
			// Staged `git mv` fails both probes; adopt the committed blob only if
			// the index staged that unambiguous rename (issue #20298).
			let orig = &*orig_idx.get_or_insert_with(|| index_state_map(&index));
			if !(patch.old_path.is_some() && patch.old_path == patch.new_path)
				&& let Some(new_path) = patch.new_path.as_deref()
				&& let Some(parent) = parent_commit
				&& let Some(staged) = orig.get(new_path)
				&& !staged.intent_to_add
				&& state.get(new_path) == Some(staged)
			{
				if parent_tree.is_none() {
					parent_tree = Some(tree_map(repo, super::mutate::commit_tree(repo, &parent)?)?);
				}
				let old_tree = parent_tree.as_ref().expect("parent tree loaded");
				let same = |e: &FileEntry| e.id == staged.id && e.mode == staged.mode;
				let mut deleted = old_tree
					.iter()
					.filter(|&(p, e)| !orig.contains_key(p) && same(e));
				let src_ok = deleted
					.next()
					.is_some_and(|(src, _)| match patch.old_path.as_deref() {
						Some(old) => old == src.as_str(),
						None => selection
							.iter()
							.any(|o| o.new_path.is_none() && o.old_path.as_ref() == Some(src)),
					});
				let renamed = !old_tree.contains_key(new_path)
					&& src_ok
					&& deleted.next().is_none()
					&& !orig.iter().any(|(p, e)| {
						p != new_path && !e.intent_to_add && same(e) && !old_tree.contains_key(p)
					});
				if renamed {
					let mut probe = EntryMap::new();
					if let Some(old_path) = patch.old_path.as_deref()
						&& let Some(base) = old_tree.get(old_path)
					{
						probe.insert(old_path.to_owned(), base.clone());
					}
					if apply_patches_to_map(repo, &mut probe, slice, &fwd).is_ok()
						&& let Some(entry) = probe.get(new_path)
					{
						state.insert(new_path.to_owned(), entry.clone());
						continue;
					}
				}
			}
			kept.extend(paths.into_iter().flatten());
		}
		let notes = kept
			.into_iter()
			.map(|path| {
				format!(
					"{path}: its shared-index entry holds someone else's staged changes and was left \
					 as is; inspect `git diff --cached` before committing it."
				)
			})
			.collect();
		Ok((prepare_index_map(repo, &state, None, Some(&index), lock)?, notes))
	}

	/// Stage selected hunks from a supplied or freshly generated worktree diff.
	pub fn stage_hunks(&self, selections: &[HunkSelection], raw_diff: Option<&str>) -> Result<()> {
		let _inv = InvalidateOnDrop(self);
		if selections.is_empty() {
			return Ok(());
		}
		let owned;
		let raw_diff = if let Some(raw) = raw_diff {
			raw
		} else {
			owned = self.diff_text(&DiffOptions::default())?;
			&owned
		};
		let files = parse_patch(raw_diff).map_err(ApplyFailure::into_error)?;
		let by_path = files_by_path(&files);
		let mut parts = Vec::with_capacity(selections.len());
		for sel in selections {
			let file = by_path
				.get(sel.path.as_str())
				.ok_or_else(|| err_patch(format!("No diff found for {}", sel.path)))?;
			let Some(selected) = selected_hunks(file, sel).map_err(err_patch)? else {
				parts.push(file.raw.clone());
				continue;
			};
			let mut part = file
				.raw
				.find("\n@@")
				.map_or(file.raw.as_str(), |p| &file.raw[..=p])
				.to_owned();
			for hunk in selected {
				if !part.ends_with('\n') {
					part.push('\n');
				}
				part.push_str(&hunk.raw);
			}
			parts.push(part);
		}
		self.apply_patch(&join_patches(&parts), &ApplyOptions { cached: true, ..Default::default() })
	}

	/// Cherry-pick one commit with a fail-clean three-way tree merge.
	pub fn cherry_pick(&self, rev: &str) -> Result<()> {
		let _inv = InvalidateOnDrop(self);
		let repo = self.gix()?;
		let picked_id = repo
			.rev_parse_single(rev)
			.map_err(be("git cherry-pick resolve"))?
			.detach();
		let picked = repo
			.find_commit(picked_id)
			.map_err(be("git cherry-pick commit"))?;
		let parent_tree = match picked.parent_ids().next() {
			Some(pid) => commit_tree_id(&repo, pid.detach(), "git cherry-pick parent")?,
			None => repo.empty_tree().id().detach(),
		};
		let (head_id, head_tree) = head_commit_tree(&repo, "git cherry-pick HEAD")?;
		let picked_tree = picked
			.tree_id()
			.map_err(be("git cherry-pick picked tree"))?
			.detach();
		let merged_tree = merge_trees(
			&repo,
			parent_tree,
			head_tree,
			picked_tree,
			("base", "HEAD", rev),
			"git cherry-pick",
		)?
		.ok_or_else(|| Error::Conflict { paths: Vec::new() })?;
		if merged_tree == head_tree {
			return Err(Error::EmptyCherryPick { sha: picked_id.to_string() });
		}
		let (head_map, merged) = (tree_map(&repo, head_tree)?, tree_map(&repo, merged_tree)?);
		let changed: PathSet = head_map
			.keys()
			.chain(merged.keys())
			.filter(|p| head_map.get(*p) != merged.get(*p))
			.cloned()
			.collect();
		let unstaged = unstaged_changed_paths(&repo, &head_map, &changed)?;
		let mut wt = Worktree::new(self, &repo, WorktreeFilter::staging(&repo, "git cherry-pick")?);
		// Picked paths with unstaged edits get `HEAD + edits + pick`, merged
		// fail-clean.
		let local_map;
		let worktree = if unstaged.is_empty() {
			&merged
		} else {
			let mut editor = repo
				.find_tree(head_tree)
				.map_err(be("git cherry-pick HEAD tree"))?
				.edit()
				.map_err(be("git cherry-pick edit tree"))?;
			for path in &unstaged {
				let mode = head_map.get(path).map_or(Mode::FILE, |e| e.mode);
				match wt.read_blob(path, mode, "git hash worktree blob")? {
					Some(e) => {
						editor
							.upsert(path.as_str(), entry_kind(e.mode), e.id)
							.map_err(be("git cherry-pick edit tree"))?;
					},
					None => {
						editor
							.remove(path.as_str())
							.map_err(be("git cherry-pick edit tree"))?;
					},
				}
			}
			let local_tree = editor
				.write()
				.map_err(be("git cherry-pick write tree"))?
				.detach();
			let merged_local = merge_trees(
				&repo,
				head_tree,
				local_tree,
				merged_tree,
				("HEAD", "local changes", rev),
				"git cherry-pick",
			)?
			.ok_or_else(|| overwrite_error(&unstaged))?;
			local_map = tree_map(&repo, merged_local)?;
			&local_map
		};
		let author = picked.author().map_err(be("git cherry-pick author"))?;
		let committer = repo
			.committer()
			.ok_or_else(|| Error::backend("git cherry-pick", "committer identity is not configured"))?
			.map_err(be("git cherry-pick committer"))?;
		let message = picked
			.message_raw()
			.map_err(be("git cherry-pick message"))?
			.to_str_lossy();
		repo
			.commit_as(committer, author, "HEAD", message.as_ref(), merged_tree, [head_id])
			.map_err(be("git cherry-pick commit"))?;
		checkout_changed_paths(&mut wt, &merged, worktree, &changed, &unstaged)
	}

	/// Stash index, tracked worktree changes, and untracked files.
	pub fn stash_push(&self, message: Option<&str>) -> Result<bool> {
		let _inv = InvalidateOnDrop(self);
		let repo = self.gix()?;
		let (head_id, head_tree) = head_commit_tree(&repo, "git stash HEAD")?;
		let (head_map, index) = (tree_map(&repo, head_tree)?, index_map(&repo)?);
		let mut wt = Worktree::new(self, &repo, WorktreeFilter::staging(&repo, "git stash")?);
		let (tracked, untracked) = (wt.tracked_map(&index)?, wt.untracked_map(&index)?);
		if index == head_map && tracked == index && untracked.is_empty() {
			return Ok(false);
		}
		let label = message.unwrap_or("WIP");
		let idx_c = repo
			.new_commit(format!("index on HEAD: {label}"), write_tree_map(&repo, &index)?, [head_id])
			.map_err(be("git stash index commit"))?;
		let unt_c = repo
			.new_commit(
				"untracked files on HEAD",
				write_tree_map(&repo, &untracked)?,
				std::iter::empty::<Oid>(),
			)
			.map_err(be("git stash untracked commit"))?;
		let stash_c = repo
			.new_commit(label, write_tree_map(&repo, &tracked)?, [
				head_id,
				idx_c.id().detach(),
				unt_c.id().detach(),
			])
			.map_err(be("git stash commit"))?;
		update_reference(
			&repo,
			"git stash ref",
			"refs/stash",
			stash_c.id().detach(),
			PreviousValue::Any,
			&format!("On HEAD: {label}"),
			true,
		)?;
		wt.write_map(&tracked, &head_map)?;
		write_index_map_at(&repo, &head_map, None, lock_index(&repo, None)?)?;
		for path in untracked.keys() {
			remove_wt(self, path)?;
		}
		Ok(true)
	}

	/// Try to pop the top stash without leaving partial conflict state.
	pub fn stash_try_pop(&self, reinstate_index: bool) -> Result<bool> {
		let _inv = InvalidateOnDrop(self);
		let repo = self.gix()?;
		let Some(stash_ref) = repo
			.try_find_reference("refs/stash")
			.map_err(be("git stash resolve"))?
		else {
			return Ok(false);
		};
		let stash_id = stash_ref.id().detach();
		let stash_log = fs::read(self.info().common_dir.join("logs/refs/stash")).ok();
		let stash = repo.find_commit(stash_id).map_err(be("git stash commit"))?;
		let parents: Vec<_> = stash.parent_ids().map(|id| id.detach()).collect();
		if parents.len() < 2 {
			return Err(Error::backend("git stash pop", "stash commit has fewer than two parents"));
		}
		let base_tree = commit_tree_id(&repo, parents[0], "git stash base")?;
		let stash_tree = stash.tree_id().map_err(be("git stash tree"))?.detach();
		let cur_index = index_map(&repo)?;
		let mut wt = Worktree::new(self, &repo, WorktreeFilter::staging(&repo, "git stash")?);
		let cur_wt = wt.tracked_map(&cur_index)?;
		let merge = |ours, theirs| {
			merge_trees(
				&repo,
				base_tree,
				ours,
				theirs,
				("base", "current", "stashed"),
				"git tree merge",
			)
		};
		let Some(wt_tree) = merge(write_tree_map(&repo, &cur_wt)?, stash_tree)? else {
			return Ok(false);
		};
		let merged_wt = tree_map(&repo, wt_tree)?;
		let merged_index = if reinstate_index {
			let stash_idx = commit_tree_id(&repo, parents[1], "git stash index")?;
			let Some(t) = merge(write_tree_map(&repo, &cur_index)?, stash_idx)? else {
				return Ok(false);
			};
			Some(tree_map(&repo, t)?)
		} else {
			None
		};
		let untracked = match parents.get(2) {
			Some(&p) => tree_map(&repo, commit_tree_id(&repo, p, "git stash untracked")?)?,
			None => EntryMap::new(),
		};
		if untracked
			.keys()
			.any(|p| self.root().join(p).symlink_metadata().is_ok())
		{
			return Ok(false);
		}
		wt.write_map(&cur_wt, &merged_wt)?;
		for (p, e) in &untracked {
			wt.write_entry(p, e)?;
		}
		if let Some(idx) = merged_index {
			write_index_map_at(&repo, &idx, None, lock_index(&repo, None)?)?;
		}
		let prev = stash_log
			.as_deref()
			.and_then(|log| {
				let end = log.iter().rposition(|&b| b != b'\n')? + 1;
				let start = log[..end]
					.iter()
					.rposition(|&b| b == b'\n')
					.map_or(0, |p| p + 1);
				Some((
					Oid::from_hex(log.get(start..end)?.split(|&b| b == b' ').next()?).ok()?,
					&log[..start],
				))
			})
			.filter(|(id, _)| !id.is_null());
		match prev {
			Some((previous, prior_log)) => {
				update_reference(
					&repo,
					"git stash drop",
					"refs/stash",
					previous,
					PreviousValue::MustExistAndMatch(Target::Object(stash_id)),
					"stash: drop",
					false,
				)?;
				fs::write(self.info().common_dir.join("logs/refs/stash"), prior_log)?;
			},
			None => {
				stash_ref.delete().map_err(be("git stash drop"))?;
			},
		}
		Ok(true)
	}
}

fn try_apply(
	repo: &gix::Repository,
	state: &mut EntryMap,
	patches: &[FilePatch],
	opts: &ApplyOptions,
) -> Result<bool> {
	match apply_patches_to_map(repo, state, patches, opts) {
		Ok(()) => Ok(true),
		Err(Error::PatchFailed { .. } | Error::Conflict { .. }) => Ok(false),
		Err(err) => Err(err),
	}
}

fn files_by_path(files: &[FilePatch]) -> BTreeMap<&str, &FilePatch> {
	files
		.iter()
		.filter_map(|f| {
			f.new_path
				.as_deref()
				.or(f.old_path.as_deref())
				.map(|p| (p, f))
		})
		.collect()
}

fn selected_hunks<'a>(
	file: &'a FilePatch,
	sel: &HunkSelection,
) -> std::result::Result<Option<Vec<&'a Hunk>>, String> {
	if matches!(sel.hunks, HunkSpec::All) {
		return Ok(None);
	}
	if !file.binary.is_empty() {
		return Err(format!("Cannot select hunks for binary file {}", sel.path));
	}
	let hunks: Vec<_> = match &sel.hunks {
		HunkSpec::All => return Ok(None),
		HunkSpec::Indices(indices) => {
			let wanted: BTreeSet<_> = indices.iter().map(|i| (*i).max(1) as usize).collect();
			file
				.hunks
				.iter()
				.enumerate()
				.filter(|(i, _)| wanted.contains(&(i + 1)))
				.map(|(_, h)| h)
				.collect()
		},
		HunkSpec::Lines { start, end } => file
			.hunks
			.iter()
			.filter(|h| {
				let first = h.new_start as u32;
				first <= *end && first.saturating_add(h.new_count as u32).saturating_sub(1) >= *start
			})
			.collect(),
	};
	if hunks.is_empty() {
		return Err(format!("No hunks selected for {}", sel.path));
	}
	Ok(Some(hunks))
}

/// Join patch parts verbatim, adding one final newline only when absent.
pub fn join_patches(parts: &[String]) -> String {
	let mut joined = String::with_capacity(
		parts
			.iter()
			.map(|p| p.len() + usize::from(!p.ends_with('\n')))
			.sum(),
	);
	for part in parts {
		joined.push_str(part);
		if !part.ends_with('\n') {
			joined.push('\n');
		}
	}
	joined
}

/// Validate hunk selections against a raw git diff.
pub fn validate_hunk_selections(
	raw_diff: &str,
	selections: &[HunkSelection],
) -> Vec<HunkSelectionError> {
	let Ok(files) = parse_patch(raw_diff) else {
		return Vec::new();
	};
	let by_path = files_by_path(&files);
	selections
		.iter()
		.filter_map(|sel| {
			let message = selected_hunks(by_path.get(sel.path.as_str())?, sel).err()?;
			Some(HunkSelectionError { path: sel.path.clone(), message })
		})
		.collect()
}

fn parse_patch(text: &str) -> PResult<Vec<FilePatch>> {
	let starts: Vec<_> = text
		.match_indices("diff --git ")
		.filter(|(idx, _)| *idx == 0 || text.as_bytes()[idx - 1] == b'\n')
		.map(|(i, _)| i)
		.collect();
	if starts.is_empty() {
		return Err(inv("patch has no diff --git header"));
	}
	starts
		.iter()
		.copied()
		.enumerate()
		.map(|(i, s)| parse_file_patch(&text[s..starts.get(i + 1).copied().unwrap_or(text.len())]))
		.collect()
}

fn parse_file_patch(raw: &str) -> PResult<FilePatch> {
	let lines: Vec<&str> = if raw.len() < 64 {
		raw.split_inclusive('\n').collect()
	} else {
		xutf::lines_str(raw, xutf::LineEnds::Lf)
			.map(|l| l.with_end())
			.collect()
	};
	let first = lines.first().map_or_default(|l| l.trim_end_matches('\n'));
	let paths = first
		.strip_prefix("diff --git ")
		.ok_or_else(|| inv("invalid diff header"))?;
	let (old_path, new_path, ambiguous) = split_diff_paths(paths)?;
	let mut patch = FilePatch {
		old_path: Some(old_path),
		new_path: Some(new_path),
		old_mode: None,
		new_mode: None,
		old_oid:  None,
		new_oid:  None,
		hunks:    Vec::new(),
		binary:   Vec::new(),
		raw:      raw.to_owned(),
	};
	// Ambiguous headers stay untrusted until `---`/`+++`/`rename` confirms them.
	let (mut confirmed, mut idx) = (!ambiguous, 1);
	while let Some(&raw_line) = lines.get(idx) {
		let line = raw_line.trim_end_matches('\n');
		let p = |prefix| line.strip_prefix(prefix);
		if let Some(v) = p("old mode ") {
			patch.old_mode = parse_mode(v);
		} else if let Some(v) = p("new mode ") {
			patch.new_mode = parse_mode(v);
		} else if let Some(v) = p("new file mode ") {
			patch.old_path = None;
			patch.new_mode = parse_mode(v);
		} else if let Some(v) = p("deleted file mode ") {
			patch.new_path = None;
			patch.old_mode = parse_mode(v);
		} else if let Some(v) = p("rename from ") {
			patch.old_path = Some(decode_path(v)?);
			confirmed = true;
		} else if let Some(v) = p("rename to ") {
			patch.new_path = Some(decode_path(v)?);
			confirmed = true;
		} else if let Some(v) = p("--- ") {
			patch.old_path = parse_marker_path(v, 'a')?;
			confirmed = true;
		} else if let Some(v) = p("+++ ") {
			patch.new_path = parse_marker_path(v, 'b')?;
			confirmed = true;
		} else if let Some(v) = p("index ") {
			let mut parts = v.split_whitespace();
			if let Some((old, new)) = parts.next().unwrap_or_default().split_once("..") {
				patch.old_oid = Some(old.to_owned());
				patch.new_oid = Some(new.to_owned());
			}
			if let Some(m) = parts.next().and_then(parse_mode) {
				patch.old_mode.get_or_insert(m);
				patch.new_mode.get_or_insert(m);
			}
		} else if line.starts_with("@@") {
			let (hunk, next) = parse_hunk(&lines, idx)?;
			patch.hunks.push(hunk);
			idx = next;
			continue;
		} else if line == "GIT binary patch" {
			idx += 1;
			while let Some(hdr) = lines.get(idx).map(|l| l.trim_end_matches('\n')) {
				let Some((kind, size)) = parse_binary_header(hdr) else {
					break;
				};
				idx += 1;
				let mut encoded = Vec::new();
				while let Some(data) = lines.get(idx).map(|l| l.trim_end_matches('\n')) {
					if data.is_empty() {
						idx += 1;
						break;
					}
					if parse_binary_header(data).is_some() {
						break;
					}
					encoded.push(data.to_owned());
					idx += 1;
				}
				patch.binary.push(BinaryBlock { kind, size, encoded });
			}
			continue;
		}
		idx += 1;
	}
	if !confirmed {
		return Err(inv(
			"diff --git header paths are ambiguous and no ---/+++/rename record confirms them",
		));
	}
	if patch.hunks.is_empty()
		&& patch.binary.is_empty()
		&& patch.old_path == patch.new_path
		&& patch.old_mode == patch.new_mode
	{
		return Err(inv("patch contains no change"));
	}
	Ok(patch)
}

/// Split `diff --git a/<old> b/<new>`; the third value flags a first-space
/// guess that whole-path records must confirm before applying.
fn split_diff_paths(paths: &str) -> PResult<(String, String, bool)> {
	if let Some(quoted) = paths.strip_prefix('"') {
		let (old, rest) = parse_quoted_path(quoted)?;
		let rest = rest.trim_start_matches(' ');
		let new = if let Some(q) = rest.strip_prefix('"') {
			let (new, tail) = parse_quoted_path(q)?;
			if !tail.is_empty() {
				return Err(inv("trailing bytes after quoted path"));
			}
			new
		} else if rest.is_empty() {
			return Err(inv("diff header lacks the second path"));
		} else {
			rest.to_owned()
		};
		return Ok((strip_side_path(&old, 'a'), strip_side_path(&new, 'b'), false));
	}
	if let Some(quote) = paths.find('"') {
		let sep = quote
			.checked_sub(1)
			.filter(|&s| paths.as_bytes()[s] == b' ')
			.ok_or_else(|| inv("quoted path lacks a separator"))?;
		let (new, tail) = parse_quoted_path(&paths[quote + 1..])?;
		if !tail.is_empty() {
			return Err(inv("trailing bytes after quoted path"));
		}
		return Ok((strip_side_path(&paths[..sep], 'a'), strip_side_path(&new, 'b'), false));
	}
	if let Some((old, new)) = split_unquoted_paths(paths) {
		return Ok((old, new, false));
	}
	let (old, new) = paths
		.split_once(' ')
		.ok_or_else(|| inv("invalid diff paths"))?;
	Ok((strip_side_path(old, 'a'), strip_side_path(new, 'b'), new.contains(' ')))
}

/// Split unquoted `a/<old> b/<new>`: prefer matching sides, then a lone ` b/`.
pub(super) fn split_unquoted_paths(paths: &str) -> Option<(String, String)> {
	let (mut same, mut only, mut count) = (None, None, 0);
	for (space, _) in paths.match_indices(' ') {
		let (old_tok, new_tok) = (&paths[..space], &paths[space + 1..]);
		if new_tok.len() <= 2 || !new_tok.starts_with("b/") {
			continue;
		}
		count += 1;
		only = Some((old_tok, new_tok));
		if same.is_none()
			&& let (Some(o), Some(n)) = (old_tok.strip_prefix("a/"), new_tok.strip_prefix("b/"))
			&& o == n
		{
			same = Some((o.to_owned(), n.to_owned()));
		}
	}
	same.or_else(|| {
		(count == 1)
			.then_some(only)
			.flatten()
			.map(|(o, n)| (strip_side_path(o, 'a'), strip_side_path(n, 'b')))
	})
}

/// Decode a quoted path (opening quote consumed) and return the trailing slice.
fn parse_quoted_path(quoted: &str) -> PResult<(String, &str)> {
	let (bytes, mut out, mut i) = (quoted.as_bytes(), Vec::new(), 0);
	while i < bytes.len() {
		match bytes[i] {
			b'"' => return Ok((String::from_utf8_lossy(&out).into_owned(), &quoted[i + 1..])),
			b'\\' => {
				let esc = *bytes
					.get(i + 1)
					.ok_or_else(|| inv("unterminated escape in quoted path"))?;
				i += 2;
				// Git's unquote_c_style accepts only first octal digit 0-3 plus two
				// more.
				let byte = if let Some(&(_, v)) = C_ESCAPES.iter().find(|&&(k, _)| k == esc) {
					v
				} else if (b'0'..=b'3').contains(&esc) {
					let mut val = u32::from(esc - b'0');
					for _ in 0..2 {
						let d = bytes
							.get(i)
							.copied()
							.filter(|b| (b'0'..=b'7').contains(b))
							.ok_or_else(|| inv("invalid octal escape in quoted path"))?;
						val = (val << 3) | u32::from(d - b'0');
						i += 1;
					}
					val as u8
				} else if (b'4'..=b'7').contains(&esc) {
					return Err(inv("invalid octal escape in quoted path"));
				} else {
					return Err(inv(format!("invalid escape \\{} in quoted path", esc as char)));
				};
				out.push(byte);
			},
			b => {
				out.push(b);
				i += 1;
			},
		}
	}
	Err(inv("unterminated quoted path"))
}

fn decode_path(v: &str) -> PResult<String> {
	v.strip_prefix('"')
		.map_or_else(|| Ok(v.to_owned()), |q| Ok(parse_quoted_path(q)?.0))
}

/// Whether a path must be C-quoted in a diff record to survive parsing.
pub(super) fn path_needs_quoting(path: &str) -> bool {
	path
		.bytes()
		.any(|b| matches!(b, b'"' | b'\\') || b < 0x20 || b == 0x7f)
}

/// Write `path` as a C-quoted diff token with `prefix` inside the quotes.
pub(super) fn write_quoted_path(out: &mut String, prefix: &str, path: &str) {
	out.push('"');
	out.push_str(prefix);
	for ch in path.chars() {
		if ch.is_ascii()
			&& let Some(&(k, _)) = C_ESCAPES.iter().find(|&&(_, v)| v == ch as u8)
		{
			out.extend(['\\', k as char]);
		} else if (ch as u32) < 0x20 || ch as u32 == 0x7f {
			let b = ch as u8;
			out.extend([
				'\\',
				(b'0' + (b >> 6)) as char,
				(b'0' + ((b >> 3) & 7)) as char,
				(b'0' + (b & 7)) as char,
			]);
		} else {
			out.push(ch);
		}
	}
	out.push('"');
}

fn strip_side_path(path: &str, side: char) -> String {
	path
		.strip_prefix(side)
		.and_then(|s| s.strip_prefix('/'))
		.unwrap_or(path)
		.to_owned()
}
fn parse_marker_path(value: &str, side: char) -> PResult<Option<String>> {
	let path = if value.starts_with('"') {
		decode_path(value)?
	} else {
		value.split('\t').next().unwrap_or(value).to_owned()
	};
	Ok((path != "/dev/null").then(|| strip_side_path(&path, side)))
}
fn parse_mode(value: &str) -> Option<Mode> {
	Mode::from_bits(u32::from_str_radix(value.trim(), 8).ok()?)
}
fn parse_binary_header(line: &str) -> Option<(BinaryKind, usize)> {
	let (kind, size) = line.split_once(' ')?;
	let kind = match kind {
		"literal" => BinaryKind::Literal,
		"delta" => BinaryKind::Delta,
		_ => return None,
	};
	Some((kind, size.parse().ok()?))
}

fn parse_hunk(lines: &[&str], start: usize) -> PResult<(Hunk, usize)> {
	let header = lines[start].trim_end_matches('\n');
	let (old, new) = header
		.strip_prefix("@@ -")
		.and_then(|v| v.split_once(" @@").map(|p| p.0))
		.and_then(|b| b.split_once(" +"))
		.ok_or_else(|| inv(format!("invalid hunk header: {header}")))?;
	let rng = |v: &str| -> PResult<(usize, usize)> {
		let (s, c) = v.split_once(',').unwrap_or((v, "1"));
		let bad = |_| inv(format!("invalid hunk range: {header}"));
		Ok((s.parse().map_err(bad)?, c.parse().map_err(bad)?))
	};
	let ((old_start, old_count), (new_start, new_count)) = (rng(old)?, rng(new)?);
	let (mut body, mut raw, mut i) = (Vec::<HunkLine>::new(), String::from(lines[start]), start + 1);
	while let Some(&line) = lines.get(i) {
		let bare = line.trim_end_matches('\n');
		if bare.starts_with("@@") || bare.starts_with("diff --git ") || bare == "GIT binary patch" {
			break;
		}
		if let Some(kind @ (b' ' | b'+' | b'-')) = bare.as_bytes().first().copied() {
			body.push(HunkLine { kind, data: bare.as_bytes()[1..].to_vec(), no_newline: false });
		} else if bare == "\\ No newline at end of file" {
			body
				.last_mut()
				.ok_or_else(|| inv("orphan no-newline marker"))?
				.no_newline = true;
		} else {
			break;
		}
		raw.push_str(line);
		i += 1;
	}
	if body.iter().filter(|l| l.kind != b'+').count() != old_count
		|| body.iter().filter(|l| l.kind != b'-').count() != new_count
	{
		return Err(inv(format!("hunk count mismatch in {header}")));
	}
	Ok((Hunk { old_start, old_count, new_start, new_count, lines: body, raw }, i))
}

fn apply_patches_to_map(
	repo: &gix::Repository,
	state: &mut EntryMap,
	patches: &[FilePatch],
	opts: &ApplyOptions,
) -> Result<()> {
	for patch in patches {
		let (src_path, dst_path, src_mode, dst_mode) = patch_sides(patch, opts.reverse);
		// Creates may land on an intent-to-add entry, which git treats as absent.
		if src_path.is_none()
			&& dst_path
				.and_then(|p| state.get(p))
				.is_some_and(|e| !e.intent_to_add)
		{
			return Err(err_patch(format!("{} already exists", dst_path.unwrap_or_default())));
		}
		let source = src_path.and_then(|p| state.get(p).cloned());
		if src_path.is_some() && source.is_none() {
			return Err(err_patch(format!("{} does not exist", src_path.unwrap_or_default())));
		}
		if src_mode.is_some_and(|m| source.as_ref().is_some_and(|e| e.mode != m)) {
			return Err(err_patch(format!(
				"mode does not match for {}",
				src_path.unwrap_or_default()
			)));
		}
		let is_gitlink =
			source.as_ref().is_some_and(|e| e.mode == Mode::COMMIT) || dst_mode == Some(Mode::COMMIT);
		let next_entry = if is_gitlink {
			let (pre, post) = if opts.reverse {
				(b'+', b'-')
			} else {
				(b'-', b'+')
			};
			// Gitlink preimage is verified only in the index; pure renames keep
			// source commit.
			let changed = !patch.hunks.is_empty();
			if opts.cached
				&& changed
				&& let Some(e) = &source
				&& e.id != gitlink_id(patch, pre)?
			{
				return Err(err_patch(format!(
					"gitlink does not match for {}",
					src_path.unwrap_or_default()
				)));
			}
			dst_path
				.map(|path| -> Result<_> {
					validate_repo_path(path).map_err(ApplyFailure::into_error)?;
					let id = match &source {
						Some(e) if !changed => e.id,
						_ => gitlink_id(patch, post)?,
					};
					Ok(FileEntry::new(id, Mode::COMMIT))
				})
				.transpose()?
		} else {
			// Direct binary applies verify the preimage OID before replacing
			// bytes.
			if !opts.three_way {
				ensure_binary_preimage(repo, patch, source.as_ref().map(|e| e.id), opts.reverse)
					.map_err(ApplyFailure::into_error)?;
			}
			let src_bytes = source
				.as_ref()
				.map_or_else(|| Ok(Vec::new()), |e| blob_bytes(repo, e.id))?;
			let bytes = match apply_file_bytes(patch, &src_bytes, opts.reverse) {
				Ok(b) => b,
				Err(ApplyFailure::Context(_)) if opts.three_way => {
					merge_patch_bytes(repo, patch, source.as_ref(), opts.reverse)?
				},
				Err(e) => return Err(e.into_error()),
			};
			dst_path
				.map(|path| -> Result<_> {
					validate_repo_path(path).map_err(ApplyFailure::into_error)?;
					let mode = dst_mode
						.or_else(|| source.as_ref().map(|e| e.mode))
						.or(src_mode)
						.unwrap_or(Mode::FILE);
					Ok(FileEntry::new(write_blob(repo, &bytes, "git apply write blob")?, mode))
				})
				.transpose()?
		};
		if let (Some(p), Some(e)) = (dst_path, next_entry) {
			state.insert(p.to_owned(), e);
		}
		if let Some(p) = src_path
			&& dst_path != Some(p)
		{
			state.remove(p);
		}
	}
	Ok(())
}

fn gitlink_id(patch: &FilePatch, kind: u8) -> Result<Oid> {
	let id = patch
		.hunks
		.iter()
		.flat_map(|h| &h.lines)
		.find(|l| l.kind == kind)
		.and_then(|l| l.data.strip_prefix(b"Subproject commit "))
		.ok_or_else(|| err_patch("gitlink patch lacks a commit id"))?;
	Oid::from_hex(id).map_err(|_| err_patch("gitlink patch has an invalid commit id"))
}

fn patch_sides(
	patch: &FilePatch,
	reverse: bool,
) -> (Option<&str>, Option<&str>, Option<Mode>, Option<Mode>) {
	if reverse {
		(patch.new_path.as_deref(), patch.old_path.as_deref(), patch.new_mode, patch.old_mode)
	} else {
		(patch.old_path.as_deref(), patch.new_path.as_deref(), patch.old_mode, patch.new_mode)
	}
}

/// Reject binary patches without full index OIDs or with a mismatched preimage.
fn ensure_binary_preimage(
	repo: &gix::Repository,
	patch: &FilePatch,
	source: Option<Oid>,
	reverse: bool,
) -> PResult<()> {
	if patch.binary.is_empty() {
		return Ok(());
	}
	let hex_len = repo.object_hash().len_in_hex();
	let (pre, post) = if reverse {
		(patch.new_oid.as_deref(), patch.old_oid.as_deref())
	} else {
		(patch.old_oid.as_deref(), patch.new_oid.as_deref())
	};
	let full = |oid: &str| oid.len() == hex_len && oid.bytes().all(|b| b.is_ascii_hexdigit());
	let Some((pre, _)) = pre.zip(post).filter(|&(a, b)| full(a) && full(b)) else {
		return Err(inv("cannot apply binary patch without full index line"));
	};
	let path = if reverse {
		patch.new_path.as_deref()
	} else {
		patch.old_path.as_deref()
	}
	.or(patch.new_path.as_deref())
	.unwrap_or("file");
	// All-zero OID marks creation: preimage must be absent, not empty blob.
	if pre.bytes().all(|b| b == b'0') {
		return if source.is_none() {
			Ok(())
		} else {
			Err(ctx(format!("binary patch creates '{path}' but it already exists")))
		};
	}
	let expected = Oid::from_hex(pre.as_bytes())
		.map_err(|_| inv("binary patch index line has an invalid object id"))?;
	if source.as_ref() == Some(&expected) {
		return Ok(());
	}
	let actual = source.map_or_else(|| "absent".to_owned(), |id| id.to_hex().to_string());
	Err(ctx(format!(
		"binary patch for '{path}' expects {pre}, which does not match the current contents \
		 ({actual})"
	)))
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Line<'a> {
	data:    &'a [u8],
	newline: bool,
}

fn apply_file_bytes(patch: &FilePatch, source: &[u8], reverse: bool) -> PResult<Vec<u8>> {
	if !patch.binary.is_empty() {
		let block = if reverse {
			patch.binary.get(1).or_else(|| patch.binary.first())
		} else {
			patch.binary.first()
		}
		.ok_or_else(|| inv("binary patch has no data block"))?;
		return decode_binary_block(block, source);
	}
	if patch.hunks.is_empty() {
		return Ok(source.to_vec());
	}
	let src: Vec<Line<'_>> = source
		.split_inclusive(|&b| b == b'\n')
		.map(|s| match s.strip_suffix(b"\n") {
			Some(data) => Line { data, newline: true },
			None => Line { data: s, newline: false },
		})
		.collect();
	// Ascending hunks stream into `head`; overlapping hunks materialize and
	// splice.
	let (mut head, mut tail, mut offset): (Vec<Line<'_>>, usize, isize) =
		(Vec::with_capacity(src.len()), 0, 0);
	for hunk in &patch.hunks {
		let (mut old, mut new) = (Vec::new(), Vec::new());
		for l in &hunk.lines {
			let c = Line { data: &l.data, newline: !l.no_newline };
			if l.kind != b'+' {
				old.push(c);
			}
			if l.kind != b'-' {
				new.push(c);
			}
		}
		let (start, count, repl, exp) = if reverse {
			(hunk.new_start, hunk.new_count, old, new)
		} else {
			(hunk.old_start, hunk.old_count, new, old)
		};
		let pos = if count == 0 {
			start as isize
		} else {
			start.saturating_sub(1) as isize
		} + offset;
		if pos < 0 {
			return Err(ctx("hunk position precedes file"));
		}
		let pos = pos as usize;
		let applies = if pos >= head.len() {
			let (from, end) =
				(tail + (pos - head.len()), (tail + (pos - head.len())).saturating_add(exp.len()));
			let ok = src.get(from..end) == Some(&exp[..]);
			if ok {
				head.extend_from_slice(&src[tail..from]);
				head.extend_from_slice(&repl);
				tail = end;
			}
			ok
		} else {
			head.extend_from_slice(&src[tail..]);
			tail = src.len();
			let range = pos..pos + exp.len();
			let ok = head.get(range.clone()) == Some(&exp[..]);
			if ok {
				head.splice(range, repl.iter().copied());
			}
			ok
		};
		if !applies {
			return Err(ctx(format!("hunk at line {start} does not apply")));
		}
		offset += repl.len() as isize - exp.len() as isize;
	}
	head.extend_from_slice(&src[tail..]);
	let mut out = Vec::with_capacity(source.len());
	for line in head {
		out.extend_from_slice(line.data);
		if line.newline {
			out.push(b'\n');
		}
	}
	Ok(out)
}

fn decode_binary_block(block: &BinaryBlock, base: &[u8]) -> PResult<Vec<u8>> {
	const ALPHABET: &[u8; 85] =
		b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz!#$%&()*+-;<=>?@^_`{|}~";
	let mut compressed = Vec::new();
	for line in &block.encoded {
		let bytes = line.as_bytes();
		let len = match *bytes.first().ok_or_else(|| inv("empty binary data line"))? {
			b @ b'A'..=b'Z' => usize::from(b - b'A' + 1),
			b @ b'a'..=b'z' => usize::from(b - b'a' + 27),
			_ => return Err(inv("invalid binary line length")),
		};
		let mut decoded = Vec::with_capacity((bytes.len().saturating_sub(1) / 5) * 4);
		for chunk in bytes[1..].chunks(5) {
			if chunk.len() != 5 {
				return Err(inv("truncated base85 group"));
			}
			let mut val = 0_u32;
			for &b in chunk {
				let d = ALPHABET
					.iter()
					.position(|&c| c == b)
					.ok_or_else(|| inv(format!("invalid base85 byte {b}")))?;
				val = val
					.checked_mul(85)
					.and_then(|v| v.checked_add(d as u32))
					.ok_or_else(|| inv("base85 overflow"))?;
			}
			decoded.extend_from_slice(&val.to_be_bytes());
		}
		if len > decoded.len() {
			return Err(inv("binary line length exceeds payload"));
		}
		compressed.extend_from_slice(&decoded[..len]);
	}
	let mut inflated = vec![0; block.size];
	let (status, consumed, written) = Inflate::default()
		.once(&compressed, &mut inflated)
		.map_err(|e| inv(format!("invalid zlib stream: {e}")))?;
	if status != ZStatus::StreamEnd || consumed != compressed.len() {
		return Err(inv("incomplete zlib stream"));
	}
	inflated.truncate(written);
	if inflated.len() != block.size {
		return Err(inv(format!("binary payload size {} != {}", inflated.len(), block.size)));
	}
	match block.kind {
		BinaryKind::Literal => Ok(inflated),
		BinaryKind::Delta => apply_git_delta(base, &inflated),
	}
}

fn apply_git_delta(base: &[u8], delta: &[u8]) -> PResult<Vec<u8>> {
	let mut cur = 0;
	let (base_size, result_size) =
		(read_delta_varint(delta, &mut cur)?, read_delta_varint(delta, &mut cur)?);
	if base_size != base.len() {
		return Err(ctx("binary delta base size mismatch"));
	}
	let mut out = Vec::with_capacity(result_size);
	while cur < delta.len() {
		let cmd = delta[cur];
		cur += 1;
		if cmd & 0x80 != 0 {
			let mut read_le = |start: u32, count: u32, msg: &str| -> PResult<usize> {
				let mut v = 0_usize;
				for bit in 0..count {
					if cmd & (1 << (start + bit)) != 0 {
						v |= usize::from(*delta.get(cur).ok_or_else(|| inv(msg))?) << (8 * bit);
						cur += 1;
					}
				}
				Ok(v)
			};
			let offset = read_le(0, 4, "truncated delta copy offset")?;
			let mut size = read_le(4, 3, "truncated delta copy size")?;
			if size == 0 {
				size = 0x1_0000;
			}
			let end = offset
				.checked_add(size)
				.ok_or_else(|| inv("delta copy overflow"))?;
			out.extend_from_slice(
				base
					.get(offset..end)
					.ok_or_else(|| inv("delta copy exceeds base"))?,
			);
		} else if cmd != 0 {
			let end = cur
				.checked_add(usize::from(cmd))
				.ok_or_else(|| inv("delta insert overflow"))?;
			out.extend_from_slice(
				delta
					.get(cur..end)
					.ok_or_else(|| inv("truncated delta insert"))?,
			);
			cur = end;
		} else {
			return Err(inv("invalid zero delta opcode"));
		}
	}
	if out.len() != result_size {
		return Err(inv("delta result length mismatch"));
	}
	Ok(out)
}

fn read_delta_varint(data: &[u8], cur: &mut usize) -> PResult<usize> {
	let (mut val, mut shift) = (0_usize, 0);
	loop {
		let b = *data
			.get(*cur)
			.ok_or_else(|| inv("truncated delta header"))?;
		*cur += 1;
		val |= usize::from(b & 0x7f)
			.checked_shl(shift)
			.ok_or_else(|| inv("delta varint overflow"))?;
		if b & 0x80 == 0 {
			return Ok(val);
		}
		shift += 7;
		if shift >= usize::BITS {
			return Err(inv("delta varint overflow"));
		}
	}
}

fn merge_patch_bytes(
	repo: &gix::Repository,
	patch: &FilePatch,
	current: Option<&FileEntry>,
	reverse: bool,
) -> Result<Vec<u8>> {
	let old_oid = if reverse {
		patch.new_oid.as_deref()
	} else {
		patch.old_oid.as_deref()
	}
	.ok_or_else(|| err_patch("3-way patch lacks an index base object"))?;
	let base = blob_bytes(
		repo,
		repo
			.rev_parse_single(old_oid)
			.map_err(be("git apply resolve base"))?
			.detach(),
	)?;
	let theirs = apply_file_bytes(patch, &base, reverse).map_err(ApplyFailure::into_error)?;
	let ours = current.map_or_else(|| Ok(Vec::new()), |e| blob_bytes(repo, e.id))?;
	if ours == base {
		return Ok(theirs);
	}
	if theirs == base || ours == theirs {
		return Ok(ours);
	}
	let mode = current.map_or(Mode::FILE, |e| e.mode);
	let path = patch
		.new_path
		.as_deref()
		.or(patch.old_path.as_deref())
		.unwrap_or("file");
	let one = |bytes: &[u8], op| {
		write_tree_map(
			repo,
			&EntryMap::from([(path.to_owned(), FileEntry::new(write_blob(repo, bytes, op)?, mode))]),
		)
	};
	let (b_t, o_t, t_t) = (
		one(&base, "git apply 3-way base")?,
		one(&ours, "git apply 3-way ours")?,
		one(&theirs, "git apply 3-way theirs")?,
	);
	let merged = tree_map(
		repo,
		merge_trees(repo, b_t, o_t, t_t, ("base", "current", "stashed"), "git tree merge")?
			.ok_or_else(|| Error::Conflict { paths: vec![path.to_owned()] })?,
	)?;
	blob_bytes(
		repo,
		merged
			.get(path)
			.ok_or_else(|| Error::Conflict { paths: vec![path.to_owned()] })?
			.id,
	)
}

fn merge_trees(
	repo: &gix::Repository,
	base: Oid,
	ours: Oid,
	theirs: Oid,
	labels: (&str, &str, &str),
	op: &'static str,
) -> Result<Option<Oid>> {
	let opts = repo.tree_merge_options().map_err(be(op))?;
	let labels = Labels {
		ancestor: Some(labels.0.into()),
		current:  Some(labels.1.into()),
		other:    Some(labels.2.into()),
	};
	let mut outcome = repo
		.merge_trees(base, ours, theirs, labels, opts)
		.map_err(be(op))?;
	if outcome.has_unresolved_conflicts(TreatAsUnresolved::default()) {
		return Ok(None);
	}
	Ok(Some(outcome.tree.write().map_err(be(op))?.detach()))
}

fn head_commit_tree(repo: &gix::Repository, op: &'static str) -> Result<(Oid, Oid)> {
	let head = repo.head_commit().map_err(be(op))?;
	Ok((head.id().detach(), head.tree_id().map_err(be(op))?.detach()))
}
fn commit_tree_id(repo: &gix::Repository, id: Oid, op: &'static str) -> Result<Oid> {
	Ok(repo
		.find_commit(id)
		.map_err(be(op))?
		.tree_id()
		.map_err(be(op))?
		.detach())
}
fn write_blob(repo: &gix::Repository, bytes: &[u8], op: &'static str) -> Result<Oid> {
	Ok(repo.write_blob(bytes).map_err(be(op))?.detach())
}
fn blob_bytes(repo: &gix::Repository, id: Oid) -> Result<Vec<u8>> {
	repo
		.find_blob(id)
		.map(|b| b.data.clone())
		.map_err(be("git read blob"))
}
fn index_map(repo: &gix::Repository) -> Result<EntryMap> {
	Ok(index_state_map(&*load_index_or_head(repo, "git read index")?))
}
fn index_map_at(repo: &gix::Repository, index_path: Option<&Path>) -> Result<EntryMap> {
	Ok(load_index_at(repo, index_path)?.map_or_default(|i| index_state_map(&i)))
}
fn index_state_map(index: &gix::index::State) -> EntryMap {
	index
		.entries()
		.iter()
		.filter(|e| e.stage() == Stage::Unconflicted)
		.map(|e| {
			(e.path(index).to_str_lossy().into_owned(), FileEntry {
				id:            e.id,
				mode:          e.mode,
				intent_to_add: e.flags.contains(Flags::INTENT_TO_ADD),
			})
		})
		.collect()
}
fn tree_map(repo: &gix::Repository, tree: Oid) -> Result<EntryMap> {
	let idx = repo.index_from_tree(&tree).map_err(be("git read tree"))?;
	Ok(idx
		.entries()
		.iter()
		.map(|e| (e.path(&idx).to_str_lossy().into_owned(), FileEntry::new(e.id, e.mode)))
		.collect())
}

/// Read worktree files renormalized except CRLF preimages
/// (`CONV_EOL_KEEP_CRLF`).
fn apply_filter<'repo>(
	repo: &'repo gix::Repository,
	patches: &[FilePatch],
	reverse: bool,
) -> Result<WorktreeFilter<'repo>> {
	let (mut filter, removed) =
		(WorktreeFilter::renormalizing(repo, "git apply")?, if reverse { b'+' } else { b'-' });
	filter.keep_verbatim(
		patches
			.iter()
			.filter(|p| {
				p.hunks.iter().flat_map(|h| &h.lines).any(|l| {
					(l.kind == b' ' || l.kind == removed) && !l.no_newline && l.data.ends_with(b"\r")
				})
			})
			.filter_map(|p| patch_sides(p, reverse).0.map(str::to_owned))
			.collect(),
	);
	Ok(filter)
}

fn lock_index(repo: &gix::Repository, index_path: Option<&Path>) -> Result<gix::lock::File> {
	gix::lock::File::acquire_to_update_resource(
		index_path.map_or_else(|| repo.index_path(), Path::to_owned),
		gix::lock::acquire::Fail::AfterDurationWithBackoff(INDEX_LOCK_WAIT),
		None,
		0,
	)
	.map_err(be("git lock index"))
}

fn write_index_map_at(
	repo: &gix::Repository,
	map: &EntryMap,
	index_path: Option<&Path>,
	lock: gix::lock::File,
) -> Result<()> {
	let previous = load_index_at(repo, index_path)?;
	prepare_index_map(repo, map, index_path, previous.as_ref(), lock)?
		.commit()
		.map_err(|err| Error::backend("git write index", err.error))?;
	Ok(())
}

fn prepare_index_map(
	repo: &gix::Repository,
	map: &EntryMap,
	index_path: Option<&Path>,
	previous: Option<&gix::index::File>,
	lock: gix::lock::File,
) -> Result<gix::lock::File> {
	let mut state = gix::index::State::new(repo.object_hash());
	for (path, entry) in map {
		validate_repo_path(path).map_err(ApplyFailure::into_error)?;
		let rela = BStr::new(path.as_bytes());
		let unchanged = previous.and_then(|idx| {
			let old = idx
				.entry_by_path_and_stage(rela, Stage::Unconflicted)
				.filter(|o| {
					o.id == entry.id
						&& o.mode == entry.mode
						&& o.flags.contains(Flags::INTENT_TO_ADD) == entry.intent_to_add
				})?;
			// Drop racy stats so the newer index timestamp cannot mask a same-tick
			// edit.
			let stat = if old.stat.is_racy(idx.timestamp(), Default::default()) {
				Stat::default()
			} else {
				old.stat
			};
			Some((stat, old.flags))
		});
		let (stat, flags) = match unchanged {
			Some(kept) => kept,
			// INTENT_TO_ADD requires EXTENDED or it stages as an empty blob.
			None if entry.intent_to_add => (Stat::default(), Flags::EXTENDED | Flags::INTENT_TO_ADD),
			None => (Stat::default(), Flags::empty()),
		};
		state.dangerously_push_entry(stat, entry.id, flags, entry.mode, rela);
	}
	state.sort_entries();
	let mut index = gix::index::File::from_state(
		state,
		index_path.map_or_else(|| repo.index_path(), Path::to_owned),
	);
	index.remove_tree();
	let mut out = io::BufWriter::with_capacity(64 * 1024, lock);
	index
		.write_to(&mut out, IndexWriteOpts::default())
		.map_err(be("git write index"))?;
	out.into_inner()
		.map_err(|err| Error::backend("git write index", err.into_error()))
}

fn write_tree_map(repo: &gix::Repository, map: &EntryMap) -> Result<Oid> {
	let mut editor = repo.empty_tree().edit().map_err(be("git edit tree"))?;
	for (path, entry) in map {
		validate_repo_path(path).map_err(ApplyFailure::into_error)?;
		editor
			.upsert(path.as_str(), entry_kind(entry.mode), entry.id)
			.map_err(be("git edit tree"))?;
	}
	Ok(editor.write().map_err(be("git write tree"))?.detach())
}

const fn entry_kind(mode: Mode) -> EntryKind {
	match mode {
		Mode::FILE_EXECUTABLE => EntryKind::BlobExecutable,
		Mode::SYMLINK => EntryKind::Link,
		Mode::COMMIT => EntryKind::Commit,
		_ => EntryKind::Blob,
	}
}

fn overwrite_error(paths: &PathSet) -> Error {
	let list = paths
		.iter()
		.map(String::as_str)
		.collect::<Vec<_>>()
		.join("\n\t");
	Error::backend(
		"git cherry-pick",
		format!(
			"your local changes to the following files would be overwritten by the \
			 cherry-pick:\n\t{list}\nCommit or discard them, then retry."
		),
	)
}

/// Return picked (`changed`) paths carrying unstaged edits; refuse if any
/// picked path has staged edits, collides with an untracked file, or the index
/// is unmerged. Unrelated dirty paths are never inspected.
fn unstaged_changed_paths(
	repo: &gix::Repository,
	head: &EntryMap,
	changed: &PathSet,
) -> Result<PathSet> {
	let index = load_index_or_head(repo, "git cherry-pick index")?;
	if index
		.entries()
		.iter()
		.any(|e| e.stage() != Stage::Unconflicted)
	{
		return Err(Error::backend("git cherry-pick", "the index has unmerged entries"));
	}
	let staged = index_state_map(&index);
	let mut blocked: PathSet = changed
		.iter()
		.filter(|p| staged.get(*p) != head.get(*p))
		.cloned()
		.collect();
	let mut unstaged = PathSet::new();
	let patterns: Vec<gix::bstr::BString> = changed
		.iter()
		.filter(|p| !blocked.contains(*p))
		.map(|p| format!(":(literal){p}").into())
		.collect();
	if !patterns.is_empty() {
		let iter = status_with_index(repo, "git cherry-pick status", index)?
			.untracked_files(UntrackedFiles::Files)
			.into_iter(patterns)
			.map_err(be("git cherry-pick status"))?;
		for item in iter {
			let gix::status::Item::IndexWorktree(change) =
				item.map_err(be("git cherry-pick status"))?
			else {
				continue;
			};
			let (path, edited) = match change {
				WtItem::Modification { rela_path, status, .. } if !matches!(status, NeedsUpdate(_)) => {
					(rela_path, true)
				},
				WtItem::DirectoryContents { entry, .. } if entry.status == DirStatus::Untracked => {
					(entry.rela_path, false)
				},
				WtItem::Rewrite { dirwalk_entry, .. } => (dirwalk_entry.rela_path, false),
				_ => continue,
			};
			let path = path.to_str_lossy().into_owned();
			if changed.contains(&path) {
				if edited { &mut unstaged } else { &mut blocked }.insert(path);
			}
		}
	}
	if blocked.is_empty() {
		Ok(unstaged)
	} else {
		Err(overwrite_error(&blocked))
	}
}

/// Write `changed` paths to worktree and index, leaving all other entries and
/// stat caches intact. `unstaged` paths get zeroed stats so edits stay visible.
fn checkout_changed_paths(
	wt: &mut Worktree<'_>,
	merged: &EntryMap,
	worktree: &EntryMap,
	changed: &PathSet,
	unstaged: &PathSet,
) -> Result<()> {
	for path in changed {
		match worktree.get(path) {
			Some(e) if e.mode == Mode::COMMIT => {},
			Some(e) => wt.write_entry(path, e)?,
			None => remove_wt(wt.repo, path)?,
		}
	}
	let mut index = load_index_or_head(wt.gix, "git cherry-pick index")?;
	index.remove_entries(|_, path, _| changed.contains(path.to_str_lossy().as_ref()));
	for path in changed {
		let Some(entry) = merged.get(path) else {
			continue;
		};
		let stat = if entry.mode == Mode::COMMIT || unstaged.contains(path) {
			Stat::default()
		} else {
			let meta = gix::index::fs::Metadata::from_path_no_follow(&wt.repo.root().join(path))?;
			Stat::from_fs(&meta).map_err(be("git cherry-pick index"))?
		};
		index.dangerously_push_entry(
			stat,
			entry.id,
			Flags::empty(),
			entry.mode,
			BStr::new(path.as_bytes()),
		);
	}
	index.sort_entries();
	index.remove_tree();
	index
		.write(IndexWriteOpts::default())
		.map_err(be("git write index"))
}

/// Remove `path` and empty parent dirs; non-empty gitlink dirs stay intact.
fn remove_wt(repo: &GitRepo, path: &str) -> Result<()> {
	validate_repo_path(path).map_err(ApplyFailure::into_error)?;
	let abs = repo.root().join(path);
	if fs::symlink_metadata(&abs).is_ok_and(|m| m.is_dir()) {
		if fs::remove_dir(&abs).is_err() {
			return Ok(());
		}
	} else if let Err(err) = fs::remove_file(&abs) {
		if err.kind() == io::ErrorKind::NotFound {
			return Ok(());
		}
		return Err(err.into());
	}
	let mut dir = abs.parent();
	while let Some(current) = dir {
		if current == repo.root() {
			break;
		}
		match fs::remove_dir(current) {
			Ok(()) => dir = current.parent(),
			Err(_) => break,
		}
	}
	Ok(())
}

fn validate_repo_path(path: &str) -> PResult<()> {
	let candidate = Path::new(path);
	if path.is_empty()
		|| candidate.is_absolute()
		|| candidate
			.components()
			.any(|c| matches!(c, Component::ParentDir | Component::RootDir | Component::Prefix(_)))
	{
		return Err(inv(format!("unsafe patch path: {path}")));
	}
	Ok(())
}
#[cfg(test)]
mod tests {
	use std::process::Command;

	use tempfile::TempDir;

	use super::*;

	// Diff oracles pass `--no-ext-diff`: a developer's `diff.external` (e.g.
	// difftastic) would otherwise replace git's patch with its own output.
	fn git(cwd: &Path, args: &[&str]) -> String {
		let output = Command::new("git")
			.current_dir(cwd)
			.args(args)
			.output()
			.expect("run git");
		assert!(
			output.status.success(),
			"git {} failed: {}",
			args.join(" "),
			String::from_utf8_lossy(&output.stderr)
		);
		String::from_utf8(output.stdout).expect("git output is UTF-8")
	}
	fn git_with_index(cwd: &Path, index: &Path, args: &[&str]) -> String {
		let output = Command::new("git")
			.current_dir(cwd)
			.env("GIT_INDEX_FILE", index)
			.args(args)
			.output()
			.expect("run git with alternate index");
		assert!(
			output.status.success(),
			"git {} failed: {}",
			args.join(" "),
			String::from_utf8_lossy(&output.stderr)
		);
		String::from_utf8(output.stdout).expect("git output is UTF-8")
	}

	fn init(files: &[(&str, &[u8])]) -> TempDir {
		let temp = tempfile::tempdir().expect("tempdir");
		git(temp.path(), &["init", "-q"]);
		git(temp.path(), &["config", "user.name", "Patch Test"]);
		git(temp.path(), &["config", "user.email", "patch@example.com"]);
		// Assertions compare exact worktree bytes and stat-sensitive status;
		// Git for Windows' system `core.autocrlf=true` would rewrite them as
		// CRLF. `patch_apply_under_autocrlf_matches_git` covers conversion.
		git(temp.path(), &["config", "core.autocrlf", "false"]);
		for (path, bytes) in files {
			let absolute = temp.path().join(path);
			if let Some(parent) = absolute.parent() {
				fs::create_dir_all(parent).expect("create parent");
			}
			fs::write(absolute, bytes).expect("write fixture");
		}
		git(temp.path(), &["add", "-A"]);
		git(temp.path(), &["commit", "-qm", "base"]);
		temp
	}

	fn repo(path: &Path) -> GitRepo {
		GitRepo::require(path).expect("discover repo")
	}

	fn reset(path: &Path) {
		git(path, &["reset", "--hard", "-q", "HEAD"]);
		git(path, &["clean", "-fdq"]);
	}

	#[test]
	fn selective_commit_only_adopts_an_unambiguous_staged_rename() {
		let add = "diff --git a/new.txt b/new.txt\nnew file mode 100644\n--- /dev/null\n+++ \
		           b/new.txt\n@@ -0,0 +1 @@\n+committed\n";
		let delete_old = "diff --git a/old.txt b/old.txt\ndeleted file mode 100644\n--- \
		                  a/old.txt\n+++ /dev/null\n@@ -1 +0,0 @@\n-original\n";
		let delete_other = "diff --git a/other.txt b/other.txt\ndeleted file mode 100644\n--- \
		                    a/other.txt\n+++ /dev/null\n@@ -1 +0,0 @@\n-original\n";
		let rename = "diff --git a/old.txt b/moved.txt\nsimilarity index 100%\nrename from \
		              old.txt\nrename to moved.txt\n";
		for (label, source_patch, second_source, second_destination) in [
			("unique move", delete_old.to_owned(), false, false),
			("rename elsewhere", rename.to_owned(), false, false),
			("two sources", format!("{delete_old}{delete_other}"), true, false),
			("two destinations", delete_old.to_owned(), false, true),
		] {
			let mut files = vec![("old.txt", b"original\n".as_slice())];
			if second_source {
				files.push(("other.txt", b"original\n"));
			}
			let temp = init(&files);
			let root = temp.path();
			git(root, &["mv", "old.txt", "new.txt"]);
			if second_source {
				git(root, &["rm", "other.txt"]);
			}
			if second_destination {
				fs::write(root.join("moved.txt"), b"original\n").expect("write second destination");
				git(root, &["add", "moved.txt"]);
			}
			let repository = repo(root);
			let index = root.join(".git").join("selection.index");
			let selection = format!("{source_patch}{add}");
			let expected_head = git(root, &["rev-parse", "HEAD"]).trim().to_owned();
			repository
				.read_tree("HEAD", Some(&index))
				.expect("seed private index");
			repository
				.apply_patch(&selection, &ApplyOptions {
					cached: true,
					index_path: Some(index.clone()),
					..Default::default()
				})
				.expect("apply selection");
			let (_, notes) = repository
				.commit_reconciled(
					"selective commit",
					&crate::CommitOptions {
						index_path: Some(index),
						expected_head: Some(expected_head),
						no_verify: true,
						..Default::default()
					},
					&selection,
				)
				.unwrap_or_else(|error| panic!("{label}: {error}"));
			assert_eq!(git(root, &["show", "HEAD:new.txt"]), "committed\n", "{label}");
			if label == "unique move" {
				assert!(notes.is_empty(), "{label}: {notes:?}");
				assert_eq!(git(root, &["show", ":new.txt"]), "committed\n", "{label}");
			} else {
				assert!(notes.iter().any(|note| note.starts_with("new.txt:")), "{label}: {notes:?}");
				assert_eq!(git(root, &["show", ":new.txt"]), "original\n", "{label}");
			}
		}
	}

	#[test]
	fn patch_stage_hunks_stages_intent_to_add_and_preserves_unrelated_promise() {
		let temp = init(&[("base.txt", b"one\ntwo\n")]);
		fs::write(temp.path().join("picked.txt"), b"picked\n").expect("write picked");
		fs::write(temp.path().join("promised.txt"), b"promised\n").expect("write promised");
		git(temp.path(), &["add", "-N", "picked.txt", "promised.txt"]);
		fs::write(temp.path().join("base.txt"), b"one changed\ntwo\n").expect("edit base");
		let repo = repo(temp.path());
		let raw = repo.diff_text(&DiffOptions::default()).expect("diff");
		repo
			.stage_hunks(
				&[
					HunkSelection { path: "picked.txt".into(), hunks: HunkSpec::Indices(vec![1]) },
					HunkSelection { path: "base.txt".into(), hunks: HunkSpec::All },
				],
				Some(&raw),
			)
			.expect("stage hunks over intent-to-add");
		// git is the oracle: the create patch lands on the promised entry and
		// the unrelated intent-to-add flag survives the index rewrite.
		let status = git(temp.path(), &["status", "--porcelain"]);
		assert!(status.contains("A  picked.txt"), "picked.txt staged: {status}");
		assert!(status.contains("M  base.txt"), "base.txt staged: {status}");
		assert!(status.contains(" A promised.txt"), "promised.txt keeps intent-to-add: {status}");
	}

	/// The index stat entry for `path`, as git last recorded it.
	fn index_stat(path: &Path, rela: &str) -> gix::index::entry::Stat {
		let index = gix::open(path).expect("open").open_index().expect("index");
		index
			.entry_by_path(rela.into())
			.unwrap_or_else(|| panic!("{rela} is in the index"))
			.stat
	}

	/// Back-date `path`'s modification time to `when`.
	fn set_mtime(path: &Path, when: std::time::SystemTime) {
		fs::OpenOptions::new()
			.write(true)
			.open(path)
			.and_then(|file| file.set_modified(when))
			.expect("set mtime");
	}

	/// Staging hunks rewrites the index; entries the patch does not touch must
	/// keep their stat cache, or every later `git status` re-hashes them, and
	/// their flags, or a sparse checkout's skipped files read as deleted.
	#[test]
	fn stage_hunks_keeps_stat_cache_and_flags_of_untouched_entries() {
		let temp = init(&[
			("edited.txt", b"one\n"),
			("untouched.txt", b"same\n"),
			("sparse.txt", b"elsewhere\n"),
		]);
		// A stat from the second the index was written is racy and is not
		// kept; give `untouched.txt` an older one, as settled files have.
		let then = std::time::SystemTime::now() - std::time::Duration::from_secs(30);
		set_mtime(&temp.path().join("untouched.txt"), then);
		git(temp.path(), &["update-index", "--refresh"]);
		git(temp.path(), &["update-index", "--skip-worktree", "sparse.txt"]);
		fs::remove_file(temp.path().join("sparse.txt")).expect("drop skipped file");
		let before = index_stat(temp.path(), "untouched.txt");
		assert_ne!(before, Stat::default(), "git records a stat cache");
		fs::write(temp.path().join("edited.txt"), b"two\n").expect("edit");
		let repo = repo(temp.path());
		repo
			.stage_hunks(&[HunkSelection { path: "edited.txt".into(), hunks: HunkSpec::All }], None)
			.expect("stage hunks");
		assert_eq!(index_stat(temp.path(), "untouched.txt"), before);
		assert_eq!(git(temp.path(), &["ls-files", "-v", "sparse.txt"]), "S sparse.txt\n");
		assert_eq!(git(temp.path(), &["status", "--porcelain"]), "M  edited.txt\n");
	}

	/// An entry whose stat is as new as the index is racy: git compares its
	/// content, because a same-second, same-size edit leaves the stat alone.
	/// A newer index written later must keep that check, or the edit vanishes
	/// from `git status`.
	#[test]
	fn stage_hunks_keeps_racy_entries_checked_by_content() {
		let temp = init(&[("edited.txt", b"one\n"), ("racy.txt", b"base\n")]);
		git(temp.path(), &["config", "core.trustctime", "false"]);
		let then = std::time::SystemTime::now() - std::time::Duration::from_secs(30);
		// Stage a change, then change the file again within what the index
		// sees as the second it was written, keeping the size.
		fs::write(temp.path().join("racy.txt"), b"one!\n").expect("write");
		set_mtime(&temp.path().join("racy.txt"), then);
		git(temp.path(), &["add", "racy.txt"]);
		fs::write(temp.path().join("racy.txt"), b"two!\n").expect("rewrite");
		set_mtime(&temp.path().join("racy.txt"), then);
		set_mtime(&temp.path().join(".git/index"), then);
		let status = || git(temp.path(), &["--no-optional-locks", "status", "--porcelain"]);
		assert_eq!(status(), "MM racy.txt\n", "git sees the racy edit");

		fs::write(temp.path().join("edited.txt"), b"two\n").expect("edit");
		repo(temp.path())
			.stage_hunks(&[HunkSelection { path: "edited.txt".into(), hunks: HunkSpec::All }], None)
			.expect("stage hunks");
		assert_eq!(status(), "M  edited.txt\nMM racy.txt\n");
	}

	/// Applying to the worktree reads only the files the patch touches: an
	/// unreadable unrelated file must not fail it.
	#[cfg(unix)]
	#[test]
	fn worktree_apply_reads_only_patched_paths() {
		use std::os::unix::fs::PermissionsExt;

		let temp = init(&[("edited.txt", b"one\n"), ("locked.txt", b"secret\n")]);
		fs::write(temp.path().join("edited.txt"), b"two\n").expect("edit");
		let patch = git(temp.path(), &["diff", "--no-ext-diff", "--full-index"]);
		reset(temp.path());
		let locked = temp.path().join("locked.txt");
		fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).expect("lock");
		let repo = repo(temp.path());
		let applied = repo.apply_patch(&patch, &ApplyOptions::default());
		fs::set_permissions(&locked, fs::Permissions::from_mode(0o644)).expect("unlock");
		applied.expect("apply ignores unrelated files");
		assert_eq!(fs::read(temp.path().join("edited.txt")).expect("read"), b"two\n");
	}

	#[test]
	fn stage_hunks_commit_split_survives_unadvanced_index_mtime() {
		// Regression for #10130 (the issue-966 split-commit repro): two
		// back-to-back stage_hunks -> commit_create pairs on one reused handle
		// read a stale in-memory index snapshot when every mutation landed in a
		// single mtime tick, so the first commit errored "nothing to commit".
		let temp = init(&[("tracked.txt", b"original\n")]);
		fs::write(temp.path().join("tracked.txt"), b"updated\n").expect("edit tracked");
		fs::write(temp.path().join("new-file.txt"), b"new\n").expect("write new");
		git(temp.path(), &["add", "-N", "new-file.txt"]);
		let repo = repo(temp.path());
		let raw = repo.diff_text(&DiffOptions::default()).expect("diff");

		// Freeze the index mtime so every read collides with the preceding write
		// on the same tick — the exact race the fix removes.
		crate::git::pin_index_mtime(&repo);

		repo
			.stage_hunks(
				&[HunkSelection { path: "new-file.txt".into(), hunks: HunkSpec::All }],
				Some(&raw),
			)
			.expect("stage new file");
		crate::git::pin_index_mtime(&repo);
		repo
			.commit_create("feat: add new file", &crate::types::CommitOptions::default())
			.expect("commit new file");
		crate::git::pin_index_mtime(&repo);
		repo
			.stage_hunks(
				&[HunkSelection { path: "tracked.txt".into(), hunks: HunkSpec::All }],
				Some(&raw),
			)
			.expect("stage tracked file");
		crate::git::pin_index_mtime(&repo);
		repo
			.commit_create("fix: update tracked file", &crate::types::CommitOptions::default())
			.expect("commit tracked file");

		assert_eq!(
			git(temp.path(), &["log", "--format=%s", "-2"]).trim(),
			"fix: update tracked file\nfeat: add new file"
		);
		assert_eq!(git(temp.path(), &["show", "HEAD:tracked.txt"]), "updated\n");
		assert_eq!(git(temp.path(), &["show", "HEAD~1:new-file.txt"]), "new\n");
	}

	#[test]
	fn patch_lines_keep_crlf_and_unterminated_hunk_data() {
		let raw = "diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -1 +1 @@\n-old\r\n+new\r\n\\ No newline \
		           at end of file";
		let file = parse_file_patch(raw).expect("parse patch");
		assert_eq!(file.raw, raw);
		assert_eq!(file.hunks.len(), 1);
		assert_eq!(file.hunks[0].lines[0].data, b"old\r");
		assert_eq!(file.hunks[0].lines[1].data, b"new\r");
		assert!(file.hunks[0].lines[1].no_newline);
	}

	#[test]
	fn patch_join_and_validation_preserve_binary_terminators() {
		assert_eq!(join_patches(&["one\n\n".into(), "two".into(), String::new()]), "one\n\ntwo\n\n");
		let binary = "diff --git a/a.bin b/a.bin\nindex 1111111..2222222 100644\nGIT binary \
		              patch\nliteral 1\nIc${O300000\n\n";
		let errors = validate_hunk_selections(binary, &[
			HunkSelection { path: "missing".into(), hunks: HunkSpec::Indices(vec![1]) },
			HunkSelection { path: "a.bin".into(), hunks: HunkSpec::Indices(vec![1]) },
		]);
		assert_eq!(errors.len(), 1);
		assert_eq!(errors[0].path, "a.bin");
	}

	#[test]
	fn patch_apply_second_hunk_rewrites_lines_of_the_first() {
		// The second hunk targets `ONE`, a line only the first hunk produced, so
		// it lands behind the forward cursor and takes the materialize-and-splice
		// path instead of the ascending copy-forward one.
		let temp = init(&[("a.txt", b"one\ntwo\nthree\nfour\n")]);
		let patch = "diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n@@ -1,2 +1,2 \
		             @@\n-one\n+ONE\n two\n@@ -1 +1 @@\n-ONE\n+uno\n";
		let options =
			ApplyOptions { cached: false, index_path: None, reverse: false, three_way: false };
		let repository = repo(temp.path());
		assert!(
			repository
				.can_apply_patch(patch, &options)
				.expect("check overlapping patch")
		);
		repository
			.apply_patch(patch, &options)
			.expect("apply overlapping patch");
		assert_eq!(
			fs::read(temp.path().join("a.txt")).expect("read patched"),
			b"uno\ntwo\nthree\nfour\n"
		);
	}

	#[test]
	fn patch_apply_matches_git_for_text_binary_mode_rename_and_no_eof() {
		let binary: Vec<u8> = (0_u8..=255).cycle().take(4096).collect();
		let files: Vec<(&str, &[u8])> = vec![
			("text.txt", b"alpha\nbeta\ngamma\n"),
			("old.txt", b"rename body\nsecond\n"),
			("noeof.txt", b"before"),
			("script.sh", b"#!/bin/sh\necho hi\n"),
			("data.bin", &binary),
			("deleted.txt", b"delete this unique file\n"),
		];
		let ours = init(&files);
		let oracle = init(&files);
		fs::write(ours.path().join("text.txt"), b"alpha\nBETA\ngamma\n").expect("edit text");
		fs::rename(ours.path().join("old.txt"), ours.path().join("new.txt")).expect("rename");
		fs::write(ours.path().join("new.txt"), b"rename body\nchanged\n").expect("edit rename");
		git(ours.path(), &["add", "-N", "new.txt"]);
		fs::remove_file(ours.path().join("deleted.txt")).expect("delete file");
		fs::write(ours.path().join("created.txt"), b"new unique file\n").expect("create file");
		git(ours.path(), &["add", "-N", "created.txt"]);
		fs::write(ours.path().join("noeof.txt"), b"after").expect("edit no-eof");
		let mut changed_binary = binary;
		changed_binary[7] ^= 0xff;
		changed_binary.extend_from_slice(b"\0tail");
		fs::write(ours.path().join("data.bin"), &changed_binary).expect("edit binary");
		#[cfg(unix)]
		{
			use std::os::unix::fs::PermissionsExt;
			fs::set_permissions(ours.path().join("script.sh"), fs::Permissions::from_mode(0o755))
				.expect("chmod");
		}
		let patch = git(ours.path(), &["diff", "--no-ext-diff", "--binary", "--find-renames"]);
		reset(ours.path());
		assert!(
			repo(ours.path())
				.can_apply_patch(&patch, &ApplyOptions::default())
				.expect("check patch")
		);
		repo(ours.path())
			.apply_patch(&patch, &ApplyOptions::default())
			.expect("apply worktree");
		let patch_file = oracle.path().join("change.patch");
		fs::write(&patch_file, &patch).expect("write patch");
		git(oracle.path(), &["apply", "--binary", "change.patch"]);
		fs::remove_file(patch_file).expect("remove patch");
		assert_eq!(
			git(ours.path(), &["status", "--porcelain"]),
			git(oracle.path(), &["status", "--porcelain"])
		);
		for path in ["text.txt", "new.txt", "noeof.txt", "script.sh", "data.bin", "created.txt"] {
			assert_eq!(
				fs::read(ours.path().join(path))
					.unwrap_or_else(|err| panic!("read ours {path}: {err}")),
				fs::read(oracle.path().join(path)).expect("read oracle"),
				"{path}"
			);
		}
		assert!(!ours.path().join("deleted.txt").exists());
		assert!(!oracle.path().join("deleted.txt").exists());
		repo(ours.path())
			.apply_patch(&patch, &ApplyOptions {
				cached:     false,
				index_path: None,
				reverse:    true,
				three_way:  false,
			})
			.expect("reverse worktree patch");
		let patch_file = oracle.path().join("change.patch");
		fs::write(&patch_file, &patch).expect("write reverse patch");
		git(oracle.path(), &["apply", "--reverse", "--binary", "change.patch"]);
		fs::remove_file(patch_file).expect("remove reverse patch");
		assert_eq!(
			git(ours.path(), &["status", "--porcelain"]),
			git(oracle.path(), &["status", "--porcelain"])
		);

		reset(ours.path());
		reset(oracle.path());
		repo(ours.path())
			.apply_patch(&patch, &ApplyOptions {
				cached:     true,
				index_path: None,
				reverse:    false,
				three_way:  false,
			})
			.expect("apply cached");
		let patch_file = oracle.path().join("change.patch");
		fs::write(&patch_file, &patch).expect("write patch");
		git(oracle.path(), &["apply", "--cached", "--binary", "change.patch"]);
		fs::remove_file(patch_file).expect("remove patch");
		assert_eq!(git(ours.path(), &["write-tree"]), git(oracle.path(), &["write-tree"]));
		assert_eq!(
			git(ours.path(), &["status", "--porcelain"]),
			git(oracle.path(), &["status", "--porcelain"])
		);
	}

	/// Repo whose blobs are committed verbatim, then checked out again under
	/// `core.autocrlf=true` so LF blobs land as CRLF worktree files.
	fn init_autocrlf(files: &[(&str, &[u8])]) -> TempDir {
		let temp = tempfile::tempdir().expect("tempdir");
		git(temp.path(), &["init", "-q"]);
		git(temp.path(), &["config", "user.name", "Patch Test"]);
		git(temp.path(), &["config", "user.email", "patch@example.com"]);
		git(temp.path(), &["config", "core.autocrlf", "false"]);
		for (path, bytes) in files {
			fs::write(temp.path().join(path), bytes).expect("write fixture");
		}
		git(temp.path(), &["add", "-A"]);
		git(temp.path(), &["commit", "-qm", "base"]);
		git(temp.path(), &["config", "core.autocrlf", "true"]);
		for (path, _) in files {
			fs::remove_file(temp.path().join(path)).expect("remove fixture");
		}
		git(temp.path(), &["checkout", "--", "."]);
		temp
	}

	#[test]
	fn patch_apply_under_autocrlf_matches_git() {
		// Regression: worktree files were patched as raw bytes, so an LF patch
		// never matched a CRLF checkout under `core.autocrlf=true` (the Git for
		// Windows default) and clean CRLF files read as stashable edits.
		// `crlf.txt` keeps CRLF in its blob, so its patch carries CRLF context
		// that git matches against the unconverted file.
		let files: Vec<(&str, &[u8])> =
			vec![("text.txt", b"alpha\nbeta\ngamma\n"), ("crlf.txt", b"one\r\ntwo\r\n")];
		let ours = init_autocrlf(&files);
		let oracle = init_autocrlf(&files);
		assert_eq!(
			fs::read(ours.path().join("text.txt")).expect("read checkout"),
			b"alpha\r\nbeta\r\ngamma\r\n"
		);
		assert!(
			!repo(ours.path())
				.stash_push(None)
				.expect("stash clean checkout")
		);

		fs::write(ours.path().join("text.txt"), b"alpha\r\nBETA\r\ngamma\r\n").expect("edit text");
		fs::write(ours.path().join("crlf.txt"), b"one\r\nTWO\r\n").expect("edit crlf");
		let patch = git(ours.path(), &["diff", "--no-ext-diff"]);
		assert!(patch.contains("+BETA\n"), "{patch}");
		assert!(patch.contains("+TWO\r\n"), "{patch}");
		reset(ours.path());

		for reverse in [false, true] {
			let options = ApplyOptions { reverse, ..ApplyOptions::default() };
			assert!(
				repo(ours.path())
					.can_apply_patch(&patch, &options)
					.expect("check patch"),
				"reverse={reverse}"
			);
			repo(ours.path())
				.apply_patch(&patch, &options)
				.expect("apply worktree");
			let patch_file = oracle.path().join("change.patch");
			fs::write(&patch_file, &patch).expect("write patch");
			let args: &[&str] = if reverse {
				&["apply", "--reverse", "change.patch"]
			} else {
				&["apply", "change.patch"]
			};
			git(oracle.path(), args);
			fs::remove_file(patch_file).expect("remove patch");
			for (path, _) in &files {
				assert_eq!(
					fs::read(ours.path().join(path)).expect("read ours"),
					fs::read(oracle.path().join(path)).expect("read oracle"),
					"{path} reverse={reverse}"
				);
			}
			assert_eq!(
				git(ours.path(), &["status", "--porcelain"]),
				git(oracle.path(), &["status", "--porcelain"])
			);
		}
	}

	#[test]
	fn patch_stage_hunks_selects_indices_and_lines() {
		let original = (1..=20).fold(String::new(), |mut out, line| {
			use std::fmt::Write as _;
			let _ = writeln!(out, "line {line}");
			out
		});
		let temp = init(&[("file.txt", original.as_bytes())]);
		let changed = original
			.replace("line 2\n", "LINE TWO\n")
			.replace("line 18\n", "LINE EIGHTEEN\n");
		fs::write(temp.path().join("file.txt"), changed).expect("edit");
		let diff = git(temp.path(), &["diff", "--no-ext-diff", "--unified=1"]);
		let repository = repo(temp.path());
		repository
			.stage_hunks(
				&[HunkSelection { path: "file.txt".into(), hunks: HunkSpec::Indices(vec![1]) }],
				Some(&diff),
			)
			.expect("stage first hunk");
		let staged = git(temp.path(), &["show", ":file.txt"]);
		assert!(staged.contains("LINE TWO"));
		assert!(staged.contains("line 18"));
		assert!(!staged.contains("LINE EIGHTEEN"));
	}
	#[test]
	fn patch_cached_mixed_creation_uses_dev_null_with_alternate_index() {
		let temp = init(&[("tracked.txt", b"base\n")]);
		fs::create_dir_all(temp.path().join("src")).expect("create src");
		fs::write(temp.path().join("src/new.py"), b"WIP header\nunchanged\n")
			.expect("write WIP file");
		let repository = repo(temp.path());
		let created = repository
			.diff_no_index(Path::new("/dev/null"), Path::new("src/new.py"), true)
			.expect("creation patch");
		assert!(created.contains("--- /dev/null"));

		git(temp.path(), &["add", "src/new.py"]);
		fs::write(temp.path().join("tracked.txt"), b"changed\n").expect("edit tracked");
		fs::write(temp.path().join("src/new.py"), b"WIP header\nagent-edit\n")
			.expect("edit WIP file");
		let modified = repository
			.diff_text(&DiffOptions { binary: true, ..DiffOptions::default() })
			.expect("mixed tracked patch");
		assert!(modified.contains("--- a/src/new.py"));

		let ours_index = temp.path().join("ours-mixed.index");
		let oracle_index = temp.path().join("oracle-mixed.index");
		repository
			.read_tree("HEAD", Some(&ours_index))
			.expect("seed ours index");
		git_with_index(temp.path(), &oracle_index, &["read-tree", "HEAD"]);
		let options = ApplyOptions {
			cached:     true,
			index_path: Some(ours_index.clone()),
			reverse:    false,
			three_way:  false,
		};
		repository
			.apply_patch(&created, &options)
			.expect("apply creation patch");
		repository
			.apply_patch(&modified, &options)
			.expect("apply following modification patch");

		let creation_file = temp.path().join("creation.patch");
		let modified_file = temp.path().join("modified.patch");
		fs::write(&creation_file, &created).expect("write creation patch");
		fs::write(&modified_file, &modified).expect("write modified patch");
		git_with_index(temp.path(), &oracle_index, &[
			"apply",
			"--cached",
			"--binary",
			"creation.patch",
		]);
		git_with_index(temp.path(), &oracle_index, &[
			"apply",
			"--cached",
			"--binary",
			"modified.patch",
		]);
		let ours_tree = repository
			.write_tree(Some(&ours_index))
			.expect("write ours mixed tree");
		let oracle_tree = git_with_index(temp.path(), &oracle_index, &["write-tree"]);
		assert_eq!(ours_tree, oracle_tree.trim());
	}

	#[test]
	fn patch_cached_alternate_index_matches_git_and_preserves_real_index() {
		let temp = init(&[("file.txt", b"base\n")]);
		fs::write(temp.path().join("file.txt"), b"patched\n").expect("edit");
		let patch = git(temp.path(), &["diff", "--no-ext-diff", "--full-index"]);
		reset(temp.path());
		let repository = repo(temp.path());
		let ours_index = temp.path().join("ours.index");
		let oracle_index = temp.path().join("oracle.index");
		repository
			.read_tree("HEAD", Some(&ours_index))
			.expect("seed ours index");
		git_with_index(temp.path(), &oracle_index, &["read-tree", "HEAD"]);
		let real_index_before = fs::read(temp.path().join(".git/index")).expect("real index");
		let options = ApplyOptions {
			cached:     true,
			index_path: Some(ours_index.clone()),
			reverse:    false,
			three_way:  false,
		};
		let ours_before_check = fs::read(&ours_index).expect("ours index before check");
		assert!(
			repository
				.can_apply_patch(&patch, &options)
				.expect("alternate index check")
		);
		assert_eq!(fs::read(&ours_index).expect("ours index after check"), ours_before_check);
		repository
			.apply_patch(&patch, &options)
			.expect("apply alternate index");
		let patch_file = temp.path().join("alternate.patch");
		fs::write(&patch_file, &patch).expect("write patch");
		git_with_index(temp.path(), &oracle_index, &[
			"apply",
			"--cached",
			"--binary",
			"alternate.patch",
		]);
		fs::remove_file(patch_file).expect("remove patch");
		let ours_tree = repository
			.write_tree(Some(&ours_index))
			.expect("write ours tree");
		let oracle_tree = git_with_index(temp.path(), &oracle_index, &["write-tree"]);
		assert_eq!(ours_tree, oracle_tree.trim());
		assert_eq!(
			fs::read(temp.path().join(".git/index")).expect("real index after"),
			real_index_before
		);
	}

	#[test]
	fn patch_three_way_check_merges_drift_and_rejects_conflict() {
		// Drift and patch stay one unchanged line apart: like `git merge-file`,
		// gix conflicts on adjacent edits.
		let temp = init(&[("file.txt", b"one\ntwo\nthree\nfour\nfive\n")]);
		fs::write(temp.path().join("file.txt"), b"one\ntwo\nthree\nFOUR\nfive\n")
			.expect("patch edit");
		let patch = git(temp.path(), &["diff", "--no-ext-diff", "--full-index"]);
		reset(temp.path());
		fs::write(temp.path().join("file.txt"), b"ONE\ntwo\nthree\nfour\nfive\n").expect("drift");
		let repository = repo(temp.path());
		assert!(
			!repository
				.can_apply_patch(&patch, &ApplyOptions::default())
				.expect("direct check")
		);
		let three_way =
			ApplyOptions { cached: false, index_path: None, reverse: false, three_way: true };
		assert!(
			repository
				.can_apply_patch(&patch, &three_way)
				.expect("three-way check")
		);
		repository
			.apply_patch(&patch, &three_way)
			.expect("three-way apply");
		assert_eq!(
			fs::read(temp.path().join("file.txt")).expect("merged file"),
			b"ONE\ntwo\nthree\nFOUR\nfive\n"
		);

		reset(temp.path());
		fs::write(temp.path().join("file.txt"), b"one\ntwo\nthree\nOTHER\nfive\n").expect("conflict");
		assert!(
			!repository
				.can_apply_patch(&patch, &three_way)
				.expect("conflict check")
		);
	}

	#[test]
	fn patch_cherry_pick_and_stash_are_fail_clean() {
		let temp = init(&[("file.txt", b"base\n"), (".gitignore", b"ignored.txt\n")]);
		let base_branch = git(temp.path(), &["branch", "--show-current"])
			.trim()
			.to_owned();
		let base_sha = git(temp.path(), &["rev-parse", "HEAD"]).trim().to_owned();
		git(temp.path(), &["checkout", "-qb", "topic"]);
		fs::write(temp.path().join("file.txt"), b"base\ntopic\n").expect("topic edit");
		git(temp.path(), &["commit", "-qam", "topic change"]);
		let topic = git(temp.path(), &["rev-parse", "HEAD"]).trim().to_owned();
		fs::write(temp.path().join("remaining.txt"), b"remaining\n").expect("remaining edit");
		git(temp.path(), &["add", "remaining.txt"]);
		git(temp.path(), &["commit", "-qm", "remaining change"]);
		let topic_tip = git(temp.path(), &["rev-parse", "HEAD"]).trim().to_owned();
		git(temp.path(), &["checkout", "-q", &base_branch]);
		let repository = repo(temp.path());
		repository.cherry_pick(&topic).expect("clean cherry-pick");
		assert_eq!(fs::read(temp.path().join("file.txt")).expect("read"), b"base\ntopic\n");
		assert!(matches!(repository.cherry_pick(&topic), Err(Error::EmptyCherryPick { .. })));
		for commit in repository
			.rev_list_range(&base_sha, &topic_tip)
			.expect("topic range")
		{
			match repository.cherry_pick(&commit) {
				Ok(()) | Err(Error::EmptyCherryPick { .. }) => {},
				Err(error) => panic!("range cherry-pick failed: {error}"),
			}
		}
		assert_eq!(
			fs::read(temp.path().join("remaining.txt")).expect("remaining landed"),
			b"remaining\n"
		);
		let conflict = init(&[("file.txt", b"base\n")]);
		let conflict_base = git(conflict.path(), &["branch", "--show-current"])
			.trim()
			.to_owned();
		git(conflict.path(), &["checkout", "-qb", "other"]);
		fs::write(conflict.path().join("file.txt"), b"other\n").expect("other edit");
		git(conflict.path(), &["commit", "-qam", "other"]);
		let other = git(conflict.path(), &["rev-parse", "HEAD"])
			.trim()
			.to_owned();
		git(conflict.path(), &["checkout", "-q", &conflict_base]);
		fs::write(conflict.path().join("file.txt"), b"current\n").expect("current edit");
		git(conflict.path(), &["commit", "-qam", "current"]);
		let before_head = git(conflict.path(), &["rev-parse", "HEAD"]);
		let before_index = fs::read(conflict.path().join(".git/index")).expect("conflict index");
		assert!(matches!(repo(conflict.path()).cherry_pick(&other), Err(Error::Conflict { .. })));
		assert_eq!(git(conflict.path(), &["rev-parse", "HEAD"]), before_head);
		assert_eq!(
			fs::read(conflict.path().join(".git/index")).expect("conflict index after"),
			before_index
		);
		assert_eq!(fs::read(conflict.path().join("file.txt")).expect("conflict file"), b"current\n");

		fs::write(temp.path().join("file.txt"), b"base\ntopic\nstaged\n").expect("staged edit");
		git(temp.path(), &["add", "file.txt"]);
		fs::write(temp.path().join("file.txt"), b"base\ntopic\nstaged\nworktree\n")
			.expect("worktree edit");
		fs::write(temp.path().join("untracked.txt"), b"untracked\n").expect("untracked");
		fs::write(temp.path().join("ignored.txt"), b"ignored\n").expect("ignored");
		assert!(
			repository
				.stash_push(Some("roundtrip"))
				.expect("stash push")
		);
		assert!(!temp.path().join("untracked.txt").exists());
		assert!(temp.path().join("ignored.txt").exists());
		assert!(repository.stash_try_pop(true).expect("stash pop"));
		assert_eq!(
			fs::read(temp.path().join("file.txt")).expect("restored"),
			b"base\ntopic\nstaged\nworktree\n"
		);
		assert_eq!(
			fs::read(temp.path().join("untracked.txt")).expect("restored untracked"),
			b"untracked\n"
		);
		assert_eq!(fs::read(temp.path().join("ignored.txt")).expect("ignored remains"), b"ignored\n");

		reset(temp.path());
		fs::write(temp.path().join("file.txt"), b"stashed\n").expect("stash conflict edit");
		assert!(repository.stash_push(None).expect("stash conflict"));
		fs::write(temp.path().join("file.txt"), b"current\n").expect("current conflict edit");
		let before_file = fs::read(temp.path().join("file.txt")).expect("before file");
		let before_index = fs::read(temp.path().join(".git/index")).expect("before index");
		let before_stash = git(temp.path(), &["rev-parse", "refs/stash"]);
		assert!(!repository.stash_try_pop(false).expect("conflicting pop"));
		assert_eq!(fs::read(temp.path().join("file.txt")).expect("after file"), before_file);
		assert_eq!(fs::read(temp.path().join(".git/index")).expect("after index"), before_index);
		assert_eq!(git(temp.path(), &["rev-parse", "refs/stash"]), before_stash);
	}
	#[test]
	fn patch_stash_pop_preserves_older_stack_entry() {
		let temp = init(&[("file.txt", b"base\n")]);
		let repository = repo(temp.path());
		fs::write(temp.path().join("file.txt"), b"first\n").expect("first stash");
		assert!(repository.stash_push(Some("first")).expect("push first"));
		let first = git(temp.path(), &["rev-parse", "refs/stash"]);
		fs::write(temp.path().join("file.txt"), b"second\n").expect("second stash");
		assert!(repository.stash_push(Some("second")).expect("push second"));
		assert_ne!(git(temp.path(), &["rev-parse", "refs/stash"]), first);
		assert!(repository.stash_try_pop(false).expect("pop second"));
		assert_eq!(git(temp.path(), &["rev-parse", "refs/stash"]), first);
		assert_eq!(fs::read(temp.path().join("file.txt")).expect("second restored"), b"second\n");
	}

	/// Superproject tracking gitlink `module` at the first of two module
	/// commits: checked out there when `initialized`, an empty directory
	/// otherwise. Module commits carry fixed dates and no signature (a user's
	/// `commit.gpgsign` stamps the signing time into the id), so every fixture
	/// shares the same `(old, new)` commit ids.
	fn gitlink_fixture(initialized: bool) -> (TempDir, String, String) {
		let temp = init(&[("file.txt", b"base\n")]);
		let module = temp.path().join("module");
		fs::create_dir(&module).expect("create module");
		git(&module, &["init", "-q"]);
		let commit = |content: &[u8]| {
			fs::write(module.join("f.txt"), content).expect("write module file");
			git(&module, &["add", "f.txt"]);
			let status = Command::new("git")
				.current_dir(&module)
				.env("GIT_AUTHOR_DATE", "2000-01-01T00:00:00Z")
				.env("GIT_COMMITTER_DATE", "2000-01-01T00:00:00Z")
				.args([
					"-c",
					"user.name=Patch Test",
					"-c",
					"user.email=patch@example.com",
					"-c",
					"commit.gpgsign=false",
					"commit",
					"-qm",
					"module",
				])
				.status()
				.expect("run git commit");
			assert!(status.success(), "module commit failed");
			git(&module, &["rev-parse", "HEAD"]).trim().to_owned()
		};
		let old = commit(b"one\n");
		let new = commit(b"two\n");
		git(&module, &["checkout", "-q", &old]);
		git(temp.path(), &["update-index", "--add", "--cacheinfo", &format!("160000,{old},module")]);
		git(temp.path(), &["commit", "-qm", "add gitlink"]);
		if !initialized {
			fs::remove_dir_all(&module).expect("remove module checkout");
			fs::create_dir(&module).expect("create empty module");
		}
		(temp, old, new)
	}

	/// Index, status, and the `module` and `moved` directory listings (`None`
	/// when absent).
	fn gitlink_snapshot(path: &Path) -> (String, String, Vec<Option<Vec<String>>>) {
		let listings = ["module", "moved"]
			.iter()
			.map(|dir| {
				fs::read_dir(path.join(dir)).ok().map(|entries| {
					let mut names: Vec<String> = entries
						.map(|entry| {
							entry
								.expect("gitlink dir entry")
								.file_name()
								.to_string_lossy()
								.into_owned()
						})
						.collect();
					names.sort();
					names
				})
			})
			.collect();
		(git(path, &["ls-files", "--stage"]), git(path, &["status", "--porcelain"]), listings)
	}

	/// Apply `patch` to `ours` and `git apply` it to `oracle`, then assert both
	/// agree on success, `can_apply_patch`, and the resulting gitlink state.
	fn assert_gitlink_apply_matches_git(
		ours: &Path,
		oracle: &Path,
		patch: &str,
		options: &ApplyOptions,
		case: &str,
	) {
		let repository = repo(ours);
		let checked = repository
			.can_apply_patch(patch, options)
			.expect("check patch");
		let applied = repository.apply_patch(patch, options);
		fs::write(oracle.join(".git/change.patch"), patch).expect("write patch");
		let mut args = vec!["apply"];
		if options.cached {
			args.push("--cached");
		}
		if options.reverse {
			args.push("--reverse");
		}
		args.push(".git/change.patch");
		let expected = Command::new("git")
			.current_dir(oracle)
			.args(args)
			.output()
			.expect("run git apply");
		assert_eq!(
			applied.is_ok(),
			expected.status.success(),
			"{case}: ours {applied:?}, git {}",
			String::from_utf8_lossy(&expected.stderr)
		);
		assert_eq!(checked, expected.status.success(), "{case}");
		assert_eq!(gitlink_snapshot(ours), gitlink_snapshot(oracle), "{case}");
	}

	#[test]
	fn cached_apply_waits_for_another_process_to_release_the_index_lock() {
		// Regression: the index write gave up at once on a held `index.lock`
		// (a prompt's `git status`), leaving the entry at its old blob.
		let temp = init(&[("file.txt", b"one\n")]);
		fs::write(temp.path().join("file.txt"), b"two\n").expect("edit");
		let patch = repo(temp.path())
			.diff_text(&DiffOptions::default())
			.expect("patch");
		let lock = temp.path().join(".git/index.lock");
		fs::write(&lock, b"").expect("hold the lock");
		std::thread::scope(|scope| {
			scope.spawn(|| {
				std::thread::sleep(Duration::from_millis(150));
				fs::remove_file(&lock).expect("release the lock");
			});
			repo(temp.path())
				.apply_patch(&patch, &ApplyOptions {
					cached:     true,
					index_path: None,
					reverse:    false,
					three_way:  false,
				})
				.expect("apply once the lock is free");
		});
		assert_eq!(git(temp.path(), &["diff", "--cached", "--name-only"]).trim(), "file.txt");
		assert_eq!(git(temp.path(), &["diff", "--name-only"]).trim(), "");
	}

	#[test]
	fn worktree_apply_of_gitlink_patches_matches_git() {
		// Regression: worktree application found no source for a submodule
		// directory ("does not exist") and materialized added gitlinks as blobs.
		for initialized in [true, false] {
			for (kind, reverse) in [("update", false), ("delete", false), ("delete", true)] {
				let (ours, old, new) = gitlink_fixture(initialized);
				let (oracle, ..) = gitlink_fixture(initialized);
				if kind == "update" {
					git(ours.path(), &["update-index", "--cacheinfo", &format!("160000,{new},module")]);
				} else {
					git(ours.path(), &["update-index", "--force-remove", "module"]);
				}
				let patch = repo(ours.path())
					.diff_text(&DiffOptions { cached: true, ..DiffOptions::default() })
					.expect("gitlink patch");
				git(ours.path(), &[
					"update-index",
					"--add",
					"--cacheinfo",
					&format!("160000,{old},module"),
				]);
				assert_gitlink_apply_matches_git(
					ours.path(),
					oracle.path(),
					&patch,
					&ApplyOptions { reverse, ..ApplyOptions::default() },
					&format!("{kind} reverse={reverse} initialized={initialized}"),
				);
			}
		}
	}

	#[test]
	fn gitlink_pure_rename_applies_like_git() {
		// Regression: a header-only gitlink rename has no `Subproject commit`
		// line, so apply failed instead of keeping the source commit.
		for initialized in [true, false] {
			for cached in [true, false] {
				let (ours, old, _) = gitlink_fixture(initialized);
				let (oracle, ..) = gitlink_fixture(initialized);
				git(ours.path(), &["update-index", "--force-remove", "module"]);
				git(ours.path(), &[
					"update-index",
					"--add",
					"--cacheinfo",
					&format!("160000,{old},moved"),
				]);
				let patch = repo(ours.path())
					.diff_text(&DiffOptions { cached: true, ..DiffOptions::default() })
					.expect("gitlink rename patch");
				assert!(patch.contains("rename to moved") && !patch.contains("@@"), "{patch}");
				git(ours.path(), &["reset", "-q"]);
				for reverse in [false, true] {
					assert_gitlink_apply_matches_git(
						ours.path(),
						oracle.path(),
						&patch,
						&ApplyOptions { cached, reverse, ..ApplyOptions::default() },
						&format!("cached={cached} reverse={reverse} initialized={initialized}"),
					);
				}
			}
		}
	}

	/// Apply `patches` to `ours` and to `oracle` through the git CLI, then
	/// assert both indexes describe the same tree.
	fn assert_cached_apply_matches_git(temp: &TempDir, repository: &GitRepo, patches: &[&str]) {
		let ours_index = temp.path().join("ours-space.index");
		let oracle_index = temp.path().join("oracle-space.index");
		repository
			.read_tree("HEAD", Some(&ours_index))
			.expect("seed ours index");
		git_with_index(temp.path(), &oracle_index, &["read-tree", "HEAD"]);
		let options = ApplyOptions {
			cached:     true,
			index_path: Some(ours_index.clone()),
			reverse:    false,
			three_way:  false,
		};
		for (position, patch) in patches.iter().enumerate() {
			repository
				.apply_patch(patch, &options)
				.unwrap_or_else(|err| panic!("apply patch {position}: {err}"));
			let file = temp.path().join(format!("space-{position}.patch"));
			fs::write(&file, patch).expect("write patch");
			git_with_index(temp.path(), &oracle_index, &[
				"apply",
				"--cached",
				"--binary",
				&format!("space-{position}.patch"),
			]);
		}
		let ours_tree = repository
			.write_tree(Some(&ours_index))
			.expect("write ours tree");
		let oracle_tree = git_with_index(temp.path(), &oracle_index, &["write-tree"]);
		assert_eq!(ours_tree, oracle_tree.trim());
	}

	#[test]
	fn patch_round_trips_binary_changes_with_space_paths() {
		let temp = init(&[("assets/old logo.png", b"\0PNG old\0")]);
		fs::write(temp.path().join("assets/old logo.png"), b"\0PNG new\0").expect("edit binary");
		let repository = repo(temp.path());
		let modified = repository
			.diff_text(&DiffOptions { binary: true, ..DiffOptions::default() })
			.expect("render binary modify patch");
		assert!(
			modified.contains("diff --git a/assets/old logo.png b/assets/old logo.png"),
			"{modified}"
		);
		fs::write(temp.path().join("assets/new logo.png"), b"\0PNG fresh\0")
			.expect("write untracked");
		let created = repository
			.diff_no_index(Path::new("/dev/null"), Path::new("assets/new logo.png"), true)
			.expect("render binary create patch");
		assert!(created.contains("GIT binary patch"), "{created}");
		assert_cached_apply_matches_git(&temp, &repository, &[&modified, &created]);
	}

	#[test]
	fn patch_applies_rename_and_mode_changes_with_space_paths() {
		let temp = init(&[("old name.txt", b"one\ntwo\n"), ("mode file.txt", b"content\n")]);
		git(temp.path(), &["mv", "old name.txt", "new name.txt"]);
		git(temp.path(), &["update-index", "--chmod=+x", "mode file.txt"]);
		let repository = repo(temp.path());
		let patch = repository
			.diff_text(&DiffOptions { cached: true, ..DiffOptions::default() })
			.expect("render staged rename and mode change");
		assert!(patch.contains("rename from old name.txt"), "{patch}");
		assert!(patch.contains("rename to new name.txt"), "{patch}");
		assert!(patch.contains("old mode 100644"), "{patch}");
		assert_cached_apply_matches_git(&temp, &repository, &[&patch]);
	}

	#[test]
	fn patch_parses_quoted_paths_on_all_platforms() {
		let raw = concat!(
			"diff --git \"a/weird \\\"name\\\".bin\" \"b/weird \\\"name\\\".bin\"\n",
			"old mode 100644\n",
			"new mode 100755\n",
		);
		let patch = parse_file_patch(raw).expect("parse quoted header");
		assert_eq!(patch.old_path.as_deref(), Some("weird \"name\".bin"));
		assert_eq!(patch.new_path.as_deref(), Some("weird \"name\".bin"));
	}

	#[test]
	fn patch_rejects_octal_escapes_git_rejects() {
		for escape in ["\\7", "\\12", "\\777", "\\400"] {
			let raw = format!(
				"diff --git \"a/{escape}.txt\" \"b/{escape}.txt\"\nold mode 100644\nnew mode 100755\n"
			);
			let message = match parse_file_patch(&raw) {
				Err(ApplyFailure::Invalid(message)) => message,
				other => panic!("{escape}: {other:?}"),
			};
			assert!(message.contains("invalid octal escape"), "{escape}: {message}");
		}
		let raw =
			"diff --git \"a/\\040name.txt\" \"b/\\040name.txt\"\nold mode 100644\nnew mode 100755\n";
		let patch = parse_file_patch(raw).expect("three-digit octal space");
		assert_eq!(patch.old_path.as_deref(), Some(" name.txt"));
		assert_eq!(patch.new_path.as_deref(), Some(" name.txt"));
	}

	#[cfg(not(windows))]
	#[test]
	fn patch_quotes_paths_that_cannot_be_written_verbatim() {
		let temp = init(&[("tracked.txt", b"base\n")]);
		let weird = "weird \"name\".bin";
		fs::write(temp.path().join(weird), b"\0binary\0").expect("write quoted-name binary");
		let repository = repo(temp.path());
		let created = repository
			.diff_no_index(Path::new("/dev/null"), Path::new(weird), true)
			.expect("render quoted create patch");
		assert!(
			created
				.starts_with("diff --git \"a/weird \\\"name\\\".bin\" \"b/weird \\\"name\\\".bin\"\n"),
			"{created}"
		);
		assert_cached_apply_matches_git(&temp, &repository, &[&created]);
		let ours_index = temp.path().join("ours-space.index");
		assert!(git_with_index(temp.path(), &ours_index, &["ls-files", "-z"]).contains(weird));
	}

	/// A binary patch records the blob it replaces. Applying it onto a different
	/// blob, forward or reverse, must fail and leave that blob in the index:
	/// a literal block would otherwise overwrite it.
	#[test]
	fn binary_patch_refuses_a_different_preimage() {
		let original = b"\0draft-base\0";
		let drafted = b"\0drafted\0";
		let later = b"\0later-commit\0";
		let temp = init(&[("data.bin", original)]);
		let preimage = git(temp.path(), &["rev-parse", "HEAD:data.bin"]);
		fs::write(temp.path().join("data.bin"), drafted).expect("write drafted bytes");
		let repository = repo(temp.path());
		let patch = repository
			.diff_text(&DiffOptions { binary: true, ..DiffOptions::default() })
			.expect("render binary patch");
		assert!(patch.contains("GIT binary patch"), "{patch}");
		assert!(patch.contains(preimage.trim()), "patch must name the preimage blob: {patch}");
		reset(temp.path());

		let cached =
			ApplyOptions { cached: true, index_path: None, reverse: false, three_way: false };
		let reversed =
			ApplyOptions { cached: true, index_path: None, reverse: true, three_way: false };
		assert!(
			repository
				.can_apply_patch(&patch, &cached)
				.expect("check matching preimage")
		);
		repository
			.apply_patch(&patch, &cached)
			.expect("apply onto the recorded preimage");
		let drafted_id = git(temp.path(), &["rev-parse", ":data.bin"]);
		assert_ne!(drafted_id.trim(), preimage.trim());
		// The index now holds the postimage, so only the reverse direction
		// applies.
		assert!(
			!repository
				.can_apply_patch(&patch, &cached)
				.expect("forward onto postimage")
		);
		assert!(
			repository
				.can_apply_patch(&patch, &reversed)
				.expect("reverse onto postimage")
		);

		reset(temp.path());
		fs::write(temp.path().join("data.bin"), later).expect("write later bytes");
		git(temp.path(), &["add", "data.bin"]);
		let kept = git(temp.path(), &["rev-parse", ":data.bin"]);
		assert_ne!(kept.trim(), preimage.trim());
		assert_ne!(kept.trim(), drafted_id.trim());
		assert!(
			!repository
				.can_apply_patch(&patch, &cached)
				.expect("forward onto other blob")
		);
		assert!(
			!repository
				.can_apply_patch(&patch, &reversed)
				.expect("reverse onto other blob")
		);
		let err = repository
			.apply_patch(&patch, &cached)
			.expect_err("refuse to overwrite a different blob");
		assert!(err.to_string().contains("does not match"), "{err}");
		assert_eq!(git(temp.path(), &["rev-parse", ":data.bin"]), kept);
	}

	/// A mode-only change of a binary file still names the unchanged blob. The
	/// mode applies when that blob is current, and is refused when it is not.
	#[cfg(unix)]
	#[test]
	fn binary_mode_change_refuses_a_different_blob() {
		use std::os::unix::fs::PermissionsExt;
		let bytes = b"\0same-bytes\0";
		let temp = init(&[("data.bin", bytes)]);
		let preimage = git(temp.path(), &["rev-parse", "HEAD:data.bin"]);
		let path = temp.path().join("data.bin");
		let mut perms = fs::metadata(&path).expect("stat").permissions();
		perms.set_mode(0o755);
		fs::set_permissions(&path, perms).expect("chmod");
		let repository = repo(temp.path());
		let worktree_patch = repository
			.diff_text(&DiffOptions { binary: true, ..DiffOptions::default() })
			.expect("render mode patch");
		assert!(worktree_patch.contains("old mode 100644\nnew mode 100755\n"), "{worktree_patch}");
		assert!(
			worktree_patch.contains(preimage.trim()),
			"mode patch must name the unchanged blob: {worktree_patch}"
		);
		let new_id = repository
			.gix()
			.expect("open repo")
			.write_blob(bytes)
			.expect("freeze mode-change bytes")
			.detach()
			.to_hex()
			.to_string();
		let patch = repository
			.diff_blobs(
				&crate::types::BlobChange {
					path:     "data.bin".to_owned(),
					old_id:   Some(preimage.trim().to_owned()),
					new_id:   Some(new_id),
					old_mode: Some("100644".to_owned()),
					new_mode: Some("100755".to_owned()),
				},
				true,
			)
			.expect("render frozen mode patch");
		assert_eq!(patch, worktree_patch);
		reset(temp.path());

		let cached =
			ApplyOptions { cached: true, index_path: None, reverse: false, three_way: false };
		repository
			.apply_patch(&patch, &cached)
			.expect("apply mode onto the same bytes");
		let staged = git(temp.path(), &["ls-files", "-s", "data.bin"]);
		assert!(staged.starts_with("100755"), "{staged}");
		assert_eq!(git(temp.path(), &["rev-parse", ":data.bin"]).trim(), preimage.trim());

		reset(temp.path());
		fs::write(&path, b"\0other-bytes\0").expect("diverge");
		git(temp.path(), &["add", "data.bin"]);
		let kept = git(temp.path(), &["rev-parse", ":data.bin"]);
		let err = repository
			.apply_patch(&patch, &cached)
			.expect_err("refuse mode change onto a different blob");
		assert!(err.to_string().contains("does not match"), "{err}");
		assert_eq!(git(temp.path(), &["rev-parse", ":data.bin"]), kept);
	}

	/// Deleting the last file inside `ro/sub/` when `ro/` is read-only (`0555`)
	/// cannot rmdir `ro/sub`, and must still succeed like `git` (and original
	/// `remove_worktree_path`) across `apply_patch`, `cherry_pick`,
	/// `stash_push`, and `stash_try_pop`.
	#[cfg(unix)]
	#[test]
	fn remove_wt_ignores_unwritable_parent_dir_errors() {
		use std::os::unix::fs::PermissionsExt;

		// SAFETY: `libc::geteuid` has no preconditions and cannot fail.
		if unsafe { libc::geteuid() } == 0 {
			return;
		}

		struct RestoreDirMode(std::path::PathBuf);
		impl Drop for RestoreDirMode {
			fn drop(&mut self) {
				let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o755));
			}
		}

		let lock_ro = |root: &Path| {
			let ro = root.join("ro");
			let guard = RestoreDirMode(ro.clone());
			fs::set_permissions(&ro, fs::Permissions::from_mode(0o555)).expect("chmod ro 0555");
			guard
		};

		// 1. apply_patch
		{
			let temp = init(&[("ro/sub/file.txt", b"hello\n"), ("keep.txt", b"stay\n")]);
			let repository = repo(temp.path());
			let head_before = git(temp.path(), &["rev-parse", "HEAD"]);
			let index_before = git(temp.path(), &["ls-files", "-s"]);
			let delete_patch = concat!(
				"diff --git a/ro/sub/file.txt b/ro/sub/file.txt\n",
				"deleted file mode 100644\n",
				"--- a/ro/sub/file.txt\n",
				"+++ /dev/null\n",
				"@@ -1 +0,0 @@\n",
				"-hello\n",
			);
			let _guard = lock_ro(temp.path());
			repository
				.apply_patch(delete_patch, &ApplyOptions::default())
				.expect("apply_patch must ignore parent rmdir EACCES");
			assert!(!temp.path().join("ro/sub/file.txt").exists());
			assert!(temp.path().join("ro/sub").is_dir());
			assert_eq!(git(temp.path(), &["rev-parse", "HEAD"]), head_before);
			assert_eq!(git(temp.path(), &["ls-files", "-s"]), index_before);
			assert_eq!(git(temp.path(), &["stash", "list"]).trim(), "");
		}

		// 2. cherry_pick
		{
			let temp = init(&[("ro/sub/file.txt", b"hello\n"), ("keep.txt", b"stay\n")]);
			let repository = repo(temp.path());
			let main_branch = git(temp.path(), &["rev-parse", "--abbrev-ref", "HEAD"])
				.trim()
				.to_owned();
			git(temp.path(), &["checkout", "-qb", "del"]);
			git(temp.path(), &["rm", "-q", "ro/sub/file.txt"]);
			git(temp.path(), &["commit", "-qm", "delete ro/sub/file.txt"]);
			git(temp.path(), &["checkout", "-q", &main_branch]);
			let head_before = git(temp.path(), &["rev-parse", "HEAD"]);
			let _guard = lock_ro(temp.path());
			repository
				.cherry_pick("del")
				.expect("cherry_pick must ignore parent rmdir EACCES");
			assert_ne!(git(temp.path(), &["rev-parse", "HEAD"]), head_before);
			let index_after = git(temp.path(), &["ls-files", "-s"]);
			assert!(index_after.contains("keep.txt"), "{index_after}");
			assert!(!index_after.contains("ro/sub/file.txt"), "{index_after}");
			assert!(!temp.path().join("ro/sub/file.txt").exists());
			assert!(temp.path().join("ro/sub").is_dir());
			assert_eq!(git(temp.path(), &["stash", "list"]).trim(), "");
		}

		// 3. stash_push (untracked file inside ro/sub/)
		{
			let temp = init(&[("keep.txt", b"stay\n")]);
			let repository = repo(temp.path());
			fs::create_dir_all(temp.path().join("ro/sub")).expect("mkdir ro/sub");
			fs::write(temp.path().join("ro/sub/untracked.txt"), b"u\n").expect("write untracked");
			let head_before = git(temp.path(), &["rev-parse", "HEAD"]);
			let index_before = git(temp.path(), &["ls-files", "-s"]);
			let _guard = lock_ro(temp.path());
			assert!(
				repository
					.stash_push(Some("ro-parent"))
					.expect("stash_push must ignore parent rmdir EACCES")
			);
			assert_eq!(git(temp.path(), &["rev-parse", "HEAD"]), head_before);
			assert_eq!(git(temp.path(), &["ls-files", "-s"]), index_before);
			assert!(git(temp.path(), &["stash", "list"]).contains("ro-parent"));
			assert!(!temp.path().join("ro/sub/untracked.txt").exists());
			assert!(temp.path().join("ro/sub").is_dir());
		}

		// 4. stash_try_pop (stashed deletion of ro/sub/file.txt)
		{
			let temp = init(&[("ro/sub/file.txt", b"hello\n"), ("keep.txt", b"stay\n")]);
			let repository = repo(temp.path());
			fs::remove_file(temp.path().join("ro/sub/file.txt")).expect("rm file");
			assert!(
				repository
					.stash_push(Some("del-file"))
					.expect("stash delete")
			);
			assert!(temp.path().join("ro/sub/file.txt").exists());
			let head_before = git(temp.path(), &["rev-parse", "HEAD"]);
			let index_before = git(temp.path(), &["ls-files", "-s"]);
			let _guard = lock_ro(temp.path());
			assert!(
				repository
					.stash_try_pop(false)
					.expect("stash_try_pop must ignore parent rmdir EACCES")
			);
			assert_eq!(git(temp.path(), &["rev-parse", "HEAD"]), head_before);
			assert_eq!(git(temp.path(), &["ls-files", "-s"]), index_before);
			assert_eq!(git(temp.path(), &["stash", "list"]).trim(), "");
			assert!(!temp.path().join("ro/sub/file.txt").exists());
			assert!(temp.path().join("ro/sub").is_dir());
		}
	}
}
