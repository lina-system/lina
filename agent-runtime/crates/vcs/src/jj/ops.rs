//! jj-lib-backed operations on [`JjWorkspace`](super::JjWorkspace):
//! working-copy label, status summary, and git-format diffs.

use std::{
	collections::{BTreeMap, BTreeSet, BinaryHeap},
	io::Write as _,
	path::PathBuf,
	sync::Arc,
};

use futures::{StreamExt as _, TryStreamExt as _};
use jj_lib::{
	backend::{CommitId, MergedTreeValue},
	commit::Commit,
	config::{ConfigSource, StackedConfig},
	conflicts::{ConflictMarkerStyle, ConflictMaterializeOptions, materialize_tree_value},
	copies::CopyRecords,
	default_backend_factories::{default_backend_factories, default_working_copy_factories},
	diff_presentation::{
		LineCompareMode,
		unified::{DiffLineType, GitDiffPart, git_diff_part, unified_diff_hunks},
	},
	gitignore::GitIgnoreFile,
	matchers::{EverythingMatcher, NothingMatcher},
	merge::Diff,
	merged_tree::MergedTree,
	object_id::{HexPrefix, ObjectId as _, PrefixResolution},
	repo::{ReadonlyRepo, Repo},
	repo_path::{RepoPath, RepoPathBuf},
	settings::UserSettings,
	working_copy::{SnapshotOptions, WorkingCopyFreshness},
	workspace::{DefaultWorkspaceLoaderFactory, Workspace, WorkspaceLoaderFactory as _},
};

use super::JjWorkspace;
use crate::{
	error::{Error, Result, be},
	git::path_matches,
	types::{CommitAuthor, CommitDetails, NumstatEntry, StatusOptions, StatusSummary},
};

const DIFF_CONTEXT: usize = 3;

#[derive(Debug)]
struct TreeChange {
	before_path:    RepoPathBuf,
	after_path:     RepoPathBuf,
	before:         MergedTreeValue,
	after:          MergedTreeValue,
	copy_operation: Option<&'static str>,
}

struct WcDiff {
	repo:    Arc<ReadonlyRepo>,
	before:  MergedTree,
	after:   MergedTree,
	changes: Vec<TreeChange>,
	rt:      tokio::runtime::Runtime,
}

impl JjWorkspace {
	/// Return the nearest local bookmark, or the shortest unique `@` change ID.
	pub fn working_copy_label(&self) -> Result<Option<String>> {
		let (ws, repo, rt) = self.open(false, "jj log")?;
		rt.block_on(async {
			let Some(wc_id) = repo.view().get_wc_commit_id(ws.workspace_name()).cloned() else {
				return Ok(None);
			};
			let wc_commit = repo
				.store()
				.get_commit_async(&wc_id)
				.await
				.map_err(be("jj log"))?;
			let wc_bookmarks = local_bookmarks_for_commit(repo.as_ref(), &wc_id);
			if !wc_bookmarks.is_empty() {
				return Ok(Some(wc_bookmarks.join(" ")));
			}
			let mut candidates = BTreeSet::new();
			for (_, target) in repo.view().local_bookmarks() {
				for id in target.adds().flatten() {
					if repo
						.index()
						.is_ancestor(id, &wc_id)
						.await
						.map_err(be("jj log"))?
					{
						candidates.insert(id.clone());
					}
				}
			}
			let heads = repo
				.index()
				.heads(&mut candidates.iter())
				.await
				.map_err(be("jj log"))?;
			if let Some(names) = heads
				.iter()
				.map(|id| local_bookmarks_for_commit(repo.as_ref(), id).join(" "))
				.find(|s| !s.is_empty())
			{
				return Ok(Some(names));
			}
			Ok(Some(short_change_id(repo.as_ref(), &wc_commit).await?))
		})
	}

	/// Return the working-copy commit id, or `None` when none exists.
	pub fn head_id(&self) -> Result<Option<String>> {
		let (ws, repo, _rt) = self.open(false, "jj log")?;
		Ok(repo
			.view()
			.get_wc_commit_id(ws.workspace_name())
			.map(CommitId::hex))
	}

	/// Count the recorded changes in `@` relative to its merged parent tree.
	pub fn status_summary(&self) -> Result<StatusSummary> {
		let Some(wc) = self.open_wc_diff(false, "jj status", &[])? else {
			return Ok(StatusSummary::default());
		};
		Ok(wc
			.changes
			.into_iter()
			.fold(StatusSummary::default(), |mut s, c| {
				if c.before.is_absent() {
					s.untracked = s.untracked.saturating_add(1);
				} else {
					s.unstaged = s.unstaged.saturating_add(1);
				}
				s
			}))
	}

	/// Render `@` versus its merged parents in git porcelain-v1 form.
	pub fn status_porcelain(&self, options: &StatusOptions) -> Result<String> {
		let Some(wc) = self.open_wc_diff(false, "jj status", &options.pathspecs)? else {
			return Ok(String::new());
		};
		Ok(render_status_porcelain(&wc.changes, options.nul_terminated))
	}

