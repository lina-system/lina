//! Lazy gitoxide handle management, stamp-validated caches (50ms racily-clean
//! rule + explicit mutator invalidation), recursive `TREE`-extension staged
//! diffing, and parallel `openat`/`fstatat` worktree scanning for [`GitRepo`].

use std::{
	collections::HashMap,
	ffi::CString,
	path::{Path, PathBuf},
	sync::{
		Arc, OnceLock,
		atomic::{AtomicU64, Ordering},
	},
	time::{SystemTime, UNIX_EPOCH},
};

use gix::{
	bstr::{BString, ByteSlice},
	index::entry::{Flags, Mode, Stage},
	open::{Options, Permissions, permissions},
	sec::{Permission, Trust},
};

use super::GitRepo;
use crate::{
	error::{Error, Result, be},
	types::StatusSummary,
};

const RACY_WINDOW_NS: i128 = 50_000_000;
const PARALLEL_THRESHOLD: usize = 256;
const DEFAULT_BIG_FILE_THRESHOLD: u64 = 512 * 1024 * 1024;

static STATUS_FAST: AtomicU64 = AtomicU64::new(0);
static STATUS_FALLBACK: AtomicU64 = AtomicU64::new(0);
static DIFF_FAST: AtomicU64 = AtomicU64::new(0);
static DIFF_FALLBACK: AtomicU64 = AtomicU64::new(0);

/// Fast-path vs fallback counters for `status_summary` and `diff_text`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FastPathStats {
	pub status_fast:     u64,
	pub status_fallback: u64,
	pub diff_fast:       u64,
	pub diff_fallback:   u64,
}

/// Snapshot process-wide fast-path vs fallback counters.
pub fn fast_path_stats() -> FastPathStats {
	FastPathStats {
		status_fast:     STATUS_FAST.load(Ordering::Relaxed),
		status_fallback: STATUS_FALLBACK.load(Ordering::Relaxed),
		diff_fast:       DIFF_FAST.load(Ordering::Relaxed),
		diff_fallback:   DIFF_FALLBACK.load(Ordering::Relaxed),
	}
}

#[cfg(all(test, unix))]
static FAST_READ_BYTES_CALLS: AtomicU64 = AtomicU64::new(0);

#[cfg(test)]
static FAST_DIFF_LIVE_BYTES: std::sync::atomic::AtomicUsize =
	std::sync::atomic::AtomicUsize::new(0);
#[cfg(test)]
static FAST_DIFF_PEAK_LIVE_BYTES: std::sync::atomic::AtomicUsize =
	std::sync::atomic::AtomicUsize::new(0);

#[cfg(test)]
pub(crate) fn reset_peak_live_bytes() {
	FAST_DIFF_LIVE_BYTES.store(0, Ordering::SeqCst);
	FAST_DIFF_PEAK_LIVE_BYTES.store(0, Ordering::SeqCst);
}

#[cfg(test)]
pub(crate) fn peak_live_bytes() -> usize {
	FAST_DIFF_PEAK_LIVE_BYTES.load(Ordering::SeqCst)
}

#[cfg(test)]
pub(crate) struct LiveBytesGuard(usize);

#[cfg(test)]
impl LiveBytesGuard {
	pub(crate) fn track(bytes: usize) -> Self {
		let cur = FAST_DIFF_LIVE_BYTES.fetch_add(bytes, Ordering::SeqCst) + bytes;
		FAST_DIFF_PEAK_LIVE_BYTES.fetch_max(cur, Ordering::SeqCst);
		Self(bytes)
	}
}

#[cfg(test)]
impl Drop for LiveBytesGuard {
	fn drop(&mut self) {
		FAST_DIFF_LIVE_BYTES.fetch_sub(self.0, Ordering::SeqCst);
	}
}

#[cfg(test)]
static COUNTER_TEST_GATE: std::sync::RwLock<()> = std::sync::RwLock::new(());

#[cfg(test)]
static TEST_NOW_OFFSET_NS: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);

#[cfg(test)]
thread_local! {
	static OWNS_COUNTER_GATE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
fn counter_test_read_guard() -> Option<std::sync::RwLockReadGuard<'static, ()>> {
	if OWNS_COUNTER_GATE.get() {
		None
	} else {
		Some(
			COUNTER_TEST_GATE
				.read()
				.unwrap_or_else(std::sync::PoisonError::into_inner),
		)
	}
}

pub(crate) fn record_diff_fast() {
	#[cfg(test)]
	let _g = counter_test_read_guard();
	DIFF_FAST.fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn record_diff_fallback() {
	#[cfg(test)]
	let _g = counter_test_read_guard();
	DIFF_FALLBACK.fetch_add(1, Ordering::Relaxed);
}

fn lock<T>(m: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
	m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}
fn now_ns() -> i128 {
	let base = SystemTime::now()
		.duration_since(UNIX_EPOCH)
		.map_or(0, |d| d.as_nanos() as i128);
	#[cfg(test)]
	{
		base + i128::from(TEST_NOW_OFFSET_NS.load(Ordering::Relaxed))
	}
	#[cfg(not(test))]
	{
		base
	}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FileStamp {
	dev:      u64,
	ino:      u64,
	size:     u64,
	mtime_ns: i128,
	ctime_ns: i128,
}
impl FileStamp {
	fn from_path_kind(path: &Path) -> Option<(Self, bool)> {
		let m = std::fs::symlink_metadata(path).ok()?;
		let is_symlink = m.file_type().is_symlink();
		#[cfg(unix)]
		let stamp = {
			use std::os::unix::fs::MetadataExt;
			Self {
				dev:      m.dev(),
				ino:      m.ino(),
				size:     m.len(),
				mtime_ns: i128::from(m.mtime()) * 1_000_000_000 + i128::from(m.mtime_nsec()),
				ctime_ns: i128::from(m.ctime()) * 1_000_000_000 + i128::from(m.ctime_nsec()),
			}
		};
		#[cfg(not(unix))]
		let stamp = {
			let ns = |t: std::io::Result<SystemTime>| {
				t.ok()
					.and_then(|t| t.duration_since(UNIX_EPOCH).ok())
					.map_or(0, |d| d.as_nanos() as i128)
			};
			let mt = ns(m.modified());
			Self {
				dev:      0,
				ino:      0,
				size:     m.len(),
				mtime_ns: mt,
				ctime_ns: ns(m.created()).max(mt),
			}
		};
		Some((stamp, is_symlink))
	}

	#[cfg(unix)]
	#[allow(
		clippy::unnecessary_cast,
		reason = "libc::dev_t is i32 on Apple targets and u64 on Linux, and libc::ino_t varies \
		          across Unix platforms"
	)]
	const fn from_stat(st: &libc::stat) -> Self {
		Self {
			dev:      st.st_dev as u64,
			ino:      st.st_ino as u64,
			size:     if st.st_size > 0 { st.st_size as u64 } else { 0 },
			mtime_ns: st.st_mtime as i128 * 1_000_000_000 + st.st_mtime_nsec as i128,
			ctime_ns: st.st_ctime as i128 * 1_000_000_000 + st.st_ctime_nsec as i128,
		}
	}

	const fn is_fresh(self, now: i128) -> bool {
		let newest = if self.mtime_ns >= self.ctime_ns {
			self.mtime_ns
		} else {
			self.ctime_ns
		};
		newest < now - RACY_WINDOW_NS
	}

	fn matches_fresh(cached: Option<Self>, path: &Path, now: i128) -> bool {
		match Self::from_path_kind(path) {
			// Never validate a cached entry through a symlink: lstat only tracks
			// the link itself, not target edits, chains, or atomic renames.
			Some((_, true)) => false,
			Some((cur, false)) => Some(cur) == cached && cur.is_fresh(now),
			None => cached.is_none(),
		}
	}
}

/// Attributes classification for one `.gitattributes` source.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct AttrFlags {
	/// Contains `filter=`, `ident`, or `working-tree-encoding` (can alter bytes
	/// even when a file contains no CR byte).
	complex_filter: bool,
	/// Contains `binary`, `-diff`, `!diff`, or `diff=` (can affect diff
	/// rendering even when file bytes have no NUL).
	diff_attr:      bool,
	/// Contains `text`, `-text`, `!text`, `text=`, or `eol=`.
	has_eol_attr:   bool,
}
impl AttrFlags {
	fn scan(bytes: &[u8]) -> Self {
		let mut flags = Self::default();
		for line in bytes.split(|&b| b == b'\n') {
			let t = line.trim_ascii();
			if t.is_empty() || t.starts_with(b"#") {
				continue;
			}
			for tok in t.split(|b| b.is_ascii_whitespace()).skip(1) {
				if tok.starts_with(b"filter=")
					|| tok.starts_with(b"working-tree-encoding")
					|| tok == b"ident"
				{
					flags.complex_filter = true;
				}
				if matches!(tok, b"binary" | b"-binary" | b"!binary" | b"diff" | b"-diff" | b"!diff")
					|| tok.starts_with(b"diff=")
				{
					flags.diff_attr = true;
				}
				if matches!(tok, b"text" | b"-text" | b"!text")
					|| tok.starts_with(b"text=")
					|| tok.starts_with(b"eol=")
				{
					flags.has_eol_attr = true;
				}
			}
		}
		flags
	}

	const fn merge(&mut self, other: Self) {
		self.complex_filter |= other.complex_filter;
		self.diff_attr |= other.diff_attr;
		self.has_eol_attr |= other.has_eol_attr;
	}
}

#[derive(Default)]
struct DirTracked {
	rel:     BString,
	files:   Vec<(CString, usize)>,
	subdirs: Vec<(CString, usize)>,
	total:   u32,
}
pub(crate) struct CachedIndex {
	stamp:               FileStamp,
	pub index:           Arc<gix::index::File>,
	pub tree_root_oid:   Option<gix::ObjectId>,
	pub has_unmerged:    bool,
	pub has_unsafe_path: bool,
	has_gitlink:         bool,
	has_skip_assume:     bool,
	has_ita:             bool,
	has_unsupported:     bool,
	gitattr_paths:       Vec<BString>,
	dirs:                OnceLock<Option<Vec<DirTracked>>>,
}
impl CachedIndex {
	fn dirs(&self) -> Option<&[DirTracked]> {
		self
			.dirs
			.get_or_init(|| build_tracked_dirs(&self.index))
			.as_deref()
	}

	fn dirs_slice(&self) -> &[DirTracked] {
		self.dirs.get().and_then(Option::as_deref).unwrap_or(&[])
	}
}
struct CachedHeadTree {
	head_stamp:   FileStamp,
	ref_path:     Option<PathBuf>,
	ref_stamp:    Option<FileStamp>,
	packed_stamp: Option<FileStamp>,
	head_sha:     Option<gix::ObjectId>,
	tree_id:      gix::ObjectId,
}
pub(crate) struct CachedConfig {
	stamps:             Vec<(PathBuf, Option<FileStamp>)>,
	cacheable:          bool,
	no_cfg_filters:     bool,
	cfg_attrs:          AttrFlags,
	ignore_case:        bool,
	file_mode:          bool,
	sparse_or_split:    bool,
	unsupported_cfg:    bool,
	big_file_threshold: u64,
	diff_algorithm:     gix::diff::blob::Algorithm,
	base_excludes:      Option<Arc<IgnoreLayer>>,
}
struct IgnoreLayer {
	raw:    Vec<u8>,
	source: PathBuf,
}
impl IgnoreLayer {
	fn new(raw: Vec<u8>, source: PathBuf) -> Option<Self> {
		(!raw.iter().all(u8::is_ascii_whitespace)).then_some(Self { raw, source })
	}
}

#[derive(Clone, Copy)]
struct CachedDir {
	stamp:             FileStamp,
	untracked_files:   u32,
	has_untracked_dir: bool,
}
#[derive(Default)]
struct StatusCache {
	index_stamp:  Option<FileStamp>,
	cfg_stamps:   Vec<(PathBuf, Option<FileStamp>)>,
	ignore_files: Vec<(BString, FileStamp)>,
	dirs:         Arc<Vec<Option<CachedDir>>>,
}
#[derive(Default)]
pub(crate) struct RepoCache {
	index:   Option<Arc<CachedIndex>>,
	head:    Option<CachedHeadTree>,
	config:  Option<Arc<CachedConfig>>,
	ignores: HashMap<PathBuf, (FileStamp, Option<Arc<IgnoreLayer>>)>,
	attrs:   HashMap<PathBuf, (FileStamp, AttrFlags)>,
	status:  StatusCache,
}

impl GitRepo {
	/// Drop all stamp-validated caches; called by every mutator on `GitRepo`.
	pub(crate) fn invalidate_cache(&self) {
		*lock(&self.cache) = RepoCache::default();
	}

	pub(crate) fn gix(&self) -> Result<gix::Repository> {
		if self.info().is_reftable {
			return Err(Error::backend(
				"git open",
				"reftable repository cannot be opened in-process; use the CLI fallback",
			));
		}
		if let Some(repo) = self.gix.get() {
			return Ok(repo.to_thread_local());
		}
		let opened = open_discovered(self, open_options_with(Permission::Deny))?;
		Ok(self.gix.get_or_init(move || opened).to_thread_local())
	}

	pub(crate) fn gix_fresh(&self) -> Result<gix::Repository> {
		self.open_fresh(Permission::Deny)
	}

	/// Commit-path handle allowing `GIT_CONFIG_*` (so global identity/hooks
	/// take effect, #19819). Those same gates admit `GIT_*_PATHSPECS`, so never
	/// build pathspecs on it.
	pub(crate) fn gix_commit(&self) -> Result<gix::Repository> {
		self.open_fresh(Permission::Allow)
	}

	fn open_fresh(&self, prefix: Permission) -> Result<gix::Repository> {
		if self.info().is_reftable {
			return Err(Error::backend(
				"git open",
				"reftable repository cannot be opened in-process; use the CLI fallback",
			));
		}
		Ok(open_discovered(self, open_options_with(prefix))?.to_thread_local())
	}

	pub(crate) fn cached_index(&self) -> Result<Option<Arc<CachedIndex>>> {
		let path = self.info().git_dir.join("index");
		let now = now_ns();
		let Some((stamp, is_symlink)) = FileStamp::from_path_kind(&path) else {
			return Ok(None);
		};
		if !is_symlink
			&& stamp.is_fresh(now)
			&& let Some(c) = lock(&self.cache).index.as_ref()
			&& c.stamp == stamp
		{
			return Ok(Some(Arc::clone(c)));
		}
		let repo = self.gix()?;
		let index = match gix::index::File::at(&path, repo.object_hash(), false, Default::default()) {
			Ok(index) => index,
			Err(err) if path.exists() => return Err(Error::backend("git read index", err)),
			Err(_) => return Ok(None),
		};
		let cached = Arc::new(build_cached_index(stamp, index));
		let mut guard = lock(&self.cache);
		guard.index = (!is_symlink && stamp.is_fresh(now)).then(|| Arc::clone(&cached));
		guard.status = StatusCache::default();
		Ok(Some(cached))
	}

	pub(crate) fn cached_head_tree(&self) -> Result<(Option<gix::ObjectId>, gix::ObjectId)> {
		let head_path = &self.info().head_path;
		let packed_path = self.info().common_dir.join("packed-refs");
		let now = now_ns();
		if let Some((head_stamp, false)) = FileStamp::from_path_kind(head_path)
			&& head_stamp.is_fresh(now)
			&& let Some(hit) = lock(&self.cache).head.as_ref().and_then(|c| {
				(c.head_stamp == head_stamp
					&& FileStamp::matches_fresh(c.packed_stamp, &packed_path, now)
					&& c
						.ref_path
						.as_deref()
						.is_none_or(|p| FileStamp::matches_fresh(c.ref_stamp, p, now)))
				.then_some((c.head_sha, c.tree_id))
			}) {
			return Ok(hit);
		}
		let head_sk = FileStamp::from_path_kind(head_path);
		let packed_sk = FileStamp::from_path_kind(&packed_path);
		let mut unsafe_head_ref = false;
		let ref_path = std::fs::read_to_string(head_path)
			.ok()
			.and_then(|s| s.trim().strip_prefix("ref:").map(|r| r.trim().to_owned()))
			.and_then(|name| {
				if !is_safe_index_path(name.as_bytes()) {
					unsafe_head_ref = true;
					return None;
				}
				let shared = name.starts_with("refs/")
					&& !name.starts_with("refs/worktree/")
					&& !name.starts_with("refs/bisect/")
					&& !name.starts_with("refs/rewritten/");
				Some(if shared {
					self.info().common_dir.join(name)
				} else {
					self.info().git_dir.join(name)
				})
			});
		let ref_sk = ref_path.as_deref().and_then(FileStamp::from_path_kind);
		// Do not cache across chained symbolic refs (e.g. HEAD -> alias -> main)
		// or unreadable loose refs; only HEAD, its direct ref file, and
		// packed-refs are stamped.
		let chained_symref = ref_path.as_deref().is_some_and(|p| {
			ref_sk.is_some()
				&& match std::fs::read_to_string(p) {
					Ok(s) => s.trim_start().starts_with("ref:"),
					Err(_) => true,
				}
		});
		let any_sym = head_sk.is_some_and(|(_, s)| s)
			|| packed_sk.is_some_and(|(_, s)| s)
			|| ref_sk.is_some_and(|(_, s)| s);
		let head_stamp = head_sk.map(|(s, _)| s);
		let packed_stamp = packed_sk.map(|(s, _)| s);
		let ref_stamp = ref_sk.map(|(s, _)| s);
		let repo = self.gix()?;
		let head_sha = repo
			.head()
			.map_err(be("git head"))?
			.try_peel_to_id()
			.map_err(be("git head"))?
			.map(gix::Id::detach);
		let tree_id = match head_sha {
			Some(id) => repo
				.find_commit(id)
				.map_err(be("git head tree"))?
				.tree_id()
				.map_err(be("git head tree"))?
				.detach(),
			None => repo.empty_tree().id,
		};
		let settled = !any_sym
			&& !unsafe_head_ref
			&& !chained_symref
			&& head_stamp.is_some_and(|s| s.is_fresh(now))
			&& packed_stamp.is_none_or(|s| s.is_fresh(now))
			&& ref_stamp.is_none_or(|s| s.is_fresh(now));
		if let Some(head_stamp) = head_stamp
			&& settled
		{
			lock(&self.cache).head = Some(CachedHeadTree {
				head_stamp,
				ref_path,
				ref_stamp,
				packed_stamp,
				head_sha,
				tree_id,
			});
		} else {
			lock(&self.cache).head = None;
		}
		Ok((head_sha, tree_id))
	}

