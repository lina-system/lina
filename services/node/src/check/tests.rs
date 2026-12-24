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
    observe(work, kept, &Runtimes::default(), &condition, &Target::Host)
        .await
        .0
}

fn unsealed() -> bool {
    cfg!(target_os = "linux") && !lina_core::wire::landlock::available()
}

#[tokio::test]
async fn a_check_looks_in_no_folder_a_linked_task_folder_leads_to() {
    let temp = crate::test_support::TempDir::new("check-link");
    let (task, other) = (temp.path().join("tasks/one"), temp.path().join("other"));
    crate::test_support::write(&task.join("work/result"), "own");
    crate::test_support::write(&other.join("work/result"), "other");
    let read = || file(&task.join("work"), Path::new("result"));
    let work = task.join("work");
    let run = || {
        check(
            &work,
            json!({"command": {"argv": ["grep", "-q", ".", "result"], "timeout_secs": 5}}),
        )
    };
    assert_eq!(read(), Ok(Some(b"own".to_vec())));
    if !unsealed() {
        assert!(matches!(
            run().await,
            Reading::Command {
                exit_code: Some(0),
                ..
            }
        ));
    }
    fs::remove_dir_all(&task).unwrap();
    std::os::unix::fs::symlink(&other, &task).unwrap();
    assert!(
        matches!(run().await, Reading::Unavailable { .. }),
        "the check ran where the link leads"
    );
    assert!(read().is_err(), "the check read what the link leads to");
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
    // macOS hides the library from system programs such as printenv.
    let loopback = if cfg!(target_os = "macos") {
        "LINA_LOOPBACK_PORTS=[0-9]+(,[0-9]+)*\n"
    } else {
        ""
    };
    let env = json!({"command": {
        "argv": ["printenv"], "timeout_secs": 5,
        "stdout": format!("^{loopback}PATH=/usr/bin:/bin\nTMPDIR=/[^\n]+\n$")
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
    let port = listener.local_addr().unwrap().port();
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
            "url": format!("http://page.lina.test:{port}/{path}"), "status": 200, "body": body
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
    let spec = json!({"url": {"url": "http://page.lina.test:0/hidden", "status": 200}});
    assert!(
        matches!(check(Path::new("."), spec).await, Reading::Unavailable { reason }
        if reason.contains("reached") && !reason.contains("hidden") && !reason.contains("lina.test"))
    );
}

#[tokio::test]
async fn a_page_served_inside_the_nodes_network_is_not_read() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let app = Router::new().route("/hidden", axum::routing::get(|| async { "inside" }));
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    for host in ["127.0.0.1", "localhost", "[::ffff:127.0.0.1]"] {
        let spec = json!({"url": {
            "url": format!("http://{host}:{port}/hidden"), "status": 200, "body": "inside"
        }});
        let reading = check(Path::new("."), spec).await;
        assert!(
            matches!(&reading, Reading::Unavailable { reason }
            if reason.contains("private or local") && !reason.contains(host)),
            "{host}: {reading:?}"
        );
    }
    server.abort();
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
            &Target::Host,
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
    let (reading, failure) =
        observe(work, &[], &Runtimes::default(), &condition, &Target::Host).await;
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
            r"^sockets denied: (the node could not create the check's private user and network namespace: (unshare|lo socket|lo SIOCGIFFLAGS|lo SIOCSIFFLAGS|uid_map|setgroups|gid_map)|Landlock bind) failed \(errno [1-9][0-9]*\)$",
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
    let (reading, failure) = observe(
        work.path(),
        &[],
        &Runtimes::default(),
        &condition,
        &Target::Host,
    )
    .await;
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
    let (reading, failure) = observe(
        work.path(),
        &[],
        &Runtimes::default(),
        &condition,
        &Target::Host,
    )
    .await;
    let submitted = reading.with_network_failure(failure);
    assert_eq!(
        evaluate(&condition, &Observation::Node(&submitted)),
        Outcome::Failed(
            "the checked command exited with code 23. sockets denied: the node could not create the check's private user and network namespace: unshare failed (errno 1)"
                .into()
        )
    );
}

/// The start and probe reports are only true when they match what a check meets on the same machine.
#[tokio::test]
#[cfg(target_os = "linux")]
async fn the_node_reports_a_private_network_exactly_when_a_check_gets_one() {
    let work = TempDir::new("check-network-ready");
    let spec = json!({"command": {"argv": ["ls"], "timeout_secs": 5}});
    let condition = parse_condition(&spec.to_string()).unwrap().unwrap();
    let (reading, failure) = observe(
        work.path(),
        &[],
        &Runtimes::default(),
        &condition,
        &Target::Host,
    )
    .await;
    let ready = network_ready().await;
    match failure {
        Some(reason) => assert!(ready.unwrap_err().starts_with(&reason)),
        None if unsealed() => assert!(matches!(reading, Reading::Unavailable { .. })),
        None => assert_eq!(ready, Ok(())),
    }
}

#[test]
#[cfg(target_os = "linux")]
fn the_path_is_blamed_only_for_the_step_apparmor_refuses() {
    let advice = |step: &str, exe: &str| {
        let reason = format!("{step} failed (errno 1)");
        let full = with_advice(reason.clone(), Path::new(exe));
        full.strip_prefix(&reason).unwrap().to_owned()
    };
    let elsewhere = advice("lo SIOCSIFFLAGS", "/home/a/lina-node");
    assert!(elsewhere.contains("/home/a/lina-node"), "{elsewhere}");
    assert!(elsewhere.contains("install-node.sh"), "{elsewhere}");
    let replaced = advice("lo SIOCSIFFLAGS", "/usr/local/bin/lina-node (deleted)");
    assert!(replaced.contains("restart"), "{replaced}");
    assert!(!replaced.contains("install-node.sh"), "{replaced}");
    // A container's policy refuses `unshare`, wherever the node runs from.
    assert_eq!(advice("unshare", "/home/a/lina-node"), "");
    assert_eq!(advice("lo SIOCSIFFLAGS", "/usr/local/bin/lina-node"), "");
}

#[cfg(target_os = "linux")]
pub(crate) fn refuse_unshare() {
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
import ctypes, os, sys
lib = ctypes.CDLL(None, use_errno=True)
assert os.getppid() == int(sys.argv[1])
with open('results', 'w') as out:
    for pid in (os.getppid(), int(sys.argv[2]), 0):
        ctypes.set_errno(0)
        result = lib.ptrace(16, pid, None, None)  # PTRACE_ATTACH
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
    let (reading, failure) = observe(
        work.path(),
        &[],
        &Runtimes::default(),
        &condition,
        &Target::Host,
    )
    .await;
    assert!(peer.try_wait().unwrap().is_none());
    peer.kill().await.unwrap();
    let results = fs::read_to_string(work.path().join("results"));
    println!("parent, peer, PID 0, VM read, VM write (return, errno): {results:?}");
    assert_eq!(
        failure.as_deref(),
        Some(
            "sockets denied: the node could not create the check's private user and network namespace: unshare failed (errno 1)"
        )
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

#[test]
fn the_macos_profile_opens_tcp_on_the_leased_loopback_ports_only() {
    let (work, temp) = (Path::new("/work"), Path::new("/temp"));
    let network = |ports: &[u16]| -> Vec<String> {
        let text = profile(work, temp, &[], &[], ports).unwrap();
        let rules = text.lines().filter(|rule| rule.contains("network"));
        rules.map(str::to_owned).collect()
    };
    assert_eq!(network(&[]), ["(deny network*)"]);
    assert_eq!(
        network(&[40001, 40002]),
        [
            "(deny network*)",
            "(allow network-bind (local tcp \"localhost:40001\"))",
            "(allow network-inbound (local tcp \"localhost:40001\"))",
            "(allow network-outbound (remote tcp \"localhost:40001\"))",
            "(allow network-bind (local tcp \"localhost:40002\"))",
            "(allow network-inbound (local tcp \"localhost:40002\"))",
            "(allow network-outbound (remote tcp \"localhost:40002\"))",
        ]
    );
}

/// The profile tells the check's listeners from the host's by port alone, so no host listener may take a leased one.
#[tokio::test]
async fn a_leased_port_is_free_when_taken_and_refused_to_a_later_host_listener() {
    use std::io::ErrorKind;
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};
    use tokio::net::TcpSocket;

    let lease = loopback::Lease::new().unwrap();
    let other = loopback::Lease::new().unwrap().ports();
    for port in lease.ports() {
        assert!(!other.contains(&port));
        let at = |ip: IpAddr| SocketAddr::from((ip, port));
        for ip in [Ipv4Addr::LOCALHOST.into(), Ipv6Addr::LOCALHOST.into()] {
            // macOS drops a connection to a bound socket that does not listen.
            let unanswered = if cfg!(target_os = "macos") {
                ErrorKind::TimedOut
            } else {
                ErrorKind::ConnectionRefused
            };
            let error =
                TcpStream::connect_timeout(&at(ip), Duration::from_millis(100)).unwrap_err();
            assert_eq!(error.kind(), unanswered, "{ip}");
            let socket = if ip.is_ipv4() {
                TcpSocket::new_v4()
            } else {
                TcpSocket::new_v6()
            };
            let error = socket.unwrap().bind(at(ip)).unwrap_err();
            assert_eq!(error.kind(), ErrorKind::AddrInUse, "{ip}");
        }
        // The standard library sets SO_REUSEADDR, as most servers do.
        for ip in [Ipv4Addr::UNSPECIFIED.into(), Ipv6Addr::UNSPECIFIED.into()] {
            let error = std::net::TcpListener::bind(at(ip)).unwrap_err();
            assert_eq!(error.kind(), ErrorKind::AddrInUse, "{ip}");
        }
    }
}

#[test]
fn the_loopback_library_goes_to_no_system_program() {
    let dir = TempDir::new("check-system-program");
    let starts = |name: &str| loopback::starts_system_program(dir.path(), Path::new(name));
    let named = |name: &str, body: &str| {
        script(dir.path(), name, body);
        // The command names it from its own folder, not from the node's.
        starts(&format!("./{name}"))
    };
    assert!(starts("/bin/sh"));
    assert!(named("shell", "#!/bin/sh\nexit\n"));
    assert!(named("spaced", "#! /usr/bin/env node\n"));
    assert!(!named("own", "#!/usr/local/bin/node\n"));
    assert!(!named("binary", "\u{7f}ELF"));
    symlink("/bin/sh", dir.path().join("linked")).unwrap();
    assert!(starts("linked"));

    let pipe = dir.path().join("pipe");
    let made = std::process::Command::new("mkfifo").arg(&pipe).status();
    assert!(made.unwrap().success());
    let (tell, told) = std::sync::mpsc::channel();
    std::thread::spawn(move || tell.send(loopback::starts_system_program(Path::new("/"), &pipe)));
    let answer = told.recv_timeout(Duration::from_secs(10));
    assert_eq!(answer, Ok(false), "a named pipe must not block the node");
}

/// Runs `script` in a check with the machine's Node. `own` proves that the check reaches a listener it started, so a
/// refusal is never the check having no sockets at all. `reach` returns how a connection ended.
#[cfg(target_os = "macos")]
async fn probe(work: &Path, script: &str, args: &[String]) -> Reading {
    const HELPERS: &str = r#"
import assert from 'node:assert/strict';
import { once } from 'node:events';
import net from 'node:net';
const args = process.argv.slice(1);
async function own(host) {
  const server = net.createServer((peer) => peer.on('data', (data) => peer.end(`answer to ${data}`)));
  server.listen(0, host);
  await once(server, 'listening');
  const { address, port } = server.address();
  assert.equal(address, host);
  const client = net.connect(port, host);
  client.write('question');
  let text = '';
  for await (const data of client) text += data;
  assert.equal(text, 'answer to question');
  return server;
}
const reach = (target) => new Promise((done) => {
  const client = net.connect(target);
  client.setTimeout(1000, () => { client.destroy(); done('no answer'); });
  client.on('connect', () => { client.destroy(); done('connected'); });
  client.on('error', (error) => done(error.code));
});
"#;
    let mut argv = vec![
        "node".to_owned(),
        "--input-type=module".into(),
        "-e".into(),
        format!("{HELPERS}{script}\nconsole.log('proved');"),
    ];
    argv.extend_from_slice(args);
    node_check(
        work,
        json!({"command": {"argv": argv, "timeout_secs": 20, "stdout": "^proved\n$"}}),
    )
    .await
}

#[cfg(target_os = "macos")]
async fn node_check(work: &Path, spec: Value) -> Reading {
    let condition = parse_condition(&spec.to_string()).unwrap().unwrap();
    let installed = Runtimes::installed(&[]);
    observe(work, &[], &installed, &condition, &Target::Host)
        .await
        .0
}

#[cfg(target_os = "macos")]
const PROVED: Reading = Reading::Command {
    exit_code: Some(0),
    stdout_matches: true,
};

#[tokio::test]
#[cfg(target_os = "macos")]
async fn a_macos_check_reaches_the_loopback_listeners_it_started() {
    let work = TempDir::new("check-loopback");
    let script = r#"
const servers = [await own('127.0.0.1'), await own('::1'), await own('127.0.0.1')];
const ports = servers.map((server) => server.address().port);
// A port is taken per address: the listener on ::1 may have the number of one on 127.0.0.1.
assert.notEqual(ports[0], ports[2]);
servers[0].close();
await once(servers[0], 'close');
// macOS drops the connection: its own timeout can come before the one in reach().
assert.match(await reach({ host: '127.0.0.1', port: ports[0] }), /^(no answer|ETIMEDOUT)$/);
(await own('127.0.0.1')).close();
servers[1].close();
servers[2].close();
"#;
    assert_eq!(probe(work.path(), script, &[]).await, PROVED);
}

#[tokio::test]
#[cfg(target_os = "macos")]
async fn a_macos_check_with_its_own_listener_reaches_no_host_listener() {
    let work = TempDir::new("check-foreign");
    let hosts = ["127.0.0.1", "::1"].map(|host| {
        let listener = std::net::TcpListener::bind((host, 0)).unwrap();
        (host, listener)
    });
    let args: Vec<_> = hosts
        .iter()
        .flat_map(|(host, listener)| {
            let port = listener.local_addr().unwrap().port();
            // The same port on the host, so the refusal below is the sandbox's.
            drop(std::net::TcpStream::connect((*host, port)).unwrap());
            drop(listener.accept().unwrap());
            // Only now: right after a connect, a non-blocking accept can still find nothing on macOS.
            listener.set_nonblocking(true).unwrap();
            [(*host).to_owned(), port.to_string()]
        })
        .collect();
    let script = r#"
const server = await own('127.0.0.1');
for (let i = 0; i < args.length; i += 2) {
  assert.equal(await reach({ host: args[i], port: Number(args[i + 1]) }), 'EPERM', args[i]);
}
server.close();
"#;
    assert_eq!(probe(work.path(), script, &args).await, PROVED);
    for (host, listener) in &hosts {
        let error = listener.accept().unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::WouldBlock, "{host}");
    }
}

#[tokio::test]
#[cfg(target_os = "macos")]
async fn a_macos_check_with_its_own_listener_reaches_no_unix_service() {
    let work = TempDir::new("check-unix");
    // A socket path holds at most 103 bytes, which the user's temp folder can use up.
    let service = PathBuf::from(format!("/tmp/{}", uuid::Uuid::new_v4()));
    let listener = std::os::unix::net::UnixListener::bind(&service).unwrap();
    listener.set_nonblocking(true).unwrap();
    let script = r#"
const server = await own('127.0.0.1');
assert.equal(await reach({ path: args[0] }), 'EPERM');
server.close();
"#;
    let args = [service.to_str().unwrap().to_owned()];
    let reading = probe(work.path(), script, &args).await;
    fs::remove_file(&service).unwrap();
    assert_eq!(reading, PROVED);
    let error = listener.accept().unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::WouldBlock);
}

#[tokio::test]
#[cfg(target_os = "macos")]
async fn a_macos_check_with_its_own_listener_reaches_no_outside_address() {
    let work = TempDir::new("check-outside");
    let script = r#"
const server = await own('127.0.0.1');
for (const host of ['192.0.2.1', '2001:db8::1']) {
  for (const port of [443, server.address().port]) {
    assert.equal(await reach({ host, port }), 'EPERM', `${host} ${port}`);
  }
}
server.close();
"#;
    assert_eq!(probe(work.path(), script, &[]).await, PROVED);
}

#[tokio::test]
#[cfg(target_os = "macos")]
async fn the_sourcechk_listener_test_passes_through_a_macos_check() {
    let work = TempDir::new("check-sourcechk");
    let scripts =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../toolbox/skills/sourcechk/scripts");
    for name in ["check.mjs", "check.test.mjs"] {
        fs::copy(scripts.join(name), work.path().join(name)).unwrap();
    }
    let spec = json!({"command": {
        "argv": ["node", "--test", "--test-reporter=tap",
            "--test-name-pattern=it has no approved read path", "check.test.mjs"],
        "timeout_secs": 60, "stdout": "\n# pass 1\n"
    }});
    assert_eq!(node_check(work.path(), spec).await, PROVED);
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

fn fake_check_runtime(dir: &Path, node_root: &Path, run: uuid::Uuid) -> PathBuf {
    let state = dir.join("state");
    let image_bin = dir.join("image-bin");
    fs::create_dir_all(&state).unwrap();
    fs::create_dir_all(&image_bin).unwrap();
    let ledger = node_root.join("ledger.jsonl");
    let log = dir.join("rt.log");
    let body = format!(
        r#"#!/bin/sh
set -eu
STATE="{state}"
LOG="{log}"
LEDGER="{ledger}"
IMAGE_BIN="{image_bin}"
for arg in "$@"; do
  if [ "$arg" = "--help" ]; then
    echo "  --label list"
    exit 0
  fi
done
if [ "${{1:-}}" = "image" ] && [ "${{2:-}}" = "inspect" ]; then
  printf 'sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb\n{{}}\n'
  exit 0
fi
if [ "${{1:-}}" = "volume" ] && [ "${{2:-}}" = "inspect" ]; then
  printf '{run}\n'
  exit 0
fi
printf '%s\n' "$*" >> "$LOG"
cmd="${{1:-}}"
shift || true
case "$cmd" in
  create)
    test -s "$LEDGER"
    name=""
    workdir=""
    env_file="$STATE/.env.$$"
    : > "$env_file"
    while [ $# -gt 0 ]; do
      case "$1" in
        --name) name="$2"; shift 2 ;;
        --workdir) workdir="$2"; shift 2 ;;
        -e) printf '%s\n' "$2" >> "$env_file"; shift 2 ;;
        --label|--memory|--cpus|--cpu-shares|--user|--network|--cap-drop|--security-opt|--mount) shift 2 ;;
        --pull=*|--init|--interactive|-i) shift ;;
        *) shift; break ;;
      esac
    done
    printf '%s\n' "$workdir" > "$STATE/$name.workdir"
    mv "$env_file" "$STATE/$name.env"
    : > "$STATE/$name.cmd"
    for arg in "$@"; do
      printf '%s\n' "$arg" >> "$STATE/$name.cmd"
    done
    ;;
  start)
    name=""
    for arg in "$@"; do
      case "$arg" in
        -*) ;;
        *) name="$arg" ;;
      esac
    done
    if [ -f "$STATE/fail_start" ]; then
      exit "$(cat "$STATE/fail_start")"
    fi
    workdir=$(cat "$STATE/$name.workdir")
    if [ -d "$workdir" ]; then cd "$workdir"; fi
    while IFS= read -r kv; do
      [ -n "$kv" ] || continue
      export "$kv"
    done < "$STATE/$name.env"
    PATH="$IMAGE_BIN:$PATH"
    export PATH
    set --
    while IFS= read -r arg; do
      set -- "$@" "$arg"
    done < "$STATE/$name.cmd"
    rc=0
    "$@" &
    pid=$!
    printf '%s\n' "$pid" > "$STATE/$name.pid"
    wait "$pid" || rc=$?
    printf '%s\n' "$rc" > "$STATE/$name.exit"
    exit "$rc"
    ;;
  inspect)
    name=""
    for arg in "$@"; do name="$arg"; done
    if [ -f "$STATE/inspect_fail" ]; then
      exit 1
    fi
    if [ -f "$STATE/inspect_override" ]; then
      cat "$STATE/inspect_override"
      exit 0
    fi
    rc=$(cat "$STATE/$name.exit")
    printf 'exited\t%s\t\n' "$rc"
    ;;
  rm)
    [ "${{1:-}}" = "-f" ] && shift
    name="$1"
    if [ -f "$STATE/rm_delay" ]; then
      sleep "$(cat "$STATE/rm_delay")"
    fi
    if [ -f "$STATE/$name.pid" ]; then
      pid=$(cat "$STATE/$name.pid")
      kill -9 "$pid" 2>/dev/null || true
    fi
    printf 'removed %s\n' "$name" >> "$STATE/removed"
    rm -f "$STATE/$name.workdir" "$STATE/$name.env" "$STATE/$name.cmd" "$STATE/$name.pid" "$STATE/$name.exit"
    ;;
