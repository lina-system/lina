use super::{Policy, Signal, linux_signal};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const SLICE: &str = "/sys/fs/cgroup/linabuild.slice";
mod cores;

#[derive(Default)]
pub(super) struct Services {
    probes: Vec<u128>,
    groups: Vec<PathBuf>,
    minute: Option<u64>,
    reserve: u64,
    peak: u64,
    cpus: String,
    affinity: cores::Affinity,
    last_cpu: Option<(std::time::Instant, u64)>,
}

fn read(path: &Path, file: &str) -> Option<String> {
    fs::read_to_string(path.join(file)).ok()
}

fn psi(path: &Path, file: &str) -> Option<f64> {
    let text = read(path, file)?;
    let value = text
        .lines()
        .find_map(|line| line.strip_prefix("some avg10="))?
        .split_whitespace()
        .next()?
        .parse()
        .ok()?;
    (0.0..=100.0).contains(&value).then_some(value)
}

fn build_pressure(root: &Path, slice: Option<&Path>) -> Option<(f64, f64)> {
    // CPU stalls are local to the protected workload. Host-wide CPU PSI also
    // counts unrelated processes that never ran in this node's partition.
    let cpu = match slice {
        Some(group) => psi(group, "cpu.pressure")?,
        None => 0.0,
    };
    let memory = psi(root, "memory")?;
    Some((cpu, memory))
}

#[cfg(test)]
#[test]
fn unrelated_cpu_work_does_not_close_a_fresh_build_node() {
    let dir = crate::test_support::TempDir::new("build-psi");
    let root = dir.path();
    fs::write(
        root.join("cpu"),
        "some avg10=72.14 avg60=12.40 avg300=6.10 total=7500000\n",
    )
    .unwrap();
    fs::write(
        root.join("memory"),
        "some avg10=0.00 avg60=0.00 avg300=0.00 total=0\n",
    )
    .unwrap();
    let (cpu, memory) = build_pressure(root, None).unwrap();
    assert!(matches!(
        linux_signal(12288, 4096, cpu, memory, 0),
        Signal::Clear
    ));
    assert!(build_pressure(root, Some(root)).is_none());
    fs::write(
        root.join("cpu.pressure"),
        "some avg10=70.00 avg60=60.00 avg300=50.00 total=10000000\n",
    )
    .unwrap();
    let (cpu, memory) = build_pressure(root, Some(root)).unwrap();
    assert!(matches!(
        linux_signal(12288, 4096, cpu, memory, 0),
        Signal::Severe
    ));
    fs::remove_file(root.join("memory")).unwrap();
    assert!(build_pressure(root, None).is_none());
}

fn group(pid: &str) -> Option<PathBuf> {
    let path = fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?;
    let name = path.lines().find_map(|line| line.strip_prefix("0::/"))?;
    (!name.is_empty()).then(|| Path::new("/sys/fs/cgroup").join(name))
}

fn discover() -> Option<Vec<PathBuf>> {
    let mut groups = Vec::new();
    for entry in fs::read_dir("/proc").ok()?.flatten() {
        if read(&entry.path(), "comm").as_deref() == Some("lina-core\n")
            && let Some(dir) = group(entry.file_name().to_str()?)
            && dir.ends_with("lina-server.service")
        {
            groups.push(dir);
        }
    }
    if !groups.is_empty() {
        let out = Command::new("timeout")
            .args([
                "1",
                "docker",
                "inspect",
                "-f",
                "{{.State.Pid}}",
                "lina-server-db-1",
            ])
            .output()
            .ok()?;
        groups.push(group(std::str::from_utf8(&out.stdout).ok()?.trim())?);
    }
    Some(groups)
}

impl Services {
    pub(super) fn beside_server(&self) -> bool {
        !self.groups.is_empty()
    }

    pub(super) fn latency(&mut self, elapsed: Duration) {
        if self.probes.len() == 5 {
            self.probes.remove(0);
        }
        self.probes.push(elapsed.as_millis());
    }

    fn history(&mut self, folder: &Path, minute: u64, mib: u64) -> Option<()> {
        if self.minute == Some(minute) && mib <= self.peak {
            return Some(());
        }
        let path = folder.join("service-memory.json");
        let mut samples: Vec<(u64, u64)> = match fs::read(&path) {
            Ok(data) => serde_json::from_slice(&data).ok()?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(_) => return None,
        };
        samples.retain(|&(time, _)| time <= minute && minute - time < 7 * 24 * 60);
        self.peak = match samples.last_mut() {
            Some((time, peak)) if *time == minute => {
                *peak = (*peak).max(mib);
                *peak
            }
            _ => {
                samples.push((minute, mib));
                mib
            }
        };
        let temp = path.with_extension("tmp");
        fs::write(&temp, serde_json::to_vec(&samples).ok()?).ok()?;
        fs::rename(temp, path).ok()?;
        samples.sort_unstable_by_key(|x| x.1);
        self.reserve = samples[(samples.len() * 99).div_ceil(100) - 1]
            .1
            .saturating_mul(5)
            .div_ceil(4);
        self.minute = Some(minute);
        Some(())
    }