	pub(crate) fn cached_config(&self) -> Result<Arc<CachedConfig>> {
		let now = now_ns();
		if let Some(cfg) = lock(&self.cache).config.as_ref()
			&& cfg
				.stamps
				.iter()
				.all(|(p, old)| FileStamp::matches_fresh(*old, p, now))
		{
			return Ok(Arc::clone(cfg));
		}
		let info = self.info();
		let info_attrs = info.common_dir.join("info/attributes");
		let info_exclude = info.common_dir.join("info/exclude");
		let mut watch = vec![
			info.common_dir.join("config"),
			info.git_dir.join("config.worktree"),
			info_attrs.clone(),
			info_exclude.clone(),
		];
		let no_system =
			std::env::var_os("GIT_CONFIG_NOSYSTEM").is_some_and(|v| !v.is_empty() && v != "0");
		if !no_system {
			watch.push(
				std::env::var_os("GIT_CONFIG_SYSTEM")
					.map_or_else(|| PathBuf::from("/etc/gitconfig"), PathBuf::from),
			);
		}
		if let Ok(g) = std::env::var("GIT_CONFIG_GLOBAL") {
			if !g.is_empty() {
				watch.push(PathBuf::from(g));
			}
		} else {
			if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
				watch.push(PathBuf::from(xdg).join("git/config"));
			}
			if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
				watch.push(PathBuf::from(&home).join(".gitconfig"));
				watch.push(PathBuf::from(home).join(".config/git/config"));
			}
		}
		// Stamp EVERY watched config/info file BEFORE opening gix or reading
		// bytes so a concurrent rewrite is never paired with an earlier file's
		// content.
		let mut unsupported_cfg = false;
		let mut any_symlink = false;
		let mut stamps: Vec<(PathBuf, Option<FileStamp>)> = watch
			.into_iter()
			.map(|p| {
				let sk = FileStamp::from_path_kind(&p);
				if sk.is_some_and(|(_, is_sym)| is_sym) {
					any_symlink = true;
					if p == info_attrs || p == info_exclude {
						unsupported_cfg = true;
					}
				}
				(p, sk.map(|(s, _)| s))
			})
			.collect();
		let mut all_settled = stamps
			.iter()
			.all(|(_, s)| s.is_none_or(|st| st.is_fresh(now)));
		let repo = self.gix_fresh()?;
		let snap = repo.config_snapshot();
		let has_includes = snap
			.sections_by_name("include")
			.is_some_and(|mut it| it.next().is_some())
			|| snap
				.sections_by_name("includeIf")
				.is_some_and(|mut it| it.next().is_some());
		if has_includes {
			unsupported_cfg = true;
		}
		let truthy = |k: &str| {
			snap.string(k).is_some_and(|v| {
				let s = v.to_str_lossy();
				let t = s.trim();
				!t.is_empty()
					&& !matches!(t.to_ascii_lowercase().as_str(), "false" | "no" | "off" | "0")
			})
		};
		let cfg_file = |key: &str, fallback: &str, unsupported: &mut bool| -> Option<PathBuf> {
			match snap.string(key) {
				Some(v) => {
					let s = v.to_str_lossy();
					if s.is_empty() {
						None
					} else {
						let p = expand_tilde(s.as_ref());
						if p.is_relative() {
							*unsupported = true;
							None
						} else {
							Some(p)
						}
					}
				},
				None => default_xdg_git_file(fallback),
			}
		};
		let opt_bool = |key: &str, default: bool, unsupported: &mut bool| match snap.try_boolean(key)
		{
			Ok(None) => default,
			Ok(Some(v)) => v,
			Err(_) => {
				*unsupported = true;
				default
			},
		};
		let big_file_threshold = match snap.try_integer("core.bigFileThreshold") {
			Ok(None) => DEFAULT_BIG_FILE_THRESHOLD,
			Ok(Some(v)) if v >= 0 => v as u64,
			_ => {
				unsupported_cfg = true;
				DEFAULT_BIG_FILE_THRESHOLD
			},
		};
		if let Some(v) = snap.string("diff.algorithm")
			&& !matches!(
				v.to_str_lossy().trim().to_ascii_lowercase().as_str(),
				"myers" | "default" | "minimal" | "patience" | "histogram"
			) {
			unsupported_cfg = true;
		}
		let diff_algorithm = if let Ok(algo) = repo.diff_algorithm() {
			algo
		} else {
			unsupported_cfg = true;
			gix::diff::blob::Algorithm::default()
		};
		let symlinks = opt_bool("core.symlinks", true, &mut unsupported_cfg);
		if !symlinks {
			unsupported_cfg = true;
		}
		let ignore_case = opt_bool("core.ignoreCase", false, &mut unsupported_cfg);
		let file_mode = opt_bool("core.fileMode", cfg!(unix), &mut unsupported_cfg);
		let _ = opt_bool("core.trustctime", true, &mut unsupported_cfg);
		let _ = opt_bool("core.quotePath", true, &mut unsupported_cfg);
		let _ = opt_bool("core.precomposeUnicode", false, &mut unsupported_cfg);
		let sparse = opt_bool("core.sparseCheckout", false, &mut unsupported_cfg);
		let split = opt_bool("core.splitIndex", false, &mut unsupported_cfg);
		if let Some(v) = snap.string("core.checkStat")
			&& !matches!(v.to_str_lossy().trim().to_ascii_lowercase().as_str(), "default" | "minimal")
		{
			unsupported_cfg = true;
		}
		if let Some(v) = snap.string("core.safecrlf")
			&& snap.try_boolean("core.safecrlf").is_err()
			&& !v.to_str_lossy().trim().eq_ignore_ascii_case("warn")
		{
			unsupported_cfg = true;
		}
		if let Some(v) = snap.string("core.autocrlf")
			&& snap.try_boolean("core.autocrlf").is_err()
			&& !v.to_str_lossy().trim().eq_ignore_ascii_case("input")
		{
			unsupported_cfg = true;
		}
		if let Some(v) = snap.string("core.eol")
			&& !matches!(
				v.to_str_lossy().trim().to_ascii_lowercase().as_str(),
				"" | "lf" | "crlf" | "native"
			) {
			unsupported_cfg = true;
		}
		for key in ["diff.renames", "status.renames"] {
			if let Some(v) = snap.string(key)
				&& snap.try_boolean(key).is_err()
				&& !matches!(v.to_str_lossy().trim().to_ascii_lowercase().as_str(), "copy" | "copies")
			{
				unsupported_cfg = true;
			}
		}
		let mut cfg_attrs = scan_attr_file_nofollow(&info_attrs).unwrap_or_else(|| {
			unsupported_cfg = true;
			AttrFlags::default()
		});
		if let Some(global_attrs) =
			cfg_file("core.attributesFile", "attributes", &mut unsupported_cfg)
		{
			let sk = FileStamp::from_path_kind(&global_attrs);
			if sk.is_some_and(|(_, is_sym)| is_sym) {
				any_symlink = true;
				unsupported_cfg = true;
			} else if let Some(flags) = scan_attr_file_nofollow(&global_attrs) {
				cfg_attrs.merge(flags);
			} else {
				unsupported_cfg = true;
			}
			let st = sk.map(|(s, _)| s);
			all_settled &= st.is_none_or(|s| s.is_fresh(now));
			stamps.push((global_attrs, st));
		}
		let has_filter = snap
			.sections_by_name("filter")
			.is_some_and(|mut it| it.next().is_some());
		let mut excl_buf = Vec::new();
		if let Some(global_excl) = cfg_file("core.excludesFile", "ignore", &mut unsupported_cfg) {
			let sk = FileStamp::from_path_kind(&global_excl);
			if sk.is_some_and(|(_, is_sym)| is_sym) {
				any_symlink = true;
				unsupported_cfg = true;
			} else {
				match read_regular_nofollow(&global_excl) {
					NoFollowRead::Bytes(b) => {
						excl_buf.extend_from_slice(&b);
						if !excl_buf.ends_with(b"\n") {
							excl_buf.push(b'\n');
						}
					},
					NoFollowRead::Missing => {},
					NoFollowRead::Fallback => unsupported_cfg = true,
				}
			}
			let st = sk.map(|(s, _)| s);
			all_settled &= st.is_none_or(|s| s.is_fresh(now));
			stamps.push((global_excl, st));
		}
		match read_regular_nofollow(&info_exclude) {
			NoFollowRead::Bytes(b) => excl_buf.extend_from_slice(&b),
			NoFollowRead::Missing => {},
			NoFollowRead::Fallback => unsupported_cfg = true,
		}
		let cacheable = all_settled && !has_includes && !any_symlink;
		let cfg = Arc::new(CachedConfig {
			stamps,
			cacheable,
			no_cfg_filters: !truthy("core.autocrlf")
				&& !truthy("core.eol")
				&& !has_filter
				&& !cfg_attrs.complex_filter,
			cfg_attrs,
			ignore_case,
			file_mode,
			sparse_or_split: sparse || split || snap.string("core.worktree").is_some(),
			unsupported_cfg,
			big_file_threshold,
			diff_algorithm,
			base_excludes: IgnoreLayer::new(excl_buf, PathBuf::from(".gitignore")).map(Arc::new),
		});
		let mut guard = lock(&self.cache);
		guard.config = cacheable.then(|| Arc::clone(&cfg));
		guard.status = StatusCache::default();
		Ok(cfg)
	}

	#[cfg(unix)]
	fn cached_gitignore(&self, dir_rel: &[u8]) -> Option<(FileStamp, Option<Arc<IgnoreLayer>>)> {
		use std::os::unix::ffi::OsStrExt;
		let now = now_ns();
		let rel = if dir_rel.is_empty() {
			PathBuf::from(".gitignore")
		} else {
			PathBuf::from(std::ffi::OsStr::from_bytes(dir_rel)).join(".gitignore")
		};
		let full = self.root().join(&rel);
		let (stamp, is_symlink) = FileStamp::from_path_kind(&full)?;
		if is_symlink {
			return None;
		}
		if stamp.is_fresh(now)
			&& let Some((s, pat)) = lock(&self.cache).ignores.get(&full)
			&& *s == stamp
		{
			return Some((stamp, pat.clone()));
		}
		let pat = match read_regular_nofollow(&full) {
			NoFollowRead::Bytes(raw) => IgnoreLayer::new(raw, rel).map(Arc::new),
			NoFollowRead::Missing | NoFollowRead::Fallback => return None,
		};
		if stamp.is_fresh(now) {
			lock(&self.cache).ignores.insert(full, (stamp, pat.clone()));
		} else {
			lock(&self.cache).ignores.remove(&full);
		}
		Some((stamp, pat))
	}

	#[cfg(unix)]
	fn cached_attr_flags(&self, rel: &BString, tracked: bool) -> Option<AttrFlags> {
		use std::os::unix::ffi::OsStrExt;
		let now = now_ns();
		let full = self
			.root()
			.join(std::ffi::OsStr::from_bytes(rel.as_bytes()));
		let Some((stamp, is_symlink)) = FileStamp::from_path_kind(&full) else {
			lock(&self.cache).attrs.remove(&full);
			// Git reads a tracked `.gitattributes` from the index when it is
			// missing from the work tree; fall back to gix/git in that case.
			return (!tracked).then(AttrFlags::default);
		};
		if is_symlink {
			lock(&self.cache).attrs.remove(&full);
			return None;
		}
		if stamp.is_fresh(now)
			&& let Some((s, flags)) = lock(&self.cache).attrs.get(&full)
			&& *s == stamp
		{
			return Some(*flags);
		}
		let flags = match read_regular_nofollow(&full) {
			NoFollowRead::Bytes(b) => AttrFlags::scan(&b),
			NoFollowRead::Missing => {
				lock(&self.cache).attrs.remove(&full);
				return (!tracked).then(AttrFlags::default);
			},
			NoFollowRead::Fallback => {
				lock(&self.cache).attrs.remove(&full);
				return None;
			},
		};
		if stamp.is_fresh(now) {
			lock(&self.cache).attrs.insert(full, (stamp, flags));
		} else {
			lock(&self.cache).attrs.remove(&full);
		}
		Some(flags)
	}
}

enum NoFollowRead {
	Bytes(Vec<u8>),
	Missing,
	Fallback,
}

fn read_regular_nofollow(path: &Path) -> NoFollowRead {
	#[cfg(unix)]
	{
		use std::{
			ffi::CString,
			io::Read,
			os::{fd::FromRawFd, unix::ffi::OsStrExt},
		};
		let Ok(cpath) = CString::new(path.as_os_str().as_bytes()) else {
			return NoFollowRead::Fallback;
		};
		// SAFETY: `cpath` is NUL-terminated; O_NOFOLLOW rejects symlink entries.
		let fd =
			unsafe { libc::open(cpath.as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW) };
		if fd < 0 {
			let err = std::io::Error::last_os_error();
			return match err.raw_os_error() {
				Some(libc::ENOENT | libc::ENOTDIR) => NoFollowRead::Missing,
				_ => NoFollowRead::Fallback,
			};
		}
		// SAFETY: `fd >= 0` was just returned by `libc::open` and is uniquely
		// owned here.
		let mut file = std::fs::File::from(unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) });
		let Ok(meta) = file.metadata() else {
			return NoFollowRead::Fallback;
		};
		if !meta.file_type().is_file() {
			return NoFollowRead::Fallback;
		}
		let mut buf = Vec::new();
		match file.read_to_end(&mut buf) {
			Ok(_) => NoFollowRead::Bytes(buf),
			Err(_) => NoFollowRead::Fallback,
		}
	}
	#[cfg(not(unix))]
	{
		match std::fs::symlink_metadata(path) {
			Ok(m) if m.file_type().is_file() => match std::fs::read(path) {
				Ok(b) => NoFollowRead::Bytes(b),
				Err(_) => NoFollowRead::Fallback,
			},
			Ok(_) => NoFollowRead::Fallback,
			Err(e) if e.kind() == std::io::ErrorKind::NotFound => NoFollowRead::Missing,
			Err(_) => NoFollowRead::Fallback,
		}
	}
}

fn default_xdg_git_file(name: &str) -> Option<PathBuf> {
	std::env::var_os("XDG_CONFIG_HOME")
		.map(PathBuf::from)
		.or_else(|| {
			std::env::var_os("HOME")
				.or_else(|| std::env::var_os("USERPROFILE"))
				.map(|h| PathBuf::from(h).join(".config"))
		})
		.map(|base| base.join("git").join(name))
}
fn expand_tilde(raw: &str) -> PathBuf {
	if let Some(rest) = raw.strip_prefix("~/")
		&& let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))
	{
		return PathBuf::from(home).join(rest);
	}
	PathBuf::from(raw)
}
fn scan_attr_file_nofollow(path: &Path) -> Option<AttrFlags> {
	match read_regular_nofollow(path) {
		NoFollowRead::Bytes(b) => Some(AttrFlags::scan(&b)),
		NoFollowRead::Missing => Some(AttrFlags::default()),
		NoFollowRead::Fallback => None,
	}
}

/// Reject index or ref paths that could leave the repository root or address
/// `.git` metadata (empty, NUL, leading/trailing `/`, `//`, `.`, `..`, or
/// `.git` in any ASCII case).
pub(crate) fn is_safe_index_path(p: &[u8]) -> bool {
	!p.is_empty()
		&& !p.contains(&0)
		&& p.split(|&b| b == b'/').all(|part| {
			!part.is_empty() && part != b"." && part != b".." && !part.eq_ignore_ascii_case(b".git")
		})
}

fn build_cached_index(stamp: FileStamp, index: gix::index::File) -> CachedIndex {
	let (mut has_unmerged, mut has_unsafe_path, mut has_gitlink, mut has_skip_assume, mut has_ita) =
		(false, false, false, false, false);
	let has_unsupported =
		index.is_sparse() || index.link().is_some() || index.fs_monitor().is_some();
	let tree_root_oid = index
		.tree()
		.filter(|t| t.num_entries.is_some())
		.map(|t| t.id);
	let mut gitattr_paths = Vec::new();
	for e in index.entries() {
		has_unmerged |= e.stage() != Stage::Unconflicted;
		has_gitlink |= e.mode == Mode::COMMIT;
		has_skip_assume |= e
			.flags
			.intersects(Flags::SKIP_WORKTREE | Flags::ASSUME_VALID);
		has_ita |= e.flags.contains(Flags::INTENT_TO_ADD);
		let p = e.path(&index);
		has_unsafe_path |= !is_safe_index_path(p.as_bytes());
		if p
			.rsplit_once_str(b"/")
			.map_or_else(|| p.as_bytes(), |(_, b)| b)
			== b".gitattributes"
		{
			gitattr_paths.push(p.to_owned());
		}
	}
	CachedIndex {
		stamp,
		index: Arc::new(index),
		tree_root_oid,
		has_unmerged,
		has_unsafe_path,
		has_gitlink,
		has_skip_assume,
		has_ita,
		has_unsupported,
		gitattr_paths,
		dirs: OnceLock::new(),
	}
}

fn build_tracked_dirs(index: &gix::index::File) -> Option<Vec<DirTracked>> {
	let mut dirs = vec![DirTracked::default()];
	let mut dir_map: HashMap<BString, usize> = HashMap::new();
	dir_map.insert(BString::default(), 0);
	let ensure_dir = |dirs: &mut Vec<DirTracked>, map: &mut HashMap<BString, usize>, rel: &[u8]| {
		if let Some(&id) = map.get(rel) {
			return id;
		}
		let id = dirs.len();
		let key = BString::from(rel);
		dirs.push(DirTracked { rel: key.clone(), ..Default::default() });
		map.insert(key, id);
		id
	};
	for (idx, e) in index.entries().iter().enumerate() {
		let p = e.path(index);
		if !is_safe_index_path(p.as_bytes()) {
			return None;
		}
		let (dir, base) = p
			.rsplit_once_str(b"/")
			.unwrap_or_else(|| (&[][..], p.as_bytes()));
		let cbase = CString::new(base).ok()?;
		let did = ensure_dir(&mut dirs, &mut dir_map, dir);
		dirs[did].files.push((cbase, idx));
		dirs[did].total += 1;
		let mut cur = dir;
		let mut child_id = did;
		while !cur.is_empty() {
			let (parent, child) = cur.rsplit_once_str(b"/").unwrap_or((&[][..], cur));
			let cchild = CString::new(child).ok()?;
			let pid = ensure_dir(&mut dirs, &mut dir_map, parent);
			dirs[pid].total += 1;
			if dirs[pid]
				.subdirs
				.last()
				.is_none_or(|(_, id)| *id != child_id)
			{
				dirs[pid].subdirs.push((cchild, child_id));
			}
			child_id = pid;
			cur = parent;
		}
	}
	for dt in &mut dirs {
		dt.files
			.sort_unstable_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
		dt.subdirs
			.sort_unstable_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
		dt.subdirs.dedup_by(|a, b| a.1 == b.1);
	}
	Some(dirs)
}

pub(crate) struct FastWorktreeDelta {
	pub path:            String,
	pub old_id:          gix::ObjectId,
	pub new_id:          Option<gix::ObjectId>,
	pub old_mode:        gix::objs::tree::EntryMode,
	pub new_mode:        Option<gix::objs::tree::EntryMode>,
	pub new_size:        u64,
	pub stamp:           Option<FileStamp>,
	/// True when any active `.gitattributes` source mentions `binary`/`diff=`.
	pub check_diff_attr: bool,
}

#[cfg(test)]
impl FastWorktreeDelta {
	pub(crate) const fn retained_content_bytes(&self) -> usize {
		0
	}
}

pub(crate) fn hash_blob_bytes(kind: gix::hash::Kind, bytes: &[u8]) -> Result<gix::ObjectId> {
	gix::objs::compute_hash(kind, gix::objs::Kind::Blob, bytes).map_err(be("git diff"))
}

/// Re-read one deferred or changed worktree entry at render time, verifying it
/// still matches the stamp captured during scanning so contents are never
/// retained across files. Returns `None` on mismatch, error, oversized entry,
/// or CR byte so the caller falls back cleanly to `gix`.
pub(crate) fn read_delta_bytes(
	repo_root: &Path,
	rel_path: &str,
	mode: gix::objs::tree::EntryMode,
	expected_stamp: FileStamp,
	big_file_threshold: u64,
) -> Option<Vec<u8>> {
	if !is_safe_index_path(rel_path.as_bytes()) {
		return None;
	}
	#[cfg(not(unix))]
	{
		let _ = (repo_root, rel_path, mode, expected_stamp, big_file_threshold);
		None
	}
	#[cfg(unix)]
	{
		use std::{
			io::Read,
			os::{
				fd::{AsRawFd, FromRawFd, OwnedFd},
				unix::ffi::{OsStrExt, OsStringExt},
			},
		};

		#[cfg(test)]
		{
			let _g = counter_test_read_guard();
			FAST_READ_BYTES_CALLS.fetch_add(1, Ordering::Relaxed);
		}
		let full = repo_root.join(rel_path);
		if mode.kind() == gix::objs::tree::EntryKind::Link {
			let cpath = CString::new(full.as_os_str().as_bytes()).ok()?;
			let mut st = std::mem::MaybeUninit::<libc::stat>::uninit();
			// SAFETY: `cpath` is NUL-terminated and `st` is writable.
			if unsafe { libc::lstat(cpath.as_ptr(), st.as_mut_ptr()) } != 0 {
				return None;
			}
			// SAFETY: `libc::lstat` returned 0, initializing `st`.
			let st = unsafe { st.assume_init() };
			if st.st_mode & libc::S_IFMT != libc::S_IFLNK
				|| FileStamp::from_stat(&st) != expected_stamp
			{
				return None;
			}
			let target = std::fs::read_link(&full).ok()?;
			let bytes = target.into_os_string().into_vec();
			let len = bytes.len() as u64;
			if len != expected_stamp.size || (big_file_threshold > 0 && len > big_file_threshold) {
				return None;
			}
			return Some(bytes);
		}
		let cpath = CString::new(full.as_os_str().as_bytes()).ok()?;
		// SAFETY: `cpath` is NUL-terminated; O_NOFOLLOW rejects symlink swaps.
		let fd =
			unsafe { libc::open(cpath.as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW) };
		if fd < 0 {
			return None;
		}
		// SAFETY: `fd >= 0` was just returned by `libc::open` and is uniquely
		// owned here.
		let mut file = std::fs::File::from(unsafe { OwnedFd::from_raw_fd(fd) });
		let st = unix_walk::fstat_fd(file.as_raw_fd())?;
		if st.st_mode & libc::S_IFMT != libc::S_IFREG || FileStamp::from_stat(&st) != expected_stamp {
			return None;
		}
		let size = st.st_size.max(0) as u64;
		if big_file_threshold > 0 && size > big_file_threshold {
			return None;
		}
		let mut buf = Vec::with_capacity(usize::try_from(size).unwrap_or(0));
		file.read_to_end(&mut buf).ok()?;
		let st2 = unix_walk::fstat_fd(file.as_raw_fd())?;
		if FileStamp::from_stat(&st2) != expected_stamp
			|| buf.len() as u64 != expected_stamp.size
			|| buf.contains(&b'\r')
		{
			return None;
		}
		Some(buf)
	}
}

