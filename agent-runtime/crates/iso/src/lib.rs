//! Cross-platform isolation PAL.
//!
//! Gives the caller a writable `merged` view of a read-only `lower` tree
//! without a deep copy (APFS `clonefile`, btrfs snapshots, ZFS clones, Linux
//! `FICLONE`, overlayfs / `fuse-overlayfs`, Windows block-clone / `ProjFS`, or
//! `rcopy` fallback via `git worktree` / recursive copy).

#![cfg_attr(
	not(any(target_os = "macos", target_os = "linux", windows)),
	allow(unused_imports, dead_code, reason = "platform without an isolation backend")
)]

use std::{
	ffi::OsStr,
	fmt, fs, io,
	path::Path,
	process::{Command, Output, Stdio},
};

macro_rules! iso_backend {
	(
		$name:ident, $kind:ident, #[cfg($cfg:meta)], $unavail:expr,
		probe: $probe:expr,
		start: |$lower:ident, $merged:ident| $start:expr,
		stop: |$stop_merged:ident| $stop:expr
		$(, clone_tree: |$cl:ident, $cm:ident, $cs:ident| $clone:expr)?
		$(,)?
	) => {
		pub struct $name;

		pub fn backend() -> &'static dyn crate::IsolationBackend {
			&$name
		}

		impl crate::IsolationBackend for $name {
			fn kind(&self) -> crate::BackendKind {
				crate::BackendKind::$kind
			}

			fn probe(&self) -> crate::ProbeResult {
				#[cfg($cfg)]
				{ $probe }
				#[cfg(not($cfg))]
				{ crate::ProbeResult::unavailable($unavail) }
			}

			fn start(&self, $lower: &std::path::Path, $merged: &std::path::Path) -> crate::IsoResult<()> {
				#[cfg($cfg)]
				{ $start }
				#[cfg(not($cfg))]
				{
					let _ = ($lower, $merged);
					Err(crate::IsoError::unavailable($unavail))
				}
			}

			$(
			fn clone_tree(
				&self,
				$cl: &std::path::Path,
				$cm: &std::path::Path,
				$cs: &[&std::ffi::OsStr],
			) -> crate::IsoResult<()> {
				#[cfg($cfg)]
				{ $clone }
				#[cfg(not($cfg))]
				{
					let _ = ($cl, $cm, $cs);
					Err(crate::IsoError::unavailable($unavail))
				}
			}
			)?

			fn stop(&self, $stop_merged: &std::path::Path) -> crate::IsoResult<()> {
				#[cfg($cfg)]
				{ $stop }
				#[cfg(not($cfg))]
				{
					let _ = $stop_merged;
					Ok(())
				}
			}
		}
	};
}

mod apfs;
mod btrfs;
pub mod cow;
mod linux_reflink;
mod overlayfs;
mod projfs;
mod rcopy;
mod tree;
mod windows_block_clone;
mod zfs;

/// Stable identifier for an isolation backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BackendKind {
	Apfs,
	Btrfs,
	Zfs,
	LinuxReflink,
	Overlayfs,
	WindowsBlockClone,
	Projfs,
	Rcopy,
}

impl BackendKind {
	pub const fn clones_tree(self) -> bool {
		matches!(self, Self::Apfs | Self::LinuxReflink | Self::WindowsBlockClone)
	}

	pub const fn as_str(self) -> &'static str {
		match self {
			Self::Apfs => "apfs",
			Self::Btrfs => "btrfs",
			Self::Zfs => "zfs",
			Self::LinuxReflink => "linux-reflink",
			Self::Overlayfs => "overlayfs",
			Self::WindowsBlockClone => "windows-block-clone",
			Self::Projfs => "projfs",
			Self::Rcopy => "rcopy",
		}
	}

	#[allow(
		clippy::should_implement_trait,
		reason = "Option<Self> return is more ergonomic than FromStr's Result"
	)]
	pub fn from_str(s: &str) -> Option<Self> {
		Some(match s {
			"apfs" => Self::Apfs,
			"btrfs" => Self::Btrfs,
			"zfs" => Self::Zfs,
			"linux-reflink" | "reflink" => Self::LinuxReflink,
			"overlayfs" => Self::Overlayfs,
			"windows-block-clone" | "block-clone" => Self::WindowsBlockClone,
			"projfs" => Self::Projfs,
			"rcopy" => Self::Rcopy,
			_ => return None,
		})
	}

	pub const fn native() -> Self {
		#[cfg(target_os = "macos")]
		{
			Self::Apfs
		}
		#[cfg(target_os = "linux")]
		{
			Self::Overlayfs
		}
		#[cfg(windows)]
		{
			Self::Projfs
		}
		#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
		{
			Self::Rcopy
		}
	}
}

