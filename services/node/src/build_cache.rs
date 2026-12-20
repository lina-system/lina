//! Opt-in isolated build cache for `tool: "shell"` runs.
//!
//! A node operator may configure a shared build cache root via `--build-cache <path>`,
//! `state.json`, or `LINA_NODE_BUILD_CACHE`. The shared root is treated as strictly read-only:
//! it is never added to Landlock or `sandbox-exec` write allowlists, is mounted read-only in
//! container slots, and receives only read ACLs in macOS account slots.
//!
//! Each shell run gets a fresh writable upper tree inside its per-run temporary folder
//! (`runs/<run>/tmp/build-cache/`) with:
//! - `CARGO_HOME`: writable per-run directory seeded with read-only symlinks to shared
//!   `cargo/registry/{cache,src}`, `cargo/git/checkouts/<repo>/<rev>`, `cargo/bin`, and
//!   `cargo/config.toml`, plus writable per-run copies of `cargo/registry/index` and
//!   `cargo/git/db` (excluding lockfiles and credentials) so concurrent runs can refresh
//!   registry index metadata and fetch new Git revisions without contending on `.package-cache`
//!   or mutating shared entries.
//! - `CARGO_TARGET_DIR`: writable per-run target directory.
//! - `BUN_INSTALL_CACHE_DIR`: writable per-run directory seeded with read-only symlinks to
//!   shared bun cache entries (preserving writable `@scope` parent directories).
//! - `RUSTUP_HOME`: read-only `<shared_root>/rustup` when present.
//!
//! Dropping or calling [`PreparedBuildCache::cleanup`] removes only the per-run tree under
//! `run_tmp`, leaving the shared cache untouched and zero temporary files behind.

use std::collections::HashSet;
use std::env;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::slot::SlotMount;

pub const BUILD_CACHE_ENV: &str = "LINA_NODE_BUILD_CACHE";
pub const RUN_CACHE_SUBDIR: &str = "build-cache";

const CARGO_LOCK_FILES: [&str; 3] = [".package-cache", ".package-cache-mutate", ".cargo-lock"];
const CARGO_SECRET_FILES: [&str; 2] = ["credentials", "credentials.toml"];
const CONTAINER_DEFAULT_PATH: &str =
    "/usr/local/cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";
const FALLBACK_PATHS: [&str; 4] = ["/usr/local/cargo/bin", "/usr/local/bin", "/usr/bin", "/bin"];

/// Per-node opt-in build cache configuration persisted in `state.json` or passed on the CLI.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct BuildCacheConfig {
    pub root: PathBuf,
}

impl BuildCacheConfig {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    pub fn validate(&self) -> io::Result<()> {
        if self.root.as_os_str().is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "build cache path cannot be empty",
            ));
        }
        if !self.root.is_absolute() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("build cache path {} must be absolute", self.root.display()),
            ));
        }
        Ok(())
    }

    pub fn from_env() -> Option<Self> {
        let value = env::var_os(BUILD_CACHE_ENV)?;
        if value.is_empty() {
            return None;
        }
        Some(Self::new(PathBuf::from(value)))
    }
}

/// Per-run writable cache tree seeded from a node's shared read-only build cache.
#[derive(Debug)]
pub struct PreparedBuildCache {
    shared_root: PathBuf,
    run_root: PathBuf,
    cargo_home: PathBuf,
    cargo_target_dir: PathBuf,
    bun_cache_dir: PathBuf,
    rustup_home: Option<PathBuf>,
    toolchain_bins: Vec<PathBuf>,
}

struct RemoveOnDrop(Option<PathBuf>);

impl RemoveOnDrop {
    fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = fs::remove_dir_all(path);
        }
    }
}

