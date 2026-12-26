//! ZFS snapshot/clone-based isolation.
//!
//! ZFS can create a writable clone from a point-in-time snapshot without
//! copying file data. This backend only accepts a `lower` path that exactly
//! matches a mounted ZFS dataset mountpoint, snapshots that dataset, and clones
//! it to a sibling dataset mounted at `merged`.

iso_backend!(
	ZfsBackend, Zfs, #[cfg(unix)],
	"ZFS clone isolation is only available on Unix platforms",
	probe: imp::probe(),
	start: |lower, merged| imp::start(lower, merged),
	stop: |merged| imp::stop(merged),
);

#[cfg(unix)]
mod imp {
	use std::{
		io,
		path::Path,
		process::Output,
		sync::atomic::{AtomicBool, Ordering},
	};

	use crate::{
		IsoError, IsoResult, ProbeResult, cmd_output, ensure_parent, remove_dir_if_exists, tree,
	};

	const SNAP_PREFIX: &str = "pi-iso-";
	/// `statfs` magic of a ZFS dataset on Linux.
	#[cfg(target_os = "linux")]
	const ZFS_SUPER_MAGIC: u32 = 0x2fc1_2fc2;

	/// Set once the zfs CLI has run and listed datasets; a host that has it
	/// keeps it, so later calls skip the spawns. A failure is not cached: it
	/// can be transient (module not loaded yet, pool still importing), so the
	/// next call probes again.
	static CLI_AVAILABLE: AtomicBool = AtomicBool::new(false);

	fn cli_available() -> bool {
		if CLI_AVAILABLE.load(Ordering::Relaxed) {
			return true;
		}
		let available = command_available(["version"]) || command_available(["list", "-H"]);
		if available {
			CLI_AVAILABLE.store(true, Ordering::Relaxed);
		}
		available
	}

	pub fn probe() -> ProbeResult {
		if cli_available() {
			ProbeResult::available()
		} else {
			ProbeResult::unavailable("zfs CLI is unavailable or cannot list datasets")
		}
	}

	pub fn start(lower: &Path, merged: &Path) -> IsoResult<()> {
		if !cli_available() {
			return Err(IsoError::unavailable("zfs CLI is unavailable or cannot list datasets"));
		}

		let lower = tree::canonical_existing_dir(lower, "ZFS clone source", IsoError::unavailable)?;
		let merged = std::path::absolute(merged).unwrap_or_else(|_| merged.to_path_buf());
		// Linux `statfs` tells a source off ZFS apart without listing every
		// dataset to find no match.
		#[cfg(target_os = "linux")]
		let on_zfs = crate::statfs_magic(&lower) == Some(ZFS_SUPER_MAGIC);
		#[cfg(not(target_os = "linux"))]
		let on_zfs = true;
		let source = if on_zfs {
			dataset_for_mountpoint(&lower)?
		} else {
			None
		}
		.ok_or_else(|| {
			IsoError::unavailable(format!(
				"{} is not exactly a mounted ZFS dataset mountpoint",
				lower.display()
			))
		})?;

		ensure_parent(&merged)?;

		stop(&merged)?;

		let suffix = dataset_suffix(&merged);
		let snapshot = format!("{source}@{SNAP_PREFIX}{suffix}");
		let clone = sibling_dataset(&source, &format!("{SNAP_PREFIX}{suffix}"));

		clear_stale_clone(&clone, &source)?;
		let _ = cmd_output("zfs", ["destroy", snapshot.as_str()]);

		run_zfs(&["snapshot", snapshot.as_str()])?;
		let mount_opt = format!("mountpoint={}", merged.to_string_lossy());
		match run_zfs(&["clone", "-o", mount_opt.as_str(), snapshot.as_str(), clone.as_str()]) {
			Ok(_) => Ok(()),
			Err(err) => {
				let _ = cmd_output("zfs", ["destroy", snapshot.as_str()]);
				Err(err)
			},
		}
	}

	pub fn stop(merged: &Path) -> IsoResult<()> {
		let merged = std::path::absolute(merged).unwrap_or_else(|_| merged.to_path_buf());
		if !merged.exists() {
			return Ok(());
		}
		match dataset_for_mountpoint(&merged)? {
			Some(dataset) => {
				let origin = zfs_get_value("origin", &dataset)?;
				if !is_own_clone(&dataset, &origin) {
					return Err(IsoError::other(format!(
						"refusing to destroy unrelated ZFS dataset {dataset} mounted at {}",
						merged.display()
					)));
				}
				run_zfs(&["destroy", dataset.as_str()])?;
				run_zfs(&["destroy", origin.as_str()])?;
				Ok(())
			},
			None => remove_dir_if_exists(&merged, "ZFS clone mountpoint"),
		}
	}

