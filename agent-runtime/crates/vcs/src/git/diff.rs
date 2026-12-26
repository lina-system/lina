//! Git-compatible patch generation.

use std::{
	borrow::Cow,
	collections::BTreeMap,
	fmt::{NumBuffer, Write as _},
	io::Write as _,
	path::Path,
};

use gix::{
	bstr::{BStr, BString, ByteSlice},
	diff::blob::{self, platform::prepare_diff::Operation, unified_diff},
	error::ResultExt as _,
	objs::tree::{EntryKind, EntryMode},
};

use super::{
	GitRepo, cli,
	open::{
		CachedIndex, FastWorktreeDelta, fast_worktree_deltas, load_index_or_empty,
		record_diff_fallback, record_diff_fast, status_with_fresh_index,
	},
	patch::{path_needs_quoting, split_unquoted_paths, write_quoted_path},
	read::literal_pathspec,
};
use crate::{
	error::{Error, Result, be},
	types::{BlobChange, DiffOptions, NumstatEntry, ShowResult},
};

const BASE85: &[u8; 85] =
	b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz!#$%&()*+-;<=>?@^_`{|}~";

#[derive(Clone)]
struct FileChange {
	old_path:     String,
	new_path:     String,
	old_id:       gix::ObjectId,
	new_id:       gix::ObjectId,
	old_mode:     Option<EntryMode>,
	new_mode:     Option<EntryMode>,
	similarity:   Option<u8>,
	worktree_new: bool,
}

impl FileChange {
	fn same_path(
		path: String,
		old_id: gix::ObjectId,
		new_id: gix::ObjectId,
		old_mode: Option<EntryMode>,
		new_mode: Option<EntryMode>,
		worktree_new: bool,
	) -> Self {
		Self {
			old_path: path.clone(),
			new_path: path,
			old_id,
			new_id,
			old_mode,
			new_mode,
			similarity: None,
			worktree_new,
		}
	}
}

struct Rendered {
	added:   Option<u32>,
	removed: Option<u32>,
}

#[derive(Clone, Copy)]
struct RenderOpts {
	context:      u32,
	binary_patch: bool,
	budget:       Option<RenderBudget>,
}

impl RenderOpts {
	fn new(context: u32, binary_patch: bool, max_bytes: Option<usize>) -> Self {
		Self {
			context,
			binary_patch,
			budget: max_bytes.map(|limit| RenderBudget { limit, already: 0 }),
		}
	}
}

struct DiffContent<'a> {
	is_binary: bool,
	algorithm: blob::Algorithm,
	old_data:  &'a [u8],
	new_data:  &'a [u8],
}

impl GitRepo {
	/// Render changes as a git patch.
	pub fn diff_text(&self, options: &DiffOptions) -> Result<String> {
		if self.is_reftable() {
			record_diff_fallback();
			let mut args = vec_owned(&[
				"diff",
				"--no-ext-diff",
				"--no-textconv",
				"--no-color",
				"--src-prefix=a/",
				"--dst-prefix=b/",
			]);
			if options.binary {
				args.push("--binary".to_owned());
			}
			if let Some(context) = options.context {
				args.push(format!("--unified={context}"));
			}
			if let Some(base) = &options.base {
				args.extend(["--end-of-options".to_owned(), base.clone()]);
				args.extend(options.head.clone());
			} else if options.cached {
				args.push("--cached".to_owned());
			}
			args.push("--".to_owned());
			args.extend(options.files.iter().map(|f| literal_pathspec(f)));
			let (stdout, truncated, limit) = self.run_reftable_capped(&args, options.max_bytes)?;
			return if truncated {
				Err(too_large(limit))
			} else {
				Ok(stdout)
			};
		}
		// Fast worktree diff: stat cached index and stream same-size checks
		// without retaining file contents across files; read one file at a time
		// during rendering after checking `maxBytes`.
		if !options.cached
			&& options.base.is_none()
			&& options.head.is_none()
			&& let Some((deltas, algorithm, big_file_threshold)) =
				fast_worktree_deltas(self, &options.files)?
		{
			if deltas.is_empty() {
				record_diff_fast();
				return Ok(String::new());
			}
			let repo = self.gix()?;
			let mut out = String::new();
			let opts =
				RenderOpts::new(options.context.unwrap_or(3), options.binary, options.max_bytes);
			match render_fast_deltas(
				self,
				&repo,
				&mut out,
				&deltas,
				algorithm,
				big_file_threshold,
				opts,
				options.max_bytes,
			) {
				Ok(true) => {
					record_diff_fast();
					return Ok(out);
				},
				Ok(false) => {},
				Err(err) => {
					record_diff_fast();
					return Err(err);
				},
			}
		}
		// Reuse one index parse across the O(1) clean TREE-ext check and the
		// fallback `index_changes` walk (a racily-clean index misses cache).
		let cached_idx = if options.cached && options.base.is_none() && options.head.is_none() {
			let cidx = self.cached_index()?;
			if options.files.is_empty()
				&& let Some(cidx) = &cidx
				&& !cidx.has_unsafe_path
				&& let Ok((_head_sha, head_tree_id)) = self.cached_head_tree()
				&& cidx.tree_root_oid == Some(head_tree_id)
			{
				record_diff_fast();
				return Ok(String::new());
			}
			cidx
		} else {
			None
		};
		record_diff_fallback();
		let repo = self.gix()?;
		let changes = collect_changes(self, &repo, options, cached_idx.as_deref())?;
		let mut out = String::new();
		let opts = RenderOpts::new(options.context.unwrap_or(3), options.binary, options.max_bytes);
		render_changes(&repo, &mut out, &changes, opts, options.max_bytes)?;
		Ok(out)
	}

	/// Return changed paths, using the destination path for renames.
	pub fn changed_files(&self, options: &DiffOptions) -> Result<Vec<String>> {
		let repo = self.gix()?;
		Ok(collect_changes(self, &repo, options, None)?
			.into_iter()
			.map(|c| c.new_path)
			.collect())
	}

	/// Return per-file line counts, with no counts for binary files.
	pub fn numstat(&self, options: &DiffOptions) -> Result<Vec<NumstatEntry>> {
		let repo = self.gix()?;
		let changes = collect_changes(self, &repo, options, None)?;
		let mut scratch = String::new();
		let stats =
			render_changes(&repo, &mut scratch, &changes, RenderOpts::new(0, false, None), None)?;
		Ok(changes
			.into_iter()
			.zip(stats)
			.map(|(c, r)| NumstatEntry { path: c.new_path, added: r.added, removed: r.removed })
			.collect())
	}

	/// Return whether the selected comparison contains at least one change.
	pub fn has_diff(&self, options: &DiffOptions) -> Result<bool> {
		let repo = self.gix()?;
		Ok(!collect_changes(self, &repo, options, None)?.is_empty())
	}

	/// Render the recursive patch between two revisions.
	pub fn diff_tree(&self, base: &str, head: &str, binary: bool) -> Result<String> {
		self.diff_text(&DiffOptions {
			base: Some(base.to_owned()),
			head: Some(head.to_owned()),
			binary,
			..DiffOptions::default()
		})
	}

	/// Render a no-index patch between filesystem paths.
	pub fn diff_no_index(&self, left: &Path, right: &Path, binary: bool) -> Result<String> {
		let repo = self.gix()?;
		let left_file = read_no_index_file(self.root(), left)?;
		let right_file = read_no_index_file(self.root(), right)?;
		if left_file.is_none() && right_file.is_none() {
			return Ok(String::new());
		}
		let label = |present: bool, p: &Path, other: &Path| {
			no_index_label(self.root(), if present { p } else { other })
		};
		let null = repo.object_hash().null();
		let change = FileChange {
			old_path:     label(left_file.is_some(), left, right),
			new_path:     label(right_file.is_some(), right, left),
			old_id:       write_no_index_blob(&repo, left_file.as_ref())?.unwrap_or(null),
			new_id:       write_no_index_blob(&repo, right_file.as_ref())?.unwrap_or(null),
			old_mode:     left_file.as_ref().map(|f| f.mode),
			new_mode:     right_file.as_ref().map(|f| f.mode),
			similarity:   None,
			worktree_new: false,
		};
		render_blob_change(&repo, &change, binary)
	}

	/// Render a same-path patch between blobs already in the object database.
	pub fn diff_blobs(&self, change: &BlobChange, binary: bool) -> Result<String> {
		let repo = self.gix()?;
		if change.old_id.is_none() && change.new_id.is_none() {
			return Ok(String::new());
		}
		let null = repo.object_hash().null();
		let change = FileChange::same_path(
			change.path.clone(),
			parse_blob_id(change.old_id.as_deref())?.unwrap_or(null),
			parse_blob_id(change.new_id.as_deref())?.unwrap_or(null),
			parse_blob_mode(change.old_mode.as_deref())?,
			parse_blob_mode(change.new_mode.as_deref())?,
			false,
		);
		if change.old_id == change.new_id && change.old_mode == change.new_mode {
			return Ok(String::new());
		}
		render_blob_change(&repo, &change, binary)
	}

	/// Render a commit header and its patch against its first parent.
	pub fn show_commit(&self, rev: &str, max_bytes: Option<usize>) -> Result<ShowResult> {
		if self.is_reftable() {
			let args = vec_owned(&[
				"show",
				"--format=medium",
				"-m",
				"--first-parent",
				"--no-ext-diff",
				"--no-textconv",
				"--no-color",
				"--src-prefix=a/",
				"--dst-prefix=b/",
				"--end-of-options",
				rev,
				"--",
			]);
			let (stdout, truncated, limit) = self.run_reftable_capped(&args, max_bytes)?;
			if truncated && max_bytes.is_none() {
				return Err(Error::OutputTooLarge { operation: "showCommit", limit });
			}
			let mut bytes = stdout.into_bytes();
			if truncated {
				bytes.truncate(bytes.len() - cli::TRUNCATION_MARKER.len());
			}
			return Ok(ShowResult { bytes, truncated });
		}
		let repo = self.gix()?;
		let commit = repo
			.rev_parse_single(rev)
			.map_err(be("git show"))?
			.object()
			.map_err(be("git show"))?
			.peel_to_commit()
			.map_err(be("git show"))?;
		let decoded = commit.decode().map_err(be("git show"))?;
		let author = commit.author().map_err(be("git show"))?;
		let date = author
			.time()
			.map_err(be("git show"))?
			.format_or_unix(gix::date::time::format::DEFAULT);
		let mut text = format!(
			"commit {}\nAuthor: {} <{}>\nDate:   {date}\n\n",
			commit.id, author.name, author.email
		);
		for line in decoded.message.as_bstr().lines() {
			let _ = writeln!(text, "    {}", String::from_utf8_lossy(line));
		}
		text.push('\n');

		let tree = commit.tree().map_err(be("git show"))?;
		let parent_tree = commit
			.parent_ids()
			.next()
			.map(|id| {
				id.object()
					.map_err(be("git show"))?
					.peel_to_commit()
					.map_err(be("git show"))?
					.tree()
					.map_err(be("git show"))
			})
			.transpose()?;
		let changes = tree_changes(&repo, parent_tree.as_ref(), Some(&tree), &[])?;
		render_changes(&repo, &mut text, &changes, RenderOpts::new(3, false, None), None)?;

		let mut bytes = text.into_bytes();
		let truncated = max_bytes.is_some_and(|limit| bytes.len() > limit);
		if let Some(limit) = max_bytes {
			bytes.truncate(limit);
		}
		Ok(ShowResult { bytes, truncated })
	}

