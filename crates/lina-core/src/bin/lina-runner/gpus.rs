//! The GPUs this machine offers, each with its memory. Only NVIDIA's on Linux and Apple silicon's are read.

use std::io::ErrorKind;
use std::process::Stdio;
use std::time::Duration;

use lina_core::work::Gpu;
use tokio::process::Command;
use tokio::time::timeout;

const ASK: Duration = Duration::from_secs(10);

/// `offered` is None for all of them. `memory` is the machine's, in MiB.
pub async fn read(offered: Option<&[u32]>, memory: u64) -> Vec<Gpu> {
    let found = if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        // Apple silicon's one GPU shares the machine's memory.
        vec![(0, Some(memory))]
    } else if cfg!(target_os = "linux") {
        ask(Command::new("nvidia-smi"), ASK).await
    } else {
        Vec::new()
    };
    keep(found, offered)
}

/// The offered GPUs whose memory was read. An offered GPU without its memory is logged.
fn keep(found: Vec<(u32, Option<u64>)>, offered: Option<&[u32]>) -> Vec<Gpu> {
    found
        .into_iter()
        .filter(|(index, _)| offered.is_none_or(|offered| offered.contains(index)))
        .filter_map(|(index, memory)| {
            if memory.is_none() {
                eprintln!("lina-runner: GPU {index} is left out: its memory could not be read");
            }
            Some(Gpu {
                index,
                memory: memory?,
            })
        })
        .collect()
}

/// Each GPU's index, with its memory when it could be read. A machine without the program is a machine without such
/// a GPU, so only a program that is there and fails to start or to answer is logged.
async fn ask(mut command: Command, limit: Duration) -> Vec<(u32, Option<u64>)> {
    command
        .args([
            "--query-gpu=index,memory.total",
            "--format=csv,noheader,nounits",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let child = match command.spawn() {
        Ok(child) => child,
        Err(error) if error.kind() == ErrorKind::NotFound => return Vec::new(),
        Err(error) => {
            eprintln!("lina-runner: no GPU is read: nvidia-smi could not start: {error}");
            return Vec::new();
        }
    };
    match timeout(limit, child.wait_with_output()).await {
        Ok(Ok(output)) => from_rows(&String::from_utf8_lossy(&output.stdout)),
        Ok(Err(error)) => {
            eprintln!("lina-runner: no GPU is read: nvidia-smi failed: {error}");
            Vec::new()
        }
        Err(_) => {
            eprintln!("lina-runner: no GPU is read: nvidia-smi did not answer in {limit:?}");
            Vec::new()
        }
    }
}

/// One `index, memory` row for each GPU. A line that starts with no index is a message, not a GPU.
fn from_rows(stdout: &str) -> Vec<(u32, Option<u64>)> {
    let row = |line: &str| {
        let (index, memory) = line.split_once(',')?;
        Some((index.trim().parse().ok()?, memory.trim().parse().ok()))
    };
    stdout.lines().filter_map(row).collect()
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use super::*;

    /// A stand-in nvidia-smi, run by `/bin/sh` and never executed itself: a test thread that forks while the script is
    /// still open for writing would make its exec fail with "Text file busy".
    struct StandIn(PathBuf);

    impl StandIn {
        fn new(name: &str, body: &str) -> Self {
            let dir = std::env::temp_dir()
                .join(format!("lina-runner-gpus-{name}-{}", std::process::id()));
            fs::create_dir_all(&dir).unwrap();
            let path = dir.join("nvidia-smi");
            fs::write(&path, body).unwrap();
            Self(path)
        }

        fn command(&self) -> Command {
            let mut command = Command::new("/bin/sh");
            command.arg(&self.0);
            command
        }
    }

    impl Drop for StandIn {
        fn drop(&mut self) {
            if let Some(dir) = self.0.parent() {
                let _ = fs::remove_dir_all(dir);
            }
        }
    }

    const FIRST: Gpu = Gpu {
        index: 0,
        memory: 24564,
    };
    const THIRD: Gpu = Gpu {
        index: 2,
        memory: 49140,
    };

    #[tokio::test]
    async fn a_gpu_whose_memory_cannot_be_read_is_left_out() {
        let three = StandIn::new("three", "printf '0, 24564\\n1, [N/A]\\n2, 49140\\n'\n");
        let found = ask(three.command(), Duration::from_secs(2)).await;
        assert_eq!(keep(found, None), [FIRST, THIRD]);
    }

    #[tokio::test]
    async fn a_program_that_is_missing_or_does_not_answer_reports_no_gpu() {
        let asleep = StandIn::new("asleep", "exec sleep 30\n");
        let report = ask(asleep.command(), Duration::from_millis(200)).await;
        assert_eq!(report, []);

        let missing =
            std::env::temp_dir().join(format!("lina-runner-gpus-missing-{}", std::process::id()));
        let report = ask(Command::new(missing), Duration::from_secs(2)).await;
        assert_eq!(report, []);
    }

    #[test]
    fn only_the_offered_gpus_are_kept() {
        let found = vec![(0, Some(24564)), (1, None), (2, Some(49140))];
        assert_eq!(keep(found.clone(), None), [FIRST, THIRD]);
        assert_eq!(keep(found.clone(), Some(&[1, 2, 5])), [THIRD]);
        assert_eq!(keep(found, Some(&[])), []);
    }
}
