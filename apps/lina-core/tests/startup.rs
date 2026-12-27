// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0

use std::process::{Command, Output};

const NOT_CONNECTED: &str = "lina-core is not connected yet";

fn run_lina_core(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_lina-core"))
        .args(args)
        .output()
        .expect("run lina-core")
}

fn assert_not_connected(args: &[&str]) {
    let output = run_lina_core(args);
    assert!(!output.status.success(), "{args:?} must exit with failure");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(NOT_CONNECTED),
        "{args:?} must report not connected, got: {stderr}"
    );
}

#[test]
fn self_check_runs_the_offline_assembly_check() {
    let output = run_lina_core(&["--self-check"]);
    assert!(
        output.status.success(),
        "self-check failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("offline self-check passed (7 schemas registered in memory"),
        "stdout: {stdout}"
    );
}

#[test]
fn normal_and_unknown_arguments_are_not_connected() {
    assert_not_connected(&[]);
    assert_not_connected(&["serve"]);
    assert_not_connected(&["--unknown"]);
}

#[test]
fn self_check_must_be_the_only_argument() {
    assert_not_connected(&["--self-check", "serve"]);
    assert_not_connected(&["serve", "--self-check"]);
    assert_not_connected(&["--self-check", "--self-check"]);
}
