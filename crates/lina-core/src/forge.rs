//! The forge, where a run's files are kept (lina#1472). A proven run's files are staged in the core's data folder
//! (crate::artifacts) until [`drive`] commits them under the goal's folder of the area's repository; the forge copy is
//! then the original, the row keeps the repository and the commit, and the staged copy goes. When a goal with no area
//! gets one (lina#1408), [`drive`] moves its files from the inbox repository to the area's. Every write to the forge is
//! [`Forge::commit`].

use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::io::AsyncWriteExt as _;
use tokio::process::Command;
use uuid::Uuid;

use crate::artifacts;
use crate::store::{Store, StoreError, Transaction};
use crate::turn;
use crate::work::RunId;

/// The repository of a goal with no area: the Desk's inbox.
pub const INBOX: &str = "inbox";

/// The longest one git command may take, so a forge that hangs holds no pass for good.
const GIT_LIMIT: Duration = Duration::from_secs(120);

#[derive(Debug, thiserror::Error)]
pub enum ForgeError {
    #[error("git {0} failed: {1}")]
    Git(String, String),
    #[error("git {0} took longer than {GIT_LIMIT:?}")]
    Timeout(String),
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// What one commit does to a folder.
pub enum Change<'a> {
    /// Writes each `(name, bytes)` to `<folder>/<name>`.
    Write(&'a [(String, Vec<u8>)]),
    /// Takes the folder out of the tree.
    Remove,
}

pub trait Forge: Sync {
    /// Makes the change to `folder` on the default branch of `repo` in one commit, and returns the commit. When the
    /// change leaves the branch's tree as it is, it makes no commit and returns the branch's head.
    fn commit(
        &self,
        repo: &str,
        folder: &str,
        change: Change<'_>,
        message: &str,
    ) -> impl Future<Output = Result<String, ForgeError>> + Send;

    /// The bytes of `path` at `commit` of `repo`.
    fn read(
        &self,
        repo: &str,
        commit: &str,
        path: &str,
    ) -> impl Future<Output = Result<Vec<u8>, ForgeError>> + Send;
}

/// A forge reached by git: `url` names each repository with `{repo}`, and git signs in as the core's environment has it
/// set up. Each call works in a folder of its own under `scratch` and removes it.
pub struct Git {
    pub url: String,
    pub scratch: PathBuf,
}

impl Git {
    fn url(&self, repo: &str) -> String {
        self.url.replace("{repo}", repo)
    }

    /// Runs `body` in a new folder under `scratch`, then removes the folder however it ended.
    async fn scratched<R>(
        &self,
        body: impl AsyncFnOnce(&Path) -> Result<R, ForgeError>,
    ) -> Result<R, ForgeError> {
        let folder = self.scratch.join(Uuid::new_v4().to_string());
        tokio::fs::create_dir_all(&folder).await?;
        let result = body(&folder).await;
        let _ = tokio::fs::remove_dir_all(&folder).await;
        result
    }
}

/// One git command in `dir` with `input` on its stdin and, when given, its own index file; its stdout.
async fn git(
    dir: &Path,
    args: &[&str],
    input: Option<&[u8]>,
    index: Option<&Path>,
) -> Result<Vec<u8>, ForgeError> {
    let name = args[0].to_owned();
    let mut command = Command::new("git");
    command
        .current_dir(dir)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_AUTHOR_NAME", "LINA")
        .env("GIT_AUTHOR_EMAIL", "lina@localhost")
        .env("GIT_COMMITTER_NAME", "LINA")
        .env("GIT_COMMITTER_EMAIL", "lina@localhost")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(index) = index {
        command.env("GIT_INDEX_FILE", index);
    }
    let mut child = command.spawn()?;
    if let Some(input) = input {
        let mut stdin = child.stdin.take().expect("stdin is piped");
        stdin.write_all(input).await?;
    }
    let output = tokio::time::timeout(GIT_LIMIT, child.wait_with_output())
        .await
        .map_err(|_| ForgeError::Timeout(name.clone()))??;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(ForgeError::Git(name, stderr));
    }
    Ok(output.stdout)
}

