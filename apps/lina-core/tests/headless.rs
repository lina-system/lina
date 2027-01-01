// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The terminal client against the local demo, as two processes over TCP.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::thread;
use std::time::Duration;

struct Process {
    child: Child,
    input: Option<ChildStdin>,
    lines: Receiver<String>,
}

impl Process {
    fn start(args: &[&str]) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_lina-core"))
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        let (sender, lines) = channel();
        thread::spawn(move || {
            for line in output.lines().map_while(Result::ok) {
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        Self {
            input: child.stdin.take(),
            child,
            lines,
        }
    }

    fn enter(&mut self, line: &str) {
        writeln!(self.input.as_mut().unwrap(), "{line}").unwrap();
    }

    /// Skips lines until one has `text`.
    fn read(&self, text: &str) -> String {
        let mut seen = vec![];
        loop {
            match self.lines.recv_timeout(Duration::from_secs(10)) {
                Ok(line) if line.contains(text) => return line,
                Ok(line) => seen.push(line),
                Err(_) => panic!("no {text:?} after {seen:#?}"),
            }
        }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The demo, its address and its token file.
fn demo(name: &str) -> (Process, String, PathBuf) {
    let file = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}/token"));
    let path = file.to_str().unwrap();
    let demo = Process::start(&[
        "--local-demo",
        "--listen",
        "127.0.0.1:0",
        "--token-file",
        path,
    ]);
    let line = demo.read("LOCAL DEMO on ");
    let url = line.split_once(" on ").unwrap().1.to_owned();
    demo.read("Connect with");
    (demo, url, file)
}

fn chat(url: &str, token: &Path) -> Process {
    let chat = Process::start(&[
        "chat",
        "--server",
        url,
        "--token-file",
        token.to_str().unwrap(),
    ]);
    chat.read("Connected to ");
    chat
}

#[test]
fn a_person_talks_corrects_stops_and_approves_in_the_terminal() {
    let (_demo, url, token) = demo("conversation");
    assert_eq!(
        fs::metadata(&token).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let mut chat = chat(&url, &token);
    chat.enter("hello");
    chat.read("lina> [local demo] You said: hello");
    chat.enter("/edit goodbye");
    chat.read("lina> [local demo] You said: goodbye");
    chat.enter("wait");
    chat.read("Lina is replying");
    chat.enter("/stop");
    chat.read("lina> [local demo] Waiting until you stop me.");
    chat.read("(stopped)");
    chat.enter("/history");
    chat.read("[lina] [local demo] Waiting until you stop me.");

    chat.enter("/goals");
    chat.read("No active goals.");
    chat.enter("/approve 1");
    chat.read("Use a number from /approvals.");
    chat.enter("send see you at nine");
    chat.read("Something waits for your approval");
    chat.enter("/approvals");
    chat.read("1. Send from local-demo-account to local-demo: nobody");
    chat.read("\"see you at nine\"");
    chat.enter("/goals");
    chat.read("[waiting] 0/1 steps verified");
    chat.enter("/approve 1");
    chat.read("Approved and sent.");
    chat.enter("/approve 1");
    chat.read("(not_open)");
    // It is judged a moment later. Then it is no longer an active goal.
    loop {
        chat.enter("/goals");
        if chat.read("").contains("No active goals.") {
            break;
        }
    }

    chat.enter("send something else");
    chat.read("Something waits for your approval");
    chat.enter("/approvals");
    chat.read("1. Send from");
    chat.enter("/reject 1");
    chat.read("Rejected. Nothing was sent.");
    chat.enter("/quit");
    assert!(chat.child.wait().unwrap().success());
}

#[test]
fn piped_lines_keep_their_order_and_get_an_answer_before_the_client_leaves() {
    let (_demo, url, token) = demo("piped");
    let mut chat = chat(&url, &token);
    // One reply answers them all, so any other order shows in it.
    for line in ["one", "two", "three", "/edit four"] {
        chat.enter(line);
    }
    drop(chat.input.take());
    chat.read("lina> [local demo] You said: one");
    for line in ["two", "four"] {
        assert_eq!(
            chat.lines.recv_timeout(Duration::from_secs(10)).unwrap(),
            line
        );
    }
    assert!(chat.child.wait().unwrap().success());
}

#[test]
fn the_demo_and_the_client_refuse_what_they_cannot_do() {
    let failing = |args: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_lina-core"))
            .args(args)
            .output()
            .unwrap();
        assert!(!output.status.success(), "{args:?}");
        assert!(output.stdout.is_empty(), "{args:?}");
        String::from_utf8(output.stderr).unwrap()
    };
    assert!(failing(&["--local-demo", "--listen"]).contains("usage"));
    assert!(failing(&["--local-demo", "serve"]).contains("usage"));
    assert!(failing(&["--local-demo", "--telegram-alerts", "off"]).contains("usage"));
    assert!(failing(&["serve", "--local-demo"]).contains("usage"));
    assert!(failing(&["chat"]).contains("usage"));
    let token = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("refused-token");
    let path = token.to_str().unwrap();
    let public = [
        "--local-demo",
        "--listen",
        "0.0.0.0:0",
        "--token-file",
        path,
    ];
    assert!(failing(&public).contains("loopback"));
    assert!(!token.exists());

    let (_demo, url, _) = demo("wrong-token");
    fs::write(&token, "wrong").unwrap();
    let error = failing(&["chat", "--server", &url, "--token-file", path]);
    assert!(error.contains("unauthorized"), "{error}");
    fs::remove_file(&token).unwrap();
}

#[test]
fn restarting_the_demo_preserves_its_token_and_what_its_workers_know_it_by() {
    let (first, _, token) = demo("restart");
    let beside = |name| token.with_file_name(name);
    let (certificate, invitation) = (beside("token.workers.cert"), beside("token.worker"));
    let app_key = fs::read(&token).unwrap();
    let hub_key = fs::read(&certificate).unwrap();
    let invited = fs::read(&invitation).unwrap();
    assert!(!app_key.is_empty() && !invited.is_empty() && app_key != invited);
    drop(first);

    let (_second, url, _) = demo("restart");
    for path in [
        &token,
        &certificate,
        &invitation,
        &beside("token.workers.db"),
    ] {
        let mode = fs::metadata(path).unwrap().permissions().mode();
        assert_eq!(mode & 0o7777, 0o600, "{}", path.display());
    }
    assert!(fs::read(&token).unwrap() == app_key);
    assert!(fs::read(&certificate).unwrap() == hub_key);
    assert!(
        fs::read(&invitation).unwrap() != invited,
        "each start has a new one"
    );
    let _client = chat(&url, &token);
}

#[test]
fn a_config_restarts_the_demo_with_paths_relative_to_its_config() {
    let folder = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("configured-demo");
    let _ = fs::remove_dir_all(&folder);
    fs::create_dir_all(&folder).unwrap();
    let config = folder.join("core.conf");
    fs::write(
        &config,
        "# Local only\nlisten = 127.0.0.1:0\ntoken_file = state/token\n",
    )
    .unwrap();
    let args = ["--local-demo", "--config", config.to_str().unwrap()];
    let first = Process::start(&args);
    first.read("LOCAL DEMO on ");
    first.read("Psyche is not connected");
    let token = folder.join("state/token");
    let certificate = folder.join("state/token.workers.cert");
    let saved = fs::read(&token).unwrap();
    let saved_certificate = fs::read(&certificate).unwrap();
    drop(first);

    let second = Process::start(&args);
    let line = second.read("LOCAL DEMO on ");
    let url = line.split_once(" on ").unwrap().1;
    assert!(url.starts_with("http://127.0.0.1:"));
    let client = lina_api::client::Client::new(url, std::str::from_utf8(&saved).unwrap()).unwrap();
    assert_eq!(
        client.call("GET", "/health/ready", None).unwrap().status,
        200
    );
    assert!(fs::read(&token).unwrap() == saved);
    assert!(fs::read(&certificate).unwrap() == saved_certificate);
    let _client = chat(url, &token);
}
