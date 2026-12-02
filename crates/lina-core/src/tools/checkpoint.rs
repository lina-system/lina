//! A Git checkpoint of the working folder, taken before the first write of a turn, so the person can get back what a
//! write changed.

use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use sha2::{Digest, Sha256};
use tokio::sync::OnceCell;

/// The branch of the shadow repository that holds the checkpoints.
const REF: &str = "checkpoint";

/// A folder with more files than this is not checkpointed: the snapshot would stall the write.
const MAX_FILES: usize = 50_000;

/// What a checkpoint leaves out: what a build or a package manager makes again, binaries, and secrets.
const EXCLUDES: &str = "node_modules/\ndist/\nbuild/\ntarget/\nout/\n.next/\n.nuxt/\n__pycache__/\n*.pyc\n*.pyo\n\
.cache/\n.pytest_cache/\n.mypy_cache/\n.ruff_cache/\ncoverage/\n.coverage\n.venv/\nvenv/\nenv/\n.git/\n.hg/\n.svn/\n\
.worktrees/\n*.so\n*.dylib\n*.dll\n*.o\n*.a\n*.jar\n*.class\n*.exe\n*.obj\n*.mp4\n*.mov\n*.mkv\n*.webm\n*.zip\n\
*.tar\n*.tar.gz\n*.tgz\n*.7z\n*.rar\n*.iso\n.env\n.env.*\n.env.local\n.env.*.local\n.DS_Store\nThumbs.db\n*.log\n";

/// The checkpoint of one turn, shared by `write_file` and `patch`.
///
/// It keeps its own Git repository for the working folder at `<home>/checkpoints/<sha256 of the folder's canonical
/// path>`, with the folder as its work tree, so the person's own `.git` is never touched. The folder's `.gitignore`
/// applies. Each checkpoint is a commit on the `checkpoint` branch. To get a file back:
/// `git --git-dir <shadow> --work-tree <workdir> checkout checkpoint -- <path>`.
pub struct Checkpoint {
    workdir: Option<PathBuf>,
    home: PathBuf,
    taken: OnceCell<()>,
}

impl Checkpoint {
    pub fn new(workdir: Option<PathBuf>, home: PathBuf) -> Self {
        Self {
            workdir,
            home,
            taken: OnceCell::new(),
        }
    }

    /// Takes the checkpoint on the first call of the turn; later calls return at once. A checkpoint that fails is
    /// not tried again this turn and never stops the write.
    pub async fn before_write(&self) {
        let Some(workdir) = self.workdir.clone() else {
            return;
        };
        self.taken
            .get_or_init(|| async {
                let home = self.home.clone();
                let _ = tokio::task::spawn_blocking(move || snapshot(&workdir, &home)).await;
            })
            .await;
    }
}

/// Commits the whole folder. A folder unchanged since the last checkpoint makes no new commit.
fn snapshot(workdir: &Path, home: &Path) -> io::Result<()> {
    let workdir = fs::canonicalize(workdir)?;
    if too_many_files(&workdir) {
        return Ok(());
    }
    let shadow = home.join("checkpoints").join(format!(
        "{:x}",
        Sha256::digest(workdir.as_os_str().as_bytes())
    ));
    if !shadow.join("HEAD").exists() {
        fs::create_dir_all(&shadow)?;
        run(isolated(&workdir)
            .args(["init", "-q", "--bare", "--initial-branch", REF])
            .arg(&shadow))?;
        fs::create_dir_all(shadow.join("info"))?;
        fs::write(shadow.join("info/exclude"), EXCLUDES)?;
    }
    let shadowed = |args: &[&str]| {
        let mut command = isolated(&workdir);
        command
            .env("GIT_DIR", &shadow)
            .env("GIT_WORK_TREE", &workdir)
            .args(args);
        run(&mut command)
    };
    shadowed(&["add", "-A"])?;
    shadowed(&[
        "-c",
        "user.name=LINA checkpoint",
        "-c",
        "user.email=checkpoint@lina.local",
        "-c",
        "commit.gpgsign=false",
        "-c",
        "gc.auto=0",
        "commit",
        "-q",
        "-m",
        "checkpoint before a write",
    ])
}

/// Whether the folder holds more than `MAX_FILES` entries, counted without following links and stopping at the limit.
fn too_many_files(workdir: &Path) -> bool {
    let mut count = 0;
    let mut folders = vec![workdir.to_owned()];
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
            count += 1;
            if count > MAX_FILES {
                return true;
            }
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                folders.push(entry.path());
            }
        }
    }
    false
}

/// A git command cut off from the person's own Git configuration and from any repository the environment names.
fn isolated(workdir: &Path) -> Command {
    let mut command = Command::new("git");
    command
        .current_dir(workdir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_NAMESPACE")
        .env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}

fn run(command: &mut Command) -> io::Result<()> {
    let status = command.status()?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!("git failed: {status}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder() -> PathBuf {
        let folder = std::env::temp_dir().join(format!(
            "lina-core-checkpoint-{}",
            uuid::Uuid::new_v4().simple()
        ));
        fs::create_dir_all(&folder).unwrap();
        folder
    }

    fn git_output(shadow: &Path, workdir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .arg("--git-dir")
            .arg(shadow)
            .arg("--work-tree")
            .arg(workdir)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    #[tokio::test]
    async fn the_first_write_of_a_turn_takes_the_one_checkpoint_a_person_can_restore() {
        let root = folder();
        let (workdir, home) = (root.join("work"), root.join("home"));
        fs::create_dir_all(&workdir).unwrap();
        fs::write(workdir.join("a.txt"), "before").unwrap();
        let checkpoint = Checkpoint::new(Some(workdir.clone()), home.clone());

        checkpoint.before_write().await;
        fs::write(workdir.join("a.txt"), "after").unwrap();
        checkpoint.before_write().await;

        let canonical = fs::canonicalize(&workdir).unwrap();
        let shadow = home.join("checkpoints").join(format!(
            "{:x}",
            Sha256::digest(canonical.as_os_str().as_bytes())
        ));
        assert_eq!(
            git_output(&shadow, &canonical, &["rev-list", "--count", REF]),
            "1"
        );
        git_output(&shadow, &canonical, &["checkout", REF, "--", "a.txt"]);
        assert_eq!(fs::read_to_string(workdir.join("a.txt")).unwrap(), "before");
        assert!(!workdir.join(".git").exists());
        fs::remove_dir_all(root).unwrap();
    }
}
