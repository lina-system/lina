//! Git's smart HTTP protocol for the nodes (lina#2084): a repository on the core's own machine read, and one branch of
//! it moved, by a node that has no path to the Forge. Who may ask for which repository and branch is decided by the
//! caller (`crate::serve`'s node routes); this module holds a push to the one branch it is given.

use std::io;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::process::Stdio;
use std::sync::{Arc, Weak};
use std::time::Duration;

use futures_util::{Stream, StreamExt as _, stream};
use rustix::process::{Pid, Signal, kill_process_group};
use tokio::io::{AsyncReadExt as _, AsyncSeekExt as _, AsyncWriteExt as _};
use tokio::process::Command;
use tokio::sync::{Mutex, OwnedMutexGuard};
use tokio::time::{Instant, timeout, timeout_at};
use uuid::Uuid;

use super::{
    ForgeError, GIT_LIMIT, Git, ScratchDir, Writes, command, git, git_in, line, trim_lossy,
};
use crate::goals::branch;
use crate::large_files::LARGEST;
use crate::process::kill_trees;

const CHUNK: usize = 64 * 1024;
/// The commands of a push come before its pack: one line for its one branch, and what the client can do.
const COMMANDS: usize = 16 * 1024;
/// A push of which nothing more comes for this long is given up. The node's git waits longer than this for an answer,
/// so a push made again after a lost connection still gets its turn.
const PUSH_STALL: Duration = Duration::from_secs(60);
/// The branch moves inside a transaction that holds the goals lock, so git has much less time for it than elsewhere.
/// The whole step ends within this and three times [`STOP_GRACE`], 16 seconds: git told to stop, then killed, then the
/// look at the branch.
const LAND_LIMIT: Duration = Duration::from_secs(10);
/// How long a git that was told to stop has to remove its lock files, before it is killed; then how long a killed one
/// is waited for.
const STOP_GRACE: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Service {
    UploadPack,
    ReceivePack,
}

impl Service {
    pub fn parse(name: &str) -> Option<Self> {
        [Self::UploadPack, Self::ReceivePack]
            .into_iter()
            .find(|service| service.name() == name)
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::UploadPack => "git-upload-pack",
            Self::ReceivePack => "git-receive-pack",
        }
    }
}

/// What git's second protocol needs in the environment, when the client speaks it.
type Protocol = Option<&'static str>;

/// The refs of the repository in `folder`, as the first answer of `service`.
pub async fn advertise(
    folder: &Path,
    service: Service,
    protocol: Protocol,
) -> Result<Vec<u8>, ForgeError> {
    let program = service.name().trim_start_matches("git-");
    let args = [program, "--stateless-rpc", "--advertise-refs", "."];
    let envs = protocol.map(|version| ("GIT_PROTOCOL", version.as_ref()));
    let refs = git_in(folder, &args, None, envs.as_slice()).await?;
    let line = format!("# service={}\n", service.name());
    let mut answer = format!("{:04x}{line}0000", line.len() + 4).into_bytes();
    answer.extend(refs);
    Ok(answer)
}

/// The answer to one request of a clone or a fetch, as git makes it.
pub fn upload(
    folder: &Path,
    protocol: Protocol,
    request: Vec<u8>,
) -> io::Result<impl Stream<Item = io::Result<Vec<u8>>> + use<>> {
    // git ends by itself when the client takes nothing for this long.
    let idle = format!("--timeout={}", GIT_LIMIT.as_secs());
    let mut command = command(folder, &["upload-pack", "--stateless-rpc", &idle, "."]);
    if let Some(version) = protocol {
        command.env("GIT_PROTOCOL", version);
    }
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut input = child.stdin.take().expect("upload-pack's stdin is piped");
    let output = child.stdout.take().expect("upload-pack's stdout is piped");
    // Beside the reading, so neither pipe fills while the other waits. A git that stopped reading fails by its status.
    tokio::spawn(async move { input.write_all(&request).await });
    Ok(stream::try_unfold(
        (child, output),
        |(mut child, mut output)| async move {
            let mut chunk = Vec::with_capacity(CHUNK);
            if output.read_buf(&mut chunk).await? > 0 {
                return Ok(Some((chunk, (child, output))));
            }
            // An answer cut short must not read as a whole one.
            match child.wait().await?.success() {
                true => Ok(None),
                false => Err(io::Error::other("git upload-pack failed")),
            }
        },
    ))
}

