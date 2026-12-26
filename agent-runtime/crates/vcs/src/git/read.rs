//! Read-side operations on [`GitRepo`](super::GitRepo).

use std::{
	collections::{BTreeMap, BTreeSet, HashSet, VecDeque},
	fmt::Write as _,
	path::{Path, PathBuf},
};

use gix::bstr::ByteSlice;

use super::{
	GitRepo, cli,
	filter::WorktreeFilter,
	open::{fast_status_summary, load_index_or_empty, status_with_fresh_index},
	path_matches,
};
use crate::{
	error::{Error, Result, be},
	types::{
		CommitAuthor, CommitDetails, HeadState, ShowResult, StatusOptions, StatusSummary, TreeEntry,
		UntrackedMode, WorktreeEntry,
	},
};

/// Bytes retained from a porcelain capture that only has to answer "any change
/// at all?".
const DIRTY_PROBE_CAPTURE_LIMIT: usize = 4 * 1024;

impl GitRepo {
	/// Resolve the repository HEAD, preserving an unborn symbolic branch.
	pub fn head(&self) -> Result<HeadState> {
		if self.is_reftable() {
			let symbolic = cli_try(self.root(), &["symbolic-ref", "HEAD"])?;
			let commit = cli_try(self.root(), &["rev-parse", "--verify", "HEAD"])?;
			return Ok(match symbolic {
				Some(ref_name) => HeadState::Ref {
					branch: ref_name.strip_prefix("refs/heads/").map(str::to_owned),
					ref_name,
					commit,
				},
				None => HeadState::Detached { commit },
			});
		}
		let content = std::fs::read_to_string(&self.info().head_path)?;
		match parse_head_target(&content) {
			Ok(ref_name) => Ok(HeadState::Ref {
				ref_name: ref_name.to_owned(),
				branch:   ref_name.strip_prefix("refs/heads/").map(str::to_owned),
				commit:   self.peel_symbolic(self.read_ref(ref_name)?)?,
			}),
			Err(commit) => Ok(HeadState::Detached { commit }),
		}
	}

	/// Return the commit currently named by HEAD, if HEAD is born.
	pub fn head_sha(&self) -> Result<Option<String>> {
		Ok(self.head()?.commit().map(str::to_owned))
	}

	/// Return the checked-out local branch, or `None` for detached HEAD.
	pub fn current_branch(&self) -> Result<Option<String>> {
		Ok(match self.head()? {
			HeadState::Ref { ref_name, branch, .. } => Some(branch.unwrap_or(ref_name)),
			HeadState::Detached { .. } => None,
		})
	}

	/// Return the default branch advertised by origin or upstream.
	pub fn default_branch(&self) -> Result<Option<String>> {
		for remote in ["origin", "upstream"] {
			if let Some(value) = self.read_ref(&format!("refs/remotes/{remote}/HEAD"))?
				&& let Some(target) = value.strip_prefix("ref:").map(str::trim)
				&& let Some(branch) = target
					.strip_prefix(&format!("refs/remotes/{remote}/"))
					.filter(|v| !v.is_empty())
			{
				return Ok(Some(branch.to_owned()));
			}
		}
		Ok(None)
	}

	/// Resolve a ref name or revision expression to its object id.
	pub fn resolve_ref(&self, name: &str) -> Result<Option<String>> {
		if name == "HEAD" {
			return self.head_sha();
		}
		if self.is_reftable() {
			return cli_try(self.root(), &["rev-parse", "--verify", name]);
		}
		if name.starts_with("refs/") {
			return self.read_ref(name).and_then(|v| self.peel_symbolic(v));
		}
		let repo = self.gix()?;
		Ok(repo
			.rev_parse_single(name)
			.ok()
			.map(|id| id.detach().to_string()))
	}

	/// Abbreviate `rev` to its shortest unambiguous id (honoring `core.abbrev`).
	pub fn short_id(&self, rev: &str) -> Result<String> {
		if self.is_reftable() {
			return Ok(cli_text(self.root(), &["rev-parse", "--short", rev])?
				.trim()
				.to_owned());
		}
		let repo = self.gix()?;
		let id = repo.rev_parse_single(rev).map_err(be("git rev-parse"))?;
		Ok(id.shorten().map_err(be("git rev-parse"))?.to_string())
	}

	pub fn ref_exists(&self, name: &str) -> Result<bool> {
		Ok(self.resolve_ref(name)?.is_some())
	}

	/// List tags pointing at `rev`, peeled through annotated tags.
	pub fn tags_at(&self, rev: &str) -> Result<Vec<String>> {
		if self.is_reftable() {
			return cli_lines(self.root(), &[
				"for-each-ref",
				"--points-at",
				rev,
				"--sort=-version:refname",
				"--format=%(refname:strip=2)",
				"refs/tags",
			]);
		}
		let Some(target) = self.resolve_ref(rev)? else {
			return Ok(Vec::new());
		};
		let repo = self.gix()?;
		let refs = repo.references().map_err(be("git tags"))?;
		let mut tags = Vec::new();
		for reference in refs.tags().map_err(be("git tags"))? {
			let mut reference = reference.map_err(be("git tags"))?;
			if reference.peel_to_id().map_err(be("git tags"))? == target
				&& let Some(name) = reference
					.name()
					.as_bstr()
					.to_str()
					.ok()
					.and_then(|n| n.strip_prefix("refs/tags/"))
			{
				tags.push(name.to_owned());
			}
		}
		tags.sort_by(|a, b| version_key(b).cmp(&version_key(a)).then_with(|| b.cmp(a)));
		Ok(tags)
	}

	/// List local branches, optionally including remote-tracking branches.
	pub fn list_branches(&self, all: bool) -> Result<Vec<String>> {
		if self.is_reftable() {
			let mut args = vec!["branch"];
			if all {
				args.push("-a");
			}
			args.push("--format=%(refname:short)");
			return cli_lines(self.root(), &args);
		}
		let repo = self.gix()?;
		let refs = repo.references().map_err(be("git branch"))?;
		let mut out = Vec::new();
		for reference in refs.all().map_err(be("git branch"))? {
			let reference = reference.map_err(be("git branch"))?;
			let name = reference
				.name()
				.as_bstr()
				.to_str()
				.map_err(be("git branch"))?;
			if let Some(short) = name.strip_prefix("refs/heads/") {
				out.push(short.to_owned());
			} else if all && let Some(short) = name.strip_prefix("refs/remotes/") {
				out.push(format!("remotes/{short}"));
			}
		}
		out.sort();
		Ok(out)
	}

	/// Whether default porcelain status reports any change; capped so huge
	/// untracked trees cannot allocate megabytes to decide `true`.
	pub fn is_dirty(&self) -> Result<bool> {
		self
			.status_porcelain_capped(&StatusOptions::default(), DIRTY_PROBE_CAPTURE_LIMIT)
			.map(|status| !status.is_empty())
	}

	/// Whether a merge, rebase, cherry-pick, revert, `am`, or unmerged index
	/// is active in this checkout.
	pub fn operation_in_progress(&self) -> Result<bool> {
		Ok(self.operation_kind()?.is_some())
	}

