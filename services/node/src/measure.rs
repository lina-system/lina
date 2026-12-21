//! Sample inside the slot. Once `start -a` returns the runtime can already have
//! destroyed the cgroup. The image may not be able to run the host node binary.

use std::fs::File;
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::time::Duration;

use crate::protocol::{Given, Resources};

// Keep the sampler off the worker's stdio, including the engine protocol.
// A sample at launch covers short runs. The final read captures CPU since the last tick.
const SAMPLE: &str = r#"
group=$1; shift;
output=$TMPDIR/.lina-usage;
if [ "$group" = /sys/fs/cgroup ] && [ -r /proc/self/cgroup ]; then
    while IFS=: read -r id controllers path; do
        if [ "$id" = 0 ]; then group=$group$path; break; fi;
    done < /proc/self/cgroup;
fi;
if [ ! -f "$output" ] || [ ! -r "$group/memory.stat" ] || [ ! -r "$group/cpu.stat" ]; then exec "$@"; fi;
sample() {
    anon=; shmem=; cpu=;
    while read -r key value rest; do
        case "$key" in anon) anon=$value;; shmem) shmem=$value;; esac;
    done < "$group/memory.stat";
    while read -r key value rest; do
        if [ "$key" = usage_usec ]; then cpu=$value; break; fi;
    done < "$group/cpu.stat";
    printf '%s %s %s\n' "$anon" "$shmem" "$cpu" >&3;
};
exec 3>>"$output";
rm -f "$output" 2>/dev/null;
sample;
(while sleep 1; do sample; done) </dev/null >/dev/null 2>&1 &
sampler=$!;
"$@" 3>&-;
status=$?;
kill "$sampler" 2>/dev/null;
wait "$sampler" 2>/dev/null;
sample;
exit "$status"
"#;

pub fn wrap(samples: Option<&Samples>, inner: Vec<String>) -> Vec<String> {
    match samples {
        Some(_) => command(Path::new("/sys/fs/cgroup"), inner),
        None => inner,
    }
}

fn command(group: &Path, inner: Vec<String>) -> Vec<String> {
    let mut args = vec![
        "/bin/sh".into(),
        "-c".into(),
        SAMPLE.replace('\n', " "),
        "sh".into(),
        group.to_string_lossy().into_owned(),
    ];
    args.extend(inner);
    args
}

pub struct Samples {
    file: File,
    class_key: String,
}

impl Samples {
    pub fn for_run(tmp: &Path, given: &Given) -> Option<Self> {
        let tool = given.tool.as_deref()?;
        let brief = given.worker.as_ref().map_or(&given.brief, |w| &w.brief);
        let mut class = lina_core::goals::contract::sizing::class_of(tool, brief);
        if crate::secrets::masked(&given.secrets, &class) != class {
            class = tool.to_owned();
        }
        let samples = Self::open(tmp, class)?;
        if given.reservation.is_some()
            && let Ok(reader) = samples.file.try_clone()
        {
            given.samples.get_or_init(|| reader);
        }
        Some(samples)
    }

    fn open(tmp: &Path, class_key: String) -> Option<Self> {
        // Never reopen a path the worker could have replaced with a symlink or FIFO.
        File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .open(tmp.join(".lina-usage"))
            .ok()
            .map(|file| Self { file, class_key })
    }

    pub fn finish(self, wall: Duration) -> Option<Resources> {
        if wall.is_zero() {
            return None;
        }
        let (peak, cpu) = usage(&self.file)?;
        Some(Resources {
            class_key: self.class_key,
            peak_anon_mib: i32::try_from(peak).ok()?,
            cpu_secs: Duration::from_micros(cpu).as_secs_f64(),
            wall_secs: wall.as_secs_f64(),
        })
    }
}

pub(super) fn peak_mib(file: &File) -> Option<u64> {
    usage(file).map(|(peak, _)| peak)
}

fn usage(file: &File) -> Option<(u64, u64)> {
    // The slot can write to its own temp directory. Bound the input even on malformed output.
    const LIMIT: u64 = 4 * 1024 * 1024;
    let len = file.metadata().ok()?.len();
    if len > LIMIT {
        return None;
    }
    // Positional reads leave the end report's cursor untouched.
    let mut bytes = vec![0; usize::try_from(len).ok()?];
    file.read_exact_at(&mut bytes, 0).ok()?;
    let text = std::str::from_utf8(&bytes).ok()?;
    let mut peak = None;
    let mut cpu = None;
    for line in text.lines() {
        let mut fields = line.split_ascii_whitespace();
        let anon = fields.next()?.parse::<u64>().ok()?;
        let shmem = fields.next()?.parse::<u64>().ok()?;
        let bytes = anon.checked_add(shmem)?;
        peak = Some(bytes.max(peak.unwrap_or_default()));
        cpu = Some(fields.next()?.parse::<u64>().ok()?);
        if fields.next().is_some() {
            return None;
        }
    }
    Some((peak?.div_ceil(1024 * 1024), cpu?))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::process::Command;
    use std::time::Instant;

    use super::{Samples, command};
    use crate::test_support::TempDir;

    #[test]
    fn measure_missing_cgroup_preserves_the_command_and_omits_resources() {
        let dir = TempDir::new("missing-group");
        let root = dir.path();
        let samples = Samples::open(root, "echo".into()).unwrap();
        let argv = command(root, vec!["echo".into(), "unchanged".into()]);
        let start = Instant::now();
        let output = Command::new(&argv[0])
            .args(&argv[1..])
            .env("TMPDIR", root)
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, b"unchanged\n");
        assert!(samples.finish(start.elapsed()).is_none());
    }

    #[test]
    fn measure_tracks_the_largest_simultaneous_sample_and_final_cpu() {
        let dir = TempDir::new("measure");
        let root = dir.path();
        fs::write(root.join("memory.stat"), "anon 9437184\nshmem 0\n").unwrap();
        fs::write(root.join("cpu.stat"), "usage_usec 0\n").unwrap();
        let samples = Samples::open(root, "cargo test".into()).unwrap();
        let argv = command(
            root,
            vec![
                "/bin/sh".into(),
                "-c".into(),
                r#"
                sleep 0.4
                printf 'anon 4194304\nfile 999999999\nshmem 7340032\n' > memory.stat
                sleep 1
                printf 'anon 1048576\nshmem 0\n' > memory.stat
                sleep 1
                printf 'user_usec 9000\nusage_usec 1250000\n' > cpu.stat
                exit 7
            "#
                .into(),
            ],
        );
        let start = Instant::now();
        let status = Command::new(&argv[0])
            .args(&argv[1..])
            .current_dir(root)
            .env("TMPDIR", root)
            .status()
            .unwrap();
        let wall = start.elapsed();
        let usage = samples.finish(wall).unwrap();
        assert_eq!(status.code(), Some(7));
        assert_eq!(usage.peak_anon_mib, 11);
        assert!((usage.cpu_secs - 1.25).abs() <= 0.125);
        // The run's wall time is the one the node measured. The script sleeps 2.4 s, so that is a floor; a busy runner
        // may take longer, so there is no ceiling (lina#1860).
        assert_eq!(usage.wall_secs, wall.as_secs_f64());
        assert!(usage.wall_secs >= 2.4, "{}", usage.wall_secs);
    }
}