#[derive(Debug, thiserror::Error)]
pub enum PushError {
    #[error("{0}")]
    Refused(&'static str),
    #[error("a push is at most 5 GiB")]
    TooLarge,
    #[error("the push stopped before its end")]
    Interrupted,
    #[error(transparent)]
    Forge(#[from] ForgeError),
}

impl From<io::Error> for PushError {
    fn from(error: io::Error) -> Self {
        Self::Forge(error.into())
    }
}

/// The one move of a push.
#[derive(Debug, PartialEq, Eq)]
struct Move {
    from: String,
    to: String,
}

/// A push read to its end.
pub struct Push {
    moves: Move,
    request: std::fs::File,
    _scratch: ScratchDir,
}

impl Push {
    /// The commit it moves its branch to.
    pub fn commit(&self) -> &str {
        &self.moves.to
    }
}

/// A push git took into a repository of its own beside the Forge's, which still holds nothing of it.
pub struct Checked {
    /// What git says to the client.
    pub answer: Vec<u8>,
    /// Whether git moved the branch there.
    accepted: bool,
    moves: Move,
    home: PathBuf,
    quarantine: ScratchDir,
}

/// Whether the commands `request` begins with are all there, or can no longer be.
fn judged(request: &[u8]) -> bool {
    let mut at = 0;
    while let Some(length) = request.get(at..at + 4) {
        let length = str::from_utf8(length)
            .ok()
            .and_then(|length| usize::from_str_radix(length, 16).ok());
        match length {
            Some(length @ 4..) => at += length,
            _ => return true,
        }
    }
    request.len() >= COMMANDS
}

/// The move the push `request` makes of `branch`. `None` for the empty push git sends to ask whether a large one
/// would be taken. Everything else a push can carry is refused: another ref, a second one, a deletion, a signed push
/// and the marks of a shallow clone.
fn moves(request: &[u8], branch: &str) -> Result<Option<Move>, &'static str> {
    const CUT: &str = "the push does not parse";
    let mut lines = Vec::new();
    let mut rest = request;
    loop {
        let (length, after) = rest.split_at_checked(4).ok_or(CUT)?;
        let length = str::from_utf8(length)
            .ok()
            .and_then(|length| usize::from_str_radix(length, 16).ok())
            .ok_or(CUT)?;
        if length == 0 {
            rest = after;
            break;
        }
        let (line, after) = length
            .checked_sub(4)
            .and_then(|length| after.split_at_checked(length))
            .ok_or(CUT)?;
        lines.push(line);
        rest = after;
    }
    let line = match lines[..] {
        [] if rest.is_empty() => return Ok(None),
        [line] => line,
        _ => return Err("a push moves exactly one branch"),
    };
    let line = line.strip_suffix(b"\n").unwrap_or(line);
    let command = line.split(|&b| b == 0).next().unwrap_or_default();
    let mut fields = str::from_utf8(command).map_err(|_| CUT)?.splitn(3, ' ');
    let (Some(old), Some(new), Some(name)) = (fields.next(), fields.next(), fields.next()) else {
        return Err(CUT);
    };
    if !branch::commit(old) || !branch::commit(new) {
        return Err(CUT);
    }
    if name.strip_prefix("refs/heads/") != Some(branch) {
        return Err("a run pushes only its own branch");
    }
    if old == new {
        return Err("a push moves its branch");
    }
    if new.bytes().all(|b| b == b'0') {
        return Err("a run does not delete its branch");
    }
    Ok(Some(Move {
        from: old.to_owned(),
        to: new.to_owned(),
    }))
}

/// The commit `branch` is at in the repository in `folder`, empty when there is no such branch.
async fn tip(folder: &Path, branch: &str) -> Result<String, ForgeError> {
    let name = format!("refs/heads/{branch}");
    line(folder, &["for-each-ref", "--format=%(objectname)", &name]).await
}

/// What the git command `name` prints, when it ends before `by`. A late one is told to stop, with all it started, and
/// killed when it has not within [`STOP_GRACE`]. `None` then: what it did until it stopped is the caller's to look at.
async fn git_until(
    name: &str,
    mut git: Command,
    by: Instant,
) -> Result<Option<Vec<u8>>, ForgeError> {
    git.process_group(0)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let child = git.spawn()?;
    let group = child.id().and_then(|id| Pid::from_raw(id.cast_signed()));
    let group = group.expect("a child not waited for has its ID");
    let mut output = pin!(child.wait_with_output());
    let Ok(output) = timeout_at(by, &mut output).await else {
        let _ = kill_process_group(group, Signal::TERM);
        if timeout(STOP_GRACE, &mut output).await.is_err() {
            kill_trees(&[group]);
            let _ = timeout(STOP_GRACE, output).await;
        }
        return Ok(None);
    };
    let output = output?;
    if !output.status.success() {
        return Err(ForgeError::Git(name.to_owned(), trim_lossy(&output.stderr)));
    }
    Ok(Some(output.stdout))
}

impl Git {
    /// The turn of `run` to push. A run has one, so that what its pushes hold on the core's disk does not add up.
    pub async fn turn(&self, run: Uuid) -> OwnedMutexGuard<()> {
        let turn = {
            let mut pushes = self.pushes.lock().unwrap();
            pushes.retain(|_, turn| turn.strong_count() > 0);
            pushes.get(&run).and_then(Weak::upgrade).unwrap_or_else(|| {
                let turn = Arc::new(Mutex::new(()));
                pushes.insert(run, Arc::downgrade(&turn));
                turn
            })
        };
        turn.lock_owned().await
    }