	/// Name the operation underway, or `unmerged-index` for bare conflicts.
	pub fn operation_kind(&self) -> Result<Option<&'static str>> {
		let git_dir = &self.info.git_dir;
		if git_dir.join("rebase-merge").exists() {
			return Ok(Some("rebase"));
		}
		if git_dir.join("rebase-apply").exists() {
			let am = git_dir.join("rebase-apply/applying").exists();
			return Ok(Some(if am { "am" } else { "rebase" }));
		}
		let markers =
			[("MERGE_HEAD", "merge"), ("CHERRY_PICK_HEAD", "cherry-pick"), ("REVERT_HEAD", "revert")];
		for (marker, kind) in markers {
			if git_dir.join(marker).exists() {
				return Ok(Some(kind));
			}
		}
		if let Ok(todo) = std::fs::read_to_string(git_dir.join("sequencer/todo"))
			&& let Some(line) = todo
				.lines()
				.map(str::trim)
				.find(|l| !l.is_empty() && !l.starts_with('#'))
		{
			if line.starts_with("revert ") {
				return Ok(Some("revert"));
			}
			if line.starts_with("pick ") {
				return Ok(Some("cherry-pick"));
			}
		}
		if self.is_reftable() {
			let unmerged = !cli_text(self.root(), &["ls-files", "--unmerged"])?.is_empty();
			return Ok(unmerged.then_some("unmerged-index"));
		}
		Ok(self
			.cached_index()?
			.is_some_and(|c| c.has_unmerged)
			.then_some("unmerged-index"))
	}

	/// Render git status in porcelain-v1 form, preferring the git CLI so
	/// whole-worktree memory and worker failures stay out of process.
	pub fn status_porcelain(&self, options: &StatusOptions) -> Result<String> {
		self.status_porcelain_capped(options, cli::OUTPUT_LIMIT_BYTES)
	}

	fn status_porcelain_capped(&self, options: &StatusOptions, limit: usize) -> Result<String> {
		let untracked = match options.untracked {
			UntrackedMode::No => "--untracked-files=no",
			UntrackedMode::Normal => "--untracked-files=normal",
			UntrackedMode::All => "--untracked-files=all",
		};
		let mut args = vec!["status".to_owned(), "--porcelain".to_owned(), untracked.to_owned()];
		if options.nul_terminated {
			args.push("-z".to_owned());
		}
		if !options.pathspecs.is_empty() {
			args.push("--".to_owned());
			args.extend(options.pathspecs.iter().cloned());
		}
		match cli_text_owned_capped(self.root(), &args, cli::COMMAND_TIMEOUT, limit) {
			Err(err) if !self.is_reftable() && cli::prefers_in_process(&err) => {
				self.status_porcelain_gix(options)
			},
			result => result,
		}
	}

	/// In-process porcelain fallback (missing git or dubious ownership); must
	/// match `git status --porcelain` byte-for-byte.
	fn status_porcelain_gix(&self, options: &StatusOptions) -> Result<String> {
		use gix::{
			diff::index::ChangeRef,
			status::{
				Item, index_worktree,
				plumbing::index_as_worktree::{Change, EntryStatus},
			},
		};
		let repo = self.gix()?;
		let untracked = match options.untracked {
			UntrackedMode::No => gix::status::UntrackedFiles::None,
			UntrackedMode::Normal => gix::status::UntrackedFiles::Collapsed,
			UntrackedMode::All => gix::status::UntrackedFiles::Files,
		};
		let iter = status_with_fresh_index(&repo, "git status")?
			.untracked_files(untracked)
			.into_iter(options.pathspecs.iter().map(|path| path.as_bytes().into()))
			.map_err(be("git status"))?;
		let mut states: BTreeMap<String, (char, char, Option<String>)> = BTreeMap::new();
		// git emits tracked changes first, then untracked entries, each sorted
		// separately.
		let mut untracked_paths = BTreeSet::new();
		for item in iter {
			match item.map_err(be("git status"))? {
				Item::TreeIndex(change) => {
					let (location, code, old) = match change {
						ChangeRef::Addition { location, .. } => (location, 'A', None),
						ChangeRef::Deletion { location, .. } => (location, 'D', None),
						ChangeRef::Modification { location, .. } => (location, 'M', None),
						ChangeRef::Rewrite { source_location, location, copy, .. } => {
							(location, if copy { 'C' } else { 'R' }, Some(bytes_to_path(&source_location)))
						},
					};
					states
						.entry(bytes_to_path(&location))
						.and_modify(|s| {
							s.0 = code;
							s.2.clone_from(&old);
						})
						.or_insert((code, ' ', old));
				},
				Item::IndexWorktree(change) => match change {
					index_worktree::Item::Modification { rela_path, status, .. } => {
						let code = match status {
							EntryStatus::Conflict { .. } => 'U',
							EntryStatus::Change(Change::Removed) => 'D',
							EntryStatus::Change(Change::Type { .. }) => 'T',
							EntryStatus::Change(
								Change::Modification { .. } | Change::SubmoduleModification(_),
							) => 'M',
							// `git add -N` shows as worktree-side addition (` A`).
							EntryStatus::IntentToAdd => 'A',
							EntryStatus::NeedsUpdate(_) => continue,
						};
						states
							.entry(bytes_to_path(rela_path.as_bstr()))
							.and_modify(|s| s.1 = code)
							.or_insert((' ', code, None));
					},
					index_worktree::Item::DirectoryContents { entry, .. }
						if entry.status == gix::dir::entry::Status::Untracked =>
					{
						let mut path = bytes_to_path(entry.rela_path.as_bstr());
						if entry.disk_kind == Some(gix::dir::entry::Kind::Directory) {
							if !dir_contains_file(&self.info().repo_root.join(&path)) {
								continue;
							}
							path.push('/');
						}
						untracked_paths.insert(path);
					},
					index_worktree::Item::Rewrite { source, dirwalk_entry, copy, .. } => {
						let old = match source {
							index_worktree::RewriteSource::RewriteFromIndex {
								source_rela_path, ..
							} => source_rela_path,
							index_worktree::RewriteSource::CopyFromDirectoryEntry {
								source_dirwalk_entry,
								..
							} => source_dirwalk_entry.rela_path,
						};
						let new = bytes_to_path(dirwalk_entry.rela_path.as_bstr());
						let code = if copy { 'C' } else { 'R' };
						states.insert(new, (' ', code, Some(bytes_to_path(old.as_bstr()))));
					},
					_ => {},
				},
			}
		}
		let sep = if options.nul_terminated { '\0' } else { '\n' };
		let mut out = String::new();
		for (path, (x, y, old)) in states
			.into_iter()
			.chain(untracked_paths.into_iter().map(|p| (p, ('?', '?', None))))
		{
			let _ = write!(out, "{x}{y} ");
			if options.nul_terminated {
				let _ = write!(out, "{path}{sep}");
				if let Some(old) = old {
					let _ = write!(out, "{old}{sep}");
				}
			} else {
				if let Some(old) = old {
					let _ = write!(out, "{} -> ", quote_path(&old));
				}
				let _ = write!(out, "{}{sep}", quote_path(&path));
			}
		}
		Ok(out)
	}

	/// Count staged, unstaged, and untracked entries via fast scan or CLI
	/// fallback.
	pub fn status_summary(&self) -> Result<StatusSummary> {
		if let Some(summary) = fast_status_summary(self)? {
			return Ok(summary);
		}
		let opts = StatusOptions { untracked: UntrackedMode::Normal, ..Default::default() };
		let text = self.status_porcelain(&opts)?;
		let mut summary = StatusSummary::default();
		for b in text.lines().filter(|l| l.len() >= 2).map(str::as_bytes) {
			if b[0] == b'?' && b[1] == b'?' {
				summary.untracked += 1;
			} else {
				summary.staged += u32::from(b[0] != b' ');
				summary.unstaged += u32::from(b[1] != b' ');
			}
		}
		Ok(summary)
	}

	/// Whether the repo's own config file contains `key` (no
	/// includes/global/env).
	pub fn config_has_local(&self, key: &str) -> Result<bool> {
		let path = self.info().common_dir.join("config");
		if !path.exists() {
			return Ok(false);
		}
		let config = gix::config::File::from_path_no_includes(path, gix::config::Source::Local)
			.map_err(be("git config"))?;
		Ok(config.string(key).is_some())
	}

	/// Whether the common git dir is configured as bare, honoring local includes
	/// and `config.worktree` without global/system config or env overrides.
	pub fn is_common_repo_bare(&self) -> Result<bool> {
		let common_dir = &self.info().common_dir;
		let default_bare = || common_dir.file_name().is_none_or(|n| n != ".git");
		let Some(config) = load_local_config(common_dir.join("config"), common_dir)? else {
			return Ok(default_bare());
		};
		let wt_has_worktree = if matches!(config.boolean("extensions.worktreeConfig"), Ok(Some(true)))
			&& let Some(wt) = load_local_config(common_dir.join("config.worktree"), common_dir)?
		{
			if let Some(bare) = wt.boolean("core.bare").map_err(be("git config"))? {
				return Ok(bare);
			}
			wt.string("core.worktree").is_some()
		} else {
			false
		};
		Ok(match config.boolean("core.bare").map_err(be("git config"))? {
			Some(bare) => bare,
			None => !wt_has_worktree && config.string("core.worktree").is_none() && default_bare(),
		})
	}

	/// Read a scalar git config value.
	pub fn config_get(&self, key: &str) -> Result<Option<String>> {
		if self.is_reftable() {
			return cli_try(self.root(), &["config", "--get", key]);
		}
		let repo = self.gix_fresh()?;
		Ok(repo
			.config_snapshot()
			.string(key)
			.and_then(|v| nonempty(v.to_str_lossy().trim())))
	}

	/// List configured remote names.
	pub fn remote_list(&self) -> Result<Vec<String>> {
		if self.is_reftable() {
			return cli_lines(self.root(), &["remote"]);
		}
		let repo = self.gix_fresh()?;
		let names: BTreeSet<_> = repo
			.config_snapshot()
			.sections_by_name("remote")
			.into_iter()
			.flatten()
			.filter_map(|s| {
				s.header()
					.subsection_name()?
					.to_str()
					.ok()
					.map(str::to_owned)
			})
			.collect();
		Ok(names.into_iter().collect())
	}

	/// Return a remote's fetch URL.
	pub fn remote_url(&self, name: &str) -> Result<Option<String>> {
		if self.is_reftable() {
			return cli_try(self.root(), &["remote", "get-url", name]);
		}
		let repo = self.gix_fresh()?;
		let Some(remote) = repo.try_find_remote(name.as_bytes().as_bstr()) else {
			return Ok(None);
		};
		let url = remote
			.map_err(be("git remote"))?
			.url(gix::remote::Direction::Fetch)
			.map(|u| u.to_bstring().to_str_lossy().into_owned());
		Ok(url)
	}

	/// List the primary and linked worktrees.
	pub fn worktrees(&self) -> Result<Vec<WorktreeEntry>> {
		if self.is_reftable() {
			let raw = cli_text(self.root(), &["worktree", "list", "--porcelain"])?;
			return Ok(parse_worktree_cli(&raw));
		}
		let common = &self.info().common_dir;
		let primary_root = common
			.parent()
			.filter(|_| common.file_name().is_some_and(|n| n == ".git"))
			.unwrap_or_else(|| self.root())
			.to_owned();
		let head = parse_head_with_refs(&common.join("HEAD"), common)?;
		let mut out = vec![entry_from_head(primary_root, &head)];
		let Ok(admins) = std::fs::read_dir(common.join("worktrees")) else {
			return Ok(out);
		};
		let mut admins: Vec<_> = admins.filter_map(std::result::Result::ok).collect();
		admins.sort_by_key(std::fs::DirEntry::file_name);
		for admin in admins {
			let dir = admin.path();
			let Ok(pointer) = std::fs::read_to_string(dir.join("gitdir")) else {
				continue;
			};
			let Some(root) = PathBuf::from(pointer.trim()).parent().map(Path::to_owned) else {
				continue;
			};
			out.push(entry_from_head(root, &parse_head_with_refs(&dir.join("HEAD"), common)?));
		}
		Ok(out)
	}

	/// Return recent commit subjects, newest first.
	pub fn log_subjects(&self, count: usize) -> Result<Vec<String>> {
		if self.is_reftable() {
			return cli_lines(self.root(), &["log", &format!("-n{count}"), "--pretty=format:%s"]);
		}
		let repo = self.gix()?;
		self
			.walk_commit_ids("HEAD", count)?
			.into_iter()
			.map(|id| {
				let commit = repo.find_commit(id).map_err(be("git log"))?;
				commit_subject(&commit).map_err(be("git log"))
			})
			.collect()
	}

	/// Return each stash entry's commit subject, `stash@{0}` first.
	pub fn stash_subjects(&self) -> Result<Vec<String>> {
		if !self.ref_exists("refs/stash")? {
			return Ok(Vec::new());
		}
		Ok(cli_text(self.root(), &["log", "--walk-reflogs", "--format=%s", "refs/stash"])?
			.lines()
			.map(str::to_owned)
			.collect())
	}

	/// Return recent commits as `<short-sha> <subject>` lines.
	pub fn log_onelines(&self, count: usize) -> Result<Vec<String>> {
		if self.is_reftable() {
			let count = format!("-{count}");
			return cli_lines(self.root(), &["log", &count, "--oneline", "--no-decorate"]);
		}
		let repo = self.gix()?;
		self
			.walk_commit_ids("HEAD", count)?
			.into_iter()
			.map(|id| {
				let commit = repo.find_commit(id).map_err(be("git log"))?;
				let short = commit.short_id().map_err(be("git log"))?;
				Ok(format!("{short} {}", commit_subject(&commit).map_err(be("git log"))?))
			})
			.collect()
	}

	/// List commits in `base..head`, oldest first.
	pub fn rev_list_range(&self, base: &str, head: &str) -> Result<Vec<String>> {
		if self.is_reftable() {
			return cli_lines(self.root(), &["rev-list", "--reverse", &format!("{base}..{head}")]);
		}
		let repo = self.gix()?;
		let base_id = rev_id(&repo, base, "git rev-list")?;
		let head_id = rev_id(&repo, head, "git rev-list")?;
		let sorting = gix::revision::walk::Sorting::ByCommitTime(
			gix::traverse::commit::simple::CommitTimeOrder::NewestFirst,
		);
		let mut out = repo
			.rev_walk([head_id])
			.with_hidden([base_id])
			.sorting(sorting)
			.all()
			.map_err(be("git rev-list"))?
			.map(|r| r.map(|i| i.id.to_string()).map_err(be("git rev-list")))
			.collect::<Result<Vec<_>>>()?;
		out.reverse();
		Ok(out)
	}

	/// Return the best common ancestor of `a` and `b`, or `None` when unrelated.
	pub fn merge_base(&self, a: &str, b: &str) -> Result<Option<String>> {
		if self.is_reftable() {
			let args = ["merge-base".to_owned(), a.to_owned(), b.to_owned()];
			let out = cli::run_sync(self.root(), &args, cli::SYNC_TIMEOUT)?;
			return match out.exit_code {
				0 => Ok(nonempty(out.stdout.trim())),
				1 => Ok(None),
				_ => out.into_checked(&args).map(|_| None),
			};
		}
		let repo = self.gix()?;
		let (a_id, b_id) = (rev_id(&repo, a, "git merge-base")?, rev_id(&repo, b, "git merge-base")?);
		repo
			.merge_base(a_id, b_id)
			.map(|id| id.map(|id| id.detach().to_string()))
			.map_err(be("git merge-base"))
	}

	/// List commits touching `file`, newest first.
	pub fn rev_list_touching(&self, rev: &str, file: &str, limit: usize) -> Result<Vec<String>> {
		if self.is_reftable() {
			let max = format!("--max-count={limit}");
			return cli_lines(self.root(), &["rev-list", &max, rev, "--", file]);
		}
		let mut out = Vec::new();
		let repo = self.gix()?;
		for id in self.walk_commit_ids(rev, usize::MAX)? {
			let commit = repo.find_commit(id).map_err(be("git rev-list"))?;
			let current = tree_entry_id(&commit.tree().map_err(be("git rev-list"))?, file)?;
			let parent = commit
				.parent_ids()
				.next()
				.map(|p| {
					let tree = p
						.object()
						.map_err(be("git rev-list"))?
						.into_commit()
						.tree()
						.map_err(be("git rev-list"))?;
					tree_entry_id(&tree, file)
				})
				.transpose()?
				.flatten();
			if current != parent {
				out.push(id.to_string());
				if out.len() == limit {
					break;
				}
			}
		}
		Ok(out)
	}

	/// Read commit identity, parent ids, author, date, and full message.
	pub fn commit_details(&self, rev: &str) -> Result<CommitDetails> {
		if self.is_reftable() {
			let raw = cli_text(self.root(), &[
				"show",
				"-s",
				"--format=%H%x00%P%x00%an%x00%ae%x00%aI%x00%B",
				rev,
			])?;
			return Ok(parse_commit_details(&raw));
		}
		let repo = self.gix()?;
		let commit = repo
			.rev_parse_single(rev)
			.map_err(be("git show"))?
			.object()
			.map_err(be("git show"))?
			.peel_to_commit()
			.map_err(be("git show"))?;
		let author = commit.author().map_err(be("git show"))?;
		let date = author
			.time()
			.map_err(be("git show"))?
			.format(gix::date::time::format::ISO8601_STRICT)
			.map_err(be("git show"))?;
		let raw = commit.message_raw().map_err(be("git show"))?.to_str_lossy();
		Ok(CommitDetails {
			sha:     commit.id.to_string(),
			parents: commit
				.parent_ids()
				.map(|p| p.detach().to_string())
				.collect(),
			author:  CommitAuthor {
				name:  author.name.to_str_lossy().into_owned(),
				email: author.email.to_str_lossy().into_owned(),
				date:  Some(date),
			},
			message: raw
				.strip_suffix('\n')
				.unwrap_or_else(|| raw.as_ref())
				.to_owned(),
		})
	}

	/// List index paths, or untracked paths when `others` is true.
	pub fn ls_files(&self, others: bool, exclude_standard: bool) -> Result<Vec<String>> {
		self.ls_files_at_paths(others, exclude_standard, &BTreeSet::new())
	}

	/// Untracked walks run out of process (falling back on missing git, dubious
	/// ownership, or truncated capture); tracked reads stay in process except
	/// reftable.
	pub(crate) fn ls_files_at_paths(
		&self,
		others: bool,
		exclude_standard: bool,
		paths: &BTreeSet<String>,
	) -> Result<Vec<String>> {
		if self.is_reftable() || others {
			let mut args = vec!["ls-files".to_owned(), "-z".to_owned()];
			if others {
				args.push("--others".to_owned());
			}
			if exclude_standard {
				args.push("--exclude-standard".to_owned());
			}
			if !paths.is_empty() {
				args.push("--".to_owned());
				args.extend(paths.iter().map(|p| literal_pathspec(p)));
			}
			let timeout = if others {
				cli::COMMAND_TIMEOUT
			} else {
				cli::SYNC_TIMEOUT
			};
			match cli_text_owned_capped(self.root(), &args, timeout, path_list_capture_limit()) {
				// Never return a truncated prefix; re-run in-process, or error on
				// reftable.
				Ok(text) if cli::is_truncated(&text) => {
					if self.is_reftable() {
						let msg = "path list exceeded the subprocess capture limit";
						return Err(Error::backend("git ls-files", msg));
					}
				},
				Ok(text) => {
					return Ok(text
						.split('\0')
						.filter(|p| !p.is_empty())
						.map(str::to_owned)
						.collect());
				},
				Err(err) if self.is_reftable() || !cli::prefers_in_process(&err) => return Err(err),
				Err(_) => {},
			}
		}
		let repo = self.gix()?;
		if !others {
			let index = load_index_or_empty(&repo, "git ls-files")?;
			let mut out: Vec<_> = index
				.entries()
				.iter()
				.filter(|e| e.stage() == gix::index::entry::Stage::Unconflicted)
				.map(|e| bytes_to_path(e.path(&index)))
				.filter(|p| paths.is_empty() || paths.iter().any(|w| path_matches(p, w)))
				.collect();
			out.sort();
			out.dedup();
			return Ok(out);
		}
		let mut platform = status_with_fresh_index(&repo, "git ls-files")?
			.untracked_files(gix::status::UntrackedFiles::Files);
		if !exclude_standard {
			platform = platform
				.dirwalk_options(|o| o.emit_ignored(Some(gix::dir::walk::EmissionMode::Matching)));
		}
		let iter = platform
			.into_index_worktree_iter(
				paths
					.iter()
					.map(|p| literal_pathspec(p).into_bytes().into()),
			)
			.map_err(be("git ls-files"))?;
		let mut out = Vec::new();
		for item in iter {
			if let gix::status::index_worktree::Item::DirectoryContents { entry, .. } =
				item.map_err(be("git ls-files"))?
				&& (entry.status == gix::dir::entry::Status::Untracked
					|| (!exclude_standard
						&& matches!(entry.status, gix::dir::entry::Status::Ignored(_))))
			{
				out.push(bytes_to_path(entry.rela_path.as_bstr()));
			}
		}
		out.sort();
		Ok(out)
	}

	/// List blobs, symlinks, and gitlinks of a tree recursively, sorted by path.
	pub fn ls_tree(&self, rev: &str, paths: &[String]) -> Result<Vec<TreeEntry>> {
		if self.is_reftable() {
			let mut args =
				vec!["ls-tree".to_owned(), "-r".to_owned(), "-z".to_owned(), rev.to_owned()];
			if !paths.is_empty() {
				args.push("--".to_owned());
				args.extend(paths.iter().cloned());
			}
			return Ok(cli_text_owned(self.root(), &args, cli::SYNC_TIMEOUT)?
				.split('\0')
				.filter_map(|record| {
					let (meta, path) = record.split_once('\t')?;
					let mut fields = meta.split(' ');
					let mode = u32::from_str_radix(fields.next()?, 8).ok()?;
					matches!(fields.next()?, "blob" | "commit")
						.then(|| TreeEntry { path: path.to_owned(), mode })
				})
				.collect());
		}
		let repo = self.gix()?;
		let tree = repo
			.rev_parse_single(rev)
			.map_err(be("git ls-tree"))?
			.object()
			.map_err(be("git ls-tree"))?
			.peel_to_tree()
			.map_err(be("git ls-tree"))?;
		let mut out: Vec<_> = tree
			.traverse()
			.breadthfirst
			.files()
			.map_err(be("git ls-tree"))?
			.into_iter()
			.filter(|e| e.mode.is_blob() || e.mode.is_link() || e.mode.is_commit())
			.map(|e| TreeEntry {
				path: bytes_to_path(e.filepath.as_bstr()),
				mode: u32::from(e.mode.value()),
			})
			.filter(|e| paths.is_empty() || paths.iter().any(|w| path_matches(&e.path, w)))
			.collect();
		out.sort_by(|a, b| a.path.cmp(&b.path));
		Ok(out)
	}

	/// List checked-out submodule paths recursively.
	pub fn submodule_paths(&self) -> Result<Vec<String>> {
		let mut out = Vec::new();
		let mut queue = VecDeque::from([(self.root().to_owned(), String::new())]);
		while let Some((root, prefix)) = queue.pop_front() {
			for path in parse_gitmodules(&root.join(".gitmodules")) {
				let full = root.join(&path);
				if !full.join(".git").exists() {
					continue;
				}
				let joined = if prefix.is_empty() {
					path
				} else {
					format!("{prefix}/{path}")
				};
				out.push(joined.clone());
				queue.push_back((full, joined));
			}
		}
		Ok(out)
	}

	/// Read an object or `rev:path` blob, with an optional byte cap.
	pub fn show_blob(&self, spec: &str, max_bytes: Option<usize>) -> Result<ShowResult> {
		if self.is_reftable() {
			return Ok(cap_bytes(cli_text(self.root(), &["show", spec])?.into_bytes(), max_bytes));
		}
		let repo = self.gix()?;
		let not_found = |_| Error::ObjectNotFound { spec: spec.to_owned() };
		let mut blob = repo
			.rev_parse_single(spec)
			.map_err(not_found)?
			.object()
			.map_err(not_found)?
			.try_into_blob()
			.map_err(not_found)?;
		Ok(cap_bytes(blob.take_data(), max_bytes))
	}

	/// Whether changing `path` from `before` to `after` matches exactly what
	/// HEAD's latest non-commit reflog move wrote there.
	pub fn checked_out(
		&self,
		path: &str,
		before: Option<&[u8]>,
		after: Option<&[u8]>,
	) -> Result<bool> {
		const OP: &str = "git ls-tree";
		if self.is_reftable() {
			return Ok(false);
		}
		let repo = self.gix()?;
		let mut head = repo.head().map_err(be(OP))?;
		if head.is_unborn() {
			return Ok(false);
		}
		let latest = match head.log_iter().rev().map_err(be(OP))? {
			Some(mut lines) => lines.next().transpose().map_err(be(OP))?,
			None => None,
		};
		let Some(latest) = latest.filter(|entry| !entry.message.starts_with(b"commit")) else {
			return Ok(false);
		};
		let blob_at = |tree: &gix::Tree<'_>| -> Result<Option<gix::ObjectId>> {
			Ok(tree
				.lookup_entry_by_path(path)
				.map_err(be(OP))?
				.filter(|e| e.mode().is_blob())
				.map(|e| e.object_id()))
		};
		let previous = if latest.previous_oid.is_null() {
			None
		} else {
			let prev_tree = repo
				.find_commit(latest.previous_oid)
				.map_err(be(OP))?
				.tree()
				.map_err(be(OP))?;
			blob_at(&prev_tree)?
		};
		let replaced = match (before, previous) {
			(None, None) => true,
			(Some(data), Some(id)) => staged_blob_is(&repo, path, data, |staged| staged == id)?,
			_ => false,
		};
		if !replaced {
			return Ok(false);
		}
		let current = blob_at(
			&head
				.peel_to_commit()
				.map_err(be(OP))?
				.tree()
				.map_err(be(OP))?,
		)?;
		match (after, current) {
			(Some(data), Some(id)) => staged_blob_is(&repo, path, data, |staged| staged == id),
			(None, None) => Ok(load_index_or_empty(&repo, OP)?
				.entry_by_path(path.as_bytes().as_bstr())
				.is_none()),
			_ => Ok(false),
		}
	}

	/// Resolve Git LFS's local object directory.
	pub fn lfs_media_dir(&self) -> Result<Option<PathBuf>> {
		let base = self.info().common_dir.clone();
		Ok(Some(match self.config_get("lfs.storage")? {
			Some(value) => {
				let path = PathBuf::from(value);
				if path.is_absolute() {
					path
				} else {
					base.join(path)
				}
			},
			None => base.join("lfs").join("objects"),
		}))
	}

	/// Return the filesystem target whose metadata changes when HEAD moves.
	pub fn head_watch_target(&self) -> PathBuf {
		if self.is_reftable() {
			self.info().git_dir.join("reftable")
		} else {
			self.info().head_path.clone()
		}
	}

	fn read_ref(&self, name: &str) -> Result<Option<String>> {
		if !valid_ref_path(name) {
			return Ok(None);
		}
		if self.is_reftable() {
			if let Some(target) = cli_try(self.root(), &["symbolic-ref", name])? {
				return Ok(Some(format!("ref: {target}")));
			}
			return cli_try(self.root(), &["rev-parse", "--verify", name]);
		}
		let dirs = [&self.info().git_dir, &self.info().common_dir];
		for dir in dirs {
			if let Ok(value) = std::fs::read_to_string(dir.join(name))
				&& let Some(value) = nonempty(value.trim())
			{
				return Ok(Some(value));
			}
		}
		Ok(dirs
			.into_iter()
			.find_map(|dir| lookup_packed_ref(dir, name)))
	}

	fn peel_symbolic(&self, mut value: Option<String>) -> Result<Option<String>> {
		let mut seen = HashSet::new();
		while let Some(current) = value {
			let Some(target) = current.strip_prefix("ref:").map(str::trim) else {
				return Ok(Some(current));
			};
			if !seen.insert(target.to_owned()) {
				return Ok(None);
			}
			value = self.read_ref(target)?;
		}
		Ok(None)
	}

	/// First `limit` commits reachable from `rev`, newest first.
	fn walk_commit_ids(&self, rev: &str, limit: usize) -> Result<Vec<gix::ObjectId>> {
		let repo = self.gix()?;
		let id = rev_id(&repo, rev, "git rev-list")?;
		let sorting = gix::revision::walk::Sorting::ByCommitTime(
			gix::traverse::commit::simple::CommitTimeOrder::NewestFirst,
		);
		repo
			.rev_walk([id])
			.sorting(sorting)
			.all()
			.map_err(be("git rev-list"))?
			.take(limit)
			.map(|item| item.map(|info| info.id).map_err(be("git rev-list")))
			.collect()
	}
}

