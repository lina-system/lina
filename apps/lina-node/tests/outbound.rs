// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
#![cfg(unix)]

use lina_contract::{
    NodeId, RunId,
    node::{Claim, ExecutionSlot, NodeRuns, ReportError, SlotKind},
};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const SETUP: &str = "564be58e92faa41d64956988ca91783852539bd04ac602e4dcec7e149af6f050";
const RUN: &str = "00112233-4455-6677-8899-aabbccddeeff";
const CLAIM: &str = "01234567-89ab-cdef-0123-456789abcdef";
const HASH: &str = "223e0a160af9da0a03e6dd2c4719c56f5d66a633cbe84e78aaa9f3735865522a";

struct Core {
    tcp: TcpListener,
    dir: PathBuf,
    node: Option<Child>,
}

impl Core {
    fn new(worker: &str) -> Self {
        let tcp = TcpListener::bind("127.0.0.1:0").unwrap();
        tcp.set_nonblocking(true).unwrap();
        let dir = std::env::temp_dir().join(format!(
            "lina-{}-{}",
            std::process::id(),
            tcp.local_addr().unwrap().port()
        ));
        fs::create_dir(&dir).unwrap();
        let tool = dir.join("worker");
        fs::write(
            &tool,
            format!("#!/bin/sh\necho $$ > pid\necho start >> starts\nexec {worker}\n"),
        )
        .unwrap();
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o700)).unwrap();
        // macOS checks a new program at its first start. That can outlast the pause before the
        // next poll, so it is not left to the start that a test measures.
        #[cfg(target_os = "macos")]
        {
            let mut first = Command::new(&tool)
                .current_dir(&dir)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .spawn()
                .unwrap();
            while !dir.join("starts").exists() {
                thread::sleep(Duration::from_millis(5));
            }
            let _ = first.kill();
            first.wait().unwrap();
            fs::remove_file(dir.join("starts")).unwrap();
            fs::remove_file(dir.join("pid")).unwrap();
        }
        Self {
            tcp,
            dir,
            node: None,
        }
    }

    fn start(&mut self, args: &[&str]) {
        self.crash();
        self.node = Some(
            Command::new(env!("CARGO_BIN_EXE_lina-node"))
                .current_dir(&self.dir)
                .args([
                    "--serve",
                    &self.tcp.local_addr().unwrap().to_string(),
                    "node-a",
                    "state",
                    "demo",
                    "./worker",
                ])
                .args(args)
                .env("LINA_NODE_TOKEN", "fixture")
                .stdin(Stdio::null())
                .spawn()
                .unwrap(),
        );
    }

    fn crash(&mut self) {
        if let Some(mut child) = self.node.take() {
            child.kill().unwrap();
            child.wait().unwrap();
        }
    }

    fn request(&mut self, path: &str) -> (TcpStream, String) {
        let until = Instant::now() + Duration::from_secs(6);
        let stream = loop {
            if let Ok((s, _)) = self.tcp.accept() {
                // macOS passes the mode of the listener on.
                s.set_nonblocking(false).unwrap();
                break s;
            }
            assert_eq!(
                self.node.as_mut().unwrap().try_wait().unwrap(),
                None,
                "node exited before {path}"
            );
            assert!(Instant::now() < until, "missing {path}");
            thread::sleep(Duration::from_millis(5));
        };
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut input = BufReader::new(stream);
        let mut lines = input.by_ref().lines().map(Result::unwrap);
        assert_eq!(
            lines.next().unwrap(),
            format!("POST /api/lina/node{path} HTTP/1.1")
        );
        let headers: Vec<_> = lines
            .take_while(|l| !l.is_empty())
            .map(|l| l.to_lowercase())
            .collect();
        assert!(headers.iter().any(|l| l == "authorization: bearer fixture"));
        if path.starts_with("/runs/") || path == "/result" {
            assert!(headers.contains(&format!("x-lina-claim: {CLAIM}")));
        }
        let length = headers
            .iter()
            .find_map(|l| l.strip_prefix("content-length: "))
            .unwrap();
        let mut body = vec![0; length.parse().unwrap()];
        input.read_exact(&mut body).unwrap();
        (input.into_inner(), String::from_utf8(body).unwrap())
    }

    fn assign(&mut self, register: bool) {
        let (socket, body) = self.request("/poll");
        assert!(body.contains(r#""room":1"#));
        self.give(socket, register);
    }

    fn give(&self, socket: TcpStream, register: bool) {
        self.give_with_files(socket, register, "");
    }

    fn give_with_files(&self, socket: TcpStream, register: bool, files: &str) {
        reply(
            socket,
            200,
            &format!(
                r#"{{"run":{{"run":"{RUN}","claim":"{CLAIM}","tool":"demo","supports_end_report":{register},"brief":"a\n\"b","task":"{RUN}","answers":[],"repo":null,"base":null,"skills":null,"secrets":[],"after":[{files}],"gpu":null,"branch":null,"branch_pushed":false,"branch_at":null}},"lease":1.5,"notes":[],"stop":[]}}"#
            ),
        );
    }

    fn starts(&self) -> String {
        fs::read_to_string(self.dir.join("starts")).unwrap()
    }
}
impl Drop for Core {
    fn drop(&mut self) {
        self.crash();
        fs::remove_dir_all(&self.dir).unwrap();
    }
}

fn reply(mut socket: TcpStream, status: u16, body: &str) {
    write!(
        socket,
        "HTTP/1.1 {status} Test\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
}

#[test]
fn crash_after_commit_replays_the_original_end_before_polling() {
    let mut core = Core::new("cat");
    core.start(&[]);
    let (s, _) = core.request("/poll");
    reply(
        s,
        200,
        &format!(r#"{{"run":null,"queue_epoch":"{RUN}","stop":[],"notes":[],"lease":3}}"#),
    );
    let (s, epoch) = core.request("/wait");
    assert_eq!(epoch, format!(r#""{RUN}""#));
    reply(s, 200, &epoch);
    core.assign(false);
    let path = format!("/runs/{RUN}/end");
    let (lost, first) = core.request(&path);
    assert!(first.contains(CLAIM) && first.contains(r#""result":"a\n\"b""#));
    core.crash();
    drop(lost);
    core.start(&[]);
    let (s, replay) = core.request(&path);
    assert_eq!(first, replay);
    reply(s, 204, "");
    let _next = core.request("/poll");
    assert_eq!(core.starts(), "start\n");
    core.start(&[]);
    let _after_restart = core.request("/poll");
}

#[test]
fn only_a_stale_fence_retires_a_rejected_result() {
    let mut core = Core::new("cat");
    core.start(&["--result"]);
    core.assign(false);
    let mut ledger = NodeRuns::default();
    let mut claim_hash = [0; 32];
    for (i, b) in claim_hash.iter_mut().enumerate() {
        *b = u8::from_str_radix(&HASH[2 * i..2 * i + 2], 16).unwrap();
    }
    let revoked = Claim {
        node: NodeId::new("node-a").unwrap(),
        run: RunId::new(RUN).unwrap(),
        claim_hash,
    };
    let current = Claim {
        node: NodeId::new("node-b").unwrap(),
        run: revoked.run.clone(),
        claim_hash: [42; 32],
    };
    let slot = ExecutionSlot::new(SlotKind::General, 64, 1).unwrap();
    ledger.claim(revoked.clone(), 0, slot, slot).unwrap();
    assert!(ledger.lose(&revoked));
    ledger.claim(current.clone(), 0, slot, slot).unwrap();
    ledger.report(&current, b"current").unwrap();
    let (s, old) = core.request("/result");
    for id in [RUN, "node-a", HASH] {
        assert!(old.contains(id));
    }
    reply(
        s,
        409,
        r#"{"error":{"code":"changed_body","message":"stale_claim"}}"#,
    );
    let (s, held) = core.request("/poll");
    assert!(held.contains(CLAIM) && held.contains(r#""room":0"#));
    reply(s, 200, r#"{"run":null,"stop":[],"lease":3,"notes":[]}"#);
    let (s, retry) = core.request("/result");
    assert_eq!(retry, old);
    assert_eq!(
        ledger.report(&revoked, retry.as_bytes()),
        Err(ReportError::StaleClaim)
    );
    assert_eq!(ledger.result(&current.run), Some(b"current".as_slice()));
    reply(
        s,
        409,
        r#"{"error":{"code":"stale_claim","message":"reassigned"}}"#,
    );
    let (_socket, free) = core.request("/poll");
    assert!(free.contains(r#""room":1"#) && free.contains(HASH));
    assert!(ledger.exited(&revoked));
    assert_eq!(core.starts(), "start\n");
    core.start(&["--result"]);
    let (_socket, after_restart) = core.request("/poll");
    assert!(after_restart.contains(HASH));
}

#[test]
fn stop_reaps_worker_and_releases_capacity_with_matching_exit() {
    let mut core = Core::new("sleep 30");
    core.start(&[]);
    core.assign(false);
    let (s, busy) = core.request("/poll");
    assert!(busy.contains(r#""room":0"#) && busy.contains(CLAIM));
    reply(
        s,
        200,
        &format!(r#"{{"run":null,"stop":["{RUN}"],"notes":[],"lease":3}}"#),
    );
    let (_socket, free) = core.request("/poll");
    assert!(free.contains(r#""room":1"#) && free.contains(HASH) && !free.contains(CLAIM));
    assert_eq!(core.starts(), "start\n");
    #[cfg(target_os = "linux")]
    {
        let pid = fs::read_to_string(core.dir.join("pid")).unwrap();
        assert!(!PathBuf::from("/proc").join(pid.trim()).exists());
    }
}

#[test]
fn a_pending_receipt_requires_the_same_bytes_and_a_matching_digest() {
    let mut core = Core::new("cat");
    core.start(&[]);
    core.assign(true);
    let path = format!("/runs/{RUN}/end");
    let (mut socket, body) = core.request(&format!("{path}-report"));
    let digest = "dad3403784b04e4b5537a60a326269f8d3c11719de69838711c87c2d58064bff";
    write!(socket,"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nx-lina-end-digest: {digest}\r\nx-lina-end-outcome: pending\r\n\r\n").unwrap();
    let (mut socket, end) = core.request(&path);
    assert_eq!(end, body);
    write!(socket,"HTTP/1.1 204 No Content\r\nx-lina-end-digest: {HASH}\r\nx-lina-end-outcome: recorded\r\n\r\n").unwrap();
    let (s, held) = core.request("/poll");
    assert!(held.contains(CLAIM));
    reply(s, 200, r#"{"run":null,"stop":[],"lease":3,"notes":[]}"#);
    let (mut socket, again) = core.request(&format!("{path}-report"));
    assert_eq!(again, body);
    write!(socket,"HTTP/1.1 204 No Content\r\nx-lina-end-digest: {digest}\r\nx-lina-end-outcome: recorded\r\n\r\n").unwrap();
    let (_s, next) = core.request("/poll");
    assert!(next.contains(r#""room":1"#));
    assert_eq!(core.starts(), "start\n");
}

#[test]
fn a_stop_during_an_outage_discards_the_pending_output_across_restart() {
    let mut core = Core::new("cat");
    core.start(&[]);
    core.assign(false);
    let (s, _) = core.request(&format!("/runs/{RUN}/end"));
    reply(s, 503, "");
    let (s, held) = core.request("/poll");
    assert!(held.contains(CLAIM) && held.contains(r#""room":0"#));
    reply(
        s,
        200,
        &format!(r#"{{"run":null,"stop":["{RUN}"],"notes":[],"lease":3}}"#),
    );
    let (s, exit) = core.request("/poll");
    assert!(exit.contains(HASH) && exit.contains(r#""room":1"#));
    drop(s);
    core.start(&[]);
    let (s, repeated) = core.request("/poll");
    assert_eq!(exit, repeated);
    reply(s, 200, r#"{"run":null,"stop":[],"notes":[],"lease":0.3}"#);
    let (_s, fresh) = core.request("/poll");
    assert!(fresh.contains(r#""exited":[]"#));
    assert_eq!(core.starts(), "start\n");
}

fn prepare(socket: TcpStream, setup: &str) {
    reply(
        socket,
        200,
        &format!(
            r#"{{"prepare":{{"run":"{RUN}","claim":"{CLAIM}","task":"{RUN}","goal":"{RUN}","tool":"demo","setup":"{setup}"}},"run":null,"stop":[],"notes":[],"lease":1.5}}"#
        ),
    );
}

#[test]
fn preparation_requires_a_matching_start_before_running() {
    let mut core = Core::new("cat");
    core.start(&[]);
    let (s, _) = core.request("/poll");
    prepare(s, "wrong");
    let (s, release) = core.request("/poll");
    assert!(release.contains(r#""release":"#) && release.contains(CLAIM));
    reply(s, 200, r#"{"run":null,"stop":[],"notes":[],"lease":1.5}"#);
    let (s, _) = core.request("/poll");
    prepare(s, SETUP);
    let (s, start) = core.request("/poll");
    assert!(start.contains(r#""start":"#) && start.contains(SETUP));
    assert!(
        start.contains(RUN) && start.contains(CLAIM) && start.contains(env!("CARGO_PKG_VERSION"))
    );
    assert!(!core.dir.join("starts").exists());
    drop(s);
    let (s, retry) = core.request("/poll");
    assert_eq!(retry, start);
    core.give(s, false);
    let (_s, body) = core.request(&format!("/runs/{RUN}/end"));
    assert!(body.contains(CLAIM));
    assert_eq!(core.starts(), "start\n");
}

#[test]
fn restart_reconciles_the_live_worker_before_offering_capacity() {
    let mut core = Core::new("sleep 4");
    core.start(&[]);
    core.assign(false);
    let (s, busy) = core.request("/poll");
    assert!(busy.contains(CLAIM));
    let pid = fs::read_to_string(core.dir.join("pid")).unwrap();
    core.crash();
    drop(s);
    core.start(&[]);
    let (s, interrupted) = core.request(&format!("/runs/{RUN}/end"));
    assert!(interrupted.contains(CLAIM) && interrupted.contains(r#""cause":"stopped""#));
    #[cfg(target_os = "linux")]
    assert!(!PathBuf::from("/proc").join(pid.trim()).exists());
    assert!(!pid.trim().is_empty());
    reply(
        s,
        409,
        r#"{"error":{"code":"stale_claim","message":"cancelled"}}"#,
    );
    let (_s, ready) = core.request("/poll");
    assert!(ready.contains(r#""room":1"#) && ready.contains(HASH));
    assert_eq!(core.starts(), "start\n");
}

#[test]
fn a_large_poll_answer_reaches_the_worker() {
    let mut core = Core::new("cat");
    core.start(&[]);
    let (s, _) = core.request("/poll");
    let files = format!(
        r#"{{"task":1,"name":"input","content":"{}"}}"#,
        "AAAA".repeat(1024 * 1024)
    );
    core.give_with_files(s, false, &files);
    let (_s, body) = core.request(&format!("/runs/{RUN}/end"));
    assert!(body.contains(CLAIM));
    assert_eq!(core.starts(), "start\n");
}