	fn run_reftable_capped(
		&self,
		args: &[String],
		max_bytes: Option<usize>,
	) -> Result<(String, bool, usize)> {
		let limit = max_bytes.unwrap_or(cli::OUTPUT_LIMIT_BYTES);
		let output = cli::run_sync_capped(self.root(), args, cli::COMMAND_TIMEOUT, limit)?
			.into_checked(args)?;
		let truncated = cli::is_truncated(&output.stdout);
		Ok((output.stdout, truncated, limit))
	}
}

fn vec_owned(args: &[&str]) -> Vec<String> {
	args.iter().map(|s| (*s).to_owned()).collect()
}

const fn too_large(limit: usize) -> Error {
	Error::OutputTooLarge { operation: "diffText", limit }
}

fn parse_blob_id(id: Option<&str>) -> Result<Option<gix::ObjectId>> {
	id.map(|id| {
		gix::ObjectId::from_hex(id.as_bytes())
			.map_err(|err| Error::backend("git diff blobs", format!("invalid blob id {id}: {err}")))
	})
	.transpose()
}

fn parse_blob_mode(mode: Option<&str>) -> Result<Option<EntryMode>> {
	mode
		.map(|mode| {
			let bits = u32::from_str_radix(mode, 8).map_err(|err| {
				Error::backend("git diff blobs", format!("invalid mode {mode}: {err}"))
			})?;
			EntryMode::try_from(bits)
				.map_err(|_| Error::backend("git diff blobs", format!("invalid mode {mode}")))
		})
		.transpose()
}

fn render_blob_change(repo: &gix::Repository, change: &FileChange, binary: bool) -> Result<String> {
	let mut cache = repo
		.diff_resource_cache_for_tree_diff()
		.map_err(be("git diff blobs"))?;
	let mut out = String::new();
	render_change(repo, &mut cache, &mut out, change, RenderOpts::new(3, binary, None))?;
	Ok(out)
}

fn collect_changes(
	owner: &GitRepo,
	repo: &gix::Repository,
	options: &DiffOptions,
	cached_idx: Option<&CachedIndex>,
) -> Result<Vec<FileChange>> {
	if let Some(base) = options.base.as_deref() {
		let old = revision_tree(repo, base)?;
		if let Some(head) = options.head.as_deref() {
			let new = revision_tree(repo, head)?;
			return tree_changes(repo, Some(&old), Some(&new), &options.files);
		}
		return base_worktree_changes(owner, repo, old.id, &options.files);
	}
	if options.cached {
		let (_head_sha, tree_id) = owner.cached_head_tree()?;
		return index_changes(owner, repo, tree_id, &options.files, cached_idx);
	}
	worktree_changes(repo, &options.files)
}

fn revision_tree<'repo>(repo: &'repo gix::Repository, rev: &str) -> Result<gix::Tree<'repo>> {
	repo
		.rev_parse_single(rev)
		.map_err(be("git diff revision"))?
		.object()
		.map_err(be("git diff revision"))?
		.peel_to_tree()
		.map_err(be("git diff revision"))
}

fn tree_changes(
	repo: &gix::Repository,
	old: Option<&gix::Tree<'_>>,
	new: Option<&gix::Tree<'_>>,
	files: &[String],
) -> Result<Vec<FileChange>> {
	use gix::object::tree::diff::ChangeDetached;
	let changes = repo
		.diff_tree_to_tree(old, new, None)
		.map_err(be("git diff-tree"))?;
	let mut pathspec = make_pathspec(repo, files, false)?;
	let null = repo.object_hash().null();
	let mut out = Vec::with_capacity(changes.len());
	for change in changes {
		let item = match change {
			ChangeDetached::Addition { location, entry_mode, id, .. } => FileChange::same_path(
				path_string(location.as_ref()),
				null,
				id,
				None,
				Some(entry_mode),
				false,
			),
			ChangeDetached::Deletion { location, entry_mode, id, .. } => FileChange::same_path(
				path_string(location.as_ref()),
				id,
				null,
				Some(entry_mode),
				None,
				false,
			),
			ChangeDetached::Modification {
				location,
				previous_entry_mode,
				previous_id,
				entry_mode,
				id,
			} => FileChange::same_path(
				path_string(location.as_ref()),
				previous_id,
				id,
				Some(previous_entry_mode),
				Some(entry_mode),
				false,
			),
			ChangeDetached::Rewrite {
				source_location,
				source_entry_mode,
				source_id,
				diff,
				entry_mode,
				id,
				location,
				copy,
				..
			} => {
				if copy {
					continue;
				}
				FileChange {
					old_path:     path_string(source_location.as_ref()),
					new_path:     path_string(location.as_ref()),
					old_id:       source_id,
					new_id:       id,
					old_mode:     Some(source_entry_mode),
					new_mode:     Some(entry_mode),
					similarity:   Some(diff.map_or(100, |s| (s.similarity * 100.0).floor() as u8)),
					worktree_new: false,
				}
			},
		};
		if item
			.old_mode
			.or(item.new_mode)
			.is_some_and(|m| m.kind() == EntryKind::Tree)
		{
			continue;
		}
		if pathspec.as_mut().is_none_or(|spec| {
			spec.is_included(item.old_path.as_bytes().as_bstr(), Some(false))
				|| spec.is_included(item.new_path.as_bytes().as_bstr(), Some(false))
		}) {
			out.push(item);
		}
	}
	pair_gitlink_renames(&mut out);
	sort_changes(&mut out);
	Ok(out)
}

fn index_changes(
	owner: &GitRepo,
	repo: &gix::Repository,
	tree_id: gix::ObjectId,
	files: &[String],
	preloaded: Option<&CachedIndex>,
) -> Result<Vec<FileChange>> {
	let cached = if preloaded.is_some() {
		None
	} else {
		owner.cached_index()?
	};
	let empty;
	let index: &gix::index::File = if let Some(c) = preloaded.or(cached.as_deref()) {
		&c.index
	} else {
		empty = load_index_or_empty(repo, "git diff --cached")?;
		&empty
	};
	let expanded = index
		.is_sparse()
		.then(|| expand_sparse_index(repo, index))
		.transpose()?;
	let index = expanded.as_ref().unwrap_or(index);
	let mut pathspec = make_pathspec(repo, files, false)?;
	let mut out = Vec::new();
	repo
		.tree_index_status(
			&tree_id,
			index,
			pathspec.as_mut(),
			gix::status::tree_index::TrackRenames::AsConfigured,
			|change, _, _| -> gix::Result<_> {
				out.push(index_change(repo, change.into_owned()).or_error()?);
				Ok(std::ops::ControlFlow::Continue(()))
			},
		)
		.map_err(be("git diff --cached"))?;
	pair_gitlink_renames(&mut out);
	sort_changes(&mut out);
	Ok(out)
}

/// gix's tree/index diff does not accept sparse-directory entries; expand only
/// for this diff.
fn expand_sparse_index(
	repo: &gix::Repository,
	index: &gix::index::File,
) -> Result<gix::index::File> {
	use gix::index::entry::{Flags, Mode, Stat};
	let mut state = gix::index::State::new(repo.object_hash());
	for entry in index.entries() {
		let path = entry.path(index);
		if entry.mode == Mode::DIR {
			let subtree = repo
				.index_from_tree(&entry.id)
				.map_err(be("git diff --cached"))?;
			for leaf in subtree.entries() {
				let mut full = path.to_owned();
				full.extend_from_slice(leaf.path(&subtree));
				let flags = Flags::EXTENDED | Flags::SKIP_WORKTREE;
				state.dangerously_push_entry(Stat::default(), leaf.id, flags, leaf.mode, full.as_ref());
			}
		} else {
			state.dangerously_push_entry(entry.stat, entry.id, entry.flags, entry.mode, path);
		}
	}
	state.sort_entries();
	Ok(gix::index::File::from_state(state, repo.index_path()))
}

/// Pair deleted and added gitlinks sharing a commit id as a 100% rename,
/// matching git.
fn pair_gitlink_renames(changes: &mut Vec<FileChange>) {
	let is_gitlink = |mode: Option<EntryMode>| mode.is_some_and(|m| m.kind() == EntryKind::Commit);
	let mut index = 0;
	while index < changes.len() {
		let deletion = &changes[index];
		if deletion.new_mode.is_some() || !is_gitlink(deletion.old_mode) {
			index += 1;
			continue;
		}
		let old_id = deletion.old_id;
		let Some(addition) = changes
			.iter()
			.position(|c| c.old_mode.is_none() && is_gitlink(c.new_mode) && c.new_id == old_id)
		else {
			index += 1;
			continue;
		};
		let added = changes.swap_remove(addition);
		// `swap_remove` may have moved the deletion into `addition`'s slot.
		let slot = if index == changes.len() {
			addition
		} else {
			index
		};
		let d = &mut changes[slot];
		(d.new_path, d.new_id, d.new_mode, d.similarity) =
			(added.new_path, added.new_id, added.new_mode, Some(100));
		index = 0;
	}
}

fn base_worktree_changes(
	owner: &GitRepo,
	repo: &gix::Repository,
	base_tree: gix::ObjectId,
	files: &[String],
) -> Result<Vec<FileChange>> {
	let mut combined = BTreeMap::new();
	for change in index_changes(owner, repo, base_tree, files, None)? {
		combined.insert(change.new_path.clone(), change);
	}
	for change in worktree_changes(repo, files)? {
		if let Some(prev) = combined.get_mut(&change.old_path) {
			(prev.new_id, prev.new_mode, prev.new_path, prev.worktree_new) =
				(change.new_id, change.new_mode, change.new_path, true);
		} else {
			combined.insert(change.new_path.clone(), change);
		}
	}
	let mut out = combined
		.into_values()
		.filter(|c| c.old_id != c.new_id || c.old_mode != c.new_mode)
		.collect::<Vec<_>>();
	sort_changes(&mut out);
	Ok(out)
}

fn index_change(repo: &gix::Repository, change: gix::diff::index::Change) -> Result<FileChange> {
	use gix::diff::index::ChangeRef;
	let null = repo.object_hash().null();
	Ok(match change {
		ChangeRef::Addition { location, entry_mode, id, .. } => FileChange::same_path(
			path_string(location.as_ref()),
			null,
			id.into_owned(),
			None,
			index_mode(entry_mode)?,
			false,
		),
		ChangeRef::Deletion { location, entry_mode, id, .. } => FileChange::same_path(
			path_string(location.as_ref()),
			id.into_owned(),
			null,
			index_mode(entry_mode)?,
			None,
			false,
		),
		ChangeRef::Modification {
			location,
			previous_entry_mode,
			previous_id,
			entry_mode,
			id,
			..
		} => FileChange::same_path(
			path_string(location.as_ref()),
			previous_id.into_owned(),
			id.into_owned(),
			index_mode(previous_entry_mode)?,
			index_mode(entry_mode)?,
			false,
		),
		ChangeRef::Rewrite {
			source_location,
			source_entry_mode,
			source_id,
			location,
			entry_mode,
			id,
			copy,
			..
		} => {
			if copy {
				return Err(Error::backend("git diff --cached", "unexpected copy tracking"));
			}
			let similarity = if source_id == id { 100 } else { u8::MAX };
			FileChange {
				old_path:     path_string(source_location.as_ref()),
				new_path:     path_string(location.as_ref()),
				old_id:       source_id.into_owned(),
				new_id:       id.into_owned(),
				old_mode:     index_mode(source_entry_mode)?,
				new_mode:     index_mode(entry_mode)?,
				similarity:   Some(similarity),
				worktree_new: false,
			}
		},
	})
}