#[cfg(unix)]
fn fast_ready(repo: &GitRepo) -> Result<Option<(Arc<CachedIndex>, Arc<CachedConfig>)>> {
	if repo.is_reftable() {
		return Ok(None);
	}
	let Some(cidx) = repo.cached_index()? else {
		return Ok(None);
	};
	if cidx.has_unmerged
		|| cidx.has_unsafe_path
		|| cidx.has_gitlink
		|| cidx.has_skip_assume
		|| cidx.has_ita
		|| cidx.has_unsupported
		|| cidx.dirs().is_none()
	{
		return Ok(None);
	}
	let cfg = repo.cached_config()?;
	if cfg.ignore_case || cfg.sparse_or_split || cfg.unsupported_cfg {
		return Ok(None);
	}
	Ok(Some((cidx, cfg)))
}

/// Fast in-process `status_summary`: cached index + recursive `TREE` ext staged
/// count + persistent-pool parent-fd `openat`/`fstatat` walk with sound
/// dir-stamp `readdir` caching. Returns `Ok(None)` to fall back to git CLI.
pub(crate) fn fast_status_summary(repo: &GitRepo) -> Result<Option<StatusSummary>> {
	let res = fast_status_summary_inner(repo)?;
	if res.is_some() {
		STATUS_FAST.fetch_add(1, Ordering::Relaxed);
	} else {
		STATUS_FALLBACK.fetch_add(1, Ordering::Relaxed);
	}
	Ok(res)
}

fn fast_status_summary_inner(repo: &GitRepo) -> Result<Option<StatusSummary>> {
	#[cfg(not(unix))]
	{
		let _ = repo;
		Ok(None)
	}
	#[cfg(unix)]
	{
		let Some((cidx, cfg)) = fast_ready(repo)? else {
			return Ok(None);
		};
		let (head_sha, head_tree_id) = repo.cached_head_tree()?;
		let Some((unstaged, untracked)) = unix_walk::scan_status(repo, &cidx, &cfg) else {
			return Ok(None);
		};
		let staged = if head_sha.is_none() {
			cidx.index.entries().len() as u32
		} else if cidx.tree_root_oid == Some(head_tree_id) {
			0
		} else {
			let gix_repo = repo.gix()?;
			// Fall back to `git status` when both additions and deletions exist or
			// no TREE ext is present: gix checks `diff.renames` rather than
			// `status.renames` and miscounts `status.renames=copies`/`false`.
			let Some(n) = fast_staged_count(&gix_repo, &cidx.index, head_tree_id)? else {
				return Ok(None);
			};
			n
		};
		Ok(Some(StatusSummary { staged, unstaged, untracked }))
	}
}

/// Recursive `TREE`-extension diff against `head_tree_id`. Skips matching
/// subtrees in O(1); returns `Ok(None)` when rename pairing is possible
/// (both additions and deletions exist) or when the index lacks a tree ext.
#[cfg(unix)]
fn fast_staged_count(
	repo: &gix::Repository,
	index: &gix::index::File,
	head_tree_id: gix::ObjectId,
) -> Result<Option<u32>> {
	let Some(root_ext) = index.tree() else {
		return Ok(None);
	};
	let (mut adds, mut dels, mut mods) = (0u32, 0u32, 0u32);
	let ok = diff_ext_tree(
		repo,
		index,
		index.entries(),
		b"",
		root_ext,
		head_tree_id,
		&mut adds,
		&mut dels,
		&mut mods,
	)?;
	Ok(ok.then_some(adds + dels + mods))
}

#[cfg(unix)]
fn count_tree_leaves(repo: &gix::Repository, id: gix::ObjectId) -> Result<u32> {
	let tree = repo.find_tree(id).map_err(be("git status"))?;
	let mut total = 0u32;
	for entry in tree.iter() {
		let entry = entry.map_err(be("git status"))?;
		if entry.mode().is_tree() {
			total += count_tree_leaves(repo, entry.id().detach())?;
		} else {
			total += 1;
		}
	}
	Ok(total)
}

#[cfg(unix)]
fn diff_ext_tree(
	repo: &gix::Repository,
	index: &gix::index::File,
	entries: &[gix::index::Entry],
	prefix: &[u8],
	ext: &gix::index::extension::Tree,
	head_tree_id: gix::ObjectId,
	adds: &mut u32,
	dels: &mut u32,
	mods: &mut u32,
) -> Result<bool> {
	if ext.num_entries.is_some() && ext.id == head_tree_id {
		return Ok(true);
	}
	let tree = repo.find_tree(head_tree_id).map_err(be("git status"))?;
	let mut head_files: HashMap<BString, (gix::ObjectId, gix::objs::tree::EntryMode)> =
		HashMap::new();
	let mut head_dirs: HashMap<BString, gix::ObjectId> = HashMap::new();
	for ent in tree.iter() {
		let ent = ent.map_err(be("git status"))?;
		let name = BString::from(ent.filename().as_bytes());
		if ent.mode().is_tree() {
			head_dirs.insert(name, ent.id().detach());
		} else {
			head_files.insert(name, (ent.id().detach(), ent.mode()));
		}
	}
	let mut ext_children: HashMap<&[u8], &gix::index::extension::Tree> =
		HashMap::with_capacity(ext.children.len());
	for child in &ext.children {
		ext_children.insert(child.name.as_bytes(), child);
	}
	// Walk sorted `entries` belonging to `prefix`, grouping contiguous subdirs.
	let mut i = 0usize;
	while i < entries.len() {
		let p = entries[i].path(index);
		let rest = if prefix.is_empty() {
			p.as_bytes()
		} else if let Some(r) = p
			.as_bytes()
			.strip_prefix(prefix)
			.and_then(|r| r.strip_prefix(b"/"))
		{
			r
		} else {
			return Ok(false);
		};
		if let Some(slash) = rest.iter().position(|&b| b == b'/') {
			let sub = &rest[..slash];
			let sub_prefix_len = prefix.len() + usize::from(!prefix.is_empty()) + sub.len();
			let start = i;
			i += 1;
			while i < entries.len() {
				let np = entries[i].path(index).as_bytes();
				if np.len() > sub_prefix_len
					&& np[sub_prefix_len] == b'/'
					&& np[..sub_prefix_len] == p.as_bytes()[..sub_prefix_len]
				{
					i += 1;
				} else {
					break;
				}
			}
			let sub_entries = &entries[start..i];
			if let Some(head_sub) = head_dirs.remove(sub) {
				let Some(child_ext) = ext_children.get(sub) else {
					return Ok(false);
				};
				let sub_prefix = &p.as_bytes()[..sub_prefix_len];
				if !diff_ext_tree(
					repo,
					index,
					sub_entries,
					sub_prefix,
					child_ext,
					head_sub,
					adds,
					dels,
					mods,
				)? {
					return Ok(false);
				}
			} else {
				*adds += sub_entries.len() as u32;
				if *dels > 0 {
					return Ok(false);
				}
			}
		} else {
			let e = &entries[i];
			i += 1;
			if let Some((oid, mode)) = head_files.remove(rest) {
				if e.id != oid || e.mode.to_tree_entry_mode() != Some(mode) {
					*mods += 1;
				}
			} else {
				*adds += 1;
				if *dels > 0 {
					return Ok(false);
				}
			}
		}
	}
	if !head_files.is_empty() || !head_dirs.is_empty() {
		*dels += head_files.len() as u32;
		for sub_id in head_dirs.into_values() {
			*dels += count_tree_leaves(repo, sub_id)?;
		}
		if *adds > 0 {
			return Ok(false);
		}
	}
	Ok(true)
}

/// Fast worktree diff detection: parallel `fstatat` across tracked dirs,
/// streams same-size checks in a fixed 16 KiB buffer, and keeps only metadata
/// (never file contents) so render-time reads stay bounded by one file.
pub(crate) fn fast_worktree_deltas(
	repo: &GitRepo,
	files: &[String],
) -> Result<Option<(Vec<FastWorktreeDelta>, gix::diff::blob::Algorithm, u64)>> {
	#[cfg(not(unix))]
	{
		let _ = (repo, files);
		Ok(None)
	}
	#[cfg(unix)]
	{
		if files.iter().any(|f| {
			f.is_empty()
				|| f == "."
				|| f.starts_with("./")
				|| f.contains(['*', '?', '[', ':', '\\'])
				|| f.contains("//")
				|| f.contains("..")
		}) {
			return Ok(None);
		}
		let Some((cidx, cfg)) = fast_ready(repo)? else {
			return Ok(None);
		};
		let Some(deltas) = unix_walk::scan_deltas(repo, &cidx, &cfg, files) else {
			return Ok(None);
		};
		if cfg.big_file_threshold > 0 && !deltas.is_empty() {
			let gix_repo = repo.gix()?;
			for d in &deltas {
				if !d.old_id.is_null()
					&& gix_repo
						.try_find_header(d.old_id)
						.ok()
						.flatten()
						.is_some_and(|h| h.size() > cfg.big_file_threshold)
				{
					return Ok(None);
				}
			}
		}
		Ok(Some((deltas, cfg.diff_algorithm, cfg.big_file_threshold)))
	}
}

