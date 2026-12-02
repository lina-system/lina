//! The forge, where a run's files are kept (lina#1472). A proven run's files are staged in the core's data folder
//! (crate::artifacts) until [`drive`] commits them under the goal's folder of the area's repository; the forge copy is
//! then the original, the row keeps the commit, and the staged copy goes. Every write to the forge is [`Forge::commit`].
//! The forge also keeps the wiki's page files, in the [`BRAIN`] repository that the brain's index reads (lina#1032).

use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::io::AsyncWriteExt as _;
use tokio::process::Command;
use uuid::Uuid;

use crate::artifacts;
use crate::store::{Store, StoreError};
use crate::turn;
use crate::work::RunId;

/// The repository of a goal with no area: the Desk's inbox.
pub const INBOX: &str = "inbox";

/// The one brain repository: the wiki's page files, which the brain's index follows (crate::brain).
pub const BRAIN: &str = "brain";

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

pub trait Forge: Sync {
    /// Writes each `(name, bytes)` to `<folder>/<name>` on the default branch of `repo` in one commit, and returns the
    /// commit that holds them. When the branch holds these bytes there already, it makes no commit and returns its head.
    fn commit(
        &self,
        repo: &str,
        folder: &str,
        files: &[(String, Vec<u8>)],
        message: &str,
    ) -> impl Future<Output = Result<String, ForgeError>> + Send;

    /// The bytes of `path` at `commit` of `repo`.
    fn read(
        &self,
        repo: &str,
        commit: &str,
        path: &str,
    ) -> impl Future<Output = Result<Vec<u8>, ForgeError>> + Send;

    /// The commit of the default branch of `repo`; None while the branch has no commit.
    fn head(&self, repo: &str) -> impl Future<Output = Result<Option<String>, ForgeError>> + Send;

    /// The path and bytes of every file at `commit` of `repo` whose path ends with `suffix` in any case.
    fn files(
        &self,
        repo: &str,
        commit: &str,
        suffix: &str,
    ) -> impl Future<Output = Result<Vec<(String, Vec<u8>)>, ForgeError>> + Send;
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
        files: &[(String, Vec<u8>)],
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
            for (name, bytes) in files {
                let oid = line(&dir, &["hash-object", "-w", "--stdin"], Some(bytes), None).await?;
                let entry = format!("100644,{oid},{folder}/{name}");
                let args = ["update-index", "--add", "--cacheinfo", &entry];
                git(&dir, &args, None, index).await?;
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

    async fn head(&self, repo: &str) -> Result<Option<String>, ForgeError> {
        let url = self.url(repo);
        self.scratched(async |scratch| {
            let listed = git(scratch, &["ls-remote", "--", &url, "HEAD"], None, None).await?;
            // The pattern also matches a ref that ends in /HEAD; the default branch is the one named HEAD itself.
            Ok(String::from_utf8_lossy(&listed)
                .lines()
                .find_map(|listed| listed.strip_suffix("\tHEAD"))
                .map(str::to_owned))
        })
        .await
    }

    async fn files(
        &self,
        repo: &str,
        commit: &str,
        suffix: &str,
    ) -> Result<Vec<(String, Vec<u8>)>, ForgeError> {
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
            let tree = git(&dir, &["ls-tree", "-r", "-z", commit], None, None).await?;
            let mut files = Vec::new();
            for entry in tree.split(|&byte| byte == 0) {
                // `<mode> <type> <object>\t<path>`. Only a mode of 100 is a file: a symbolic link (120) is not, as the
                // Python import skips one, and a submodule (160) has no bytes here.
                let entry = String::from_utf8_lossy(entry);
                let Some((meta, path)) = entry.split_once('\t') else {
                    continue;
                };
                let (_, object) = meta.rsplit_once(' ').unwrap_or_default();
                let tail = path.get(path.len().saturating_sub(suffix.len())..);
                if !meta.starts_with("100")
                    || !tail.is_some_and(|tail| tail.eq_ignore_ascii_case(suffix))
                {
                    continue;
                }
                let bytes = git(&dir, &["cat-file", "blob", object], None, None).await?;
                files.push((path.to_owned(), bytes));
            }
            Ok(files)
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
    "UPDATE work.artifacts SET commit = $2 WHERE run_id = $1 AND commit IS NULL";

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
    let commit = forge
        .commit(
            repo(run.area.as_deref()),
            &run.goal.to_string(),
            &files,
            &message,
        )
        .await?;
    store
        .shared(async |transaction| {
            transaction
                .execute(COMMITTED, &[&run.run.0, &commit])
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