impl PreparedBuildCache {
    /// Prepares a per-run writable cache tree under `run_tmp/build-cache` seeded from
    /// `config.root` without ever requiring write access to `config.root`.
    pub fn prepare(config: &BuildCacheConfig, run_tmp: &Path) -> io::Result<Self> {
        config.validate()?;
        let shared_root = fs::canonicalize(&config.root).map_err(|e| {
            io::Error::new(
                e.kind(),
                format!(
                    "build cache root {} is not available: {e}",
                    config.root.display()
                ),
            )
        })?;
        if !shared_root.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "build cache root {} is not a directory",
                    shared_root.display()
                ),
            ));
        }

        fs::create_dir_all(run_tmp)?;
        let canonical_tmp = fs::canonicalize(run_tmp)?;
        let run_root = canonical_tmp.join(RUN_CACHE_SUBDIR);
        if run_root.exists() {
            fs::remove_dir_all(&run_root)?;
        }
        fs::create_dir_all(&run_root)?;
        let mut guard = RemoveOnDrop(Some(run_root.clone()));

        let cargo_home = run_root.join("cargo-home");
        let cargo_target_dir = run_root.join("cargo-target");
        let bun_cache_dir = run_root.join("bun-cache");
        fs::create_dir_all(&cargo_home)?;
        fs::create_dir_all(&cargo_target_dir)?;
        fs::create_dir_all(&bun_cache_dir)?;

        let shared_cargo = shared_root.join("cargo");
        if shared_cargo.is_dir() {
            seed_cargo_home(&shared_root, &shared_cargo, &cargo_home)?;
        }

        let shared_bun = resolve_shared_bun_cache(&shared_root);
        if let Some(shared_bun) = shared_bun {
            seed_bun_cache(&shared_root, &shared_bun, &bun_cache_dir)?;
        }

        let rustup_home = shared_root
            .join("rustup")
            .is_dir()
            .then(|| shared_root.join("rustup"));

        let mut toolchain_bins = Vec::new();
        for rel in ["cargo/bin", "bun/bin"] {
            let candidate = shared_root.join(rel);
            if candidate.is_dir() {
                toolchain_bins.push(candidate);
            }
        }

        guard.disarm();
        Ok(Self {
            shared_root,
            run_root,
            cargo_home,
            cargo_target_dir,
            bun_cache_dir,
            rustup_home,
            toolchain_bins,
        })
    }

    pub fn shared_root(&self) -> &Path {
        &self.shared_root
    }

    #[cfg(test)]
    pub fn run_root(&self) -> &Path {
        &self.run_root
    }

    pub fn container_mount(&self) -> SlotMount {
        SlotMount {
            source: self.shared_root.clone(),
            target: self.shared_root.clone(),
            readonly: true,
        }
    }

    pub fn env_vars(&self) -> Vec<(String, String)> {
        let mut vars = vec![
            (
                "CARGO_HOME".to_owned(),
                self.cargo_home.to_string_lossy().into_owned(),
            ),
            (
                "CARGO_TARGET_DIR".to_owned(),
                self.cargo_target_dir.to_string_lossy().into_owned(),
            ),
            (
                "BUN_INSTALL_CACHE_DIR".to_owned(),
                self.bun_cache_dir.to_string_lossy().into_owned(),
            ),
        ];
        if let Some(rustup_home) = &self.rustup_home {
            vars.push((
                "RUSTUP_HOME".to_owned(),
                rustup_home.to_string_lossy().into_owned(),
            ));
        }
        vars
    }

    /// Builds a deduplicated `PATH` preserving `base_path` entries first, then adding shared
    /// toolchain `bin/` directories, optional host `$HOME/.{cargo,bun}/bin`, and standard system
    /// directories.
    pub fn merged_path(
        &self,
        base_path: Option<&OsStr>,
        include_host_home: bool,
    ) -> Option<OsString> {
        let mut entries = Vec::new();
        let mut seen = HashSet::new();
        let mut push = |dir: PathBuf| {
            if !dir.as_os_str().is_empty() && seen.insert(dir.clone()) {
                entries.push(dir);
            }
        };

        if let Some(base) = base_path {
            for dir in env::split_paths(base) {
                push(dir);
            }
        }
        for dir in &self.toolchain_bins {
            push(dir.clone());
        }
        if include_host_home && let Some(home) = env::var_os("HOME").map(PathBuf::from) {
            for rel in [".cargo/bin", ".bun/bin"] {
                let candidate = home.join(rel);
                if candidate.is_dir() {
                    push(candidate);
                }
            }
        }
        for dir in FALLBACK_PATHS {
            push(PathBuf::from(dir));
        }
        env::join_paths(entries).ok()
    }

    /// Returns a container `PATH` when the shared cache provides toolchain `bin/` directories;
    /// returns `None` otherwise so the container image's default `PATH` stays intact.
    pub fn container_path(&self) -> Option<String> {
        if self.toolchain_bins.is_empty() {
            return None;
        }
        let mut entries = Vec::new();
        let mut seen = HashSet::new();
        for dir in &self.toolchain_bins {
            if seen.insert(dir.clone()) {
                entries.push(dir.clone());
            }
        }
        for dir in env::split_paths(CONTAINER_DEFAULT_PATH) {
            if seen.insert(dir.clone()) {
                entries.push(dir);
            }
        }
        env::join_paths(entries)
            .ok()
            .map(|joined| joined.to_string_lossy().into_owned())
    }

    /// Removes only the per-run cache tree under `run_tmp`, never touching `shared_root`.
    pub fn cleanup(&self) {
        let _ = fs::remove_dir_all(&self.run_root);
    }
}

