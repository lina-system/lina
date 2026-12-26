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