esac
"#,
        state = state.display(),
        log = log.display(),
        ledger = ledger.display(),
        image_bin = image_bin.display(),
        run = run,
    );
    let bin = dir.join("fake-rt");
    script(dir, "fake-rt", &body);
    bin
}

fn container_target(
    node_root: &Path,
    runtime: PathBuf,
    image: &str,
    owner: Owner,
    volume: Option<String>,
) -> Target {
    Target::Container(Box::new(ContainerTarget {
        node_root: node_root.to_path_buf(),
        config: ContainerConfig {
            image: image.to_owned(),
            runtime: Some(runtime),
            memory_mib: 512,
            cpus: 1.0,
        },
        owner,
        volume,
        reservation: None,
    }))
}

async fn check_with(work: &Path, target: &Target, spec: Value) -> Reading {
    let condition = parse_condition(&spec.to_string()).unwrap().unwrap();
    observe(work, &[], &Runtimes::default(), &condition, target)
        .await
        .0
}

#[tokio::test]
async fn container_command_runs_in_the_pinned_image_with_check_limits() {
    let root = TempDir::new("check-container");
    let node_root = root.path().join("node");
    let work = node_root.join("tasks/task/work");
    fs::create_dir_all(&work).unwrap();
    write(&node_root.join("state.json"), r#"{"token":"secret"}"#);
    let run = uuid::Uuid::new_v4();
    let goal = uuid::Uuid::new_v4();
    let near_expiry = slot::unix_now() + 1;
    let owner = Owner::new(run, Some(goal), near_expiry).unwrap();
    let rt = fake_check_runtime(root.path(), &node_root, run);
    script(
        &root.path().join("image-bin"),
        "cargo",
        "#!/bin/sh\nset -eu\nprintf '%s' \"$TMPDIR\" > check-tmp\nprintf '%s' \"$HOME\" > check-home\nprintf 'test result: ok'\n",
    );
    script(&work, "fail-second", "#!/bin/sh\ntouch second\nexit 2\n");
    let target = container_target(
        &node_root,
        rt,
        "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        owner,
        None,
    );
    let spec = json!({"command": {
        "argv": ["cargo", "test"],
        "then": [["./fail-second"], ["touch", "third"]],
        "timeout_secs": 10,
        "stdout": "test result: ok"
    }});
    let reading = check_with(&work, &target, spec).await;
    assert_eq!(
        reading,
        Reading::Command {
            exit_code: Some(2),
            stdout_matches: true,
        }
    );
    assert!(work.join("second").exists());
    assert!(!work.join("third").exists());

    let tmp_path = PathBuf::from(fs::read_to_string(work.join("check-tmp")).unwrap());
    let home_path = PathBuf::from(fs::read_to_string(work.join("check-home")).unwrap());
    assert!(!tmp_path.exists() && !home_path.exists());
    assert_eq!(tmp_path.parent(), home_path.parent());

    let rt_log = fs::read_to_string(root.path().join("rt.log")).unwrap();
    let creates: Vec<_> = rt_log
        .lines()
        .filter(|l| l.starts_with("create "))
        .collect();
    assert_eq!(creates.len(), 2, "{rt_log}");
    let first = creates[0];
    for expected in [
        format!("--label lina.run={run}"),
        format!("--label lina.goal={goal}"),
        format!(
            "--label lina.node={}",
            crate::owner::node_id_for_folder(&node_root)
        ),
        "--network none".to_owned(),
        "--cap-drop ALL".to_owned(),
        "--security-opt no-new-privileges".to_owned(),
        "--pull=never".to_owned(),
        "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_owned(),
    ] {
        assert!(
            first.contains(&expected),
            "missing `{expected}` in `{first}`"
        );
    }
    assert!(!first.contains("-e PATH="), "{first}");
    assert!(!first.contains("state.json"), "{first}");
    let expires: i64 = first
        .split("--label lina.expires=")
        .nth(1)
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap()
        .parse()
        .unwrap();
    assert!(
        expires >= near_expiry + 150,
        "expires={expires} near_expiry={near_expiry}"
    );

    let removed = fs::read_to_string(root.path().join("state/removed")).unwrap();
    assert_eq!(removed.lines().count(), 2, "{removed}");

    let missing = json!({"command": {"argv": ["missing-tool"], "timeout_secs": 5}});
    assert_eq!(
        check_with(&work, &target, missing).await,
        Reading::Unavailable {
            reason: "the command program is unavailable".into(),
        }
    );
}

#[tokio::test]
async fn container_command_mounts_warm_cache_volume_when_the_run_used_one() {
    let root = TempDir::new("check-container-warm");
    let node_root = root.path().join("node");
    let work = node_root.join("tasks/task/work");
    fs::create_dir_all(&work).unwrap();
    let run = uuid::Uuid::new_v4();
    let goal = uuid::Uuid::new_v4();
    let owner = Owner::new(run, Some(goal), slot::unix_now() + 300).unwrap();
    let rt = fake_check_runtime(root.path(), &node_root, run);
    let target = container_target(
        &node_root,
        rt,
        "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        owner,
        Some("lina-warm-test".into()),
    );
    let spec = json!({"command": {
        "argv": ["printenv", "CARGO_HOME"],
        "timeout_secs": 5,
        "stdout": "^/lina-cache/cargo\n$"
    }});
    assert_eq!(
        check_with(&work, &target, spec).await,
        Reading::Command {
            exit_code: Some(0),
            stdout_matches: true,
        }
    );
    let rt_log = fs::read_to_string(root.path().join("rt.log")).unwrap();
    let create = rt_log.lines().find(|l| l.starts_with("create ")).unwrap();
    for expected in [
        "--mount type=volume,source=lina-warm-test,target=/lina-cache,volume-nocopy",
        "--workdir /lina-work",
        "target=/lina-work",
        "-e CARGO_HOME=/lina-cache/cargo",
        "-e CARGO_TARGET_DIR=/lina-cache/target",
    ] {
        assert!(
            create.contains(expected),
            "missing `{expected}` in `{create}`"
        );
    }
}

#[tokio::test]
async fn container_command_refuses_symlinks_unavailable_target_timeout_and_excess_output() {
    let root = TempDir::new("check-container-limits");
    let node_root = root.path().join("node");
    let work = node_root.join("tasks/task/work");
    let linked = node_root.join("tasks/task/linked");
    fs::create_dir_all(&work).unwrap();
    symlink(&work, &linked).unwrap();
    let run = uuid::Uuid::new_v4();
    let goal = uuid::Uuid::new_v4();
    let owner = Owner::new(run, Some(goal), slot::unix_now() + 300).unwrap();
    let rt = fake_check_runtime(root.path(), &node_root, run);
    let target = container_target(
        &node_root,
        rt,
        "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        owner,
        None,
    );
    assert!(matches!(
        check_with(
            &linked,
            &target,
            json!({"command": {"argv": ["touch", "never"], "timeout_secs": 5}})
        )
        .await,
        Reading::Unavailable { .. }
    ));
    assert!(!root.path().join("rt.log").exists());

    assert_eq!(
        check_with(
            &work,
            &Target::ContainerUnavailable,
            json!({"command": {"argv": ["echo", "ok"], "timeout_secs": 5, "stdout": "ok"}})
        )
        .await,
        Reading::Unavailable {
            reason: "the run's container image is unavailable".into(),
        }
    );

    let excess = check_with(
        &work,
        &target,
        json!({"command": {"argv": ["head", "-c", "65537", "/dev/zero"], "timeout_secs": 5}}),
    )
    .await;
    assert_eq!(
        excess,
        Reading::Unavailable {
            reason: "the command output exceeded 64 KiB".into(),
        }
    );
    write(&root.path().join("state/rm_delay"), "2\n");
    let started = Instant::now();
    let timed_out = check_with(
        &work,
        &target,
        json!({"command": {"argv": ["sleep", "10"], "timeout_secs": 1}}),
    )
    .await;
    assert_eq!(
        timed_out,
        Reading::Unavailable {
            reason: "the command timed out".into(),
        }
    );
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "timeout cleanup blocked worker thread: {:?}",
        started.elapsed()
    );
    let removed_path = root.path().join("state/removed");
    timeout(Duration::from_secs(5), async {
        while fs::read_to_string(&removed_path)
            .map(|s| s.lines().count())
            .unwrap_or(0)
            < 2
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("timed-out container check must be removed off the worker thread");
}

#[tokio::test]
async fn container_command_preserves_reservation_and_distinguishes_startup_failures() {
    use lina_core::goals::contract::sizing::capacity::Reservation;

    let root = TempDir::new("check-container-res-and-start");
    let node_root = root.path().join("node");
    let work = node_root.join("tasks/task/work");
    fs::create_dir_all(&work).unwrap();
    let run = uuid::Uuid::new_v4();
    let goal = uuid::Uuid::new_v4();
    let owner = Owner::new(run, Some(goal), slot::unix_now() + 300).unwrap();
    let rt = fake_check_runtime(root.path(), &node_root, run);
    let target = Target::Container(Box::new(ContainerTarget {
        node_root: node_root.clone(),
        config: ContainerConfig {
            image: "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
                .to_owned(),
            runtime: Some(rt),
            memory_mib: 512,
            cpus: 1.0,
        },
        owner,
        volume: None,
        reservation: Some(Reservation {
            memory_mib: 4096,
            parallelism: 3.0,
            limit_mib: 6144,
            disk_mib: 10240,
        }),
    }));
    let spec = json!({"command": {"argv": ["printenv", "HOME"], "timeout_secs": 5}});
    assert!(matches!(
        check_with(&work, &target, spec.clone()).await,
        Reading::Command {
            exit_code: Some(0),
            ..
        }
    ));
    let rt_log = fs::read_to_string(root.path().join("rt.log")).unwrap();
    let create = rt_log.lines().find(|l| l.starts_with("create ")).unwrap();
    assert!(create.contains("--memory 6144m"), "{create}");
    assert!(create.contains("--cpu-shares 3072"), "{create}");
    assert!(!create.contains("--cpus "), "{create}");

    let state = root.path().join("state");
    write(&state.join("fail_start"), "1\n");
    write(&state.join("inspect_override"), "created\t0\toci error\n");
    assert_eq!(
        check_with(&work, &target, spec.clone()).await,
        Reading::Unavailable {
            reason: "the command container could not start".into(),
        }
    );
    fs::remove_file(state.join("inspect_override")).unwrap();
    write(&state.join("inspect_fail"), "1\n");
    assert_eq!(
        check_with(&work, &target, spec).await,
        Reading::Unavailable {
            reason: "the command container status was unavailable".into(),
        }
    );
    let removed = fs::read_to_string(state.join("removed")).unwrap();
    assert_eq!(removed.lines().count(), 3, "{removed}");
}

#[tokio::test]
async fn all_check_submits_each_slot_and_resumes_from_saved_file_observation() {
    use std::sync::{Arc, Mutex};

    let root = TempDir::new("check-all");
    let task = uuid::Uuid::new_v4();
    let run = uuid::Uuid::new_v4();
    let folder = Folder::open(root.path(), task).unwrap();
    fs::create_dir_all(&folder.work).unwrap();
    write(&folder.work.join("report.json"), r#"{"ready":true}"#);

    let status_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let status_port = status_listener.local_addr().unwrap().port();
    let status_app = Router::new().route("/status", axum::routing::get(|| async { "ready" }));
    let status_server =
        tokio::spawn(async move { axum::serve(status_listener, status_app).await.unwrap() });

    let received = Arc::new(Mutex::new(Vec::<Submission>::new()));
    let seen = Arc::clone(&received);
    let core_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let core_addr = core_listener.local_addr().unwrap();
    let core_app = Router::new().route(
        "/api/lina/node/runs/{run}/check",
        axum::routing::post(move |axum::Json(sub): axum::Json<Submission>| {
            let seen = Arc::clone(&seen);
            async move {
                seen.lock().unwrap().push(sub);
                StatusCode::NO_CONTENT
            }
        }),
    );
    let core_server =
        tokio::spawn(async move { axum::serve(core_listener, core_app).await.unwrap() });
    let core = Core::new(&format!("http://{core_addr}"), "test".into()).unwrap();

    let spec = json!({
        "all": [
            {"file": {"path": "report.json", "json": {"field": "ready", "value": true}}},
            {"url": {"url": format!("http://page.lina.test:{status_port}/status"), "status": 200, "body": "ready"}}
        ]
    })
    .to_string();
    let check_id = uuid::Uuid::new_v4();
    let make_request = || Request {
        check_id,
        deadline: i64::MAX,
        fingerprint: fingerprint(&spec),
        spec: spec.clone(),
        head: None,
    };
    let fresh = Check {
        request: make_request(),
        phase: Phase::Ready,
    };
    finish(&core, run, &folder, fresh, None, &Target::Host)
        .await
        .unwrap();
    let first_pass = std::mem::take(&mut *received.lock().unwrap());
    assert_eq!(first_pass.len(), 2);
    assert_eq!(first_pass[0].index, Some(0));
    assert!(matches!(
        first_pass[0].observation,
        Reading::File {
            json_matches: true,
            ..
        }
    ));
    assert_eq!(first_pass[1].index, Some(1));
    assert_eq!(
        first_pass[1].observation,
        Reading::Get {
            status: 200,
            body_matches: true
        }
    );

    // Deleting report.json proves resume reuses slot 0 instead of re-reading the file.
    fs::remove_file(folder.work.join("report.json")).unwrap();
    let resumed = Check {
        request: make_request(),
        phase: Phase::ObservedAll(vec![Some(first_pass[0].observation.clone()), None]),
    };
    finish(&core, run, &folder, resumed, None, &Target::Host)
        .await
        .unwrap();
    let second_pass = std::mem::take(&mut *received.lock().unwrap());
    assert_eq!(second_pass.len(), 2);
    assert_eq!(second_pass[0].index, Some(0));
    assert_eq!(second_pass[0].observation, first_pass[0].observation);
    assert_eq!(second_pass[1].index, Some(1));
    assert_eq!(
        second_pass[1].observation,
        Reading::Get {
            status: 200,
            body_matches: true
        }
    );

    core_server.abort();
    status_server.abort();
}
