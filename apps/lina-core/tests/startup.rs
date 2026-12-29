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

#[test]
fn a_bad_section_names_its_line_before_anything_starts() {
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::path::Path;

    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("invalid-sections");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let bot = dir.join("bot");
    fs::write(&bot, "7:test-secret").unwrap();
    fs::set_permissions(&bot, fs::Permissions::from_mode(0o600)).unwrap();
    let config = dir.join("core.conf");
    let rejected = |sections: &str, reason: &str| {
        let text = format!("listen = 127.0.0.1:0\ntoken_file = state/token\n{sections}");
        fs::write(&config, text).unwrap();
        let output = run_lina_core(&["up", "--config", config.to_str().unwrap()]);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{sections}");
        assert!(stderr.contains(reason), "{sections}: {stderr}");
        assert!(!stderr.contains("test-secret"), "{stderr}");
        assert!(output.stdout.is_empty() && !dir.join("state").exists());
    };

    let telegram = "[telegram]\nbot_token_file = bot\nowner = 42\noffset_file = offset\n";
    let collector = "[collector example/owner]\nprogram = /bin/sh\n";
    for (sections, reason) in [
        ("[unknown]", "core.conf:3: "),
        ("[telegram", "core.conf:3: "),
        ("[collector]", "core.conf:3: "),
        ("[telegram]\nowner = 42", "core.conf:3: "),
        ("[telegram]\nowner", "core.conf:4: "),
        ("[telegram]\nlisten = 127.0.0.1:0", "core.conf:4: "),
        (&format!("{telegram}{telegram}"), "core.conf:7: "),
        (&format!("{telegram}owner = 43"), "core.conf:7: "),
        (&format!("{telegram}language ="), "core.conf:7: "),
        (&format!("{telegram}language = fr"), "core.conf:7: "),
        (&format!("{telegram}utc_offset = Seoul"), "core.conf:7: "),
        (
            &format!("{telegram}bot_api = http://192.0.2.1"),
            "core.conf:7: ",
        ),
        (
            &format!("{telegram}bot_api = https://user@127.0.0.1"),
            "core.conf:7: ",
        ),
        (
            "[telegram]\nbot_token_file = bot\nowner = me\noffset_file = offset",
            "core.conf:5: ",
        ),
        ("[collector example/owner]\narg = x", "core.conf:3: "),
        (&format!("{collector}{collector}"), "core.conf:5: "),
        (&format!("{collector}env = HOME=/tmp"), "core.conf:5: "),
        (&format!("{collector}every_seconds = 0"), "core.conf:5: "),
        (&format!("{collector}pass_seconds = soon"), "core.conf:5: "),
        (
            &format!("{collector}batch_seconds = 9\npass_seconds = 8"),
            "core.conf:3: ",
        ),
    ] {
        rejected(sections, reason);
    }

    fs::set_permissions(&bot, fs::Permissions::from_mode(0o644)).unwrap();
    rejected(telegram, "private");
    fs::set_permissions(&bot, fs::Permissions::from_mode(0o600)).unwrap();
    fs::rename(&bot, dir.join("other")).unwrap();
    rejected(telegram, "cannot use");
    symlink(dir.join("other"), &bot).unwrap();
    rejected(telegram, "regular token file");
    fs::remove_file(&bot).unwrap();
    fs::write(&bot, "\n").unwrap();
    fs::set_permissions(&bot, fs::Permissions::from_mode(0o600)).unwrap();
    rejected(telegram, "empty");
}

#[test]
fn mail_needs_a_permission_and_a_private_account_file_before_anything_starts() {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("invalid-mail");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let account = dir.join("mail.json");
    let host = r#"{"host": "127.0.0.1", "port": 9, "tls": "none"}"#;
    let good = format!(
        r#"{{"sender": "owner@example.com", "username": "owner", "password": "abcd efgh", "smtp": {host}, "imap": {host}}}"#
    );
    let config = dir.join("core.conf");
    let rejected = |settings: &str, text: &str, mode: u32, reason: &str| {
        fs::write(&account, text).unwrap();
        fs::set_permissions(&account, fs::Permissions::from_mode(mode)).unwrap();
        let settings =
            format!("listen = 127.0.0.1:0\ntoken_file = state/token\n[mail]\n{settings}");
        fs::write(&config, settings).unwrap();
        let output = run_lina_core(&["up", "--config", config.to_str().unwrap()]);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{reason}");
        assert!(stderr.contains(reason), "{reason}: {stderr}");
        assert!(!stderr.contains("efgh"), "{stderr}");
        assert!(output.stdout.is_empty() && !dir.join("state").exists());
    };
    let named = "account_file = mail.json";
    let allowed = "account_file = mail.json\ntrial = allow";
    for (settings, reason) in [
        (named, "core.conf:3: "),
        (named, "trial = allow"),
        (named, "twice after a restart"),
        ("account_file = mail.json\ntrial = yes", "core.conf:5: "),
        ("account_file = mail.json\ntrial = Allow", "core.conf:5: "),
        ("trial = allow", "missing account_file"),
        ("trial = allow\npassword = efgh", "core.conf:5: "),
    ] {
        rejected(settings, &good, 0o600, reason);
    }
    rejected(allowed, &good, 0o644, "0644");
    rejected(allowed, &good[..good.len() - 1], 0o600, "mail.json");
}