#[cfg(unix)]
pub(super) mod unix_walk {
	use std::{
		collections::VecDeque,
		ffi::{CStr, CString},
		io::Read,
		os::{
			fd::{AsRawFd, FromRawFd, OwnedFd},
			unix::ffi::OsStrExt,
		},
		sync::{
			Arc, Condvar, Mutex, OnceLock,
			atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering},
		},
	};

	use gix::{
		bstr::{BString, ByteSlice},
		index::entry::Mode,
	};

	use super::{
		AttrFlags, CachedConfig, CachedDir, CachedIndex, FastWorktreeDelta, FileStamp, IgnoreLayer,
		PARALLEL_THRESHOLD, StatusCache, lock, now_ns,
	};
	use crate::git::{GitRepo, path_matches};

	pub(super) struct Dir(*mut libc::DIR);
	impl Drop for Dir {
		fn drop(&mut self) {
			// SAFETY: came from fdopendir and closed once.
			unsafe { libc::closedir(self.0) };
		}
	}
	impl Dir {
		pub(super) fn open(fd: OwnedFd) -> Option<Self> {
			// SAFETY: fd ownership moves into fdopendir on success.
			let p = unsafe { libc::fdopendir(fd.as_raw_fd()) };
			if p.is_null() {
				None
			} else {
				std::mem::forget(fd);
				Some(Self(p))
			}
		}

		pub(super) fn fd(&self) -> libc::c_int {
			// SAFETY: self.0 is live for &self.
			unsafe { libc::dirfd(self.0) }
		}

		pub(super) fn next_entry(&mut self) -> Option<std::io::Result<(*const libc::dirent, &CStr)>> {
			clear_errno();
			// SAFETY: self.0 is valid; d_name is NUL-terminated.
			let e = unsafe { libc::readdir(self.0) };
			if e.is_null() {
				let err = std::io::Error::last_os_error();
				return (err.raw_os_error() != Some(0)).then_some(Err(err));
			}
			// SAFETY: `e` is non-null from `readdir` and `d_name` is
			// NUL-terminated.
			let name = unsafe { CStr::from_ptr((*e).d_name.as_ptr()) };
			Some(Ok((e.cast_const(), name)))
		}
	}
	#[inline]
	fn clear_errno() {
		// SAFETY: libc's thread-local errno slot is always valid for writes.
		unsafe {
			#[cfg(any(target_os = "linux", target_os = "android"))]
			{
				*libc::__errno_location() = 0;
			}
			#[cfg(any(target_os = "macos", target_os = "ios", target_os = "freebsd"))]
			{
				*libc::__error() = 0;
			}
		}
	}
	fn open_at_res(parent: libc::c_int, name: &CStr) -> std::io::Result<OwnedFd> {
		// SAFETY: name is NUL-terminated relative to parent.
		let fd = unsafe {
			libc::openat(
				parent,
				name.as_ptr(),
				libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC | libc::O_NOFOLLOW,
			)
		};
		if fd >= 0 {
			// SAFETY: `fd >= 0` was just returned by `libc::openat` and is
			// uniquely owned here.
			Ok(unsafe { OwnedFd::from_raw_fd(fd) })
		} else {
			Err(std::io::Error::last_os_error())
		}
	}
	fn open_at(parent: libc::c_int, name: &CStr) -> Option<OwnedFd> {
		open_at_res(parent, name).ok()
	}
	pub(super) fn fstat_fd(fd: libc::c_int) -> Option<libc::stat> {
		let mut st = std::mem::MaybeUninit::<libc::stat>::uninit();
		// SAFETY: valid fd and writable stat buffer.
		if unsafe { libc::fstat(fd, st.as_mut_ptr()) } != 0 {
			return None;
		}
		// SAFETY: `libc::fstat` returned 0, initializing `st`.
		Some(unsafe { st.assume_init() })
	}
	fn lstat_at(dirfd: libc::c_int, name: &CStr) -> std::io::Result<libc::stat> {
		let mut st = std::mem::MaybeUninit::<libc::stat>::uninit();
		// SAFETY: valid NUL-terminated name and stat buffer.
		if unsafe { libc::fstatat(dirfd, name.as_ptr(), st.as_mut_ptr(), libc::AT_SYMLINK_NOFOLLOW) }
			!= 0
		{
			return Err(std::io::Error::last_os_error());
		}
		// SAFETY: `libc::fstatat` returned 0, initializing `st`.
		Ok(unsafe { st.assume_init() })
	}
	#[derive(Clone, Copy, PartialEq, Eq)]
	enum EntryKind {
		Dir,
		FileOrLink,
		Special,
	}
	fn entry_kind(dirfd: libc::c_int, ent: *const libc::dirent, name: &CStr) -> Option<EntryKind> {
		// SAFETY: ent is valid from readdir.
		match unsafe { (*ent).d_type } {
			libc::DT_DIR => Some(EntryKind::Dir),
			libc::DT_REG | libc::DT_LNK => Some(EntryKind::FileOrLink),
			libc::DT_FIFO | libc::DT_SOCK | libc::DT_CHR | libc::DT_BLK => Some(EntryKind::Special),
			_ => lstat_at(dirfd, name)
				.ok()
				.map(|s| match s.st_mode & libc::S_IFMT {
					libc::S_IFDIR => EntryKind::Dir,
					libc::S_IFREG | libc::S_IFLNK => EntryKind::FileOrLink,
					_ => EntryKind::Special,
				}),
		}
	}
	fn stream_hash_and_check_cr(
		dirfd: libc::c_int,
		name: &CStr,
		mode: Mode,
		hash_kind: gix::hash::Kind,
	) -> Option<(gix::ObjectId, u64, bool)> {
		#[cfg(test)]
		{
			let _g = super::counter_test_read_guard();
			super::FAST_READ_BYTES_CALLS.fetch_add(1, Ordering::Relaxed);
		}
		if mode == Mode::SYMLINK {
			let mut buf = vec![0u8; 4096];
			loop {
				// SAFETY: valid buffer and NUL-terminated name.
				let n = unsafe {
					libc::readlinkat(dirfd, name.as_ptr(), buf.as_mut_ptr().cast(), buf.len())
				};
				if n < 0 {
					return None;
				}
				if (n as usize) < buf.len() {
					buf.truncate(n as usize);
					let oid = hash_blob(hash_kind, &buf)?;
					return Some((oid, buf.len() as u64, false));
				}
				buf.resize(buf.len() * 2, 0);
			}
		}
		// SAFETY: valid NUL-terminated name relative to dirfd; O_NOFOLLOW avoids
		// reading through a swapped symlink.
		let fd = unsafe {
			libc::openat(dirfd, name.as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW)
		};
		if fd < 0 {
			return None;
		}
		// SAFETY: `fd >= 0` was just returned by `libc::openat` and is uniquely
		// owned here.
		let mut f = std::fs::File::from(unsafe { OwnedFd::from_raw_fd(fd) });
		let st = fstat_fd(f.as_raw_fd())?;
		if st.st_mode & libc::S_IFMT != libc::S_IFREG
			|| st.st_size < 0
			|| st.st_size >= i64::from(u32::MAX)
		{
			return None;
		}
		let expected = st.st_size as u64;
		let mut hasher = gix::hash::hasher(hash_kind);
		hasher.update(format!("blob {expected}\0").as_bytes());
		let mut buf = [0u8; 16 * 1024];
		let mut total = 0u64;
		let mut has_cr = false;
		loop {
			let n = f.read(&mut buf).ok()?;
			if n == 0 {
				break;
			}
			let chunk = &buf[..n];
			has_cr |= chunk.contains(&b'\r');
			total = total.checked_add(n as u64)?;
			if total > expected {
				return None;
			}
			hasher.update(chunk);
		}
		if total != expected {
			return None;
		}
		let oid = hasher.try_finalize().ok()?;
		Some((oid, total, has_cr))
	}
	fn stat_clean(
		st: &libc::stat,
		e: &gix::index::Entry,
		index: &gix::index::File,
		fm: bool,
	) -> bool {
		let ft = st.st_mode & libc::S_IFMT;
		let mode_ok = match e.mode {
			Mode::FILE => ft == libc::S_IFREG && (!fm || st.st_mode & 0o100 == 0),
			Mode::FILE_EXECUTABLE => ft == libc::S_IFREG && (!fm || st.st_mode & 0o100 != 0),
			Mode::SYMLINK => ft == libc::S_IFLNK,
			_ => false,
		};
		let es = &e.stat;
		mode_ok
			&& (es.mtime.secs != 0 || es.mtime.nsecs != 0)
			&& es.mtime.secs == st.st_mtime as u32
			&& es.mtime.nsecs == st.st_mtime_nsec as u32
			&& es.ctime.secs == st.st_ctime as u32
			&& es.ctime.nsecs == st.st_ctime_nsec as u32
			&& es.dev == st.st_dev as u32
			&& es.ino == st.st_ino as u32
			&& es.uid == st.st_uid
			&& es.gid == st.st_gid
			&& es.size == st.st_size as u32
			&& !es.is_racy(index.timestamp(), Default::default())
	}
	fn disk_mode(st: &libc::stat, fm: bool, fallback: Mode) -> Option<Mode> {
		match st.st_mode & libc::S_IFMT {
			libc::S_IFREG => Some(if fm {
				if st.st_mode & 0o100 != 0 {
					Mode::FILE_EXECUTABLE
				} else {
					Mode::FILE
				}
			} else if fallback == Mode::FILE_EXECUTABLE {
				Mode::FILE_EXECUTABLE
			} else {
				Mode::FILE
			}),
			libc::S_IFLNK => Some(Mode::SYMLINK),
			_ => None,
		}
	}
	fn join(dir: &[u8], name: &[u8]) -> BString {
		let mut out = Vec::with_capacity(dir.len() + usize::from(!dir.is_empty()) + name.len());
		if !dir.is_empty() {
			out.extend_from_slice(dir);
			out.push(b'/');
		}
		out.extend_from_slice(name);
		out.into()
	}
	fn build_search(layers: &[Arc<IgnoreLayer>]) -> Option<gix::ignore::Search> {
		let mut s = gix::ignore::Search::default();
		for l in layers {
			s.add_patterns_buffer(&l.raw, l.source.clone(), None, Default::default())
				.ok()?;
		}
		Some(s)
	}
	fn ignored(s: &gix::ignore::Search, rel: &[u8], is_dir: bool) -> bool {
		s.pattern_matching_relative_path(
			rel.as_bstr(),
			Some(is_dir),
			gix::glob::pattern::Case::Sensitive,
		)
		.is_some_and(|m| !m.pattern.is_negative())
	}
	fn hash_blob(kind: gix::hash::Kind, bytes: &[u8]) -> Option<gix::ObjectId> {
		gix::objs::compute_hash(kind, gix::objs::Kind::Blob, bytes).ok()
	}
	type JobFn = Arc<dyn Fn() + Send + Sync>;
	struct PoolJob {
		run:      JobFn,
		panicked: AtomicBool,
	}
	impl PoolJob {
		fn invoke(&self) {
			if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (self.run)())).is_err() {
				self.panicked.store(true, Ordering::Release);
			}
		}
	}
	struct PoolState {
		epoch:    u64,
		active:   usize,
		job:      Option<(u64, Arc<PoolJob>)>,
		shutdown: bool,
	}
	/// Releases `PoolState::active` even if a worker unwinds while disposing a
	/// panic payload, so `Pool::run` can never deadlock waiting on `done_cv`.
	struct ActiveGuard<'a> {
		state:   &'a Mutex<PoolState>,
		done_cv: &'a Condvar,
	}
	impl Drop for ActiveGuard<'_> {
		fn drop(&mut self) {
			let mut g = lock(self.state);
			g.active -= 1;
			if g.active == 0 {
				self.done_cv.notify_all();
			}
		}
	}
	pub(super) struct Pool {
		call_mu: Mutex<()>,
		state:   Arc<Mutex<PoolState>>,
		cv:      Arc<Condvar>,
		done_cv: Arc<Condvar>,
		workers: Vec<std::thread::JoinHandle<()>>,
	}
	impl Drop for Pool {
		fn drop(&mut self) {
			{
				let mut g = lock(&self.state);
				g.shutdown = true;
				g.job = None;
			}
			self.cv.notify_all();
			for handle in self.workers.drain(..) {
				let _ = handle.join();
			}
		}
	}
	impl Pool {
		pub(super) fn new(extra: usize) -> Self {
			let state = Arc::new(Mutex::new(PoolState {
				epoch:    0,
				active:   0,
				job:      None,
				shutdown: false,
			}));
			let cv = Arc::new(Condvar::new());
			let done_cv = Arc::new(Condvar::new());
			let mut workers = Vec::with_capacity(extra);
			// Fallible spawn: any threads that fail to start simply leave work
			// to the remaining workers and the caller thread.
			for i in 0..extra {
				let (s, cv, done) = (Arc::clone(&state), Arc::clone(&cv), Arc::clone(&done_cv));
				if let Ok(handle) = std::thread::Builder::new()
					.name(format!("vcs-stat-{i}"))
					.spawn(move || {
						let mut seen = 0u64;
						loop {
							let job = {
								let mut g = lock(&s);
								loop {
									if let Some((epoch, j)) = &g.job
										&& *epoch != seen
									{
										seen = *epoch;
										let j = Arc::clone(j);
										g.active += 1;
										break j;
									}
									if g.shutdown {
										return;
									}
									g = cv
										.wait(g)
										.unwrap_or_else(std::sync::PoisonError::into_inner);
								}
							};
							let _guard = ActiveGuard { state: &s, done_cv: &done };
							job.invoke();
						}
					}) {
					workers.push(handle);
				}
			}
			Self { call_mu: Mutex::new(()), state, cv, done_cv, workers }
		}

		fn global() -> &'static Self {
			static POOL: OnceLock<Pool> = OnceLock::new();
			POOL.get_or_init(|| {
				let extra = std::thread::available_parallelism().map_or(0, |n| n.get().clamp(1, 8) - 1);
				Self::new(extra)
			})
		}

		/// Returns `true` if any thread panicked while running `job`.
		pub(super) fn run(&self, parallel: bool, job: JobFn) -> bool {
			let pool_job = Arc::new(PoolJob { run: job, panicked: AtomicBool::new(false) });
			if !parallel {
				pool_job.invoke();
				return pool_job.panicked.load(Ordering::Acquire);
			}
			let Ok(_call) = self.call_mu.try_lock() else {
				pool_job.invoke();
				return pool_job.panicked.load(Ordering::Acquire);
			};
			{
				let mut g = lock(&self.state);
				g.epoch = g.epoch.wrapping_add(1).max(1);
				let epoch = g.epoch;
				g.job = Some((epoch, Arc::clone(&pool_job)));
			}
			self.cv.notify_all();
			pool_job.invoke();
			let mut g = lock(&self.state);
			g.job = None;
			while g.active > 0 {
				g = self
					.done_cv
					.wait(g)
					.unwrap_or_else(std::sync::PoisonError::into_inner);
			}
			pool_job.panicked.load(Ordering::Acquire)
		}
	}

	const MAX_QUEUED_DIRS: usize = 64;
	const SPLIT_MIN_ENTRIES: u32 = 48;

	/// Releases an in-flight queue slot even on panic so sibling workers exit
	/// instead of waiting forever on `cv`.
	struct InFlightGuard<'a>(&'a WalkQueue);
	impl Drop for InFlightGuard<'_> {
		fn drop(&mut self) {
			if self.0.in_flight.fetch_sub(1, Ordering::AcqRel) == 1 {
				let _q = lock(&self.0.queue);
				self.0.cv.notify_all();
			}
		}
	}

	pub(super) struct WalkQueue {
		queue:     Mutex<VecDeque<(OwnedFd, usize)>>,
		in_flight: AtomicUsize,
		cv:        Condvar,
		aborted:   AtomicBool,
	}
	impl WalkQueue {
		pub(super) fn new(root_fd: OwnedFd) -> Self {
			let mut q = VecDeque::new();
			q.push_back((root_fd, 0));
			Self {
				queue:     Mutex::new(q),
				in_flight: AtomicUsize::new(1),
				cv:        Condvar::new(),
				aborted:   AtomicBool::new(false),
			}
		}

		/// Returns `true` if draining aborted or a visitor panicked.
		pub(super) fn drain(&self, mut visit: impl FnMut(&Self, OwnedFd, usize)) -> bool {
			loop {
				let item = {
					let mut q = lock(&self.queue);
					loop {
						if let Some(it) = q.pop_front() {
							break Some(it);
						}
						if self.in_flight.load(Ordering::Acquire) == 0 {
							break None;
						}
						q = self
							.cv
							.wait(q)
							.unwrap_or_else(std::sync::PoisonError::into_inner);
					}
				};
				let Some((fd, dir_idx)) = item else {
					break;
				};
				let _guard = InFlightGuard(self);
				if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
					visit(self, fd, dir_idx);
				}))
				.is_err()
				{
					self.stop();
					break;
				}
			}
			self.aborted.load(Ordering::Acquire)
		}

		pub(super) fn try_enqueue(&self, fd: OwnedFd, dir_idx: usize) -> Option<OwnedFd> {
			let mut q = lock(&self.queue);
			if self.aborted.load(Ordering::Acquire) || q.len() >= MAX_QUEUED_DIRS {
				return Some(fd);
			}
			self.in_flight.fetch_add(1, Ordering::AcqRel);
			q.push_back((fd, dir_idx));
			self.cv.notify_one();
			None
		}

		fn stop(&self) {
			let mut q = lock(&self.queue);
			self.aborted.store(true, Ordering::Release);
			let dropped = q.len();
			q.clear();
			if dropped > 0 {
				self.in_flight.fetch_sub(dropped, Ordering::AcqRel);
			}
			self.cv.notify_all();
		}
	}
	fn combined_gitattrs(
		repo: &GitRepo,
		cidx: &CachedIndex,
		cfg: &CachedConfig,
	) -> Option<AttrFlags> {
		let mut flags = cfg.cfg_attrs;
		for p in &cidx.gitattr_paths {
			let Some(f) = repo.cached_attr_flags(p, true) else {
				lock(&repo.cache).status = StatusCache::default();
				return None;
			};
			flags.merge(f);
		}
		Some(flags)
	}
	fn open_root(repo: &GitRepo) -> Option<OwnedFd> {
		let c_root = CString::new(repo.root().as_os_str().as_bytes()).ok()?;
		open_at(libc::AT_FDCWD, &c_root)
	}

	/// Check a single tracked file for `status_summary`. Returns `None` to fall
	/// back.
	fn check_tracked_status(
		dirfd: libc::c_int,
		name: &CStr,
		e: &gix::index::Entry,
		index: &gix::index::File,
		cfg: &CachedConfig,
		attrs: AttrFlags,
		hash_kind: gix::hash::Kind,
	) -> Option<(bool, bool)> {
		let Ok(st) = lstat_at(dirfd, name) else {
			return Some((true, false));
		};
		if st.st_mode & libc::S_IFMT == libc::S_IFDIR {
			return None;
		}
		if stat_clean(&st, e, index, cfg.file_mode) {
			return Some((false, false));
		}
		let mode = disk_mode(&st, cfg.file_mode, e.mode)?;
		if mode != e.mode {
			return Some((true, true));
		}
		if mode != Mode::SYMLINK {
			if st.st_size < 0 || st.st_size >= i64::from(u32::MAX) {
				return None;
			}
			if e.stat.size != 0
				&& cfg.no_cfg_filters
				&& !attrs.complex_filter
				&& st.st_size as u64 != u64::from(e.stat.size)
			{
				return Some((true, true));
			}
		}
		if mode != Mode::SYMLINK && (!cfg.no_cfg_filters || attrs.complex_filter) {
			return None;
		}
		let (oid, _len, has_cr) = stream_hash_and_check_cr(dirfd, name, mode, hash_kind)?;
		// Without `filter=`/`ident`/`working-tree-encoding`, clean conversion is
		// guaranteed identity when no CR byte is present.
		if mode != Mode::SYMLINK && has_cr {
			return None;
		}
		Some((oid != e.id, true))
	}

	struct WarmJob {
		wq:          WalkQueue,
		cidx:        Arc<CachedIndex>,
		cfg:         Arc<CachedConfig>,
		cached_dirs: Arc<Vec<Option<CachedDir>>>,
		attrs:       AttrFlags,
		now:         i128,
		unstaged:    AtomicU32,
		untracked:   AtomicU32,
		abort:       AtomicBool,
	}
	impl WarmJob {
		fn visit_dir(&self, wq: &WalkQueue, fd: OwnedFd, dir_idx: usize) {
			if self.abort.load(Ordering::Relaxed) {
				return;
			}
			let Some(Some(cd)) = self.cached_dirs.get(dir_idx) else {
				self.abort.store(true, Ordering::Relaxed);
				wq.stop();
				return;
			};
			if cd.has_untracked_dir || !cd.stamp.is_fresh(self.now) {
				self.abort.store(true, Ordering::Relaxed);
				wq.stop();
				return;
			}
			let dfd = fd.as_raw_fd();
			let Some(st) = fstat_fd(dfd) else {
				self.abort.store(true, Ordering::Relaxed);
				wq.stop();
				return;
			};
			let cur_stamp = FileStamp::from_stat(&st);
			if cur_stamp != cd.stamp || !cur_stamp.is_fresh(self.now) {
				self.abort.store(true, Ordering::Relaxed);
				wq.stop();
				return;
			}
			let tr = &self.cidx.dirs_slice()[dir_idx];
			let hash_kind = self.cidx.index.object_hash();
			let mut local_unstaged = 0u32;
			for (cbase, idx) in &tr.files {
				let e = &self.cidx.index.entries()[*idx];
				if let Some((changed, _)) = check_tracked_status(
					dfd,
					cbase,
					e,
					&self.cidx.index,
					&self.cfg,
					self.attrs,
					hash_kind,
				) {
					local_unstaged += u32::from(changed);
				} else {
					self.abort.store(true, Ordering::Relaxed);
					wq.stop();
					return;
				}
			}
			if local_unstaged > 0 {
				self.unstaged.fetch_add(local_unstaged, Ordering::Relaxed);
			}
			if cd.untracked_files > 0 {
				self
					.untracked
					.fetch_add(cd.untracked_files, Ordering::Relaxed);
			}
			for (cchild, sub_idx) in &tr.subdirs {
				if self.abort.load(Ordering::Relaxed) {
					return;
				}
				let Some(cfd) = open_at(dfd, cchild) else {
					self.abort.store(true, Ordering::Relaxed);
					wq.stop();
					return;
				};
				if self.cidx.dirs_slice()[*sub_idx].total >= SPLIT_MIN_ENTRIES {
					if let Some(inline_fd) = wq.try_enqueue(cfd, *sub_idx) {
						self.visit_dir(wq, inline_fd, *sub_idx);
					}
				} else {
					self.visit_dir(wq, cfd, *sub_idx);
				}
			}
		}
	}

	fn scan_warm_dirs(
		root_fd: OwnedFd,
		cidx: &Arc<CachedIndex>,
		cfg: &Arc<CachedConfig>,
		attrs: AttrFlags,
		cached_dirs: Arc<Vec<Option<CachedDir>>>,
		now: i128,
	) -> Option<(u32, u32)> {
		let parallel = cidx.index.entries().len() >= PARALLEL_THRESHOLD;
		let job = Arc::new(WarmJob {
			wq: WalkQueue::new(root_fd),
			cidx: Arc::clone(cidx),
			cfg: Arc::clone(cfg),
			cached_dirs,
			attrs,
			now,
			unstaged: AtomicU32::new(0),
			untracked: AtomicU32::new(0),
			abort: AtomicBool::new(false),
		});
		let run = Arc::clone(&job);
		let panicked = Pool::global().run(
			parallel,
			Arc::new(move || {
				if run.wq.drain(|wq, fd, idx| run.visit_dir(wq, fd, idx)) {
					run.abort.store(true, Ordering::Release);
				}
			}),
		);
		if panicked || job.abort.load(Ordering::Acquire) {
			None
		} else {
			Some((job.unstaged.load(Ordering::Relaxed), job.untracked.load(Ordering::Relaxed)))
		}
	}

	struct Ctx<'a> {
		repo:            &'a GitRepo,
		cidx:            &'a CachedIndex,
		cfg:             &'a CachedConfig,
		attrs:           AttrFlags,
		hash_kind:       gix::hash::Kind,
		unstaged:        u32,
		untracked:       u32,
		checked_content: bool,
		saw_new_ga:      bool,
		fallback:        bool,
		layers:          Vec<Arc<IgnoreLayer>>,
		ignore_files:    Vec<(BString, FileStamp)>,
		dirs_out:        Vec<Option<CachedDir>>,
		cached_count:    usize,
	}
	impl Ctx<'_> {
		fn push_gi(&mut self, dirfd: libc::c_int, rel: &[u8]) -> bool {
			let Ok(st) = lstat_at(dirfd, c".gitignore") else {
				return false;
			};
			if (st.st_mode & libc::S_IFMT) == libc::S_IFLNK {
				self.fallback = true;
				return false;
			}
			let Some((stamp, layer)) = self.repo.cached_gitignore(rel) else {
				self.fallback = true;
				return false;
			};
			self.ignore_files.push((join(rel, b".gitignore"), stamp));
			if let Some(l) = layer {
				self.layers.push(l);
				true
			} else {
				false
			}
		}

		fn dir_has_untracked(
			&mut self,
			fd: OwnedFd,
			rel: &[u8],
			outer: &gix::ignore::Search,
		) -> bool {
			let Some(mut d) = Dir::open(fd) else {
				self.fallback = true;
				return false;
			};
			let dfd = d.fd();
			let pushed = self.push_gi(dfd, rel);
			if self.fallback {
				return false;
			}
			let local = if pushed {
				let Some(s) = build_search(&self.layers) else {
					self.layers.pop();
					self.fallback = true;
					return false;
				};
				Some(s)
			} else {
				None
			};
			let s = local.as_ref().unwrap_or(outer);
			let (mut found, mut subs) = (false, Vec::new());
			while let Some(res) = d.next_entry() {
				let Ok((ent, cn)) = res else {
					self.fallback = true;
					break;
				};
				let nb = cn.to_bytes();
				if nb == b"." || nb == b".." {
					continue;
				}
				if nb == b".git" {
					// Empty `.git` dirs and non-repo `.git` files diverge from
					// nested repos; let `git status` classify them.
					self.fallback = true;
					break;
				}
				let Some(kind) = entry_kind(dfd, ent, cn) else {
					self.fallback = true;
					break;
				};
				if kind == EntryKind::Special {
					continue;
				}
				let is_dir = kind == EntryKind::Dir;
				let child = join(rel, nb);
				if ignored(s, &child, is_dir) {
					continue;
				}
				if is_dir {
					subs.push((cn.to_owned(), child));
				} else {
					found = true;
					break;
				}
			}
			if !found && !self.fallback {
				for (cn, child) in subs {
					if let Some(cfd) = open_at(dfd, &cn)
						&& self.dir_has_untracked(cfd, &child, s)
					{
						found = true;
						break;
					}
					if self.fallback {
						break;
					}
				}
			}
			if pushed {
				self.layers.pop();
			}
			found
		}

		fn visit(
			&mut self,
			fd: OwnedFd,
			dir_idx: usize,
			check_untracked: bool,
			outer: &gix::ignore::Search,
		) {
			if self.fallback {
				return;
			}
			let tr = &self.cidx.dirs_slice()[dir_idx];
			let rel = tr.rel.as_bytes();
			let Some(mut d) = Dir::open(fd) else {
				self.fallback = true;
				return;
			};
			let dfd = d.fd();
			let dir_stamp = fstat_fd(dfd).map(|st| FileStamp::from_stat(&st));
			let pushed = check_untracked && self.push_gi(dfd, rel);
			if self.fallback {
				return;
			}
			let local = if pushed {
				let Some(s) = build_search(&self.layers) else {
					self.layers.pop();
					self.fallback = true;
					return;
				};
				Some(s)
			} else {
				None
			};
			let s = local.as_ref().unwrap_or(outer);
			let (mut seen_f, mut seen_d) =
				(vec![false; tr.files.len()], vec![false; tr.subdirs.len()]);
			let (mut sub_visit, mut unt_dirs) = (Vec::new(), Vec::new());
			let mut local_untracked = 0u32;
			while !self.fallback
				&& let Some(res) = d.next_entry()
			{
				let Ok((ent, cn)) = res else {
					self.fallback = true;
					break;
				};
				let nb = cn.to_bytes();
				if nb == b"." || nb == b".." {
					continue;
				}
				if nb == b".git" {
					if rel.is_empty() {
						continue;
					}
					self.fallback = true;
					break;
				}
				if nb == b".gitattributes" {
					let ga_rel = join(rel, nb);
					if !self.cidx.gitattr_paths.iter().any(|p| p == &ga_rel) {
						self.saw_new_ga = true;
						let Some(flags) = self.repo.cached_attr_flags(&ga_rel, false) else {
							self.fallback = true;
							break;
						};
						self.attrs.merge(flags);
					}
				}
				if let Ok(p) = tr.files.binary_search_by(|(b, _)| b.as_bytes().cmp(nb)) {
					seen_f[p] = true;
					let e = &self.cidx.index.entries()[tr.files[p].1];
					match check_tracked_status(
						dfd,
						cn,
						e,
						&self.cidx.index,
						self.cfg,
						self.attrs,
						self.hash_kind,
					) {
						Some((changed, checked)) => {
							self.unstaged += u32::from(changed);
							self.checked_content |= checked;
						},
						None => self.fallback = true,
					}
				} else if let Ok(p) = tr.subdirs.binary_search_by(|(b, _)| b.as_bytes().cmp(nb)) {
					seen_d[p] = true;
					if entry_kind(dfd, ent, cn) != Some(EntryKind::Dir) {
						self.fallback = true;
						break;
					}
					let sub_idx = tr.subdirs[p].1;
					let cu = check_untracked
						&& !ignored(s, self.cidx.dirs_slice()[sub_idx].rel.as_bytes(), true);
					sub_visit.push((cn.to_owned(), sub_idx, cu));
				} else if check_untracked {
					let Some(kind) = entry_kind(dfd, ent, cn) else {
						self.fallback = true;
						break;
					};
					if kind == EntryKind::Special {
						continue;
					}
					let is_dir = kind == EntryKind::Dir;
					let child = join(rel, nb);
					if ignored(s, &child, is_dir) {
						continue;
					}
					if is_dir {
						unt_dirs.push((cn.to_owned(), child));
					} else {
						local_untracked += 1;
					}
				}
			}
			if !self.fallback {
				self.untracked += local_untracked;
				self.unstaged += seen_f.iter().filter(|s| !**s).count() as u32;
				for (seen, (_, sub_idx)) in seen_d.iter().zip(&tr.subdirs) {
					if !seen {
						self.unstaged += self.cidx.dirs_slice()[*sub_idx].total;
					}
				}
				let has_untracked_dir = !unt_dirs.is_empty();
				if let Some(stamp) = dir_stamp {
					if self.dirs_out[dir_idx].is_none() {
						self.cached_count += 1;
					}
					self.dirs_out[dir_idx] =
						Some(CachedDir { stamp, untracked_files: local_untracked, has_untracked_dir });
				}
				for (cn, sub_idx, cu) in sub_visit {
					if let Some(cfd) = open_at(dfd, &cn) {
						self.visit(cfd, sub_idx, cu, s);
					} else {
						self.fallback = true;
						break;
					}
				}
				for (cn, child) in unt_dirs {
					if self.fallback {
						break;
					}
					if let Some(cfd) = open_at(dfd, &cn)
						&& self.dir_has_untracked(cfd, &child, s)
					{
						self.untracked += 1;
					}
				}
			}
			if pushed {
				self.layers.pop();
			}
		}
	}

	pub(super) fn scan_status(
		repo: &GitRepo,
		cidx: &Arc<CachedIndex>,
		cfg: &Arc<CachedConfig>,
	) -> Option<(u32, u32)> {
		let root_fd = open_root(repo)?;
		let attrs = combined_gitattrs(repo, cidx, cfg)?;
		let now = now_ns();

		// Warm path: if index, config, and every cached `.gitignore` stamp match
		// and are fresh (>50ms), skip `readdir` + `.gitignore` and run persistent
		// parent-fd `openat`/`fstatat` over tracked files only.
		let cached_dirs = {
			let cache = lock(&repo.cache);
			let sc = &cache.status;
			let valid = cfg.cacheable
				&& sc.dirs.len() == cidx.dirs_slice().len()
				&& sc.index_stamp == Some(cidx.stamp)
				&& sc.cfg_stamps == cfg.stamps
				&& sc.ignore_files.iter().all(|(rel, old)| {
					let p = repo
						.root()
						.join(std::ffi::OsStr::from_bytes(rel.as_bytes()));
					FileStamp::matches_fresh(Some(*old), &p, now)
				});
			valid.then(|| Arc::clone(&sc.dirs))
		};
		if let Some(dirs) = cached_dirs {
			if let Some(hit) = scan_warm_dirs(root_fd, cidx, cfg, attrs, dirs, now) {
				return Some(hit);
			}
			let root_fd = open_root(repo)?;
			return scan_status_cold(repo, root_fd, cidx, cfg, attrs);
		}
		scan_status_cold(repo, root_fd, cidx, cfg, attrs)
	}

	fn scan_status_cold(
		repo: &GitRepo,
		root_fd: OwnedFd,
		cidx: &CachedIndex,
		cfg: &CachedConfig,
		attrs: AttrFlags,
	) -> Option<(u32, u32)> {
		let now = now_ns();
		let layers: Vec<_> = cfg.base_excludes.iter().cloned().collect();
		let base = build_search(&layers)?;
		let mut ctx = Ctx {
			repo,
			cidx,
			cfg,
			attrs,
			hash_kind: cidx.index.object_hash(),
			unstaged: 0,
			untracked: 0,
			checked_content: false,
			saw_new_ga: false,
			fallback: false,
			layers,
			ignore_files: Vec::new(),
			dirs_out: vec![None; cidx.dirs_slice().len()],
			cached_count: 0,
		};
		ctx.visit(root_fd, 0, true, &base);
		if ctx.fallback || (ctx.checked_content && ctx.saw_new_ga && ctx.attrs.complex_filter) {
			return None;
		}
		// Skip caching when an untracked `.gitattributes` exists in a tracked dir
		// or any consulted stamp is still inside the 50ms racily-clean window.
		let settled = cidx.stamp.is_fresh(now)
			&& cfg
				.stamps
				.iter()
				.all(|(_, s)| s.is_none_or(|st| st.is_fresh(now)))
			&& ctx.ignore_files.iter().all(|(_, s)| s.is_fresh(now))
			&& ctx
				.dirs_out
				.iter()
				.all(|d| d.is_some_and(|cd| cd.stamp.is_fresh(now)));
		if cfg.cacheable && !ctx.saw_new_ga && ctx.cached_count == cidx.dirs_slice().len() && settled
		{
			lock(&repo.cache).status = StatusCache {
				index_stamp:  Some(cidx.stamp),
				cfg_stamps:   cfg.stamps.clone(),
				ignore_files: ctx.ignore_files,
				dirs:         Arc::new(ctx.dirs_out),
			};
		} else {
			lock(&repo.cache).status = StatusCache::default();
		}
		Some((ctx.unstaged, ctx.untracked))
	}

	fn deleted_delta(
		dir: &[u8],
		base: &[u8],
		e: &gix::index::Entry,
		null: gix::ObjectId,
		check_diff_attr: bool,
	) -> Option<FastWorktreeDelta> {
		let rel = join(dir, base);
		Some(FastWorktreeDelta {
			path: rel.to_str().ok()?.into(),
			old_id: e.id,
			new_id: Some(null),
			old_mode: e.mode.to_tree_entry_mode()?,
			new_mode: None,
			new_size: 0,
			stamp: None,
			check_diff_attr,
		})
	}

	struct DeltaJob {
		wq:         WalkQueue,
		repo_root:  std::path::PathBuf,
		cidx:       Arc<CachedIndex>,
		cfg:        Arc<CachedConfig>,
		files:      Arc<Vec<String>>,
		base_attrs: AttrFlags,
		out:        Mutex<Vec<FastWorktreeDelta>>,
		abort:      AtomicBool,
	}
	impl DeltaJob {
		fn emit_missing_subtree(&self, dir_idx: usize, local: &mut Vec<FastWorktreeDelta>) {
			let null = self.cidx.index.object_hash().null();
			let tr = &self.cidx.dirs_slice()[dir_idx];
			let dir = tr.rel.as_bytes();
			let mut dir_diff_attr = None;
			for (cbase, idx) in &tr.files {
				if !self.selected(dir, cbase.as_bytes()) {
					continue;
				}
				let Some(anc) = self.ancestor_attr_flags(dir, self.base_attrs) else {
					self.abort.store(true, Ordering::Relaxed);
					return;
				};
				let check_diff_attr =
					*dir_diff_attr.get_or_insert(self.base_attrs.diff_attr || anc.diff_attr);
				let Some(d) = deleted_delta(
					dir,
					cbase.as_bytes(),
					&self.cidx.index.entries()[*idx],
					null,
					check_diff_attr,
				) else {
					self.abort.store(true, Ordering::Relaxed);
					return;
				};
				local.push(d);
			}
			for (_, sub_idx) in &tr.subdirs {
				if self.abort.load(Ordering::Relaxed) {
					return;
				}
				self.emit_missing_subtree(*sub_idx, local);
			}
		}

		fn selected(&self, dir: &[u8], base: &[u8]) -> bool {
			self.files.is_empty() || {
				let rel = join(dir, base);
				rel.to_str()
					.is_ok_and(|s| self.files.iter().any(|w| path_matches(s, w)))
			}
		}

		fn ancestor_attr_flags(&self, dir: &[u8], base: AttrFlags) -> Option<AttrFlags> {
			let mut attrs = base;
			let check = |ga: &BString, attrs: &mut AttrFlags| -> bool {
				if !self.cidx.gitattr_paths.iter().any(|p| p == ga) {
					let full = self
						.repo_root
						.join(std::ffi::OsStr::from_bytes(ga.as_bytes()));
					let Some(flags) = super::scan_attr_file_nofollow(&full) else {
						return false;
					};
					attrs.merge(flags);
				}
				true
			};
			if !check(&BString::from(".gitattributes"), &mut attrs) {
				return None;
			}
			if !dir.is_empty() {
				let mut prefix = Vec::new();
				for part in dir.split(|&b| b == b'/') {
					if !prefix.is_empty() {
						prefix.push(b'/');
					}
					prefix.extend_from_slice(part);
					if !check(&join(&prefix, b".gitattributes"), &mut attrs) {
						return None;
					}
				}
			}
			Some(attrs)
		}

		fn visit_dir(&self, wq: &WalkQueue, fd: OwnedFd, dir_idx: usize) {
			if self.abort.load(Ordering::Relaxed) {
				return;
			}
			let dfd = fd.as_raw_fd();
			let tr = &self.cidx.dirs_slice()[dir_idx];
			let dir = tr.rel.as_bytes();
			let hash_kind = self.cidx.index.object_hash();
			let mut local = Vec::new();
			let mut dir_diff_attr = None;
			for (cbase, idx) in &tr.files {
				if !self.selected(dir, cbase.as_bytes()) {
					continue;
				}
				let e = &self.cidx.index.entries()[*idx];
				let st = match lstat_at(dfd, cbase) {
					Ok(s) => s,
					Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
						let Some(anc) = self.ancestor_attr_flags(dir, self.base_attrs) else {
							self.abort.store(true, Ordering::Relaxed);
							wq.stop();
							return;
						};
						let check_diff_attr =
							*dir_diff_attr.get_or_insert(self.base_attrs.diff_attr || anc.diff_attr);
						let Some(d) =
							deleted_delta(dir, cbase.as_bytes(), e, hash_kind.null(), check_diff_attr)
						else {
							self.abort.store(true, Ordering::Relaxed);
							wq.stop();
							return;
						};
						local.push(d);
						continue;
					},
					Err(_) => {
						self.abort.store(true, Ordering::Relaxed);
						wq.stop();
						return;
					},
				};
				if st.st_mode & libc::S_IFMT == libc::S_IFDIR {
					self.abort.store(true, Ordering::Relaxed);
					wq.stop();
					return;
				}
				if stat_clean(&st, e, &self.cidx.index, self.cfg.file_mode) {
					continue;
				}
				let Some(dm) = disk_mode(&st, self.cfg.file_mode, e.mode) else {
					self.abort.store(true, Ordering::Relaxed);
					wq.stop();
					return;
				};
				if self.cfg.big_file_threshold > 0
					&& (st.st_size.max(0) as u64) > self.cfg.big_file_threshold
				{
					self.abort.store(true, Ordering::Relaxed);
					wq.stop();
					return;
				}
				if dm != Mode::SYMLINK && (!self.cfg.no_cfg_filters || self.base_attrs.complex_filter) {
					self.abort.store(true, Ordering::Relaxed);
					wq.stop();
					return;
				}
				// Check untracked ancestor `.gitattributes` for symlinks too so
				// typechanges match `binary`/`-diff`/`diff=` attributes.
				let Some(attrs) = self.ancestor_attr_flags(dir, self.base_attrs) else {
					self.abort.store(true, Ordering::Relaxed);
					wq.stop();
					return;
				};
				if dm != Mode::SYMLINK && attrs.complex_filter {
					self.abort.store(true, Ordering::Relaxed);
					wq.stop();
					return;
				}
				if dm != Mode::SYMLINK && (st.st_size < 0 || st.st_size >= i64::from(u32::MAX)) {
					self.abort.store(true, Ordering::Relaxed);
					wq.stop();
					return;
				}
				let (Some(old_mode), Some(new_mode)) =
					(e.mode.to_tree_entry_mode(), dm.to_tree_entry_mode())
				else {
					self.abort.store(true, Ordering::Relaxed);
					wq.stop();
					return;
				};
				let stamp = FileStamp::from_stat(&st);
				let size_or_mode_changed = !attrs.has_eol_attr
					&& dm != Mode::SYMLINK
					&& ((e.stat.size != 0 && st.st_size as u64 != u64::from(e.stat.size))
						|| new_mode != old_mode);
				let (new_id, new_size) = if size_or_mode_changed {
					(None, st.st_size as u64)
				} else {
					let Some((oid, actual_len, has_cr)) =
						stream_hash_and_check_cr(dfd, cbase, dm, hash_kind)
					else {
						self.abort.store(true, Ordering::Relaxed);
						wq.stop();
						return;
					};
					if dm != Mode::SYMLINK && has_cr {
						self.abort.store(true, Ordering::Relaxed);
						wq.stop();
						return;
					}
					if oid == e.id && new_mode == old_mode {
						continue;
					}
					(Some(oid), actual_len)
				};
				let Ok(path) = join(dir, cbase.as_bytes()).to_str().map(str::to_owned) else {
					self.abort.store(true, Ordering::Relaxed);
					wq.stop();
					return;
				};
				local.push(FastWorktreeDelta {
					path,
					old_id: e.id,
					new_id,
					old_mode,
					new_mode: Some(new_mode),
					new_size,
					stamp: Some(stamp),
					check_diff_attr: attrs.diff_attr,
				});
			}
			for (cchild, sub_idx) in &tr.subdirs {
				if self.abort.load(Ordering::Relaxed) {
					return;
				}
				let cfd = match open_at_res(dfd, cchild) {
					Ok(f) => f,
					Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
						self.emit_missing_subtree(*sub_idx, &mut local);
						continue;
					},
					Err(_) => {
						self.abort.store(true, Ordering::Relaxed);
						wq.stop();
						return;
					},
				};
				if self.cidx.dirs_slice()[*sub_idx].total >= SPLIT_MIN_ENTRIES {
					if let Some(inline_fd) = wq.try_enqueue(cfd, *sub_idx) {
						self.visit_dir(wq, inline_fd, *sub_idx);
					}
				} else {
					self.visit_dir(wq, cfd, *sub_idx);
				}
			}
			if !local.is_empty() {
				lock(&self.out).extend(local);
			}
		}
	}

	pub(super) fn scan_deltas(
		repo: &GitRepo,
		cidx: &Arc<CachedIndex>,
		cfg: &Arc<CachedConfig>,
		files: &[String],
	) -> Option<Vec<FastWorktreeDelta>> {
		let root_fd = open_root(repo)?;
		let base_attrs = combined_gitattrs(repo, cidx, cfg)?;
		let parallel = cidx.index.entries().len() >= PARALLEL_THRESHOLD;
		let job = Arc::new(DeltaJob {
			wq: WalkQueue::new(root_fd),
			repo_root: repo.root().to_owned(),
			cidx: Arc::clone(cidx),
			cfg: Arc::clone(cfg),
			files: Arc::new(files.to_vec()),
			base_attrs,
			out: Mutex::new(Vec::new()),
			abort: AtomicBool::new(false),
		});
		let run = Arc::clone(&job);
		let panicked = Pool::global().run(
			parallel,
			Arc::new(move || {
				if run.wq.drain(|wq, fd, idx| run.visit_dir(wq, fd, idx)) {
					run.abort.store(true, Ordering::Release);
				}
			}),
		);
		if panicked || job.abort.load(Ordering::Acquire) {
			return None;
		}
		let mut deltas = std::mem::take(&mut *lock(&job.out));
		deltas.sort_unstable_by(|a, b| a.path.as_bytes().cmp(b.path.as_bytes()));
		Some(deltas)
	}
}

