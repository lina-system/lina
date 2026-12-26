//! Filesystem discovery with glob patterns, ignore semantics, and shared
//! directory-listing reuse.
//!
//! # Overview
//! Resolves a search root, runs `lina_agent_runtime_xfs::glob`, and optionally
//! streams each returned match through a callback.
//!
//! `lina_agent_runtime_xfs::glob` yields `.git` only when a pattern segment
//! names it, and skips `node_modules` unless the pattern or options request it.
//!
//! # Example
//! ```ignore
//! // JS: await native.glob({ pattern: "*.rs", path: "." })
//! ```

use napi::{
	bindgen_prelude::*,
	threadsafe_function::{ThreadsafeFunction, ThreadsafeFunctionCallMode},
};
use napi_derive::napi;

use crate::{shell::vfs::ShellFilesystem, task};

/// Resolved filesystem entry kind for glob filters and match metadata.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[napi]
pub enum FileType {
	/// Regular file.
	File    = 1,
	/// Directory.
	Dir     = 2,
	/// Symbolic link.
	Symlink = 3,
}

/// A single filesystem entry from a directory scan.
#[derive(Clone)]
#[napi(object)]
pub struct GlobMatch {
	/// Relative path from the search root, using forward slashes.
	pub path:      String,
	/// Resolved filesystem type for the match.
	pub file_type: FileType,
	/// Modification time in milliseconds since Unix epoch.
	pub mtime:     Option<f64>,
	/// File size in bytes for regular files.
	pub size:      Option<f64>,
}

impl From<lina_agent_runtime_xfs::FileType> for FileType {
	fn from(file_type: lina_agent_runtime_xfs::FileType) -> Self {
		match file_type {
			lina_agent_runtime_xfs::FileType::File => Self::File,
			lina_agent_runtime_xfs::FileType::Dir => Self::Dir,
			lina_agent_runtime_xfs::FileType::Symlink => Self::Symlink,
		}
	}
}

impl From<FileType> for lina_agent_runtime_xfs::FileType {
	fn from(file_type: FileType) -> Self {
		match file_type {
			FileType::File => Self::File,
			FileType::Dir => Self::Dir,
			FileType::Symlink => Self::Symlink,
		}
	}
}

/// Input options for `glob`, including traversal, filtering, and cancellation.
#[napi(object, object_to_js = false)]
pub struct GlobOptions<'env> {
	/// Glob pattern to match (e.g., "*.ts").
	pub pattern:              String,
	/// Directory to search: a host path or an absolute `scheme://` URL.
	pub path:                 String,
	/// Filter by file type: "file", "dir", or "symlink". Symlinks are
	/// matched for file/dir filters based on their target type.
	pub file_type:            Option<FileType>,
	/// Match simple patterns recursively by default (`*.ts` -> recursive).
	pub recursive:            Option<bool>,
	/// Follow descendant symbolic links with cycle detection (default: false).
	/// The filesystem provider is responsible for enforcing mount containment.
	pub follow_links:         Option<bool>,
	/// Include hidden files (default: false).
	pub hidden:               Option<bool>,
	/// Maximum number of results to return.
	pub max_results:          Option<u32>,
	/// Respect .gitignore files (default: true).
	pub gitignore:            Option<bool>,
	/// Reuse unchanged directory listings across calls (default: false).
	pub cache:                Option<bool>,
	/// Sort results by mtime (most recent first) before applying limit.
	pub sort_by_mtime:        Option<bool>,
	/// Include `node_modules` entries when the pattern does not explicitly
	/// mention them.
	pub include_node_modules: Option<bool>,
	/// Abort signal for cancelling the operation.
	pub signal:               Option<Unknown<'env>>,
	/// Timeout in milliseconds for the operation.
	pub timeout_ms:           Option<u32>,
	/// Filesystem the search root is resolved and walked through (native when
	/// absent).
	pub filesystem:           Option<ShellFilesystem>,
}

/// Result payload returned by a glob operation.
#[napi(object, object_from_js = false, object_to_js = false)]
pub struct GlobResult {
	/// Matched filesystem entries.
	pub matches:       Vec<GlobMatch>,
	/// Number of returned matches (`matches.len()`), clamped to `u32::MAX`.
	pub total_matches: u32,
}

