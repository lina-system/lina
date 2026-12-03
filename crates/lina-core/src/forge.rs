//! The forge, where a run's files are kept (lina#1472) and the Desk's repositories live (lina#1422). A proven run's
//! files are staged in the core's data folder (crate::artifacts) until [`drive`] commits them under the goal's folder
//! of the area's repository; the forge copy is then the original, the row keeps the repository and the commit, and the
//! staged copy goes. When a goal with no area gets one (lina#1408), [`drive`] moves its files from the inbox repository
//! to the area's. Every write to the forge is [`Forge::commit`]. Callers hand it repositories, paths and commits already checked.

use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::io::AsyncWriteExt as _;
use tokio::process::Command;
use tokio::sync::{Mutex, MutexGuard};
use uuid::Uuid;

use crate::artifacts;
use crate::store::{Store, StoreError};
use crate::turn;
use crate::work::RunId;

/// The repository of a goal with no area: the Desk's inbox.
pub const INBOX: &str = "inbox";

/// The longest one git command may take, so a forge that hangs holds no pass for good.
const GIT_LIMIT: Duration = Duration::from_secs(120);

/// The email of the core's own commits, which tells them from the person's.
const CORE_EMAIL: &str = "lina@localhost";

/// The longest line of a text hit, in characters.
const HIT_CHARS: usize = 200;

#[derive(Debug, thiserror::Error)]
pub enum ForgeError {
    #[error("git {0} failed: {1}")]
    Git(String, String),
    #[error("git {0} took longer than {GIT_LIMIT:?}")]
    Timeout(String),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("the repository has no such file or version")]
    Missing,
}

/// Who a commit is by.
pub struct Author {
    pub name: String,
    pub email: String,
}

impl Author {
    /// The core itself, which commits what the agents made.
    pub fn core() -> Self {
        Self {
            name: "LINA".to_owned(),
            email: CORE_EMAIL.to_owned(),
        }
    }

    pub fn is_core(&self) -> bool {
        self.email == CORE_EMAIL
    }
}

pub enum EntryKind {
    Folder,
    File,
}

/// A folder or file of a repository, by its path from the root.
pub struct Entry {
    pub path: String,
    pub kind: EntryKind,
}

/// A commit that changed a file.
pub struct Version {
    pub commit: String,
    /// Unix epoch seconds.
    pub at: i64,
    pub author: Author,
    pub message: String,
}

/// `line` and `text` are None for a file whose name matched.
pub struct Hit {
    pub path: String,
    pub line: Option<u64>,
    pub text: Option<String>,
}

/// What one commit does to the tree.
pub enum Change<'a> {
    /// Writes each `(path, bytes)`.
    Write(&'a [(String, Vec<u8>)]),
    /// Takes the folder at this path out of the tree.
    Remove(&'a str),
}

/// While it is held, no other write of this core reaches the forge, in any repository.
pub struct Writes<'a> {
    _held: MutexGuard<'a, ()>,
}

pub trait Forge: Sync {
    /// Waits until no other write of this core is under way, in any repository, and keeps them out until it is dropped.
    fn lock(&self) -> impl Future<Output = Writes<'_>> + Send;

    /// [`Forge::commit`] for a caller that holds the lock, as one that reads before it writes does.
    fn commit_held(
        &self,
        writes: &Writes<'_>,
        repo: &str,
        change: Change<'_>,
        author: &Author,
        message: &str,
    ) -> impl Future<Output = Result<String, ForgeError>> + Send;

    /// Makes the change on the default branch of `repo` in one commit by `author`, and returns the commit. When the
    /// change leaves the branch's tree as it is, it makes no commit and returns the branch's head.
    fn commit(
        &self,
        repo: &str,
        change: Change<'_>,
        author: &Author,
        message: &str,
    ) -> impl Future<Output = Result<String, ForgeError>> + Send {
        async move {
            let writes = self.lock().await;
            self.commit_held(&writes, repo, change, author, message)
                .await
        }
    }

