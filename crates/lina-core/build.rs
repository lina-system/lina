//! Compiles the store's migration files into the binary, so services/store/migrations stays the one list.

use std::path::PathBuf;
use std::{env, fs};

/// The version of a migration file name, by the rule of hermes_cli/store_migrations.py: `^\d{4}_[a-z0-9_]+\.sql$`.
fn version(name: &str) -> Option<&str> {
    let version = name.get(..4)?;
    let rest = name.get(4..)?.strip_prefix('_')?.strip_suffix(".sql")?;
    let digits = version.bytes().all(|byte| byte.is_ascii_digit());
    let word = !rest.is_empty()
        && rest
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_');
    (digits && word).then_some(version)
}

fn main() {
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let directory = fs::canonicalize(manifest.join("../../services/store/migrations")).unwrap();
    println!("cargo:rerun-if-changed={}", directory.display());

    let mut names: Vec<String> = fs::read_dir(&directory)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string())
        .filter_map(Result::ok)
        .filter(|name| version(name).is_some())
        .collect();
    names.sort();

    let mut array = String::from("[\n");
    let mut previous = None;
    for name in &names {
        let version = version(name).unwrap();
        assert_ne!(
            previous,
            Some(version),
            "two migrations in {} share the number {version}",
            directory.display()
        );
        previous = Some(version);
        let path = directory.join(name);
        array += &format!("    ({version:?}, {name:?}, include_str!({path:?})),\n");
    }
    array += "]\n";

    let out = PathBuf::from(env::var("OUT_DIR").unwrap()).join("migrations.rs");
    fs::write(out, array).unwrap();
}