impl fmt::Display for BackendKind {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(self.as_str())
	}
}

/// Result of a backend probe.
#[derive(Debug, Clone)]
pub struct ProbeResult {
	pub available: bool,
	pub reason:    Option<String>,
}

impl ProbeResult {
	pub const fn available() -> Self {
		Self { available: true, reason: None }
	}

	pub fn unavailable(reason: impl Into<String>) -> Self {
		Self { available: false, reason: Some(reason.into()) }
	}
}

/// Error returned by every backend operation.
#[derive(Debug, Clone)]
pub enum IsoError {
	Unavailable(String),
	Other(String),
}

impl IsoError {
	pub fn unavailable(msg: impl Into<String>) -> Self {
		Self::Unavailable(msg.into())
	}

	pub fn other(msg: impl Into<String>) -> Self {
		Self::Other(msg.into())
	}

	pub const fn is_unavailable(&self) -> bool {
		matches!(self, Self::Unavailable(_))
	}

	pub fn message(&self) -> &str {
		match self {
			Self::Unavailable(m) | Self::Other(m) => m,
		}
	}
}

impl fmt::Display for IsoError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(self.message())
	}
}

impl std::error::Error for IsoError {}

pub type IsoResult<T> = Result<T, IsoError>;

/// Build `<what> (exit <code>): <trimmed stderr>`.
pub(crate) fn command_failed(
	what: impl fmt::Display,
	code: impl fmt::Display,
	stderr: &[u8],
) -> IsoError {
	IsoError::other(format!("{what} (exit {code}): {}", String::from_utf8_lossy(stderr).trim()))
}

#[cfg_attr(not(any(target_os = "linux", target_os = "macos", unix)), allow(dead_code))]
pub(crate) fn command_message(stderr: &[u8], stdout: &[u8]) -> String {
	for buf in [stderr, stdout] {
		let text = String::from_utf8_lossy(buf);
		let trimmed = text.trim();
		if !trimmed.is_empty() {
			return trimmed.to_owned();
		}
	}
	"no command output".to_string()
}

#[cfg_attr(not(any(target_os = "linux", target_os = "macos", unix)), allow(dead_code))]
pub(crate) fn cmd_output<I, S>(program: &str, args: I) -> io::Result<Output>
where
	I: IntoIterator<Item = S>,
	S: AsRef<OsStr>,
{
	Command::new(program)
		.args(args)
		.stdin(Stdio::null())
		.stdout(Stdio::piped())
		.stderr(Stdio::piped())
		.output()
}

#[cfg_attr(not(any(target_os = "linux", target_os = "macos", unix)), allow(dead_code))]
pub(crate) fn ensure_parent(path: &Path) -> IsoResult<()> {
	if let Some(parent) = path.parent() {
		fs::create_dir_all(parent)
			.map_err(|err| IsoError::other(format!("create parent of {}: {err}", path.display())))?;
	}
	Ok(())
}

#[cfg_attr(not(any(target_os = "linux", target_os = "macos", unix)), allow(dead_code))]
pub(crate) fn remove_dir_if_exists(path: &Path, label: &str) -> IsoResult<()> {
	match fs::remove_dir_all(path) {
		Ok(()) => Ok(()),
		Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
		Err(err) => {
			Err(IsoError::other(format!("unable to remove {label} {}: {err}", path.display())))
		},
	}
}