	/// Render `@` versus its merged parents as a git-format patch.
	pub fn diff_text(&self, files: &[String], snapshot: bool) -> Result<String> {
		let Some(wc) = self.open_wc_diff(snapshot, "jj diff", files)? else {
			return Ok(String::new());
		};
		wc.rt
			.block_on(render_git_diff(wc.repo.as_ref(), &wc.before, &wc.after, wc.changes))
	}

	/// List target paths changed in `@` relative to its merged parents.
	pub fn changed_files(&self, files: &[String], snapshot: bool) -> Result<Vec<String>> {
		let Some(wc) = self.open_wc_diff(snapshot, "jj diff", files)? else {
			return Ok(Vec::new());
		};
		Ok(wc
			.changes
			.into_iter()
			.map(|c| c.after_path.as_internal_file_string().to_owned())
			.collect())
	}

	/// Return per-file line counts for `@` relative to its merged parents.
	pub fn numstat(&self, files: &[String]) -> Result<Vec<NumstatEntry>> {
		let Some(wc) = self.open_wc_diff(true, "jj diff", files)? else {
			return Ok(Vec::new());
		};
		wc.rt
			.block_on(render_numstat(wc.repo.as_ref(), &wc.before, &wc.after, wc.changes))
	}

	/// Return recent commit subjects, newest first.
	pub fn log_subjects(&self, count: usize) -> Result<Vec<String>> {
		let (ws, repo, rt) = self.open(false, "jj log")?;
		let commits = rt.block_on(walk_commits(&ws, repo.as_ref(), count, "jj log"))?;
		Ok(commits.into_iter().map(|c| commit_subject(&c)).collect())
	}

	/// Return recent commits as `<change-id> <subject>` lines.
	pub fn log_onelines(&self, count: usize) -> Result<Vec<String>> {
		let (ws, repo, rt) = self.open(false, "jj log")?;
		rt.block_on(async {
			let commits = walk_commits(&ws, repo.as_ref(), count, "jj log").await?;
			let mut lines = Vec::with_capacity(commits.len());
			for commit in commits {
				let id = short_change_id(repo.as_ref(), &commit).await?;
				lines.push(format!("{id} {}", commit_subject(&commit)));
			}
			Ok(lines)
		})
	}

	/// Read commit identity, parents, author, date, and full message.
	pub fn commit_details(&self, rev: &str) -> Result<CommitDetails> {
		let (ws, repo, rt) = self.open(false, "jj show")?;
		rt.block_on(async {
			let id = resolve_commit_id(&ws, repo.as_ref(), rev)
				.await?
				.ok_or_else(|| Error::ObjectNotFound { spec: rev.to_owned() })?;
			let commit = repo
				.store()
				.get_commit_async(&id)
				.await
				.map_err(be("jj show"))?;
			let root_id = repo.store().root_commit_id();
			let author = commit.author();
			let ts = author.timestamp;
			let fmt = if ts.timestamp.0.rem_euclid(1000) == 0 {
				"%Y-%m-%dT%H:%M:%S%:z"
			} else {
				"%Y-%m-%dT%H:%M:%S%.3f%:z"
			};
			let date = ts
				.to_zoned()
				.map_err(be("jj show"))?
				.strftime(fmt)
				.to_string();
			let msg = commit.description();
			Ok(CommitDetails {
				sha:     commit.id().hex(),
				parents: commit
					.parent_ids()
					.iter()
					.filter(|p| *p != root_id)
					.map(CommitId::hex)
					.collect(),
				author:  CommitAuthor {
					name:  author.name.clone(),
					email: author.email.clone(),
					date:  Some(date),
				},
				message: msg.strip_suffix('\n').unwrap_or(msg).to_owned(),
			})
		})
	}

	/// List paths tracked in `@`; empty for `others` (jj snapshots non-ignored
	/// paths).
	pub fn ls_files(&self, others: bool) -> Result<Vec<String>> {
		if others {
			return Ok(Vec::new());
		}
		let (ws, repo, rt) = self.open(false, "jj files")?;
		let Some(wc_id) = repo.view().get_wc_commit_id(ws.workspace_name()) else {
			return Ok(Vec::new());
		};
		rt.block_on(async {
			let commit = repo
				.store()
				.get_commit_async(wc_id)
				.await
				.map_err(be("jj files"))?;
			let entries = tree_entries(&commit.tree(), "jj files").await?;
			Ok(entries
				.into_keys()
				.map(|p| p.as_internal_file_string().to_owned())
				.collect())
		})
	}

	fn open(
		&self,
		snapshot: bool,
		context: &'static str,
	) -> Result<(Workspace, Arc<ReadonlyRepo>, tokio::runtime::Runtime)> {
		let settings = user_settings().map_err(be(context))?;
		let backends = default_backend_factories();
		let wc_factories = default_working_copy_factories();
		let mut ws = DefaultWorkspaceLoaderFactory
			.create(&self.root)
			.and_then(|loader| loader.load(&settings, &backends, &wc_factories))
			.map_err(be(context))?;
		let rt = tokio::runtime::Builder::new_current_thread()
			.enable_all()
			.build()
			.map_err(be(context))?;
		let mut repo = rt
			.block_on(ws.repo_loader().load_at_head(None))
			.map_err(be(context))?;
		if snapshot {
			repo = rt.block_on(snapshot_working_copy(&mut ws, repo))?;
		}
		Ok((ws, repo, rt))
	}

