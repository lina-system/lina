use std::ffi::OsStr;
use std::fs;
use std::os::unix::fs::symlink;

use axum::Router;
use axum::http::{StatusCode, header};
use lina_core::goals::check::parse_condition;
use rustix::process::{Pid, test_kill_process};
use serde_json::{Value, json};
use tokio::net::TcpListener;

use super::*;
use crate::test_support::{TempDir, script, write};

async fn check(work: &Path, spec: Value) -> Reading {
    check_kept(work, &[], spec).await
}

async fn check_kept(work: &Path, kept: &[PathBuf], spec: Value) -> Reading {
    let condition = parse_condition(&spec.to_string()).unwrap().unwrap();
    observe(work, kept, &Runtimes::default(), &condition)
        .await
        .0
}

fn unsealed() -> bool {
    cfg!(target_os = "linux") && !lina_core::wire::landlock::available()
}

#[tokio::test]
async fn command_runs_in_work_with_literal_arguments_and_a_clean_environment() {
    let work = TempDir::new("check-command");
    write(&work.path().join("input"), "$(echo expanded)\n");
    for (pattern, exit_code, stdout_matches) in
        [("$(echo expanded)", 0, true), ("absent", 1, false)]
    {
        let spec = json!({"command": {
            "argv": ["grep", "-F", pattern, "input"], "timeout_secs": 5, "stdout": "expanded"
        }});
        let reading = check(work.path(), spec).await;
        if cfg!(target_os = "linux") && !lina_core::wire::landlock::available() {
            assert!(matches!(reading, Reading::Unavailable { .. }));
            return;
        }
        assert_eq!(
            reading,
            Reading::Command {
                exit_code: Some(exit_code),
                stdout_matches,
            }
        );
    }
    let env = json!({"command": {
        "argv": ["printenv"], "timeout_secs": 5, "stdout": "^PATH=/usr/bin:/bin\nTMPDIR=/[^\n]+\n$"
    }});
    assert_eq!(
        check(work.path(), env).await,
        Reading::Command {
            exit_code: Some(0),
            stdout_matches: true,
        }
    );
    let missing = json!({"command": {"argv": ["./missing"], "timeout_secs": 5}});
    assert!(matches!(
        check(work.path(), missing).await,
        Reading::Unavailable { .. }
    ));
}

#[tokio::test]
async fn command_check_runs_each_program_and_stops_on_failure() {
    let work = TempDir::new("check-sequence");
    let spec = json!({"command": {
        "argv": ["touch", "first"],
        "then": [["grep", "absent", "first"], ["touch", "last"]],
        "timeout_secs": 5
    }});
    let reading = check(work.path(), spec).await;
    if unsealed() {
        assert!(matches!(reading, Reading::Unavailable { .. }));
        return;
    }
    assert!(work.path().join("first").exists());
    assert!(!work.path().join("last").exists());
    assert!(matches!(
        reading,
        Reading::Command {
            exit_code: Some(1),
            ..
        }
    ));
}

#[tokio::test]
async fn checks_refuse_a_linked_work_folder_and_cannot_write_outside_work() {
    let dir = TempDir::new("check-work");
    let work = dir.path().join("work");
    let linked = dir.path().join("linked");
    fs::create_dir(&work).unwrap();
    symlink(&work, &linked).unwrap();
    let touch = json!({"command": {"argv": ["touch", "../outside"], "timeout_secs": 5}});
    for spec in [touch.clone(), json!({"file": {"path": "absent"}})] {
        assert!(matches!(
            check(&linked, spec).await,
            Reading::Unavailable { .. }
        ));
    }
    let reading = check(&work, touch).await;
    assert!(!dir.path().join("outside").exists());
    if cfg!(target_os = "linux") && !lina_core::wire::landlock::available() {
        assert!(matches!(reading, Reading::Unavailable { .. }));
    } else {
        assert!(matches!(reading, Reading::Command { exit_code: Some(code), .. } if code != 0));
    }
}

