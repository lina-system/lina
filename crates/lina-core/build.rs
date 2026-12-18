//! Compiles the store's migration files into the binary, so services/store/migrations stays the one list.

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

/// The version this build reports (docs/development/versioning.md): the release version on its own tag's commit, else the last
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

/// An array of `(key, file text)` for the parts under `library/workflows/<folder>`, sorted by key (the file name without
/// `.md`). The files are compiled in, so nothing under the home can change what the agent is told (lina#537).
fn parts(manifest: &Path, folder: &str) -> String {
    let directory =
        fs::canonicalize(manifest.join("../../library/workflows").join(folder)).unwrap();
    println!("cargo:rerun-if-changed={}", directory.display());
    let mut files: Vec<(String, PathBuf)> = fs::read_dir(&directory)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "md"))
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
    for folder in ["how", "what"] {
        fs::write(
            out.join(format!("{folder}_parts.rs")),
            parts(&manifest, folder),
        )
        .unwrap();
    }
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

    fs::write(out.join("migrations.rs"), array)
}