fn worktree_changes(repo: &gix::Repository, files: &[String]) -> Result<Vec<FileChange>> {
	use gix::status::plumbing::index_as_worktree::{Change, EntryStatus};
	let iter = status_with_fresh_index(repo, "git diff")?
		.untracked_files(gix::status::UntrackedFiles::None)
		.index_worktree_options_mut(|options| options.dirwalk_options = None)
		.into_index_worktree_iter(bstring_patterns(files))
		.map_err(be("git diff"))?;
	let mut pending = Vec::new();
	for item in iter {
		if let gix::status::index_worktree::Item::Modification { entry, rela_path, status, .. } =
			item.map_err(be("git diff"))?
		{
			pending.push((entry, rela_path, status));
		}
	}
	let (mut filter, filter_index) = repo.filter_pipeline(None).map_err(be("git diff filter"))?;
	let null = repo.object_hash().null();
	let mut out = Vec::with_capacity(pending.len());
	for (entry, path, status) in pending {
		let (mut old_id, mut old_mode) = (entry.id, index_mode(entry.mode)?);
		let (mut new_id, mut new_mode) = (null, None);
		match status {
			EntryStatus::Change(Change::Removed) => {},
			EntryStatus::Change(Change::Type { .. } | Change::Modification { .. })
			| EntryStatus::IntentToAdd => {
				if matches!(status, EntryStatus::IntentToAdd) {
					(old_id, old_mode) = (null, None);
				}
				if let Some((id, kind, _)) = filter
					.worktree_file_to_object(path.as_ref(), &filter_index)
					.map_err(be("git diff filter"))?
				{
					(new_id, new_mode) = (id, Some(kind.into()));
				}
			},
			EntryStatus::Conflict { .. }
			| EntryStatus::NeedsUpdate(_)
			| EntryStatus::Change(Change::SubmoduleModification(_)) => continue,
		}
		if new_mode.is_some() && old_id == new_id && old_mode == new_mode {
			continue;
		}
		let path = path_string(path.as_ref());
		out.push(FileChange::same_path(path, old_id, new_id, old_mode, new_mode, true));
	}
	sort_changes(&mut out);
	Ok(out)
}

/// Byte cap threaded into a single change's render so hunk and binary writers
/// stop before allocating past `limit`.
#[derive(Clone, Copy)]
struct RenderBudget {
	limit:   usize,
	already: usize,
}

impl RenderBudget {
	const fn remaining(self) -> usize {
		self.limit.saturating_sub(self.already)
	}
}

/// Sentinel wrapped in `io::Error` when a hunk crosses its remaining budget.
#[derive(Debug)]
struct BudgetExceeded;

impl std::fmt::Display for BudgetExceeded {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.write_str("diff render output exceeded the byte budget")
	}
}

impl std::error::Error for BudgetExceeded {}

fn map_hunk_error(err: std::io::Error, budget: Option<RenderBudget>) -> Error {
	if err
		.get_ref()
		.is_some_and(|inner| inner.downcast_ref::<BudgetExceeded>().is_some())
	{
		too_large(budget.map_or(0, |b| b.limit))
	} else {
		Error::backend("git diff", err)
	}
}

const fn check_cap(len: usize, extra: usize, max_bytes: Option<usize>) -> Result<()> {
	if let Some(limit) = max_bytes
		&& len.saturating_add(extra) > limit
	{
		return Err(too_large(limit));
	}
	Ok(())
}

fn blob_size(repo: &gix::Repository, id: gix::ObjectId) -> usize {
	if id.is_null() {
		return 0;
	}
	repo
		.try_find_header(id)
		.ok()
		.flatten()
		.map_or(0, |h| usize::try_from(h.size()).unwrap_or(usize::MAX))
}

/// Render fast worktree deltas one file at a time, enforcing `max_bytes`
/// before reading each file so peak memory never scales with the sum of all
/// changed files. Returns `Ok(false)` when a file changed or failed fast-path
/// validation between scanning and rendering so the caller falls back cleanly.
#[allow(
	clippy::too_many_arguments,
	reason = "fast diff renderer threads repo handle, gix handle, output, metadata, limits, and \
	          config without an extra wrapper struct"
)]
fn render_fast_deltas(
	repo_handle: &GitRepo,
	repo: &gix::Repository,
	out: &mut String,
	deltas: &[FastWorktreeDelta],
	algorithm: blob::Algorithm,
	big_file_threshold: u64,
	opts: RenderOpts,
	max_bytes: Option<usize>,
) -> Result<bool> {
	let mut attr_cache = None;
	for delta in deltas {
		let input = blob_size(repo, delta.old_id)
			.saturating_add(usize::try_from(delta.new_size).unwrap_or(usize::MAX));
		check_cap(out.len(), input, max_bytes)?;
		let new_bytes = match (delta.new_mode, delta.stamp) {
			(Some(new_mode), Some(stamp)) => {
				let Some(bytes) = super::open::read_delta_bytes(
					repo_handle.root(),
					&delta.path,
					new_mode,
					stamp,
					big_file_threshold,
				) else {
					return Ok(false);
				};
				Some(bytes)
			},
			(Some(_), None) => return Ok(false),
			(None, _) => None,
		};
		#[cfg(test)]
		let _new_guard = super::open::LiveBytesGuard::track(new_bytes.as_ref().map_or(0, Vec::len));
		let new_id = if let Some(id) = delta.new_id {
			id
		} else {
			let bytes = new_bytes.as_deref().unwrap_or(&[]);
			super::open::hash_blob_bytes(repo.object_hash(), bytes)?
		};
		if delta.new_mode == Some(delta.old_mode) && new_id == delta.old_id {
			continue;
		}
		let change = FileChange::same_path(
			delta.path.clone(),
			delta.old_id,
			new_id,
			Some(delta.old_mode),
			delta.new_mode,
			true,
		);
		if delta.check_diff_attr {
			if attr_cache.is_none() {
				let roots = blob::pipeline::WorktreeRoots {
					old_root: None,
					new_root: repo.workdir().map(Path::to_owned),
				};
				attr_cache = Some(
					repo
						.diff_resource_cache(blob::pipeline::Mode::ToGit, roots)
						.map_err(be("git diff"))?,
				);
			}
			let cache = attr_cache.as_mut().expect("initialized above");
			render_change_with_new(repo, cache, out, &change, opts, new_bytes.as_deref())?;
			cache.clear_resource_cache_keep_allocation();
			check_cap(out.len(), 0, max_bytes)?;
			continue;
		}
		let old_bytes = object_bytes(repo, delta.old_id)?;
		#[cfg(test)]
		let _old_guard = super::open::LiveBytesGuard::track(old_bytes.len());
		let new_slice = new_bytes.as_deref().unwrap_or(&[]);
		let is_binary = old_bytes.iter().take(8000).any(|&b| b == 0)
			|| new_slice.iter().take(8000).any(|&b| b == 0);
		let content = DiffContent { is_binary, algorithm, old_data: &old_bytes, new_data: new_slice };
		render_file_diff(out, &change, opts, None, content, || {
			Ok((Cow::Borrowed(old_bytes.as_slice()), Cow::Borrowed(new_slice)))
		})?;
		check_cap(out.len(), 0, max_bytes)?;
	}
	Ok(true)
}

fn render_changes(
	repo: &gix::Repository,
	out: &mut String,
	changes: &[FileChange],
	opts: RenderOpts,
	max_bytes: Option<usize>,
) -> Result<Vec<Rendered>> {
	let roots = if changes.iter().any(|c| c.worktree_new) {
		blob::pipeline::WorktreeRoots { old_root: None, new_root: repo.workdir().map(Path::to_owned) }
	} else {
		Default::default()
	};
	let mut cache = repo
		.diff_resource_cache(blob::pipeline::Mode::ToGit, roots)
		.map_err(be("git diff"))?;
	let mut stats = Vec::with_capacity(changes.len());
	for change in changes {
		check_cap(out.len(), change_input_bytes(repo, change), max_bytes)?;
		let rendered = render_change(repo, &mut cache, out, change, opts)?;
		cache.clear_resource_cache_keep_allocation();
		check_cap(out.len(), 0, max_bytes)?;
		stats.push(rendered);
	}
	Ok(stats)
}

/// Bytes `render_change` holds in memory for `change`: both blob sizes read
/// from object headers, or the working-tree file's size for a side that lives
/// there. Best effort — a side that cannot be sized counts as zero and is left
/// to the post-render check.
fn change_input_bytes(repo: &gix::Repository, change: &FileChange) -> usize {
	let new_bytes = if change.worktree_new {
		repo
			.workdir()
			.and_then(|dir| std::fs::symlink_metadata(dir.join(&change.new_path)).ok())
			.map_or(0, |meta| usize::try_from(meta.len()).unwrap_or(usize::MAX))
	} else {
		blob_size(repo, change.new_id)
	};
	blob_size(repo, change.old_id).saturating_add(new_bytes)
}

fn render_change(
	repo: &gix::Repository,
	cache: &mut blob::Platform,
	text: &mut String,
	change: &FileChange,
	opts: RenderOpts,
) -> Result<Rendered> {
	render_change_with_new(repo, cache, text, change, opts, None)
}

fn render_change_with_new(
	repo: &gix::Repository,
	cache: &mut blob::Platform,
	text: &mut String,
	change: &FileChange,
	opts: RenderOpts,
	worktree_bytes: Option<&[u8]>,
) -> Result<Rendered> {
	if change
		.old_mode
		.into_iter()
		.chain(change.new_mode)
		.all(|m| m.kind() == EntryKind::Commit)
	{
		return Ok(render_gitlink(text, change));
	}
	let fallback = change
		.old_mode
		.or(change.new_mode)
		.ok_or_else(|| Error::backend("git diff", "change has no file mode"))?;
	let old_kind = fallback.kind();
	let new_kind = change.new_mode.unwrap_or(fallback).kind();
	let (old_path, new_path) =
		(change.old_path.as_bytes().as_bstr(), change.new_path.as_bytes().as_bstr());
	cache
		.set_resource(change.old_id, old_kind, old_path, blob::ResourceKind::OldOrSource, repo)
		.map_err(be("git diff"))?;
	cache
		.set_resource(change.new_id, new_kind, new_path, blob::ResourceKind::NewOrDestination, repo)
		.map_err(be("git diff"))?;
	let prepared = cache.prepare_diff().map_err(be("git diff"))?;
	let (is_binary, algorithm) = match prepared.operation {
		Operation::SourceOrDestinationIsBinary => (true, blob::Algorithm::default()),
		Operation::InternalDiff { algorithm } => (false, algorithm),
		Operation::ExternalCommand { .. } => {
			return Err(Error::backend(
				"git diff",
				"external diff drivers cannot be rendered in-process",
			));
		},
	};
	let similarity = if change.similarity == Some(u8::MAX) {
		compute_similarity(&prepared)
	} else {
		change.similarity
	};
	let content = DiffContent {
		is_binary,
		algorithm,
		old_data: prepared.old.data.as_slice().unwrap_or_default(),
		new_data: prepared.new.data.as_slice().unwrap_or_default(),
	};
	render_file_diff(text, change, opts, similarity, content, || {
		let old = Cow::Owned(object_bytes(repo, change.old_id)?);
		let new = match worktree_bytes {
			Some(bytes) => Cow::Borrowed(bytes),
			None => Cow::Owned(object_bytes(repo, change.new_id)?),
		};
		Ok((old, new))
	})
}