pub(crate) unsafe fn js_str(env: sys::napi_env, s: &str) -> Result<sys::napi_value> {
	let mut out = std::ptr::null_mut();
	// SAFETY: caller guarantees `env` is a valid active Node-API env; `s` is
	// valid UTF-8.
	let status =
		unsafe { sys::napi_create_string_utf8(env, s.as_ptr().cast(), s.len() as isize, &mut out) };
	napi::check_status!(status, "Failed to create JS string")?;
	Ok(out)
}

pub(crate) unsafe fn js_u32(env: sys::napi_env, v: u32) -> Result<sys::napi_value> {
	let mut out = std::ptr::null_mut();
	// SAFETY: caller guarantees `env` is a valid active Node-API env.
	let status = unsafe { sys::napi_create_uint32(env, v, &mut out) };
	napi::check_status!(status, "Failed to create JS uint32")?;
	Ok(out)
}

pub(crate) unsafe fn js_f64(env: sys::napi_env, v: f64) -> Result<sys::napi_value> {
	let mut out = std::ptr::null_mut();
	// SAFETY: caller guarantees `env` is a valid active Node-API env.
	let status = unsafe { sys::napi_create_double(env, v, &mut out) };
	napi::check_status!(status, "Failed to create JS number")?;
	Ok(out)
}

pub(crate) unsafe fn js_bool(env: sys::napi_env, v: bool) -> Result<sys::napi_value> {
	let mut out = std::ptr::null_mut();
	// SAFETY: caller guarantees `env` is a valid active Node-API env.
	let status = unsafe { sys::napi_get_boolean(env, v, &mut out) };
	napi::check_status!(status, "Failed to create JS boolean")?;
	Ok(out)
}

pub(crate) unsafe fn set_prop(
	env: sys::napi_env,
	obj: sys::napi_value,
	key: sys::napi_value,
	val: sys::napi_value,
) -> Result<()> {
	// SAFETY: caller guarantees `env`, `obj`, `key`, and `val` are valid for the
	// active scope.
	let status = unsafe { sys::napi_set_property(env, obj, key, val) };
	napi::check_status!(status, "Failed to set JS property")
}

/// Converts a slice of [`GlobMatch`] entries using pre-created property keys
/// and omitting `None` optional metadata fields to match napi-rs defaults.
pub(crate) unsafe fn write_glob_matches(
	env: sys::napi_env,
	matches: &[GlobMatch],
) -> Result<sys::napi_value> {
	// SAFETY: caller guarantees `env` is a valid active Node-API env; all
	// handles created below belong to `env`'s current handle scope.
	unsafe {
		let k_path = js_str(env, "path")?;
		let k_file_type = js_str(env, "fileType")?;
		let k_mtime = js_str(env, "mtime")?;
		let k_size = js_str(env, "size")?;
		let ft_file = js_u32(env, FileType::File as u32)?;
		let ft_dir = js_u32(env, FileType::Dir as u32)?;
		let ft_sym = js_u32(env, FileType::Symlink as u32)?;

		let mut arr = std::ptr::null_mut();
		napi::check_status!(
			sys::napi_create_array_with_length(env, matches.len(), &mut arr),
			"Failed to create GlobMatch array"
		)?;
		for (i, m) in matches.iter().enumerate() {
			let mut entry = std::ptr::null_mut();
			napi::check_status!(
				sys::napi_create_object(env, &mut entry),
				"Failed to create GlobMatch"
			)?;
			set_prop(env, entry, k_path, js_str(env, &m.path)?)?;
			let ft = match m.file_type {
				FileType::File => ft_file,
				FileType::Dir => ft_dir,
				FileType::Symlink => ft_sym,
			};
			set_prop(env, entry, k_file_type, ft)?;
			if let Some(mtime) = m.mtime {
				set_prop(env, entry, k_mtime, js_f64(env, mtime)?)?;
			}
			if let Some(size) = m.size {
				set_prop(env, entry, k_size, js_f64(env, size)?)?;
			}
			napi::check_status!(
				sys::napi_set_element(env, arr, i as u32, entry),
				"Failed to set GlobMatch element"
			)?;
		}
		Ok(arr)
	}
}

