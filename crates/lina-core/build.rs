//! Compiles the store's migration files into the binary, so services/store/migrations stays the one list.

use std::path::{Path, PathBuf};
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

const ON_ENGINE: &[&str] = &[
    "approval_card",
    "call_records",
    "clarify",
    "compact",
    "failure",
    "mcp_servers",
    "model_calls",
    "question_limit",
    "queue",
    "secrets_file",
    "steer",
    "stop",
    "stop_cards",
    "turn",
];

fn on_engine(stem: &str) -> bool {
    stem.starts_with("engine_") || ON_ENGINE.contains(&stem)
}

fn on_core(stem: &str) -> bool {
    !on_engine(stem)
}

fn every_file(_: &str) -> bool {
    true
}

fn module_name<'a>(stem: &'a str, alias: &[(&str, &str)]) -> &'a str {
    alias
        .iter()
        .find(|(name, _)| *name == stem)
        .map(|(_, module)| *module)
        .unwrap_or(stem)
}

/// A bare `mod` resolves beside the crate root, at `tests/<stem>.rs`, not in `tests/<folder>`.
fn write_mods(
    tests: &Path,
    folder: &str,
    out_name: &str,
    skip: &[&str],
    alias: &[(&str, &str)],
    take: fn(&str) -> bool,
) {
    let directory = tests.join(folder);
    println!("cargo:rerun-if-changed={}", directory.display());

    let mut stems: Vec<String> = fs::read_dir(&directory)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("rs"))
        .map(|path| path.file_stem().unwrap().to_string_lossy().into_owned())
        .filter(|stem| !skip.contains(&stem.as_str()) && take(stem))
        .collect();
    stems.sort();

    let mut body = String::new();
    for stem in &stems {
        let word = !stem.is_empty()
            && stem
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_');
        assert!(word, "{folder}/{stem}.rs is not a module name");
        let module = module_name(stem, alias);
        body += &format!("#[path = \"{folder}/{stem}.rs\"]\nmod {module};\n");
    }

    let out = PathBuf::from(env::var("OUT_DIR").unwrap()).join(out_name);
    if fs::read_to_string(&out).ok().as_deref() != Some(body.as_str()) {
        fs::write(out, body).unwrap();
    }
}

fn main() {
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let tests = manifest.join("tests");
    let talk = tests.join("talk");
    for stem in ON_ENGINE {
        assert!(
            !stem.starts_with("engine_"),
            "{stem} already follows the engine_ name and does not belong in ON_ENGINE"
        );
        assert!(
            talk.join(format!("{stem}.rs")).is_file(),
            "tests/talk/{stem}.rs is gone; remove it from ON_ENGINE in build.rs"
        );
    }
    write_mods(
        &tests,
        "talk",
        "engine_talk_mods.rs",
        &["harness"],
        &[],
        on_engine,
    );
    write_mods(&tests, "talk", "talk_mods.rs", &["harness"], &[], on_core);
    write_mods(
        &tests,
        "store_rules",
        "store_rules_mods.rs",
        &[],
        &[],
        every_file,
    );
    write_mods(
        &tests,
        "contract",
        "contract_mods.rs",
        &[],
        &[("magpie", "magpie_reads")],
        every_file,
    );
    write_mods(
        &tests,
        "not_on_engine",
        "not_on_engine_mods.rs",
        &[],
        &[],
        every_file,
    );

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