fn render_file_diff<'a>(
	out: &mut String,
	change: &FileChange,
	opts: RenderOpts,
	similarity: Option<u8>,
	content: DiffContent<'_>,
	raw_binary: impl FnOnce() -> Result<(Cow<'a, [u8]>, Cow<'a, [u8]>)>,
) -> Result<Rendered> {
	let is_binary = content.is_binary
		|| (opts.binary_patch
			&& (std::str::from_utf8(content.old_data).is_err()
				|| std::str::from_utf8(content.new_data).is_err()));
	push_diff_header(out, &change.old_path, &change.new_path);
	append_metadata(out, change, similarity, opts.binary_patch && is_binary);
	if is_binary {
		if opts.binary_patch {
			out.push_str("GIT binary patch\n");
			let (old, new) = raw_binary()?;
			append_binary_body(out, &old, &new, opts.budget)?;
			append_binary_body(out, &new, &old, opts.budget)?;
		} else {
			out.push_str("Binary files ");
			push_side(out, change.old_mode.is_some(), "a/", &change.old_path);
			out.push_str(" and ");
			push_side(out, change.new_mode.is_some(), "b/", &change.new_path);
			out.push_str(" differ\n");
		}
		return Ok(Rendered { added: None, removed: None });
	}
	// Keep line terminators: git's xdiff treats them as part of each line.
	let input = blob::InternedInput::new(
		blob::sources::byte_lines(content.old_data),
		blob::sources::byte_lines(content.new_data),
	);
	let diff = blob::diff_with_slider_heuristics(content.algorithm, &input);
	let (added, removed) = (diff.count_additions(), diff.count_removals());
	if added != 0 || removed != 0 {
		push_diff_markers(out, change);
		blob::UnifiedDiff::new(
			&diff,
			&input,
			GitHunks::new(out, content.old_data, opts.budget),
			unified_diff::ContextSize::symmetrical(opts.context),
		)
		.consume()
		.map_err(|err| map_hunk_error(err, opts.budget))?;
	}
	Ok(Rendered { added: Some(added), removed: Some(removed) })
}

fn render_gitlink(text: &mut String, change: &FileChange) -> Rendered {
	push_diff_header(text, &change.old_path, &change.new_path);
	append_metadata(text, change, change.similarity.filter(|&s| s != u8::MAX), false);
	if change.old_id == change.new_id {
		return Rendered { added: Some(0), removed: Some(0) };
	}
	push_diff_markers(text, change);
	text.push_str(match (change.old_mode, change.new_mode) {
		(Some(_), Some(_)) => "@@ -1 +1 @@\n",
		(None, Some(_)) => "@@ -0,0 +1 @@\n",
		(Some(_), None) => "@@ -1 +0,0 @@\n",
		(None, None) => unreachable!("a change has at least one mode"),
	});
	if change.old_mode.is_some() {
		let _ = writeln!(text, "-Subproject commit {}", change.old_id);
	}
	if change.new_mode.is_some() {
		let _ = writeln!(text, "+Subproject commit {}", change.new_id);
	}
	Rendered { added: change.new_mode.map(|_| 1), removed: change.old_mode.map(|_| 1) }
}

fn append_metadata(out: &mut String, change: &FileChange, similarity: Option<u8>, full_ids: bool) {
	if let Some(similarity) = similarity {
		let _ = writeln!(out, "similarity index {similarity}%");
		out.push_str("rename from ");
		push_path(out, "", &change.old_path, false);
		out.push_str("\nrename to ");
		push_path(out, "", &change.new_path, false);
		out.push('\n');
	}
	match (change.old_mode, change.new_mode) {
		(None, Some(m)) => {
			let _ = writeln!(out, "new file mode {:06o}", m.value());
		},
		(Some(m), None) => {
			let _ = writeln!(out, "deleted file mode {:06o}", m.value());
		},
		(Some(old), Some(new)) if old != new => {
			let _ = writeln!(out, "old mode {:06o}\nnew mode {:06o}", old.value(), new.value());
		},
		_ => {},
	}
	// Binary patches name both blobs in full even when they are equal (a
	// mode-only change). `git apply` rejects a binary patch without that line,
	// and the applier compares it with the blob it is about to replace.
	if change.old_id != change.new_id || full_ids {
		out.push_str("index ");
		push_display_id(out, change.old_id, full_ids);
		out.push_str("..");
		push_display_id(out, change.new_id, full_ids);
		if let (true, Some(mode)) = (change.old_mode == change.new_mode, change.old_mode) {
			let _ = write!(out, " {:06o}", mode.value());
		}
		out.push('\n');
	}
}

fn compute_similarity(prepared: &blob::platform::prepare_diff::Outcome<'_>) -> Option<u8> {
	let Operation::InternalDiff { algorithm } = prepared.operation else {
		return Some(50);
	};
	let input = blob::InternedInput::new(prepared.old.intern_source(), prepared.new.intern_source());
	let diff = blob::Diff::compute(algorithm, &input);
	let removed_bytes = diff
		.hunks()
		.flat_map(|h| &input.before[h.before.start as usize..h.before.end as usize])
		.map(|token| input.interner[*token].len())
		.sum::<usize>();
	let old_len = prepared.old.data.as_slice()?.len();
	let max_len = old_len.max(prepared.new.data.as_slice()?.len());
	Some(
		(old_len.saturating_sub(removed_bytes) * 100)
			.checked_div(max_len)
			.map_or(100, |pct| pct as u8),
	)
}

struct GitHunks<'a> {
	out:      &'a mut String,
	old_data: &'a [u8],
	budget:   Option<RenderBudget>,
	context:  FunctionContext<'a>,
}

impl<'a> GitHunks<'a> {
	fn new(out: &'a mut String, old_data: &'a [u8], budget: Option<RenderBudget>) -> Self {
		Self { out, old_data, budget, context: FunctionContext::default() }
	}

	fn check_budget(&self) -> std::io::Result<()> {
		if let Some(budget) = self.budget
			&& self.out.len() > budget.remaining()
		{
			return Err(std::io::Error::other(BudgetExceeded));
		}
		Ok(())
	}

	/// Single-pass UTF-8 check + pre-conversion budget guard (3x worst case for
	/// invalid bytes becoming U+FFFD) + append without allocating on valid
	/// UTF-8.
	fn push_bytes_budgeted(&mut self, bytes: &[u8]) -> std::io::Result<()> {
		let within = |extra: usize| {
			self
				.budget
				.is_none_or(|b| self.out.len().saturating_add(extra) <= b.remaining())
		};
		if let Ok(text) = std::str::from_utf8(bytes) {
			if !within(text.len()) {
				return Err(std::io::Error::other(BudgetExceeded));
			}
			self.out.push_str(text);
		} else {
			if !within(bytes.len().saturating_mul(3)) {
				return Err(std::io::Error::other(BudgetExceeded));
			}
			self.out.push_str(&String::from_utf8_lossy(bytes));
		}
		Ok(())
	}
}

/// Incremental funcname scanner: hunks arrive ascending, matching git's xemit.
#[derive(Default)]
struct FunctionContext<'a> {
	lines:  usize,
	offset: usize,
	last:   Option<&'a [u8]>,
}

impl<'a> FunctionContext<'a> {
	fn before(&mut self, data: &'a [u8], hunk_start: u32) -> Option<&'a [u8]> {
		let wanted = usize::try_from(hunk_start.saturating_sub(1)).ok()?;
		if wanted < self.lines {
			*self = Self::default();
		}
		while self.lines < wanted && self.offset <= data.len() {
			let rest = &data[self.offset..];
			let len = rest.iter().position(|&b| b == b'\n').unwrap_or(rest.len());
			if let Some(name) = git_funcname(&rest[..len]) {
				self.last = Some(name);
			}
			self.offset += len + 1;
			self.lines += 1;
		}
		self.last
	}
}

/// git's default `def_ff`: starts with ASCII letter, `_`, or `$`; capped to
/// 80 bytes with trailing whitespace trimmed.
fn git_funcname(line: &[u8]) -> Option<&[u8]> {
	let first = *line.first()?;
	if !(first.is_ascii_alphabetic() || first == b'_' || first == b'$') {
		return None;
	}
	let line = &line[..line.len().min(80)];
	let end = line
		.iter()
		.rposition(|b| !matches!(b, b' ' | b'\t' | b'\n' | b'\x0b' | b'\x0c' | b'\r'))
		.map_or(0, |i| i + 1);
	Some(&line[..end])
}

impl unified_diff::ConsumeHunk for GitHunks<'_> {
	type Out = ();

	fn consume_hunk(
		&mut self,
		header: unified_diff::HunkHeader,
		lines: &[(unified_diff::DiffLineKind, &[u8])],
	) -> std::io::Result<()> {
		let (old_s, old_l) = (header.before_hunk_start, header.before_hunk_len);
		let (new_s, new_l) = (header.after_hunk_start, header.after_hunk_len);
		self.out.push_str("@@ -");
		push_range(self.out, zero_start(old_s, old_l), old_l);
		self.out.push_str(" +");
		push_range(self.out, zero_start(new_s, new_l), new_l);
		self.out.push_str(" @@");
		if let Some(function) = self.context.before(self.old_data, old_s) {
			self.out.push(' ');
			self.push_bytes_budgeted(function)?;
		}
		self.out.push('\n');
		self.check_budget()?;
		for &(kind, content) in lines {
			self.out.push(kind.to_prefix());
			self.push_bytes_budgeted(content)?;
			if content.last() != Some(&b'\n') {
				self.out.push_str("\n\\ No newline at end of file\n");
			}
			self.check_budget()?;
		}
		Ok(())
	}

	fn finish(self) {}
}

fn append_binary_body(
	out: &mut String,
	source: &[u8],
	target: &[u8],
	budget: Option<RenderBudget>,
) -> Result<()> {
	let literal = zlib_compress(target)?;
	let delta = if source.is_empty() || target.is_empty() {
		None
	} else {
		git_delta(source, target, literal.len())
			.map(|d| zlib_compress(&d).map(|c| (d.len(), c)))
			.transpose()?
	};
	match delta.filter(|(_, c)| c.len() < literal.len()) {
		Some((size, compressed)) => append_binary_block(out, "delta", size, &compressed, budget),
		None => append_binary_block(out, "literal", target.len(), &literal, budget),
	}
}

