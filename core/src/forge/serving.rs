//! Git's smart HTTP protocol for the nodes (lina#2084): a repository on the core's own machine read, and one branch of
//! it moved, by a node that has no path to the Forge. Who may ask for which repository and branch is decided by the
//! caller (`crate::serve`'s node routes); this module holds a push to the one branch it is given.

use std::io;
use std::path::Path;
use std::process::Stdio;

use futures_util::{Stream, StreamExt as _, stream};
use tokio::io::{AsyncReadExt as _, AsyncSeekExt as _, AsyncWriteExt as _};
use tokio::time::timeout;

use super::{ForgeError, GIT_LIMIT, Git, ScratchDir, Writes, command, git_in, trim_lossy};
use crate::goals::branch;
use crate::large_files::LARGEST;

const CHUNK: usize = 64 * 1024;
/// The commands of a push come before its pack: one line for its one branch, and what the client can do.
const COMMANDS: u64 = 16 * 1024;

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

/// A push read to its end, which moves one branch to `commit`.
pub struct Push {
    pub commit: String,
    request: std::fs::File,
    _scratch: ScratchDir,
}

/// The commit the push `request` moves `branch` to. `None` for the empty push git sends to ask whether a large one
/// would be taken. Everything else a push can carry is refused: another ref, a second one, a deletion, a signed push
/// and the marks of a shallow clone.
fn moves(request: &[u8], branch: &str) -> Result<Option<String>, &'static str> {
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
    if new.bytes().all(|b| b == b'0') {
        return Err("a run does not delete its branch");
    }
    Ok(Some(new.to_owned()))
}

impl Git {
    /// Reads a push to its end before anything of it is run, so that a client that sends slowly holds neither the Forge
    /// nor an answer given to it before the last byte. `None` for git's empty push ([`moves`]).
    pub async fn read_push<E>(
        &self,
        mut body: impl Stream<Item = Result<impl AsRef<[u8]>, E>> + Unpin,
        branch: &str,
    ) -> Result<Option<Push>, PushError> {
        let scratch = ScratchDir::new(&self.scratch).await?;
        let mut file = tokio::fs::File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .open(scratch.0.join("push"))
            .await?;
        let mut left = LARGEST;
        while let Some(chunk) = body.next().await {
            let chunk = chunk.map_err(|_| PushError::Interrupted)?;
            left = left
                .checked_sub(chunk.as_ref().len() as u64)
                .ok_or(PushError::TooLarge)?;
            file.write_all(chunk.as_ref()).await?;
        }
        file.flush().await?;
        file.rewind().await?;
        let mut commands = Vec::new();
        (&mut file)
            .take(COMMANDS)
            .read_to_end(&mut commands)
            .await?;
        file.rewind().await?;
        let commit = moves(&commands, branch).map_err(PushError::Refused)?;
        let request = file.into_std().await;
        Ok(commit.map(|commit| Push {
            commit,
            request,
            _scratch: scratch,
        }))
    }

    /// Runs a push on the repository in `folder`: git checks the pack, moves the branch only forward and only from the
    /// commit the client saw it at, and says in its answer whether it did.
    pub async fn take_push(
        &self,
        _writes: &Writes<'_>,
        folder: &Path,
        push: Push,
    ) -> Result<Vec<u8>, ForgeError> {
        const NAME: &str = "receive-pack";
        let args = [
            "-c",
            "receive.denyNonFastForwards=true",
            "-c",
            "receive.denyDeletes=true",
            NAME,
            "--stateless-rpc",
            ".",
        ];
        let output = command(folder, &args).stdin(push.request).output();
        let output = timeout(GIT_LIMIT, output)
            .await
            .map_err(|_| ForgeError::Timeout(NAME.to_owned()))??;
        if !output.status.success() {
            return Err(ForgeError::Git(NAME.to_owned(), trim_lossy(&output.stderr)));
        }
        Ok(output.stdout)
    }
}

#[cfg(test)]
mod tests {
    use super::moves;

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
        assert_eq!(taken(&format!("{moved}0000PACK")), Ok(Some(NEW.into())));
        assert_eq!(taken("0000"), Ok(None));

        let second = line(&format!("{OLD} {NEW} refs/heads/main"));
        for refused in [
            "0000PACK".to_owned(),
            format!("{moved}{second}0000PACK"),
            format!("{}{moved}0000PACK", line(&format!("shallow {NEW}"))),
            format!("{}0000PACK", command(NEW, OLD, &own)),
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
}