/// Open the discovered `.git` entry (never the checkout root: gix treats any
/// `*.git` path as the metadata dir itself, and needs the entry to derive the
/// work tree for separate git dirs).
fn open_discovered(repo: &GitRepo, options: Options) -> Result<gix::ThreadSafeRepository> {
	options
		.open(&repo.info().git_entry_path)
		.map_err(be("git open"))
}
/// Read the index straight from disk, bypassing gix's shared mtime-gated
/// snapshot so same-tick mutate-then-read sequences never see a stale index.
pub(crate) fn load_index_or_head(
	repo: &gix::Repository,
	op: &'static str,
) -> Result<gix::index::File> {
	match repo.open_index() {
		Ok(i) => Ok(i),
		Err(e) if is_missing_index(&e) => Ok(repo
			.index_or_load_from_head_or_empty()
			.map_err(be(op))?
			.into_owned()),
		Err(e) => Err(Error::backend(op, e)),
	}
}
/// Read the index straight from disk (empty fallback when missing), bypassing
/// gix's shared mtime-gated snapshot.
pub(crate) fn load_index_or_empty(
	repo: &gix::Repository,
	op: &'static str,
) -> Result<gix::index::File> {
	match repo.open_index() {
		Ok(i) => Ok(i),
		Err(e) if is_missing_index(&e) => Ok(repo
			.index_or_empty()
			.map_err(be(op))?
			.into_owned_or_cloned()),
		Err(e) => Err(Error::backend(op, e)),
	}
}
fn is_missing_index(err: &gix::Error) -> bool {
	err.downcast_any_ref::<gix::index::file::init::OpenError>()
		.is_some_and(|e| e.source.kind() == std::io::ErrorKind::NotFound)
}
/// Supply the disk-loaded index directly: `gix::Repository::status` would
/// otherwise reacquire the shared mtime-gated index snapshot internally.
pub(crate) fn status_with_index<'r>(
	repo: &'r gix::Repository,
	op: &'static str,
	index: gix::index::File,
) -> Result<gix::status::Platform<'r, gix::progress::Discard>> {
	Ok(repo
		.status(gix::progress::Discard)
		.map_err(be(op))?
		.index(index.into()))
}
pub(crate) fn status_with_fresh_index<'r>(
	repo: &'r gix::Repository,
	op: &'static str,
) -> Result<gix::status::Platform<'r, gix::progress::Discard>> {
	status_with_index(repo, op, load_index_or_empty(repo, op)?)
}
fn open_options_with(prefix: Permission) -> Options {
	Options::default()
		.permissions(Permissions {
			env:        permissions::Environment {
				xdg_config_home: Permission::Allow,
				home:            Permission::Allow,
				http_transport:  Permission::Deny,
				identity:        Permission::Allow,
				objects:         Permission::Deny,
				git_prefix:      prefix,
				other:           Permission::Deny,
				ssh_prefix:      Permission::Deny,
			},
			config:     permissions::Config::all(),
			attributes: permissions::Attributes::all(),
		})
		.with(Trust::Full)
}
pub(crate) fn load_index_at(
	repo: &gix::Repository,
	index_path: Option<&Path>,
) -> Result<Option<gix::index::File>> {
	let Some(path) = index_path else {
		return load_index_or_head(repo, "git read index").map(Some);
	};
	match std::fs::metadata(path) {
		Ok(_) => gix::index::File::at(path, repo.object_hash(), false, Default::default())
			.map(Some)
			.map_err(be("git read alternate index")),
		Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
		Err(e) => Err(e.into()),
	}
}

#[cfg(test)]
mod tests {
	use std::{fs, process::Command};

	use super::*;
	use crate::types::StatusSummary;

	struct ExclusiveCounters {
		_guard: std::sync::RwLockWriteGuard<'static, ()>,
	}

	impl ExclusiveCounters {
		fn acquire() -> Self {
			let _guard = COUNTER_TEST_GATE
				.write()
				.unwrap_or_else(std::sync::PoisonError::into_inner);
			OWNS_COUNTER_GATE.set(true);
			TEST_NOW_OFFSET_NS.store(0, Ordering::SeqCst);
			Self { _guard }
		}

		fn advance_clock_past_racy_window(&self) {
			TEST_NOW_OFFSET_NS.fetch_add(10_000_000_000, Ordering::SeqCst);
		}
	}

