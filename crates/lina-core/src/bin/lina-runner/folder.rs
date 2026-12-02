//! The folder of one task on this machine, which a later run of the same task continues in: brief.md, log.txt and
//! work/, where the tool starts. For a task with a repository, work/ is a clone on the task's branch lina/<task id>.

use std::fmt::Display;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;

use tokio::process::Command;
use uuid::Uuid;

use crate::protocol::Given;

#[derive(Debug, thiserror::Error)]
pub enum SetUp {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("git {0} failed")]
    Git(String),
    #[error("the tool {0:?} is not on this machine")]
    Missing(String),
}

pub struct Folder {
    root: PathBuf,
    pub work: PathBuf,
    /// log.txt, opened for appending: what the tool, git and the runner wrote during the task's runs.
    pub log: File,
}

/// The clone in work/ of a task with a repository, and its branch.
pub struct Checkout {
    work: PathBuf,
    branch: String,
}

pub struct Prepared {
    /// An earlier run of the task left work/, and this run continues there as it is.
    pub continued: bool,
    pub checkout: Option<Checkout>,
}

/// Appends one line of the runner's own to log.txt.
pub fn note(mut log: &File, line: impl Display) {
    let _ = writeln!(log, "lina-runner: {line}");
}

/// One git command. It dies with the future that waits for it, so a run that is stopped leaves no git behind.
async fn git(dir: &Path, log: &File, command: &str, args: &[&str]) -> Result<(), SetUp> {
    let status = Command::new("git")
        .arg(command)
        .args(args)
        .current_dir(dir)
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log.try_clone()?)
        .status()
        .await?;
    if status.success() {
        Ok(())
    } else {
        Err(SetUp::Git(command.to_owned()))
    }
}

/// What a git query printed, or None when it failed.
async fn read(dir: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .await
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

impl Folder {
    pub fn open(folder: &Path, task: Uuid) -> io::Result<Self> {
        let root = folder.join("tasks").join(task.to_string());
        fs::create_dir_all(&root)?;
        let log = OpenOptions::new()
            .create(true)
            .append(true)
            .open(root.join("log.txt"))?;
        Ok(Self {
            work: root.join("work"),
            root,
            log,
        })
    }

    pub fn brief(&self) -> PathBuf {
        self.root.join("brief.md")
    }

    /// Makes work/ ready for the run and writes its brief. A RESULT.md an earlier run left is removed, so a stale memo
    /// is never reported.
    pub async fn prepare(&self, given: &Given) -> Result<Prepared, SetUp> {
        let continued = self.work.exists();
        let checkout = match &given.repo {
            None => {
                fs::create_dir_all(&self.work)?;
                None
            }
            Some(repo) => {
                let checkout = Checkout {
                    work: self.work.clone(),
                    branch: format!("lina/{}", given.task),
                };
                if !continued {
                    // Made beside work/ and renamed into place, so a clone that failed or was cut off is never the
                    // work/ a later run continues in.
                    let partial = self.root.join("work.partial");
                    match fs::remove_dir_all(&partial) {
                        Err(error) if error.kind() != io::ErrorKind::NotFound => {
                            return Err(error.into());
                        }
                        _ => {}
                    }
                    checkout
                        .make(&partial, repo, given.base.as_deref(), &self.log)
                        .await?;
                    fs::rename(&partial, &self.work)?;
                }
                Some(checkout)
            }
        };
        match fs::remove_file(self.work.join("RESULT.md")) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error.into()),
            _ => {}
        }
        fs::write(self.brief(), &given.brief)?;
        Ok(Prepared {
            continued,
            checkout,
        })
    }
}

impl Checkout {
    /// Clones the repository into `into` and checks the branch out from origin's copy of it when origin has one,
    /// which is how a new attempt on another machine starts from what the last one pushed; else from origin's base
    /// branch, or from the clone's default head with no base.
    async fn make(
        &self,
        into: &Path,
        repo: &str,
        base: Option<&str>,
        log: &File,
    ) -> Result<(), SetUp> {
        fs::create_dir(into)?;
        git(into, log, "clone", &["--", repo, "."]).await?;
        let pushed = format!("refs/remotes/origin/{}", self.branch);
        let start = if read(into, &["rev-parse", "--verify", "--quiet", &pushed])
            .await
            .is_some()
        {
            format!("origin/{}", self.branch)
        } else {
            base.map_or_else(|| "HEAD".to_owned(), |base| format!("origin/{base}"))
        };
        git(into, log, "checkout", &["-b", &self.branch, &start]).await?;
        let info = into.join(".git/info");
        fs::create_dir_all(&info)?;
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(info.join("exclude"))?
            .write_all(b"RESULT.md\nout/\n")?;
        Ok(())
    }

    /// Pushes the branch when it has commits origin does not have, and returns the commit origin's branch has then. A
    /// refused push is logged, and the run goes on.
    pub async fn push(&self, log: &File) -> Option<String> {
        let local = format!("refs/heads/{}", self.branch);
        let ahead = read(
            &self.work,
            &["rev-list", "--count", &local, "--not", "--remotes=origin"],
        )
        .await;
        if ahead.is_none_or(|count| count == "0") {
            return None;
        }
        if let Err(error) = git(&self.work, log, "push", &["origin", &self.branch]).await {
            note(log, error);
            return None;
        }
        let pushed = format!("refs/remotes/origin/{}", self.branch);
        read(&self.work, &["rev-parse", &pushed]).await
    }
}
