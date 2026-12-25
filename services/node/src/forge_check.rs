//! Checks borrow an idle container slot. A new agent claim takes it back.
use super::{Core, Live, slot::ContainerConfig};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use lina_core::forge::jobs::{Job, Request};
use lina_core::goals::contract::activity::privacy;
use std::{io, process::Stdio, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
    sync::oneshot,
    task::JoinHandle,
};

pub(super) struct Active {
    stop: oneshot::Sender<()>,
    task: JoinHandle<()>,
}

impl Active {
    pub fn finished(&self) -> bool {
        self.task.is_finished()
    }

    pub async fn preempt(self) {
        let _ = self.stop.send(());
        if let Err(e) = self.task.await {
            eprintln!("lina-node: stopping Forge check: {e}");
        }
    }
}

pub(super) async fn offer(
    core: Arc<Core>,
    config: &ContainerConfig,
    live: &Live,
) -> Option<Active> {
    let platform = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => "linux-x64",
        ("linux", "aarch64") => "linux-arm64",
        _ => return None,
    };
    let request = Request::Offer {
        platform: platform.into(),
        live: live.clone(),
        memory: config.memory_mib,
        cpus: config.cpus,
    };
    let job = match core.forge_check(&request).await {
        Ok(job) => job?,
        Err(e) => {
            eprintln!("lina-node: requesting Forge check: {e}");
            return None;
        }
    };
    let config = config.clone();
    let (stop, cancel) = oneshot::channel();
    let task = tokio::spawn(async move {
        let (passed, log) = match execute(&config, &job, cancel).await {
            Ok(result) => result,
            Err(e) => {
                eprintln!("lina-node: Forge slot unavailable: {e}");
                (None, String::new())
            }
        };
        if let Err(e) = core
            .forge_check(&Request::End {
                claim: job.claim,
                passed,
                log,
            })
            .await
        {
            eprintln!("lina-node: reporting Forge check: {e}");
        }
    });
    Some(Active { stop, task })
}

// No bind mounts, persistent home, network or published ports. The pack is
// unpacked inside the container, including files marked export-ignore.
const SCRIPT: &str = r#"
set -eu
mkdir -p /tmp/check
cd /tmp/check
git init -q --object-format="$1"
git unpack-objects -q
git read-tree "$2"
git checkout-index -a
exec timeout -k 2 90 sh -c "$3" 2>&1
"#;

/// Test totals follow the output of the suite. Keep bounded memory even when
/// the command writes much more than the job receipt can hold: at least the
/// last sixteen times that is masked before its end is kept.
async fn log_tail(mut output: impl tokio::io::AsyncRead + Unpin) -> io::Result<String> {
    // One byte less than a node of an older version sent, whose output the core reads as cut before it was masked.
    const LIMIT: usize = 16383;
    const HELD: usize = 16 * LIMIT;
    let mut held = Vec::with_capacity(2 * LIMIT);
    let mut cut = false;
    let mut buf = [0; 8192];
    loop {
        let n = output.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        held.extend_from_slice(&buf[..n]);
        if held.len() > 2 * HELD {
            held.drain(..held.len() - HELD);
            cut = true;
        }
    }
    let held = String::from_utf8_lossy(&held);
    Ok(privacy::masked_end(&held, cut, LIMIT))
}