fn rev_id(repo: &gix::Repository, rev: &str, ctx: &'static str) -> Result<gix::ObjectId> {
	Ok(repo.rev_parse_single(rev).map_err(be(ctx))?.detach())
}

/// Fast path avoids the clean pipeline when raw bytes already hash to
/// `matches`.
fn staged_blob_is(
	repo: &gix::Repository,
	path: &str,
	data: &[u8],
	matches: impl Fn(gix::ObjectId) -> bool,
) -> Result<bool> {
	const OP: &str = "git hash-object";
	let blob_id = |d: &[u8]| {
		gix::objs::compute_hash(repo.object_hash(), gix::objs::Kind::Blob, d).map_err(be(OP))
	};
	if matches(blob_id(data)?) {
		return Ok(true);
	}
	let staged = WorktreeFilter::renormalizing(repo, OP)?.worktree_to_git(path, data.to_vec())?;
	Ok(matches(blob_id(&staged)?))
}

fn nonempty(value: &str) -> Option<String> {
	(!value.is_empty()).then(|| value.to_owned())
}

fn valid_ref_path(name: &str) -> bool {
	!name.is_empty()
		&& !name.starts_with('/')
		&& !name.contains('\\')
		&& name.split('/').all(|c| !matches!(c, "" | "." | ".."))
}

