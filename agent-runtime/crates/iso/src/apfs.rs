//! macOS APFS `clonefile(2)`-based isolation.

iso_backend!(
	ApfsBackend, Apfs, #[cfg(target_os = "macos")],
	"APFS clonefile isolation is only available on macOS",
	probe: crate::ProbeResult::available(),
	start: |lower, merged| imp::start(lower, merged),
	stop: |merged| crate::remove_dir_if_exists(merged, "cloned tree"),
	clone_tree: |lower, merged, skip| imp::clone_tree(lower, merged, skip),
);

#[cfg(target_os = "macos")]
mod imp {
	use std::{ffi::OsStr, fs, path::Path};

	use crate::{
		IsoError, IsoResult,
		cow::{self, CLONE_NOFOLLOW},
		ensure_parent, remove_dir_if_exists, tree,
	};

	fn clone_error(src: &Path, dst: &Path, err: &std::io::Error) -> IsoError {
		if cow::is_unsupported(err) {
			return IsoError::unavailable(format!(
				"APFS clonefile unsupported on this volume ({err}); {} -> {}",
				src.display(),
				dst.display()
			));
		}
		IsoError::other(format!("clonefile {} -> {}: {err}", src.display(), dst.display()))
	}

	pub fn start(lower: &Path, merged: &Path) -> IsoResult<()> {
		let lower = tree::canonical_existing_dir(lower, "clone source", IsoError::other)?;
		ensure_parent(merged)?;
		// `clonefile` refuses to overwrite.
		remove_dir_if_exists(merged, "stale clone")?;
		cow::clonefile(&lower, merged, 0).map_err(|err| clone_error(&lower, merged, &err))
	}

	pub fn clone_tree(lower: &Path, merged: &Path, skip: &[&OsStr]) -> IsoResult<()> {
		let lower = tree::canonical_existing_dir(lower, "clone source", IsoError::other)?;
		ensure_parent(merged)?;
		if merged.exists() {
			if fs::read_dir(merged)
				.map_err(|err| IsoError::other(format!("read_dir {}: {err}", merged.display())))?
				.next()
				.is_some()
			{
				return Err(IsoError::other(format!(
					"clone destination {} is not empty",
					merged.display()
				)));
			}
		} else {
			fs::create_dir(merged)
				.map_err(|err| IsoError::other(format!("create {}: {err}", merged.display())))?;
		}
		let result = (|| {
			for entry in fs::read_dir(&lower)
				.map_err(|err| IsoError::other(format!("read_dir {}: {err}", lower.display())))?
			{
				let entry = entry.map_err(|err| {
					IsoError::other(format!("dir entry in {}: {err}", lower.display()))
				})?;
				if skip.contains(&entry.file_name().as_os_str()) {
					continue;
				}
				let file_type = entry.file_type().map_err(|err| {
					IsoError::other(format!("file_type {}: {err}", entry.path().display()))
				})?;
				// `clonefile` only accepts regular files, directories, and
				// symlinks as a top-level source (EINVAL otherwise). Sockets,
				// fifos, and devices are process-owned ephemera — skip them, as
				// the recursive walkers on other platforms do.
				if !(file_type.is_file() || file_type.is_dir() || file_type.is_symlink()) {
					continue;
				}
				let (src, dst) = (entry.path(), merged.join(entry.file_name()));
				cow::clonefile(&src, &dst, CLONE_NOFOLLOW)
					.map_err(|err| clone_error(&src, &dst, &err))?;
			}
			Ok(())
		})();
		if result.is_err() {
			let _ = fs::remove_dir_all(merged);
		}
		result
	}
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
	use std::{
		ffi::OsStr,
		fs,
		os::unix::{ffi::OsStrExt, fs::symlink},
	};

	use super::*;

	#[test]
	fn clone_tree_skips_top_level_entry_and_preserves_symlink() {
		let nonce = format!(
			"pi-iso-clone-tree-{}-{}",
			std::process::id(),
			std::time::SystemTime::now()
				.duration_since(std::time::UNIX_EPOCH)
				.unwrap()
				.as_nanos()
		);
		let root = std::env::temp_dir().join(nonce);
		let lower = root.join("lower");
		let merged = root.join("merged");
		fs::create_dir_all(lower.join("nested")).unwrap();
		fs::create_dir_all(lower.join(".git")).unwrap();
		fs::write(lower.join("file"), "file").unwrap();
		fs::write(lower.join("nested/child"), "child").unwrap();
		fs::write(lower.join(".git/config"), "skip").unwrap();
		symlink("file", lower.join("link")).unwrap();
		// Special files at the checkout root (debug sockets, fifos) are
		// rejected by `clonefile` with EINVAL and must be skipped, not fatal.
		let fifo = std::ffi::CString::new(lower.join("debug.fifo").as_os_str().as_bytes()).unwrap();
		// SAFETY: `fifo` is a valid NUL-terminated path that outlives the call.
		assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);

		let result = backend().clone_tree(&lower, &merged, &[OsStr::new(".git")]);
		if matches!(result, Err(crate::IsoError::Unavailable(_))) {
			let _ = fs::remove_dir_all(root);
			return;
		}
		result.unwrap();
		assert!(!merged.join(".git").exists());
		assert!(fs::symlink_metadata(merged.join("debug.fifo")).is_err());
		assert_eq!(fs::read_to_string(merged.join("file")).unwrap(), "file");
		assert_eq!(fs::read_to_string(merged.join("nested/child")).unwrap(), "child");
		assert_eq!(fs::read_link(merged.join("link")).unwrap(), std::path::Path::new("file"));
		assert!(
			fs::symlink_metadata(merged.join("link"))
				.unwrap()
				.file_type()
				.is_symlink()
		);
		fs::remove_dir_all(root).unwrap();
	}
}