	impl Drop for ExclusiveCounters {
		fn drop(&mut self) {
			TEST_NOW_OFFSET_NS.store(0, Ordering::SeqCst);
			OWNS_COUNTER_GATE.set(false);
		}
	}

	fn git(dir: &Path, args: &[&str]) {
		let out = Command::new("git")
			.current_dir(dir)
			.args(args)
			.output()
			.unwrap();
		assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
	}

	/// Initialize a test repository with explicit case-sensitive Unix defaults
	/// so fast-path tests do not bypass `fast_ready()` on macOS APFS (where
	/// `git init` sets `core.ignorecase = true`).
	fn init_fast_repo(dir: &Path) {
		git(dir, &["init", "-q", "-b", "main"]);
		git(dir, &["config", "user.name", "T"]);
		git(dir, &["config", "user.email", "t@example.test"]);
		git(dir, &["config", "core.ignoreCase", "false"]);
		git(dir, &["config", "core.precomposeUnicode", "false"]);
		git(dir, &["config", "core.symlinks", "true"]);
	}

	#[test]
	fn status_summary_hashes_smudged_racy_entries_immediately_after_stage() {
		let temp = tempfile::tempdir().unwrap();
		let root = temp.path();
		init_fast_repo(root);
		git(root, &["config", "core.autocrlf", "false"]);
		fs::write(root.join("a.txt"), "one\ntwo\n").unwrap();
		fs::write(root.join("b.txt"), "keep\n").unwrap();
		fs::write(root.join("c.txt"), "also keep\n").unwrap();
		git(root, &["add", "."]);
		git(root, &["commit", "-q", "-m", "init"]);

		let repo = GitRepo::require(root).unwrap();
		fs::write(root.join("a.txt"), "changed\n").unwrap();
		repo.stage_files(&["a.txt".into()]).unwrap();
		assert_eq!(repo.status_summary().unwrap(), StatusSummary {
			staged:    1,
			unstaged:  0,
			untracked: 0,
		});
	}

	#[test]
	fn gitattributes_staged_tree_ext_and_binary_diff_attr() {
		let temp = tempfile::tempdir().unwrap();
		let root = temp.path();
		init_fast_repo(root);
		git(root, &["config", "core.autocrlf", "false"]);
		fs::create_dir_all(root.join("sub")).unwrap();
		fs::write(root.join(".gitattributes"), "* text=auto eol=lf\n*.bin binary\n").unwrap();
		fs::write(root.join("sub/code.rs"), "fn a() {}\n").unwrap();
		fs::write(root.join("sub/data.bin"), "alpha\n").unwrap();
		fs::write(root.join("keep.txt"), "ok\n").unwrap();
		git(root, &["add", "."]);
		git(root, &["commit", "-q", "-m", "init"]);

		let repo = GitRepo::require(root).unwrap();
		// Stage one file (exercises recursive TREE extension) and modify both
		// an ASCII text file and an ASCII file marked `binary` via
		// `.gitattributes`.
		fs::write(root.join("keep.txt"), "staged\n").unwrap();
		git(root, &["add", "keep.txt"]);
		fs::write(root.join("sub/code.rs"), "fn b() {}\n").unwrap();
		fs::write(root.join("sub/data.bin"), "beta\n").unwrap();
		assert_eq!(repo.status_summary().unwrap(), StatusSummary {
			staged:    1,
			unstaged:  2,
			untracked: 0,
		});
		let diff = repo
			.diff_text(&crate::types::DiffOptions::default())
			.unwrap();
		assert!(diff.contains("-fn a() {}\n+fn b() {}"), "text diff missing: {diff}");
		assert!(
			diff.contains("Binary files a/sub/data.bin and b/sub/data.bin differ"),
			"binary attr not honored: {diff}"
		);
		let bin_diff = repo
			.diff_text(&crate::types::DiffOptions { binary: true, ..Default::default() })
			.unwrap();
		assert!(bin_diff.contains("GIT binary patch"), "binary patch missing: {bin_diff}");

		// Untracked `.gitattributes` introducing `binary` in a subdir must also
		// apply.
		fs::write(root.join("sub/.gitattributes"), "*.rs binary\n").unwrap();
		let diff2 = repo
			.diff_text(&crate::types::DiffOptions::default())
			.unwrap();
		assert!(
			diff2.contains("Binary files a/sub/code.rs and b/sub/code.rs differ"),
			"untracked .gitattributes binary not honored: {diff2}"
		);
	}

	#[test]
	fn warm_status_cache_invalidates_on_worktree_and_ignore_changes() {
		let temp = tempfile::tempdir().unwrap();
		let root = temp.path();
		init_fast_repo(root);
		git(root, &["config", "core.autocrlf", "false"]);
		fs::create_dir_all(root.join("dir")).unwrap();
		fs::write(root.join(".gitignore"), "*.log\n").unwrap();
		fs::write(root.join("dir/tracked.txt"), "hello\n").unwrap();
		git(root, &["add", "."]);
		git(root, &["commit", "-q", "-m", "init"]);

		let repo = GitRepo::require(root).unwrap();
		std::thread::sleep(std::time::Duration::from_millis(80));
		assert_eq!(repo.status_summary().unwrap(), StatusSummary {
			staged:    0,
			unstaged:  0,
			untracked: 0,
		});
		// Repeat immediately to exercise the warm StatusCache path.
		assert_eq!(repo.status_summary().unwrap(), StatusSummary {
			staged:    0,
			unstaged:  0,
			untracked: 0,
		});

		// Create empty untracked dir (invisible), then populate it.
		fs::create_dir_all(root.join("empty_dir")).unwrap();
		std::thread::sleep(std::time::Duration::from_millis(80));
		assert_eq!(repo.status_summary().unwrap().untracked, 0);
		fs::write(root.join("empty_dir/file.txt"), "x\n").unwrap();
		assert_eq!(repo.status_summary().unwrap().untracked, 1);
		fs::remove_dir_all(root.join("empty_dir")).unwrap();

		// Create untracked file, edit tracked file, and edit `.gitignore`.
		fs::write(root.join("dir/app.log"), "ignored\n").unwrap();
		std::thread::sleep(std::time::Duration::from_millis(80));
		assert_eq!(repo.status_summary().unwrap().untracked, 0);
		fs::write(root.join(".gitignore"), "").unwrap();
		assert_eq!(repo.status_summary().unwrap().untracked, 1);
		fs::write(root.join("dir/.gitignore"), "*.log\n").unwrap();
		// `dir/app.log` is now ignored; only `dir/.gitignore` itself is
		// untracked.
		assert_eq!(repo.status_summary().unwrap().untracked, 1);
		fs::write(root.join("dir/other.log"), "also ignored\n").unwrap();
		assert_eq!(repo.status_summary().unwrap().untracked, 1);
		fs::write(root.join("dir/tracked.txt"), "changed!\n").unwrap();
		// Both tracked `.gitignore` and `dir/tracked.txt` are modified.
		assert_eq!(repo.status_summary().unwrap().unstaged, 2);
	}

	#[cfg(unix)]
	#[test]
	fn pool_panic_does_not_hang_and_remains_usable() {
		use std::{
			sync::{
				Arc,
				atomic::{AtomicBool, Ordering},
				mpsc,
			},
			time::Duration,
		};
		let (tx, rx) = mpsc::channel();
		let worker = std::thread::spawn(move || {
			let pool = unix_walk::Pool::new(2);
			let panicked = pool.run(true, Arc::new(|| panic!("boom inside pool")));
			assert!(panicked, "expected pool to report panic");
			let ok = Arc::new(AtomicBool::new(false));
			let ok_ref = Arc::clone(&ok);
			let second = pool.run(
				true,
				Arc::new(move || {
					ok_ref.store(true, Ordering::Release);
				}),
			);
			assert!(!second, "pool should stay healthy after catching a panic");
			assert!(ok.load(Ordering::Acquire));
			let _ = tx.send(());
		});
		rx.recv_timeout(Duration::from_secs(5))
			.expect("Pool::run hung after worker panic");
		worker.join().unwrap();
	}

	#[cfg(unix)]
	#[test]
	fn walk_queue_drain_panic_does_not_hang_other_workers() {
		use std::{
			os::fd::OwnedFd,
			sync::{Arc, mpsc},
			time::Duration,
		};
		let temp = tempfile::tempdir().unwrap();
		let open_dir = || -> OwnedFd { fs::File::open(temp.path()).unwrap().into() };
		let (tx, rx) = mpsc::channel();
		let root_fd = open_dir();
		let fd1 = open_dir();
		let fd2 = open_dir();
		let worker = std::thread::spawn(move || {
			let pool = unix_walk::Pool::new(2);
			let wq = Arc::new(unix_walk::WalkQueue::new(root_fd));
			assert!(wq.try_enqueue(fd1, 1).is_none());
			assert!(wq.try_enqueue(fd2, 2).is_none());
			let wq_run = Arc::clone(&wq);
			let aborted = Arc::new(std::sync::atomic::AtomicBool::new(false));
			let aborted_run = Arc::clone(&aborted);
			let panicked = pool.run(
				true,
				Arc::new(move || {
					if wq_run.drain(|_wq, _fd, idx| {
						if idx == 1 {
							panic!("boom inside walk visitor");
						}
					}) {
						aborted_run.store(true, std::sync::atomic::Ordering::Release);
					}
				}),
			);
			assert!(!panicked, "WalkQueue::drain should catch visitor panic");
			assert!(aborted.load(std::sync::atomic::Ordering::Acquire));
			let _ = tx.send(());
		});
		rx.recv_timeout(Duration::from_secs(5))
			.expect("WalkQueue::drain hung after visitor panic");
		worker.join().unwrap();
	}

	#[cfg(unix)]
	#[test]
	fn deleted_attr_and_status_renames_match_git() {
		// V1: deleted file matched by `.gitattributes` (tracked and untracked).
		let temp = tempfile::tempdir().unwrap();
		let root = temp.path();
		init_fast_repo(root);
		git(root, &["config", "core.autocrlf", "false"]);
		fs::write(root.join(".gitattributes"), "a.txt binary\n").unwrap();
		fs::write(root.join("a.txt"), "alpha\n").unwrap();
		fs::write(root.join("b.txt"), "beta\n").unwrap();
		git(root, &["add", "-A"]);
		git(root, &["commit", "-q", "-m", "init"]);

		fs::write(root.join(".gitattributes"), "a.txt binary\nb.txt -diff\n").unwrap();
		fs::remove_file(root.join("a.txt")).unwrap();
		fs::remove_file(root.join("b.txt")).unwrap();
		let repo = GitRepo::require(root).unwrap();
		let diff = repo
			.diff_text(&crate::types::DiffOptions::default())
			.unwrap();
		assert!(
			diff.contains("Binary files a/a.txt and /dev/null differ"),
			"missing a.txt binary: {diff}"
		);
		assert!(
			diff.contains("Binary files a/b.txt and /dev/null differ"),
			"missing b.txt -diff: {diff}"
		);
		assert_eq!(repo.status_summary().unwrap().untracked, 0);

		// V3: `status.renames=false` with `git mv` must count both D and A.
		let r2 = tempfile::tempdir().unwrap();
		let p2 = r2.path();
		init_fast_repo(p2);
		git(p2, &["config", "status.renames", "false"]);
		fs::write(p2.join("a.txt"), "move me\n").unwrap();
		git(p2, &["add", "a.txt"]);
		git(p2, &["commit", "-q", "-m", "init"]);
		git(p2, &["mv", "a.txt", "a-moved.txt"]);
		let repo2 = GitRepo::require(p2).unwrap();
		assert_eq!(repo2.status_summary().unwrap().staged, 2);
	}

	// V2: non-UTF-8 directory with nested `.gitignore` (Linux-only; APFS rejects
	// non-UTF-8 filenames with EILSEQ).
	#[cfg(target_os = "linux")]
	#[test]
	fn non_utf8_dir_nested_gitignore_matches_git() {
		use std::os::unix::ffi::OsStrExt;
		let temp = tempfile::tempdir().unwrap();
		let root = temp.path();
		git(root, &["init", "-q", "-b", "main"]);
		git(root, &["config", "user.name", "T"]);
		git(root, &["config", "user.email", "t@example.test"]);
		git(root, &["config", "core.autocrlf", "false"]);
		let bad_dir = root.join(std::ffi::OsStr::from_bytes(b"d_\x80\xff"));
		fs::create_dir_all(&bad_dir).unwrap();
		fs::write(bad_dir.join(".gitignore"), "*.skip\n").unwrap();
		fs::write(bad_dir.join("ok.txt"), "ok\n").unwrap();
		git(root, &["add", "-A"]);
		git(root, &["commit", "-q", "-m", "init"]);

		fs::write(bad_dir.join("ignored.skip"), "skip\n").unwrap();
		let repo = GitRepo::require(root).unwrap();
		assert_eq!(repo.status_summary().unwrap().untracked, 0);
	}

	#[cfg(unix)]
	#[test]
	fn symlink_typechange_honors_untracked_gitattributes() {
		let temp = tempfile::tempdir().unwrap();
		let root = temp.path();
		init_fast_repo(root);
		git(root, &["config", "core.autocrlf", "false"]);
		fs::create_dir_all(root.join("sub")).unwrap();
		fs::write(root.join("sub/a.txt"), "regular\n").unwrap();
		git(root, &["add", "."]);
		git(root, &["commit", "-q", "-m", "init"]);

		fs::write(root.join("sub/.gitattributes"), "*.txt -diff\n").unwrap();
		fs::remove_file(root.join("sub/a.txt")).unwrap();
		std::os::unix::fs::symlink("dangling_target", root.join("sub/a.txt")).unwrap();

		let repo = GitRepo::require(root).unwrap();
		let diff = repo
			.diff_text(&crate::types::DiffOptions::default())
			.unwrap();
		assert!(
			diff.contains("Binary files a/sub/a.txt and b/sub/a.txt differ"),
			"untracked .gitattributes -diff ignored on symlink typechange: {diff}"
		);
	}

	#[cfg(any(target_os = "linux", target_os = "macos"))]
	#[test]
	fn dir_next_entry_reports_readdir_error_instead_of_eof() {
		use std::os::fd::AsRawFd;
		let temp = tempfile::tempdir().unwrap();
		fs::write(temp.path().join("only.txt"), "ok\n").unwrap();

		// Normal EOF must return None even when errno was non-zero beforehand.
		let mut d = unix_walk::Dir::open(fs::File::open(temp.path()).unwrap().into()).unwrap();
		// SAFETY: libc's thread-local errno pointer is always valid for writes.
		unsafe {
			#[cfg(target_os = "linux")]
			{
				*libc::__errno_location() = libc::EINVAL;
			}
			#[cfg(target_os = "macos")]
			{
				*libc::__error() = libc::EINVAL;
			}
		}
		let mut seen = 0usize;
		while let Some(res) = d.next_entry() {
			res.expect("unexpected readdir error on valid dir");
			seen += 1;
		}
		assert!(seen >= 3, "expected ., .., and only.txt");

		// Populate enough entries to exceed macOS `opendir`'s internal readahead
		// buffer (~32 KiB+ of dirents), then redirect the open dirfd to /dev/null
		// via dup2 so the next kernel `getdents`/`getdirentries` refill returns
		// an error rather than EOF (avoiding any fd-recycle race on Drop).
		let big = tempfile::tempdir().unwrap();
		for i in 0..512 {
			fs::write(
				big.path()
					.join(format!("entry_exceeding_opendir_readahead_buffer_{i:04}.txt")),
				"",
			)
			.unwrap();
		}
		let mut bad = unix_walk::Dir::open(fs::File::open(big.path()).unwrap().into()).unwrap();
		let devnull = fs::File::open("/dev/null").unwrap();
		// SAFETY: both `devnull` and `bad` hold open file descriptors.
		let rc = unsafe { libc::dup2(devnull.as_raw_fd(), bad.fd()) };
		assert_ne!(rc, -1, "dup2 failed");
		let mut got_err = None;
		while let Some(res) = bad.next_entry() {
			if let Err(err) = res {
				got_err = Some(err);
				break;
			}
		}
		let err = got_err.expect("expected Some(Err(_)) from readdir on /dev/null fd, got EOF");
		assert!(
			err.raw_os_error().is_some_and(|code| code != 0),
			"expected non-zero OS error from readdir, got {err:?}"
		);
		#[cfg(target_os = "linux")]
		assert_eq!(err.raw_os_error(), Some(libc::ENOTDIR));
	}

