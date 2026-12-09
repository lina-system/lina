//! Compiles the store's migration files into the binary, so services/store/migrations stays the one list.

use std::path::PathBuf;
use std::process::{Command, Stdio};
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

fn git(args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .args(args)
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let text = String::from_utf8(output.stdout).ok()?.trim().to_owned();
    (output.status.success() && !text.is_empty()).then_some(text)
}

/// The version this build reports (docs/versioning.md): the release version on its own tag's commit, else the last
/// release tag with `+dev.<commits since it>.<commit>`, so an untagged build never claims a release or sorts above the
/// next one. Without Git (an unpacked source archive) it is the release version with `+dev`.
fn build_version() -> String {
    let release = env::var("CARGO_PKG_VERSION").unwrap();
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    // An unpacked source archive can sit inside an unrelated Git checkout.
    if !manifest.join("../../.git").exists() {
        return format!("{release}+dev");
    }
    for name in ["HEAD", "packed-refs", "refs/tags"]
        .into_iter()
        .map(str::to_owned)
        .chain(git(&["symbolic-ref", "-q", "HEAD"]))
    {
        if let Some(path) = git(&["rev-parse", "--path-format=absolute", "--git-path", &name]) {
            println!("cargo:rerun-if-changed={path}");
        }
    }
    let Some(commit) = git(&["rev-parse", "--short=10", "HEAD"]) else {
        return format!("{release}+dev");
    };
    // `v0.0.1-alpha.1-3-g<commit>`: the newest release tag reachable from HEAD and the commits since it.
    let described = git(&["describe", "--tags", "--long", "--match", "v[0-9]*"]);
    let Some((tag, since)) = described.as_deref().and_then(|line| {
        let (rest, _) = line.rsplit_once("-g")?;
        let (tag, since) = rest.rsplit_once('-')?;
        Some((tag.strip_prefix('v')?.to_owned(), since.to_owned()))
    }) else {
        return format!("{release}+dev.{commit}");
    };
    if since == "0" && tag == release {
        release
    } else {
        format!("{tag}+dev.{since}.{commit}")
    }
}

fn main() {
    println!("cargo:rustc-env=LINA_VERSION={}", build_version());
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