fn bytes_to_path(value: &gix::bstr::BStr) -> String {
	value.to_str_lossy().into_owned()
}

fn parse_head_target(content: &str) -> std::result::Result<&str, Option<String>> {
	let value = content.trim();
	value
		.strip_prefix("ref:")
		.map(str::trim)
		.ok_or_else(|| nonempty(value))
}

fn lookup_packed_ref(dir: &Path, name: &str) -> Option<String> {
	std::fs::read_to_string(dir.join("packed-refs"))
		.ok()?
		.lines()
		.map(str::trim)
		.filter(|l| !l.is_empty() && !l.starts_with(['#', '^']))
		.filter_map(|l| l.split_once(' '))
		.find_map(|(sha, ref_name)| (ref_name == name).then(|| sha.to_owned()))
}

fn dir_contains_file(dir: &Path) -> bool {
	let Ok(entries) = std::fs::read_dir(dir) else {
		return false;
	};
	entries.flatten().any(|entry| match entry.file_type() {
		Ok(kind) if kind.is_dir() => dir_contains_file(&entry.path()),
		Ok(_) => true,
		Err(_) => false,
	})
}

fn cli_try(cwd: &Path, args: &[&str]) -> Result<Option<String>> {
	let owned: Vec<_> = args.iter().map(|v| (*v).to_owned()).collect();
	let out = cli::run_sync(cwd, &owned, cli::SYNC_TIMEOUT)?;
	Ok(if out.exit_code == 0 {
		nonempty(out.stdout.trim())
	} else {
		None
	})
}

