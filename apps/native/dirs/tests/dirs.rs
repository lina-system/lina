// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
#![cfg(unix)]

use std::env;
use std::path::Path;
use std::process::Command;

/// The other tests run this one in a process with its own `HOME` and read what it prints.
#[test]
fn prints_the_folders() {
    println!("\nhome={:?}", dirs::home_dir());
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    println!("data={:?}", dirs::data_dir());
}

fn found(home: Option<&str>) -> Vec<String> {
    let mut child = Command::new(env::current_exe().unwrap());
    child
        .args(["--exact", "prints_the_folders", "--nocapture"])
        .env_remove("HOME");
    if let Some(home) = home {
        child.env("HOME", home);
    }
    let out = child.output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let text = String::from_utf8(out.stdout).unwrap();
    text.lines()
        .filter(|line| line.starts_with("home=") || line.starts_with("data="))
        .map(str::to_owned)
        .collect()
}

fn folders(home: &str) -> Vec<String> {
    let mut lines = vec![format!("home={:?}", Some(Path::new(home)))];
    if cfg!(any(target_os = "macos", target_os = "ios")) {
        lines.push(format!(
            "data={:?}",
            Some(Path::new(home).join("Library/Application Support"))
        ));
    }
    lines
}

#[test]
fn home_names_the_folder() {
    assert_eq!(found(Some("/somewhere/else")), folders("/somewhere/else"));
}

#[test]
fn without_a_home_the_account_names_it() {
    // The shell looks the account up by name, this crate by number.
    let shell = Command::new("sh")
        .args(["-c", r#"name=$(id -un) && eval echo "~$name""#])
        .output()
        .unwrap();
    let account = String::from_utf8(shell.stdout).unwrap();
    let account = account.trim_end();
    assert!(
        account.starts_with('/'),
        "the shell finds no home folder of this account: {account:?}"
    );
    assert_eq!(found(None), folders(account));
    assert_eq!(found(Some("")), folders(account));
}

/// Cargo says nothing when the patch no longer applies. Then the crate this one keeps out is back.
#[test]
fn the_lockfile_has_no_option_ext() {
    let lock = include_str!("../../Cargo.lock");
    assert!(
        lock.contains("name = \"zed-font-kit\""),
        "zed-font-kit is gone: remove this crate and its patch"
    );
    assert!(
        !lock.contains("name = \"option-ext\""),
        "option-ext (MPL-2.0) is back: see [patch.crates-io]"
    );
}