/// [`git`] for a command that prints one line, such as an object id.
async fn line(
    dir: &Path,
    args: &[&str],
    input: Option<&[u8]>,
    index: Option<&Path>,
) -> Result<String, ForgeError> {
    let stdout = git(dir, args, input, index).await?;
    Ok(String::from_utf8_lossy(&stdout).trim().to_owned())
}

impl Forge for Git {
    async fn commit(
        &self,
        repo: &str,
        folder: &str,
        change: Change<'_>,
        message: &str,
    ) -> Result<String, ForgeError> {
        let url = self.url(repo);
        self.scratched(async |scratch| {
            let args = [
                "clone",
                "--quiet",
                "--bare",
                "--depth",
                "1",
                "--no-tags",
                "--single-branch",
                "--",
                &url,
                "repo",
            ];
            git(scratch, &args, None, None).await?;
            let dir = scratch.join("repo");
            let index = scratch.join("index");
            let index = Some(index.as_path());
            let head = line(
                &dir,
                &["rev-parse", "--quiet", "--verify", "HEAD^{commit}"],
                None,
                None,
            )
            .await
            .ok();
            let branch = line(&dir, &["symbolic-ref", "HEAD"], None, None).await?;
            match &head {
                Some(head) => git(&dir, &["read-tree", head], None, index).await?,
                None => git(&dir, &["read-tree", "--empty"], None, index).await?,
            };
            match change {
                Change::Write(files) => {
                    for (name, bytes) in files {
                        let args = ["hash-object", "-w", "--stdin"];
                        let oid = line(&dir, &args, Some(bytes), None).await?;
                        let entry = format!("100644,{oid},{folder}/{name}");
                        let args = ["update-index", "--add", "--cacheinfo", &entry];
                        git(&dir, &args, None, index).await?;
                    }
                }
                Change::Remove => {
                    let args = [
                        "rm",
                        "-q",
                        "-r",
                        "--cached",
                        "--ignore-unmatch",
                        "--",
                        folder,
                    ];
                    git(&dir, &args, None, index).await?;
                }
            }
            let tree = line(&dir, &["write-tree"], None, index).await?;
            let mut args = vec!["commit-tree", &tree, "-m", message];
            if let Some(head) = &head {
                let head_tree = format!("{head}^{{tree}}");
                if line(&dir, &["rev-parse", &head_tree], None, None).await? == tree {
                    return Ok(head.clone());
                }
                args.extend(["-p", head]);
            }
            let commit = line(&dir, &args, None, None).await?;
            // Not forced: a branch that moved since the clone refuses the push, and the next pass commits on its head.
            let refspec = format!("{commit}:{branch}");
            git(&dir, &["push", "--quiet", "--", &url, &refspec], None, None).await?;
            Ok(commit)
        })
        .await
    }

    async fn read(&self, repo: &str, commit: &str, path: &str) -> Result<Vec<u8>, ForgeError> {
        let url = self.url(repo);
        self.scratched(async |scratch| {
            git(scratch, &["init", "--quiet", "--bare", "repo"], None, None).await?;
            let dir = scratch.join("repo");
            let args = [
                "fetch",
                "--quiet",
                "--depth",
                "1",
                "--no-tags",
                "--",
                &url,
                commit,
            ];
            git(&dir, &args, None, None).await?;
            git(
                &dir,
                &["cat-file", "blob", &format!("{commit}:{path}")],
                None,
                None,
            )
            .await
        })
        .await
    }
}