	fn open_wc_diff(
		&self,
		snapshot: bool,
		context: &'static str,
		files: &[String],
	) -> Result<Option<WcDiff>> {
		let (ws, repo, rt) = self.open(snapshot, context)?;
		let loaded = rt.block_on(wc_changes(&ws, repo.as_ref(), files, context))?;
		Ok(loaded.map(|(before, after, changes)| WcDiff { repo, before, after, changes, rt }))
	}
}

#[allow(clippy::future_not_send, reason = "current-thread runtime; &dyn Repo is !Send")]
async fn short_change_id(repo: &dyn Repo, commit: &Commit) -> Result<String> {
	let cid = commit.change_id();
	let prefix = repo
		.shortest_unique_change_id_prefix_len(cid)
		.await
		.map_err(be("jj log"))?
		.max(8);
	let hex = cid.reverse_hex();
	Ok(hex[..prefix.min(hex.len())].to_owned())
}

#[allow(clippy::future_not_send, reason = "current-thread runtime; &dyn Repo is !Send")]
async fn walk_commits(
	ws: &Workspace,
	repo: &dyn Repo,
	count: usize,
	context: &'static str,
) -> Result<Vec<Commit>> {
	if count == 0 {
		return Ok(Vec::new());
	}
	let Some(wc_id) = repo.view().get_wc_commit_id(ws.workspace_name()).cloned() else {
		return Ok(Vec::new());
	};
	let root_id = repo.store().root_commit_id();
	if &wc_id == root_id {
		return Ok(Vec::new());
	}
	let wc = repo
		.store()
		.get_commit_async(&wc_id)
		.await
		.map_err(be(context))?;
	let mut queued = BTreeSet::from([wc_id]);
	let mut heap = BinaryHeap::from([(wc.committer().timestamp, wc)]);
	let mut commits = Vec::with_capacity(count);
	while let Some((_, commit)) = heap.pop() {
		for parent in commit.parents().await.map_err(be(context))? {
			if parent.id() != root_id && queued.insert(parent.id().clone()) {
				heap.push((parent.committer().timestamp, parent));
			}
		}
		commits.push(commit);
		if commits.len() == count {
			break;
		}
	}
	Ok(commits)
}

fn commit_subject(commit: &Commit) -> String {
	commit
		.description()
		.lines()
		.next()
		.unwrap_or_default()
		.to_owned()
}

#[allow(clippy::future_not_send, reason = "current-thread runtime; &dyn Repo is !Send")]
async fn resolve_commit_id(ws: &Workspace, repo: &dyn Repo, rev: &str) -> Result<Option<CommitId>> {
	if rev == "@" {
		return Ok(repo.view().get_wc_commit_id(ws.workspace_name()).cloned());
	}
	if let Some(prefix) = HexPrefix::try_from_reverse_hex(rev)
		&& let PrefixResolution::SingleMatch(targets) = repo
			.resolve_change_id_prefix(&prefix)
			.await
			.map_err(be("jj show"))?
	{
		let mut visible = targets.visible_with_offsets().map(|(_, id)| id.clone());
		let first = visible.next();
		if first.is_some() && visible.next().is_none() {
			return Ok(first);
		}
	}
	if let Some(prefix) = HexPrefix::try_from_hex(rev)
		&& let PrefixResolution::SingleMatch(id) = repo
			.index()
			.resolve_commit_id_prefix(&prefix)
			.await
			.map_err(be("jj show"))?
	{
		return Ok(Some(id));
	}
	Ok(None)
}

fn user_settings() -> std::result::Result<UserSettings, jj_lib::config::ConfigGetError> {
	let mut config = StackedConfig::with_defaults();
	for path in user_config_paths() {
		if path.is_dir() {
			let _ = config.load_dir(ConfigSource::User, &path);
		} else if path.is_file() {
			let _ = config.load_file(ConfigSource::User, &path);
		}
	}
	UserSettings::from_config_and_home_dir(config, std::env::home_dir())
}

fn user_config_paths() -> Vec<PathBuf> {
	if let Some(path) = std::env::var_os("JJ_CONFIG") {
		return vec![PathBuf::from(path)];
	}
	let mut paths = Vec::new();
	let home = std::env::var_os("HOME").map(PathBuf::from);
	if let Some(cfg) = std::env::var_os("XDG_CONFIG_HOME")
		.map(PathBuf::from)
		.or_else(|| home.as_ref().map(|h| h.join(".config")))
	{
		paths.extend([cfg.join("jj/config.toml"), cfg.join("jj/conf.d")]);
	}
	if let Some(home) = home {
		paths.push(home.join(".jjconfig.toml"));
	}
	paths
}