async fn execute(
    config: &ContainerConfig,
    job: &Job,
    cancel: oneshot::Receiver<()>,
) -> io::Result<(Option<bool>, String)> {
    let runtime = config.resolve_runtime().map_err(io::Error::other)?;
    let name = format!("lina-check-{}", job.claim);
    let pack = STANDARD.decode(&job.pack).map_err(io::Error::other)?;
    let format = if job.tree.len() == 64 {
        "sha256"
    } else {
        "sha1"
    };
    let mut child = Command::new(&runtime.binary)
        .args([
            "run",
            "--rm",
            "-i",
            "--network",
            "none",
            "--name",
            &name,
            "--memory",
            &format!("{}m", config.memory_mib),
            "--cpus",
            &config.cpus.to_string(),
            "--cap-drop",
            "ALL",
            "--security-opt",
            "no-new-privileges",
            "--pids-limit",
            "512",
            "--entrypoint",
            "sh",
            &config.image,
            "-c",
            SCRIPT,
            "check",
            format,
            &job.tree,
            &job.command,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let mut input = child
        .stdin
        .take()
        .ok_or_else(|| io::Error::other("missing check input"))?;
    let output = child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("missing check output"))?;
    let run = async {
        input.write_all(&pack).await?;
        input.shutdown().await?;
        drop(input);
        let log = log_tail(output).await?;
        let status = child.wait().await?;
        Ok::<_, io::Error>((Some(status.success()), log))
    };
    let result = tokio::select! {
        result = run => result,
        _ = cancel => Ok((None,String::new())),
        _ = tokio::time::sleep(Duration::from_secs(115)) => Ok((None,String::new())),
    };
    if !matches!(result, Ok((Some(_), _))) {
        drop(child);
        let removed = Command::new(&runtime.binary)
            .args(["rm", "-fv", &name])
            .output()
            .await?;
        if !removed.status.success() {
            return Err(io::Error::other("Forge container removal unconfirmed"));
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::PermissionsExt, process::Command};
    use uuid::Uuid;

    #[tokio::test]
    async fn test_totals_survive_verbose_output() {
        let output = format!("{}\nLINA_TEST_COUNTS 35 2\n", "x".repeat(65536));
        let log = log_tail(output.as_bytes()).await.unwrap();
        assert_eq!(log.len(), 16383);
        assert!(log.ends_with("\nLINA_TEST_COUNTS 35 2\n"));
    }

    #[tokio::test]
    async fn the_log_is_masked_before_it_is_cut() {
        let token = format!("ghp_{}", "aB3d".repeat(9));
        let rest = format!("\n{}\nLINA_TEST_COUNTS 35 2\n", "x".repeat(16383 - 44));
        // The second output is longer than what is held.
        for lines in [4000, 60000] {
            let before = "test b ... ok\n".repeat(lines);
            let output = format!("{before}\nremote: {token}{rest}");
            let log = log_tail(output.as_bytes()).await.unwrap();
            assert!(!log.contains(&token[token.len() - 8..]), "{}", &log[..200]);
            assert!(log.len() <= 16383, "{}", log.len());
            assert!(log.ends_with(&rest), "{}", &log[..200]);
        }
        let label = "authorization: ok\nLINA_TEST_COUNTS 35 0\n";
        let log = log_tail(label.as_bytes()).await.unwrap();
        assert!(log.ends_with("\nLINA_TEST_COUNTS 35 0\n"), "{log}");
        let plain = "running 2 tests\ntest a ... ok\ntest b ... FAILED\nLINA_TEST_COUNTS 1 1\n";
        assert_eq!(log_tail(plain.as_bytes()).await.unwrap(), plain);
    }

    #[tokio::test]
    async fn a_key_block_that_never_closes_is_masked_and_the_totals_stay() {
        let key = "Qk9s".repeat(16);
        let block = format!("-----BEGIN PRIVATE KEY-----\n{key}\n");
        let output = format!("reading\n{block}\nnext\n{block}LINA_TEST_COUNTS 1 0\n");
        let log = log_tail(output.as_bytes()).await.unwrap();
        assert!(
            !log.contains("Qk9s") && log.starts_with("reading\n"),
            "{log}"
        );
        assert!(log.ends_with("\nLINA_TEST_COUNTS 1 0\n"), "{log}");
    }

    #[tokio::test]
    async fn check_slot_keeps_only_its_log() {
        let claim = Uuid::new_v4();
        let root = std::env::temp_dir().join(format!("check-{claim}"));
        fs::create_dir(&root).unwrap();
        let git = |args: &[&str]| {
            let out = Command::new("git")
                .current_dir(&root)
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "{:?}", out.stderr);
            out.stdout
        };
        git(&["init", "-q"]);
        fs::write(root.join("input"), "from the tree").unwrap();
        git(&["add", "input"]);
        let tree = String::from_utf8(git(&["write-tree"]))
            .unwrap()
            .trim()
            .to_owned();
        let pack = Command::new("sh")
            .current_dir(&root)
            .args(["-c", "git write-tree | git pack-objects --stdout --revs"])
            .output()
            .unwrap();
        assert!(pack.status.success());
        let image = std::env::var("LINA_FORGE_TEST_IMAGE");
        let real = image.is_ok();
        let runtime = if real {
            None
        } else {
            // The normal CI fixture checks the stream and exit contract without a daemon.
            let bin = root.join("runtime");
            fs::write(
                &bin,
                r#"#!/bin/sh
set -eu
cd "$(dirname "$0")"
mkdir slot
cd slot
git init -q
git unpack-objects -q
while [ "$#" -gt 2 ]; do shift; done
git show "$1:input"
exit 7
"#,
            )
            .unwrap();
            fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
            Some(bin)
        };
        let config = ContainerConfig {
            runtime,
            image: image.unwrap_or_else(|_| "fixture".into()),
            memory_mib: 1024,
            cpus: 1.0,
        };
        let job = Job {
            claim,
            tree,
            pack: STANDARD.encode(pack.stdout),
            command: format!(
                "set -e; cat input; touch /tmp/{claim}; python3 -c 'import socket,os,time; s=socket.socket(); s.bind((\"0.0.0.0\",0)); s.listen(); os._exit(0) if os.fork() else time.sleep(300)'; exit 7"
            ),
        };
        let (_stop, rx) = oneshot::channel();
        let result = execute(&config, &job, rx).await.unwrap();
        assert_eq!(result, (Some(false), "from the tree".into()));
        if real {
            let name = format!("lina-check-{claim}");
            let ps = Command::new("docker")
                .args(["ps", "-aq", "--filter", &format!("name={name}")])
                .output()
                .unwrap();
            assert!(ps.status.success() && ps.stdout.is_empty());
            assert!(
                !std::path::Path::new("/tmp")
                    .join(claim.to_string())
                    .exists()
            );
            let suite = Job {
                claim: Uuid::new_v4(),
                command: r#"python3 - <<'PY'
import pathlib, unittest
class Checkout(unittest.TestCase):
    def test_input(self):
        self.assertEqual(pathlib.Path("input").read_text(), "from the tree")
print("x" * 32768)
result = unittest.TextTestRunner().run(unittest.defaultTestLoader.loadTestsFromTestCase(Checkout))
failed = len(result.failures) + len(result.errors)
print("LINA_TEST_COUNTS", result.testsRun - failed, failed)
raise SystemExit(not result.wasSuccessful())
PY"#
                .into(),
                ..job
            };
            let (_stop, rx) = oneshot::channel();
            let (passed, log) = execute(&config, &suite, rx).await.unwrap();
            assert_eq!(passed, Some(true), "{log}");
            assert_eq!(log.lines().last(), Some("LINA_TEST_COUNTS 1 0"));
        }
        fs::remove_dir_all(root).unwrap();
    }
}