/// The runs of a task of another kind than code that ended `proven` or `accepted` and have a file with no commit: the
/// run, its goal, the goal's area and the task's title, and the names and hashes of those files.
const UNCOMMITTED: &str = "SELECT r.run_id, g.goal_id, g.area, t.title,
        array_agg(a.name ORDER BY a.name), array_agg(a.sha256 ORDER BY a.name)
    FROM work.artifacts a JOIN work.runs r USING (run_id) JOIN work.tasks t USING (task_id)
    JOIN work.goals g USING (goal_id)
    WHERE a.commit IS NULL AND r.state IN ('proven', 'accepted') AND t.kind <> 'code'
    GROUP BY r.run_id, g.goal_id, g.area, t.title, r.state_at
    ORDER BY r.state_at";

const COMMITTED: &str =
    "UPDATE work.artifacts SET repo = $2, commit = $3 WHERE run_id = $1 AND commit IS NULL";

/// The newest committed file of each name of each goal whose area is not the repository that holds it, newest first:
/// the goal, its area, the file's repository, commit, name and sha256. An older file of the same name is not moved; it
/// stays readable at its commit.
const MOVING: &str = "SELECT a.goal_id, g.area, a.repo, a.commit, a.name, a.sha256
    FROM (SELECT DISTINCT ON (t.goal_id, a.name) t.goal_id, a.name, a.repo, a.commit, a.sha256, r.state_at
          FROM work.artifacts a JOIN work.runs r USING (run_id) JOIN work.tasks t USING (task_id)
          WHERE r.state IN ('proven', 'accepted')
          ORDER BY t.goal_id, a.name, r.state_at DESC) a
    JOIN work.goals g USING (goal_id)
    WHERE a.commit IS NOT NULL AND a.repo <> g.area
    ORDER BY a.goal_id, a.repo, a.state_at DESC, a.name";

/// The goal's rows in `$2` with these names and hashes now name `$4` of `$3`.
const MOVED: &str = "UPDATE work.artifacts a SET repo = $3, commit = $4
    FROM work.runs r JOIN work.tasks t USING (task_id)
    WHERE a.run_id = r.run_id AND t.goal_id = $1 AND a.repo = $2
      AND (a.name, a.sha256) IN (SELECT * FROM unnest($5::text[], $6::bytea[]))";

/// A goal's files to move from one repository to its area's: each one's name, sha256 and commit, newest first.
struct Moving {
    goal: Uuid,
    area: String,
    from: String,
    files: Vec<(String, Vec<u8>, String)>,
}

/// One run whose files wait for their commit, with the name and sha256 of each.
struct Uncommitted {
    run: RunId,
    goal: Uuid,
    area: Option<String>,
    title: String,
    files: Vec<(String, Vec<u8>)>,
}

/// The repository of a goal's files: its area's, or the inbox's for a goal with no area.
pub fn repo(area: Option<&str>) -> &str {
    area.unwrap_or(INBOX)
}

/// The path of a goal's file in its repository: under the goal's folder.
pub fn path(goal: Uuid, name: &str) -> String {
    format!("{goal}/{name}")
}

/// Commits the files of each run in [`UNCOMMITTED`], each run in one commit: the forge first, then the rows, then the
/// staged copies go. A failure is reported and leaves the staged copies and the rows as they were, for the next pass;
/// a pass after a commit whose rows were not written finds the bytes on the branch and makes no second commit.
pub async fn drive(store: &Store, home: &Path, forge: &impl Forge) {
    let runs = store
        .shared(async |transaction| {
            Ok(transaction
                .query(UNCOMMITTED, &[])
                .await?
                .iter()
                .map(|row| {
                    let names: Vec<String> = row.get(4);
                    let hashes: Vec<Vec<u8>> = row.get(5);
                    Uncommitted {
                        run: RunId(row.get(0)),
                        goal: row.get(1),
                        area: row.get(2),
                        title: row.get(3),
                        files: names.into_iter().zip(hashes).collect(),
                    }
                })
                .collect::<Vec<_>>())
        })
        .await;
    let runs = match runs {
        Ok(runs) => runs,
        Err(error) => return turn::report(&error),
    };
    for run in &runs {
        if let Err(error) = commit(store, home, forge, run).await {
            eprintln!(
                "lina-core: run {}: the commit to the forge: {error}",
                run.run.0
            );
        }
    }
    let goals = match store
        .shared(async |transaction| moving(transaction).await)
        .await
    {
        Ok(goals) => goals,
        Err(error) => return turn::report(&error),
    };
    for goal in &goals {
        if let Err(error) = move_files(store, forge, goal).await {
            eprintln!(
                "lina-core: goal {}: the move to {}: {error}",
                goal.goal, goal.area
            );
        }
    }
}

