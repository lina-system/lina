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

#[test]
fn up_requires_an_explicit_valid_config_and_private_token_files() {
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::path::Path;

    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("invalid-demo");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let config = dir.join("core.conf");
    let token = dir.join("token");
    let args = ["up", "--config", config.to_str().unwrap()];
    for invalid in [
        &["up"][..],
        &["up", "--config"],
        &["up", "--config", "x", "extra"],
    ] {
        assert!(String::from_utf8_lossy(&run_lina_core(invalid).stderr).contains("usage"));
    }
    for bad in [
        "",
        "listen = ",
        "token_file = a\ntoken_file = b",
        "unknown = value",
    ] {
        fs::write(&config, bad).unwrap();
        let output = run_lina_core(&args);
        assert!(!output.status.success() && output.stdout.is_empty());
    }

    fs::write(&config, "listen = 127.0.0.1:0\ntoken_file = token").unwrap();
    let rejected = || {
        let output = run_lina_core(&args);
        assert!(!output.status.success() && output.stdout.is_empty());
        assert!(!dir.join("token.node").exists());
    };
    fs::write(&token, "a".repeat(64)).unwrap();
    fs::set_permissions(&token, fs::Permissions::from_mode(0o644)).unwrap();
    rejected();
    let other = dir.join("other");
    fs::rename(&token, &other).unwrap();
    fs::set_permissions(&other, fs::Permissions::from_mode(0o600)).unwrap();
    symlink(&other, &token).unwrap();
    rejected();
    assert!(token.is_symlink());
    fs::remove_file(&token).unwrap();
    fs::write(&token, "incomplete").unwrap();
    fs::set_permissions(&token, fs::Permissions::from_mode(0o600)).unwrap();
    rejected();
    assert_eq!(fs::read_to_string(token).unwrap(), "incomplete");
}