fn cli_text(cwd: &Path, args: &[&str]) -> Result<String> {
	let owned: Vec<_> = args.iter().map(|v| (*v).to_owned()).collect();
	cli_text_owned(cwd, &owned, cli::SYNC_TIMEOUT)
}

fn cli_text_owned(cwd: &Path, args: &[String], timeout: std::time::Duration) -> Result<String> {
	Ok(cli::run_sync(cwd, args, timeout)?
		.into_checked(args)?
		.stdout)
}

fn cli_text_owned_capped(
	cwd: &Path,
	args: &[String],
	timeout: std::time::Duration,
	limit: usize,
) -> Result<String> {
	Ok(cli::run_sync_capped(cwd, args, timeout, limit)?
		.into_checked(args)?
		.stdout)
}

#[cfg(test)]
fn path_list_capture_limit() -> usize {
	tests::CAPTURE_LIMIT.get()
}

#[cfg(not(test))]
const fn path_list_capture_limit() -> usize {
	cli::OUTPUT_LIMIT_BYTES
}

fn cli_lines(cwd: &Path, args: &[&str]) -> Result<Vec<String>> {
	Ok(cli_text(cwd, args)?
		.lines()
		.filter(|s| !s.is_empty())
		.map(str::to_owned)
		.collect())
}

fn quote_path(path: &str) -> String {
	if path
		.bytes()
		.all(|b| (0x20..0x7f).contains(&b) && b != b'"' && b != b'\\')
	{
		return path.to_owned();
	}
	let mut out = String::from("\"");
	for byte in path.bytes() {
		match byte {
			b'\\' => out.push_str("\\\\"),
			b'"' => out.push_str("\\\""),
			b'\n' => out.push_str("\\n"),
			b'\r' => out.push_str("\\r"),
			b'\t' => out.push_str("\\t"),
			0x20..=0x7e => out.push(char::from(byte)),
			_ => {
				let _ = write!(out, "\\{byte:03o}");
			},
		}
	}
	out.push('"');
	out
}

fn version_key(value: &str) -> Vec<(bool, String)> {
	value
		.split_inclusive(|c: char| c.is_ascii_digit())
		.map(|s| {
			let digits = s.trim_matches(|c: char| !c.is_ascii_digit());
			let key = if digits.is_empty() {
				s.to_owned()
			} else {
				format!("{:020}", digits.parse::<u64>().unwrap_or(u64::MAX))
			};
			(!digits.is_empty(), key)
		})
		.collect()
}

fn entry_from_head(path: PathBuf, head: &HeadState) -> WorktreeEntry {
	WorktreeEntry {
		path,
		head: head.commit().map(str::to_owned),
		branch: match head {
			HeadState::Ref { ref_name, .. } => Some(ref_name.clone()),
			HeadState::Detached { .. } => None,
		},
		detached: matches!(head, HeadState::Detached { .. }),
	}
}

fn parse_head_with_refs(head_path: &Path, common_dir: &Path) -> Result<HeadState> {
	let content = std::fs::read_to_string(head_path)?;
	Ok(match parse_head_target(&content) {
		Ok(name) => {
			let commit = std::fs::read_to_string(common_dir.join(name))
				.ok()
				.and_then(|v| nonempty(v.trim()))
				.or_else(|| lookup_packed_ref(common_dir, name));
			HeadState::Ref {
				ref_name: name.to_owned(),
				branch: name.strip_prefix("refs/heads/").map(str::to_owned),
				commit,
			}
		},
		Err(commit) => HeadState::Detached { commit },
	})
}

fn parse_worktree_cli(raw: &str) -> Vec<WorktreeEntry> {
	raw.split("\n\n")
		.filter_map(|record| {
			let (mut path, mut head, mut branch, mut detached) = (None, None, None, false);
			for line in record.lines() {
				if let Some(v) = line.strip_prefix("worktree ") {
					path = Some(PathBuf::from(v));
				} else if let Some(v) = line.strip_prefix("HEAD ") {
					head = nonempty(v);
				} else if let Some(v) = line.strip_prefix("branch ") {
					branch = nonempty(v);
				} else if line == "detached" {
					detached = true;
				}
			}
			path.map(|path| WorktreeEntry { path, head, branch, detached })
		})
		.collect()
}

fn commit_subject(commit: &gix::Commit<'_>) -> gix::Result<String> {
	Ok(commit
		.message()?
		.title
		.to_str_lossy()
		.trim_end_matches('\n')
		.to_owned())
}

fn tree_entry_id(tree: &gix::Tree<'_>, path: &str) -> Result<Option<String>> {
	Ok(tree
		.lookup_entry_by_path(path)
		.map_err(be("git rev-list"))?
		.map(|e| e.id().detach().to_string()))
}

fn parse_commit_details(raw: &str) -> CommitDetails {
	let mut f = raw.splitn(6, '\0');
	let sha = f.next().unwrap_or_default().to_owned();
	let parents = f
		.next()
		.unwrap_or_default()
		.split_whitespace()
		.map(str::to_owned)
		.collect();
	let name = f.next().unwrap_or_default().to_owned();
	let email = f.next().unwrap_or_default().to_owned();
	let date = f.next().and_then(nonempty);
	let msg = f.next().unwrap_or_default();
	CommitDetails {
		sha,
		parents,
		author: CommitAuthor { name, email, date },
		message: msg.strip_suffix('\n').unwrap_or(msg).to_owned(),
	}
}

pub(crate) fn literal_pathspec(path: &str) -> String {
	format!(":(literal){path}")
}

/// Only plain relative `path =` entries are accepted from `.gitmodules`.
fn parse_gitmodules(path: &Path) -> Vec<String> {
	let Ok(content) = std::fs::read_to_string(path) else {
		return Vec::new();
	};
	content
		.lines()
		.filter_map(|line| {
			let (key, value) = line.trim().split_once('=')?;
			let value = value.trim();
			let plain = Path::new(value)
				.components()
				.all(|c| matches!(c, std::path::Component::Normal(_)));
			(key.trim().eq_ignore_ascii_case("path") && !value.is_empty() && plain)
				.then(|| value.to_owned())
		})
		.collect()
}

fn cap_bytes(mut bytes: Vec<u8>, max: Option<usize>) -> ShowResult {
	let truncated = max.is_some_and(|cap| bytes.len() > cap);
	if let Some(cap) = max {
		bytes.truncate(cap);
	}
	ShowResult { bytes, truncated }
}

/// Load a repo-local git config file resolving only its `[include]` /
/// `[includeIf]`.
fn load_local_config(path: PathBuf, common_dir: &Path) -> Result<Option<gix::config::File>> {
	match std::fs::metadata(&path) {
		Ok(_) => {},
		Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
		Err(err) => return Err(Error::backend("git config", err)),
	}
	let mut config = gix::config::File::from_path_no_includes(path, gix::config::Source::Local)
		.map_err(be("git config"))?;
	let home_dir = std::env::var_os("HOME")
		.or_else(|| std::env::var_os("USERPROFILE"))
		.map(PathBuf::from);
	let head_ref = std::fs::read_to_string(common_dir.join("HEAD"))
		.ok()
		.and_then(|head| parse_head_target(&head).ok().map(str::to_owned))
		.and_then(|target| gix::refs::FullName::try_from(target).ok());
	let interpolate = gix::config::path::interpolate::Context {
		git_install_dir: None,
		home_dir:        home_dir.as_deref(),
		home_for_user:   Some(gix::config::path::interpolate::home_for_user),
	};
	let conditional = gix::config::file::includes::conditional::Context {
		git_dir:     Some(common_dir),
		branch_name: head_ref.as_ref().map(gix::refs::FullName::as_ref),
	};
	let options = gix::config::file::init::Options {
		includes: gix::config::file::includes::Options::follow(interpolate, conditional).strict(),
		..Default::default()
	};
	config.resolve_includes(options).map_err(be("git config"))?;
	Ok(Some(config))
}

#[cfg(test)]
mod tests {
	use std::{fs, process::Command};

	use tempfile::TempDir;

	use super::*;

	type TestResult = std::result::Result<(), Box<dyn std::error::Error>>;

	fn git(cwd: &Path, args: &[&str]) -> std::result::Result<String, Box<dyn std::error::Error>> {
		let output = Command::new("git").current_dir(cwd).args(args).output()?;
		if !output.status.success() {
			return Err(
				format!("git {} failed: {}", args.join(" "), String::from_utf8_lossy(&output.stderr))
					.into(),
			);
		}
		Ok(String::from_utf8(output.stdout)?)
	}

	fn repo() -> std::result::Result<(TempDir, GitRepo), Box<dyn std::error::Error>> {
		let dir = tempfile::tempdir()?;
		git(dir.path(), &["init", "-b", "main"])?;
		git(dir.path(), &["config", "user.name", "Test User"])?;
		git(dir.path(), &["config", "user.email", "test@example.com"])?;
		let repo = GitRepo::require(dir.path())?;
		Ok((dir, repo))
	}