impl Drop for PreparedBuildCache {
    fn drop(&mut self) {
        self.cleanup();
    }
}

fn resolve_shared_bun_cache(shared_root: &Path) -> Option<PathBuf> {
    let nested = shared_root.join("bun/install/cache");
    if nested.is_dir() {
        return Some(nested);
    }
    let flat = shared_root.join("bun");
    if flat.is_dir() {
        return Some(flat);
    }
    None
}

fn is_skipped_cargo_name(name: &OsStr) -> bool {
    let Some(text) = name.to_str() else {
        return false;
    };
    CARGO_LOCK_FILES.contains(&text) || CARGO_SECRET_FILES.contains(&text)
}

fn safe_shared_target(shared_root: &Path, path: &Path) -> Option<PathBuf> {
    let canonical = fs::canonicalize(path).ok()?;
    canonical.starts_with(shared_root).then_some(canonical)
}

fn seed_cargo_home(shared_root: &Path, shared_cargo: &Path, dst: &Path) -> io::Result<()> {
    let registry_src = shared_cargo.join("registry");
    if registry_src.is_dir() {
        let registry_dst = dst.join("registry");
        fs::create_dir_all(&registry_dst)?;
        for bucket in ["cache", "src"] {
            let bucket_src = registry_src.join(bucket);
            if bucket_src.is_dir() {
                seed_two_level_bucket(shared_root, &bucket_src, &registry_dst.join(bucket))?;
            }
        }
        let index_src = registry_src.join("index");
        if let Some(real_index) = safe_shared_target(shared_root, &index_src)
            && real_index.is_dir()
        {
            copy_dir_tree(shared_root, &real_index, &registry_dst.join("index"))?;
        }
    }

    let git_src = shared_cargo.join("git");
    if git_src.is_dir() {
        let git_dst = dst.join("git");
        fs::create_dir_all(&git_dst)?;
        let db_src = git_src.join("db");
        if let Some(real_db) = safe_shared_target(shared_root, &db_src)
            && real_db.is_dir()
        {
            copy_dir_tree(shared_root, &real_db, &git_dst.join("db"))?;
        }
        let checkouts_src = git_src.join("checkouts");
        if let Some(real_checkouts) = safe_shared_target(shared_root, &checkouts_src)
            && real_checkouts.is_dir()
        {
            seed_two_level_bucket(shared_root, &real_checkouts, &git_dst.join("checkouts"))?;
        }
    }

    for entry_name in ["bin", "config.toml"] {
        let candidate = shared_cargo.join(entry_name);
        if let Some(target) = safe_shared_target(shared_root, &candidate) {
            symlink(target, dst.join(entry_name))?;
        }
    }
    Ok(())
}

/// Creates writable `<dst>/<index_dir>/` directories and symlinks each cached crate archive or
/// unpacked source directory inside them to its read-only target under `shared_root`.
fn seed_two_level_bucket(shared_root: &Path, src: &Path, dst: &Path) -> io::Result<()> {
    fs::create_dir_all(dst)?;
    for index_entry in fs::read_dir(src)? {
        let index_entry = index_entry?;
        let name = index_entry.file_name();
        if is_skipped_cargo_name(&name) {
            continue;
        }
        let index_path = index_entry.path();
        let Some(real_index) = safe_shared_target(shared_root, &index_path) else {
            continue;
        };
        if !real_index.is_dir() {
            continue;
        }
        link_children(shared_root, &real_index, &dst.join(name))?;
    }
    Ok(())
}

/// Copies a directory tree from `shared_root` into a writable per-run destination, skipping
/// lockfiles, credentials, escaping symlinks, and symlink cycles.
fn copy_dir_tree(shared_root: &Path, src: &Path, dst: &Path) -> io::Result<()> {
    let mut visited = HashSet::new();
    visited.insert(src.to_path_buf());
    copy_dir_tree_inner(shared_root, src, dst, &mut visited)
}

