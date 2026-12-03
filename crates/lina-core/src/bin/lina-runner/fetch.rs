//! `lina-runner fetch`, which the coding tool runs inside a task's work/ for a large file that a pointer or its brief
//! names (docs/design/storage-by-address.md, "A work machine's local copy"). The bytes are kept once for the machine,
//! in files/<sha256> of the runner's folder, and linked read-only into work/large/, so a second task fetches nothing.

use std::env;
use std::fs::{self, Permissions};
use std::io;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process;
use std::time::SystemTime;

use lina_core::large_files::{Pointer, Sha256};
use reqwest::{Response, StatusCode};
use serde::Deserialize;
use sha2::{Digest as _, Sha256 as Hasher};
use tokio::fs::File;
use tokio::io::AsyncWriteExt as _;

use crate::State;
use crate::disk::{self, Full};
use crate::large::LargeError;
use crate::protocol::{CallError, Core};

#[derive(Debug, thiserror::Error)]
pub enum FetchError {
    #[error("fetch runs inside a task's work/")]
    Outside,
    #[error("{0} is not a large-file pointer")]
    NotPointer(String),
    #[error("{0} is not inside work/")]
    NotInWork(String),
    #[error("{0} is neither a file nor a sha256")]
    Neither(String),
    #[error("the core has no large-file store")]
    NoStore,
    #[error("the large-file store sent bytes of another sha256")]
    Differs,
    #[error(transparent)]
    Full(#[from] Full),
    #[error(transparent)]
    Call(#[from] CallError),
    #[error(transparent)]
    Large(#[from] LargeError),
    #[error("state.json is not valid: {0}")]
    State(#[from] serde_json::Error),
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// A signed download.
#[derive(Deserialize)]
struct Download {
    url: String,
}

/// What a run's brief says about large files: the command by this runner's own path, which no PATH need hold.
pub fn brief_note(disk: u64) -> io::Result<String> {
    let exe = env::current_exe()?;
    let exe = exe.to_string_lossy();
    let exe = shlex::try_quote(&exe).map_err(io::Error::other)?;
    Ok(format!(
        "\n\nA large file that a pointer in work/ or this brief names: fetch it with \
         `{exe} fetch --disk {disk} <pointer path or sha256>`. It is linked read-only into work/large/ under the \
         pointer's path, or under its sha256.\n"
    ))
}

/// The work/ of the task that `here` is in, and the runner's folder that holds the task.
fn places(here: &Path) -> Option<(&Path, &Path)> {
    here.ancestors().find_map(|work| {
        let tasks = work.parent()?.parent()?;
        let found = work.file_name()? == "work" && tasks.file_name()? == "tasks";
        found.then_some((work, tasks.parent()?))
    })
}

/// The file asked for, its size when a pointer names it, and where its link goes under work/large/.
fn wanted(work: &Path, target: &str) -> Result<(Sha256, Option<u64>, PathBuf), FetchError> {
    let path = Path::new(target);
    if !path.is_file() {
        let sha256: Sha256 = target
            .parse()
            .map_err(|_| FetchError::Neither(target.to_owned()))?;
        return Ok((sha256, None, sha256.to_string().into()));
    }
    let pointer = Pointer::parse(&fs::read(path)?)
        .ok_or_else(|| FetchError::NotPointer(target.to_owned()))?;
    let at = path.canonicalize()?;
    let under = at
        .strip_prefix(work)
        .map_err(|_| FetchError::NotInWork(target.to_owned()))?;
    Ok((pointer.sha256, Some(pointer.size), under.to_owned()))
}

/// The signed address of the object, which the core hands to a joined machine.
async fn address(core: &Core, sha256: Sha256) -> Result<String, FetchError> {
    let response = core
        .client
        .get(format!("{}/large-files/{sha256}", core.base))
        .bearer_auth(&core.token)
        .send()
        .await
        .map_err(CallError::from)?;
    match response.status() {
        StatusCode::OK => {
            let download: Download = response.json().await.map_err(CallError::from)?;
            Ok(download.url)
        }
        StatusCode::SERVICE_UNAVAILABLE => Err(FetchError::NoStore),
        status => Err(CallError::Status(status).into()),
    }
}

/// The cause without the address, which carries a signature and would go into the task's log.
fn unreachable(error: reqwest::Error) -> LargeError {
    LargeError::Unreachable(error.without_url())
}

/// Writes the body to `partial`, read-only once all of it is there and has the sha256 asked for.
async fn write(mut response: Response, partial: &Path, sha256: Sha256) -> Result<(), FetchError> {
    let mut file = File::create(partial).await?;
    let mut hasher = Hasher::new();
    while let Some(chunk) = response.chunk().await.map_err(unreachable)? {
        hasher.update(&chunk);
        file.write_all(&chunk).await?;
    }
    file.flush().await?;
    if Sha256(hasher.finalize().into()) != sha256 {
        return Err(FetchError::Differs);
    }
    file.set_permissions(Permissions::from_mode(0o444)).await?;
    Ok(())
}

/// The store's answer for the object, its body still to come.
async fn ask(folder: &Path, sha256: Sha256) -> Result<Response, FetchError> {
    let state: State = serde_json::from_slice(&fs::read(folder.join("state.json"))?)?;
    let url = address(
        &Core::new(&state.core, state.token).map_err(CallError::from)?,
        sha256,
    )
    .await?;
    // No whole-request time limit, as for an upload: a large file may take long to come.
    let response = reqwest::Client::new()
        .get(url)
        .send()
        .await
        .map_err(unreachable)?;
    if !response.status().is_success() {
        return Err(LargeError::Status(response.status()).into());
    }
    Ok(response)
}

/// Links `kept` at `link`, in place of a link that is there.
fn link(kept: &Path, link: &Path) -> io::Result<()> {
    // The modified time is when the file was last used, which the drop order reads.
    fs::File::open(kept)?.set_modified(SystemTime::now())?;
    if let Some(parent) = link.parent() {
        fs::create_dir_all(parent)?;
    }
    if fs::symlink_metadata(link).is_ok_and(|found| found.is_symlink()) {
        fs::remove_file(link)?;
    }
    symlink(kept, link)
}

/// Links the file `target` names into work/large/, fetching it when this machine does not hold it. `disk` is the
/// limit in GiB. Each look at files/ and each change there is under the gate, which no download holds.
pub async fn fetch(target: &str, disk: u64) -> Result<(), FetchError> {
    let here = env::current_dir()?;
    let (work, folder) = places(&here).ok_or(FetchError::Outside)?;
    let (sha256, size, under) = wanted(work, target)?;
    let files = folder.join("files");
    let kept = files.join(sha256.to_string());
    let at = work.join("large").join(under);
    let gate = disk::gate(folder)?;
    gate.lock()?;
    if kept.exists() {
        return Ok(link(&kept, &at)?);
    }
    gate.unlock()?;
    // Blocks this one-shot command while another fetch downloads; released when it returns.
    let downloads = disk::downloads(folder)?;
    downloads.lock()?;
    // Another fetch may have got it while this one waited; only a holder of `downloads` makes files/<sha256>, so the
    // answer holds until this one returns.
    gate.lock()?;
    if kept.exists() {
        return Ok(link(&kept, &at)?);
    }
    gate.unlock()?;
    let response = ask(folder, sha256).await?;
    gate.lock()?;
    let incoming = response.content_length().or(size).unwrap_or(0);
    if !disk::sweep(folder, disk::bytes(disk), incoming, true)? {
        return Err(Full(disk).into());
    }
    gate.unlock()?;
    fs::create_dir_all(&files)?;
    let partial = files.join(format!(".{sha256}.{}", process::id()));
    let published = async {
        write(response, &partial, sha256).await?;
        gate.lock()?;
        fs::rename(&partial, &kept)?;
        Ok::<_, FetchError>(link(&kept, &at)?)
    }
    .await;
    if published.is_err() {
        let _ = fs::remove_file(&partial);
    }
    published
}
