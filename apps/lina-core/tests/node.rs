// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Run the two-SDK consumer with the rest of the workspace tests. Give Cargo
//! a separate target directory so it cannot contend with the parent build.

#[test]
fn node_assignment() {
    let status = std::process::Command::new(env!("CARGO"))
        .args([
            "test",
            "--frozen",
            "--manifest-path",
            "tests/node/Cargo.toml",
            "--target-dir",
            "../../crates/target/core-node-integration",
        ])
        .status()
        .expect("run the offline node integration test");
    assert!(status.success());
}