fn copy_dir_tree_inner(
    shared_root: &Path,
    src: &Path,
    dst: &Path,
    visited: &mut HashSet<PathBuf>,
) -> io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let name = entry.file_name();
        if is_skipped_cargo_name(&name) {
            continue;
        }
        let Some(real_target) = safe_shared_target(shared_root, &entry.path()) else {
            continue;
        };
        let dst_entry = dst.join(name);
        if real_target.is_dir() {
            if !visited.insert(real_target.clone()) {
                continue;
            }
            let res = copy_dir_tree_inner(shared_root, &real_target, &dst_entry, visited);
            visited.remove(&real_target);
            res?;
        } else if real_target.is_file() {
            copy_writable_file(&real_target, &dst_entry)?;
        }
    }
    Ok(())
}

fn copy_writable_file(src: &Path, dst: &Path) -> io::Result<()> {
    fs::copy(src, dst)?;
    let perms = fs::metadata(dst)?.permissions();
    let mode = perms.mode();
    if mode & 0o200 == 0 {
        fs::set_permissions(dst, fs::Permissions::from_mode(mode | 0o200))?;
    }
    Ok(())
}

/// Creates writable `dst` and symlinks each direct child of `src` into it.
fn link_children(shared_root: &Path, src: &Path, dst: &Path) -> io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let name = entry.file_name();
        if is_skipped_cargo_name(&name) {
            continue;
        }
        let Some(real_target) = safe_shared_target(shared_root, &entry.path()) else {
            continue;
        };
        symlink(real_target, dst.join(name))?;
    }
    Ok(())
}

/// Seeds `BUN_INSTALL_CACHE_DIR`: `@scope` directories become real writable directories whose
/// children are symlinked read-only, while unscoped package entries are symlinked directly.
fn seed_bun_cache(shared_root: &Path, src: &Path, dst: &Path) -> io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(real_target) = safe_shared_target(shared_root, &entry.path()) else {
            continue;
        };
        let is_scope =
            name.to_str().is_some_and(|text| text.starts_with('@')) && real_target.is_dir();
        if is_scope {
            link_children(shared_root, &real_target, &dst.join(name))?;
        } else {
            symlink(real_target, dst.join(name))?;
        }
    }
    Ok(())
}

#[cfg(test)]
#[rustfmt::skip]
mod tests {
    use super::*;
    use crate::test_support::{TempDir, write};

    #[test]
    fn config_rejects_empty_and_relative_paths() {
        assert!(BuildCacheConfig::new(PathBuf::new()).validate().is_err());
        assert!(BuildCacheConfig::new(PathBuf::from("relative/cache")).validate().is_err());
        assert!(BuildCacheConfig::new(PathBuf::from("/var/cache/lina")).validate().is_ok());
    }

