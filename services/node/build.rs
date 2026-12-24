//! Builds the library that a macOS command check loads to get its loopback ports (`src/check/loopback.c`).

use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    const SOURCE: &str = "src/check/loopback.c";
    println!("cargo:rerun-if-changed={SOURCE}");
    if env::var("CARGO_CFG_TARGET_OS").unwrap() != "macos" {
        return;
    }
    let library = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("loopback.dylib");
    // Both architectures: dyld stops an Intel program under Rosetta if the library lacks its architecture.
    let status = Command::new("xcrun")
        .args(["--sdk", "macosx", "clang", "-dynamiclib"])
        .args(["-arch", "arm64", "-arch", "x86_64"])
        .args([
            "-mmacosx-version-min=11.0",
            "-Os",
            "-Wall",
            "-Wextra",
            "-Werror",
        ])
        .arg("-o")
        .args([library, SOURCE.into()])
        .status()
        .expect("building lina-node for macOS needs the Xcode command line tools");
    assert!(status.success(), "clang could not build {SOURCE}: {status}");
}