    /// Reads a push to its end before anything of it is run, so that a client that sends slowly does not hold the Forge.
    /// One that may not be made is refused by its commands, before any of its pack is kept. `None` for git's empty push
    /// ([`moves`]).
    pub async fn read_push<E>(
        &self,
        mut body: impl Stream<Item = Result<impl AsRef<[u8]>, E>> + Unpin,
        branch: &str,
    ) -> Result<Option<Push>, PushError> {
        let mut next = async || match timeout(PUSH_STALL, body.next()).await {
            Ok(chunk) => chunk.transpose().map_err(|_| PushError::Interrupted),
            Err(_) => Err(PushError::Interrupted),
        };
        let judge = |begun: &[u8]| moves(begun, branch).map_err(PushError::Refused);
        let mut begun = Vec::new();
        let moves = loop {
            let Some(chunk) = next().await? else {
                break judge(&begun)?;
            };
            begun.extend_from_slice(chunk.as_ref());
            if judged(&begun)
                && let Some(moves) = judge(&begun)?
            {
                break Some(moves);
            }
        };
        let Some(moves) = moves else {
            return Ok(None);
        };
        let scratch = ScratchDir::new(&self.scratch).await?;
        let mut file = tokio::fs::File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .open(scratch.0.join("push"))
            .await?;
        let mut left = LARGEST.saturating_sub(begun.len() as u64);
        file.write_all(&begun).await?;
        while let Some(chunk) = next().await? {
            left = left
                .checked_sub(chunk.as_ref().len() as u64)
                .ok_or(PushError::TooLarge)?;
            file.write_all(chunk.as_ref()).await?;
        }
        file.flush().await?;
        file.rewind().await?;
        Ok(Some(Push {
            moves,
            request: file.into_std().await,
            _scratch: scratch,
        }))
    }