    pub(super) fn sample(
        &mut self,
        folder: &Path,
        policy: &mut Policy,
        available: u64,
    ) -> Option<Signal> {
        let minute = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs() / 60;
        if self.minute != Some(minute) || self.groups.iter().any(|g| !g.exists()) {
            let groups = discover()?;
            if !self.groups.is_empty() && groups.is_empty() {
                return None;
            }
            if self.groups != groups {
                self.cpus.clear();
                self.last_cpu = None;
                self.groups = groups;
            }
        }
        let slice = Path::new("/etc/systemd/system/linabuild.slice")
            .is_file()
            .then_some(Path::new(SLICE));
        let (mut cpu, mut memory) = (0.0_f64, 0.0_f64);
        let mut latency = 0;
        if self.groups.is_empty() {
            self.minute = Some(minute);
            let root = Path::new("/proc/pressure");
            (cpu, memory) = build_pressure(root, slice)?;
        } else {
            let mut bytes = 0u64;
            let mut usec = 0u64;
            for dir in &self.groups {
                bytes = bytes.checked_add(read(dir, "memory.current")?.trim().parse().ok()?)?;
                usec = usec.checked_add(
                    read(dir, "cpu.stat")?
                        .lines()
                        .find_map(|l| l.strip_prefix("usage_usec "))?
                        .parse()
                        .ok()?,
                )?;
                cpu = cpu.max(psi(dir, "cpu.pressure")?);
                memory = memory.max(psi(dir, "memory.pressure")?);
            }
            self.history(folder, minute, bytes.div_ceil(1 << 20))?;
            policy.role_mib = policy.role_mib.saturating_add(self.reserve);
            if let Some(active) = cores::desktop()? {
                policy.role_mib = policy.role_mib.saturating_add(2048);
                if active {
                    return Some(Signal::Severe);
                }
            }
            if let Some((at, prior)) = self.last_cpu.replace((std::time::Instant::now(), usec)) {
                let used = u128::from(usec.saturating_sub(prior))
                    .div_ceil(at.elapsed().as_micros().max(1));
                policy.host_cpus = policy.host_cpus.max(u32::try_from(used).ok()?);
            }
            let mut probes = self.probes.clone();
            probes.sort_unstable();
            latency = *probes.get(probes.len() / 2)?;
        }
        if let Some(slice) = slice {
            let (reserved, service, build) = cores::partition(policy.host_cpus)?;
            policy.host_cpus = reserved;
            if let Some(server) = self.groups.first() {
                self.affinity.apply(&service, server)?;
            }
            if self.cpus != build || read(slice, "cpuset.cpus")?.trim().is_empty() {
                if !self.groups.is_empty() {
                    cores::pin_database(&service)?;
                }
                fs::write(slice.join("cpuset.cpus"), &build).ok()?;
                self.cpus = build;
            }
        }
        Some(linux_signal(
            available,
            policy.host_mib.saturating_mul(2).min(4096),
            cpu,
            memory,
            latency,
        ))
    }

    pub(super) fn limit(&mut self, mib: u64) -> bool {
        if self.cpus.is_empty() {
            return true;
        }
        let path = Path::new(SLICE).join("memory.max");
        let bytes = mib.saturating_mul(1 << 20).to_string();
        fs::read_to_string(&path).is_ok_and(|s| s.trim() == bytes || fs::write(path, bytes).is_ok())
    }
}

#[cfg(test)]
#[test]
fn reserve_tracks_seven_days_of_service_peaks_across_restarts() {
    let dir = crate::test_support::TempDir::new("service-history");
    let mut host = Services::default();
    host.history(dir.path(), 0, 16384).unwrap();
    host.history(dir.path(), 1, 2048).unwrap();
    assert_eq!(host.reserve, 20480);
    let mut next = Services::default();
    next.history(dir.path(), 7 * 24 * 60, 4096).unwrap();
    assert_eq!(next.reserve, 5120);
    next.history(dir.path(), 7 * 24 * 60, 8192).unwrap();
    assert_eq!(next.reserve, 10240);
}