fn append_binary_block(
	out: &mut String,
	kind: &str,
	size: usize,
	compressed: &[u8],
	budget: Option<RenderBudget>,
) -> Result<()> {
	let _ = writeln!(out, "{kind} {size}");
	for line in compressed.chunks(52) {
		let len = line.len();
		let count = if len <= 26 {
			b'A' + u8::try_from(len - 1).unwrap_or(0)
		} else {
			b'a' + u8::try_from(len - 27).unwrap_or(0)
		};
		out.push(char::from(count));
		for chunk in line.chunks(4) {
			let mut bytes = [0_u8; 4];
			bytes[..chunk.len()].copy_from_slice(chunk);
			let mut value = u32::from_be_bytes(bytes);
			let mut encoded = [0_u8; 5];
			for byte in encoded.iter_mut().rev() {
				*byte = BASE85[(value % 85) as usize];
				value /= 85;
			}
			out.push_str(std::str::from_utf8(&encoded).map_err(be("git binary patch"))?);
		}
		out.push('\n');
		// Base85 expands compressed bytes (~5/4x), so stop per line once over
		// cap.
		if let Some(budget) = budget
			&& out.len() > budget.remaining()
		{
			return Err(too_large(budget.limit));
		}
	}
	out.push('\n');
	Ok(())
}

#[derive(Clone, Copy)]
struct DeltaEntry {
	offset: usize,
	hash:   u32,
}

fn git_delta(source: &[u8], target: &[u8], max_size: usize) -> Option<Vec<u8>> {
	const WINDOW: usize = 16;
	let table = rabin_table();
	let remove = rabin_remove_table(&table);
	let hash_slice = |s: &[u8]| s.iter().fold(0_u32, |v, &b| rabin_update(v, b, &table));
	let entry_count = source.len().saturating_sub(1) / WINDOW;
	if entry_count == 0 || source.len() > u32::MAX as usize {
		return None;
	}
	let mut bits = 4_u32;
	while (1_usize << bits) < entry_count / 4 {
		bits += 1;
	}
	let bucket_count = 1_usize << bits;
	let mask = bucket_count - 1;
	let mut raw = Vec::<DeltaEntry>::with_capacity(entry_count);
	let mut previous = u32::MAX;
	for block in (1..=entry_count).rev() {
		let end = block * WINDOW;
		let hash = hash_slice(&source[end - WINDOW + 1..=end]);
		if hash == previous {
			if let Some(entry) = raw.last_mut() {
				entry.offset = end;
			}
		} else {
			raw.push(DeltaEntry { offset: end, hash });
			previous = hash;
		}
	}
	let mut buckets = vec![Vec::new(); bucket_count];
	for entry in raw {
		buckets[entry.hash as usize & mask].push(entry);
	}
	for bucket in &mut buckets {
		bucket.sort_unstable_by_key(|entry| entry.offset);
		if bucket.len() > 64 {
			cull_delta_bucket(bucket);
		}
	}

	let mut out = Vec::with_capacity(target.len().min(max_size.saturating_add(64)));
	push_delta_varint(&mut out, source.len());
	push_delta_varint(&mut out, target.len());
	out.push(0);
	let initial = target.len().min(WINDOW);
	out.extend_from_slice(&target[..initial]);
	let (mut insert_count, mut position) = (initial, initial);
	let mut hash = hash_slice(&target[..initial]);
	let (mut match_offset, mut match_size) = (0_usize, 0_usize);
	let finish_insert = |buf: &mut Vec<u8>, count: &mut usize| -> Option<()> {
		let slot = buf.len() - *count - 1;
		buf[slot] = u8::try_from(*count).ok()?;
		*count = 0;
		Some(())
	};

	while position < target.len() {
		if match_size < 4096 {
			let rolled = hash ^ remove[target[position - WINDOW] as usize];
			hash = rabin_update(rolled, target[position], &table);
			for entry in &buckets[hash as usize & mask] {
				if entry.hash != hash {
					continue;
				}
				let available = (source.len() - entry.offset).min(target.len() - position);
				if available <= match_size {
					break;
				}
				let mut length = 0;
				while length < available && source[entry.offset + length] == target[position + length] {
					length += 1;
				}
				if length > match_size {
					(match_size, match_offset) = (length, entry.offset);
					if match_size >= 4096 {
						break;
					}
				}
			}
		}
		if match_size < 4 {
			if insert_count == 0 {
				out.push(0);
			}
			out.push(target[position]);
			position += 1;
			insert_count += 1;
			if insert_count == 0x7f {
				finish_insert(&mut out, &mut insert_count)?;
			}
			match_size = 0;
		} else {
			if insert_count != 0 {
				while match_offset != 0
					&& position != 0
					&& source[match_offset - 1] == target[position - 1]
				{
					match_size += 1;
					match_offset -= 1;
					position -= 1;
					out.pop();
					insert_count -= 1;
					if insert_count == 0 {
						out.pop();
						break;
					}
				}
				if insert_count != 0 {
					finish_insert(&mut out, &mut insert_count)?;
				}
			}
			let leftover = match_size.saturating_sub(0x10000);
			match_size -= leftover;
			push_delta_copy(&mut out, match_offset, match_size);
			position += match_size;
			match_offset += match_size;
			match_size = if match_offset > u32::MAX as usize {
				0
			} else {
				leftover
			};
			if match_size < 4096 && position >= WINDOW {
				hash = hash_slice(&target[position - WINDOW..position]);
			}
		}
		if out.len() > max_size {
			return None;
		}
	}
	if insert_count != 0 {
		finish_insert(&mut out, &mut insert_count)?;
	}
	Some(out)
}

fn rabin_table() -> [u32; 256] {
	const POLYNOMIAL: u32 = 0xab59_b4d1;
	let mut basis = [0_u32; 8];
	basis[0] = POLYNOMIAL;
	for i in 1..basis.len() {
		let prev = basis[i - 1];
		basis[i] = (prev << 1)
			^ if prev & 0x4000_0000 != 0 {
				POLYNOMIAL
			} else {
				0
			};
	}
	let mut table = [0_u32; 256];
	for (value, slot) in table.iter_mut().enumerate() {
		for (bit, b) in basis.iter().enumerate() {
			if value & (1 << bit) != 0 {
				*slot ^= b;
			}
		}
	}
	table
}

fn rabin_remove_table(table: &[u32; 256]) -> [u32; 256] {
	let mut remove = [0_u32; 256];
	for (byte, slot) in remove.iter_mut().enumerate() {
		*slot = (0..15).fold(byte as u32, |v, _| rabin_update(v, 0, table));
	}
	remove
}

const fn rabin_update(value: u32, byte: u8, table: &[u32; 256]) -> u32 {
	(value << 8 | byte as u32) ^ table[(value >> 23) as u8 as usize]
}

fn cull_delta_bucket(bucket: &mut Vec<DeltaEntry>) {
	let original_len = bucket.len();
	let mut kept = Vec::with_capacity(64);
	let (mut acc, mut i) = (0_isize, 0);
	while i < original_len && kept.len() < 64 {
		acc += (original_len - 64) as isize;
		kept.push(bucket[i]);
		i += 1;
		while acc > 0 && i < original_len {
			i += 1;
			acc -= 64;
		}
	}
	*bucket = kept;
}

fn push_delta_varint(out: &mut Vec<u8>, mut value: usize) {
	while value >= 0x80 {
		out.push((value as u8) | 0x80);
		value >>= 7;
	}
	out.push(value as u8);
}

fn push_delta_copy(out: &mut Vec<u8>, offset: usize, size: usize) {
	let mut opcode = 0x80_u8;
	let slot = out.len();
	out.push(0);
	for (count, val, bit_base) in [(4, offset, 1_u8), (2, size, 0x10_u8)] {
		for index in 0..count {
			let byte = ((val >> (index * 8)) & 0xff) as u8;
			if byte != 0 {
				opcode |= bit_base << index;
				out.push(byte);
			}
		}
	}
	out[slot] = opcode;
}

fn zlib_compress(data: &[u8]) -> Result<Vec<u8>> {
	let mut writer =
		gix::zlib::stream::deflate::Write::new(Vec::new(), gix::zlib::Compression::BEST_SPEED);
	writer
		.write_all(data)
		.and_then(|()| writer.flush())
		.map_err(be("git binary patch"))?;
	Ok(writer.into_inner())
}

fn object_bytes(repo: &gix::Repository, id: gix::ObjectId) -> Result<Vec<u8>> {
	if id.is_null() {
		return Ok(Vec::new());
	}
	repo
		.find_object(id)
		.map(|o| o.detach().data)
		.map_err(be("git diff object"))
}

struct NoIndexFile {
	data: Vec<u8>,
	mode: EntryMode,
}

fn read_no_index_file(root: &Path, path: &Path) -> Result<Option<NoIndexFile>> {
	if path == "/dev/null" || path.to_string_lossy().eq_ignore_ascii_case("NUL") {
		return Ok(None);
	}
	let resolved = if path.is_absolute() {
		path.to_owned()
	} else {
		root.join(path)
	};
	let metadata = match std::fs::symlink_metadata(&resolved) {
		Ok(metadata) => metadata,
		Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
		Err(err) => return Err(err.into()),
	};
	let file_type = metadata.file_type();
	let (data, kind) = if file_type.is_symlink() {
		(os_path_bytes(&std::fs::read_link(&resolved)?), EntryKind::Link)
	} else if file_type.is_file() {
		let kind = if is_executable(&metadata) {
			EntryKind::BlobExecutable
		} else {
			EntryKind::Blob
		};
		(std::fs::read(&resolved)?, kind)
	} else {
		let msg = format!("unsupported filesystem entry: {}", resolved.display());
		return Err(Error::backend("git diff --no-index", msg));
	};
	Ok(Some(NoIndexFile { data, mode: kind.into() }))
}

fn write_no_index_blob(
	repo: &gix::Repository,
	file: Option<&NoIndexFile>,
) -> Result<Option<gix::ObjectId>> {
	file
		.map(|f| {
			repo
				.write_blob(&f.data)
				.map(gix::Id::detach)
				.map_err(be("git diff --no-index"))
		})
		.transpose()
}

fn no_index_label(root: &Path, path: &Path) -> String {
	let path = if path.is_absolute() {
		path.strip_prefix(root).unwrap_or(path)
	} else {
		path
	};
	path.to_string_lossy().replace('\\', "/")
}

#[cfg(unix)]
fn is_executable(metadata: &std::fs::Metadata) -> bool {
	use std::os::unix::fs::PermissionsExt;
	metadata.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
#[allow(clippy::missing_const_for_fn, reason = "matches non-const unix signature")]
fn is_executable(_metadata: &std::fs::Metadata) -> bool {
	false
}

#[cfg(unix)]
fn os_path_bytes(path: &Path) -> Vec<u8> {
	use std::os::unix::ffi::OsStrExt;
	path.as_os_str().as_bytes().to_vec()
}

#[cfg(not(unix))]
fn os_path_bytes(path: &Path) -> Vec<u8> {
	path.to_string_lossy().into_owned().into_bytes()
}

fn make_pathspec<'repo>(
	repo: &'repo gix::Repository,
	files: &[String],
	worktree: bool,
) -> Result<Option<gix::Pathspec<'repo>>> {
	if files.is_empty() {
		return Ok(None);
	}
	let index = load_index_or_empty(repo, "git diff pathspec")?;
	let source = if worktree {
		gix::worktree::stack::state::attributes::Source::WorktreeThenIdMapping
	} else {
		gix::worktree::stack::state::attributes::Source::IdMapping
	};
	repo
		.pathspec(false, bstring_patterns(files), worktree, &index, source)
		.map(Some)
		.map_err(be("git diff pathspec"))
}