    /// Runs a push of `branch` on a stand-in for the repository in `folder`, which has its branches and borrows its
    /// objects: git checks the pack, moves the branch only forward and only from the commit the client saw it at, and
    /// says in its answer whether it did. git's own quarantine is not enough: it lets the pack in before it looks
    /// whether the branch moves forward, and nothing in the Forge's repositories removes what a refused push left.
    pub async fn check_push(
        &self,
        _writes: &Writes<'_>,
        folder: &Path,
        branch: &str,
        push: Push,
    ) -> Result<Checked, ForgeError> {
        const NAME: &str = "receive-pack";
        let home = PathBuf::from(line(folder, &["rev-parse", "--absolute-git-dir"]).await?);
        // Beside the objects, so that the pack is moved in and not copied. What a core that stopped here left goes
        // first: pushes are taken one at a time.
        let quarantine = ScratchDir(home.join("lina-push"));
        match tokio::fs::remove_dir_all(&quarantine.0).await {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error.into()),
            _ => {}
        }
        let by = Instant::now() + GIT_LIMIT;
        let late = || ForgeError::Timeout(NAME.to_owned());
        let stand_in = async {
            let to = quarantine.0.to_string_lossy();
            let clone = ["clone", "--quiet", "--bare", "--shared", "--template="];
            git(folder, &[&clone[..], &["--", ".", &to]].concat()).await?;
            tip(&quarantine.0, branch).await
        };
        let before = timeout_at(by, stand_in).await.map_err(|_| late())??;
        let args = [
            "-c",
            "receive.denyNonFastForwards=true",
            "-c",
            "receive.denyDeletes=true",
            // One pack, whatever it holds.
            "-c",
            "receive.unpackLimit=1",
            "-c",
            "receive.autogc=false",
            NAME,
            "--stateless-rpc",
            ".",
        ];
        let mut receive = command(&quarantine.0, &args);
        receive.stdin(push.request);
        let answer = git_until(NAME, receive, by).await?.ok_or_else(late)?;
        let Move { from, to } = &push.moves;
        let unborn = from.bytes().all(|b| b == b'0');
        let expected = if unborn { "" } else { from };
        Ok(Checked {
            answer,
            // A refused push can name the commit the branch is at already as its new one.
            accepted: before == expected && tip(&quarantine.0, branch).await? == *to,
            moves: push.moves,
            home,
            quarantine,
        })
    }