	#[cfg(unix)]
	#[test]
	fn fast_path_edge_cases_match_git() {
		let git_counts = |root: &Path| -> (u32, u32, u32) {
			let out = std::process::Command::new("git")
				.args(["-C", root.to_str().unwrap(), "status", "--porcelain=v1", "-z"])
				.output()
				.unwrap();
			assert!(out.status.success(), "git status failed: {:?}", out);
			let (mut staged, mut unstaged, mut untracked) = (0u32, 0u32, 0u32);
			let mut it = out.stdout.split(|&b| b == 0).filter(|s| !s.is_empty());
			while let Some(rec) = it.next() {
				let (x, y) = (rec[0], rec[1]);
				if x == b'?' && y == b'?' {
					untracked += 1;
				} else {
					if x != b' ' {
						staged += 1;
					}
					if y != b' ' {
						unstaged += 1;
					}
					if x == b'R' || x == b'C' {
						let _ = it.next();
					}
				}
			}
			(staged, unstaged, untracked)
		};
		let assert_matches_git = |label: &str, repo: &GitRepo, root: &Path| {
			let s = repo.status_summary().unwrap();
			let g = git_counts(root);
			assert_eq!((s.staged, s.unstaged, s.untracked), g, "{label}");
		};
		let init = |root: &Path| {
			init_fast_repo(root);
			fs::write(root.join("tracked.txt"), "hi\n").unwrap();
			git(root, &["add", "tracked.txt"]);
			git(root, &["commit", "-q", "-m", "init"]);
		};

		// 1. Untracked folder with empty `.git` dir and non-repo `.git` file.
		let t1 = tempfile::tempdir().unwrap();
		init(t1.path());
		fs::create_dir_all(t1.path().join("empty_git/.git")).unwrap();
		fs::create_dir_all(t1.path().join("fake_git")).unwrap();
		fs::write(t1.path().join("fake_git/.git"), "not a gitdir\n").unwrap();
		let r1 = GitRepo::require(t1.path()).unwrap();
		assert_matches_git("empty/fake .git", &r1, t1.path());

		// 2. Symlink `.gitignore` at root and subdir.
		let t2 = tempfile::tempdir().unwrap();
		init(t2.path());
		fs::write(t2.path().join("real.ign"), "*.log\n").unwrap();
		std::os::unix::fs::symlink("real.ign", t2.path().join(".gitignore")).unwrap();
		fs::create_dir_all(t2.path().join("sub")).unwrap();
		fs::write(t2.path().join("sub/a.log"), "x\n").unwrap();
		fs::write(t2.path().join("app.log"), "x\n").unwrap();
		let r2 = GitRepo::require(t2.path()).unwrap();
		assert_matches_git("symlink .gitignore", &r2, t2.path());

		// 3. Relative `core.excludesFile` and `include.path`.
		let t3 = tempfile::tempdir().unwrap();
		init(t3.path());
		fs::write(t3.path().join("rel.ign"), "*.tmp\n").unwrap();
		fs::write(t3.path().join("a.tmp"), "t\n").unwrap();
		git(t3.path(), &["config", "core.excludesFile", "rel.ign"]);
		let r3 = GitRepo::require(t3.path()).unwrap();
		assert_matches_git("relative excludesFile", &r3, t3.path());

		let inc = t3.path().join(".git/inc.cfg");
		fs::write(&inc, "[core]\n\texcludesFile = \"\"\n").unwrap();
		git(t3.path(), &["config", "--unset", "core.excludesFile"]);
		git(t3.path(), &["config", "include.path", inc.to_str().unwrap()]);
		assert_matches_git("include initial", &r3, t3.path());
		let ign_abs = t3.path().join("abs.ign");
		fs::write(&ign_abs, "*.tmp\n").unwrap();
		fs::write(&inc, format!("[core]\n\texcludesFile = {}\n", ign_abs.display())).unwrap();
		assert_matches_git("include changed", &r3, t3.path());

		// 4. `core.symlinks = false`.
		let t4 = tempfile::tempdir().unwrap();
		init(t4.path());
		std::os::unix::fs::symlink("tracked.txt", t4.path().join("link")).unwrap();
		git(t4.path(), &["add", "link"]);
		git(t4.path(), &["commit", "-q", "-m", "link"]);
		fs::remove_file(t4.path().join("link")).unwrap();
		fs::write(t4.path().join("link"), "tracked.txt").unwrap();
		git(t4.path(), &["config", "core.symlinks", "false"]);
		let r4 = GitRepo::require(t4.path()).unwrap();
		assert_matches_git("core.symlinks=false", &r4, t4.path());

		// 5. Untracked FIFO.
		let t5 = tempfile::tempdir().unwrap();
		init(t5.path());
		let c_fifo = std::ffi::CString::new(t5.path().join("pipe").to_str().unwrap()).unwrap();
		// SAFETY: `c_fifo` is a valid NUL-terminated path in the temp directory.
		assert_eq!(unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o644) }, 0);
		let r5 = GitRepo::require(t5.path()).unwrap();
		assert_matches_git("untracked fifo", &r5, t5.path());
	}

	#[cfg(unix)]
	#[test]
	fn big_file_threshold_matches_git_and_skips_fast_path_read() {
		use crate::types::DiffOptions;

		let make = |old_len: usize, new_len: Option<usize>, thresh: &str| {
			let t = tempfile::tempdir().unwrap();
			let r = t.path();
			init_fast_repo(r);
			fs::write(r.join("f.txt"), format!("{}\n", "a".repeat(old_len - 1))).unwrap();
			git(r, &["add", "f.txt"]);
			git(r, &["commit", "-q", "-m", "init"]);
			git(r, &["config", "core.bigFileThreshold", thresh]);
			match new_len {
				Some(n) => fs::write(r.join("f.txt"), format!("{}\n", "b".repeat(n - 1))).unwrap(),
				None => fs::remove_file(r.join("f.txt")).unwrap(),
			}
			let repo = GitRepo::require(r).unwrap();
			(t, repo)
		};

		// New side: T-1 (99) and T (100) are text; T+1 (101) is binary.
		for (new_len, expect_binary) in [(99, false), (100, false), (101, true)] {
			let (_t, repo) = make(10, Some(new_len), "100");
			let d_plain = repo.diff_text(&DiffOptions::default()).unwrap();
			let d_bin = repo
				.diff_text(&DiffOptions { binary: true, ..DiffOptions::default() })
				.unwrap();
			if expect_binary {
				assert!(
					d_plain.contains("Binary files a/f.txt and b/f.txt differ"),
					"new_len={new_len}: {d_plain}"
				);
				assert!(d_bin.contains("GIT binary patch"), "new_len={new_len}: {d_bin}");
				assert!(fast_worktree_deltas(&repo, &[]).unwrap().is_none());
			} else {
				assert!(d_plain.contains("@@"), "new_len={new_len}: {d_plain}");
				assert!(d_bin.contains("@@"), "new_len={new_len}: {d_bin}");
				assert!(fast_worktree_deltas(&repo, &[]).unwrap().is_some());
			}
		}

		// Old side: T-1 (99) and T (100) are text; T+1 (101) shrunk OR deleted is
		// binary.
		for (old_len, new_len, expect_binary) in
			[(99, Some(10), false), (100, Some(10), false), (101, Some(10), true), (101, None, true)]
		{
			let (_t, repo) = make(old_len, new_len, "100");
			let d_plain = repo.diff_text(&DiffOptions::default()).unwrap();
			let d_bin = repo
				.diff_text(&DiffOptions { binary: true, ..DiffOptions::default() })
				.unwrap();
			if expect_binary {
				assert!(
					d_plain.contains("Binary files a/f.txt"),
					"old={old_len} new={new_len:?}: {d_plain}"
				);
				assert!(d_bin.contains("GIT binary patch"), "old={old_len} new={new_len:?}: {d_bin}");
				assert!(fast_worktree_deltas(&repo, &[]).unwrap().is_none());
			} else {
				assert!(d_plain.contains("@@"), "old={old_len} new={new_len:?}: {d_plain}");
				assert!(d_bin.contains("@@"), "old={old_len} new={new_len:?}: {d_bin}");
				assert!(fast_worktree_deltas(&repo, &[]).unwrap().is_some());
			}
		}

		// Unparseable `core.bigFileThreshold` leaves fast path.
		// Same-size edit forces `git status` to hash `f.txt` and reject the
		// malformed `core.bigFileThreshold` config value.
		{
			let (_t, repo) = make(10, Some(10), "bogus");
			assert!(fast_worktree_deltas(&repo, &[]).unwrap().is_none());
			assert!(fast_status_summary(&repo).unwrap().is_none());
			assert!(
				repo
					.diff_text(&DiffOptions::default())
					.unwrap()
					.contains("@@")
			);
			assert!(repo.status_summary().is_err());
		}

		// Deterministic clock-free proof that an oversized worktree file is
		// rejected on `st.st_size` BEFORE `read_bytes()` is ever called:
		// 1. A below-threshold modified file increments `FAST_READ_BYTES_CALLS`
		//    (>= 1) and `diff_fast` (>= 1) while leaving `diff_fallback`
		//    unchanged.
		// 2. A 1 GiB sparse file with `core.bigFileThreshold=100` increments
		//    `FAST_READ_BYTES_CALLS` by 0 and `diff_fast` by 0 while incrementing
		//    `diff_fallback` (>= 1) and producing the binary diff marker.
		{
			let _exclusive = ExclusiveCounters::acquire();

			// Positive control: below-threshold file hits fast path and invokes
			// `read_bytes()`.
			let (_t_small, repo_small) = make(10, Some(50), "100");
			let reads0 = FAST_READ_BYTES_CALLS.load(Ordering::Relaxed);
			let stats0 = fast_path_stats();
			let small_diff = repo_small.diff_text(&DiffOptions::default()).unwrap();
			let reads1 = FAST_READ_BYTES_CALLS.load(Ordering::Relaxed);
			let stats1 = fast_path_stats();
			assert!(small_diff.contains("@@"), "small diff: {small_diff}");
			assert!(
				reads1 - reads0 >= 1,
				"below-threshold fast diff must invoke read_bytes() (delta={})",
				reads1 - reads0
			);
			assert!(
				stats1.diff_fast - stats0.diff_fast >= 1,
				"below-threshold diff must increment diff_fast"
			);
			assert_eq!(
				stats1.diff_fallback, stats0.diff_fallback,
				"below-threshold diff must not increment diff_fallback"
			);

			// Oversized 1 GiB sparse file: must bail on `st.st_size` before
			// `read_bytes()`.
			let t = tempfile::tempdir().unwrap();
			let r = t.path();
			init_fast_repo(r);
			fs::write(r.join("huge.bin"), "small\n").unwrap();
			git(r, &["add", "huge.bin"]);
			git(r, &["commit", "-q", "-m", "init"]);
			git(r, &["config", "core.bigFileThreshold", "100"]);
			let f = fs::File::create(r.join("huge.bin")).unwrap();
			f.set_len(1 << 30).unwrap();
			drop(f);
			let repo = GitRepo::require(r).unwrap();

			let reads2 = FAST_READ_BYTES_CALLS.load(Ordering::Relaxed);
			let stats2 = fast_path_stats();
			let huge_diff = repo.diff_text(&DiffOptions::default()).unwrap();
			let reads3 = FAST_READ_BYTES_CALLS.load(Ordering::Relaxed);
			let stats3 = fast_path_stats();
			assert!(
				huge_diff.contains("Binary files a/huge.bin and b/huge.bin differ"),
				"1 GiB sparse diff: {huge_diff}"
			);
			assert_eq!(reads3 - reads2, 0, "oversized 1 GiB sparse file must never call read_bytes()");
			assert_eq!(
				stats3.diff_fast, stats2.diff_fast,
				"oversized 1 GiB sparse file must not increment diff_fast"
			);
			assert!(
				stats3.diff_fallback - stats2.diff_fallback >= 1,
				"oversized 1 GiB sparse file must increment diff_fallback"
			);
			assert!(fast_worktree_deltas(&repo, &[]).unwrap().is_none());
			assert_eq!(
				FAST_READ_BYTES_CALLS.load(Ordering::Relaxed),
				reads3,
				"fast_worktree_deltas on 1 GiB sparse file must not call read_bytes()"
			);

			// With `core.ignoreCase=true` (macOS default on case-insensitive
			// APFS), the fast path steps aside cleanly and `diff_text` still
			// matches `git diff`.
			let (t_ic, repo_ic) = make(10, Some(50), "100");
			git(t_ic.path(), &["config", "core.ignoreCase", "true"]);
			let stats4 = fast_path_stats();
			assert!(fast_worktree_deltas(&repo_ic, &[]).unwrap().is_none());
			let ic_diff = repo_ic.diff_text(&DiffOptions::default()).unwrap();
			let stats5 = fast_path_stats();
			assert_eq!(
				stats5.diff_fast, stats4.diff_fast,
				"core.ignoreCase=true must not increment diff_fast"
			);
			assert!(
				stats5.diff_fallback - stats4.diff_fallback >= 1,
				"core.ignoreCase=true must increment diff_fallback"
			);
			let git_out = Command::new("git")
				.current_dir(t_ic.path())
				.args([
					"diff",
					"--no-ext-diff",
					"--no-textconv",
					"--no-color",
					"--src-prefix=a/",
					"--dst-prefix=b/",
				])
				.output()
				.unwrap();
			assert!(git_out.status.success(), "git diff failed");
			assert_eq!(
				ic_diff,
				String::from_utf8(git_out.stdout).unwrap(),
				"core.ignoreCase=true diff_text must match git diff"
			);
		}
	}

	#[cfg(unix)]
	#[test]
	fn invalid_diff_algorithm_and_config_values_leave_fast_path() {
		use crate::types::DiffOptions;

		for (key, val) in [
			("diff.algorithm", "bogus"),
			("core.bigFileThreshold", "bogus"),
			("core.fileMode", "bogus"),
			("core.ignoreCase", "bogus"),
			("core.symlinks", "bogus"),
			("core.checkStat", "bogus"),
			("core.trustctime", "bogus"),
			("diff.renames", "bogus"),
			("status.renames", "bogus"),
		] {
			let t = tempfile::tempdir().unwrap();
			let r = t.path();
			init_fast_repo(r);
			fs::write(r.join("a.txt"), "one\ntwo\n").unwrap();
			git(r, &["add", "a.txt"]);
			git(r, &["commit", "-q", "-m", "init"]);
			git(r, &["config", key, val]);
			fs::write(r.join("a.txt"), "one\nTWO\n").unwrap();
			let repo = GitRepo::require(r).unwrap();
			assert!(
				fast_worktree_deltas(&repo, &[]).unwrap().is_none(),
				"{key}={val} must leave fast path"
			);
			assert!(
				fast_status_summary(&repo).unwrap().is_none(),
				"{key}={val} must leave fast status path"
			);
			assert!(
				repo.status_summary().is_err(),
				"{key}={val} must fail status_summary like git status"
			);
			assert!(
				repo
					.diff_text(&DiffOptions::default())
					.unwrap()
					.contains("@@"),
				"{key}={val} diff_text must match original gix behavior"
			);
		}
	}

	#[cfg(unix)]
	#[test]
	fn fast_worktree_deltas_does_not_retain_file_contents_across_files() {
		use crate::{error::Error, types::DiffOptions};

		let _exclusive = ExclusiveCounters::acquire();

		let t = tempfile::tempdir().unwrap();
		let r = t.path();
		init_fast_repo(r);
		let file_size = 256 * 1024;
		let line = "a".repeat(63) + "\n";
		let base_body = line.repeat(file_size / line.len());
		let changed_diff_size = format!("CHANGED-EXTRA-LINE\n{base_body}");
		let changed_same_size = format!("B{}", &base_body[1..]);
		assert_eq!(changed_same_size.len(), base_body.len());

		for i in 0..20 {
			fs::write(r.join(format!("f{i:02}.txt")), &base_body).unwrap();
		}
		git(r, &["add", "."]);
		git(r, &["commit", "-q", "-m", "init"]);
		for i in 0..20 {
			let body = if i < 2 {
				&changed_same_size
			} else {
				&changed_diff_size
			};
			fs::write(r.join(format!("f{i:02}.txt")), body).unwrap();
		}

		let repo = GitRepo::require(r).unwrap();
		let (deltas, ..) = fast_worktree_deltas(&repo, &[])
			.unwrap()
			.expect("expected fast worktree deltas");
		assert_eq!(deltas.len(), 20);
		let retained: usize = deltas
			.iter()
			.map(FastWorktreeDelta::retained_content_bytes)
			.sum();
		assert_eq!(
			retained, 0,
			"fast_worktree_deltas must not retain file contents across files (retained={retained})"
		);

		reset_peak_live_bytes();
		let stats0 = fast_path_stats();
		let got = repo.diff_text(&DiffOptions::default()).unwrap();
		let stats1 = fast_path_stats();
		let peak_unbounded = peak_live_bytes();
		assert!(stats1.diff_fast - stats0.diff_fast >= 1, "expected diff_fast to increment");
		assert!(
			peak_unbounded <= 3 * file_size,
			"unbounded diff_text peak live bytes too high: {peak_unbounded}"
		);
		let git_out = Command::new("git")
			.current_dir(r)
			.args([
				"diff",
				"--no-ext-diff",
				"--no-textconv",
				"--no-color",
				"--src-prefix=a/",
				"--dst-prefix=b/",
			])
			.output()
			.unwrap();
		assert!(git_out.status.success(), "git diff failed");
		assert_eq!(got, String::from_utf8(git_out.stdout).unwrap());

		reset_peak_live_bytes();
		let reads0 = FAST_READ_BYTES_CALLS.load(Ordering::Relaxed);
		let capped =
			repo.diff_text(&DiffOptions { max_bytes: Some(512 * 1024), ..DiffOptions::default() });
		let reads1 = FAST_READ_BYTES_CALLS.load(Ordering::Relaxed);
		let peak_capped = peak_live_bytes();
		assert!(
			matches!(capped, Err(Error::OutputTooLarge { limit: 524_288, .. })),
			"expected OutputTooLarge(524288), got {capped:?}"
		);
		assert!(
			reads1 - reads0 < 10,
			"capped diff_text read too many files before stopping: {}",
			reads1 - reads0
		);
		assert!(
			peak_capped <= 3 * file_size,
			"capped diff_text peak live bytes too high: {peak_capped}"
		);
	}

	#[cfg(unix)]
	#[test]
	fn read_delta_bytes_returns_none_when_file_changes_after_scan() {
		let t = tempfile::tempdir().unwrap();
		let r = t.path();
		init_fast_repo(r);
		fs::write(r.join("a.txt"), "old\n").unwrap();
		git(r, &["add", "a.txt"]);
		git(r, &["commit", "-q", "-m", "init"]);
		fs::write(r.join("a.txt"), "new-longer-content\n").unwrap();

		let repo = GitRepo::require(r).unwrap();
		let (deltas, _, threshold) = fast_worktree_deltas(&repo, &[])
			.unwrap()
			.expect("expected fast worktree deltas");
		assert_eq!(deltas.len(), 1);
		let d = &deltas[0];
		let stamp = d.stamp.expect("modified entry must carry stamp");
		let mode = d.new_mode.expect("modified entry must carry mode");

		// Mutate the file after the scan so size/stamp no longer match.
		fs::write(r.join("a.txt"), "changed-again-after-scan-even-longer\n").unwrap();
		assert!(
			read_delta_bytes(repo.root(), &d.path, mode, stamp, threshold).is_none(),
			"read_delta_bytes must reject a file whose stamp changed after scan"
		);
	}

	#[cfg(unix)]
	#[test]
	fn symlinked_git_config_changes_are_always_observed() {
		let base = tempfile::tempdir().unwrap();
		let fake_home = base.path().join("home");
		let fake_xdg = base.path().join("xdg");
		fs::create_dir_all(&fake_home).unwrap();
		fs::create_dir_all(&fake_xdg).unwrap();
		let out = Command::new(std::env::current_exe().unwrap())
			.args(["--exact", "git::open::tests::symlinked_git_config_changes_child", "--nocapture"])
			.env("LINA_VCS_SYMLINK_CFG_CHILD", "1")
			.env("HOME", &fake_home)
			.env("XDG_CONFIG_HOME", &fake_xdg)
			.env("GIT_CONFIG_NOSYSTEM", "1")
			.env_remove("GIT_CONFIG_GLOBAL")
			.output()
			.unwrap();
		let stdout = String::from_utf8_lossy(&out.stdout);
		let stderr = String::from_utf8_lossy(&out.stderr);
		assert!(
			out.status.success() && stdout.contains("SYMLINK_CFG_CHILD_OK"),
			"child failed ({:?})\nstdout:\n{stdout}\nstderr:\n{stderr}",
			out.status
		);
	}

	#[cfg(unix)]
	#[test]
	fn symlinked_git_config_changes_child() {
		use std::os::unix::fs::symlink;

		if std::env::var_os("LINA_VCS_SYMLINK_CFG_CHILD").is_none() {
			return;
		}
		let exclusive = ExclusiveCounters::acquire();
		let fake_home = PathBuf::from(std::env::var_os("HOME").unwrap());
		let base = tempfile::tempdir().unwrap();

		let settle = || exclusive.advance_clock_past_racy_window();
		let setup_repo = |dir: &Path| {
			fs::create_dir_all(dir).unwrap();
			init_fast_repo(dir);
			fs::write(dir.join("tracked.txt"), "hello\n").unwrap();
			git(dir, &["add", "tracked.txt"]);
			git(dir, &["commit", "-q", "-m", "init"]);
			fs::write(dir.join("ignored.log"), "noise\n").unwrap();
		};
		let excl = base.path().join("excludes");
		fs::write(&excl, "ignored.log\n").unwrap();
		let cfg_with_excl = format!(
			"[core]\n\trepositoryformatversion = 0\n\tfilemode = true\n\tbare = \
			 false\n\tlogallrefupdates = true\n\tignorecase = false\n\tprecomposeunicode = \
			 false\n\tsymlinks = true\n\texcludesFile = {}\n",
			excl.display()
		);
		let cfg_plain = "[core]\n\trepositoryformatversion = 0\n\tfilemode = true\n\tbare = \
		                 false\n\tlogallrefupdates = true\n\tignorecase = \
		                 false\n\tprecomposeunicode = false\n\tsymlinks = true\n";

		// 1. Direct symlink `.git/config -> target` edited in place.
		let d1 = base.path().join("r1");
		setup_repo(&d1);
		let t1 = base.path().join("cfg1-target");
		fs::write(&t1, cfg_plain).unwrap();
		fs::remove_file(d1.join(".git/config")).unwrap();
		symlink(&t1, d1.join(".git/config")).unwrap();
		settle();
		let repo1 = GitRepo::require(&d1).unwrap();
		assert_eq!(repo1.status_summary().unwrap().untracked, 1, "direct symlink initial");
		fs::write(&t1, &cfg_with_excl).unwrap();
		assert_eq!(
			repo1.status_summary().unwrap().untracked,
			0,
			"direct symlink target edited in place must be observed"
		);

		// 2. Chain of symlinks `.git/config -> link1 -> link2 -> target`:
		// edit target in place, then repoint link1 to target2.
		let d2 = base.path().join("r2");
		setup_repo(&d2);
		let t2 = base.path().join("cfg2-target");
		let t2b = base.path().join("cfg2-target2");
		let link2 = base.path().join("cfg2-link2");
		let link1 = base.path().join("cfg2-link1");
		fs::write(&t2, cfg_plain).unwrap();
		fs::write(&t2b, cfg_plain).unwrap();
		symlink(&t2, &link2).unwrap();
		symlink(&link2, &link1).unwrap();
		fs::remove_file(d2.join(".git/config")).unwrap();
		symlink(&link1, d2.join(".git/config")).unwrap();
		settle();
		let repo2 = GitRepo::require(&d2).unwrap();
		assert_eq!(repo2.status_summary().unwrap().untracked, 1, "chain initial");
		fs::write(&t2, &cfg_with_excl).unwrap();
		assert_eq!(
			repo2.status_summary().unwrap().untracked,
			0,
			"symlink chain target edited in place must be observed"
		);
		fs::remove_file(&link1).unwrap();
		symlink(&t2b, &link1).unwrap();
		assert_eq!(
			repo2.status_summary().unwrap().untracked,
			1,
			"repointed intermediate symlink in chain must be observed"
		);

		// 3. Target replaced by atomic rename (symlink inode untouched).
		let d3 = base.path().join("r3");
		setup_repo(&d3);
		let t3 = base.path().join("cfg3-target");
		let t3_new = base.path().join("cfg3-target.new");
		fs::write(&t3, cfg_plain).unwrap();
		fs::remove_file(d3.join(".git/config")).unwrap();
		symlink(&t3, d3.join(".git/config")).unwrap();
		settle();
		let repo3 = GitRepo::require(&d3).unwrap();
		assert_eq!(repo3.status_summary().unwrap().untracked, 1, "rename initial");
		fs::write(&t3_new, &cfg_with_excl).unwrap();
		fs::rename(&t3_new, &t3).unwrap();
		assert_eq!(
			repo3.status_summary().unwrap().untracked,
			0,
			"symlink target replaced by rename must be observed"
		);

		// 4. Included configs (`include.path` and `includeIf`) pointing to
		//    symlinks.
		for (label, inc_section) in [
			("include.path", "[include]\n\tpath = "),
			("includeIf", "[includeIf \"gitdir:.git\"]\n\tpath = "),
		] {
			let d4 = base.path().join(format!("r4-{label}"));
			setup_repo(&d4);
			let inc_target = base.path().join(format!("inc-{label}-target"));
			let inc_link = base.path().join(format!("inc-{label}-link"));
			let inc_new = base.path().join(format!("inc-{label}-new"));
			fs::write(&inc_target, "").unwrap();
			symlink(&inc_target, &inc_link).unwrap();
			fs::write(
				d4.join(".git/config"),
				format!("{cfg_plain}{inc_section}{}\n", inc_link.display()),
			)
			.unwrap();
			settle();
			let repo4 = GitRepo::require(&d4).unwrap();
			assert_eq!(repo4.status_summary().unwrap().untracked, 1, "{label} initial");
			fs::write(&inc_target, format!("[core]\n\texcludesFile = {}\n", excl.display())).unwrap();
			assert_eq!(
				repo4.status_summary().unwrap().untracked,
				0,
				"{label} symlink target edit must be observed"
			);
			fs::write(&inc_new, "").unwrap();
			fs::rename(&inc_new, &inc_target).unwrap();
			assert_eq!(
				repo4.status_summary().unwrap().untracked,
				1,
				"{label} symlink target rename must be observed"
			);
		}

		// 5. Symlinked global config (`$HOME/.gitconfig -> link -> target`).
		let d5 = base.path().join("r5");
		setup_repo(&d5);
		let g_target = base.path().join("g-target");
		let g_link = base.path().join("g-link");
		let g_new = base.path().join("g-new");
		let home_gitconfig = fake_home.join(".gitconfig");
		fs::write(&g_target, "").unwrap();
		symlink(&g_target, &g_link).unwrap();
		symlink(&g_link, &home_gitconfig).unwrap();
		settle();
		let repo5 = GitRepo::require(&d5).unwrap();
		assert_eq!(repo5.status_summary().unwrap().untracked, 1, "global symlink initial");
		fs::write(&g_target, format!("[core]\n\texcludesFile = {}\n", excl.display())).unwrap();
		assert_eq!(
			repo5.status_summary().unwrap().untracked,
			0,
			"global symlink target edit must be observed"
		);
		fs::write(&g_new, "").unwrap();
		fs::rename(&g_new, &g_target).unwrap();
		assert_eq!(
			repo5.status_summary().unwrap().untracked,
			1,
			"global symlink target rename must be observed"
		);
		fs::remove_file(&home_gitconfig).unwrap();

		// 6. Regular `.git/config` cached while settled, then swapped to symlink,
		// then target edited.
		let d6 = base.path().join("r6");
		setup_repo(&d6);
		let t6 = base.path().join("cfg6-target");
		fs::write(&t6, cfg_plain).unwrap();
		settle();
		let repo6 = GitRepo::require(&d6).unwrap();
		assert_eq!(repo6.status_summary().unwrap().untracked, 1, "regular initial");
		fs::remove_file(d6.join(".git/config")).unwrap();
		symlink(&t6, d6.join(".git/config")).unwrap();
		settle();
		assert_eq!(repo6.status_summary().unwrap().untracked, 1, "swapped symlink initial");
		fs::write(&t6, &cfg_with_excl).unwrap();
		assert_eq!(
			repo6.status_summary().unwrap().untracked,
			0,
			"swapped symlink target edit must be observed"
		);
		println!("SYMLINK_CFG_CHILD_OK");
	}

	#[cfg(unix)]
	#[test]
	fn tracked_gitattributes_missing_in_worktree_matches_git_across_warm_cache() {
		let exclusive = ExclusiveCounters::acquire();
		let settle = || exclusive.advance_clock_past_racy_window();
		let base = tempfile::tempdir().unwrap();

		// 1. Root `.gitattributes` with `ident`: warm cache -> delete -> restore.
		let r_ident = base.path().join("ident-root");
		fs::create_dir_all(&r_ident).unwrap();
		init_fast_repo(&r_ident);
		fs::write(r_ident.join("a.txt"), "$Id$\n").unwrap();
		fs::write(r_ident.join(".gitattributes"), "*.txt ident\n").unwrap();
		git(&r_ident, &["add", "-A"]);
		git(&r_ident, &["commit", "-q", "-m", "init"]);
		fs::remove_file(r_ident.join("a.txt")).unwrap();
		git(&r_ident, &["checkout", "--", "a.txt"]);
		settle();
		let repo = GitRepo::require(&r_ident).unwrap();
		assert_eq!(
			repo.status_summary().unwrap(),
			StatusSummary { staged: 0, unstaged: 0, untracked: 0 },
			"root ident warm initial status"
		);
		assert_eq!(
			repo
				.diff_text(&crate::types::DiffOptions::default())
				.unwrap(),
			""
		);

		fs::remove_file(r_ident.join(".gitattributes")).unwrap();
		let before = fast_path_stats();
		let status = repo.status_summary().unwrap();
		let diff = repo
			.diff_text(&crate::types::DiffOptions::default())
			.unwrap();
		let after = fast_path_stats();
		assert_eq!(
			status,
			StatusSummary { staged: 0, unstaged: 1, untracked: 0 },
			"missing tracked root .gitattributes (ident) must match git status"
		);
		assert!(!diff.contains("diff --git a/a.txt"), "ident file must not appear in diff:\n{diff}");
		assert!(after.status_fallback > before.status_fallback, "status must fall back");
		assert!(after.diff_fallback > before.diff_fallback, "diff must fall back");

		fs::write(r_ident.join(".gitattributes"), "*.txt ident\n").unwrap();
		settle();
		assert_eq!(
			repo.status_summary().unwrap(),
			StatusSummary { staged: 0, unstaged: 0, untracked: 0 },
			"restored root .gitattributes (ident) status"
		);
		assert_eq!(
			repo
				.diff_text(&crate::types::DiffOptions::default())
				.unwrap(),
			""
		);

		// 2. Root `.gitattributes` with `binary`: warm cache -> delete ->
		//    restore.
		let r_bin = base.path().join("binary-root");
		fs::create_dir_all(&r_bin).unwrap();
		init_fast_repo(&r_bin);
		fs::write(r_bin.join("a.txt"), "one\n").unwrap();
		fs::write(r_bin.join(".gitattributes"), "*.txt binary\n").unwrap();
		git(&r_bin, &["add", "-A"]);
		git(&r_bin, &["commit", "-q", "-m", "init"]);
		fs::write(r_bin.join("a.txt"), "two\n").unwrap();
		settle();
		let repo_bin = GitRepo::require(&r_bin).unwrap();
		let warm_diff = repo_bin
			.diff_text(&crate::types::DiffOptions::default())
			.unwrap();
		assert!(warm_diff.contains("Binary files a/a.txt and b/a.txt differ"));
		assert_eq!(repo_bin.status_summary().unwrap(), StatusSummary {
			staged:    0,
			unstaged:  1,
			untracked: 0,
		});

		fs::remove_file(r_bin.join(".gitattributes")).unwrap();
		assert_eq!(
			repo_bin.status_summary().unwrap(),
			StatusSummary { staged: 0, unstaged: 2, untracked: 0 },
			"missing tracked root .gitattributes (binary) status"
		);
		let missing_diff = repo_bin
			.diff_text(&crate::types::DiffOptions::default())
			.unwrap();
		assert!(
			missing_diff.contains("Binary files a/a.txt and b/a.txt differ"),
			"missing tracked binary .gitattributes must keep binary placeholder:\n{missing_diff}"
		);
		assert!(!missing_diff.contains("-one\n+two\n"), "must not emit text hunk:\n{missing_diff}");

		fs::write(r_bin.join(".gitattributes"), "*.txt binary\n").unwrap();
		settle();
		assert!(
			repo_bin
				.diff_text(&crate::types::DiffOptions::default())
				.unwrap()
				.contains("Binary files a/a.txt and b/a.txt differ")
		);

		// 3. Subfolder `sub/.gitattributes` with `ident`: warm -> delete ->
		//    restore.
		let r_sub = base.path().join("ident-sub");
		fs::create_dir_all(r_sub.join("sub")).unwrap();
		init_fast_repo(&r_sub);
		fs::write(r_sub.join("sub/a.txt"), "$Id$\n").unwrap();
		fs::write(r_sub.join("sub/.gitattributes"), "*.txt ident\n").unwrap();
		git(&r_sub, &["add", "-A"]);
		git(&r_sub, &["commit", "-q", "-m", "init"]);
		fs::remove_file(r_sub.join("sub/a.txt")).unwrap();
		git(&r_sub, &["checkout", "--", "sub/a.txt"]);
		settle();
		let repo_sub = GitRepo::require(&r_sub).unwrap();
		assert_eq!(repo_sub.status_summary().unwrap(), StatusSummary {
			staged:    0,
			unstaged:  0,
			untracked: 0,
		});
		assert_eq!(
			repo_sub
				.diff_text(&crate::types::DiffOptions::default())
				.unwrap(),
			""
		);

		fs::remove_file(r_sub.join("sub/.gitattributes")).unwrap();
		let before = fast_path_stats();
		let status = repo_sub.status_summary().unwrap();
		let diff = repo_sub
			.diff_text(&crate::types::DiffOptions::default())
			.unwrap();
		let after = fast_path_stats();
		assert_eq!(
			status,
			StatusSummary { staged: 0, unstaged: 1, untracked: 0 },
			"missing tracked sub/.gitattributes (ident) must match git status"
		);
		assert!(!diff.contains("diff --git a/sub/a.txt"), "ident file must not appear:\n{diff}");
		assert!(after.status_fallback > before.status_fallback, "sub status must fall back");
		assert!(after.diff_fallback > before.diff_fallback, "sub diff must fall back");

		fs::write(r_sub.join("sub/.gitattributes"), "*.txt ident\n").unwrap();
		settle();
		assert_eq!(repo_sub.status_summary().unwrap(), StatusSummary {
			staged:    0,
			unstaged:  0,
			untracked: 0,
		});
		assert_eq!(
			repo_sub
				.diff_text(&crate::types::DiffOptions::default())
				.unwrap(),
			""
		);

		// 4. Untracked `.gitattributes` added then removed stays on the fast
		//    path.
		let r_untr = base.path().join("untracked-attr");
		fs::create_dir_all(&r_untr).unwrap();
		init_fast_repo(&r_untr);
		fs::write(r_untr.join("a.txt"), "hello\n").unwrap();
		git(&r_untr, &["add", "a.txt"]);
		git(&r_untr, &["commit", "-q", "-m", "init"]);
		fs::write(r_untr.join(".gitattributes"), "*.txt text\n").unwrap();
		settle();
		let repo_untr = GitRepo::require(&r_untr).unwrap();
		assert_eq!(repo_untr.status_summary().unwrap(), StatusSummary {
			staged:    0,
			unstaged:  0,
			untracked: 1,
		});
		fs::remove_file(r_untr.join(".gitattributes")).unwrap();
		let before = fast_path_stats();
		assert_eq!(repo_untr.status_summary().unwrap(), StatusSummary {
			staged:    0,
			unstaged:  0,
			untracked: 0,
		});
		assert_eq!(
			repo_untr
				.diff_text(&crate::types::DiffOptions::default())
				.unwrap(),
			""
		);
		let after = fast_path_stats();
		assert!(after.status_fast > before.status_fast, "untracked attr removal stays fast");
		assert!(after.diff_fast > before.diff_fast, "untracked attr removal diff stays fast");
	}

	#[cfg(unix)]
	#[test]
	fn unsafe_index_paths_bypass_fast_path_for_status_and_diff() {
		let _exclusive = ExclusiveCounters::acquire();
		let base = tempfile::tempdir().unwrap();
		let dir = base.path().join("repo");
		fs::create_dir_all(dir.join("zz")).unwrap();
		init_fast_repo(&dir);
		fs::write(dir.join("a.txt"), "one\n").unwrap();
		fs::write(dir.join("zz/x"), "two\n").unwrap();
		git(&dir, &["add", "-A"]);
		git(&dir, &["commit", "-q", "-m", "init"]);
		fs::write(base.path().join("x"), "OUTSIDE TEXT\n").unwrap();

		// Rewrite the fixture entry path to test rejection of parent traversal.
		let idx_path = dir.join(".git/index");
		let mut raw = fs::read(&idx_path).unwrap();
		let needle = b"zz/x";
		let at = raw
			.windows(needle.len())
			.position(|w| w == needle)
			.expect("entry path present");
		raw[at..at + needle.len()].copy_from_slice(b"../x");
		let body_len = raw.len() - 20;
		let mut hasher = gix::hash::hasher(gix::hash::Kind::Sha1);
		hasher.update(&raw[..body_len]);
		let digest = hasher.try_finalize().unwrap();
		raw[body_len..].copy_from_slice(digest.as_bytes());
		fs::write(&idx_path, &raw).unwrap();

		let repo = GitRepo::require(&dir).unwrap();
		let before = fast_path_stats();
		let status = repo.status_summary().unwrap();
		let diff = repo.diff_text(&crate::types::DiffOptions::default());
		let cached_diff = repo.diff_text(&crate::types::DiffOptions {
			cached: true,
			..crate::types::DiffOptions::default()
		});
		let after = fast_path_stats();

		assert_eq!(after.status_fast, before.status_fast, "status must not use fast path");
		assert!(after.status_fallback > before.status_fallback, "status must fall back");
		assert_eq!(after.diff_fast, before.diff_fast, "diff must not use fast path");
		assert!(after.diff_fallback > before.diff_fallback, "diff must fall back");
		assert_eq!(
			status,
			StatusSummary { staged: 1, unstaged: 1, untracked: 1 },
			"status must match fallback result"
		);
		let err = diff.expect_err("diff must refuse path outside repo");
		assert!(
			!err.to_string().contains("OUTSIDE TEXT"),
			"error must not expose outside content: {err}"
		);
		let _ = cached_diff;

		for bad in [
			&b""[..],
			b"/a",
			b"a/",
			b"a//b",
			b".",
			b"./a",
			b"a/./b",
			b"..",
			b"../x",
			b"a/../b",
			b".git",
			b".git/config",
			b"a/.GIT/x",
			b"a/.Git",
			b"a\0b",
		] {
			assert!(!is_safe_index_path(bad), "expected unsafe path: {:?}", BString::from(bad));
		}
		for good in [
			&b"a.txt"[..],
			b"sub/a.txt",
			b".gitignore",
			b".gitattributes",
			b".gitmodules",
			b"sub/.gitattributes",
			b"..foo",
			b"foo..bar",
		] {
			assert!(is_safe_index_path(good), "expected safe path: {:?}", BString::from(good));
		}
		let dummy_stamp = FileStamp::from_path_kind(&dir.join("a.txt")).unwrap().0;
		assert!(
			read_delta_bytes(&dir, "../x", gix::objs::tree::EntryKind::Blob.into(), dummy_stamp, 0)
				.is_none(),
			"read_delta_bytes must reject unsafe relative paths"
		);

		// Verify `cached_head_tree` refuses to cache an unsafe symbolic HEAD
		// target.
		let bad_head_dir = base.path().join("bad-head");
		fs::create_dir_all(&bad_head_dir).unwrap();
		init_fast_repo(&bad_head_dir);
		fs::write(bad_head_dir.join("a.txt"), "ok\n").unwrap();
		git(&bad_head_dir, &["add", "a.txt"]);
		git(&bad_head_dir, &["commit", "-q", "-m", "init"]);
		let head_repo = GitRepo::require(&bad_head_dir).unwrap();
		fs::write(bad_head_dir.join(".git/HEAD"), "ref: refs/heads/../../outside\n").unwrap();
		let _ = head_repo.cached_head_tree();
		assert!(lock(&head_repo.cache).head.is_none(), "unsafe HEAD ref target must not be cached");
	}

	#[cfg(unix)]
	#[test]
	fn chained_symbolic_head_ref_updates_are_observed_for_status_and_cached_diff() {
		let exclusive = ExclusiveCounters::acquire();
		let settle = || exclusive.advance_clock_past_racy_window();
		let git_stdout = |dir: &Path, args: &[&str]| -> String {
			let out = Command::new("git")
				.current_dir(dir)
				.args(args)
				.output()
				.unwrap();
			assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
			String::from_utf8(out.stdout).unwrap()
		};
		let cached_opts =
			crate::types::DiffOptions { cached: true, ..crate::types::DiffOptions::default() };
		let base = tempfile::tempdir().unwrap();

		for (label, pack_refs) in [("loose-main", false), ("packed-main", true)] {
			let dir = base.path().join(label);
			fs::create_dir_all(&dir).unwrap();
			init_fast_repo(&dir);
			fs::write(dir.join("a.txt"), "v1\n").unwrap();
			git(&dir, &["add", "a.txt"]);
			git(&dir, &["commit", "-q", "-m", "v1"]);
			let c1 = git_stdout(&dir, &["rev-parse", "HEAD"]).trim().to_owned();
			fs::write(dir.join("a.txt"), "v2\n").unwrap();
			git(&dir, &["add", "a.txt"]);
			git(&dir, &["commit", "-q", "-m", "v2"]);
			git(&dir, &["symbolic-ref", "refs/heads/alias", "refs/heads/main"]);
			git(&dir, &["symbolic-ref", "HEAD", "refs/heads/alias"]);
			if pack_refs {
				git(&dir, &["pack-refs", "--all", "--prune"]);
				assert!(
					!dir.join(".git/refs/heads/main").exists(),
					"{label}: main should live only in packed-refs"
				);
			}
			settle();
			let repo = GitRepo::require(&dir).unwrap();
			assert_eq!(
				repo.status_summary().unwrap(),
				StatusSummary { staged: 0, unstaged: 0, untracked: 0 },
				"{label}: initial status"
			);
			assert_eq!(repo.diff_text(&cached_opts).unwrap(), "", "{label}: initial cached diff");
			assert!(
				lock(&repo.cache).head.is_none(),
				"{label}: chained symbolic ref must not populate HEAD tree cache"
			);

			git(&dir, &["update-ref", "refs/heads/main", &c1]);
			let expected_diff = git_stdout(&dir, &["diff", "--cached"]);
			assert_eq!(
				repo.status_summary().unwrap(),
				StatusSummary { staged: 1, unstaged: 0, untracked: 0 },
				"{label}: status must reflect moved main"
			);
			assert_eq!(
				repo.diff_text(&cached_opts).unwrap(),
				expected_diff,
				"{label}: cached diff must reflect moved main"
			);
		}
	}
}
