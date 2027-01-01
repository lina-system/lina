// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use std::ffi::OsString;
use std::io::{self, BufRead, Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use crate::plugin::{MAX_BATCH_BYTES, PluginRequest, read_plugin_batch};
use lina_contract::channels::{ChannelExclusionPolicy, PassCode, PluginBatch};

/// How long a plugin may take to exit after its output is read.
const GRACE: Duration = Duration::from_secs(2);
/// How often a waiting pass looks whether the host ends.
const LOOK: Duration = Duration::from_millis(50);

/// A collector that runs as a program of its own, once per pass.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginCommand {
    /// An absolute path.
    pub program: PathBuf,
    pub args: Vec<OsString>,
    /// Names of the variables the plugin may see. It gets no others, so the
    /// host's own credentials do not leak into it.
    pub pass_env: Vec<String>,
    pub timeout: Duration,
}

impl PluginCommand {
    /// Runs one pass. The status line decides how it went, not the exit code.
    /// What the plugin writes to standard error is dropped, as it may quote secrets.
    pub fn collect(
        &self,
        request: &PluginRequest,
        policy: &ChannelExclusionPolicy,
        now_us: i64,
    ) -> PluginBatch {
        self.collect_until(request, policy, now_us, &AtomicBool::new(false))
    }

    /// Like `collect`, and ends the plugin soon after `ended` is set. The batch then
    /// looks like one that ran out of time.
    pub fn collect_until(
        &self,
        request: &PluginRequest,
        policy: &ChannelExclusionPolicy,
        now_us: i64,
        ended: &AtomicBool,
    ) -> PluginBatch {
        let source = request.source().clone();
        let mut command = Command::new(&self.program);
        command
            .args(&self.args)
            .env_clear()
            .envs(
                self.pass_env
                    .iter()
                    .filter_map(|name| Some((name, std::env::var_os(name)?))),
            )
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        // A group of its own, so that `stop` reaches the programs it starts.
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut command, 0);
        let Ok(mut child) = command.spawn() else {
            return PluginBatch::failed(source, PassCode::NotStarted);
        };
        let deadline = Instant::now() + self.timeout;

        // Both pipes get a thread: a plugin may write before it reads, and one
        // that hangs must not hold up the host.
        if let Some(mut stdin) = child.stdin.take() {
            let line = request.to_line();
            // A plugin that needs no request may close its input.
            thread::spawn(move || drop(stdin.write_all(line.as_bytes())));
        }
        let (send, chunks) = mpsc::sync_channel(16);
        if let Some(stdout) = child.stdout.take() {
            thread::spawn(move || forward(stdout, &send));
        }
        // Parsing here and not in the thread keeps what was read when the
        // output stays open past the deadline.
        let output = Output {
            chunks,
            chunk: vec![],
            at: 0,
            deadline,
            ended,
        };
        let batch = read_plugin_batch(output, &source, policy, now_us);
        stop(&mut child, deadline.min(Instant::now() + GRACE), ended);
        batch
    }
}

fn forward(mut stdout: impl Read, send: &mpsc::SyncSender<Vec<u8>>) {
    let mut buffer = vec![0; 64 * 1024];
    while let Ok(read @ 1..) = stdout.read(&mut buffer) {
        if send.send(buffer[..read].to_vec()).is_err() {
            // The batch is over. Let the plugin finish writing instead of
            // breaking its pipe.
            let mut rest = stdout.take(MAX_BATCH_BYTES as u64);
            drop(io::copy(&mut rest, &mut io::sink()));
            return;
        }
    }
}

/// A plugin's output that fails with `TimedOut` when the deadline passes or the host ends.
struct Output<'a> {
    chunks: mpsc::Receiver<Vec<u8>>,
    chunk: Vec<u8>,
    at: usize,
    deadline: Instant,
    ended: &'a AtomicBool,
}

impl BufRead for Output<'_> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        if self.at == self.chunk.len() {
            self.at = 0;
            self.chunk.clear();
            loop {
                if self.ended.load(Ordering::SeqCst) {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                let left = self.deadline.saturating_duration_since(Instant::now());
                match self.chunks.recv_timeout(left.min(LOOK)) {
                    Ok(chunk) => self.chunk = chunk,
                    Err(mpsc::RecvTimeoutError::Disconnected) => {}
                    Err(mpsc::RecvTimeoutError::Timeout) if left > LOOK => continue,
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        return Err(io::ErrorKind::TimedOut.into());
                    }
                }
                break;
            }
        }
        Ok(&self.chunk[self.at..])
    }

    fn consume(&mut self, read: usize) {
        self.at += read;
    }
}

impl Read for Output<'_> {
    fn read(&mut self, into: &mut [u8]) -> io::Result<usize> {
        let read = self.fill_buf()?.read(into)?;
        self.consume(read);
        Ok(read)
    }
}

/// Waits for the exit until `deadline` or the host's end, then ends the plugin and the programs
/// it started. Always reaps it.
fn stop(child: &mut Child, deadline: Instant, ended: &AtomicBool) {
    while Instant::now() < deadline && !ended.load(Ordering::SeqCst) {
        if !matches!(child.try_wait(), Ok(None)) {
            return;
        }
        thread::sleep(Duration::from_millis(10));
    }
    // The standard library cannot signal a group. The plugin is not reaped yet,
    // so its id still names its own group.
    #[cfg(unix)]
    drop(
        Command::new("/bin/sh")
            .args(["-c", "kill -s KILL -- \"-$1\"", "sh"])
            .arg(child.id().to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status(),
    );
    // It may have ended by itself in the meantime.
    drop(child.kill());
    drop(child.wait());
}