	fn commit(cwd: &Path, name: &str, contents: &str, subject: &str) -> TestResult {
		fs::write(cwd.join(name), contents)?;
		git(cwd, &["add", name])?;
		git(cwd, &["commit", "-m", subject])?;
		Ok(())
	}

	#[test]
	fn checked_out_matches_only_what_heads_latest_move_wrote() -> TestResult {
		let (dir, repo) = repo()?;
		let root = dir.path();
		commit(root, "f.txt", "one\n", "one")?;
		commit(root, "gone.txt", "gone\n", "gone")?;
		commit(root, "f.txt", "two\n", "two")?;
		let one = Some(b"one\n".as_slice());
		let two = Some(b"two\n".as_slice());

		// A commit wrote f.txt: content written and committed in one run is a
		// change.
		assert!(!repo.checked_out("f.txt", one, two)?);

		// A checkout rewrote f.txt and removed gone.txt, exactly as the move did.
		git(root, &["checkout", "-q", "--detach", "HEAD~2"])?;
		assert!(repo.checked_out("f.txt", two, one)?);
		assert!(repo.checked_out("gone.txt", Some(b"gone\n"), None)?);
		// Restoring HEAD's content over other content is not what the move did.
		assert!(!repo.checked_out("f.txt", Some(b"uncommitted\n"), one)?);
		// Deleting an untracked file is never Git's.
		assert!(!repo.checked_out("draft.txt", Some(b"gone\n"), None)?);

		// `reset --hard` over uncommitted work does not move HEAD: the discard
		// counts.
		git(root, &["reset", "-q", "--hard"])?;
		assert!(!repo.checked_out("f.txt", Some(b"uncommitted\n"), one)?);

		// A new worktree's files are its HEAD's, created where no previous HEAD
		// was.
		let added = root.join("added");
		git(root, &["worktree", "add", "-q", "--detach", "added", "main"])?;
		let worktree = GitRepo::require(&added)?;
		assert!(worktree.checked_out("f.txt", None, two)?);
		assert!(!worktree.checked_out("f.txt", None, one)?);
		Ok(())
	}

	#[test]
	fn operation_kind_names_state_files_and_distinguishes_am_from_rebase() -> TestResult {
		let (_dir, repo) = repo()?;
		let git_dir = &repo.info().git_dir;
		assert_eq!(repo.operation_kind()?, None);
		assert!(!repo.operation_in_progress()?);
		for (marker, kind) in
			[("MERGE_HEAD", "merge"), ("CHERRY_PICK_HEAD", "cherry-pick"), ("REVERT_HEAD", "revert")]
		{
			fs::write(git_dir.join(marker), "")?;
			assert_eq!(repo.operation_kind()?, Some(kind));
			assert!(repo.operation_in_progress()?);
			fs::remove_file(git_dir.join(marker))?;
		}
		fs::create_dir(git_dir.join("rebase-merge"))?;
		assert_eq!(repo.operation_kind()?, Some("rebase"));
		assert!(repo.operation_in_progress()?);
		fs::remove_dir(git_dir.join("rebase-merge"))?;
		fs::create_dir(git_dir.join("rebase-apply"))?;
		assert_eq!(repo.operation_kind()?, Some("rebase"));
		assert!(repo.operation_in_progress()?);
		fs::write(git_dir.join("rebase-apply/applying"), "")?;
		assert_eq!(repo.operation_kind()?, Some("am"));
		assert!(repo.operation_in_progress()?);
		fs::remove_dir_all(git_dir.join("rebase-apply"))?;
		// Git can retain REBASE_HEAD after the rebase has finished.
		fs::write(git_dir.join("REBASE_HEAD"), "")?;
		assert_eq!(repo.operation_kind()?, None);
		assert!(!repo.operation_in_progress()?);
		// Multi-commit cherry-pick/revert sequencer without
		// CHERRY_PICK_HEAD/REVERT_HEAD.
		fs::create_dir_all(git_dir.join("sequencer"))?;
		fs::write(git_dir.join("sequencer/todo"), "pick deadbeef\n")?;
		assert_eq!(repo.operation_kind()?, Some("cherry-pick"));
		fs::write(git_dir.join("CHERRY_PICK_HEAD"), "deadbeef\n")?;
		assert_eq!(repo.operation_kind()?, Some("cherry-pick"));
		fs::remove_file(git_dir.join("CHERRY_PICK_HEAD"))?;
		fs::write(git_dir.join("sequencer/todo"), "revert deadbeef\n")?;
		assert_eq!(repo.operation_kind()?, Some("revert"));
		fs::remove_dir_all(git_dir.join("sequencer"))?;
		Ok(())
	}

	#[test]
	fn operation_kind_detects_unmerged_index_without_state_files() -> TestResult {
		let (dir, repo) = repo()?;
		let root = dir.path();
		commit(root, "conflict.txt", "base\n", "base")?;
		fs::write(root.join("conflict.txt"), "stashed\n")?;
		git(root, &["stash", "push", "-m", "stashed"])?;
		commit(root, "conflict.txt", "main\n", "main")?;
		assert!(git(root, &["stash", "pop"]).is_err());
		assert!(!git(root, &["ls-files", "--unmerged"])?.is_empty());
		for marker in
			["MERGE_HEAD", "CHERRY_PICK_HEAD", "REVERT_HEAD", "rebase-merge", "rebase-apply"]
		{
			assert!(!repo.info().git_dir.join(marker).exists());
		}
		assert_eq!(repo.operation_kind()?, Some("unmerged-index"));
		assert!(repo.operation_in_progress()?);
		fs::write(root.join("conflict.txt"), "resolved\n")?;
		git(root, &["add", "conflict.txt"])?;
		assert_eq!(repo.operation_kind()?, None);
		assert!(!repo.operation_in_progress()?);
		Ok(())
	}

	#[test]
	fn bounded_logs_read_only_the_requested_prefix_like_git_log() -> TestResult {
		let (dir, repo) = repo()?;
		commit(dir.path(), "one", "one\n", "first")?;
		let first = repo.head_sha()?.ok_or("missing HEAD")?;
		commit(dir.path(), "two", "two\n", "second")?;
		commit(dir.path(), "three", "three\n", "third")?;
		assert_eq!(repo.log_subjects(1)?, ["third"]);
		assert!(repo.log_subjects(0)?.is_empty());
		assert!(repo.log_onelines(0)?.is_empty());
		assert_eq!(
			repo.log_onelines(1)?,
			git(dir.path(), &["log", "-1", "--oneline", "--no-decorate"])?
				.lines()
				.map(str::to_owned)
				.collect::<Vec<_>>()
		);
		fs::remove_file(
			dir.path()
				.join(".git/objects")
				.join(&first[..2])
				.join(&first[2..]),
		)?;
		// A fresh handle cannot satisfy the missing ancestor from an object
		// cache. A prefix that stops before it never reads it, as `git log -1`
		// does not; a walk that reaches it reports it.
		let repo = GitRepo::require(dir.path())?;
		assert_eq!(repo.log_subjects(1)?, ["third"]);
		assert_eq!(repo.log_onelines(1)?.len(), 1);
		assert!(repo.log_subjects(0)?.is_empty());
		for result in [repo.log_subjects(3), repo.log_onelines(3)] {
			assert!(matches!(result, Err(Error::Backend { context: "git rev-list", .. })));
		}
		Ok(())
	}

	#[test]
	fn submodule_paths_skip_escaping_and_self_referential_entries() -> TestResult {
		let outer = tempfile::tempdir()?;
		let root = outer.path().join("root");
		fs::create_dir_all(root.join("sub"))?;
		fs::create_dir_all(outer.path().join("victim"))?;
		git(&root, &["init", "-q"])?;
		git(&root.join("sub"), &["init", "-q"])?;
		git(&outer.path().join("victim"), &["init", "-q"])?;
		// `.` and `a/..` would re-enqueue the root forever; `../victim` and the
		// absolute path point at a real checkout outside the repository.
		let absolute = outer.path().join("victim");
		fs::write(
			root.join(".gitmodules"),
			format!(
				"[submodule \"self\"]\n\tpath = .\n[submodule \"up\"]\n\tpath = sub/..\n[submodule \
				 \"escape\"]\n\tpath = ../victim\n[submodule \"abs\"]\n\tpath = {}\n[submodule \
				 \"sub\"]\n\tpath = sub\n",
				absolute.display()
			),
		)?;
		assert_eq!(GitRepo::require(&root)?.submodule_paths()?, ["sub"]);
		Ok(())
	}

	thread_local! {
		/// Retention cap consulted by [`path_list_capture_limit`]; per-thread so
		/// lowering it here cannot truncate captures in concurrent tests.
		pub(super) static CAPTURE_LIMIT: std::cell::Cell<usize> =
			const { std::cell::Cell::new(super::super::cli::OUTPUT_LIMIT_BYTES) };
	}

	/// Run `f` with the path-list capture cap lowered to `limit`.
	fn with_capture_limit<R>(limit: usize, f: impl FnOnce() -> R) -> R {
		struct Restore(usize);
		impl Drop for Restore {
			fn drop(&mut self) {
				CAPTURE_LIMIT.set(self.0);
			}
		}
		let _restore = Restore(CAPTURE_LIMIT.get());
		CAPTURE_LIMIT.set(limit);
		f()
	}

