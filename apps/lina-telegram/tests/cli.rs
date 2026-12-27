// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0

use std::process::Command;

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
