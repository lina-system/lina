// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0

use std::process::Command;

#[test]
fn offline_check_is_explicit() {
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_lina-node"))
            .args(args)
            .output()
            .unwrap()
    };
    let check = run(&["--self-check"]);
    assert!(check.status.success(), "{check:?}");
    assert!(String::from_utf8_lossy(&check.stdout).contains("offline"));
    for args in [&[][..], &["--self-check", "start"]] {
        let start = run(args);
        assert!(!start.status.success());
        assert!(String::from_utf8_lossy(&start.stderr).contains("not connected"));
    }
}