#[allow(clippy::future_not_send, reason = "current-thread runtime; LockedWorkingCopy is !Sync")]
async fn snapshot_working_copy(
	ws: &mut Workspace,
	repo: Arc<ReadonlyRepo>,
) -> Result<Arc<ReadonlyRepo>> {
	let ws_name = ws.workspace_name().to_owned();
	let Some(initial_id) = repo.view().get_wc_commit_id(&ws_name).cloned() else {
		return Ok(repo);
	};
	let initial = repo
		.store()
		.get_commit_async(&initial_id)
		.await
		.map_err(be("jj snapshot"))?;
	let mut locked = ws
		.start_working_copy_mutation()
		.await
		.map_err(be("jj snapshot"))?;
	let freshness = WorkingCopyFreshness::check_stale(locked.locked_wc(), &initial, &repo)
		.await
		.map_err(be("jj snapshot"))?;
	let (repo, wc_commit) = match freshness {
		WorkingCopyFreshness::Fresh => (repo, initial),
		WorkingCopyFreshness::Updated(op) => {
			let repo = repo
				.loader()
				.load_at(&op)
				.await
				.map_err(be("jj snapshot"))?;
			let Some(id) = repo.view().get_wc_commit_id(&ws_name) else {
				return Ok(repo);
			};
			let commit = repo
				.store()
				.get_commit_async(id)
				.await
				.map_err(be("jj snapshot"))?;
			(repo, commit)
		},
		WorkingCopyFreshness::WorkingCopyStale => {
			return Err(Error::backend(
				"jj snapshot",
				"working copy is stale; run `jj workspace update-stale`",
			));
		},
		WorkingCopyFreshness::SiblingOperation => {
			return Err(Error::backend(
				"jj snapshot",
				"working copy operation is a sibling of the current repository operation",
			));
		},
	};
	let options = SnapshotOptions {
		base_ignores:           GitIgnoreFile::empty(),
		progress:               None,
		start_tracking_matcher: &EverythingMatcher,
		force_tracking_matcher: &NothingMatcher,
		max_new_file_size:      1024 * 1024,
	};
	let (new_tree, _) = locked
		.locked_wc()
		.snapshot(&options)
		.await
		.map_err(be("jj snapshot"))?;
	let repo = if new_tree.tree_ids_and_labels() == wc_commit.tree().tree_ids_and_labels() {
		repo
	} else {
		let mut tx = repo.start_transaction();
		tx.set_workspace_name(&ws_name);
		tx.set_is_snapshot(true);
		let new_commit = tx
			.repo_mut()
			.rewrite_commit(&wc_commit)
			.set_tree(new_tree)
			.write()
			.await
			.map_err(be("jj snapshot"))?;
		tx.repo_mut()
			.set_wc_commit(ws_name, new_commit.id().clone())
			.map_err(be("jj snapshot"))?;
		tx.repo_mut()
			.rebase_descendants()
			.await
			.map_err(be("jj snapshot"))?;
		tx.commit("snapshot working copy")
			.await
			.map_err(be("jj snapshot"))?
	};
	locked
		.finish(repo.op_id().clone())
		.await
		.map_err(be("jj snapshot"))?;
	Ok(repo)
}

#[allow(clippy::future_not_send, reason = "current-thread runtime; &dyn Repo is !Send")]
async fn wc_changes(
	ws: &Workspace,
	repo: &dyn Repo,
	files: &[String],
	ctx: &'static str,
) -> Result<Option<(MergedTree, MergedTree, Vec<TreeChange>)>> {
	let Some(wc_id) = repo.view().get_wc_commit_id(ws.workspace_name()) else {
		return Ok(None);
	};
	let commit = repo
		.store()
		.get_commit_async(wc_id)
		.await
		.map_err(be(ctx))?;
	let before_tree = commit.parent_tree(repo.index()).await.map_err(be(ctx))?;
	// Copy/rename records come from the backend; snapshots never assign copy
	// ids.
	let mut copies = CopyRecords::default();
	for parent_id in commit.parent_ids() {
		let stream = repo
			.store()
			.get_copy_records(None, parent_id, commit.id())
			.map_err(be(ctx))?;
		copies.add_records(stream.try_collect::<Vec<_>>().await.map_err(be(ctx))?);
	}
	let after_tree = commit.tree();
	let before = tree_entries(&before_tree, ctx).await?;
	let after = tree_entries(&after_tree, ctx).await?;
	let mut changes = Vec::new();
	let mut push_change =
		|bp: &RepoPathBuf, ap: &RepoPathBuf, b: MergedTreeValue, a: MergedTreeValue, op| {
			if path_selected(bp, ap, files) {
				changes.push(TreeChange {
					before_path:    bp.clone(),
					after_path:     ap.clone(),
					before:         b,
					after:          a,
					copy_operation: op,
				});
			}
		};
	let mut removed: BTreeSet<RepoPathBuf> = before
		.keys()
		.filter(|p| !after.contains_key(*p))
		.cloned()
		.collect();
	for (path, after_val) in &after {
		if let Some(before_val) = before.get(path) {
			if before_val != after_val {
				push_change(path, path, before_val.clone(), after_val.clone(), None);
			}
			continue;
		}
		match copies
			.for_target(path)
			.map(|r| &r.source)
			.filter(|s| before.contains_key(*s))
		{
			Some(src) => {
				let op = if removed.remove(src) {
					"rename"
				} else {
					"copy"
				};
				push_change(src, path, before[src].clone(), after_val.clone(), Some(op));
			},
			None => push_change(path, path, MergedTreeValue::absent(), after_val.clone(), None),
		}
	}
	for path in removed {
		push_change(&path, &path, before[&path].clone(), MergedTreeValue::absent(), None);
	}
	changes.sort_by(|l, r| l.after_path.cmp(&r.after_path));
	Ok(Some((before_tree, after_tree, changes)))
}

