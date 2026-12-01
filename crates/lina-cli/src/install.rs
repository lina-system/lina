//! The state of the install the entry belongs to.

use std::fs::{self, File};
use std::io;
use std::path::{Component, Path, PathBuf};

use serde::Deserialize;

use crate::env::Env;
use crate::{Cause, absent, python_space, read_regular};

/// Where the entry sits. `exe` is the entry's own resolved path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Install {
    /// The file named `hermes` beside the entry: the handoff target.
    pub python_entry: PathBuf,
    /// The install root, when the entry is published as `<root>/.hermes/bin/lina`.
    pub root: Option<PathBuf>,
}

impl Install {
    pub fn of(exe: &Path) -> Self {
        let bin = exe.parent().unwrap_or(Path::new("."));
        let root = bin
            .parent()
            .filter(|dot| bin.ends_with("bin") && dot.ends_with(".hermes"))
            .and_then(Path::parent)
            .map(Path::to_owned);
        Self {
            python_entry: bin.join("hermes"),
            root,
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Place {
    Home,
    /// The root of the profile tree, which holds one update marker for all its profiles.
    Root,
    Install,
    /// The checkout's own git directory. A linked worktree has its own, apart from the shared one.
    GitDir,
}

/// Files that mean an update runs, left the tree torn, or left upkeep that Python does at launch.
/// A `*` matches any part of one file name. Python keys an install's state directory and its
/// pause record by a hash of the install root; a marker of any install there hands off.
const MARKERS: &[(Place, &str)] = &[
    (Place::Home, ".container-mode"),
    (Place::Root, ".hermes-update-in-progress"),
    (Place::GitDir, "hermes-update-pull"),
    (Place::Install, ".hermes-update-zip-swap"),
    (Place::Root, "installs/*/source-completion-pending"),
    (Place::Root, ".hermes-update-paused-gateways.*.json"),
    (Place::Root, ".hermes-update-paused-gateways.*.claim"),
    (Place::Install, ".update-incomplete"),
    (Place::Install, ".lazy-refresh-incomplete"),
    (Place::Root, "installs/*/.repair-incomplete"),
];

/// A state in which a native run could be wrong, or `None` when the install is at rest.
///
/// The build is checked first, because the markers of the git directory need a checkout the
/// entry can read.
pub fn check(install: &Install, home: &Path, env: &Env, build_sha: &str) -> Option<Cause> {
    let Some(root) = &install.root else {
        return Some(Cause::BuildMismatch);
    };
    let Some(checkout) = Checkout::read(root) else {
        return Some(Cause::BuildMismatch);
    };
    let commit = match &checkout {
        Checkout::Git { dir, common } => head(dir, common),
        Checkout::Sealed => stamp_commit(root),
    };
    if !is_commit(build_sha) || commit.as_deref() != Some(build_sha) {
        return Some(Cause::BuildMismatch);
    }
    busy(root, &checkout, home, env).then_some(Cause::InstallBusy)
}

/// How the install root records which commit its tree is.
enum Checkout {
    /// `.git` as a directory, or as a `gitdir:` file. `dir` holds HEAD; `common` holds the shared
    /// refs and the checkout lock.
    Git { dir: PathBuf, common: PathBuf },
    /// No `.git`: the install stamp names the commit.
    Sealed,
}

impl Checkout {
    /// `None` when `.git` has a shape the entry cannot read with certainty.
    fn read(root: &Path) -> Option<Self> {
        let dot = root.join(".git");
        let metadata = match fs::metadata(&dot) {
            Ok(metadata) => metadata,
            Err(error) if absent(&error) => return Some(Self::Sealed),
            Err(_) => return None,
        };
        let dir = if metadata.is_dir() {
            dot
        } else if metadata.is_file() {
            let path = git_line(&dot).ok()?.strip_prefix("gitdir: ")?.to_owned();
            // Git keeps a space after `gitdir: ` in the path, and Python strips it.
            if path.is_empty() || path.starts_with(python_space) {
                return None;
            }
            root.join(path)
        } else {
            return None;
        };
        let common = match git_line(&dir.join("commondir")) {
            Ok(common) => dir.join(common),
            Err(error) if absent(&error) => dir.clone(),
            Err(_) => return None,
        };
        // Git resolves `..` through symlinks, and Python names the lock by the lexical path.
        // Where the two differ, the entry cannot tell which directory is meant.
        if fs::canonicalize(&common).ok()? != fs::canonicalize(lexical(&common)).ok()? {
            return None;
        }
        Some(Self::Git { dir, common })
    }

    fn git_dir(&self) -> Option<&Path> {
        match self {
            Self::Git { dir, .. } => Some(dir),
            Self::Sealed => None,
        }
    }

    /// `hermes update` holds a kernel lock on this file for its whole process tree.
    fn lock(&self, root: &Path) -> PathBuf {
        match self {
            Self::Git { common, .. } => common.join("hermes-update.lock"),
            Self::Sealed => root.join(".hermes-update.lock"),
        }
    }
}

/// The commit HEAD names: a detached HEAD, or a branch through its loose ref and then
/// `packed-refs`, read only in the shapes git writes. Any other shape gives a text that is no
/// commit, or `None`.
fn head(dir: &Path, common: &Path) -> Option<String> {
    // A reftable repository keeps its refs in this directory, not in the files read below.
    match fs::symlink_metadata(common.join("reftable")) {
        Err(error) if absent(&error) => {}
        _ => return None,
    }
    let head = git_ref(&dir.join("HEAD")).ok()?;
    let Some(name) = head.strip_prefix("ref: ") else {
        return Some(head);
    };
    // A branch is a shared ref. A reftable repository names `refs/heads/.invalid` here.
    let parts = name.strip_prefix("refs/heads/")?;
    if parts
        .split('/')
        .any(|part| part.is_empty() || part.starts_with('.'))
    {
        return None;
    }
    match git_ref(&common.join(name)) {
        Ok(commit) => Some(commit),
        Err(error) if absent(&error) => packed(common, name),
        Err(_) => None,
    }
}

/// The commit `packed-refs` gives `name`. Git does not read a line that ends in `\r`, and a name
/// listed twice can give another commit than its first line.
fn packed(common: &Path, name: &str) -> Option<String> {
    let text = String::from_utf8(read_regular(&common.join("packed-refs")).ok()?).ok()?;
    if text.contains('\r') {
        return None;
    }
    let mut commits = text
        .lines()
        .filter_map(|line| line.strip_suffix(name)?.strip_suffix(' '));
    let commit = commits.next()?;
    commits.next().is_none().then(|| commit.to_owned())
}

/// `os.path.normpath`: `..` drops the component before it without following a symlink.
fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

/// The commit in `install-stamp.json` beside the tree (`pm/paths.py` `install_stamp_path`). A
/// packager writes it with the tree it describes, and a tree without `.git` is never updated
/// in place outside Windows (`hermes_cli/update_cmd.py` refuses with "Not a git repository").
fn stamp_commit(root: &Path) -> Option<String> {
    #[derive(Deserialize)]
    struct Stamp {
        commit: String,
    }
    let text = read_text(&root.join("install-stamp.json")).ok()?;
    serde_json::from_str::<Stamp>(&text)
        .ok()
        .map(|stamp| stamp.commit)
}

/// `build.rs` writes `unknown` when the build had no commit. A stamp that knows no commit
/// records forty zeros, which must never match.
fn is_commit(sha: &str) -> bool {
    sha.len() == 40
        && sha
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        && sha.bytes().any(|byte| byte != b'0')
}

fn busy(root: &Path, checkout: &Checkout, home: &Path, env: &Env) -> bool {
    let Some(trees) = tree_roots(home, env) else {
        return true;
    };
    let in_place = |place, pattern| match place {
        Place::Home => present(home, pattern),
        Place::Root => trees.iter().any(|tree| present(tree, pattern)),
        Place::Install => present(root, pattern),
        Place::GitDir => checkout.git_dir().is_some_and(|dir| present(dir, pattern)),
    };
    MARKERS
        .iter()
        .any(|&(place, pattern)| in_place(place, pattern))
        || lock_held(&checkout.lock(root))
}

/// Every directory that can be the profile tree root Python uses for this home: the home itself,
/// the root of a `<root>/profiles/<name>` home, and the default root, which Python takes for any
/// home inside it (`hermes_constants.py` `_hermes_root_of`). `None` when the default root is
/// unknown.
fn tree_roots(home: &Path, env: &Env) -> Option<Vec<PathBuf>> {
    let mut trees = vec![home.to_owned(), crate::home::root(env).ok()?];
    trees.extend(crate::home::root_of_profile(home).map(Path::to_owned));
    Some(trees)
}

/// Python probes the lock with a shared non-blocking `flock`, which fails only while an updater
/// holds it (`hermes_cli/update_lock.py` `checkout_lock_held`). As there, only a missing file is
/// free. A lock call that fails outright counts as held, where Python answers free, and so does
/// a lock that is no regular file, as opening a FIFO waits for a writer.
fn lock_held(path: &Path) -> bool {
    match fs::metadata(path) {
        Ok(metadata) if metadata.is_file() => {
            File::open(path).map_or(true, |file| file.try_lock_shared().is_err())
        }
        Ok(_) => true,
        Err(error) => error.kind() != io::ErrorKind::NotFound,
    }
}

/// Whether a path matching `pattern` exists under `dir`. An error that does not say the path is
/// missing counts as present: the entry cannot tell.
fn present(dir: &Path, pattern: &str) -> bool {
    let (segment, rest) = match pattern.split_once('/') {
        Some((segment, rest)) => (segment, Some(rest)),
        None => (pattern, None),
    };
    let found = |path: PathBuf| match rest {
        Some(rest) => present(&path, rest),
        None => match fs::metadata(path) {
            Ok(_) => true,
            Err(error) => !absent(&error),
        },
    };
    let Some((prefix, suffix)) = segment.split_once('*') else {
        return found(dir.join(segment));
    };
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) => return !absent(&error),
    };
    entries.into_iter().any(|entry| {
        let Ok(entry) = entry else {
            return true;
        };
        let name = entry.file_name();
        let name = name.as_encoded_bytes();
        name.len() >= prefix.len() + suffix.len()
            && name.starts_with(prefix.as_bytes())
            && name.ends_with(suffix.as_bytes())
            && found(entry.path())
    })
}

/// Python reads this file as `utf-8-sig` and strips it.
fn read_text(path: &Path) -> io::Result<String> {
    let text = String::from_utf8(read_regular(path)?).map_err(|_| io::ErrorKind::InvalidData)?;
    Ok(text
        .strip_prefix('\u{feff}')
        .unwrap_or(&text)
        .trim_matches(python_space)
        .to_owned())
}

/// The one line of a file git writes (`.git`, `commondir`, `HEAD`, a ref), without its final
/// `\n`. Git and Python, which strips `.git` and `commondir`, read a BOM, a control character or
/// space at either end apart, so a line with one of them is an error that is not `absent`.
fn git_line(path: &Path) -> io::Result<String> {
    let text = String::from_utf8(read_regular(path)?).map_err(|_| io::ErrorKind::InvalidData)?;
    let line = text.strip_suffix('\n').unwrap_or(&text);
    let plain = !line.contains(|c: char| c.is_control() || c == '\u{feff}')
        && line.trim_matches(python_space) == line;
    if plain {
        Ok(line.to_owned())
    } else {
        Err(io::ErrorKind::InvalidData.into())
    }
}

/// `git_line` of HEAD or a loose ref. Git reads a symlink there as a symbolic ref, which the
/// kernel does not follow the same way.
fn git_ref(path: &Path) -> io::Result<String> {
    if fs::symlink_metadata(path)?.file_type().is_symlink() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    git_line(path)
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use super::*;

    const BUILD: &str = "0123456789abcdef0123456789abcdef01234567";
    const OTHER: &str = "fedcba9876543210fedcba9876543210fedcba98";

    /// A checkout at `BUILD` on branch `main`, and a user whose home is the default root.
    struct Layout {
        base: PathBuf,
        home: PathBuf,
        env: Vec<(&'static str, OsString)>,
    }

    impl Layout {
        fn at_rest(name: &str) -> Self {
            let base = std::env::temp_dir()
                .join(format!("lina-cli-install-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&base);
            let layout = Self {
                home: base.join("user/.lina"),
                env: vec![("HOME", base.join("user").into())],
                base,
            };
            layout.write("checkout/.git/HEAD", "ref: refs/heads/main\n");
            layout.write("checkout/.git/refs/heads/main", &format!("{BUILD}\n"));
            fs::create_dir_all(&layout.home).unwrap();
            layout
        }

        fn path(&self, relative: &str) -> PathBuf {
            self.base.join(relative)
        }

        fn write(&self, relative: &str, text: &str) {
            let path = self.path(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }

        fn remove(&self, relative: &str) {
            let path = self.path(relative);
            if path.is_dir() {
                fs::remove_dir_all(path).unwrap();
            } else {
                fs::remove_file(path).unwrap();
            }
        }

        /// Turns the checkout into a linked worktree of `main/` on branch `topic`.
        fn linked_worktree(&self) {
            self.remove("checkout/.git");
            let gitdir = self.path("main/.git/worktrees/checkout");
            self.write("checkout/.git", &format!("gitdir: {}\n", gitdir.display()));
            self.write(
                "main/.git/worktrees/checkout/HEAD",
                "ref: refs/heads/topic\n",
            );
            self.write("main/.git/worktrees/checkout/commondir", "../..\n");
            self.write("main/.git/HEAD", "ref: refs/heads/main\n");
            self.write("main/.git/refs/heads/main", &format!("{OTHER}\n"));
            self.write("main/.git/refs/heads/topic", &format!("{BUILD}\n"));
        }

        fn install(&self) -> Install {
            Install::of(&self.path("checkout/.hermes/bin/lina"))
        }

        fn check_with(&self, install: &Install, build_sha: &str) -> Option<Cause> {
            let env: Env = self.env.iter().cloned().collect();
            check(install, &self.home, &env, build_sha)
        }

        fn check(&self) -> Option<Cause> {
            self.check_with(&self.install(), BUILD)
        }
    }

    impl Drop for Layout {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.base);
        }
    }

    #[test]
    fn an_install_at_rest_is_no_reason_to_hand_off() {
        assert_eq!(Layout::at_rest("rest").check(), None);
    }

    #[test]
    fn an_entry_outside_an_install_is_a_build_mismatch() {
        let layout = Layout::at_rest("no-root");
        let install = Install::of(&layout.path("elsewhere/lina"));
        assert_eq!(install.root, None);
        assert_eq!(
            layout.check_with(&install, BUILD),
            Some(Cause::BuildMismatch)
        );
    }

    #[test]
    fn a_build_without_a_commit_is_a_build_mismatch() {
        let layout = Layout::at_rest("unknown-sha");
        layout.write("checkout/.git/refs/heads/main", "unknown\n");
        assert_eq!(
            layout.check_with(&layout.install(), "unknown"),
            Some(Cause::BuildMismatch)
        );
    }

    #[test]
    fn a_checkout_at_another_commit_is_a_build_mismatch() {
        let layout = Layout::at_rest("other-commit");
        layout.write("checkout/.git/refs/heads/main", &format!("{OTHER}\n"));
        assert_eq!(layout.check(), Some(Cause::BuildMismatch));
    }

    #[test]
    fn a_detached_head_names_the_commit() {
        let layout = Layout::at_rest("detached");
        layout.write("checkout/.git/HEAD", &format!("{BUILD}\n"));
        layout.write("checkout/.git/refs/heads/main", &format!("{OTHER}\n"));
        assert_eq!(layout.check(), None);
    }

    #[test]
    fn a_branch_without_a_loose_ref_is_read_from_packed_refs() {
        let layout = Layout::at_rest("packed");
        layout.remove("checkout/.git/refs/heads/main");
        layout.write(
            "checkout/.git/packed-refs",
            &format!(
                "# pack-refs with: peeled fully-peeled sorted\n\
                 {OTHER} refs/heads/feature/main\n{BUILD} refs/heads/main\n"
            ),
        );
        assert_eq!(layout.check(), None);
    }

    #[test]
    fn a_loose_ref_wins_over_packed_refs() {
        let layout = Layout::at_rest("loose-wins");
        layout.write(
            "checkout/.git/packed-refs",
            &format!("{OTHER} refs/heads/main\n"),
        );
        assert_eq!(layout.check(), None);
    }

    #[test]
    fn a_branch_with_no_ref_is_a_build_mismatch() {
        let layout = Layout::at_rest("unborn");
        layout.remove("checkout/.git/refs/heads/main");
        assert_eq!(layout.check(), Some(Cause::BuildMismatch));
    }

    #[test]
    fn a_head_that_names_no_branch_is_a_build_mismatch() {
        let layout = Layout::at_rest("reftable");
        layout.write("checkout/.git/HEAD", "ref: refs/heads/.invalid\n");
        layout.write("checkout/.git/refs/heads/.invalid", &format!("{BUILD}\n"));
        assert_eq!(layout.check(), Some(Cause::BuildMismatch));
    }

    #[test]
    fn a_linked_worktree_reads_its_own_head_and_the_shared_refs() {
        let layout = Layout::at_rest("worktree");
        layout.linked_worktree();
        assert_eq!(layout.check(), None);
    }

    #[test]
    fn a_shared_directory_reached_through_a_symlink_is_a_build_mismatch() {
        let layout = Layout::at_rest("symlink");
        layout.linked_worktree();
        fs::create_dir_all(layout.path("links")).unwrap();
        std::os::unix::fs::symlink(
            layout.path("main/.git/worktrees/checkout"),
            layout.path("links/checkout"),
        )
        .unwrap();
        let gitdir = layout.path("links/checkout");
        layout.write("checkout/.git", &format!("gitdir: {}\n", gitdir.display()));
        assert_eq!(layout.check(), Some(Cause::BuildMismatch));
    }

    #[test]
    fn a_git_dir_reached_through_a_symlink_is_a_build_mismatch() {
        let layout = Layout::at_rest("gitdir-symlink");
        layout.remove("checkout/.git");
        // Git and the kernel read `link/../git` as `deep/git`; Python names its lock in `git`.
        layout.write("checkout/deep/git/HEAD", &format!("{BUILD}\n"));
        fs::create_dir_all(layout.path("checkout/deep/er")).unwrap();
        fs::create_dir_all(layout.path("checkout/git")).unwrap();
        std::os::unix::fs::symlink("deep/er", layout.path("checkout/link")).unwrap();
        layout.write("checkout/.git", "gitdir: link/../git\n");
        assert_eq!(layout.check(), Some(Cause::BuildMismatch));
    }

    #[test]
    fn a_git_file_git_and_python_read_apart_is_a_build_mismatch() {
        // Each names `g` to one reader and another path, or nothing, to the other.
        for text in [
            "gitdir: g\u{1f}\n",
            "\u{feff}gitdir: g\n",
            "gitdir:  g\n",
            "gitdir: g \n",
            "gitdir:g\n",
        ] {
            let layout = Layout::at_rest("git-file-apart");
            layout.remove("checkout/.git");
            for dir in ["g", "g\u{1f}", " g", "g "] {
                layout.write(&format!("checkout/{dir}/HEAD"), &format!("{BUILD}\n"));
            }
            layout.write("checkout/.git", text);
            assert_eq!(layout.check(), Some(Cause::BuildMismatch), "{text:?}");
        }
    }

    #[test]
    fn a_ref_git_reads_another_way_is_a_build_mismatch() {
        type Arrange = fn(&Layout);
        let rows: [(&str, Arrange); 6] = [
            ("a symlink as a branch", |layout| {
                layout.remove("checkout/.git/refs/heads/main");
                let heads = layout.path("checkout/.git/refs/heads");
                std::os::unix::fs::symlink("refs/heads/other", heads.join("main")).unwrap();
                layout.write("checkout/.git/refs/heads/other", &format!("{OTHER}\n"));
                let kernel = "checkout/.git/refs/heads/refs/heads/other";
                layout.write(kernel, &format!("{BUILD}\n"));
            }),
            ("a symlink as a worktree's HEAD", |layout| {
                layout.linked_worktree();
                let gitdir = layout.path("main/.git/worktrees/checkout");
                layout.remove("main/.git/worktrees/checkout/HEAD");
                std::os::unix::fs::symlink("refs/heads/topic", gitdir.join("HEAD")).unwrap();
                layout.write("main/.git/refs/heads/topic", &format!("{OTHER}\n"));
                let kernel = "main/.git/worktrees/checkout/refs/heads/topic";
                layout.write(kernel, &format!("{BUILD}\n"));
            }),
            ("a branch packed twice", |layout| {
                layout.remove("checkout/.git/refs/heads/main");
                let packed = format!("{BUILD} refs/heads/main\n{OTHER} refs/heads/main\n");
                layout.write("checkout/.git/packed-refs", &packed);
            }),
            ("a packed line that ends in CR", |layout| {
                layout.remove("checkout/.git/refs/heads/main");
                let packed = format!("{BUILD} refs/heads/main\r\n");
                layout.write("checkout/.git/packed-refs", &packed);
            }),
            ("a HEAD with a BOM", |layout| {
                layout.write("checkout/.git/HEAD", &format!("\u{feff}{BUILD}\n"));
            }),
            ("a reftable repository", |layout| {
                layout.write("checkout/.git/HEAD", &format!("{BUILD}\n"));
                fs::create_dir_all(layout.path("checkout/.git/reftable")).unwrap();
            }),
        ];
        for (name, arrange) in rows {
            let layout = Layout::at_rest("ref-apart");
            arrange(&layout);
            assert_eq!(layout.check(), Some(Cause::BuildMismatch), "{name}");
        }
    }

    #[test]
    fn a_git_file_without_gitdir_is_a_build_mismatch() {
        let layout = Layout::at_rest("git-file");
        layout.remove("checkout/.git");
        layout.write("checkout/.git", "not a git file\n");
        assert_eq!(layout.check(), Some(Cause::BuildMismatch));
    }

    #[test]
    fn a_tree_without_git_is_identified_by_its_install_stamp() {
        let layout = Layout::at_rest("stamp");
        layout.remove("checkout/.git");
        assert_eq!(layout.check(), Some(Cause::BuildMismatch));
        layout.write(
            "checkout/install-stamp.json",
            &format!("\u{feff}{{\"commit\": \"{BUILD}\", \"updateMechanism\": \"self\"}}"),
        );
        assert_eq!(layout.check(), None);
    }

    #[test]
    fn container_mode_hands_off() {
        let layout = Layout::at_rest("container");
        layout.write("user/.lina/.container-mode", "backend=docker\n");
        assert_eq!(layout.check(), Some(Cause::InstallBusy));
    }

    #[test]
    fn the_update_marker_of_the_tree_root_hands_off_a_profile() {
        let mut layout = Layout::at_rest("update-marker");
        layout.home = layout.path("custom/profiles/work");
        fs::create_dir_all(&layout.home).unwrap();
        layout.write("custom/.hermes-update-in-progress", "1\n");
        assert_eq!(layout.check(), Some(Cause::InstallBusy));
    }

    #[test]
    fn the_update_marker_of_the_default_root_hands_off_a_home_inside_it() {
        let mut layout = Layout::at_rest("update-marker-default");
        layout.home = layout.path("user/.lina/sub");
        fs::create_dir_all(&layout.home).unwrap();
        layout.write("user/.lina/.hermes-update-in-progress", "1\n");
        assert_eq!(layout.check(), Some(Cause::InstallBusy));
    }

    #[test]
    fn a_held_checkout_lock_hands_off() {
        let layout = Layout::at_rest("lock");
        layout.linked_worktree();
        layout.write("main/.git/hermes-update.lock", "");
        assert_eq!(layout.check(), None);
        let holder = File::open(layout.path("main/.git/hermes-update.lock")).unwrap();
        holder.lock().unwrap();
        assert_eq!(layout.check(), Some(Cause::InstallBusy));
    }

    #[test]
    fn an_interrupted_pull_in_a_linked_worktree_hands_off() {
        let layout = Layout::at_rest("pull");
        layout.linked_worktree();
        layout.write("main/.git/worktrees/checkout/hermes-update-pull", "{}");
        assert_eq!(layout.check(), Some(Cause::InstallBusy));
    }

    #[test]
    fn an_interrupted_zip_swap_hands_off() {
        let layout = Layout::at_rest("zip-swap");
        layout.write("checkout/.hermes-update-zip-swap", "{}");
        assert_eq!(layout.check(), Some(Cause::InstallBusy));
    }

    #[test]
    fn an_owed_completion_hands_off() {
        let layout = Layout::at_rest("completion");
        layout.write(
            "user/.lina/installs/62b0ea75ac8650ff/source-completion-pending",
            "",
        );
        assert_eq!(layout.check(), Some(Cause::InstallBusy));
    }

    #[test]
    fn a_pause_record_hands_off() {
        let layout = Layout::at_rest("pause-record");
        layout.write("user/.lina/.hermes-update-paused-gateways.lock", "");
        assert_eq!(layout.check(), None);
        layout.write(
            "user/.lina/.hermes-update-paused-gateways.fa5ab4c5fc75.json",
            "{}",
        );
        assert_eq!(layout.check(), Some(Cause::InstallBusy));
    }

    #[test]
    fn a_pause_claim_hands_off() {
        let layout = Layout::at_rest("pause-claim");
        layout.write(
            "user/.lina/.hermes-update-paused-gateways.fa5ab4c5fc75.json.4242.0a1b2c3d.claim",
            "{}",
        );
        assert_eq!(layout.check(), Some(Cause::InstallBusy));
    }

    #[test]
    fn an_interrupted_dependency_install_hands_off() {
        let layout = Layout::at_rest("update-incomplete");
        layout.write("checkout/.update-incomplete", "");
        assert_eq!(layout.check(), Some(Cause::InstallBusy));
    }

    #[test]
    fn an_interrupted_lazy_refresh_hands_off() {
        let layout = Layout::at_rest("lazy-refresh");
        layout.write("checkout/.lazy-refresh-incomplete", "");
        assert_eq!(layout.check(), Some(Cause::InstallBusy));
    }

    #[test]
    fn an_owed_dependency_repair_hands_off() {
        let layout = Layout::at_rest("repair");
        layout.write("user/.lina/installs/install.json", "{}");
        assert_eq!(layout.check(), None);
        layout.write(
            "user/.lina/installs/62b0ea75ac8650ff/.repair-incomplete",
            "{\"attempts\": 0}",
        );
        assert_eq!(layout.check(), Some(Cause::InstallBusy));
    }

    #[test]
    fn a_default_root_the_entry_cannot_expand_hands_off() {
        let mut layout = Layout::at_rest("lina-home");
        layout.env.push(("LINA_HOME", "~/lina".into()));
        assert_eq!(layout.check(), Some(Cause::InstallBusy));
    }
}
