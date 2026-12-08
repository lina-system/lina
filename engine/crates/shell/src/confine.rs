//! LINA's write confinement of the embedded shell.
//!
//! A confined shell runs on a runtime of its own whose threads are restricted
//! by a Landlock ruleset. The kernel then holds everything the shell does from
//! them: redirections, builtins, in-process utilities and the programs it
//! starts, which inherit the restriction. No path is checked here, and the
//! rest of the process stays unrestricted.

use std::{cell::OnceCell, future::Future, io, path::PathBuf, sync::LazyLock};

use tokio::{runtime::Runtime, task::JoinHandle};

thread_local! {
	/// The write root of a restricted thread.
	static ROOT: OnceCell<PathBuf> = const { OnceCell::new() };
}

/// Where a confined shell runs and the one folder it can write.
pub struct Confinement {
	/// An unusable ruleset runs nothing, rather than running unconfined.
	runtime: Result<Runtime, io::Error>,
}

impl Confinement {
	/// Confine by `ruleset`, a Landlock ruleset descriptor that must stay open
	/// for as long as the process runs shells, allowing writes beneath `root`.
	pub fn new(ruleset: i32, root: PathBuf) -> Self {
		Self { runtime: runtime(ruleset, root) }
	}
}

/// What LINA's core asked of this process, with `LINA_LANDLOCK_FD` and
/// `LINA_WRITE_ROOT`.
pub fn process() -> Option<&'static Confinement> {
	static PROCESS: LazyLock<Option<Confinement>> = LazyLock::new(|| {
		let root = std::env::var_os("LINA_WRITE_ROOT")?;
		let ruleset = std::env::var("LINA_LANDLOCK_FD")
			.ok()
			.and_then(|fd| fd.parse().ok())
			.unwrap_or(-1);
		Some(Confinement::new(ruleset, root.into()))
	});
	if cfg!(target_os = "linux") {
		PROCESS.as_ref()
	} else {
		None
	}
}

/// `tokio::spawn`, on the confined runtime when there is a confinement.
pub(crate) fn spawn<F>(
	confinement: Option<&'static Confinement>,
	future: F,
) -> io::Result<JoinHandle<F::Output>>
where
	F: Future + Send + 'static,
	F::Output: Send + 'static,
{
	let Some(confinement) = confinement else {
		return Ok(tokio::spawn(future));
	};
	match &confinement.runtime {
		Ok(runtime) => Ok(runtime.spawn(future)),
		Err(err) => Err(io::Error::new(err.kind(), format!("cannot confine the shell: {err}"))),
	}
}

/// Whether the calling thread is a confined shell's.
pub fn on_confined_thread() -> bool {
	ROOT.with(|root| root.get().is_some())
}

/// The write root of the calling thread, when it is a confined shell's.
pub(crate) fn thread_root() -> Option<PathBuf> {
	ROOT.with(|root| root.get().cloned())
}

/// Where the shell makes its own temporary files.
pub(crate) fn temp_dir() -> PathBuf {
	thread_root().unwrap_or_else(std::env::temp_dir)
}

#[cfg(target_os = "linux")]
fn runtime(ruleset: i32, root: PathBuf) -> io::Result<Runtime> {
	fn restrict(ruleset: i32) -> io::Result<()> {
		// SAFETY: plain syscalls without pointer arguments.
		let ok = unsafe {
			libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) == 0
				&& libc::syscall(libc::SYS_landlock_restrict_self, ruleset, 0) == 0
		};
		if ok {
			Ok(())
		} else {
			Err(io::Error::last_os_error())
		}
	}
	// The engine's own children have no use for the descriptor.
	// SAFETY: only sets a descriptor flag; a bad descriptor is an error.
	unsafe { libc::fcntl(ruleset, libc::F_SETFD, libc::FD_CLOEXEC) };
	// Prove the ruleset applies before any command depends on it.
	std::thread::spawn(move || restrict(ruleset))
		.join()
		.map_err(|_| io::Error::other("restriction probe panicked"))??;
	tokio::runtime::Builder::new_multi_thread()
		.thread_name("pi-confined")
		.enable_all()
		.on_thread_start(move || {
			// A thread that cannot be restricted must not run shell code. One a
			// restricted thread started already has the rules; the kernel refuses
			// a seventeenth layer of them with E2BIG.
			if let Err(err) = restrict(ruleset)
				&& err.raw_os_error() != Some(libc::E2BIG)
			{
				std::process::abort();
			}
			ROOT.with(|cell| _ = cell.set(root.clone()));
		})
		.build()
}

#[cfg(not(target_os = "linux"))]
fn runtime(_: i32, _: PathBuf) -> io::Result<Runtime> {
	Err(io::ErrorKind::Unsupported.into())
}