async fn tree_entries(
	tree: &MergedTree,
	ctx: &'static str,
) -> Result<BTreeMap<RepoPathBuf, MergedTreeValue>> {
	tree
		.entries()
		.map(|(p, v)| v.map(|v| (p, v)))
		.try_collect()
		.await
		.map_err(be(ctx))
}

fn render_status_porcelain(changes: &[TreeChange], nul_terminated: bool) -> String {
	let mut out = String::new();
	for c in changes {
		let code = if c.after.as_resolved().is_none() {
			"UU"
		} else {
			match c.copy_operation {
				Some("rename") => "R ",
				Some("copy") => "C ",
				_ if c.before.is_absent() => "A ",
				_ if c.after.is_absent() => "D ",
				_ => "M ",
			}
		};
		let (bp, ap) =
			(c.before_path.as_internal_file_string(), c.after_path.as_internal_file_string());
		out.push_str(code);
		out.push(' ');
		if nul_terminated {
			out.push_str(ap);
			out.push('\0');
			if c.copy_operation.is_some() {
				out.push_str(bp);
				out.push('\0');
			}
		} else {
			if c.copy_operation.is_some() {
				out.push_str(bp);
				out.push_str(" -> ");
			}
			out.push_str(ap);
			out.push('\n');
		}
	}
	out
}

fn path_selected(before: &RepoPath, after: &RepoPath, files: &[String]) -> bool {
	files.is_empty()
		|| files.iter().any(|file| {
			let file = file.trim_start_matches('/');
			file.trim_end_matches('/').is_empty()
				|| path_matches(before.as_internal_file_string(), file)
				|| path_matches(after.as_internal_file_string(), file)
		})
}

fn conflict_materialize_options(repo: &dyn Repo) -> ConflictMaterializeOptions {
	ConflictMaterializeOptions {
		marker_style: ConflictMarkerStyle::Diff,
		marker_len:   None,
		merge:        repo.store().merge_options().clone(),
	}
}

#[allow(clippy::future_not_send, reason = "current-thread runtime; &dyn Repo is !Send")]
async fn materialize_diff_parts(
	repo: &dyn Repo,
	before_tree: &MergedTree,
	after_tree: &MergedTree,
	change: &TreeChange,
	options: &ConflictMaterializeOptions,
) -> Result<(GitDiffPart, GitDiffPart)> {
	let before_val = materialize_tree_value(
		repo.store(),
		&change.before_path,
		change.before.clone(),
		before_tree.labels(),
	)
	.await
	.map_err(be("jj diff"))?;
	let after_val = materialize_tree_value(
		repo.store(),
		&change.after_path,
		change.after.clone(),
		after_tree.labels(),
	)
	.await
	.map_err(be("jj diff"))?;
	let before_part = git_diff_part(&change.before_path, before_val, options)
		.await
		.map_err(be("jj diff"))?;
	let after_part = git_diff_part(&change.after_path, after_val, options)
		.await
		.map_err(be("jj diff"))?;
	Ok((before_part, after_part))
}

#[allow(clippy::future_not_send, reason = "current-thread runtime; &dyn Repo is !Send")]
async fn render_numstat(
	repo: &dyn Repo,
	before_tree: &MergedTree,
	after_tree: &MergedTree,
	changes: Vec<TreeChange>,
) -> Result<Vec<NumstatEntry>> {
	let options = conflict_materialize_options(repo);
	let mut entries = Vec::with_capacity(changes.len());
	for change in changes {
		let (before, after) =
			materialize_diff_parts(repo, before_tree, after_tree, &change, &options).await?;
		let (added, removed) = if before.content.is_binary || after.content.is_binary {
			(None, None)
		} else {
			let (mut added, mut removed) = (0_u32, 0_u32);
			let hunks = unified_diff_hunks(
				Diff::new(before.content.contents.as_ref(), after.content.contents.as_ref()),
				0,
				LineCompareMode::Exact,
			);
			for hunk in hunks {
				for (kind, _) in hunk.lines {
					match kind {
						DiffLineType::Context => {},
						DiffLineType::Removed => removed = removed.saturating_add(1),
						DiffLineType::Added => added = added.saturating_add(1),
					}
				}
			}
			(Some(added), Some(removed))
		};
		entries.push(NumstatEntry {
			path: change.after_path.as_internal_file_string().to_owned(),
			added,
			removed,
		});
	}
	Ok(entries)
}

