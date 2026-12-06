//! The forge, where a run's files are kept (lina#1472) and the Desk's repositories live (lina#1422). A proven run's
//! files are staged in the core's data folder (crate::artifacts) until [`drive`] commits them under the goal's folder
//! of the area's repository; the forge copy is then the original, the row keeps the repository and the commit, and the
//! staged copy goes. When a goal's area is set or changed (lina#1408, lina#1548), [`drive`] moves its files from the
//! repository they are in, the inbox or the previous area, to the area's. Every write to the forge is
//! [`Forge::commit`]. Callers hand it repositories, paths and commits already checked. The forge also keeps the
//! wiki's page files, in the [`BRAIN`] repository that the brain's index reads
//! (lina#1032).

use std::collections::{HashMap, HashSet};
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
use crate::large_files::{Pointer, Sha256};
use crate::store::{Store, StoreError};
use crate::turn;
use crate::work::RunId;

/// The repository of a goal with no area: the Desk's inbox.
pub const INBOX: &str = "inbox";

/// The one brain repository: the wiki's page files, which the brain's index follows (crate::brain).
pub const BRAIN: &str = "brain";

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

/// Git's own words for a URL that names no repository. A forge that is down, or that refuses the core, says something
/// else, so the Desk can skip a repository the forge has not got and still fail when the forge itself is unreachable.
pub fn repository_absent(error: &ForgeError) -> bool {
    let ForgeError::Git(_, detail) = error else {
        return false;
    };
    let detail = detail.to_ascii_lowercase();
    // `file://` says the path is not a repository. A remote says the repository was not found, with the URL between
    // the two words, or that it does not exist.
    detail.contains("does not appear to be a git repository")
        || detail.contains("not found")
        || detail.contains("does not exist")
}

/// Who a commit is by.
#[derive(Clone)]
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

/// A folder or file at the head of a repository, as the Desk lists it (lina#1918).
pub struct Listed {
    pub path: String,
    /// Unix epoch seconds of the last commit that changed it; for a folder, the newest of the files under it.
    pub changed_at: i64,
    pub kind: ListedKind,
}