    /// The bytes of `path` at `commit` of `repo`, or at the head of its default branch when None.
    fn read(
        &self,
        repo: &str,
        commit: Option<&str>,
        path: &str,
    ) -> impl Future<Output = Result<Vec<u8>, ForgeError>> + Send;

    /// Every folder and file at the head of the default branch of `repo`, in git's path order; none while it is empty.
    fn tree(&self, repo: &str) -> impl Future<Output = Result<Vec<Entry>, ForgeError>> + Send;

    /// The commits of the default branch of `repo` that changed `path`, newest first.
    fn history(
        &self,
        repo: &str,
        path: &str,
    ) -> impl Future<Output = Result<Vec<Version>, ForgeError>> + Send;

    /// git's unified diff of `path` from commit `from` to commit `to` of `repo`.
    fn diff(
        &self,
        repo: &str,
        path: &str,
        from: &str,
        to: &str,
    ) -> impl Future<Output = Result<String, ForgeError>> + Send;

    /// The files at the head of `repo` whose name holds `query`, then the lines of its text files that do, ignoring
    /// case and taking `query` literally.
    fn search(
        &self,
        repo: &str,
        query: &str,
    ) -> impl Future<Output = Result<Vec<Hit>, ForgeError>> + Send;
}

/// A forge reached by git: `url` names each repository with `{repo}`, and git signs in as the core's environment has it
/// set up. Each call works in a folder of its own under `scratch` and removes it.
pub struct Git {
    pub url: String,
    pub scratch: PathBuf,
    /// Where the inbox's head is checked out, for the agents' file tools.
    pub inbox: PathBuf,
    /// The core is the forge's one writer: held from a write's clone to its end, a write never loses its push to
    /// another write of this core, and the inbox's working copy has one writer.
    writes: Mutex<()>,
}

impl Git {
    /// The forge at `url`, working under the LINA home `home`.
    pub fn new(url: &str, home: &Path) -> Self {
        Self {
            url: url.to_owned(),
            scratch: home.join("forge"),
            inbox: home.join("desk").join("inbox"),
            writes: Mutex::new(()),
        }
    }

    fn url(&self, repo: &str) -> String {
        self.url.replace("{repo}", repo)
    }

    /// Makes `inbox` hold the files of the inbox's head, however a previous run left the folder.
    pub async fn check_out_inbox(&self) -> Result<(), ForgeError> {
        let _writes = self.writes.lock().await;
        self.check_out().await
    }