#[allow(clippy::future_not_send, reason = "current-thread runtime; &dyn Repo is !Send")]
async fn render_git_diff(
	repo: &dyn Repo,
	before_tree: &MergedTree,
	after_tree: &MergedTree,
	changes: Vec<TreeChange>,
) -> Result<String> {
	let options = conflict_materialize_options(repo);
	let mut out = Vec::new();
	for change in changes {
		let (before, after) =
			materialize_diff_parts(repo, before_tree, after_tree, &change, &options).await?;
		let bp = change.before_path.as_internal_file_string();
		let ap = change.after_path.as_internal_file_string();
		let _ = writeln!(out, "diff --git a/{bp} b/{ap}");
		match (before.mode, after.mode) {
			(None, Some(am)) => {
				let _ = writeln!(out, "new file mode {am}\nindex {}..{}", before.hash, after.hash);
			},
			(Some(bm), None) => {
				let _ = writeln!(out, "deleted file mode {bm}\nindex {}..{}", before.hash, after.hash);
			},
			(Some(bm), Some(am)) => {
				if let Some(op) = change.copy_operation {
					let _ = writeln!(out, "{op} from {bp}\n{op} to {ap}");
				}
				if bm != am {
					let _ = writeln!(out, "old mode {bm}\nnew mode {am}");
					if before.hash != after.hash {
						let _ = writeln!(out, "index {}..{}", before.hash, after.hash);
					}
				} else if before.hash != after.hash {
					let _ = writeln!(out, "index {}..{} {bm}", before.hash, after.hash);
				}
			},
			(None, None) => continue,
		}
		if before.content.contents == after.content.contents {
			continue;
		}
		let bh = before
			.mode
			.map_or_else(|| "/dev/null".to_owned(), |_| format!("a/{bp}"));
		let ah = after
			.mode
			.map_or_else(|| "/dev/null".to_owned(), |_| format!("b/{ap}"));
		if before.content.is_binary || after.content.is_binary {
			let _ = writeln!(out, "Binary files {bh} and {ah} differ");
			continue;
		}
		let _ = writeln!(out, "--- {bh}\n+++ {ah}");
		let hunks = unified_diff_hunks(
			Diff::new(before.content.contents.as_ref(), after.content.contents.as_ref()),
			DIFF_CONTEXT,
			LineCompareMode::Exact,
		);
		for hunk in hunks {
			let bs = hunk.left_line_range.start + usize::from(!hunk.left_line_range.is_empty());
			let a_s = hunk.right_line_range.start + usize::from(!hunk.right_line_range.is_empty());
			let _ = writeln!(
				out,
				"@@ -{bs},{} +{a_s},{} @@",
				hunk.left_line_range.len(),
				hunk.right_line_range.len()
			);
			for (kind, tokens) in hunk.lines {
				out.push(match kind {
					DiffLineType::Context => b' ',
					DiffLineType::Removed => b'-',
					DiffLineType::Added => b'+',
				});
				for (_, content) in &tokens {
					out.extend_from_slice(content);
				}
				if tokens.last().is_some_and(|(_, c)| !c.ends_with(b"\n")) {
					out.extend_from_slice(b"\n\\ No newline at end of file\n");
				}
			}
		}
	}
	Ok(String::from_utf8_lossy_owned(out))
}

fn local_bookmarks_for_commit(repo: &dyn Repo, commit_id: &CommitId) -> Vec<String> {
	repo
		.view()
		.local_bookmarks_for_commit(commit_id)
		.map(|(n, _)| n.as_str().to_owned())
		.collect()
}

#[cfg(test)]
mod tests {
	use std::{collections::BTreeMap, fs, path::Path, process::Command};

	use super::*;

	fn init_internal_jj(root: &Path) {
		let settings = user_settings().unwrap();
		let runtime = tokio::runtime::Builder::new_current_thread()
			.enable_all()
			.build()
			.unwrap();
		runtime
			.block_on(Workspace::init_internal_git(
				&settings,
				root,
				jj_lib::ref_name::WorkspaceName::DEFAULT,
				gix::hash::Kind::Sha1,
			))
			.unwrap();
	}

	fn jj_available() -> bool {
		Command::new("jj").arg("--version").output().is_ok()
	}

	fn run_jj(root: &Path, args: &[&str]) -> String {
		let output = Command::new("jj")
			.current_dir(root)
			.env("JJ_USER", "VCS Test")
			.env("JJ_EMAIL", "vcs@example.com")
			.args(args)
			.output()
			.unwrap();
		assert!(output.status.success(), "jj {args:?}: {}", String::from_utf8_lossy(&output.stderr));
		String::from_utf8(output.stdout).unwrap()
	}