/// Filesystem magic reported by `statfs(2)` for `path`.
#[cfg(target_os = "linux")]
pub(crate) fn statfs_magic(path: &Path) -> Option<u32> {
	use std::os::unix::ffi::OsStrExt;
	let path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
	let mut stat = std::mem::MaybeUninit::<libc::statfs>::uninit();
	// SAFETY: `path` is NUL-terminated and outlives the call; `stat` is valid.
	if unsafe { libc::statfs(path.as_ptr(), stat.as_mut_ptr()) } != 0 {
		return None;
	}
	// SAFETY: `statfs` returned 0, so `stat` is initialized.
	Some(unsafe { stat.assume_init() }.f_type as u32)
}

/// Backend contract.
pub trait IsolationBackend: Send + Sync {
	fn kind(&self) -> BackendKind;
	fn probe(&self) -> ProbeResult;
	fn start(&self, lower: &Path, merged: &Path) -> IsoResult<()>;

	fn clone_tree(
		&self,
		_lower: &Path,
		_merged: &Path,
		_skip: &[&std::ffi::OsStr],
	) -> IsoResult<()> {
		Err(IsoError::unavailable(format!("{} cannot clone a directory tree in place", self.kind())))
	}

	fn stop(&self, merged: &Path) -> IsoResult<()>;
}

pub fn default_backend() -> &'static dyn IsolationBackend {
	backend(BackendKind::native())
}

pub fn backend(kind: BackendKind) -> &'static dyn IsolationBackend {
	match kind {
		BackendKind::Apfs => apfs::backend(),
		BackendKind::Btrfs => btrfs::backend(),
		BackendKind::Zfs => zfs::backend(),
		BackendKind::LinuxReflink => linux_reflink::backend(),
		BackendKind::Overlayfs => overlayfs::backend(),
		BackendKind::WindowsBlockClone => windows_block_clone::backend(),
		BackendKind::Projfs => projfs::backend(),
		BackendKind::Rcopy => &rcopy::RcopyBackend,
	}
}

pub fn backend_kind() -> BackendKind {
	default_backend().kind()
}

pub const fn auto_order() -> &'static [BackendKind] {
	#[cfg(target_os = "macos")]
	{
		&[BackendKind::Apfs, BackendKind::Zfs, BackendKind::Rcopy]
	}
	#[cfg(target_os = "linux")]
	{
		&[
			BackendKind::Btrfs,
			BackendKind::Zfs,
			BackendKind::LinuxReflink,
			BackendKind::Overlayfs,
			BackendKind::Rcopy,
		]
	}
	#[cfg(windows)]
	{
		&[BackendKind::WindowsBlockClone, BackendKind::Projfs, BackendKind::Rcopy]
	}
	#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
	{
		&[BackendKind::Rcopy]
	}
}

#[derive(Debug, Clone)]
pub struct Resolution {
	pub kind:       BackendKind,
	pub candidates: Vec<BackendKind>,
	pub fell_back:  bool,
	pub reason:     Option<String>,
}

pub fn clone_candidates(preferred: Option<BackendKind>) -> Vec<BackendKind> {
	let mut candidates = Vec::new();
	if let Some(kind) = preferred
		&& kind.clones_tree()
		&& backend(kind).probe().available
	{
		candidates.push(kind);
	}
	for &kind in auto_order() {
		if Some(kind) != preferred && kind.clones_tree() && backend(kind).probe().available {
			candidates.push(kind);
		}
	}
	candidates
}

pub fn resolve(preferred: Option<BackendKind>) -> Resolution {
	let mut reason = None;
	let mut candidates = Vec::with_capacity(auto_order().len() + usize::from(preferred.is_some()));
	let mut check = |kind: BackendKind| {
		let probe = backend(kind).probe();
		if probe.available {
			candidates.push(kind);
		} else if reason.is_none() {
			reason = probe.reason;
		}
	};
	if let Some(p) = preferred {
		check(p);
	}
	for &candidate in auto_order() {
		if Some(candidate) != preferred {
			check(candidate);
		}
	}
	if candidates.is_empty() {
		candidates.push(BackendKind::Rcopy);
	}
	let kind = candidates[0];
	let fell_back = preferred.map_or_else(|| kind != auto_order()[0], |p| kind != p);
	Resolution { kind, candidates, fell_back, reason }
}