impl ToNapiValue for GlobResult {
	unsafe fn to_napi_value(env: sys::napi_env, val: Self) -> Result<sys::napi_value> {
		// SAFETY: `ToNapiValue::to_napi_value` is called with a valid active
		// `env`.
		unsafe {
			let mut obj = std::ptr::null_mut();
			napi::check_status!(
				sys::napi_create_object(env, &mut obj),
				"Failed to create GlobResult"
			)?;
			let arr = write_glob_matches(env, &val.matches)?;
			set_prop(env, obj, js_str(env, "matches")?, arr)?;
			set_prop(env, obj, js_str(env, "totalMatches")?, js_u32(env, val.total_matches)?)?;
			Ok(obj)
		}
	}
}

impl From<lina_agent_runtime_xfs::glob::GlobMatch> for GlobMatch {
	fn from(entry: lina_agent_runtime_xfs::glob::GlobMatch) -> Self {
		Self {
			path:      entry.path,
			file_type: entry.file_type.into(),
			mtime:     entry.mtime.map(Self::millis),
			size:      entry.size.map(|size| size as f64),
		}
	}
}

impl GlobMatch {
	/// Unix nanoseconds to the milliseconds JavaScript dates use.
	pub(crate) const fn millis(nanos: i64) -> f64 {
		nanos.div_euclid(1_000_000) as f64
	}
}

/// Find filesystem entries matching a glob pattern.
///
/// Resolves the search root, runs the glob search, and optionally streams each
/// returned match through `on_match`.
///
/// # Errors
/// Returns an error when the search path cannot be resolved, the path is not a
/// directory, the glob pattern is invalid, or cancellation/timeout is
/// triggered.
#[napi]
pub fn glob<'env>(
	env: &'env Env,
	options: GlobOptions<'_>,
	#[napi(ts_arg_type = "((error: Error | null, match: GlobMatch) => void) | undefined | null")]
	on_match: Option<ThreadsafeFunction<GlobMatch>>,
) -> Result<PromiseRaw<'env, GlobResult>> {
	let GlobOptions {
		pattern,
		path,
		file_type,
		recursive,
		follow_links,
		hidden,
		max_results,
		gitignore,
		sort_by_mtime,
		cache,
		include_node_modules,
		timeout_ms,
		signal,
		filesystem,
	} = options;

	let filesystem = ShellFilesystem::resolve(filesystem);
	let opts = lina_agent_runtime_xfs::glob::GlobOptions {
		pattern,
		recursive: recursive.unwrap_or(true),
		file_type: file_type.map(Into::into),
		max_results: max_results.map(|value| value as usize),
		sort_by_mtime: sort_by_mtime.unwrap_or(false),
		include_node_modules,
		walk: lina_agent_runtime_xfs::walk::Options {
			hidden: hidden.unwrap_or(false),
			gitignore: gitignore.unwrap_or(true),
			follow_links: follow_links.unwrap_or(false),
			cache: cache.unwrap_or(false),
			..Default::default()
		},
	};

	let ct = task::CancelToken::new(timeout_ms, signal);
	task::filesystem_future(env, "glob", ct, filesystem, move |filesystem| async move {
		let root = lina_agent_runtime_xfs::fs::resolve_dir(&filesystem, std::path::Path::new(&path))
			.await
			.map_err(task::walk_failure)?;
		let fs = lina_agent_runtime_xfs::Fs::new(&filesystem, &root);
		let matches: Vec<GlobMatch> = lina_agent_runtime_xfs::glob::glob(&fs, &root, &opts)
			.await
			.map_err(|err| match err {
				lina_agent_runtime_xfs::glob::GlobError::Walk(err) => task::walk_failure(err),
				err @ lina_agent_runtime_xfs::glob::GlobError::Pattern(_) => {
					Error::from_reason(err.to_string())
				},
			})?
			.into_iter()
			.map(GlobMatch::from)
			.collect();
		if let Some(callback) = &on_match {
			for matched in &matches {
				callback.call(Ok(matched.clone()), ThreadsafeFunctionCallMode::NonBlocking);
			}
		}
		let total_matches = crate::utils::clamp_u32(matches.len() as u64);
		Ok(GlobResult { matches, total_matches })
	})
}