	fn parse_label(raw: &str) -> Option<String> {
		let mut change_id = None;
		for line in raw.lines() {
			let (change, bookmarks) = line.split_once('|').unwrap_or((line, ""));
			if change_id.is_none() && !change.trim().is_empty() {
				change_id = Some(change.trim().to_owned());
			}
			if !bookmarks.trim().is_empty() {
				return Some(bookmarks.split_whitespace().collect::<Vec<_>>().join(" "));
			}
		}
		change_id
	}

	fn parse_summary(raw: &str) -> StatusSummary {
		let mut summary = StatusSummary::default();
		for line in raw.lines() {
			match line.trim().as_bytes().first() {
				Some(b'A') => summary.untracked += 1,
				Some(_) => summary.unstaged += 1,
				None => {},
			}
		}
		summary
	}

	fn patch_files(raw: &str) -> BTreeSet<String> {
		raw.lines()
			.filter_map(|line| line.strip_prefix("diff --git a/"))
			.filter_map(|line| line.split_once(" b/").map(|(_, path)| path.to_owned()))
			.collect()
	}

	fn parse_status_nul(raw: &str) -> Vec<(String, Vec<String>)> {
		let mut entries = Vec::new();
		let mut index = 0;
		while index + 3 <= raw.len() {
			let token = raw[index..index + 3].to_owned();
			index += 3;
			let Some(path_end) = raw[index..].find('\0').map(|offset| index + offset) else {
				break;
			};
			let mut paths = vec![raw[index..path_end].to_owned()];
			index = path_end + 1;
			if token.starts_with('R') || token.starts_with('C') {
				let Some(path_end) = raw[index..].find('\0').map(|offset| index + offset) else {
					break;
				};
				paths.push(raw[index..path_end].to_owned());
				index = path_end + 1;
			}
			entries.push((token, paths));
		}
		entries
	}

	fn patch_numstat(raw: &str) -> BTreeMap<String, (u32, u32)> {
		let mut counts = BTreeMap::new();
		let mut current = None;
		for line in raw.lines() {
			if let Some(header) = line.strip_prefix("diff --git a/") {
				current = header.split_once(" b/").map(|(_, path)| path.to_owned());
				if let Some(path) = &current {
					counts.insert(path.clone(), (0, 0));
				}
				continue;
			}
			let Some(path) = &current else {
				continue;
			};
			let count = counts.get_mut(path).unwrap();
			if line.starts_with('+') && !line.starts_with("+++") {
				count.0 += 1;
			} else if line.starts_with('-') && !line.starts_with("---") {
				count.1 += 1;
			}
		}
		counts
	}

	#[test]
	fn portable_jj_reads_work_without_the_jj_cli() {
		let temp = tempfile::tempdir().unwrap();
		init_internal_jj(temp.path());
		fs::write(temp.path().join("alpha.txt"), "one\ntwo\n").unwrap();
		let repo = crate::detect(temp.path()).unwrap().unwrap();
		assert_eq!(repo.kind(), crate::VcsKind::Jj);
		assert_eq!(repo.primary_root(), temp.path());
		let jj = repo.as_jj().unwrap();
		assert_eq!(jj.watch_target(), temp.path().join(".jj/repo/op_heads/heads"));

		let patch = repo.diff_text(&crate::DiffOptions::default()).unwrap();
		assert!(patch.contains("diff --git a/alpha.txt b/alpha.txt"));
		assert_eq!(repo.status_porcelain(&StatusOptions::default()).unwrap(), "A  alpha.txt\n");
		let nul = repo
			.status_porcelain(&StatusOptions { nul_terminated: true, ..StatusOptions::default() })
			.unwrap();
		assert_eq!(parse_status_nul(&nul), vec![("A  ".to_owned(), vec!["alpha.txt".to_owned()])]);
		assert_eq!(repo.changed_files(&crate::DiffOptions::default()).unwrap(), vec!["alpha.txt"]);
		assert_eq!(repo.numstat(&crate::DiffOptions::default()).unwrap(), vec![NumstatEntry {
			path:    "alpha.txt".to_owned(),
			added:   Some(2),
			removed: Some(0),
		}]);
		assert_eq!(repo.ls_files(false, false).unwrap(), vec!["alpha.txt"]);
		assert_eq!(repo.ls_files(true, true).unwrap(), Vec::<String>::new());

		let head = jj.head_id().unwrap().unwrap();
		let details = repo.commit_details("@").unwrap();
		assert_eq!(details.sha, head);
		assert_eq!(details.parents, Vec::<String>::new());
		assert_eq!(details.message, "");
		assert_eq!(jj.log_subjects(1).unwrap(), vec![""]);
		let lines = repo.log_onelines(1).unwrap();
		assert_eq!(lines.len(), 1);
		let (change_id, subject) = lines[0].split_once(' ').unwrap();
		assert!(change_id.len() >= 8);
		assert_eq!(subject, "");
	}