	/// Create `count` untracked files whose combined path bytes exceed any small
	/// capture cap, and return them in the order git reports.
	fn untracked_fixture(
		root: &Path,
		count: usize,
	) -> std::result::Result<Vec<String>, Box<dyn std::error::Error>> {
		let mut expected = Vec::with_capacity(count);
		for index in 0..count {
			let name = format!("{}-{index:03}.txt", "u".repeat(40));
			fs::write(root.join(&name), "x")?;
			expected.push(name);
		}
		expected.sort();
		Ok(expected)
	}

	#[test]
	fn is_dirty_answers_from_a_capped_capture() -> TestResult {
		let (dir, repo) = repo()?;
		let root = dir.path();
		commit(root, "tracked", "tracked\n", "tracked")?;
		assert!(!repo.is_dirty()?);

		// Enough entries that the porcelain rendering outgrows
		// DIRTY_PROBE_CAPTURE_LIMIT, so the answer has to survive a capture that
		// was cut short rather than depend on reading the whole listing.
		untracked_fixture(root, 150)?;
		let full = repo.status_porcelain(&StatusOptions::default())?;
		assert!(
			full.len() > DIRTY_PROBE_CAPTURE_LIMIT,
			"fixture must outgrow the probe cap, got {} bytes",
			full.len()
		);
		assert!(repo.is_dirty()?);
		Ok(())
	}

	#[test]
	fn ls_files_returns_every_untracked_path_when_the_capture_truncates() -> TestResult {
		let (dir, repo) = repo()?;
		let root = dir.path();
		commit(root, "tracked", "tracked\n", "tracked")?;
		let expected = untracked_fixture(root, 60)?;
		// Pin the precondition: at this cap the subprocess capture really is cut
		// short, so the equality below is evidence of the in-process retry and
		// not of a capture that happened to fit.
		let capped = cli_text_owned_capped(
			root,
			&["ls-files".to_owned(), "-z".to_owned(), "--others".to_owned()],
			super::super::cli::SYNC_TIMEOUT,
			256,
		)?;
		assert!(super::super::cli::is_truncated(&capped), "fixture must overflow the cap");

		let listed = with_capture_limit(256, || repo.ls_files(true, true))?;
		assert_eq!(listed, expected);
		Ok(())
	}

	/// Initialize a reftable repository, or report that this git cannot.
	///
	/// `--ref-format` arrived in git 2.45. There is no way to fake the fixture
	/// on an older binary: writing `extensions.refstorage = reftable` by hand
	/// makes git reject the repository outright, so every command in the test
	/// would fail for the wrong reason.
	fn init_reftable(root: &Path) -> std::result::Result<bool, Box<dyn std::error::Error>> {
		let out = Command::new("git")
			.current_dir(root)
			.args(["init", "-q", "-b", "main", "--ref-format=reftable"])
			.output()?;
		if out.status.success() {
			return Ok(true);
		}
		let stderr = String::from_utf8_lossy(&out.stderr);
		if stderr.contains("ref-format") {
			eprintln!("skipping reftable coverage: this git has no --ref-format ({})", stderr.trim());
			return Ok(false);
		}
		Err(format!("git init --ref-format=reftable failed: {stderr}").into())
	}

	#[test]
	fn reftable_ls_files_errors_rather_than_returning_a_truncated_prefix() -> TestResult {
		let dir = tempfile::tempdir()?;
		let root = dir.path();
		if !init_reftable(root)? {
			return Ok(());
		}
		git(root, &["config", "user.name", "Test User"])?;
		git(root, &["config", "user.email", "test@example.com"])?;
		let repo = GitRepo::require(root)?;
		assert!(repo.is_reftable(), "fixture must use reftable ref storage");
		let expected = untracked_fixture(root, 60)?;

		// Uncapped, the reftable repo reads through the same CLI path.
		assert_eq!(repo.ls_files(true, true)?, expected);

		// Capped, there is no in-process walk to fall back to, so a short list
		// must surface as an error instead of a silent prefix.
		let err = with_capture_limit(256, || repo.ls_files(true, true))
			.expect_err("truncated reftable listing must fail");
		assert!(err.to_string().contains("capture limit"), "unexpected error: {err}");
		Ok(())
	}

	#[test]
	fn read_head_branch_detached_unborn_and_packed() -> TestResult {
		let (dir, repo) = repo()?;
		assert_eq!(repo.head()?, HeadState::Ref {
			ref_name: "refs/heads/main".to_owned(),
			branch:   Some("main".to_owned()),
			commit:   None,
		});
		commit(dir.path(), "one", "one\n", "one")?;
		let sha = git(dir.path(), &["rev-parse", "HEAD"])?.trim().to_owned();
		assert_eq!(repo.head_sha()?, Some(sha.clone()));
		git(dir.path(), &["pack-refs", "--all", "--prune"])?;
		assert_eq!(repo.head_sha()?, Some(sha.clone()));
		git(dir.path(), &["checkout", "--detach"])?;
		assert_eq!(repo.head()?, HeadState::Detached { commit: Some(sha) });
		assert_eq!(repo.current_branch()?, None);
		Ok(())
	}

	#[test]
	fn merge_base_resolves_rejects_and_errors() -> TestResult {
		let (dir, repo) = repo()?;
		let root = dir.path();
		commit(root, "base", "base\n", "base")?;
		let fork = git(root, &["rev-parse", "HEAD"])?.trim().to_owned();

		git(root, &["checkout", "-b", "feature"])?;
		commit(root, "feature", "feature\n", "feature")?;
		git(root, &["checkout", "main"])?;
		commit(root, "advance", "advance\n", "advance")?;

		// Divergent branches share the fork commit as their merge base.
		assert_eq!(repo.merge_base("main", "feature")?, Some(fork));

		// Orphan branch has no common ancestor: `None`, not an error.
		git(root, &["checkout", "--orphan", "orphan"])?;
		git(root, &["rm", "-rf", "."])?;
		commit(root, "other", "other\n", "orphan")?;
		assert_eq!(repo.merge_base("main", "orphan")?, None);

		// A missing ref is a fatal failure, never reported as "no merge base".
		assert!(repo.merge_base("main", "does-not-exist").is_err());
		Ok(())
	}
	#[test]
	fn read_status_porcelain_survives_output_larger_than_pipe_buffer() -> TestResult {
		let (dir, repo) = repo()?;
		commit(dir.path(), "seed", "seed\n", "initial")?;
		// >64 KiB of porcelain output: the sync CLI runner used to poll
		// `try_wait` without draining the pipes, so a chatty child blocked on
		// a full pipe and died as a spurious `CliTimeout`.
		for i in 0..3000 {
			fs::write(
				dir.path()
					.join(format!("untracked-scratch-file-{i:04}.txt")),
				"x\n",
			)?;
		}
		let text = repo.status_porcelain(&StatusOptions {
			untracked: UntrackedMode::All,
			..Default::default()
		})?;
		assert_eq!(text.lines().count(), 3000);
		Ok(())
	}

	#[test]
	fn read_status_matches_porcelain_oracle() -> TestResult {
		let (dir, repo) = repo()?;
		commit(dir.path(), "rename-me", "rename\n", "initial")?;
		fs::write(dir.path().join("staged"), "staged\n")?;
		git(dir.path(), &["add", "staged"])?;
		fs::write(dir.path().join("staged"), "staged\nmodified\n")?;
		git(dir.path(), &["mv", "rename-me", "renamed"])?;
		fs::write(dir.path().join("untracked"), "new\n")?;
		// Intent-to-add (`git add -N`) must surface as an unstaged addition
		// (` A`); it was previously skipped and invisible to the git TUI.
		fs::write(dir.path().join("promised"), "promised\n")?;
		git(dir.path(), &["add", "-N", "promised"])?;
		// An untracked DIRECTORY must collapse to one entry (git porcelain
		// default) — the status line summary counted 25 instead of 5 on a
		// real repo when this used per-file emission.
		fs::create_dir(dir.path().join("newdir"))?;
		fs::write(dir.path().join("newdir").join("a"), "a\n")?;
		fs::write(dir.path().join("newdir").join("b"), "b\n")?;
		// Directories containing no files anywhere beneath them are invisible
		// to `git status`, even when nested (regression: phantom `?? undefined/`
		// entries for empty scaffold dirs).
		fs::create_dir_all(dir.path().join("empty").join("nested"))?;
		let expected = git(dir.path(), &["status", "--porcelain", "--untracked-files=normal"])?;
		let actual = repo.status_porcelain(&StatusOptions::default())?;
		assert_eq!(actual.as_bytes(), expected.as_bytes());
		// The in-process gitoxide fallback (hosts without a git binary) must
		// render the same bytes as the CLI-first public path.
		let fallback = repo.status_porcelain_gix(&StatusOptions::default())?;
		assert_eq!(fallback.as_bytes(), expected.as_bytes());
		assert_eq!(repo.status_summary()?, StatusSummary {
			staged:    2,
			unstaged:  2,
			untracked: 2,
		});
		Ok(())
	}

	#[test]
	fn read_range_is_oldest_first_and_config_is_trimmed() -> TestResult {
		let (dir, repo) = repo()?;
		commit(dir.path(), "one", "one\n", "one")?;
		let base = git(dir.path(), &["rev-parse", "HEAD"])?.trim().to_owned();
		commit(dir.path(), "two", "two\n", "two")?;
		let second = git(dir.path(), &["rev-parse", "HEAD"])?.trim().to_owned();
		commit(dir.path(), "three", "three\n", "three")?;
		let third = git(dir.path(), &["rev-parse", "HEAD"])?.trim().to_owned();
		assert_eq!(repo.rev_list_range(&base, "HEAD")?, vec![second, third]);
		git(dir.path(), &["config", "custom.value", "  configured  "])?;
		assert_eq!(repo.config_get("custom.value")?, Some("configured".to_owned()));
		assert_eq!(repo.config_get("custom.missing")?, None);
		Ok(())
	}