fn bstring_patterns(files: &[String]) -> Vec<BString> {
	files
		.iter()
		.map(|path| BString::from(path.as_bytes()))
		.collect()
}

fn index_mode(mode: gix::index::entry::Mode) -> Result<Option<EntryMode>> {
	mode
		.to_tree_entry_mode()
		.map(Some)
		.ok_or_else(|| Error::backend("git diff", "invalid index entry mode"))
}

fn path_string(path: &BStr) -> String {
	String::from_utf8_lossy(path).into_owned()
}

fn push_display_id(out: &mut String, id: gix::ObjectId, full: bool) {
	if id.is_null() {
		out.extend(std::iter::repeat_n('0', if full { id.kind().len_in_hex() } else { 7 }));
	} else if full {
		let _ = write!(out, "{id}");
	} else {
		let hex = id.to_string();
		out.push_str(&hex[..hex.len().min(7)]);
	}
}

const fn zero_start(start: u32, len: u32) -> u32 {
	if len == 0 {
		start.saturating_sub(1)
	} else {
		start
	}
}

fn push_range(out: &mut String, start: u32, len: u32) {
	let mut buf = NumBuffer::new();
	out.push_str(start.format_into(&mut buf));
	if len != 1 {
		out.push(',');
		out.push_str(len.format_into(&mut buf));
	}
}

fn push_diff_header(out: &mut String, old_path: &str, new_path: &str) {
	// Spaces stay verbatim when `split_unquoted_paths` recovers both paths;
	// ambiguous or corrupting paths are C-quoted.
	let force_quote = if old_path.contains(' ') || new_path.contains(' ') {
		let verbatim = format!("a/{old_path} b/{new_path}");
		!split_unquoted_paths(&verbatim).is_some_and(|(old, new)| old == old_path && new == new_path)
	} else {
		false
	};
	out.push_str("diff --git ");
	push_path(out, "a/", old_path, force_quote);
	out.push(' ');
	push_path(out, "b/", new_path, force_quote);
	out.push('\n');
}

fn push_path(out: &mut String, prefix: &str, path: &str, force_quote: bool) {
	if force_quote || path_needs_quoting(path) {
		write_quoted_path(out, prefix, path);
	} else {
		out.push_str(prefix);
		out.push_str(path);
	}
}

fn push_side(out: &mut String, present: bool, prefix: &str, path: &str) {
	if present {
		push_path(out, prefix, path, false);
	} else {
		out.push_str("/dev/null");
	}
}

fn push_diff_markers(out: &mut String, change: &FileChange) {
	out.push_str("--- ");
	push_side(out, change.old_mode.is_some(), "a/", &change.old_path);
	out.push_str("\n+++ ");
	push_side(out, change.new_mode.is_some(), "b/", &change.new_path);
	out.push('\n');
}

fn sort_changes(changes: &mut [FileChange]) {
	changes.sort_unstable_by(|l, r| {
		l.new_path
			.as_bytes()
			.cmp(r.new_path.as_bytes())
			.then_with(|| l.old_path.as_bytes().cmp(r.old_path.as_bytes()))
	});
}

#[cfg(test)]
mod tests {
	use std::{fs, path::Path, process::Command};

	use tempfile::TempDir;

	use super::*;
	use crate::types::ApplyOptions;

	// Diff oracles pass `--no-ext-diff`: a developer's `diff.external` (e.g.
	// difftastic) would otherwise replace git's patch with its own output.
	fn git(dir: &Path, args: &[&str]) -> String {
		let output = Command::new("git")
			.args(args)
			.current_dir(dir)
			.output()
			.unwrap_or_else(|err| panic!("run git {args:?}: {err}"));
		assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
		String::from_utf8(output.stdout).expect("git output is UTF-8")
	}
	#[cfg(unix)]
	fn git_diff(dir: &Path, args: &[&str]) -> String {
		let output = Command::new("git")
			.args(args)
			.current_dir(dir)
			.output()
			.unwrap_or_else(|err| panic!("run git {args:?}: {err}"));
		assert_eq!(
			output.status.code(),
			Some(1),
			"git {args:?}: {}",
			String::from_utf8_lossy(&output.stderr)
		);
		String::from_utf8(output.stdout).expect("git output is UTF-8")
	}

	fn fixture() -> TempDir {
		let dir = tempfile::tempdir().expect("tempdir");
		git(dir.path(), &["init", "-q"]);
		git(dir.path(), &["config", "user.name", "Diff Test"]);
		git(dir.path(), &["config", "user.email", "diff@example.com"]);
		fs::write(dir.path().join("file.txt"), "one\ntwo\nthree\nfour\nfive\nsix\nseven\n")
			.expect("write");
		fs::write(dir.path().join("delete.txt"), "delete\n").expect("write");
		git(dir.path(), &["add", "."]);
		git(dir.path(), &["commit", "-qm", "initial"]);
		dir
	}

	fn reftable_fixture() -> Option<TempDir> {
		let dir = tempfile::tempdir().expect("tempdir");
		let output = Command::new("git")
			.args(["init", "-q", "-b", "main", "--ref-format=reftable"])
			.current_dir(dir.path())
			.output()
			.expect("run git init");
		if !output.status.success() && String::from_utf8_lossy(&output.stderr).contains("ref-format")
		{
			eprintln!("skipping reftable coverage: git does not support --ref-format");
			return None;
		}
		assert!(output.status.success(), "git init: {}", String::from_utf8_lossy(&output.stderr));
		git(dir.path(), &["config", "user.name", "Diff Test"]);
		git(dir.path(), &["config", "user.email", "diff@example.com"]);
		assert_eq!(git(dir.path(), &["rev-parse", "--show-ref-format"]).trim(), "reftable");
		Some(dir)
	}

	#[test]
	fn reftable_review_diffs_cover_worktree_branch_and_commit() {
		let Some(dir) = reftable_fixture() else {
			return;
		};
		let root = dir.path();
		fs::write(root.join("tracked.txt"), "original\n").expect("write");
		git(root, &["add", "tracked.txt"]);
		git(root, &["commit", "-qm", "initial"]);
		git(root, &["branch", "base"]);
		fs::write(root.join("feature.txt"), "feature\n").expect("write");
		git(root, &["add", "feature.txt"]);
		git(root, &["commit", "-qm", "feature"]);
		fs::write(root.join("tracked.txt"), "modified\n").expect("edit");
		fs::write(root.join("staged.txt"), "staged\n").expect("write");
		git(root, &["add", "staged.txt"]);

		let repo = std::sync::Arc::new(GitRepo::require(root).expect("discover reftable"));
		assert!(repo.is_reftable());
		let vcs = crate::Repo::Git(repo.clone());
		assert_eq!(
			vcs.uncommitted_diff(&[]).expect("uncommitted review"),
			git(root, &["diff", "--no-ext-diff", "--no-textconv", "HEAD"])
		);
		assert_eq!(
			repo
				.diff_text(&DiffOptions {
					base: Some("base".into()),
					head: Some("main".into()),
					..DiffOptions::default()
				})
				.expect("branch review"),
			git(root, &["diff", "--no-ext-diff", "base", "main"])
		);
		let commit = repo.show_commit("HEAD", None).expect("commit review");
		let text = String::from_utf8(commit.bytes).expect("UTF-8 commit");
		assert!(!commit.truncated);
		assert!(text.contains("diff --git a/feature.txt b/feature.txt"), "{text}");
		assert!(text.contains("+feature"), "{text}");
	}

	#[test]
	fn reftable_unborn_diff_and_limits_never_return_partial_patches() {
		let Some(dir) = reftable_fixture() else {
			return;
		};
		let root = dir.path();
		fs::write(root.join("new.txt"), "new\n").expect("write");
		git(root, &["add", "new.txt"]);
		let repo = std::sync::Arc::new(GitRepo::require(root).expect("discover reftable"));
		let vcs = crate::Repo::Git(repo.clone());
		assert_eq!(
			vcs.uncommitted_diff(&[])
				.expect("unborn review")
				.trim_start_matches('\n'),
			git(root, &["diff", "--no-ext-diff", "--cached"])
		);
		assert!(matches!(
			repo.diff_text(&DiffOptions {
				cached: true,
				max_bytes: Some(8),
				..DiffOptions::default()
			}),
			Err(Error::OutputTooLarge { operation: "diffText", limit: 8 })
		));
		git(root, &["commit", "-qm", "initial"]);
		let shown = repo
			.show_commit("HEAD", Some(8))
			.expect("bounded commit review");
		assert!(shown.truncated);
		assert_eq!(shown.bytes.len(), 8);
	}

	#[test]
	fn diff_matches_git_for_worktree_text() {
		let dir = fixture();
		fs::write(dir.path().join("file.txt"), "one\nchanged\nthree\n").expect("write");
		fs::remove_file(dir.path().join("delete.txt")).expect("delete");
		let repo = GitRepo::discover(dir.path())
			.expect("discover")
			.expect("repository");
		let actual = repo.diff_text(&DiffOptions::default()).expect("diff");
		let expected = git(dir.path(), &["diff", "--no-ext-diff"]);
		assert_eq!(actual, expected);
		assert_eq!(
			repo.changed_files(&DiffOptions::default()).expect("names"),
			git(dir.path(), &["diff", "--no-ext-diff", "--name-only"])
				.lines()
				.map(str::to_owned)
				.collect::<Vec<_>>()
		);
		let expected_numstat = git(dir.path(), &["diff", "--no-ext-diff", "--numstat"])
			.lines()
			.map(|line| {
				let mut fields = line.split('\t');
				NumstatEntry {
					added:   fields.next().and_then(|value| value.parse().ok()),
					removed: fields.next().and_then(|value| value.parse().ok()),
					path:    fields.next().unwrap_or_default().to_owned(),
				}
			})
			.collect::<Vec<_>>();
		assert_eq!(repo.numstat(&DiffOptions::default()).expect("numstat"), expected_numstat);
		fs::write(dir.path().join("intent.txt"), "intent\n").expect("write intent");
		git(dir.path(), &["add", "-N", "intent.txt"]);
		assert_eq!(
			repo
				.diff_text(&DiffOptions::default())
				.expect("intent-to-add diff"),
			git(dir.path(), &["diff", "--no-ext-diff"])
		);
	}

	#[test]
	fn status_reads_observe_same_tick_stage_on_reused_handle() {
		let dir = fixture();
		fs::write(dir.path().join("file.txt"), "changed\n").expect("edit tracked");
		fs::write(dir.path().join("new.txt"), "new\n").expect("write untracked");
		let repo = GitRepo::discover(dir.path())
			.expect("discover")
			.expect("repository");

		// Populate gix's shared index snapshot through status-backed diff before
		// staging, then force the write back onto the same mtime tick.
		crate::git::pin_index_mtime(&repo);
		assert!(
			!repo
				.diff_text(&DiffOptions::default())
				.expect("initial diff")
				.is_empty()
		);
		repo
			.stage_files(&["file.txt".into(), "new.txt".into()])
			.expect("stage files");
		crate::git::pin_index_mtime(&repo);

		assert_eq!(
			repo
				.diff_text(&DiffOptions::default())
				.expect("worktree diff"),
			git(dir.path(), &["diff", "--no-ext-diff"])
		);
		assert_eq!(
			repo
				.status_porcelain(&crate::types::StatusOptions::default())
				.expect("status"),
			git(dir.path(), &["status", "--porcelain"])
		);
		assert_eq!(repo.status_summary().expect("summary"), crate::types::StatusSummary {
			staged:    2,
			unstaged:  0,
			untracked: 0,
		});
		assert_eq!(repo.ls_files(true, true).expect("untracked files"), Vec::<String>::new());

		repo
			.commit_create("stage all", &crate::types::CommitOptions::default())
			.expect("commit staged files");
		assert!(!repo.is_dirty().expect("clean after commit"));
		assert_eq!(
			repo
				.status_porcelain(&crate::types::StatusOptions::default())
				.expect("clean status"),
			""
		);
	}

