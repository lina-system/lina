//! Linux btrfs subvolume snapshot isolation.

iso_backend!(
	BtrfsBackend, Btrfs, #[cfg(target_os = "linux")],
	"btrfs snapshot isolation is only available on Linux",
	probe: imp::probe(),
	start: |lower, merged| imp::start(lower, merged),
	stop: |merged| imp::stop(merged),
);

#[cfg(target_os = "linux")]
mod imp {
	use std::{
		ffi::OsStr,
		fs,
		os::unix::fs::MetadataExt,
		path::Path,
		process::{Command, Stdio},
		sync::atomic::{AtomicBool, Ordering},
	};

	use crate::{
		IsoError, IsoResult, ProbeResult, cmd_output, command_message, ensure_parent, statfs_magic,
		tree,
	};

	const BTRFS_SUPER_MAGIC: u32 = 0x9123_683e;
	const SUBVOLUME_ROOT_INO: u64 = 256;
	static CLI_AVAILABLE: AtomicBool = AtomicBool::new(false);

	pub fn probe() -> ProbeResult {
		if CLI_AVAILABLE.load(Ordering::Relaxed) {
			return ProbeResult::available();
		}
		match Command::new("btrfs")
			.arg("version")
			.stdin(Stdio::null())
			.stdout(Stdio::null())
			.stderr(Stdio::null())
			.status()
		{
			Ok(status) if status.success() => {
				CLI_AVAILABLE.store(true, Ordering::Relaxed);
				ProbeResult::available()
			},
			Ok(status) => ProbeResult::unavailable(format!(
				"btrfs CLI probe failed with exit {}",
				status.code().unwrap_or(-1)
			)),
			Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
				ProbeResult::unavailable("`btrfs` CLI not on PATH")
			},
			Err(err) => ProbeResult::unavailable(format!("unable to probe btrfs CLI: {err}")),
		}
	}

	pub fn start(lower: &Path, merged: &Path) -> IsoResult<()> {
		let lower = tree::canonical_existing_dir(lower, "btrfs snapshot source", IsoError::other)?;
		let is_subvol = fs::metadata(&lower).is_ok_and(|m| m.ino() == SUBVOLUME_ROOT_INO)
			&& statfs_magic(&lower) == Some(BTRFS_SUPER_MAGIC);
		if !is_subvol {
			return Err(IsoError::unavailable(format!(
				"btrfs snapshot unsupported for {} -> {}: not a btrfs subvolume",
				lower.display(),
				merged.display()
			)));
		}
		ensure_parent(merged)?;
		delete_subvolume_or_tree(merged)?;
		let output = cmd_output("btrfs", [
			OsStr::new("subvolume"),
			OsStr::new("snapshot"),
			lower.as_os_str(),
			merged.as_os_str(),
		])
		.map_err(|err| {
			if err.kind() == std::io::ErrorKind::NotFound {
				IsoError::unavailable("`btrfs` CLI not on PATH")
			} else {
				IsoError::other(format!("spawn btrfs subvolume snapshot: {err}"))
			}
		})?;
		if output.status.success() {
			return Ok(());
		}
		let _ = delete_subvolume_or_tree(merged);
		let message = command_message(&output.stderr, &output.stdout);
		if is_unsupported(&message) {
			return Err(IsoError::unavailable(format!(
				"btrfs snapshot unsupported for {} -> {}: {message}",
				lower.display(),
				merged.display()
			)));
		}
		Err(IsoError::other(format!(
			"btrfs subvolume snapshot {} -> {} (exit {}): {message}",
			lower.display(),
			merged.display(),
			output.status.code().unwrap_or(-1)
		)))
	}

	pub fn stop(merged: &Path) -> IsoResult<()> {
		delete_subvolume_or_tree(merged)
	}

	fn delete_subvolume_or_tree(path: &Path) -> IsoResult<()> {
		match fs::symlink_metadata(path) {
			Ok(_) => {},
			Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
			Err(err) => return Err(IsoError::other(format!("inspect {}: {err}", path.display()))),
		}
		match cmd_output("btrfs", [OsStr::new("subvolume"), OsStr::new("delete"), path.as_os_str()]) {
			Ok(output) if output.status.success() => Ok(()),
			Ok(output) => {
				let message = command_message(&output.stderr, &output.stdout);
				if is_unsupported(&message) {
					tree::remove_existing(path)
						.map_err(|err| IsoError::other(format!("remove {}: {err}", path.display())))
				} else {
					Err(IsoError::other(format!(
						"btrfs subvolume delete {} (exit {}): {message}",
						path.display(),
						output.status.code().unwrap_or(-1)
					)))
				}
			},
			Err(err) if err.kind() == std::io::ErrorKind::NotFound => tree::remove_existing(path)
				.map_err(|err| IsoError::other(format!("remove {}: {err}", path.display()))),
			Err(err) => Err(IsoError::other(format!("spawn btrfs subvolume delete: {err}"))),
		}
	}

	fn is_unsupported(message: &str) -> bool {
		let m = message.to_ascii_lowercase();
		[
			"not a btrfs filesystem",
			"not a btrfs file system",
			"not a subvolume",
			"not btrfs",
			"invalid argument",
			"operation not supported",
			"inappropriate ioctl",
		]
		.iter()
		.any(|needle| m.contains(needle))
	}
}
