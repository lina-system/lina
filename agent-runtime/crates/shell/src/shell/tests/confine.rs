//! A confined shell writes beneath its root and to `/dev/null`, whoever
//! does the writing: a redirection, an in-process utility or a program.

use std::os::fd::{AsRawFd as _, IntoRawFd as _, OwnedFd};

use super::*;

/// The core's ruleset: writes beneath `root` and to `/dev/null`; `None`
/// without Landlock.
fn ruleset(root: &Path) -> Option<OwnedFd> {
	use std::os::fd::FromRawFd as _;
	#[repr(C, packed)]
	struct Beneath {
		allowed: u64,
		parent:  i32,
	}
	const WRITE_FILE: u64 = 1 << 1;
	// ABI 1: write file, then remove and make (bits 4 to 12).
	let handled: u64 = WRITE_FILE | (0x1ff << 4);
	// SAFETY: the attribute outlives the call and its size is passed.
	let fd = unsafe {
		libc::syscall(libc::SYS_landlock_create_ruleset, &raw const handled, size_of::<u64>(), 0)
	};
	if fd < 0 {
		return None;
	}
	// SAFETY: a fresh descriptor this function owns.
	let fd = unsafe { OwnedFd::from_raw_fd(fd as i32) };
	for (path, allowed) in [(root, handled), (Path::new("/dev/null"), WRITE_FILE)] {
		let target = std::fs::File::open(path).expect("rule target");
		let rule = Beneath { allowed, parent: target.as_raw_fd() };
		// SAFETY: a path-beneath attribute (type 1) of an open file.
		let rc = unsafe {
			libc::syscall(libc::SYS_landlock_add_rule, fd.as_raw_fd(), 1, &raw const rule, 0)
		};
		assert_eq!(rc, 0, "{}", std::io::Error::last_os_error());
	}
	Some(fd)
}

/// A shell confined by `ruleset`; the confinement lives as long as the
/// process, as the real one does.
fn confined(ruleset: i32, root: &Path) -> Shell {
	let mut shell = Shell::new(None);
	shell.confine =
		Some(Box::leak(Box::new(crate::confine::Confinement::new(ruleset, root.to_owned()))));
	shell
}

async fn run(shell: &Shell, cwd: &Path, command: String) -> Result<ShellRunResult> {
	let options = ShellRunOptions {
		command,
		cwd: Some(cwd.to_string_lossy().into_owned()),
		..Default::default()
	};
	shell.run(options, None, CancelToken::default()).await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_confined_shell_writes_only_beneath_its_root() {
	let (inside, outside) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
	let Some(fd) = ruleset(inside.path()) else {
		eprintln!("skipped: no Landlock");
		return;
	};
	let shell = confined(fd.into_raw_fd(), inside.path());
	let out = outside.path().display();
	std::fs::write(outside.path().join("keep"), "kept").unwrap();

	for allowed in [
		"echo x > a",
		"echo x > /dev/null",
		"cp a b && rm b",
		"read -r line < <(echo hi) && echo \"$line\" > procsub",
		"mktemp > made && test -f \"$(< made)\"",
		"sh -c 'echo x > child'",
	] {
		let result = run(&shell, inside.path(), allowed.to_owned())
			.await
			.unwrap();
		assert_eq!(result.exit_code, Some(0), "{allowed}");
	}
	for refused in [
		format!("echo x > {out}/redirect"),
		format!("echo x >> {out}/keep"),
		format!("ln -s {out} link && echo x > link/through-link"),
		format!("cp a {out}/copied"),
		format!("rm {out}/keep"),
		format!("sed -i s/kept/gone/ {out}/keep"),
		format!("sh -c 'sh -c \"echo x > {out}/grandchild\"'"),
		format!("/bin/true > {out}/child-redirect"),
	] {
		let result = run(&shell, inside.path(), refused.clone()).await.unwrap();
		assert_ne!(result.exit_code, Some(0), "{refused}");
	}
	let left: Vec<_> = std::fs::read_dir(outside.path())
		.unwrap()
		.map(|entry| entry.unwrap().file_name())
		.collect();
	assert_eq!(left, ["keep"]);
	assert_eq!(std::fs::read_to_string(outside.path().join("keep")).unwrap(), "kept");
	// The rest of the process is not confined.
	std::fs::write(outside.path().join("engine"), "x").unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_ruleset_that_cannot_be_applied_runs_nothing() {
	let dir = tempfile::tempdir().unwrap();
	let shell = confined(-1, dir.path());
	assert!(
		run(&shell, dir.path(), "echo x > a".to_owned())
			.await
			.is_err()
	);
	assert!(!dir.path().join("a").exists());
}