	// Regression: `require_jj_diff_options` used to reject `max_bytes` on every
	// jj operation that shared it, even though only `diff_text` renders text
	// and needs the cap honored. A caller reusing one `DiffOptions` across
	// `diffText`/`changedFiles`/`numstat` calls got `Unsupported` on the two
	// operations that never look at `max_bytes` at all.
	#[test]
	fn max_bytes_is_inert_for_non_rendering_jj_queries() {
		let temp = tempfile::tempdir().unwrap();
		init_internal_jj(temp.path());
		fs::write(temp.path().join("alpha.txt"), "one\ntwo\n").unwrap();
		let repo = crate::detect(temp.path()).unwrap().unwrap();

		let capped = crate::DiffOptions { max_bytes: Some(1), ..crate::DiffOptions::default() };
		assert_eq!(repo.changed_files(&capped).unwrap(), vec!["alpha.txt"]);
		assert_eq!(repo.numstat(&capped).unwrap(), vec![NumstatEntry {
			path:    "alpha.txt".to_owned(),
			added:   Some(2),
			removed: Some(0),
		}]);

		let err = repo.diff_text(&capped).unwrap_err();
		assert_eq!(err.kind(), "Unsupported");
		assert!(matches!(err, crate::Error::Unsupported {
			operation: "diffMaxBytes",
			backend:   crate::VcsKind::Jj,
		}));
	}

	#[test]
	fn jj_operations_match_cli() {
		if !jj_available() {
			return;
		}
		let temp = tempfile::tempdir().unwrap();
		run_jj(temp.path(), &["git", "init", "."]);
		std::fs::write(temp.path().join("alpha.txt"), "one\ntwo\n").unwrap();
		run_jj(temp.path(), &["bookmark", "create", "main", "-r", "@"]);
		let workspace = JjWorkspace::require(temp.path()).unwrap();

		let label_raw = run_jj(temp.path(), &[
			"log",
			"--no-graph",
			"--ignore-working-copy",
			"-r",
			"@ | heads(::@ & bookmarks())",
			"-T",
			"change_id.shortest(8) ++ \"|\" ++ local_bookmarks ++ \"\\n\"",
		]);
		assert_eq!(workspace.working_copy_label().unwrap(), parse_label(&label_raw));

		let summary_raw =
			run_jj(temp.path(), &["diff", "-r", "@", "--summary", "--ignore-working-copy"]);
		assert_eq!(workspace.status_summary().unwrap(), parse_summary(&summary_raw));

		let expected_patch = run_jj(temp.path(), &["diff", "--git", "--ignore-working-copy"]);
		let actual_patch = workspace.diff_text(&[], false).unwrap();
		assert_eq!(patch_files(&actual_patch), patch_files(&expected_patch));
		assert_eq!(
			actual_patch
				.lines()
				.filter(|line| line.starts_with("@@ "))
				.count(),
			expected_patch
				.lines()
				.filter(|line| line.starts_with("@@ "))
				.count()
		);
	}

	#[test]
	fn jj_portable_status_log_and_numstat_match_cli_fixture() {
		if !jj_available() {
			return;
		}
		let temp = tempfile::tempdir().unwrap();
		run_jj(temp.path(), &["git", "init", "."]);
		fs::write(temp.path().join("rename.txt"), "rename\n").unwrap();
		fs::write(temp.path().join("delete.txt"), "delete\n").unwrap();
		fs::write(temp.path().join("modify.txt"), "before\n").unwrap();
		run_jj(temp.path(), &["commit", "-m", "base"]);
		fs::rename(temp.path().join("rename.txt"), temp.path().join("renamed.txt")).unwrap();
		fs::remove_file(temp.path().join("delete.txt")).unwrap();
		fs::write(temp.path().join("modify.txt"), "after\n").unwrap();
		fs::write(temp.path().join("added.txt"), "added\n").unwrap();
		let workspace = JjWorkspace::require(temp.path()).unwrap();
		let patch = workspace.diff_text(&[], true).unwrap();

		let lines = workspace
			.status_porcelain(&StatusOptions::default())
			.unwrap();
		assert!(lines.contains("A  added.txt\n"));
		assert!(lines.contains("D  delete.txt\n"));
		assert!(lines.contains("M  modify.txt\n"));
		assert!(lines.contains("R  rename.txt -> renamed.txt\n"));
		let nul = workspace
			.status_porcelain(&StatusOptions { nul_terminated: true, ..StatusOptions::default() })
			.unwrap();
		let framed = parse_status_nul(&nul);
		assert!(
			framed
				.contains(&("R  ".to_owned(), vec!["renamed.txt".to_owned(), "rename.txt".to_owned()]))
		);

		let actual_numstat = workspace
			.numstat(&[])
			.unwrap()
			.into_iter()
			.map(|entry| (entry.path, (entry.added.unwrap(), entry.removed.unwrap())))
			.collect::<BTreeMap<_, _>>();
		assert_eq!(actual_numstat, patch_numstat(&patch));
		assert_eq!(workspace.ls_files(true).unwrap(), Vec::<String>::new());

		let log = workspace.log_onelines(2).unwrap();
		assert_eq!(log.len(), 2);
		assert!(log[1].ends_with(" base"));
		let details = workspace.commit_details("@").unwrap();
		assert_eq!(details.sha, workspace.head_id().unwrap().unwrap());
		assert_eq!(details.parents.len(), 1);
	}
}
