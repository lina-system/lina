// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0

use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[test]
fn self_check_is_offline_and_succeeds_with_the_exact_single_argument() {
    let output = Command::new(env!("CARGO_BIN_EXE_lina-telegram"))
        .arg("--self-check")
        .output()
        .expect("run lina-telegram");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "lina-telegram self-check passed (offline)\n"
    );
    assert_eq!(String::from_utf8_lossy(&output.stderr), "");
}

#[test]
fn extra_arguments_fail_as_unconnected() {
    for args in [
        vec!["--self-check", "extra"],
        vec!["--self-check", "--self-check"],
        vec!["--version"],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_lina-telegram"))
            .args(&args)
            .output()
            .expect("run lina-telegram");
        assert!(!output.status.success(), "args: {args:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("not connected"),
            "args: {args:?}, stderr: {stderr}"
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            "",
            "args: {args:?}"
        );
    }
}

#[test]
fn no_arguments_fail_as_unconnected() {
    let output = Command::new(env!("CARGO_BIN_EXE_lina-telegram"))
        .output()
        .expect("run lina-telegram");
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("not connected"), "stderr: {stderr}");
    assert_eq!(String::from_utf8_lossy(&output.stdout), "");
}

#[test]
fn only_the_bot_api_may_be_outside_this_machine_and_only_over_tls() {
    let folder = std::env::temp_dir().join(format!("lina-telegram-cli-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("bot"), "1:token").unwrap();
    std::fs::write(folder.join("core"), "token").unwrap();
    let local = "http://127.0.0.1:9";
    for (options, reason) in [
        (
            vec!["--core", "http://192.0.2.1"],
            "core 192.0.2.1 is not on this machine",
        ),
        (
            vec!["--core", "https://127.0.0.1"],
            "core address must start with http://",
        ),
        (
            vec!["--core", "https://192.0.2.1"],
            "core address must start with http://",
        ),
        (
            vec!["--core", local, "--bot-api", "http://192.0.2.1"],
            "Bot API 192.0.2.1 is not on this machine",
        ),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_lina-telegram"))
            .current_dir(&folder)
            .args(["--bot-token-file", "bot", "--core-token-file", "core"])
            .args(["--owner", "7", "--offset-file", "offset"])
            .args(&options)
            .output()
            .expect("run lina-telegram");
        assert!(!output.status.success(), "{options:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(reason), "{options:?}: {stderr}");
    }
    std::fs::remove_dir_all(&folder).unwrap();
}

#[test]
fn the_end_of_its_input_ends_the_bridge_only_when_asked_to() {
    let folder = std::env::temp_dir().join(format!("lina-telegram-stdin-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("bot"), "1:token").unwrap();
    std::fs::write(folder.join("core"), "token").unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let start = |options: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_lina-telegram"))
            .current_dir(&folder)
            .args(["--bot-token-file", "bot", "--core-token-file", "core"])
            .args(["--owner", "7", "--offset-file", "offset"])
            .args(["--core", &address, "--bot-api", &address])
            .args(options)
            .stdin(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap()
    };
    let until = Instant::now() + Duration::from_secs(20);
    let mut tied = start(&["--exit-with-stdin"]);
    // It works for as long as its input is open.
    let mut called = false;
    while !called && Instant::now() < until {
        called = listener.accept().is_ok();
        std::thread::sleep(Duration::from_millis(10));
    }
    let still_runs = tied.try_wait().unwrap().is_none();
    let mut plain = start(&[]);
    drop(plain.stdin.take());
    drop(tied.stdin.take());
    let ended = loop {
        let ended = tied.try_wait().unwrap();
        if ended.is_some() || Instant::now() > until {
            break ended;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    // It lost its input first.
    let plain_runs = plain.try_wait().unwrap().is_none();
    for mut bridge in [plain, tied] {
        let _ = bridge.kill();
        let _ = bridge.wait();
    }
    std::fs::remove_dir_all(&folder).unwrap();
    assert!(called && still_runs && plain_runs);
    assert!(ended.is_some_and(|status| status.success()), "{ended:?}");
}
