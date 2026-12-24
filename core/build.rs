//! Compiles the store's migration files into the binary, so storage/postgres/migrations stays the one list.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::{env, fs};

/// Migration filename rule: `^\d{4}_[a-z0-9_]+\.sql$`.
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

/// `LINA_PRERELEASE` of a candidate (`rc.K`, K >= 1) or a nightly (`nightly.YYYYMMDD`).
fn is_prerelease(word: &str) -> bool {
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    match word.split_once('.') {
        Some(("rc", number)) => digits(number) && !number.starts_with('0'),
        Some(("nightly", date)) => digits(date) && date.len() == 8,
        _ => false,
    }
}

/// `<release>` and `word` joined so that the build sorts where docs/development/versioning.md puts it: after an alpha
/// release (`0.1.0-alpha.3.dev.…`, above `0.1.0-alpha.3` and below `0.1.0-alpha.4`), before any other
/// (`0.2.0-dev.…`, below `0.2.0`).
fn build_of(release: &str, word: &str) -> String {
    let joint = if release.contains('-') { '.' } else { '-' };
    format!("{release}{joint}{word}")
}

/// The version this build reports (docs/development/versioning.md), by the rule of app/scripts/version.ts: the
/// candidate or nightly `LINA_PRERELEASE` names, the release on its own tag's commit, else `dev.<commit count>+<commit>`
/// after the release. A shallow clone leaves the count out; without Git (an unpacked source archive) it is `dev`.
fn build_version() -> String {
    let release = env::var("CARGO_PKG_VERSION").unwrap();
    println!("cargo:rerun-if-env-changed=LINA_PRERELEASE");
    if let Some(word) = env::var("LINA_PRERELEASE")
        .ok()
        .filter(|word| !word.is_empty())
    {
        assert!(
            is_prerelease(&word),
            "LINA_PRERELEASE must be rc.K or nightly.YYYYMMDD, got {word}"
        );
        assert!(
            !(release.contains('-') && word.starts_with("rc.")),
            "an alpha has no candidates: {release} cannot build {word}"
        );
        return build_of(&release, &word);
    }
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    // An unpacked source archive can sit inside an unrelated Git checkout.
    if !manifest.join("../.git").exists() {
        return build_of(&release, "dev");
    }
    for name in ["HEAD", "packed-refs", "refs/tags"]
        .into_iter()
        .map(str::to_owned)
        .chain(git(&["symbolic-ref", "-q", "HEAD"]))
    {
        // Cargo reruns a build script on every build while a watched path is missing, recompiling lina-core and all
        // that depends on it. A fresh clone has no `packed-refs`, and creating it only moves refs without changing them.
        // A packed branch has no loose ref until the next commit writes one, so its nearest existing directory is watched.
        let Some(path) = git(&["rev-parse", "--path-format=absolute", "--git-path", &name]) else {
            continue;
        };
        let watched = Path::new(&path)
            .ancestors()
            .find(|path| path.exists())
            .filter(|existing| name != "packed-refs" || *existing == Path::new(&path));
        if let Some(watched) = watched {
            println!("cargo:rerun-if-changed={}", watched.display());
        }
    }
    let Some(commit) = git(&["rev-parse", "--short=10", "HEAD"]) else {
        return build_of(&release, "dev");
    };
    let tag = format!("v{release}");
    if git(&["tag", "--points-at", "HEAD", "--list", &tag]).is_some() {
        return release;
    }
    let shallow = git(&["rev-parse", "--is-shallow-repository"]).as_deref() == Some("true");
    match git(&["rev-list", "--count", "HEAD"]).filter(|_| !shallow) {
        Some(count) => build_of(&release, &format!("dev.{count}+{commit}")),
        None => build_of(&release, &format!("dev+{commit}")),
    }
}

/// An array of `(key, file text)` for the files under `toolbox/<folder>` that end in `.<extension>`, sorted by key (the
/// file name without it). The files are compiled in, so nothing under the home can change what the agent is told
/// (lina#537) or what an official scenario promises (lina#851).
fn parts(manifest: &Path, folder: &str, extension: &str) -> String {
    let directory = fs::canonicalize(manifest.join("../toolbox").join(folder)).unwrap();
    println!("cargo:rerun-if-changed={}", directory.display());
    let mut files: Vec<(String, PathBuf)> = fs::read_dir(&directory)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|found| found == extension))
        .map(|path| (path.file_stem().unwrap().to_str().unwrap().to_owned(), path))
        .collect();
    files.sort();
    let mut array = String::from("[\n");
    for (key, path) in &files {
        println!("cargo:rerun-if-changed={}", path.display());
        array += &format!("    ({key:?}, include_str!({path:?})),\n");
    }
    array += "]\n";
    array
}

/// The releases, by the names of their notes: `docs/releases/<version>.md`.
fn releases(manifest: &Path) -> String {
    let directory = manifest.join("../docs/releases");
    println!("cargo:rerun-if-changed={}", directory.display());
    let mut names: Vec<String> = fs::read_dir(&directory)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter_map(|name| name.strip_suffix(".md").map(str::to_owned))
        .filter(|name| name.starts_with(|first: char| first.is_ascii_digit()))
        .collect();
    names.sort();
    format!("{names:?}")
}

fn talk_modules(manifest: &Path, out: &Path) -> std::io::Result<()> {
    let directory = manifest.join("tests/talk");
    println!("cargo:rerun-if-changed={}", directory.display());
    let mut modules = Vec::new();
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let path = entry.path();
        if path.extension().is_some_and(|ext| ext == "rs") && entry.file_type()?.is_file() {
            modules.push(path);
        }
    }
    modules.sort();
    let mut declarations = String::new();
    for path in modules {
        let Some(name) = path.file_stem().and_then(|stem| stem.to_str()) else {
            panic!("invalid talk module name: {path:?}");
        };
        // The root imports harness first. compact and awaiting own recall and reset.
        if matches!(name, "harness" | "recall" | "reset") {
            continue;
        }
        declarations += &format!("#[path = {path:?}]\nmod {name};\n");
    }
    fs::write(out.join("talk_modules.rs"), declarations)
}

fn main() -> std::io::Result<()> {
    println!("cargo:rustc-env=LINA_VERSION={}", build_version());
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    if cfg!(all(feature = "engine", feature = "test-tools")) {
        talk_modules(&manifest, &out)?;
    }
    fs::write(out.join("releases.rs"), releases(&manifest))?;
    for (file, folder, extension) in [
        ("how_parts.rs", "workflows/how", "md"),
        ("what_parts.rs", "workflows/what", "md"),
        ("scenarios.rs", "scenarios", "yaml"),
    ] {
        fs::write(out.join(file), parts(&manifest, folder, extension)).unwrap();
    }
    let directory = fs::canonicalize(manifest.join("../storage/postgres/migrations")).unwrap();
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

    fs::write(out.join("migrations.rs"), array)
}
