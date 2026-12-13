use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};

use axum::Router;
use axum::http::{StatusCode, header};
use lina_core::goals::check::parse_condition;
use rustix::process::{Pid, test_kill_process};
use serde_json::{Value, json};
use tokio::net::TcpListener;

use super::*;
use crate::test_support::{TempDir, write};

async fn check(work: &Path, spec: Value) -> Reading {
    let condition = parse_condition(&spec.to_string()).unwrap().unwrap();
    observe(work, &condition).await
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
        "argv": ["printenv"], "timeout_secs": 5, "stdout": "^PATH=/usr/bin:/bin\n$"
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
        let script = work.path().join("probe");
        write(
            &script,
            format!("#!/bin/sh\nsleep 30 &\necho $! > child\n{last}\n"),
        );
        fs::set_permissions(script, fs::Permissions::from_mode(0o700)).unwrap();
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