	#[test]
	fn cached_rename_add_and_path_filters_match_git() {
		let dir = fixture();
		git(dir.path(), &["mv", "file.txt", "renamed.txt"]);
		fs::write(dir.path().join("renamed.txt"), "one\ntwo\nchanged\nfour\nfive\nsix\nseven\n")
			.expect("modify rename");
		fs::write(dir.path().join("added.txt"), "new\n").expect("write");
		git(dir.path(), &["add", "."]);
		let repo = GitRepo::discover(dir.path())
			.expect("discover")
			.expect("repository");
		let options = DiffOptions { cached: true, ..DiffOptions::default() };
		assert_eq!(
			repo.diff_text(&options).expect("diff"),
			git(dir.path(), &["diff", "--no-ext-diff", "--cached"])
		);
		let filtered = DiffOptions { files: vec!["added.txt".into()], ..options };
		assert_eq!(
			repo.diff_text(&filtered).expect("filtered diff"),
			git(dir.path(), &["diff", "--no-ext-diff", "--cached", "--", "added.txt"])
		);
	}

	#[test]
	fn gitlink_patch_matches_git_and_preserves_commit_ids() {
		let dir = fixture();
		let old = git(dir.path(), &["rev-parse", "HEAD"]).trim().to_owned();
		let new = "b".repeat(40); // Valid gitlink, absent from the root object database.
		git(dir.path(), &["update-index", "--add", "--cacheinfo", &format!("160000,{old},module")]);
		git(dir.path(), &["commit", "-qm", "add gitlink"]);
		git(dir.path(), &["update-index", "--add", "--cacheinfo", &format!("160000,{new},module")]);
		let repo = GitRepo::discover(dir.path())
			.expect("discover")
			.expect("repository");
		let patch = git(dir.path(), &["diff", "--no-ext-diff", "--cached"]);
		assert_eq!(
			repo
				.diff_text(&DiffOptions { cached: true, ..DiffOptions::default() })
				.expect("staged gitlink"),
			patch
		);
		git(dir.path(), &["update-index", "--add", "--cacheinfo", &format!("160000,{old},module")]);
		repo
			.apply_patch(&patch, &ApplyOptions { cached: true, ..ApplyOptions::default() })
			.expect("apply gitlink without its commit object in the root repo");
		assert!(git(dir.path(), &["ls-files", "--stage", "module"]).contains(&new));
		git(dir.path(), &["commit", "-qm", "update gitlink"]);
		assert_eq!(
			repo
				.diff_tree("HEAD^", "HEAD", true)
				.expect("committed gitlink"),
			git(dir.path(), &["diff-tree", "-r", "-p", "HEAD^", "HEAD"])
		);
	}

	#[test]
	fn gitlink_pure_rename_matches_git_without_synthetic_hunk() {
		let dir = fixture();
		let head = git(dir.path(), &["rev-parse", "HEAD"]).trim().to_owned();
		git(dir.path(), &["update-index", "--add", "--cacheinfo", &format!("160000,{head},module")]);
		git(dir.path(), &["commit", "-qm", "add gitlink"]);
		git(dir.path(), &["update-index", "--force-remove", "module"]);
		git(dir.path(), &["update-index", "--add", "--cacheinfo", &format!("160000,{head},moved")]);
		let repo = GitRepo::discover(dir.path())
			.expect("discover")
			.expect("repository");
		let options = DiffOptions { cached: true, ..DiffOptions::default() };
		assert_eq!(
			repo.diff_text(&options).expect("renamed gitlink"),
			git(dir.path(), &["diff", "--no-ext-diff", "--cached", "-M"])
		);
		assert_eq!(repo.numstat(&options).expect("numstat"), vec![NumstatEntry {
			path:    "moved".to_owned(),
			added:   Some(0),
			removed: Some(0),
		}]);
	}

	#[test]
	fn context_and_two_revision_tree_diff_match_git() {
		let dir = fixture();
		fs::write(dir.path().join("file.txt"), "one\ntwo\nthree\nchanged\nfive\nsix\nseven\n")
			.expect("write");
		fs::create_dir_all(dir.path().join("src")).expect("create nested directory");
		fs::write(dir.path().join("src/new.py"), "nested\n").expect("write nested file");
		git(dir.path(), &["add", "."]);
		git(dir.path(), &["commit", "-qm", "second"]);
		let repo = GitRepo::discover(dir.path())
			.expect("discover")
			.expect("repository");
		let options = DiffOptions {
			base: Some("HEAD^".into()),
			head: Some("HEAD".into()),
			context: Some(1),
			..DiffOptions::default()
		};
		assert_eq!(
			repo.diff_text(&options).expect("diff"),
			git(dir.path(), &["diff", "--no-ext-diff", "-U1", "HEAD^", "HEAD"])
		);
		assert_eq!(
			repo.diff_tree("HEAD^", "HEAD", false).expect("diff-tree"),
			git(dir.path(), &["diff-tree", "-r", "-p", "HEAD^", "HEAD"])
		);
		assert_eq!(
			repo.show_commit("HEAD", None).expect("show").bytes,
			git(dir.path(), &["show", "HEAD"]).into_bytes()
		);
		fs::write(dir.path().join("file.txt"), "one\ntwo\nthree\nchanged\nfive\nworktree\nseven\n")
			.expect("modify worktree");
		let base_only = DiffOptions { base: Some("HEAD^".into()), ..DiffOptions::default() };
		assert_eq!(
			repo.diff_text(&base_only).expect("base diff"),
			git(dir.path(), &["diff", "--no-ext-diff", "HEAD^"])
		);
	}

	#[test]
	fn hunk_function_context_matches_git() {
		// One hunk per section: git names each with the last earlier line that
		// starts with a letter, `_` or `$`, cut to 80 bytes with trailing
		// whitespace trimmed. `#`, `{`, `//`, `}` and indented lines never
		// qualify, and a hunk with no new candidate reuses the previous one.
		let dir = fixture();
		let long = format!("long_{}()", "x".repeat(90));
		let headers = [
			long.as_str(),
			"#include <stdio.h>",
			"{",
			"// comment",
			"$dollar \t",
			"_under",
			"}",
			"  indented",
		];
		let section = |index: usize, header: &str, changed: bool| {
			let mut text = format!("{header}\n");
			for row in 0..10 {
				let body = if changed && row == 5 {
					"edited"
				} else {
					"body"
				};
				writeln!(text, "    {body} {index} {row}").expect("write to String");
			}
			text
		};
		let render = |changed: bool| -> String {
			headers
				.iter()
				.enumerate()
				.map(|(index, header)| section(index, header, changed))
				.collect()
		};
		fs::write(dir.path().join("funcs.txt"), render(false)).expect("write");
		git(dir.path(), &["add", "funcs.txt"]);
		git(dir.path(), &["commit", "-qm", "funcs"]);
		fs::write(dir.path().join("funcs.txt"), render(true)).expect("modify");
		let repo = GitRepo::discover(dir.path())
			.expect("discover")
			.expect("repository");
		let expected = git(dir.path(), &["diff", "--no-ext-diff"]);
		assert!(expected.contains(" @@ $dollar\n"), "{expected}");
		assert_eq!(repo.diff_text(&DiffOptions::default()).expect("diff"), expected);
	}

	#[test]
	fn binary_and_missing_newline_match_git() {
		let dir = fixture();
		fs::write(dir.path().join("binary.dat"), [0, 1, 2, 3, 4, 5]).expect("write binary");
		let mut state = 1_u32;
		let mut large = (0..8192)
			.map(|_| {
				state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
				(state >> 24) as u8
			})
			.collect::<Vec<_>>();
		fs::write(dir.path().join("large.dat"), &large).expect("write large binary");
		fs::write(dir.path().join("nonewline.txt"), "old").expect("write text");
		git(dir.path(), &["add", "."]);
		git(dir.path(), &["commit", "-qm", "binary base"]);
		fs::write(dir.path().join("binary.dat"), [0, 1, 9, 3, 4, 5]).expect("modify binary");
		large[4000..4010].fill(42);
		fs::write(dir.path().join("large.dat"), &large).expect("modify large binary");
		fs::write(dir.path().join("nonewline.txt"), "new").expect("modify text");
		let repo = GitRepo::discover(dir.path())
			.expect("discover")
			.expect("repository");
		assert_eq!(
			repo.diff_text(&DiffOptions::default()).expect("diff"),
			git(dir.path(), &["diff", "--no-ext-diff"])
		);
		let binary = DiffOptions { binary: true, ..DiffOptions::default() };
		assert_eq!(
			repo.diff_text(&binary).expect("binary diff"),
			git(dir.path(), &["diff", "--no-ext-diff", "--binary"])
		);
		let stats = repo.numstat(&DiffOptions::default()).expect("numstat");
		assert!(stats.iter().any(|entry| entry.path == "binary.dat"
			&& entry.added.is_none()
			&& entry.removed.is_none()));
		fs::write(dir.path().join("new-binary.dat"), [0, 7, 8, 9]).expect("add binary");
		git(dir.path(), &["add", "new-binary.dat"]);
		git(dir.path(), &["rm", "-fq", "binary.dat"]);
		let cached_binary = DiffOptions { cached: true, binary: true, ..DiffOptions::default() };
		assert_eq!(
			repo.diff_text(&cached_binary).expect("cached binary diff"),
			git(dir.path(), &["diff", "--no-ext-diff", "--cached", "--binary"])
		);
	}

	// Regression: an isolated-task baseline once rendered the whole
	// index-vs-HEAD patch before anyone looked at its size; on a 15-way jj
	// conflict exported to git that was ~1.7M blobs and grew the process to
	// 141 GB. A cap one byte under the patch must surface as
	// `OutputTooLarge`; a cap equal to it must return the same bytes as an
	// uncapped render.
	#[test]
	fn max_bytes_rejects_oversized_patch_and_passes_one_within_cap() {
		let dir = fixture();
		fs::write(dir.path().join("file.txt"), "one\nchanged\nthree\n").expect("write");
		fs::remove_file(dir.path().join("delete.txt")).expect("delete");
		let repo = GitRepo::discover(dir.path())
			.expect("discover")
			.expect("repository");
		let full = repo.diff_text(&DiffOptions::default()).expect("diff");

		let roomy = DiffOptions { max_bytes: Some(full.len()), ..DiffOptions::default() };
		assert_eq!(repo.diff_text(&roomy).expect("diff within cap"), full);

		let tight = DiffOptions { max_bytes: Some(full.len() - 1), ..DiffOptions::default() };
		let err = repo.diff_text(&tight).unwrap_err();
		assert_eq!(err.kind(), "OutputTooLarge");
		assert!(
			matches!(err, Error::OutputTooLarge { operation: "diffText", limit } if limit == full.len() - 1),
			"{err:?}"
		);
	}

