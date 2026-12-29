// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use std::ffi::OsString;
use std::io::{self, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use crate::exclusion::ChannelExclusionPolicy;
use crate::plugin::{
    MAX_BATCH_BYTES, PassCode, PassStatus, PluginBatch, PluginRequest, read_plugin_batch,
};

/// How long a plugin may take to exit after its status line, and how long its
/// last output may take to arrive after it was stopped.
const GRACE: Duration = Duration::from_secs(2);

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
        let (send, receive) = mpsc::channel();
        if let Some(stdout) = child.stdout.take() {
            let (source, policy) = (source.clone(), policy.clone());
            thread::spawn(move || {
                let mut output = BufReader::new(stdout);
                let batch = read_plugin_batch(&mut output, &source, &policy, now_us);
                if send.send(batch).is_ok() {
                    // Let the plugin finish writing instead of breaking its pipe.
                    let mut rest = output.take(MAX_BATCH_BYTES as u64);
                    drop(io::copy(&mut rest, &mut io::sink()));
                }
            });
        }

        if let Ok(batch) = receive.recv_timeout(self.timeout) {
            stop(&mut child, deadline.min(Instant::now() + GRACE));
            return batch;
        }
        stop(&mut child, Instant::now());
        let mut batch = receive
            .recv_timeout(GRACE)
            .unwrap_or_else(|_| PluginBatch::failed(source, PassCode::TimedOut));
        batch.status = match batch.status {
            PassStatus::Partial(PassCode::Truncated) => PassStatus::Partial(PassCode::TimedOut),
            PassStatus::Failed(PassCode::Truncated) => PassStatus::Failed(PassCode::TimedOut),
            status => status,
        };
        batch
    }
}

/// Waits for the exit until `deadline`, then ends the process. Always reaps it.
fn stop(child: &mut Child, deadline: Instant) {
    while Instant::now() < deadline {
        if !matches!(child.try_wait(), Ok(None)) {
            return;
        }
        thread::sleep(Duration::from_millis(10));
    }
    // It may have ended by itself in the meantime.
    drop(child.kill());
    drop(child.wait());
}