pub enum ListedKind {
    Folder,
    File {
        /// In bytes; for a large-file pointer, the size of the file it points to.
        size: u64,
        /// The author of the last commit that changed it.
        changed_by: Author,
    },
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
    /// Writes each `(path, bytes)` where the head has no file at the path; a file there stays as it is.
    Add(&'a [(String, Vec<u8>)]),
    /// Takes out each path whose file at the head holds these bytes; any other file stays.
    Remove(&'a [(String, Vec<u8>)]),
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
    /// case and taking `query` literally. A pointer's own lines are not searched.
    fn search(
        &self,
        repo: &str,
        query: &str,
    ) -> impl Future<Output = Result<Vec<Hit>, ForgeError>> + Send;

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

    /// Every pointer in any commit of any ref of `repo`. The clone fetches only blobs of a pointer's size, so a large
    /// blob already in the history costs nothing here.
    pub async fn pointers(&self, repo: &str) -> Result<Vec<Pointer>, ForgeError> {
        let url = self.url(repo);
        self.scratched(async |scratch| {
            let filter = format!("--filter=blob:limit={POINTER_MAX}");
            let args = ["clone", "--quiet", "--mirror", &filter, "--", &url, "repo"];
            git(scratch, &args, None, &[]).await?;
            let dir = scratch.join("repo");
            let check = "--batch-check=%(objectname) %(objecttype) %(objectsize)";
            let listed = git(&dir, &["cat-file", "--batch-all-objects", check], None, &[]).await?;
            let small: String = String::from_utf8_lossy(&listed)
                .lines()
                .filter_map(|listed| {
                    let (object, rest) = listed.split_once(' ')?;
                    let size: u64 = rest.strip_prefix("blob ")?.parse().ok()?;
                    (size <= POINTER_MAX).then(|| format!("{object}\n"))
                })
                .collect();
            let pointers = pointers_among(&dir, &small).await?;
            Ok(pointers.into_values().collect())
        })
        .await
    }

    /// Every folder and file at the head of the default branch of `repo`, in git's path order, with each file's size
    /// and last change; none while it is empty. Two clones run at once, each with its one read: one of every commit and
    /// tree for one `log` pass, and one of the head's contents for one `ls-tree` with sizes, so no file costs a call of
    /// its own. A commit that lands between the two clones gives them different heads, and the listing is read again.
    pub async fn listing(&self, repo: &str) -> Result<Vec<Listed>, ForgeError> {
        let url = self.url(repo);
        loop {
            let read = self
                .scratched(async |scratch| {
                    let (history, contents) = (scratch.join("history"), scratch.join("contents"));
                    tokio::fs::create_dir(&history).await?;
                    tokio::fs::create_dir(&contents).await?;
                    let ((head, log), (contents_head, files)) =
                        tokio::try_join!(changes(&history, &url), head_files(&contents, &url))?;
                    if head != contents_head {
                        return Ok(None);
                    }
                    listed(files, &log).map(Some)
                })
                .await?;
            if let Some(listed) = read {
                return Ok(listed);
            }
        }
    }
}

/// The pointers among the blobs named in `objects`, one object id a line, by object id.
async fn pointers_among(dir: &Path, objects: &str) -> Result<HashMap<String, Pointer>, ForgeError> {
    let mut pointers = HashMap::new();
    if objects.is_empty() {
        return Ok(pointers);
    }
    // `<object> blob <size>\n<bytes>\n` for each blob named.
    let batch = git(dir, &["cat-file", "--batch"], Some(objects.as_bytes()), &[]).await?;
    let mut rest = &batch[..];
    while let Some(end) = rest.iter().position(|&byte| byte == b'\n') {
        let header = String::from_utf8_lossy(&rest[..end]);
        let (object, size) = header
            .split_once(' ')
            .and_then(|(object, rest)| {
                Some((object, rest.rsplit(' ').next()?.parse::<usize>().ok()?))
            })
            .ok_or_else(|| ForgeError::Git("cat-file".to_owned(), header.to_string()))?;
        let bytes = rest
            .get(end + 1..end + 1 + size)
            .ok_or(ForgeError::Missing)?;
        if let Some(pointer) = Pointer::parse(bytes) {
            pointers.insert(object.to_owned(), pointer);
        }
        rest = rest.get(end + 2 + size..).unwrap_or_default();
    }
    Ok(pointers)
}

/// A blob of this many bytes can be a pointer: only the digits of the size it names change a pointer's length.
fn pointer_sized(bytes: u64) -> bool {
    let length = |size| {
        Pointer {
            sha256: Sha256([0; 32]),
            size,
        }
        .bytes()
        .len() as u64
    };
    (length(0)..=length(u64::MAX)).contains(&bytes)
}

/// A bare clone of the default branch of `url` as `<dir>/repo`, `how` deep, for [`Git::listing`] alone. It is gone when
/// the listing ends, so it waits on no write to the disk and takes no hook samples: on a slow disk that wait was most
/// of the read. [`Git::listing`] is held to the time of [`Forge::tree`], whose clone keeps git's own settings (lina#1957).
async fn listing_clone(dir: &Path, url: &str, how: &str) -> Result<PathBuf, ForgeError> {
    let args = [
        "clone",
        "--quiet",
        "--bare",
        "--config",
        "core.fsync=none",
        "--template=",
        how,
        "--no-tags",
        "--single-branch",
        "--",
        url,
        "repo",
    ];
    git(dir, &args, None, &[]).await?;
    Ok(dir.join("repo"))
}

/// The head of a clone of `url` made in `dir` with every commit and tree, and the `log --name-status -z` of the head
/// whose commits start with `\x01<commit>\x1f<at>\x1f<name>\x1f<email>`, newest first; None and nothing while the
/// branch is unborn. The head is the log's first commit, so the read waits on no process of its own for it.
async fn changes(dir: &Path, url: &str) -> Result<(Option<String>, Vec<u8>), ForgeError> {
    let dir = listing_clone(dir, url, NO_CONTENTS).await?;
    // The clone holds the one branch, so `--all` is its head; an unborn branch gives no commit rather than an error.
    let args = [
        "log",
        "--all",
        "--first-parent",
        "--diff-merges=first-parent",
        "--no-renames",
        "--name-status",
        "-z",
        "--format=%x01%H%x1f%at%x1f%an%x1f%ae",
    ];
    let log = git(&dir, &args, None, &[]).await?;
    let head = log
        .strip_prefix(b"\x01")
        .and_then(|log| log.split(|byte| *byte == 0x1f).next())
        .map(|head| String::from_utf8_lossy(head).into_owned());
    Ok((head, log))
}

/// The head of a shallow clone of `url` made in `dir`, and each folder and file at it, in git's path order, with each
/// file's size: for a pointer, the size of the file it points to. A folder's size is 0.
async fn head_files(
    dir: &Path,
    url: &str,
) -> Result<(Option<String>, Vec<(String, EntryKind, u64)>), ForgeError> {
    let dir = listing_clone(dir, url, "--depth=1").await?;
    let verify = ["rev-parse", "--quiet", "--verify", "HEAD^{commit}"];
    let Ok(head) = line(&dir, &verify, None, &[]).await else {
        return Ok((None, Vec::new()));
    };
    let listed = git(&dir, &["ls-tree", "-r", "-t", "-l", "-z", &head], None, &[]).await?;
    // `<mode> <type> <object> <size>\t<path>`, the size padded with spaces and `-` for a folder.
    let entries: Vec<(String, EntryKind, String, u64)> = listed
        .split(|byte| *byte == 0)
        .filter_map(|entry| {
            let entry = String::from_utf8_lossy(entry);
            let (meta, path) = entry.split_once('\t')?;
            let mut fields = meta.split_ascii_whitespace().skip(1);
            let kind = match fields.next()? {
                "tree" => EntryKind::Folder,
                "blob" => EntryKind::File,
                // A submodule, which is not the Desk's.
                _ => return None,
            };
            let object = fields.next()?.to_owned();
            let size = fields.next()?.parse().unwrap_or_default();
            Some((path.to_owned(), kind, object, size))
        })
        .collect();
    let small: String = entries
        .iter()
        .filter(|(_, kind, _, size)| matches!(kind, EntryKind::File) && pointer_sized(*size))
        .map(|(_, _, object, _)| format!("{object}\n"))
        .collect();
    let pointers = pointers_among(&dir, &small).await?;
    // Removed while the history is still read, so the listing does not wait for it; [`Git::scratched`] removes it
    // when this fails.
    tokio::fs::remove_dir_all(&dir).await?;
    let files = entries
        .into_iter()
        .map(|(path, kind, object, size)| {
            let size = pointers.get(&object).map_or(size, |pointer| pointer.size);
            (path, kind, size)
        })
        .collect();
    Ok((Some(head), files))
}

/// [`Git::listing`] from the head's folders and files of [`head_files`] and the head's log of [`changes`].
fn listed(entries: Vec<(String, EntryKind, u64)>, log: &[u8]) -> Result<Vec<Listed>, ForgeError> {
    // The newest commit that changed each file of the head. Walking the first parents and diffing each merge with its
    // first parent, every file of the head is named by some commit.
    let mut changes: HashMap<&str, Option<(i64, Author)>> = entries
        .iter()
        .filter(|(_, kind, _)| matches!(kind, EntryKind::File))
        .map(|(path, ..)| (path.as_str(), None))
        .collect();
    let mut commit: Option<(i64, &str, &str)> = None;
    // A path is the token right after a change's one-letter status, taken as it is, so no name is read as a header or
    // a status. A commit's first status has a newline before it.
    let mut path_next = false;
    let log = String::from_utf8_lossy(log);
    for token in log.split('\0') {
        if std::mem::take(&mut path_next) {
            if let (Some(slot @ None), Some((at, name, email))) = (changes.get_mut(token), commit) {
                *slot = Some((
                    at,
                    Author {
                        name: name.to_owned(),
                        email: email.to_owned(),
                    },
                ));
            }
        } else if let [b'A'..=b'Z'] | [b'\n', b'A'..=b'Z'] = token.as_bytes() {
            path_next = true;
        } else if let Some(header) = token.strip_prefix('\x01') {
            let mut fields = header.splitn(4, '\x1f').skip(1);
            let (Some(at), Some(name), Some(email)) = (fields.next(), fields.next(), fields.next())
            else {
                return Err(ForgeError::Git("log".to_owned(), header.to_owned()));
            };
            let at = at
                .parse()
                .map_err(|_| ForgeError::Git("log".to_owned(), header.to_owned()))?;
            commit = Some((at, name, email));
        } else if !token.is_empty() {
            return Err(ForgeError::Git("log".to_owned(), token.to_owned()));
        }
    }

    let changes: HashMap<&str, (i64, Author)> = changes
        .into_iter()
        .map(|(path, change)| {
            let missing = || ForgeError::Git("log".to_owned(), format!("no commit changed {path}"));
            Ok((path, change.ok_or_else(missing)?))
        })
        .collect::<Result<_, ForgeError>>()?;
    let mut folders: HashMap<&str, i64> = HashMap::new();
    for (path, (at, _)) in &changes {
        for (end, _) in path.match_indices('/') {
            let newest = folders.entry(&path[..end]).or_insert(*at);
            *newest = (*newest).max(*at);
        }
    }
    Ok(entries
        .iter()
        .map(|(path, kind, size)| {
            if matches!(kind, EntryKind::Folder) {
                return Listed {
                    path: path.clone(),
                    // Only a folder that holds nothing but a submodule has no file under it.
                    changed_at: folders.get(path.as_str()).copied().unwrap_or_default(),
                    kind: ListedKind::Folder,
                };
            }
            let (at, author) = &changes[path.as_str()];
            Listed {
                path: path.clone(),
                changed_at: *at,
                kind: ListedKind::File {
                    size: *size,
                    changed_by: author.clone(),
                },
            }
        })
        .collect())
}

/// A pointer is at most this many bytes: its three lines with the largest size in decimal.
const POINTER_MAX: u64 = 128;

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
    let stdin = child.stdin.take();
    // Written while the output is read: a command that answers each line, such as `cat-file --batch`, stops reading
    // once its output fills the pipe. Dropping stdin at the end is the end of the input.
    let write = async {
        if let (Some(mut stdin), Some(input)) = (stdin, input) {
            stdin.write_all(input).await?;
        }
        Ok::<(), io::Error>(())
    };
    let (written, output) = tokio::time::timeout(GIT_LIMIT, async {
        tokio::join!(write, child.wait_with_output())
    })
    .await
    .map_err(|_| ForgeError::Timeout(name.clone()))?;
    let output = output?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(ForgeError::Git(name, stderr));
    }
    written?;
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

/// The files of an `ls-tree -r -z -l` listing whose name holds `lowered`, and the object of each file short enough to be
/// a pointer, by its path.
fn names(listed: &[u8], lowered: &str) -> (Vec<Hit>, HashMap<String, String>) {
    let longest = Pointer {
        sha256: Sha256([0; 32]),
        size: u64::MAX,
    }
    .bytes()
    .len();
    let mut hits = Vec::new();
    let mut small = HashMap::new();
    for entry in listed.split(|byte| *byte == 0) {
        // `<mode> <type> <object> <size>\t<path>`, the size padded with spaces.
        let entry = String::from_utf8_lossy(entry);
        let Some((meta, path)) = entry.split_once('\t') else {
            continue;
        };
        let name = path.rsplit('/').next().unwrap_or_default();
        if name.to_lowercase().contains(lowered) {
            hits.push(Hit {
                path: path.to_owned(),
                line: None,
                text: None,
            });
        }
        let mut fields = meta.split_ascii_whitespace().skip(2);
        if let (Some(object), Some(size)) = (fields.next(), fields.next())
            && size.parse().is_ok_and(|size: usize| size <= longest)
        {
            small.insert(path.to_owned(), object.to_owned());
        }
    }
    (hits, small)
}

/// `lines` without those of a pointer. Only a file of `small` can be one, so no other is read.
async fn outside_pointers(
    dir: &Path,
    small: &HashMap<String, String>,
    mut lines: Vec<Hit>,
) -> Result<Vec<Hit>, ForgeError> {
    let objects: HashSet<&String> = lines
        .iter()
        .filter_map(|hit| small.get(&hit.path))
        .collect();
    let mut pointers = HashSet::new();
    for object in objects {
        let bytes = git(dir, &["cat-file", "blob", object], None, &[]).await?;
        if Pointer::parse(&bytes).is_some() {
            pointers.insert(object);
        }
    }
    lines.retain(|hit| {
        !small
            .get(&hit.path)
            .is_some_and(|object| pointers.contains(object))
    });
    Ok(lines)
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
                // Decided in the clone that pushes: the push is not forced, so the head it checked is the head it moves.
                let (files, add) = match change {
                    Change::Write(files) => (files, false),
                    Change::Add(files) => (files, true),
                    Change::Remove(files) => {
                        for (path, bytes) in files {
                            let Some(head) = &head else { break };
                            let oid =
                                line(&dir, &["hash-object", "--stdin"], Some(bytes), &[]).await?;
                            let at = format!("{head}:{path}");
                            let verify = ["rev-parse", "--quiet", "--verify", &at];
                            if line(&dir, &verify, None, &[]).await.ok() == Some(oid) {
                                git(&dir, &["rm", "-q", "--cached", "--", path], None, &index)
                                    .await?;
                            }
                        }
                        (&[][..], false)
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
                    if add && !listed.is_empty() {
                        continue;
                    }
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
            let listed = git(&dir, &["ls-tree", "-r", "-z", "-l", "HEAD"], None, &[]).await?;
            let (mut hits, small) = names(&listed, &query.to_lowercase());
            let args = ["grep", "-n", "-I", "-i", "-F", "-z", "-e", query, "HEAD"];
            let found = match git(&dir, &args, None, &[]).await {
                Ok(found) => found,
                // grep exits 1 with nothing on stderr when no line matched.
                Err(ForgeError::Git(_, stderr)) if stderr.is_empty() => Vec::new(),
                Err(error) => return Err(error),
            };
            let mut lines = Vec::new();
            for found in found.split(|byte| *byte == b'\n') {
                // `HEAD:<path>\0<line>\0<text>`
                let mut parts = found.splitn(3, |byte| *byte == 0);
                let (Some(path), Some(line), Some(text)) =
                    (parts.next(), parts.next(), parts.next())
                else {
                    continue;
                };
                let path = path.strip_prefix(b"HEAD:").unwrap_or(path);
                lines.push(Hit {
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
            hits.extend(outside_pointers(&dir, &small, lines).await?);
            Ok(hits)
        })
        .await
    }

    async fn head(&self, repo: &str) -> Result<Option<String>, ForgeError> {
        let url = self.url(repo);
        self.scratched(async |scratch| {
            let listed = git(scratch, &["ls-remote", "--", &url, "HEAD"], None, &[]).await?;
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
            git(scratch, &["init", "--quiet", "--bare", "repo"], None, &[]).await?;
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
            git(&dir, &args, None, &[]).await?;
            let tree = git(&dir, &["ls-tree", "-r", "-z", commit], None, &[]).await?;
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
                let bytes = git(&dir, &["cat-file", "blob", object], None, &[]).await?;
                files.push((path.to_owned(), bytes));
            }
            Ok(files)
        })
        .await
    }
}

/// The runs of a task of another kind than code that ended `proven` or `accepted` and have a file with no commit: the
/// run, its goal, the goal's area and the task's title, and the names, hashes and, for a large file, sizes of those files.
const UNCOMMITTED: &str = "SELECT r.run_id, g.goal_id, g.area, t.title,
        array_agg(a.name ORDER BY a.name), array_agg(a.sha256 ORDER BY a.name),
        array_agg(CASE WHEN a.large THEN a.bytes END ORDER BY a.name)
    FROM work.artifacts a JOIN work.runs r USING (run_id) JOIN work.tasks t USING (task_id)
    JOIN work.goals g USING (goal_id)
    WHERE a.commit IS NULL AND r.state IN ('proven', 'accepted') AND t.kind <> 'code'
    GROUP BY r.run_id, g.goal_id, g.area, t.title, r.state_at
    ORDER BY r.state_at";

const COMMITTED: &str =
    "UPDATE work.artifacts SET repo = $2, commit = $3 WHERE run_id = $1 AND commit IS NULL";

/// The goals among `$1` that have an area: those whose folder in the inbox repository moves to their area's.
const MOVING: &str = "SELECT goal_id, area FROM work.goals WHERE goal_id = ANY($1) AND area IS NOT NULL ORDER BY goal_id";

/// A goal whose area is set and whose rows still name a repository other than the inbox and other than that area.
/// The inbox pass owns the inbox, so this pass does not move it again.
const EARLIER: &str = "SELECT DISTINCT g.goal_id, g.area, a.repo
    FROM work.artifacts a
    JOIN work.runs r USING (run_id)
    JOIN work.tasks t USING (task_id)
    JOIN work.goals g ON g.goal_id = t.goal_id
    WHERE g.area IS NOT NULL AND a.repo <> $1 AND a.repo <> g.area
    ORDER BY 1, 3";

/// The goal's rows in `$2` with these names and hashes now name `$4` of `$3`.
const MOVED: &str = "UPDATE work.artifacts a SET repo = $3, commit = $4
    FROM work.runs r JOIN work.tasks t USING (task_id)
    WHERE a.run_id = r.run_id AND t.goal_id = $1 AND a.repo = $2
      AND (a.name, a.sha256) IN (SELECT * FROM unnest($5::text[], $6::bytea[]))";

/// One run whose files wait for their commit.
struct Uncommitted {
    run: RunId,
    goal: Uuid,
    area: Option<String>,
    title: String,
    files: Vec<RunFile>,
}

struct RunFile {
    name: String,
    sha256: Vec<u8>,
    /// The size of a large file, whose bytes are an object of the large-file store; None for a staged file.
    large: Option<i64>,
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
                    let large: Vec<Option<i64>> = row.get(6);
                    Uncommitted {
                        run: RunId(row.get(0)),
                        goal: row.get(1),
                        area: row.get(2),
                        title: row.get(3),
                        files: names
                            .into_iter()
                            .zip(hashes)
                            .zip(large)
                            .map(|((name, sha256), large)| RunFile {
                                name,
                                sha256,
                                large,
                            })
                            .collect(),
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
    // Every pass looks at the inbox, so a file saved to a goal's folder there at any time moves on the next pass.
    let folders: Vec<Uuid> = match forge.tree(INBOX).await {
        Ok(entries) => entries
            .into_iter()
            .filter(|entry| matches!(entry.kind, EntryKind::Folder))
            .filter_map(|entry| Uuid::parse_str(&entry.path).ok())
            .collect(),
        Err(error) => {
            eprintln!("lina-core: reading the inbox: {error}");
            Vec::new()
        }
    };
    move_inbox(store, forge, folders).await;
    // The inbox pass owns the inbox. This pass moves a goal whose rows, or whose folder, still name an earlier area.
    move_from_previous_area(store, forge).await;
}

/// Moves each goal folder the inbox holds into that goal's area. An empty list writes nothing.
async fn move_inbox(store: &Store, forge: &impl Forge, folders: Vec<Uuid>) {
    if folders.is_empty() {
        return;
    }
    let goals = store
        .shared(async |transaction| {
            Ok(transaction
                .query(MOVING, &[&folders])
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
        match move_files(store, forge, *goal, INBOX, area).await {
            Ok(left) if !left.is_empty() => eprintln!(
                "lina-core: goal {goal}: left in the inbox, as {area} holds other bytes there: {}",
                left.join(", ")
            ),
            Ok(_) => {}
            Err(error) => eprintln!("lina-core: goal {goal}: the move to {area}: {error}"),
        }
    }
}

/// Moves each goal whose rows still name a repository other than the inbox and other than its area.
async fn move_from_previous_area(store: &Store, forge: &impl Forge) {
    let moves = store
        .shared(async |transaction| {
            Ok(transaction
                .query(EARLIER, &[&INBOX])
                .await?
                .iter()
                .map(|row| {
                    (
                        row.get::<_, Uuid>(0),
                        row.get::<_, String>(1),
                        row.get::<_, String>(2),
                    )
                })
                .collect::<Vec<_>>())
        })
        .await;
    let moves = match moves {
        Ok(moves) => moves,
        Err(error) => return turn::report(&error),
    };
    for (goal, area, source) in &moves {
        match move_files(store, forge, *goal, source, area).await {
            Ok(left) if !left.is_empty() => eprintln!(
                "lina-core: goal {goal}: left in {source}, as {area} holds other bytes there: {}",
                left.join(", ")
            ),
            Ok(_) => {}
            Err(error) => {
                eprintln!("lina-core: goal {goal}: the move from {source} to {area}: {error}")
            }
        }
    }
    // A folder the Desk saved has no artifact row, so the query above cannot see it. The inventory still names the
    // repository, and its tree does.
    move_folders_still_there(store, forge).await;
}

const PLACED: &str = "SELECT goal_id, area FROM work.goals WHERE area IS NOT NULL";

/// Moves each goal folder that an area repository still holds and whose goal now names another area.
async fn move_folders_still_there(store: &Store, forge: &impl Forge) {
    let repos = match store
        .shared(async |transaction| crate::work::area_repos(transaction).await)
        .await
    {
        Ok(repos) => repos,
        Err(error) => return turn::report(&error),
    };
    let goals = match store
        .shared(async |transaction| {
            Ok(transaction
                .query(PLACED, &[])
                .await?
                .iter()
                .map(|row| (row.get::<_, Uuid>(0), row.get::<_, String>(1)))
                .collect::<HashMap<_, _>>())
        })
        .await
    {
        Ok(goals) => goals,
        Err(error) => return turn::report(&error),
    };
    for repo in repos {
        let entries = match forge.tree(&repo).await {
            Ok(entries) => entries,
            Err(error) => {
                eprintln!("lina-core: reading {repo}: {error}");
                continue;
            }
        };
        for entry in entries {
            if !matches!(entry.kind, EntryKind::Folder) {
                continue;
            }
            let Ok(goal) = Uuid::parse_str(&entry.path) else {
                continue;
            };
            let Some(area) = goals.get(&goal) else {
                continue;
            };
            if area == &repo {
                continue;
            }
            match move_files(store, forge, goal, &repo, area).await {
                Ok(left) if !left.is_empty() => eprintln!(
                    "lina-core: goal {goal}: left in {repo}, as {area} holds other bytes there: {}",
                    left.join(", ")
                ),
                Ok(_) => {}
                Err(error) => {
                    eprintln!("lina-core: goal {goal}: the move from {repo} to {area}: {error}")
                }
            }
        }
    }
}

/// Moves the files of the goal's folder in `from` to the area's repository by their bytes, never by time or order,
/// and returns the paths it leaves in `from`. Under the forge's lock:
///
/// 1. It reads the files of the goal's folder at `from`'s head.
/// 2. One commit in the area's repository adds each file where the area has no file at its path, and names the
///    source commit it came from. Where the area holds other bytes, the area's file stays, and so does the source's.
/// 3. The goal's rows whose name and bytes now stand in the area name the area's commit.
/// 4. One commit takes out of `from` each file whose bytes at `from`'s head, read again in that commit's own clone,
///    equal the bytes now in the area, and names the area's commit. Any other file stays.
///
/// Steps 2 and 4 decide in the clone that pushes, so a save that lands between steps, from the Desk or from outside
/// the core, is neither overwritten nor removed. Each step is safe to run again.
async fn move_files(
    store: &Store,
    forge: &impl Forge,
    goal: Uuid,
    from: &str,
    area: &str,
) -> Result<Vec<String>, CommitError> {
    // The same repository is not a move. An add would change nothing, and the remove would delete the files.
    if from == area {
        return Ok(Vec::new());
    }
    let writes = forge.lock().await;
    let folder = goal.to_string();
    let prefix = format!("{folder}/");
    let paths: Vec<String> = forge
        .tree(from)
        .await?
        .into_iter()
        .filter(|entry| matches!(entry.kind, EntryKind::File) && entry.path.starts_with(&prefix))
        .map(|entry| entry.path)
        .collect();
    if paths.is_empty() {
        return Ok(Vec::new());
    }
    let source = forge.history(from, &folder).await?.swap_remove(0).commit;
    let mut files = Vec::new();
    for path in paths {
        let bytes = forge.read(from, Some(&source), &path).await?;
        files.push((path, bytes));
    }
    let core = Author::core();
    let message = format!("Move {folder} from {from} {source}");
    let moved = forge
        .commit_held(&writes, area, Change::Add(&files), &core, &message)
        .await?;
    let (mut same, mut left) = (Vec::new(), Vec::new());
    for (path, bytes) in files {
        match forge.read(area, Some(&moved), &path).await {
            Ok(there) if there == bytes => same.push((path, bytes)),
            Ok(_) | Err(ForgeError::Missing) => left.push(path),
            Err(error) => return Err(error.into()),
        }
    }
    // A large file's row has the hash of the object its pointer names.
    let (names, hashes): (Vec<&str>, Vec<Vec<u8>>) = same
        .iter()
        .map(|(path, bytes)| {
            let sha256 = Pointer::parse(bytes)
                .map_or_else(|| artifacts::sha256(bytes), |pointer| pointer.sha256.0);
            (&path[prefix.len()..], sha256.to_vec())
        })
        .unzip();
    store
        .shared(async |transaction| {
            transaction
                .execute(MOVED, &[&goal, &from, &area, &moved, &names, &hashes])
                .await?;
            Ok(())
        })
        .await?;
    let message = format!("Move {folder} to {area} {moved}");
    forge
        .commit_held(&writes, from, Change::Remove(&same), &core, &message)
        .await?;
    Ok(left)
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
    for file in &run.files {
        // A large file is never staged: its pointer goes in place of the bytes.
        let bytes = match file.large {
            Some(size) => Pointer {
                sha256: Sha256(
                    file.sha256[..]
                        .try_into()
                        .expect("a stored sha256 is 32 bytes"),
                ),
                size: size.cast_unsigned(),
            }
            .bytes(),
            None => tokio::fs::read(artifacts::blob(home, run.run, &file.sha256)).await?,
        };
        files.push((path(run.goal, &file.name), bytes));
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
    // A run with only large files has no staged folder.
    if let Err(error) = tokio::fs::remove_dir_all(&staged).await
        && error.kind() != io::ErrorKind::NotFound
    {
        eprintln!(
            "lina-core: run {}: removing the staged files: {error}",
            run.run.0
        );
    }
    Ok(())
}