    #[test]
    fn seeds_cargo_and_bun_caches_skips_locks_and_secrets_and_cleans_up() {
        let temp = TempDir::new("build_cache");
        let shared = temp.path().join("shared");
        let outside = temp.path().join("outside-secret");
        write(&outside, b"outside");
        write(&shared.join("cargo/registry/cache/index.crates.io-1/demo-0.1.0.crate"), b"crate-bytes");
        write(&shared.join("cargo/registry/src/index.crates.io-1/demo-0.1.0/src/lib.rs"), b"pub fn ok() {}");
        write(&shared.join("cargo/registry/index/index.crates.io-1/.cache/de/mo/demo"), b"{\"name\":\"demo\"}");
        fs::set_permissions(
            shared.join("cargo/registry/index/index.crates.io-1/.cache/de/mo/demo"),
            fs::Permissions::from_mode(0o444),
        ).unwrap();
        write(&shared.join("cargo/registry/index/index.crates.io-1/.cargo-lock"), b"lock");
        write(&shared.join("cargo/registry/index/index.crates.io-1/credentials"), b"secret");
        symlink(&outside, shared.join("cargo/registry/index/index.crates.io-1/escape")).unwrap();
        write(&shared.join("cargo/git/db/repo-1/HEAD"), b"ref: refs/heads/main");
        write(&shared.join("cargo/git/db/repo-1/objects/pack/pack-1.idx"), b"pack-idx");
        fs::set_permissions(
            shared.join("cargo/git/db/repo-1/objects/pack/pack-1.idx"),
            fs::Permissions::from_mode(0o444),
        ).unwrap();
        write(&shared.join("cargo/git/db/repo-1/.cargo-lock"), b"lock");
        write(&shared.join("cargo/git/db/repo-1/credentials"), b"secret");
        symlink(&outside, shared.join("cargo/git/db/repo-1/escape")).unwrap();
        write(&shared.join("cargo/git/checkouts/repo-1/rev-old/Cargo.toml"), b"[package]\n");
        write(&shared.join("cargo/bin/cargo-fake"), b"#!/bin/sh\n");
        write(&shared.join("cargo/config.toml"), b"[net]\noffline = true\n");
        write(&shared.join("cargo/.package-cache"), b"shared-lock");
        write(&shared.join("cargo/credentials.toml"), b"secret-token");
        write(&shared.join("bun/install/cache/pkg@1.0.0@@@1/package.json"), b"{}");
        write(&shared.join("bun/install/cache/@types/node@22.0.0@@@1/package.json"), b"{}");
        write(&shared.join("bun/bin/bun-fake"), b"#!/bin/sh\n");
        write(&shared.join("rustup/settings.toml"), b"version = \"12\"\n");

        let cfg = BuildCacheConfig::new(shared.clone());
        let run_a_tmp = temp.path().join("run-a-tmp");
        let run_b_tmp = temp.path().join("run-b-tmp");

        let prep_a = PreparedBuildCache::prepare(&cfg, &run_a_tmp).unwrap();
        let prep_b = PreparedBuildCache::prepare(&cfg, &run_b_tmp).unwrap();

        let env_a: std::collections::HashMap<_, _> = prep_a.env_vars().into_iter().collect();
        let env_b: std::collections::HashMap<_, _> = prep_b.env_vars().into_iter().collect();
        assert_ne!(env_a["CARGO_HOME"], env_b["CARGO_HOME"]);
        assert_ne!(env_a["CARGO_TARGET_DIR"], env_b["CARGO_TARGET_DIR"]);
        assert_ne!(env_a["BUN_INSTALL_CACHE_DIR"], env_b["BUN_INSTALL_CACHE_DIR"]);
        assert_eq!(env_a["RUSTUP_HOME"], fs::canonicalize(shared.join("rustup")).unwrap().to_string_lossy());

        let cargo_a = PathBuf::from(&env_a["CARGO_HOME"]);
        assert!(!cargo_a.join(".package-cache").exists());
        assert!(!cargo_a.join("credentials.toml").exists());
        assert_eq!(
            fs::read(cargo_a.join("registry/cache/index.crates.io-1/demo-0.1.0.crate")).unwrap(),
            b"crate-bytes"
        );
        assert_eq!(
            fs::read(cargo_a.join("registry/src/index.crates.io-1/demo-0.1.0/src/lib.rs")).unwrap(),
            b"pub fn ok() {}"
        );
        let index_a = cargo_a.join("registry/index/index.crates.io-1");
        let index_file_a = index_a.join(".cache/de/mo/demo");
        assert!(!fs::symlink_metadata(&index_file_a).unwrap().file_type().is_symlink());
        assert_eq!(fs::read(&index_file_a).unwrap(), b"{\"name\":\"demo\"}");
        assert!(!index_a.join(".cargo-lock").exists());
        assert!(!index_a.join("credentials").exists());
        assert!(!index_a.join("escape").exists());
        fs::write(&index_file_a, b"{\"name\":\"demo\",\"vers\":\"0.2.0\"}").unwrap();
        fs::create_dir_all(index_a.join(".cache/ne/w_")).unwrap();
        fs::write(index_a.join(".cache/ne/w_/new_crate"), b"{\"name\":\"new_crate\"}").unwrap();
        assert_eq!(
            fs::read(shared.join("cargo/registry/index/index.crates.io-1/.cache/de/mo/demo")).unwrap(),
            b"{\"name\":\"demo\"}"
        );
        assert!(!shared.join("cargo/registry/index/index.crates.io-1/.cache/ne/w_/new_crate").exists());
        assert_eq!(
            fs::read(PathBuf::from(&env_b["CARGO_HOME"]).join("registry/index/index.crates.io-1/.cache/de/mo/demo")).unwrap(),
            b"{\"name\":\"demo\"}"
        );
        assert!(!PathBuf::from(&env_b["CARGO_HOME"]).join("registry/index/index.crates.io-1/.cache/ne/w_/new_crate").exists());
        assert!(cargo_a.join("bin/cargo-fake").exists());
        assert!(cargo_a.join("config.toml").exists());

        let git_db_a = cargo_a.join("git/db/repo-1");
        assert!(!fs::symlink_metadata(&git_db_a).unwrap().file_type().is_symlink());
        assert_eq!(fs::read(git_db_a.join("HEAD")).unwrap(), b"ref: refs/heads/main");
        assert_eq!(fs::read(git_db_a.join("objects/pack/pack-1.idx")).unwrap(), b"pack-idx");
        assert!(!git_db_a.join(".cargo-lock").exists());
        assert!(!git_db_a.join("credentials").exists());
        assert!(!git_db_a.join("escape").exists());
        fs::create_dir_all(git_db_a.join("refs/heads")).unwrap();
        fs::write(git_db_a.join("refs/heads/fetched"), b"0123456789abcdef\n").unwrap();
        fs::write(git_db_a.join("HEAD"), b"ref: refs/heads/fetched").unwrap();
        fs::write(git_db_a.join("objects/pack/pack-1.idx"), b"rewritten").unwrap();
        assert_eq!(fs::read(shared.join("cargo/git/db/repo-1/HEAD")).unwrap(), b"ref: refs/heads/main");
        assert_eq!(fs::read(shared.join("cargo/git/db/repo-1/objects/pack/pack-1.idx")).unwrap(), b"pack-idx");
        assert!(!shared.join("cargo/git/db/repo-1/refs/heads/fetched").exists());
        assert!(!PathBuf::from(&env_b["CARGO_HOME"]).join("git/db/repo-1/refs/heads/fetched").exists());

        let checkouts_a = cargo_a.join("git/checkouts/repo-1");
        assert!(!fs::symlink_metadata(&checkouts_a).unwrap().file_type().is_symlink());
        assert_eq!(fs::read(checkouts_a.join("rev-old/Cargo.toml")).unwrap(), b"[package]\n");
        fs::create_dir_all(checkouts_a.join("rev-new")).unwrap();
        fs::write(checkouts_a.join("rev-new/Cargo.toml"), b"[package]\nname = \"new\"\n").unwrap();
        assert!(!shared.join("cargo/git/checkouts/repo-1/rev-new").exists());
        assert!(!PathBuf::from(&env_b["CARGO_HOME"]).join("git/checkouts/repo-1/rev-new").exists());

        let bun_a = PathBuf::from(&env_a["BUN_INSTALL_CACHE_DIR"]);
        assert_eq!(fs::read(bun_a.join("pkg@1.0.0@@@1/package.json")).unwrap(), b"{}");
        assert_eq!(fs::read(bun_a.join("@types/node@22.0.0@@@1/package.json")).unwrap(), b"{}");
        fs::write(bun_a.join("@types/new-pkg"), b"isolated").unwrap();
        assert!(!shared.join("bun/install/cache/@types/new-pkg").exists());
        assert!(!PathBuf::from(&env_b["BUN_INSTALL_CACHE_DIR"]).join("@types/new-pkg").exists());

        let mount = prep_a.container_mount();
        assert!(mount.readonly);
        assert_eq!(mount.source, fs::canonicalize(&shared).unwrap());
        assert_eq!(mount.target, mount.source);

        let merged = prep_a.merged_path(Some(OsStr::new("/custom/bin")), false).unwrap();
        let parts: Vec<PathBuf> = env::split_paths(&merged).collect();
        assert_eq!(parts[0], PathBuf::from("/custom/bin"));
        assert!(parts.contains(&fs::canonicalize(shared.join("cargo/bin")).unwrap()));
        assert!(parts.contains(&fs::canonicalize(shared.join("bun/bin")).unwrap()));

        let run_root_a = prep_a.run_root().to_path_buf();
        drop(prep_a);
        assert!(!run_root_a.exists(), "per-run cache tree must be removed on drop");
        assert_eq!(
            fs::read(shared.join("cargo/registry/cache/index.crates.io-1/demo-0.1.0.crate")).unwrap(),
            b"crate-bytes"
        );
        assert_eq!(
            fs::read(shared.join("bun/install/cache/@types/node@22.0.0@@@1/package.json")).unwrap(),
            b"{}"
        );
        drop(prep_b);
    }
}