	#[test]
	fn read_objects_logs_and_refs() -> TestResult {
		let (dir, repo) = repo()?;
		commit(dir.path(), "one", "one\n", "first subject")?;
		let first = repo.head_sha()?.ok_or("missing HEAD")?;
		commit(dir.path(), "two", "two\n", "second subject")?;
		let second = repo.head_sha()?.ok_or("missing HEAD")?;
		git(dir.path(), &["tag", "-a", "v1.2.0", "-m", "release", "HEAD"])?;

		assert_eq!(repo.resolve_ref("main")?, Some(second.clone()));
		assert!(repo.ref_exists("refs/heads/main")?);
		assert_eq!(repo.tags_at("HEAD")?, vec!["v1.2.0"]);
		assert_eq!(repo.list_branches(false)?, vec!["main"]);
		assert_eq!(repo.log_subjects(2)?, vec!["second subject", "first subject"]);
		let expected_onelines: Vec<_> =
			git(dir.path(), &["log", "-2", "--oneline", "--no-decorate"])?
				.lines()
				.map(str::to_owned)
				.collect();
		assert_eq!(repo.log_onelines(2)?, expected_onelines);
		assert_eq!(repo.rev_list_touching("HEAD", "two", 10)?, vec![second.clone()]);
		assert_eq!(repo.ls_tree("HEAD", &[])?, vec![
			TreeEntry { path: "one".to_owned(), mode: 0o100644 },
			TreeEntry { path: "two".to_owned(), mode: 0o100644 },
		]);
		let shown = repo.show_blob("HEAD:two", Some(3))?;
		assert_eq!(shown.bytes, b"two");
		assert!(shown.truncated);
		let details = repo.commit_details("HEAD")?;
		assert_eq!(details.sha, second);
		assert_eq!(details.parents, vec![first]);
		assert_eq!(details.author.name, "Test User");
		assert_eq!(details.message, "second subject");

		git(dir.path(), &["remote", "add", "origin", "https://example.test/repo"])?;
		assert_eq!(repo.remote_list()?, vec!["origin"]);
		assert_eq!(repo.remote_url("origin")?.as_deref(), Some("https://example.test/repo"));
		assert_eq!(repo.lfs_media_dir()?, Some(repo.info().common_dir.join("lfs").join("objects")));
		assert_eq!(repo.head_watch_target(), repo.info().head_path);
		Ok(())
	}

	#[test]
	fn read_ls_tree_includes_gitlinks_without_loading_their_objects() -> TestResult {
		let (dir, repo) = repo()?;
		commit(dir.path(), "plain", "text\n", "seed")?;
		let missing = "1234567890123456789012345678901234567890";
		git(dir.path(), &[
			"update-index",
			"--add",
			"--cacheinfo",
			&format!("160000,{missing},nested/module"),
		])?;
		git(dir.path(), &["commit", "-qm", "gitlink"])?;
		let expected =
			vec![TreeEntry { path: "nested/module".to_owned(), mode: 0o160000 }, TreeEntry {
				path: "plain".to_owned(),
				mode: 0o100644,
			}];
		assert_eq!(repo.ls_tree("HEAD", &[])?, expected);
		assert_eq!(repo.ls_tree("HEAD", &["nested".to_owned()])?, expected[..1]);
		Ok(())
	}

	#[test]
	fn read_ls_files_honors_standard_excludes() -> TestResult {
		let (dir, repo) = repo()?;
		commit(dir.path(), "tracked", "tracked\n", "initial")?;
		fs::write(dir.path().join(".gitignore"), "ignored\n")?;
		fs::write(dir.path().join("ignored"), "ignored\n")?;
		fs::write(dir.path().join("visible"), "visible\n")?;
		let all = repo.ls_files(true, false)?;
		let expected_all: Vec<_> = git(dir.path(), &["ls-files", "--others"])?
			.lines()
			.map(str::to_owned)
			.collect();
		assert_eq!(all, expected_all);
		let filtered = repo.ls_files(true, true)?;
		let expected_filtered: Vec<_> =
			git(dir.path(), &["ls-files", "--others", "--exclude-standard"])?
				.lines()
				.map(str::to_owned)
				.collect();
		assert_eq!(filtered, expected_filtered);
		Ok(())
	}

	#[test]
	fn read_worktrees_and_remote_default_branch() -> TestResult {
		let (dir, repo) = repo()?;
		commit(dir.path(), "tracked", "tracked\n", "initial")?;
		git(dir.path(), &["update-ref", "refs/remotes/origin/main", "HEAD"])?;
		git(dir.path(), &["symbolic-ref", "refs/remotes/origin/HEAD", "refs/remotes/origin/main"])?;
		assert_eq!(repo.default_branch()?, Some("main".to_owned()));

		let linked = dir.path().join("linked");
		let linked_text = linked.to_string_lossy().into_owned();
		git(dir.path(), &["worktree", "add", "-b", "linked-branch", &linked_text])?;
		let worktrees = repo.worktrees()?;
		assert_eq!(worktrees.len(), 2);
		assert_eq!(worktrees[0].path, dir.path());
		// git records the real path, with `/` separators on Windows; compare
		// resolved locations rather than spellings.
		assert_eq!(worktrees[1].path.canonicalize()?, linked.canonicalize()?);
		assert_eq!(worktrees[1].branch.as_deref(), Some("refs/heads/linked-branch"));
		Ok(())
	}

	#[test]
	fn is_common_repo_bare_distinguishes_separate_git_dir_from_bare_dot_git() -> TestResult {
		let (dir, normal) = repo()?;
		commit(dir.path(), "tracked", "tracked\n", "initial")?;
		assert!(!normal.is_common_repo_bare()?);

		let parent = tempfile::tempdir()?;
		let separate_worktree = parent.path().join("sep-main");
		let separate_git_dir = parent.path().join("sep-git");
		git(parent.path(), &[
			"init",
			"-b",
			"main",
			"--separate-git-dir",
			&separate_git_dir.to_string_lossy(),
			&separate_worktree.to_string_lossy(),
		])?;
		git(&separate_worktree, &["config", "user.name", "Test User"])?;
		git(&separate_worktree, &["config", "user.email", "test@example.com"])?;
		commit(&separate_worktree, "tracked", "tracked\n", "initial")?;
		let sep_linked = parent.path().join("sep-linked");
		git(&separate_worktree, &["worktree", "add", "-b", "topic", &sep_linked.to_string_lossy()])?;
		assert!(!GitRepo::require(&sep_linked)?.is_common_repo_bare()?);

		let bare = parent.path().join("bare.git");
		git(parent.path(), &[
			"clone",
			"--bare",
			&dir.path().to_string_lossy(),
			&bare.to_string_lossy(),
		])?;
		let bare_linked = parent.path().join("bare-linked");
		git(&bare, &["worktree", "add", &bare_linked.to_string_lossy(), "main"])?;
		assert!(GitRepo::require(&bare_linked)?.is_common_repo_bare()?);

		let bare_dot_git = parent.path().join("bare-holder/.git");
		fs::create_dir_all(&bare_dot_git)?;
		git(parent.path(), &[
			"clone",
			"--bare",
			&dir.path().to_string_lossy(),
			&bare_dot_git.to_string_lossy(),
		])?;
		let bare_dot_git_linked = parent.path().join("bare-dot-git-linked");
		git(&bare_dot_git, &[
			"worktree",
			"add",
			"-b",
			"other",
			&bare_dot_git_linked.to_string_lossy(),
			"main",
		])?;
		assert!(GitRepo::require(&bare_dot_git_linked)?.is_common_repo_bare()?);

		// `extensions.worktreeConfig = true`: `config.worktree` overrides common
		// `core.bare`.
		git(&separate_worktree, &["config", "extensions.worktreeConfig", "true"])?;
		fs::write(separate_git_dir.join("config.worktree"), "[core]\n\tbare = true\n")?;
		assert!(GitRepo::require(&sep_linked)?.is_common_repo_bare()?);

		// Repository-local `[include]` overriding `core.bare` and
		// `extensions.worktreeConfig`.
		let inc_wt = parent.path().join("inc-main");
		let inc_git = parent.path().join("inc-git");
		git(parent.path(), &[
			"init",
			"-b",
			"main",
			"--separate-git-dir",
			&inc_git.to_string_lossy(),
			&inc_wt.to_string_lossy(),
		])?;
		git(&inc_wt, &["config", "user.name", "Test User"])?;
		git(&inc_wt, &["config", "user.email", "test@example.com"])?;
		commit(&inc_wt, "tracked", "tracked\n", "initial")?;
		let inc_linked = parent.path().join("inc-linked");
		git(&inc_wt, &["worktree", "add", "-b", "topic", &inc_linked.to_string_lossy()])?;
		assert!(!GitRepo::require(&inc_linked)?.is_common_repo_bare()?);
		fs::write(inc_git.join("bare-override.cfg"), "[core]\n\tbare = true\n")?;
		git(&inc_wt, &["config", "include.path", "bare-override.cfg"])?;
		assert!(GitRepo::require(&inc_linked)?.is_common_repo_bare()?);

		// `[include]` enabling `extensions.worktreeConfig` with `config.worktree`
		// setting `core.bare = true`.
		fs::write(inc_git.join("bare-override.cfg"), "[extensions]\n\tworktreeConfig = true\n")?;
		fs::write(inc_git.join("config.worktree"), "[core]\n\tbare = true\n")?;
		assert!(GitRepo::require(&inc_linked)?.is_common_repo_bare()?);
		Ok(())
	}
}
