//! What this machine has, read from the system itself with no program started.

use lina_core::work::{Facts, Os, Permissions};

pub fn read(slots: u32, gpu_slots: u32, steady: bool, fast_link: bool) -> Facts {
    // SAFETY: sysconf takes a name and touches no memory of ours.
    let system = |name| u64::try_from(unsafe { libc::sysconf(name) }).unwrap_or_default();
    Facts {
        os: if cfg!(target_os = "macos") {
            Os::Macos
        } else {
            Os::Linux
        },
        arch: std::env::consts::ARCH.to_owned(),
        cpus: u32::try_from(system(libc::_SC_NPROCESSORS_ONLN)).unwrap_or_default(),
        memory: system(libc::_SC_PHYS_PAGES) * system(libc::_SC_PAGESIZE) / (1024 * 1024),
        // Read before every poll.
        gpus: Vec::new(),
        permissions: Permissions::default(),
        unconfined: Vec::new(),
        user_setup: Vec::new(),
        slots,
        gpu_slots,
        steady,
        fast_link,
    }
}