	fn dataset_for_mountpoint(path: &Path) -> IsoResult<Option<String>> {
		let wanted = normalize_path(path);
		let output = run_zfs(&["list", "-H", "-o", "name,mountpoint", "-t", "filesystem"])?;
		let stdout = String::from_utf8_lossy(&output.stdout);
		for line in stdout.lines() {
			let Some((name, mountpoint)) = line.split_once('\t') else {
				continue;
			};
			if matches!(mountpoint, "-" | "none" | "legacy") {
				continue;
			}
			if normalize_path(Path::new(mountpoint)) == wanted {
				return Ok(Some(name.to_owned()));
			}
		}
		Ok(None)
	}

	fn clear_stale_clone(clone: &str, source: &str) -> IsoResult<()> {
		match cmd_output("zfs", ["get", "-H", "-o", "value", "origin", clone]) {
			Ok(output) if output.status.success() => {
				let origin = trim_stdout(&output);
				if origin.starts_with(source)
					&& origin[source.len()..].starts_with('@')
					&& is_own_snapshot(origin)
				{
					run_zfs(&["destroy", "-r", clone]).map(drop)
				} else {
					Err(IsoError::other(format!(
						"refusing to destroy existing non-stale ZFS dataset {clone}"
					)))
				}
			},
			Ok(output) => {
				let stderr = String::from_utf8_lossy(&output.stderr);
				stderr_is_unavailable(&stderr)
					.then_some(())
					.ok_or_else(|| IsoError::other(format!("zfs get origin {clone}: {}", stderr.trim())))
			},
			Err(err) if err.kind() == io::ErrorKind::NotFound => {
				Err(IsoError::unavailable("zfs CLI is unavailable"))
			},
			Err(err) => Err(IsoError::other(format!("zfs get origin {clone}: {err}"))),
		}
	}

	fn zfs_get_value(property: &str, dataset: &str) -> IsoResult<String> {
		let output = run_zfs(&["get", "-H", "-o", "value", property, dataset])?;
		Ok(trim_stdout(&output).to_owned())
	}

	fn run_zfs(args: &[&str]) -> IsoResult<Output> {
		let output = cmd_output("zfs", args).map_err(|err| {
			if err.kind() == io::ErrorKind::NotFound {
				IsoError::unavailable("zfs CLI is unavailable")
			} else {
				IsoError::other(format!("unable to execute zfs: {err}"))
			}
		})?;
		if output.status.success() {
			return Ok(output);
		}
		let stderr = String::from_utf8_lossy(&output.stderr);
		let trimmed = stderr.trim();
		if stderr_is_unavailable(&stderr) {
			Err(IsoError::unavailable(trimmed.to_owned()))
		} else {
			Err(IsoError::other(format!("zfs failed: {trimmed}")))
		}
	}

	fn command_available<const N: usize>(args: [&str; N]) -> bool {
		matches!(cmd_output("zfs", args), Ok(output) if output.status.success())
	}

	fn stderr_is_unavailable(stderr: &str) -> bool {
		let stderr = stderr.to_ascii_lowercase();
		stderr.contains("dataset does not exist")
			|| stderr.contains("no datasets available")
			|| stderr.contains("not a zfs filesystem")
			|| stderr.contains("not a zfs file system")
			|| stderr.contains("operation not supported")
			|| stderr.contains("not supported")
			|| stderr.contains("no such pool")
			|| stderr.contains("modules are not loaded")
			|| stderr.contains("failed to initialize libzfs")
	}

	fn sibling_dataset(source: &str, child: &str) -> String {
		match source.rsplit_once('/') {
			Some((parent, _)) => format!("{parent}/{child}"),
			None => format!("{source}/{child}"),
		}
	}

	fn dataset_suffix(path: &Path) -> String {
		let normalized =
			normalize_path(&std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf()));
		let bytes = normalized.as_bytes();
		let a = fnv1a64(bytes, 0xcbf29ce484222325);
		let b = fnv1a64(bytes, 0x84222325cbf29ce4 ^ bytes.len() as u64);
		format!("{a:016x}-{b:016x}")
	}

	fn fnv1a64(bytes: &[u8], seed: u64) -> u64 {
		let mut hash = seed;
		for byte in bytes {
			hash ^= u64::from(*byte);
			hash = hash.wrapping_mul(0x100000001b3);
		}
		hash
	}

	fn is_own_name(name: &str) -> bool {
		name.starts_with(SNAP_PREFIX)
			&& name[SNAP_PREFIX.len()..]
				.bytes()
				.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b':'))
	}

	fn is_own_snapshot(snapshot: &str) -> bool {
		let Some((_, name)) = snapshot.rsplit_once('@') else {
			return false;
		};
		is_own_name(name)
	}

	fn is_own_clone(dataset: &str, origin: &str) -> bool {
		let Some(name) = dataset.rsplit('/').next() else {
			return false;
		};
		is_own_name(name) && is_own_snapshot(origin)
	}

	fn normalize_path(path: &Path) -> String {
		path.to_string_lossy().trim_end_matches('/').to_owned()
	}

	fn trim_stdout(output: &Output) -> &str {
		std::str::from_utf8(&output.stdout).unwrap_or("").trim()
	}
}