    /// Moves `branch` as git did in the stand-in, when it did: the pack goes in, then the branch moves.
    pub async fn land(
        &self,
        _writes: &Writes<'_>,
        branch: &str,
        checked: &Checked,
    ) -> Result<(), ForgeError> {
        const NAME: &str = "update-ref";
        if !checked.accepted {
            return Ok(());
        }
        let by = Instant::now() + LAND_LIMIT;
        let late = || ForgeError::Git(NAME.to_owned(), format!("took longer than {LAND_LIMIT:?}"));
        let pack = async {
            let into = checked.home.join("objects/pack");
            tokio::fs::create_dir_all(&into).await?;
            let mut files = Vec::new();
            let mut packs = tokio::fs::read_dir(checked.quarantine.0.join("objects/pack")).await?;
            while let Some(file) = packs.next_entry().await? {
                files.push(file);
            }
            // git reads a pack once its index is there, so the index goes last.
            files.sort_by_key(|file| file.path().extension().is_some_and(|kind| kind == "idx"));
            for file in files {
                tokio::fs::rename(file.path(), into.join(file.file_name())).await?;
            }
            Ok::<_, ForgeError>(())
        };
        timeout_at(by, pack).await.map_err(|_| late())??;
        let Move { from, to } = &checked.moves;
        let name = format!("refs/heads/{branch}");
        let mut git = command(&checked.home, &[NAME, &name, to, from]);
        git.stdin(Stdio::null());
        if git_until(NAME, git, by).await?.is_some() {
            return Ok(());
        }
        // A git that was stopped late can have moved the branch before.
        match timeout(STOP_GRACE, tip(&checked.home, branch)).await {
            Ok(Ok(at)) if at == *to => Ok(()),
            _ => Err(late()),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::os::fd::OwnedFd;
    use std::process::Command;
    use std::time::Duration;

    use futures_util::{StreamExt as _, stream};
    use tokio::io::AsyncWriteExt as _;
    use tokio::net::unix::pipe::Sender;
    use tokio::time::{pause, resume, timeout};
    use uuid::Uuid;

    use super::{ForgeError, Git, Move, Push, PushError, ScratchDir, moves};
    use crate::forge::Forge as _;

    const OLD: &str = "0000000000000000000000000000000000000000";
    const NEW: &str = "0123456789abcdef0123456789abcdef01234567";
    const BRANCH: &str = "lina/abcdef12-3456-4789-8abc-def012345678";

    fn line(text: &str) -> String {
        format!("{:04x}{text}", text.len() + 4)
    }

    fn command(old: &str, new: &str, name: &str) -> String {
        line(&format!("{old} {new} {name}\0 report-status\n"))
    }

    #[test]
    fn a_push_is_read_as_the_one_move_of_the_run_s_branch_or_refused() {
        let own = format!("refs/heads/{BRANCH}");
        let moved = command(OLD, NEW, &own);
        let taken = |request: &str| moves(request.as_bytes(), BRANCH);
        let to_new = Move {
            from: OLD.into(),
            to: NEW.into(),
        };
        assert_eq!(taken(&format!("{moved}0000PACK")), Ok(Some(to_new)));
        assert_eq!(taken("0000"), Ok(None));

        let second = line(&format!("{OLD} {NEW} refs/heads/main"));
        for refused in [
            "0000PACK".to_owned(),
            format!("{moved}{second}0000PACK"),
            format!("{}{moved}0000PACK", line(&format!("shallow {NEW}"))),
            format!("{}0000PACK", command(NEW, OLD, &own)),
            format!("{}0000PACK", command(NEW, NEW, &own)),
            format!("{}0000PACK", command(OLD, NEW, "refs/heads/main")),
            format!("{}0000PACK", command(OLD, NEW, &format!("{own}-2"))),
            format!("{}0000PACK", command(OLD, NEW, &format!("{own}\n"))),
            format!("{}0000PACK", command(OLD, NEW, BRANCH)),
            format!(
                "{}0000PACK",
                command(OLD, NEW, &format!("refs/tags/{BRANCH}"))
            ),
            format!("{}0000PACK", command(OLD, NEW, "refs/heads/../heads/main")),
            moved.clone(),
            moved[..20].to_owned(),
            "0003".to_owned(),
            String::new(),
        ] {
            assert!(taken(&refused).is_err(), "{refused:?}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_push_of_which_nothing_more_comes_is_given_up_and_leaves_nothing() {
        let home = std::env::temp_dir().join(format!("lina-push-{}", uuid::Uuid::new_v4()));
        let forge = Git::new("file:///nowhere/{repo}.git", &home);
        let begun = command(OLD, NEW, &format!("refs/heads/{BRANCH}")) + "0000PACK";
        let body = stream::iter([Ok::<_, io::Error>(begun)]).chain(stream::pending());
        let read = forge.read_push(Box::pin(body), BRANCH);
        let read = timeout(Duration::from_secs(3600), read).await;
        let left = std::fs::read_dir(home.join("forge")).unwrap().count();
        std::fs::remove_dir_all(&home).unwrap();
        assert!(matches!(read, Ok(Err(PushError::Interrupted))));
        assert_eq!(left, 0);
    }

    #[tokio::test]
    async fn a_git_that_takes_a_pack_for_too_long_ends_with_all_it_started() {
        let home = std::env::temp_dir().join(format!("lina-push-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&home).unwrap();
        let bytes = std::iter::repeat_with(Uuid::new_v4).take(1 << 16);
        let bytes: Vec<u8> = bytes.flat_map(Uuid::into_bytes).collect();
        std::fs::write(home.join("blob"), bytes).unwrap();
        let made = "git init -q --bare && git hash-object -w blob | git pack-objects -q --stdout";
        let mut sh = Command::new("sh");
        let made = sh.args(["-c", made]).current_dir(&home).output().unwrap();
        assert!(made.status.success());
        let pack = made.stdout;
        let (begun, rest) = pack.split_at(pack.len() / 2);

        // The push comes through a pipe that stops half way, where git's index-pack reads it.
        let (request, send) = io::pipe().unwrap();
        let mut send = Sender::from_owned_fd(send.into()).unwrap();
        let forge = Git::new("file:///nowhere/{repo}.git", &home);
        let push = Push {
            moves: Move {
                from: OLD.into(),
                to: NEW.into(),
            },
            request: OwnedFd::from(request).into(),
            _scratch: ScratchDir::new(&forge.scratch).await.unwrap(),
        };
        let writes = forge.lock().await;
        let half = async {
            let command = command(OLD, NEW, &format!("refs/heads/{BRANCH}")) + "0000";
            send.write_all(command.as_bytes()).await.unwrap();
            // More than a pipe holds, so index-pack has read of it once all is written.
            send.write_all(begun).await.unwrap();
            pause();
        };
        let (taken, ()) = tokio::join!(forge.check_push(&writes, &home, BRANCH, push), half);
        resume();
        let taken_on = timeout(Duration::from_secs(60), send.write_all(rest)).await;
        let left = home.join("lina-push").exists();
        std::fs::remove_dir_all(&home).unwrap();
        assert!(matches!(taken, Err(ForgeError::Timeout(_))));
        let error = taken_on.unwrap().expect_err("index-pack still reads");
        assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
        assert!(!left);
    }
}