#[tokio::test]
async fn a_child_holding_stdout_is_killed_on_timeout_and_excess_output() {
    let work = TempDir::new("check-group");
    for (last, seconds) in [("exit 0", 1), ("exec yes", 30)] {
        script(
            work.path(),
            "probe",
            &format!("#!/bin/sh\nsleep 30 &\necho $! > child\n{last}\n"),
        );
        let spec = json!({"command": {"argv": ["./probe"], "timeout_secs": seconds}});
        let reading = timeout(Duration::from_secs(5), check(work.path(), spec))
            .await
            .unwrap();
        assert!(matches!(reading, Reading::Unavailable { .. }));
        let child = work.path().join("child");
        if cfg!(target_os = "linux") && !lina_core::wire::landlock::available() {
            assert!(!child.exists());
            return;
        }
        let pid = fs::read_to_string(&child).unwrap().trim().parse().unwrap();
        fs::remove_file(child).unwrap();
        timeout(Duration::from_secs(2), async {
            while test_kill_process(Pid::from_raw(pid).unwrap()).is_ok() {
                // A container's init may leave a dead child waiting to be reaped.
                if fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|s| {
                    s.rsplit_once(')')
                        .is_some_and(|(_, state)| state.starts_with(" Z"))
                }) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn file_reports_a_digest_and_distinguishes_an_explicit_null_from_an_absent_field() {
    let work = TempDir::new("check-json");
    let spec = json!({"file": {"path": "out/report", "json": {"field": "total", "value": null}}});
    let path = work.path().join("out/report");
    assert_eq!(check(work.path(), spec.clone()).await, Reading::Missing);
    assert!(!work.path().join("out").exists());
    write(&path, "abc");
    assert_eq!(
        check(work.path(), spec.clone()).await,
        Reading::File {
            sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad".into(),
            json_matches: false,
        }
    );
    for (text, expected) in [
        (r#"{"total":null}"#, true),
        (r#"{"nested":{"total":null}}"#, false),
    ] {
        write(&path, text);
        assert!(
            matches!(check(work.path(), spec.clone()).await, Reading::File { json_matches, .. } if json_matches == expected)
        );
    }
}

#[tokio::test]
async fn file_refuses_links_directories_pipes_and_oversized_files() {
    let dir = TempDir::new("check-file");
    let work = dir.path().join("work");
    fs::create_dir(&work).unwrap();
    write(&dir.path().join("outside"), "abc");
    symlink("../outside", work.join("link")).unwrap();
    symlink("..", work.join("parent")).unwrap();
    fs::create_dir(work.join("folder")).unwrap();
    assert!(
        std::process::Command::new("mkfifo")
            .arg(work.join("pipe"))
            .status()
            .unwrap()
            .success()
    );
    File::create(work.join("large"))
        .unwrap()
        .set_len(4 * 1024 * 1024 + 1)
        .unwrap();
    for name in ["link", "parent/outside", "folder", "pipe", "large"] {
        let spec = json!({"file": {"path": name}});
        assert!(
            matches!(check(&work, spec).await, Reading::Unavailable { .. }),
            "{name}"
        );
    }
}

#[tokio::test]
async fn get_reports_the_first_status_and_rejects_a_body_over_the_limit() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = Router::new()
        .route(
            "/limit",
            axum::routing::get(|| async { "x".repeat(64 * 1024) }),
        )
        .route(
            "/start",
            axum::routing::get(|| async {
                (StatusCode::FOUND, [(header::LOCATION, "/large")], "ready")
            }),
        )
        .route(
            "/large",
            axum::routing::get(|| async { "x".repeat(64 * 1024 + 1) }),
        );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let spec = |path: &str, body: &str| {
        json!({"url": {
            "url": format!("http://{address}/{path}"), "status": 200, "body": body
        }})
    };
    assert_eq!(
        check(Path::new("."), spec("limit", "^x+$")).await,
        Reading::Get {
            status: 200,
            body_matches: true
        }
    );
    for (pattern, body_matches) in [("^ready$", true), ("other", false)] {
        assert_eq!(
            check(Path::new("."), spec("start", pattern)).await,
            Reading::Get {
                status: 302,
                body_matches
            }
        );
    }
    assert!(matches!(
        check(Path::new("."), spec("large", "x")).await,
        Reading::Unavailable { .. }
    ));
    server.abort();
}

#[tokio::test]
async fn an_unreachable_url_returns_a_reason_without_the_address() {
    let spec = json!({"url": {"url": "http://127.0.0.1:0/hidden", "status": 200}});
    assert!(
        matches!(check(Path::new("."), spec).await, Reading::Unavailable { reason }
        if !reason.is_empty() && !reason.contains("hidden") && !reason.contains("127.0.0.1"))
    );
}

#[tokio::test]
async fn a_command_reads_neither_the_node_folder_nor_other_processes() {
    let node = TempDir::new("check-sealed");
    let work = node.path().join("tasks/task/work");
    let state = node.path().join("state.json");
    write(&state, r#"{"token":"node-secret"}"#);
    write(&work.join("mine"), "node-secret in work\n");
    script(&work, "probe", "#!/bin/sh\nexec cat \"$1\"\n");
    let kept = [fs::canonicalize(node.path()).unwrap()];
    let read = |path: &str, pattern: &str| json!({"command": {"argv": ["./probe", path], "timeout_secs": 5, "stdout": pattern}});
    let own = check_kept(&work, &kept, read("mine", "node-secret")).await;
    if unsealed() {
        assert!(matches!(own, Reading::Unavailable { .. }));
        return;
    }
    assert_eq!(
        own,
        Reading::Command {
            exit_code: Some(0),
            stdout_matches: true,
        }
    );
    let environ = format!("/proc/{}/environ", std::process::id());
    for (path, pattern) in [
        (state.to_str().unwrap(), "node-secret"),
        (environ.as_str(), "PATH="),
    ] {
        let reading = check_kept(&work, &kept, read(path, pattern)).await;
        assert!(
            matches!(reading, Reading::Command { exit_code: Some(code), stdout_matches: false } if code != 0),
            "{path}: {reading:?}"
        );
    }
}

/// The runtime sits in the private home, as one a version manager installed does (lina#1788).
#[tokio::test]
async fn a_command_starts_an_installed_runtime_by_name_and_reads_nothing_beside_it() {
    let home = TempDir::new("check-runtime");
    let root = fs::canonicalize(home.path()).unwrap();
    let (work, install) = (root.join("work"), root.join("versions/bun"));
    fs::create_dir_all(&work).unwrap();
    fs::create_dir_all(install.join("bin")).unwrap();
    write(&install.join("lib/summary"), "pass 1\n");
    write(&root.join("key"), "home-secret\n");
    script(
        &install.join("bin"),
        "bun",
        "#!/bin/sh\nexec cat \"$(dirname \"$(readlink -f \"$0\")\")/$1\"\n",
    );
    let kept = [root.clone()];
    let run = async |path: &Path, file: &str, pattern: &str| {
        let spec =
            json!({"command": {"argv": ["bun", file], "timeout_secs": 5, "stdout": pattern}});
        let condition = parse_condition(&spec.to_string()).unwrap().unwrap();
        observe(
            &work,
            &kept,
            &Runtimes::on(OsStr::new(""), path.as_os_str(), &kept),
            &condition,
        )
        .await
        .0
    };
    let reading = run(&install.join("bin"), "../lib/summary", "^pass 1").await;
    if unsealed() {
        assert!(matches!(reading, Reading::Unavailable { .. }));
        return;
    }
    assert_eq!(
        reading,
        Reading::Command {
            exit_code: Some(0),
            stdout_matches: true,
        }
    );
    let reading = run(&install.join("bin"), "../../../key", "home-secret").await;
    assert!(
        matches!(reading, Reading::Command { exit_code: Some(code), stdout_matches: false } if code != 0),
        "{reading:?}"
    );
    assert_eq!(
        run(&root.join("absent"), "../lib/summary", "^pass 1").await,
        Reading::Unavailable {
            reason: "the command program is unavailable".into(),
        }
    );
}

#[cfg(target_os = "linux")]
const DENIED_SOCKETS: &str = r#"
import errno, socket, sys
for family in (socket.AF_INET, socket.AF_INET6, socket.AF_UNIX):
    try:
        socket.socket(family)
    except OSError as error:
        assert error.errno == errno.EACCES
    else:
        raise AssertionError(family)
sys.exit(23)
"#;

#[cfg(target_os = "linux")]
async fn assert_listener_check(work: &Path, probe: &str, stdout: &str) {
    use lina_core::goals::check::{Outcome, evaluate};

    // Check the fallback in the same child that reports the setup failure.
    let probe = format!(
        "import socket\ntry:\n    socket.socket().close()\nexcept PermissionError:\n    {}\n{probe}",
        DENIED_SOCKETS.trim().replace('\n', "\n    ")
    );
    let spec = json!({"command": {
        "argv": ["python3", "-c", probe], "timeout_secs": 5, "stdout": stdout
    }});
    let condition = parse_condition(&spec.to_string()).unwrap().unwrap();
    let (reading, failure) = observe(work, &[], &Runtimes::default(), &condition).await;
    let required = std::env::var("LINA_REQUIRE_NETNS").as_deref() == Ok("1");
    if unsealed() {
        assert_eq!(
            reading,
            Reading::Unavailable {
                reason: UNSEALED.into()
            }
        );
        assert_eq!(failure, None);
        assert!(!required, "LINA_REQUIRE_NETNS=1: {UNSEALED}");
        return;
    }
    if let Some(reason) = failure {
        let diagnostic = regex::Regex::new(
            r"^sockets denied: (unshare|lo socket|lo SIOCGIFFLAGS|lo SIOCSIFFLAGS|uid_map|setgroups|gid_map|Landlock bind) failed \(errno [1-9][0-9]*\)$",
        )
        .unwrap();
        assert!(diagnostic.is_match(&reason), "{reason}");
        let expected = format!("the checked command exited with code 23. {reason}");
        let submitted = reading.with_network_failure(Some(reason));
        assert_eq!(
            evaluate(&condition, &Observation::Node(&submitted)),
            Outcome::Failed(expected.clone())
        );
        assert!(!required, "LINA_REQUIRE_NETNS=1: {expected}");
        return;
    }
    assert_eq!(
        reading,
        Reading::Command {
            exit_code: Some(0),
            stdout_matches: true,
        }
    );
}

#[tokio::test]
#[cfg(target_os = "linux")]
async fn a_check_can_exchange_bytes_with_its_own_loopback_servers() {
    let work = TempDir::new("check-loopback");
    let probe = r#"
import socket
for family, address in [(socket.AF_INET, '127.0.0.1'), (socket.AF_INET6, '::1')]:
    with socket.socket(family) as server, socket.socket(family) as client:
        server.bind((address, 0))
        server.listen()
        endpoint = server.getsockname()
        assert endpoint[0] == address and endpoint[1] > 0
        client.connect(endpoint)
        with server.accept()[0] as peer:
            client.sendall(b'question')
            assert peer.recv(8, socket.MSG_WAITALL) == b'question'
            peer.sendall(b'answer')
            assert client.recv(6, socket.MSG_WAITALL) == b'answer'
print('exchanged')
"#;
    assert_listener_check(work.path(), probe, "^exchanged").await;
}

#[tokio::test]
#[cfg(target_os = "linux")]
async fn a_check_cannot_reach_external_addresses_without_a_listener() {
    let work = TempDir::new("check-offline-addresses");
    let probe = r#"
import errno, socket
for family, address in [(socket.AF_INET, '192.0.2.1'), (socket.AF_INET6, '2001:db8::1')]:
    try:
        with socket.socket(family) as client:
            client.connect((address, 443))
    except OSError as error:
        assert error.errno in (errno.EACCES, errno.EPERM, errno.ENETUNREACH)
    else:
        raise AssertionError(address)
print('both denied')
"#;
    let spec = json!({"command": {
        "argv": ["python3", "-c", probe], "timeout_secs": 5, "stdout": "^both denied"
    }});
    assert_eq!(
        check(work.path(), spec).await,
        Reading::Command {
            exit_code: Some(0),
            stdout_matches: true,
        }
    );
}

#[tokio::test]
#[cfg(target_os = "linux")]
async fn a_check_denies_non_loopback_addresses_even_on_a_local_service_port() {
    let work = TempDir::new("check-no-external");
    let probe = r#"
import errno, socket
for family, local, outside in [(socket.AF_INET, '127.0.0.1', '192.0.2.1'),
                               (socket.AF_INET6, '::1', '2001:db8::1')]:
    with socket.socket(family) as server:
        server.bind((local, 0))
        server.listen()
        port = server.getsockname()[1]
        for operation in ('bind', 'connect'):
            with socket.socket(family) as other:
                try:
                    getattr(other, operation)((outside, port))
                except OSError as error:
                    assert error.errno in (errno.EACCES, errno.EPERM, errno.ENETUNREACH)
                else:
                    raise AssertionError(operation)
print('denied')
"#;
    assert_listener_check(work.path(), probe, "^denied").await;
}

#[tokio::test]
#[cfg(target_os = "linux")]
async fn make_writes_in_work_even_when_sockets_are_denied() {
    let work = TempDir::new("check-make");
    write(
        &work.path().join("Makefile"),
        "test:\n\t@echo checked >> check-count\n\t@python3 sockets.py\n\t@echo ok\n",
    );
    write(
        &work.path().join("sockets.py"),
        r#"import errno, socket
try:
    socket.socket().close()
except PermissionError as error:
    assert error.errno == errno.EACCES
    with open('denied', 'w') as marker:
        marker.write('EACCES')
"#,
    );
    let spec = json!({"command": {
        "argv": ["make", "test"],
        "timeout_secs": 12, "stdout": "ok"
    }});
    let condition = parse_condition(&spec.to_string()).unwrap().unwrap();
    let (reading, failure) = observe(work.path(), &[], &Runtimes::default(), &condition).await;
    println!("make: {reading:?}, network: {failure:?}");
    assert_eq!(
        reading,
        Reading::Command {
            exit_code: Some(0),
            stdout_matches: true,
        }
    );
    assert_eq!(
        fs::read_to_string(work.path().join("check-count")).unwrap(),
        "checked\n"
    );
    if failure.is_some() {
        assert_eq!(
            fs::read_to_string(work.path().join("denied")).unwrap(),
            "EACCES"
        );
    } else {
        assert!(!work.path().join("denied").exists());
    }
    if std::env::var("LINA_REQUIRE_NETNS").as_deref() == Ok("1") {
        assert_eq!(failure, None);
    }
}

#[tokio::test]
#[cfg(target_os = "linux")]
async fn refused_unshare_denies_all_sockets_and_explains_the_verdict() {
    use lina_core::goals::check::{Outcome, evaluate};

    let work = TempDir::new("check-denied-unshare");
    let spec = json!({"command": {"argv": ["python3", "-c", DENIED_SOCKETS], "timeout_secs": 5}});
    let condition = parse_condition(&spec.to_string()).unwrap().unwrap();
    refuse_unshare();
    let (reading, failure) = observe(work.path(), &[], &Runtimes::default(), &condition).await;
    let submitted = reading.with_network_failure(failure);
    assert_eq!(
        evaluate(&condition, &Observation::Node(&submitted)),
        Outcome::Failed(
            "the checked command exited with code 23. sockets denied: unshare failed (errno 1)"
                .into()
        )
    );
}

#[cfg(target_os = "linux")]
fn refuse_unshare() {
    // Apply only to this test thread and its children, including on userns-capable CI.
    let filter = [
        libc::sock_filter {
            code: 0x20,
            jt: 0,
            jf: 0,
            k: 0,
        },
        libc::sock_filter {
            code: 0x15,
            jt: 0,
            jf: 1,
            k: libc::SYS_unshare as u32,
        },
        libc::sock_filter {
            code: 0x06,
            jt: 0,
            jf: 0,
            k: libc::SECCOMP_RET_ERRNO | libc::EPERM as u32,
        },
        libc::sock_filter {
            code: 0x06,
            jt: 0,
            jf: 0,
            k: libc::SECCOMP_RET_ALLOW,
        },
    ];
    // SAFETY: no pointers, affects only the calling thread.
    assert_eq!(
        unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) },
        0
    );
    deny(&filter).unwrap();
}

#[tokio::test]
#[cfg(target_os = "linux")]
async fn offline_check_cannot_trace_parent_or_peer() {
    let work = TempDir::new("check-process-isolation");
    let scope = fs::read_to_string("/proc/sys/kernel/yama/ptrace_scope")
        .unwrap_or_else(|error| error.to_string());
    // PID 0 names no tracee. A policy rejection before PID lookup is independent of Yama.
    // SAFETY: the invalid PID cannot name a process and both pointer arguments are null.
    let control = unsafe { libc::syscall(libc::SYS_ptrace, libc::PTRACE_ATTACH, 0, 0, 0) };
    let errno = std::io::Error::last_os_error().raw_os_error();
    println!(
        "ptrace_scope={} outside PID 0 errno={errno:?}",
        scope.trim()
    );
    assert_eq!(control, -1);
    let mut peer = Command::new("cat")
        .stdin(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let probe = r#"
import os, sys
sys.stderr = open('diagnostic', 'w')
import ctypes
lib = ctypes.CDLL(None, use_errno=True)
assert os.getppid() == int(sys.argv[1])
with open('results', 'w') as out:
    for pid in (os.getppid(), int(sys.argv[2]), 0):
        ctypes.set_errno(0)
        result = lib.ptrace(16, pid, None, None)
        print(result, ctypes.get_errno(), file=out, flush=True)
        assert result == -1
    for operation in (lib.process_vm_readv, lib.process_vm_writev):
        ctypes.set_errno(0)
        result = operation(0, None, 0, None, 0, 0)
        print(result, ctypes.get_errno(), file=out, flush=True)
"#;
    let spec = json!({"command": {
        "argv": ["python3", "-c", probe, std::process::id().to_string(), peer.id().unwrap().to_string()],
        "timeout_secs": 5
    }});
    let condition = parse_condition(&spec.to_string()).unwrap().unwrap();
    refuse_unshare();
    let (reading, failure) = observe(work.path(), &[], &Runtimes::default(), &condition).await;
    assert!(peer.try_wait().unwrap().is_none());
    peer.kill().await.unwrap();
    let results = fs::read_to_string(work.path().join("results"));
    println!("parent, peer, PID 0, VM read, VM write (return, errno): {results:?}");
    println!(
        "probe: {:?}",
        fs::read_to_string(work.path().join("diagnostic"))
    );
    assert_eq!(
        failure.as_deref(),
        Some("sockets denied: unshare failed (errno 1)")
    );
    assert_eq!(
        reading,
        Reading::Command {
            exit_code: Some(0),
            stdout_matches: true,
        }
    );
    assert_eq!(results.unwrap(), "-1 1\n".repeat(5));
}

#[tokio::test]
async fn a_command_cannot_open_a_connection() {
    let work = TempDir::new("check-offline");
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port().to_string();
    script(
        work.path(),
        "probe",
        "#!/bin/bash\nexec 3<>\"/dev/tcp/127.0.0.1/$1\" && echo connected\n",
    );
    let outside = std::process::Command::new(work.path().join("probe"))
        .arg(&port)
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&outside.stdout), "connected\n");
    drop(listener.accept().await.unwrap());
    let spec =
        json!({"command": {"argv": ["./probe", port], "timeout_secs": 5, "stdout": "connected"}});
    let reading = check(work.path(), spec).await;
    if unsealed() {
        assert!(matches!(reading, Reading::Unavailable { .. }));
        return;
    }
    assert!(
        matches!(reading, Reading::Command { exit_code: Some(code), stdout_matches: false } if code != 0),
        "{reading:?}"
    );
    assert!(
        timeout(Duration::from_millis(200), listener.accept())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn a_command_writes_temporary_files_in_its_own_folder_removed_afterwards() {
    let work = TempDir::new("check-temp");
    // macOS mktemp without a template ignores TMPDIR for the user's shared temp folder, which the sandbox blocks.
    script(
        work.path(),
        "probe",
        "#!/bin/sh\nmktemp \"$TMPDIR/probe.XXXXXX\" > made\n",
    );
    let reading = check(
        work.path(),
        json!({"command": {"argv": ["./probe"], "timeout_secs": 5}}),
    )
    .await;
    if unsealed() {
        assert!(matches!(reading, Reading::Unavailable { .. }));
        return;
    }
    assert_eq!(
        reading,
        Reading::Command {
            exit_code: Some(0),
            stdout_matches: true,
        }
    );
    let made = fs::read_to_string(work.path().join("made")).unwrap();
    let made = Path::new(made.trim());
    assert!(
        made.is_absolute() && !made.starts_with(work.path()),
        "{made:?}"
    );
    assert!(
        !made.exists() && !made.parent().unwrap().exists(),
        "{made:?}"
    );
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_node_folder_the_command_could_read_refuses_the_command() {
    let work = TempDir::new("check-kept");
    write(&work.path().join("input"), "x\n");
    let spec = json!({"command": {"argv": ["grep", "x", "input"], "timeout_secs": 5}});
    assert!(matches!(
        check_kept(work.path(), &[PathBuf::from("/etc")], spec).await,
        Reading::Unavailable { .. }
    ));
}