    /// [`Git::check_out_inbox`] for a caller that holds `writes`.
    async fn check_out(&self) -> Result<(), ForgeError> {
        let url = self.url(INBOX);
        let inbox = &self.inbox;
        tokio::fs::create_dir_all(inbox).await?;
        if !tokio::fs::try_exists(inbox.join(".git")).await? {
            git(inbox, &["init", "--quiet"], None, &[]).await?;
        }
        // git fails to fetch the head of an empty repository, which has nothing to check out.
        if git(inbox, &["ls-remote", "--", &url, "HEAD"], None, &[])
            .await?
            .is_empty()
        {
            return Ok(());
        }
        git(
            inbox,
            &["fetch", "--quiet", "--depth", "1", "--", &url],
            None,
            &[],
        )
        .await?;
        git(
            inbox,
            &["reset", "--quiet", "--hard", "FETCH_HEAD"],
            None,
            &[],
        )
        .await?;
        Ok(())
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

/// One git command in `dir` with `input` on its stdin and `envs` over the core's own; its stdout.
async fn git(
    dir: &Path,
    args: &[&str],
    input: Option<&[u8]>,
    envs: &[(&str, &OsStr)],
) -> Result<Vec<u8>, ForgeError> {
    let name = args[0].to_owned();
    let mut command = Command::new("git");
    command
        .current_dir(dir)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        // A path from a request is a path, never pathspec magic.
        .env("GIT_LITERAL_PATHSPECS", "1")
        .env("GIT_AUTHOR_NAME", "LINA")
        .env("GIT_AUTHOR_EMAIL", CORE_EMAIL)
        .env("GIT_COMMITTER_NAME", "LINA")
        .env("GIT_COMMITTER_EMAIL", CORE_EMAIL)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .envs(envs.iter().copied())
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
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
    envs: &[(&str, &OsStr)],
) -> Result<String, ForgeError> {
    let stdout = git(dir, args, input, envs).await?;
    Ok(String::from_utf8_lossy(&stdout).trim().to_owned())
}

/// A clone of every commit and tree and of no file's contents, which git fetches when a command needs one. A forge that
/// cannot filter sends a whole clone, which works the same.
const NO_CONTENTS: &str = "--filter=blob:none";

/// A bare clone of the default branch of `url` as `<scratch>/repo`, `how` deep; the clone and its head, None while the
/// branch is unborn.
async fn clone(
    scratch: &Path,
    url: &str,
    how: &str,
) -> Result<(PathBuf, Option<String>), ForgeError> {
    let args = [
        "clone",
        "--quiet",
        "--bare",
        how,
        "--no-tags",
        "--single-branch",
        "--",
        url,
        "repo",
    ];
    git(scratch, &args, None, &[]).await?;
    let dir = scratch.join("repo");
    let verify = ["rev-parse", "--quiet", "--verify", "HEAD^{commit}"];
    let head = line(&dir, &verify, None, &[]).await.ok();
    Ok((dir, head))
}

impl Forge for Git {
    async fn lock(&self) -> Writes<'_> {
        Writes {
            _held: self.writes.lock().await,
        }
    }

    async fn commit_held(
        &self,
        _writes: &Writes<'_>,
        repo: &str,
        change: Change<'_>,
        author: &Author,
        message: &str,
    ) -> Result<String, ForgeError> {
        let url = self.url(repo);
        let commit = self
            .scratched(async |scratch| {
                let (dir, head) = clone(scratch, &url, "--depth=1").await?;
                let index = scratch.join("index");
                let index = [("GIT_INDEX_FILE", index.as_os_str())];
                let branch = line(&dir, &["symbolic-ref", "HEAD"], None, &[]).await?;
                match &head {
                    Some(head) => git(&dir, &["read-tree", head], None, &index).await?,
                    None => git(&dir, &["read-tree", "--empty"], None, &index).await?,
                };
                let files = match change {
                    Change::Write(files) => files,
                    Change::Remove(folder) => {
                        let args = [
                            "rm",
                            "-q",
                            "-r",
                            "--cached",
                            "--ignore-unmatch",
                            "--",
                            folder,
                        ];
                        git(&dir, &args, None, &index).await?;
                        &[]
                    }
                };
                for (path, bytes) in files {
                    let oid =
                        line(&dir, &["hash-object", "-w", "--stdin"], Some(bytes), &[]).await?;
                    // A file that is executable on the branch stays executable.
                    let listed = match &head {
                        Some(head) => line(&dir, &["ls-tree", head, "--", path], None, &[]).await?,
                        None => String::new(),
                    };
                    let mode = if listed.starts_with("100755 ") {
                        "100755"
                    } else {
                        "100644"
                    };
                    let entry = format!("{mode},{oid},{path}");
                    let args = ["update-index", "--add", "--cacheinfo", &entry];
                    git(&dir, &args, None, &index).await?;
                }
                let tree = line(&dir, &["write-tree"], None, &index).await?;
                let mut args = vec!["commit-tree", &tree, "-m", message];
                if let Some(head) = &head {
                    let head_tree = format!("{head}^{{tree}}");
                    if line(&dir, &["rev-parse", &head_tree], None, &[]).await? == tree {
                        return Ok(head.clone());
                    }
                    args.extend(["-p", head]);
                }
                let by = [
                    ("GIT_AUTHOR_NAME", OsStr::new(&author.name)),
                    ("GIT_AUTHOR_EMAIL", OsStr::new(&author.email)),
                ];
                let commit = line(&dir, &args, None, &by).await?;
                // Not forced: a branch that moved since the clone refuses the push, and the next pass commits on its
                // head.
                let refspec = format!("{commit}:{branch}");
                git(&dir, &["push", "--quiet", "--", &url, &refspec], None, &[]).await?;
                Ok(commit)
            })
            .await?;
        // The forge holds the file whatever the check-out does; the next write or start checks out again.
        if repo == INBOX
            && let Err(error) = self.check_out().await
        {
            eprintln!("lina-core: checking out the inbox: {error}");
        }
        Ok(commit)
    }

    async fn read(
        &self,
        repo: &str,
        commit: Option<&str>,
        path: &str,
    ) -> Result<Vec<u8>, ForgeError> {
        let url = self.url(repo);
        self.scratched(async |scratch| {
            git(scratch, &["init", "--quiet", "--bare", "repo"], None, &[]).await?;
            let dir = scratch.join("repo");
            let wanted = commit.unwrap_or("HEAD");
            let args = [
                "fetch",
                "--quiet",
                "--depth",
                "1",
                "--no-tags",
                "--",
                &url,
                wanted,
            ];
            if let Err(error) = git(&dir, &args, None, &[]).await {
                // A forge that answers has no such commit, or no head at all.
                return match git(&dir, &["ls-remote", "--", &url], None, &[]).await {
                    Ok(_) => Err(ForgeError::Missing),
                    Err(_) => Err(error),
                };
            }
            let object = format!("FETCH_HEAD:{path}");
            git(&dir, &["cat-file", "blob", &object], None, &[])
                .await
                .map_err(|_| ForgeError::Missing)
        })
        .await
    }

    async fn tree(&self, repo: &str) -> Result<Vec<Entry>, ForgeError> {
        let url = self.url(repo);
        self.scratched(async |scratch| {
            let (dir, head) = clone(scratch, &url, NO_CONTENTS).await?;
            if head.is_none() {
                return Ok(Vec::new());
            }
            let listed = git(&dir, &["ls-tree", "-r", "-t", "-z", "HEAD"], None, &[]).await?;
            Ok(listed
                .split(|byte| *byte == 0)
                .filter_map(|entry| {
                    // `<mode> <type> <object>\t<path>`
                    let entry = String::from_utf8_lossy(entry);
                    let (meta, path) = entry.split_once('\t')?;
                    let kind = match meta.split(' ').nth(1)? {
                        "tree" => EntryKind::Folder,
                        "blob" => EntryKind::File,
                        // A submodule, which is not the Desk's.
                        _ => return None,
                    };
                    Some(Entry {
                        path: path.to_owned(),
                        kind,
                    })
                })
                .collect())
        })
        .await
    }

    async fn history(&self, repo: &str, path: &str) -> Result<Vec<Version>, ForgeError> {
        let url = self.url(repo);
        self.scratched(async |scratch| {
            let (dir, head) = clone(scratch, &url, NO_CONTENTS).await?;
            head.ok_or(ForgeError::Missing)?;
            let format = "--format=%H%x1f%at%x1f%an%x1f%ae%x1f%s";
            let log = git(&dir, &["log", "-z", format, "--", path], None, &[]).await?;
            let versions: Vec<Version> = log
                .split(|byte| *byte == 0)
                .filter_map(|record| {
                    let record = String::from_utf8_lossy(record);
                    let fields: Vec<&str> = record.splitn(5, '\x1f').collect();
                    let [commit, at, name, email, message] = fields[..] else {
                        return None;
                    };
                    Some(Version {
                        commit: commit.to_owned(),
                        at: at.parse().ok()?,
                        author: Author {
                            name: name.to_owned(),
                            email: email.to_owned(),
                        },
                        message: message.to_owned(),
                    })
                })
                .collect();
            if versions.is_empty() {
                return Err(ForgeError::Missing);
            }
            Ok(versions)
        })
        .await
    }

    async fn diff(
        &self,
        repo: &str,
        path: &str,
        from: &str,
        to: &str,
    ) -> Result<String, ForgeError> {
        let url = self.url(repo);
        self.scratched(async |scratch| {
            let (dir, head) = clone(scratch, &url, NO_CONTENTS).await?;
            head.ok_or(ForgeError::Missing)?;
            let diff = git(&dir, &["diff", from, to, "--", path], None, &[])
                .await
                .map_err(|_| ForgeError::Missing)?;
            Ok(String::from_utf8_lossy(&diff).into_owned())
        })
        .await
    }

    async fn search(&self, repo: &str, query: &str) -> Result<Vec<Hit>, ForgeError> {
        let url = self.url(repo);
        self.scratched(async |scratch| {
            // Text search reads every file's contents, so the clone holds them.
            let (dir, head) = clone(scratch, &url, "--depth=1").await?;
            if head.is_none() {
                return Ok(Vec::new());
            }
            let lowered = query.to_lowercase();
            let names = ["ls-tree", "-r", "-z", "--name-only", "HEAD"];
            let names = git(&dir, &names, None, &[]).await?;
            let mut hits: Vec<Hit> = names
                .split(|byte| *byte == 0)
                .map(String::from_utf8_lossy)
                .filter(|path| {
                    let name = path.rsplit('/').next().unwrap_or_default();
                    name.to_lowercase().contains(&lowered)
                })
                .map(|path| Hit {
                    path: path.into_owned(),
                    line: None,
                    text: None,
                })
                .collect();
            let args = ["grep", "-n", "-I", "-i", "-F", "-z", "-e", query, "HEAD"];
            let found = match git(&dir, &args, None, &[]).await {
                Ok(found) => found,
                // grep exits 1 with nothing on stderr when no line matched.
                Err(ForgeError::Git(_, stderr)) if stderr.is_empty() => Vec::new(),
                Err(error) => return Err(error),
            };
            for found in found.split(|byte| *byte == b'\n') {
                // `HEAD:<path>\0<line>\0<text>`
                let mut parts = found.splitn(3, |byte| *byte == 0);
                let (Some(path), Some(line), Some(text)) =
                    (parts.next(), parts.next(), parts.next())
                else {
                    continue;
                };
                let path = path.strip_prefix(b"HEAD:").unwrap_or(path);
                hits.push(Hit {
                    path: String::from_utf8_lossy(path).into_owned(),
                    line: String::from_utf8_lossy(line).parse().ok(),
                    text: Some(
                        String::from_utf8_lossy(text)
                            .chars()
                            .take(HIT_CHARS)
                            .collect(),
                    ),
                });
            }
            Ok(hits)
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

/// The goals given an area whose folder has not left the inbox repository yet.
const MOVING: &str =
    "SELECT goal_id, area FROM work.goals WHERE leaving_inbox_since IS NOT NULL ORDER BY goal_id";

/// The goal's rows in the inbox `$2` with these names and hashes now name `$4` of `$3`.
const MOVED: &str = "UPDATE work.artifacts a SET repo = $3, commit = $4
    FROM work.runs r JOIN work.tasks t USING (task_id)
    WHERE a.run_id = r.run_id AND t.goal_id = $1 AND a.repo = $2
      AND (a.name, a.sha256) IN (SELECT * FROM unnest($5::text[], $6::bytea[]))";

const LEFT: &str = "UPDATE work.goals SET leaving_inbox_since = NULL WHERE goal_id = $1";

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
    let goals = store
        .shared(async |transaction| {
            Ok(transaction
                .query(MOVING, &[])
                .await?
                .iter()
                .map(|row| (row.get::<_, Uuid>(0), row.get::<_, String>(1)))
                .collect::<Vec<_>>())
        })
        .await;
    let goals = match goals {
        Ok(goals) => goals,
        Err(error) => return turn::report(&error),
    };
    for (goal, area) in &goals {
        if let Err(error) = move_files(store, forge, *goal, area).await {
            eprintln!("lina-core: goal {goal}: the move to {area}: {error}");
        }
    }
}

/// Moves the goal's folder as the inbox repository holds it, the Desk's edits and added files with it, holding the
/// forge's lock from the first look to the last write, so no Desk save lands in either repository between them. Each
/// step is safe to run again: one commit adds the folder's files under the goal's folder of the area's repository and
/// names the inbox commit they came from, the rows whose bytes went there name that commit, and one commit takes the
/// folder out of the inbox's tree and names the area's commit. Once the goal has an area, a Desk write to its inbox
/// folder goes to the area (crate::serve::desk), so a pass that finds no folder in the inbox ends the move. When the
/// area holds a path with other bytes, the area's version stays unless [`inbox_newer`]. A row whose bytes did not move
/// keeps its inbox commit, which still holds them.
async fn move_files(
    store: &Store,
    forge: &impl Forge,
    goal: Uuid,
    area: &str,
) -> Result<(), CommitError> {
    let writes = forge.lock().await;
    let folder = goal.to_string();
    let prefix = format!("{folder}/");
    let under = |entries: Vec<Entry>| -> Vec<String> {
        entries
            .into_iter()
            .filter(|entry| {
                matches!(entry.kind, EntryKind::File) && entry.path.starts_with(&prefix)
            })
            .map(|entry| entry.path)
            .collect()
    };
    let paths = under(forge.tree(INBOX).await?);
    if paths.is_empty() {
        store
            .shared(async |transaction| {
                transaction.execute(LEFT, &[&goal]).await?;
                Ok(())
            })
            .await?;
        return Ok(());
    }
    let order: Vec<String> = forge
        .history(INBOX, &folder)
        .await?
        .into_iter()
        .map(|version| version.commit)
        .collect();
    let source = order[0].clone();
    let held = under(forge.tree(area).await?);
    let (mut files, mut names, mut hashes) = (Vec::new(), Vec::new(), Vec::new());
    for path in paths {
        let bytes = forge.read(INBOX, Some(&source), &path).await?;
        if held.contains(&path)
            && forge.read(area, None, &path).await? != bytes
            && !inbox_newer(forge, area, &folder, &order, &path).await?
        {
            continue;
        }
        names.push(path[prefix.len()..].to_owned());
        hashes.push(artifacts::sha256(&bytes).to_vec());
        files.push((path, bytes));
    }
    let core = Author::core();
    let message = format!("Move {folder} from {INBOX} {source}");
    let moved = forge
        .commit_held(&writes, area, Change::Write(&files), &core, &message)
        .await?;
    store
        .shared(async |transaction| {
            transaction
                .execute(MOVED, &[&goal, &INBOX, &area, &moved, &names, &hashes])
                .await?;
            Ok(())
        })
        .await?;
    let message = format!("Move {folder} to {area} {moved}");
    forge
        .commit_held(&writes, INBOX, Change::Remove(&folder), &core, &message)
        .await?;
    Ok(())
}

/// Whether the inbox's version of `path` came after the area's, by the commit graph and never by time: the area's newest
/// change of the path is a move's copy of the inbox commit it names, and the inbox changed the path after that commit.
/// `order` is the goal folder's history in the inbox, newest first; the inbox's default branch is one line of commits,
/// so it orders any two of them. Any other area version came after the goal got its area, or cannot be ordered: it
/// stays.
async fn inbox_newer(
    forge: &impl Forge,
    area: &str,
    folder: &str,
    order: &[String],
    path: &str,
) -> Result<bool, ForgeError> {
    let copied = format!("Move {folder} from {INBOX} ");
    let newest = forge.history(area, path).await?.swap_remove(0);
    let Some(source) = newest.message.strip_prefix(&copied) else {
        return Ok(false);
    };
    let changed = forge.history(INBOX, path).await?.swap_remove(0).commit;
    let at = |commit: &str| order.iter().position(|known| known == commit);
    Ok(matches!((at(&changed), at(source)), (Some(changed), Some(source)) if changed < source))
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
        files.push((path(run.goal, name), bytes));
    }
    let message = format!("{} (run {})", run.title, run.run.0);
    let repo = repo(run.area.as_deref());
    let commit = forge
        .commit(repo, Change::Write(&files), &Author::core(), &message)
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