async fn moving(transaction: &Transaction<'_>) -> Result<Vec<Moving>, StoreError> {
    let mut goals: Vec<Moving> = Vec::new();
    for row in transaction.query(MOVING, &[]).await? {
        let (goal, from): (Uuid, String) = (row.get(0), row.get(2));
        let file = (row.get(4), row.get(5), row.get(3));
        match goals.last_mut() {
            Some(last) if last.goal == goal && last.from == from => last.files.push(file),
            _ => goals.push(Moving {
                goal,
                area: row.get(1),
                from,
                files: vec![file],
            }),
        }
    }
    Ok(goals)
}

/// Moves a goal's files in three steps, each safe to run again: one commit adds them under the goal's folder of the
/// area's repository and names the commit they came from, one commit takes the folder out of the old repository's
/// tree and names the new commit, and then the rows name the new commit. A move that stops between steps leaves every
/// row naming a commit that holds its file, and the next pass finishes it with no second commit.
async fn move_files(store: &Store, forge: &impl Forge, goal: &Moving) -> Result<(), CommitError> {
    let folder = goal.goal.to_string();
    let mut files = Vec::new();
    for (name, _, commit) in &goal.files {
        let bytes = forge
            .read(&goal.from, commit, &path(goal.goal, name))
            .await?;
        files.push((name.clone(), bytes));
    }
    let source = &goal.files[0].2;
    let message = format!("Move {folder} from {} {source}", goal.from);
    let moved = forge
        .commit(&goal.area, &folder, Change::Write(&files), &message)
        .await?;
    let message = format!("Move {folder} to {} {moved}", goal.area);
    forge
        .commit(&goal.from, &folder, Change::Remove, &message)
        .await?;
    let (names, hashes): (Vec<&String>, Vec<&Vec<u8>>) = goal
        .files
        .iter()
        .map(|(name, sha256, _)| (name, sha256))
        .unzip();
    store
        .shared(async |transaction| {
            transaction
                .execute(
                    MOVED,
                    &[&goal.goal, &goal.from, &goal.area, &moved, &names, &hashes],
                )
                .await?;
            Ok(())
        })
        .await?;
    Ok(())
}

#[derive(Debug, thiserror::Error)]
enum CommitError {
    #[error(transparent)]
    Forge(#[from] ForgeError),
    #[error("a staged file cannot be read: {0}")]
    Staged(#[from] io::Error),
    #[error(transparent)]
    Store(#[from] StoreError),
}

async fn commit(
    store: &Store,
    home: &Path,
    forge: &impl Forge,
    run: &Uncommitted,
) -> Result<(), CommitError> {
    let mut files = Vec::new();
    for (name, sha256) in &run.files {
        let bytes = tokio::fs::read(artifacts::blob(home, run.run, sha256)).await?;
        files.push((name.clone(), bytes));
    }
    let message = format!("{} (run {})", run.title, run.run.0);
    let repo = repo(run.area.as_deref());
    let commit = forge
        .commit(repo, &run.goal.to_string(), Change::Write(&files), &message)
        .await?;
    store
        .shared(async |transaction| {
            transaction
                .execute(COMMITTED, &[&run.run.0, &repo, &commit])
                .await?;
            Ok(())
        })
        .await?;
    let staged = home.join("artifacts").join(run.run.0.to_string());
    if let Err(error) = tokio::fs::remove_dir_all(&staged).await {
        eprintln!(
            "lina-core: run {}: removing the staged files: {error}",
            run.run.0
        );
    }
    Ok(())
}