	// The cap bounds memory, not just output: rendering loads both sides of a
	// change, so one file larger than the cap must be refused from its object
	// header even when its rendered diff would be a few lines.
	#[test]
	fn max_bytes_refuses_a_change_whose_inputs_exceed_the_cap_before_rendering() {
		let dir = fixture();
		let body = "0123456789abcdef\n".repeat(256);
		fs::write(dir.path().join("big.txt"), &body).expect("write big");
		git(dir.path(), &["add", "big.txt"]);
		git(dir.path(), &["commit", "-qm", "big"]);
		fs::write(dir.path().join("big.txt"), format!("{body}tail\n")).expect("modify big");
		let repo = GitRepo::discover(dir.path())
			.expect("discover")
			.expect("repository");
		let rendered = repo.diff_text(&DiffOptions::default()).expect("diff");
		assert!(rendered.len() < 1024, "one-line change renders small: {}", rendered.len());

		let capped = DiffOptions { max_bytes: Some(1024), ..DiffOptions::default() };
		let err = repo.diff_text(&capped).unwrap_err();
		assert!(matches!(err, Error::OutputTooLarge { limit: 1024, .. }), "{err:?}");

		let roomy =
			DiffOptions { max_bytes: Some(2 * body.len() + rendered.len()), ..DiffOptions::default() };
		assert_eq!(repo.diff_text(&roomy).expect("diff within cap"), rendered);
	}

	// Regression for the P1 gap: the byte cap used to be checked only after a
	// whole change was built, so one oversized hunk could still allocate far
	// past the budget before `render_changes` ever looked. The hunk writer
	// must stop mid-hunk once its own growth crosses what remains of the cap.
	#[test]
	fn hunk_writer_stops_within_budget_instead_of_finishing_the_hunk() {
		use gix::diff::blob::unified_diff::{ConsumeHunk, DiffLineKind, HunkHeader};

		let mut out = String::new();
		let lines: Vec<(DiffLineKind, &[u8])> = (0..10_000)
			.map(|_| (DiffLineKind::Add, b"x\n".as_slice()))
			.collect();
		let full_len: usize = lines.iter().map(|(_, content)| content.len()).sum();
		let budget = Some(RenderBudget { limit: 100, already: 0 });
		let mut sink = GitHunks::new(&mut out, b"", budget);
		let header = HunkHeader {
			before_hunk_start: 1,
			before_hunk_len:   0,
			after_hunk_start:  1,
			after_hunk_len:    10_000,
		};
		let err = sink.consume_hunk(header, &lines).unwrap_err();
		assert!(
			err.get_ref()
				.is_some_and(|inner| inner.downcast_ref::<BudgetExceeded>().is_some()),
			"{err:?}"
		);
		assert!(
			out.len() < full_len / 10,
			"hunk writer kept writing past the budget: wrote {} of a possible {full_len} bytes",
			out.len()
		);
	}

	// Regression: a single line with no embedded newline (a real shape — a
	// file with pathological non-NUL, non-UTF8 content and no line breaks)
	// used to be converted with `String::from_utf8_lossy` and appended
	// wholesale before the per-line budget check ran. `from_utf8_lossy`
	// replaces each maximal invalid subsequence with one 3-byte U+FFFD, so a
	// run of invalid bytes can expand up to 3x; the check must happen before
	// the (potentially huge) lossy conversion, not after.
	#[test]
	fn hunk_writer_bounds_a_single_line_of_invalid_utf8_before_converting_it() {
		use gix::diff::blob::unified_diff::{ConsumeHunk, DiffLineKind, HunkHeader};

		let mut out = String::new();
		// Every byte is its own maximal invalid subsequence (0x80 is a bare
		// continuation byte, invalid as a sequence start), so lossy
		// conversion expands this 3x: 1,000,000 bytes -> 3,000,000 bytes.
		let invalid_line = vec![0x80_u8; 1_000_000];
		let lines: Vec<(DiffLineKind, &[u8])> = vec![(DiffLineKind::Add, invalid_line.as_slice())];
		let budget = Some(RenderBudget { limit: 100, already: 0 });
		let mut sink = GitHunks::new(&mut out, b"", budget);
		let header = HunkHeader {
			before_hunk_start: 1,
			before_hunk_len:   0,
			after_hunk_start:  1,
			after_hunk_len:    1,
		};
		let err = sink.consume_hunk(header, &lines).unwrap_err();
		assert!(
			err.get_ref()
				.is_some_and(|inner| inner.downcast_ref::<BudgetExceeded>().is_some()),
			"{err:?}"
		);
		assert!(
			out.len() < invalid_line.len() / 10,
			"hunk writer converted the oversized invalid-UTF8 line before checking the budget: wrote \
			 {} bytes for a {}-byte input",
			out.len(),
			invalid_line.len()
		);
	}

	// The function-context line is lossy-converted onto the header, so a tight
	// `max_bytes` must refuse it before converting. git's 80-byte funcname cap
	// bounds the conversion itself; the line still needs a qualifying (ASCII
	// letter) first byte to be picked at all.
	#[test]
	fn hunk_writer_bounds_the_function_context_line_before_converting_it() {
		use gix::diff::blob::unified_diff::{ConsumeHunk, DiffLineKind, HunkHeader};

		let mut old_data = vec![b'A'];
		old_data.extend(std::iter::repeat_n(0x80_u8, 1_000_000));
		old_data.extend_from_slice(b"\nunchanged\n");
		let lines: Vec<(DiffLineKind, &[u8])> = vec![(DiffLineKind::Add, b"x\n".as_slice())];
		// `before_hunk_start: 2` makes the function context the first line of
		// `old_data`: `A` followed by 79 invalid bytes after the cap, 240 bytes
		// once each becomes U+FFFD.
		let header = HunkHeader {
			before_hunk_start: 2,
			before_hunk_len:   0,
			after_hunk_start:  1,
			after_hunk_len:    1,
		};

		let mut out = String::new();
		let mut sink =
			GitHunks::new(&mut out, &old_data, Some(RenderBudget { limit: 100, already: 0 }));
		let err = sink.consume_hunk(header, &lines).unwrap_err();
		assert!(
			err.get_ref()
				.is_some_and(|inner| inner.downcast_ref::<BudgetExceeded>().is_some()),
			"{err:?}"
		);
		assert!(out.len() <= 100, "wrote {} bytes past a 100-byte budget: {out:?}", out.len());

		let mut out = String::new();
		let mut sink =
			GitHunks::new(&mut out, &old_data, Some(RenderBudget { limit: 1_000, already: 0 }));
		sink
			.consume_hunk(header, &lines)
			.expect("capped context fits");
		assert_eq!(out, format!("@@ -1,0 +1 @@ A{}\n+x\n", "\u{FFFD}".repeat(79)));
	}

	// Regression for the P1 gap: base85-encoding a binary body can expand well
	// past a tiny remaining budget even though the input itself fit under it;
	// the block writer must stop once its own growth crosses the cap rather
	// than encoding the whole payload first.
	#[test]
	fn binary_block_writer_stops_within_budget_instead_of_finishing_the_block() {
		let mut out = String::new();
		let compressed = vec![0xab_u8; 100_000];
		let budget = Some(RenderBudget { limit: 200, already: 0 });
		let err = append_binary_block(&mut out, "literal", compressed.len(), &compressed, budget)
			.unwrap_err();
		assert!(
			matches!(err, Error::OutputTooLarge { operation: "diffText", limit: 200 }),
			"{err:?}"
		);
		assert!(
			out.len() < compressed.len() / 10,
			"binary writer kept encoding past the budget: wrote {} of a possible {} bytes",
			out.len(),
			compressed.len()
		);
	}

	#[cfg(unix)]
	#[test]
	fn no_index_text_binary_executable_and_symlink_match_git() {
		use std::os::unix::fs::{PermissionsExt, symlink};

		let dir = fixture();
		fs::write(dir.path().join("untracked.txt"), "untracked\n").expect("write text");
		fs::write(dir.path().join("untracked.dat"), [0, 1, 2, 3, 4]).expect("write binary");
		fs::write(dir.path().join("executable"), "#!/bin/sh\nexit 0\n").expect("write executable");
		let mut permissions = fs::metadata(dir.path().join("executable"))
			.expect("metadata")
			.permissions();
		permissions.set_mode(0o755);
		fs::set_permissions(dir.path().join("executable"), permissions).expect("chmod");
		symlink("untracked.txt", dir.path().join("link")).expect("symlink");
		let repo = GitRepo::discover(dir.path())
			.expect("discover")
			.expect("repository");
		for path in ["untracked.txt", "untracked.dat", "executable", "link"] {
			assert_eq!(
				repo
					.diff_no_index(Path::new("/dev/null"), Path::new(path), true)
					.expect("no-index diff"),
				git_diff(dir.path(), &[
					"diff",
					"--no-ext-diff",
					"--no-index",
					"--binary",
					"/dev/null",
					path
				])
			);
		}
	}

	#[test]
	fn binary_patch_carries_non_utf8_text_byte_exact() {
		let dir = fixture();
		let latin1: &[u8] = b"caf\xe9\nna\xefve\n";
		fs::write(dir.path().join("file.txt"), latin1).expect("write tracked");
		fs::write(dir.path().join("new.txt"), latin1).expect("write untracked");
		let repo = GitRepo::discover(dir.path())
			.expect("discover")
			.expect("repository");
		let tracked = repo
			.diff_text(&DiffOptions {
				files: vec!["file.txt".to_owned()],
				binary: true,
				..DiffOptions::default()
			})
			.expect("diff");
		let untracked = repo
			.diff_no_index(Path::new("/dev/null"), Path::new("new.txt"), true)
			.expect("no-index diff");
		assert!(tracked.contains("GIT binary patch\n"), "{tracked}");
		assert!(untracked.contains("GIT binary patch\n"), "{untracked}");
		repo
			.apply_patch(&format!("{tracked}{untracked}"), &ApplyOptions {
				cached: true,
				..ApplyOptions::default()
			})
			.expect("apply");
		let blob = git(dir.path(), &["hash-object", "file.txt"]);
		assert_eq!(git(dir.path(), &["rev-parse", ":file.txt"]), blob);
		assert_eq!(git(dir.path(), &["rev-parse", ":new.txt"]), blob);
	}

	#[cfg(unix)]
	#[test]
	fn mode_change_and_crlf_match_git() {
		use std::os::unix::fs::PermissionsExt;

		let dir = fixture();
		fs::write(dir.path().join("crlf.txt"), b"one\r\ntwo\r\n").expect("write CRLF");
		git(dir.path(), &["add", "."]);
		git(dir.path(), &["commit", "-qm", "crlf"]);
		fs::write(dir.path().join("crlf.txt"), b"one\r\nchanged\r\n").expect("modify CRLF");
		let path = dir.path().join("file.txt");
		let mut permissions = fs::metadata(&path).expect("metadata").permissions();
		permissions.set_mode(0o755);
		fs::set_permissions(path, permissions).expect("chmod");
		let repo = GitRepo::discover(dir.path())
			.expect("discover")
			.expect("repository");
		assert_eq!(
			repo.diff_text(&DiffOptions::default()).expect("diff"),
			git(dir.path(), &["diff", "--no-ext-diff"])
		);
	}
}
