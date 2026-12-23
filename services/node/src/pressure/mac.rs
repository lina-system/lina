use super::{Policy, Signal, mac_signal};
use std::process::Command;

fn output(program: &str, args: &[&str]) -> Option<String> {
    let result = Command::new(program).args(args).output().ok()?;
    result
        .status
        .success()
        .then(|| String::from_utf8(result.stdout).ok())
        .flatten()
}

pub(super) fn beside_server() -> bool {
    std::env::var_os("HOME").is_some_and(|h| std::path::Path::new(&h).join("lina-server").is_dir())
}

pub(super) fn sample(policy: &mut Policy) -> Option<Signal> {
    let level = output(
        "/usr/sbin/sysctl",
        &["-n", "kern.memorystatus_vm_pressure_level"],
    )?
    .trim()
    .parse()
    .ok()?;
    let idle = if beside_server() {
        policy.role_mib = policy.role_mib.saturating_add(2048);
        let text = output("/usr/sbin/ioreg", &["-c", "IOHIDSystem", "-r", "-d", "1"])?;
        text.lines()
            .find_map(|l| l.split_once("\"HIDIdleTime\" = "))?
            .1
            .trim()
            .parse::<u64>()
            .ok()?
            / 1_000_000_000
    } else {
        u64::MAX
    };
    mac_signal(level, idle)
}
