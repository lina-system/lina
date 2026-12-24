//! `lina-node fetch`: downloads a large file (pointer or sha256) into files/<sha256> and
//! links it into work/large/.
//!
//! Inside container slots, `state.json` is not mounted and `<node_root>/files` is mounted
//! read-only. The host runs [`FetchServer`] over a per-run Unix domain socket bind-mounted into
//! the container; in-container `lina-node fetch` sends the requested sha256 and per-run token
//! to the host, which downloads and verifies the blob into `<node_root>/files/<sha256>`, and
//! the container then symlinks it into `work/large/`.

use std::env;
use std::fs::{self, Permissions};
use std::io::{self, Read as _};
use std::os::unix::fs::{DirBuilderExt, MetadataExt as _, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process;
use std::time::{Duration, SystemTime};

use lina_core::large_files::{LARGEST, Pointer, Sha256};
use reqwest::Response;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256 as Hasher};
use tokio::fs::File;
use tokio::io::{
    AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader as AsyncBufReader,
};
use tokio::net::{UnixListener, UnixStream};
use uuid::Uuid;

use crate::State;
use crate::disk::{self, Full, Held, Lock, present};
use crate::folder::Dir;
use crate::protocol::{CallError, Core, LargeError, hash_file, unreachable};
use crate::slot::{FETCH_SOCK_IN_CONTAINER, NODE_BIN_IN_CONTAINER, SlotMount};

pub const FETCH_SOCKET_ENV: &str = "LINA_FETCH_SOCKET";
pub const FETCH_TOKEN_ENV: &str = "LINA_FETCH_TOKEN";
pub const FETCH_ROOT_ENV: &str = "LINA_FETCH_ROOT";
const FETCH_IPC_MAX_LINE: u64 = 4096;
const FETCH_IPC_IO_TIMEOUT: Duration = Duration::from_secs(10);
/// How often a fetch checks a cached file that keeps changing before it downloads the file instead.
const LOOKS: usize = 3;
/// How exact the time of a cached file's last use is.
const USE_STEP: Duration = Duration::from_secs(60);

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
    #[error("the large-file store sent bytes of another sha256")]
    Differs,
    #[error("host fetch failed: {0}")]
    Host(String),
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

pub fn brief_note(disk: u64, in_container: bool) -> io::Result<String> {
    let exe = if in_container {
        PathBuf::from(NODE_BIN_IN_CONTAINER)
    } else {
        env::current_exe()?
    };
    let exe_str = exe.to_string_lossy();
    let exe = shlex::try_quote(&exe_str).map_err(io::Error::other)?;
    Ok(format!(
        "\n\nA large file that a pointer in work/ or this brief names: fetch it with `{exe} \
         fetch --disk {disk} <pointer path or sha256>`. It is linked read-only into work/large/ \
         under the pointer's path, or under its sha256.\n"
    ))
}

#[derive(Deserialize, Serialize)]
struct FetchRequest {
    token: String,
    sha256: String,
    #[serde(default)]
    size: Option<u64>,
    #[serde(default)]
    disk: Option<u64>,
}

#[derive(Deserialize, Serialize)]
struct FetchResponse {
    ok: bool,
    #[serde(default)]
    error: Option<String>,
}

/// Per-run Unix domain socket server owned by the host node process for container slots.
pub struct FetchServer {
    socket_dir: PathBuf,
    socket_path: PathBuf,
    pin_dir: PathBuf,
    pin_lock: fs::File,
    token: String,
    task: tokio::task::JoinHandle<()>,
}

impl FetchServer {
    pub async fn start(node_folder: PathBuf, disk: u64) -> io::Result<Self> {
        let abs_node = fs::canonicalize(&node_folder).unwrap_or(node_folder);
        let short = Uuid::new_v4().simple().to_string();
        let id = &short[..12];
        let pin_dir = abs_node.join(disk::FETCH_PINS_DIR).join(id);
        let pin_lock = {
            let _gate = Lock::Gate.hold(&abs_node, "fetch server start")?;
            let created = (|| -> io::Result<fs::File> {
                fs::create_dir_all(abs_node.join(disk::FETCH_PINS_DIR))?;
                fs::DirBuilder::new().mode(0o700).create(&pin_dir)?;
                let lock = fs::File::create(pin_dir.join(disk::FETCH_PIN_LOCK))?;
                lock.lock()?;
                Ok(lock)
            })();
            match created {
                Ok(lock) => lock,
                Err(err) => {
                    let _ = fs::remove_dir_all(&pin_dir);
                    return Err(err);
                }
            }
        };
        let socket_dir = PathBuf::from("/tmp").join(format!("lina-fetch-{id}"));
        if let Err(err) = fs::DirBuilder::new().mode(0o700).create(&socket_dir) {
            let _ = fs::remove_dir_all(&pin_dir);
            let _ = pin_lock.unlock();
            return Err(err);
        }
        let socket_path = socket_dir.join("s");
        let listener = match UnixListener::bind(&socket_path) {
            Ok(listener) => listener,
            Err(err) => {
                let _ = fs::remove_dir_all(&socket_dir);
                let _ = fs::remove_dir_all(&pin_dir);
                let _ = pin_lock.unlock();
                return Err(err);
            }
        };
        if let Err(err) = fs::set_permissions(&socket_path, Permissions::from_mode(0o600)) {
            let _ = fs::remove_dir_all(&socket_dir);
            let _ = fs::remove_dir_all(&pin_dir);
            let _ = pin_lock.unlock();
            return Err(err);
        }
        let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        let expected = token.clone();
        let pin_dir_for_task = pin_dir.clone();
        let task = tokio::spawn(async move {
            let mut handlers = tokio::task::JoinSet::new();
            loop {
                tokio::select! {
                    accepted = listener.accept() => {
                        let Ok((stream, _)) = accepted else {
                            break;
                        };
                        let node = abs_node.clone();
                        let tok = expected.clone();
                        let pins = pin_dir_for_task.clone();
                        handlers.spawn(async move {
                            let _ = handle_fetch_conn(stream, node, disk, tok, pins).await;
                        });
                    }
                    Some(_) = handlers.join_next(), if !handlers.is_empty() => {}
                }
            }
        });
        Ok(Self {
            socket_dir,
            socket_path,
            pin_dir,
            pin_lock,
            token,
            task,
        })
    }

    pub fn container_mount(&self) -> SlotMount {
        SlotMount {
            source: self.socket_path.clone(),
            target: PathBuf::from(FETCH_SOCK_IN_CONTAINER),
            readonly: false,
        }
    }

    pub fn container_socket_env(&self) -> (String, String) {
        (
            FETCH_SOCKET_ENV.to_owned(),
            FETCH_SOCK_IN_CONTAINER.to_owned(),
        )
    }

    pub fn container_token_env(&self) -> (String, String) {
        (FETCH_TOKEN_ENV.to_owned(), self.token.clone())
    }
}

impl Drop for FetchServer {
    fn drop(&mut self) {
        self.task.abort();
        let _ = fs::remove_dir_all(&self.socket_dir);
        let _ = fs::remove_dir_all(&self.pin_dir);
        let _ = self.pin_lock.unlock();
    }
}

async fn handle_fetch_conn(
    stream: UnixStream,
    node_folder: PathBuf,
    default_disk: u64,
    expected_token: String,
    pin_dir: PathBuf,
) -> io::Result<()> {
    let (reader, mut writer) = stream.into_split();
    let mut limited = AsyncBufReader::new(reader.take(FETCH_IPC_MAX_LINE));
    let mut line = String::new();
    let read_res = tokio::time::timeout(FETCH_IPC_IO_TIMEOUT, limited.read_line(&mut line)).await;
    let resp = match read_res {
        Ok(Ok(0)) => return Ok(()),
        Ok(Ok(_)) => match serde_json::from_str::<FetchRequest>(line.trim()) {
            Ok(req) if req.token == expected_token => match req.sha256.parse::<Sha256>() {
                Ok(sha256) => {
                    let disk = req.disk.map_or(default_disk, |d| d.min(default_disk));
                    match ensure_cached(&node_folder, sha256, req.size, disk, None, Some(&pin_dir))
                        .await
                    {
                        Ok(()) => FetchResponse {
                            ok: true,
                            error: None,
                        },
                        Err(e) => FetchResponse {
                            ok: false,
                            error: Some(e.to_string()),
                        },
                    }
                }
                Err(e) => FetchResponse {
                    ok: false,
                    error: Some(e.to_string()),
                },
            },
            Ok(_) => FetchResponse {
                ok: false,
                error: Some("unauthorized fetch request".to_owned()),
            },
            Err(e) => FetchResponse {
                ok: false,
                error: Some(format!("invalid fetch request: {e}")),
            },
        },
        Ok(Err(e)) => FetchResponse {
            ok: false,
            error: Some(format!("read failed: {e}")),
        },
        Err(_) => FetchResponse {
            ok: false,
            error: Some("fetch request timed out".to_owned()),
        },
    };
    let mut encoded = serde_json::to_vec(&resp).map_err(io::Error::other)?;
    encoded.push(b'\n');
    let _ = tokio::time::timeout(FETCH_IPC_IO_TIMEOUT, writer.write_all(&encoded)).await;
    let _ = writer.shutdown().await;
    Ok(())
}

async fn request_host_fetch(
    socket: &Path,
    token: String,
    sha256: Sha256,
    size: Option<u64>,
    disk: u64,
) -> Result<(), FetchError> {
    let stream = UnixStream::connect(socket).await?;
    let (reader, mut writer) = stream.into_split();
    let req = FetchRequest {
        token,
        sha256: sha256.to_string(),
        size,
        disk: Some(disk),
    };
    let mut encoded = serde_json::to_vec(&req).map_err(io::Error::other)?;
    encoded.push(b'\n');
    tokio::time::timeout(FETCH_IPC_IO_TIMEOUT, writer.write_all(&encoded))
        .await
        .map_err(|_| FetchError::Host("timed out sending fetch request".to_owned()))??;
    writer.shutdown().await?;

    let mut limited = AsyncBufReader::new(reader.take(FETCH_IPC_MAX_LINE));
    let mut line = String::new();
    let n = limited.read_line(&mut line).await?;
    if n == 0 {
        return Err(FetchError::Host(
            "host fetch server closed connection without a response".to_owned(),
        ));
    }
    let resp: FetchResponse = serde_json::from_str(line.trim())
        .map_err(|e| FetchError::Host(format!("invalid host fetch response: {e}")))?;
    if resp.ok {
        Ok(())
    } else {
        Err(FetchError::Host(
            resp.error.unwrap_or_else(|| "host fetch failed".to_owned()),
        ))
    }
}

fn places<'a>(here: &'a Path, mounted_root: Option<&'a Path>) -> Option<(&'a Path, &'a Path)> {
    let fixed = Path::new(crate::warm::WORK);
    if let Some(root) = mounted_root
        && here.starts_with(fixed)
    {
        return Some((fixed, root));
    }
    here.ancestors().find_map(|work| {
        let tasks = work.parent()?.parent()?;
        (work.file_name()? == "work" && tasks.file_name()? == "tasks")
            .then_some((work, tasks.parent()?))
    })
}

fn wanted(
    here: &Path,
    work: &Path,
    target: &str,
) -> Result<(Sha256, Option<u64>, PathBuf), FetchError> {
    let path = if Path::new(target).is_absolute() {
        PathBuf::from(target)
    } else {
        here.join(target)
    };
    if !path.is_file() {
        let sha: Sha256 = target
            .parse()
            .map_err(|_| FetchError::Neither(target.to_owned()))?;
        return Ok((sha, None, sha.to_string().into()));
    }
    let ptr = Pointer::parse(&fs::read(&path)?)
        .ok_or_else(|| FetchError::NotPointer(target.to_owned()))?;
    let work_real = work.canonicalize()?;
    let under = path
        .canonicalize()?
        .strip_prefix(&work_real)
        .map_err(|_| FetchError::NotInWork(target.to_owned()))?
        .to_owned();
    Ok((ptr.sha256, Some(ptr.size), under))
}

async fn write_verified(
    mut resp: Response,
    partial: &Path,
    sha256: Sha256,
    mut allowance: Download,
) -> Result<(), FetchError> {
    let (mut file, mut hasher) = (File::create(partial).await?, Hasher::new());
    while let Some(chunk) = resp.chunk().await.map_err(unreachable)? {
        allowance.remaining = allowance
            .remaining
            .checked_sub(chunk.len() as u64)
            .ok_or(Full(allowance.disk))?;
        hasher.update(&chunk);
        file.write_all(&chunk).await?;
    }
    file.flush().await?;
    if Sha256(hasher.finalize().into()) != sha256 {
        return Err(FetchError::Differs);
    }
    file.set_permissions(Permissions::from_mode(0o444)).await?;
    // Before the rename: a power loss must not keep the name without the bytes.
    file.sync_all().await?;
    Ok(())
}

struct Download {
    remaining: u64,
    disk: u64,
}

async fn ask(folder: &Path, sha256: Sha256) -> Result<(Response, u64), FetchError> {
    let state: State = serde_json::from_reader(io::BufReader::new(crate::state::open(folder)?))?;
    let core = Core::new(&state.core, state.token).map_err(CallError::from)?;
    let url = core.large_file_url(sha256).await?;
    // No whole-request timeout: large files may take long to transfer.
    let resp = lina_core::http_client::new()
        .get(url)
        .send()
        .await
        .map_err(unreachable)?;
    if !resp.status().is_success() {
        return Err(LargeError::Status(resp.status()).into());
    }
    let floor = state
        .capacity
        .map_or(0, |p| p.floor_mib.saturating_mul(1 << 20));
    Ok((resp, floor))
}

/// Notes the use for the LRU sweep. A recent note is left as it is: a new one counts as a change of the file, so every
/// fetch that is checking it at the time would have to begin again.
fn touch(kept: &fs::File) -> io::Result<()> {
    let noted = kept.metadata()?.modified()?;
    if noted.elapsed().is_ok_and(|age| age < USE_STEP) {
        return Ok(());
    }
    kept.set_modified(SystemTime::now())
}

fn link_only(kept: &Path, dest: &Path) -> io::Result<()> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    if fs::symlink_metadata(dest).is_ok_and(|m| m.is_symlink()) {
        fs::remove_file(dest)?;
    }
    symlink(kept, dest)
}

struct PartialFile(Option<PathBuf>);

impl PartialFile {
    fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for PartialFile {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = fs::remove_file(path);
        }
    }
}

fn pin_blob(pin_dir: &Path, sha256: Sha256) -> io::Result<()> {
    fs::File::create(pin_dir.join(sha256.to_string()))?;
    Ok(())
}

/// Which file is at a name, and when it last changed.
#[derive(Debug, PartialEq)]
struct Stamp {
    file: (u64, u64),
    size: u64,
    changed: (i64, i64),
}

impl Stamp {
    fn of(meta: &fs::Metadata) -> Self {
        Self {
            file: (meta.dev(), meta.ino()),
            size: meta.len(),
            changed: (meta.ctime(), meta.ctime_nsec()),
        }
    }

    fn at(path: &Path) -> io::Result<Option<Self>> {
        Ok(present(fs::symlink_metadata(path))?.map(|meta| Self::of(&meta)))
    }
}

/// What is at `kept`, and that file opened when its content is the expected one. Any other file is a miss, and the
/// download replaces it. This can take long, so never call it with a disk lock held.
async fn look(
    kept: &Path,
    sha256: Sha256,
    size: Option<u64>,
) -> io::Result<(Option<Stamp>, Option<fs::File>)> {
    let seen = Stamp::at(kept)?;
    let files = kept.parent().unwrap_or(kept);
    let Some(files) = present(Dir::open(files, ""))? else {
        return Ok((seen, None));
    };
    // A cached file that cannot be opened or read is a miss too: the download needs only its name to replace it.
    let Ok(Some(file)) = files.regular(sha256.to_string()) else {
        return Ok((seen, None));
    };
    let meta = file.metadata()?;
    let fits = size.map_or(meta.len() <= LARGEST, |size| size == meta.len());
    if !fits || seen != Some(Stamp::of(&meta)) {
        return Ok((seen, None));
    }
    let read = hash_file(file.try_clone()?.take(meta.len())).await;
    let good = read.is_ok_and(|(found, _)| found == sha256);
    Ok((seen, good.then_some(file)))
}

/// Links and pins the cached file `file`, which is at `kept`. The caller holds the gate, so no sweep removes it before.
fn hand_out(
    file: &fs::File,
    kept: &Path,
    sha256: Sha256,
    dest: Option<&Path>,
    pin_dir: Option<&Path>,
) -> io::Result<()> {
    touch(file)?;
    if let Some(at) = dest {
        link_only(kept, at)?;
    }
    if let Some(pins) = pin_dir {
        pin_blob(pins, sha256)?;
    }
    Ok(())
}

pub(super) async fn restore_cache(
    folder: &Path,
    pointer: Pointer,
    disk: u64,
) -> Result<(), FetchError> {
    Dir::open(folder, "files")?;
    let cached = folder.join("files").join(pointer.sha256.to_string());
    if present(fs::symlink_metadata(&cached))?.is_some_and(|meta| !meta.is_file()) {
        return Err(FetchError::Differs);
    }
    ensure_cached(folder, pointer.sha256, Some(pointer.size), disk, None, None).await
}

async fn ensure_cached(
    folder: &Path,
    sha256: Sha256,
    size: Option<u64>,
    disk: u64,
    dest: Option<&Path>,
    pin_dir: Option<&Path>,
) -> Result<(), FetchError> {
    let files = folder.join("files");
    let kept = files.join(sha256.to_string());
    let mut looks = 0;
    // Serialize downloads so each measures only its own incoming bytes.
    let _downloads = loop {
        let (seen, good) = look(&kept, sha256, size).await?;
        looks += 1;
        if let Some(file) = good {
            let _gate = Lock::Gate.hold(folder, "large-file cache lookup")?;
            // Only the file that was checked, as it was then: it can have changed or been swept since.
            if Stamp::at(&kept)? == seen {
                return Ok(hand_out(&file, &kept, sha256, dest, pin_dir)?);
            }
            if looks < LOOKS {
                continue;
            }
        }
        let folder = folder.to_path_buf();
        let held = tokio::task::spawn_blocking(move || -> io::Result<Held> {
            Lock::Downloads.hold(&folder, "large-file download")
        })
        .await
        .map_err(io::Error::other)??;
        // While this one waited, another download can have put the file there. It is checked without the lock.
        if looks == LOOKS || Stamp::at(&kept)? == seen {
            break held;
        }
    };
    let (response, floor) = ask(folder, sha256).await?;
    let incoming = response.content_length().or(size).unwrap_or(0);
    let allowance = {
        let _gate = Lock::Gate.hold(folder, "large-file download admission")?;
        let remaining = disk::Budget::load(folder, disk::bytes(disk), floor)?
            .download(incoming, true)?
            .ok_or(Full(disk))?;
        Download { remaining, disk }
    };
    fs::create_dir_all(&files)?;
    let partial = files.join(format!(
        ".{sha256}.{}.{}",
        process::id(),
        Uuid::new_v4().simple()
    ));
    let mut partial_guard = PartialFile(Some(partial.clone()));
    write_verified(response, &partial, sha256, allowance).await?;
    let _gate = Lock::Gate.hold(folder, "large-file download publish")?;
    fs::rename(&partial, &kept)?;
    partial_guard.disarm();
    fs::File::open(&files)?.sync_all()?;
    Ok(hand_out(
        &fs::File::open(&kept)?,
        &kept,
        sha256,
        dest,
        pin_dir,
    )?)
}

async fn fetch_in(
    here: &Path,
    target: &str,
    disk: u64,
    socket: Option<&Path>,
    token: Option<String>,
) -> Result<(), FetchError> {
    let mounted_root = socket
        .and_then(|_| env::var_os(FETCH_ROOT_ENV))
        .map(PathBuf::from);
    let (work, folder) = places(here, mounted_root.as_deref()).ok_or(FetchError::Outside)?;
    let (sha256, size, under) = wanted(here, work, target)?;
    let kept = folder.join("files").join(sha256.to_string());
    let at = work.join("large").join(under);
    if let Some(socket) = socket {
        request_host_fetch(socket, token.unwrap_or_default(), sha256, size, disk).await?;
        if !kept.is_file() {
            return Err(FetchError::Host(format!(
                "fetched file {} is not visible in read-only cache mount",
                kept.display()
            )));
        }
        link_only(&kept, &at)?;
        return Ok(());
    }
    ensure_cached(folder, sha256, size, disk, Some(&at), None).await
}

pub async fn fetch(target: &str, disk: u64) -> Result<(), FetchError> {
    let here = env::current_dir()?;
    let socket = env::var_os(FETCH_SOCKET_ENV).map(PathBuf::from);
    let token = env::var(FETCH_TOKEN_ENV).ok();
    fetch_in(&here, target, disk, socket.as_deref(), token).await
}

#[cfg(test)]
mod tests {
    #[test]
    fn warm_fetch_uses_the_original_cache_for_host_visible_links() {
        let here = std::path::Path::new("/lina-work/clips");
        let root = std::path::Path::new("/node");
        assert_eq!(
            super::places(here, Some(root)),
            Some((std::path::Path::new("/lina-work"), root))
        );
        assert!(super::places(here, None).is_none());
    }
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use tokio::net::TcpListener;

    use super::*;
    use crate::test_support::TempDir;

    #[tokio::test]
    async fn unbounded_response_cannot_overrun_a_workspace_reservation() {
        let root = TempDir::new("fetch-budget");
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        fs::write(
            root.path().join("state.json"),
            format!(r#"{{"core":"http://{addr}","token":"test","room":1}}"#),
        )
        .unwrap();
        let payload = "larger than the remaining byte";
        let sha = Sha256(Hasher::digest(payload.as_bytes()).into());
        let _lease = disk::Workspace {
            task: Uuid::new_v4(),
            baseline: 0,
            bytes: disk::bytes(1) - 1,
            limit: disk::bytes(1),
            floor: 0,
        }
        .publish(root.path())
        .unwrap();
        let server = async {
            for body in [format!(r#"{{"url":"http://{addr}/blob"}}"#), payload.into()] {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = [0; 4096];
                assert!(socket.read(&mut request).await.unwrap() > 0);
                let response = format!("HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n{body}");
                socket.write_all(response.as_bytes()).await.unwrap();
            }
        };
        let fetch = ensure_cached(root.path(), sha, None, 50, None, None);
        let (_, result) = tokio::join!(server, fetch);
        assert!(matches!(result, Err(FetchError::Full(_))), "{result:?}");
        assert_eq!(disk::size(&root.path().join("files")).unwrap(), 0);
    }

    /// A node whose cached copy of `payload` lost its second half, and a core that serves it whole.
    async fn node_with_truncated_cache(
        payload: &'static str,
    ) -> (TempDir, Pointer, tokio::task::JoinHandle<()>) {
        let root = TempDir::new("fetch-damaged");
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        fs::write(
            root.path().join("state.json"),
            format!(r#"{{"core":"http://{addr}","token":"test","room":1}}"#),
        )
        .unwrap();
        let pointer = Pointer {
            sha256: Sha256(Hasher::digest(payload).into()),
            size: payload.len() as u64,
        };
        fs::create_dir(root.path().join("files")).unwrap();
        let cached = root.path().join("files").join(pointer.sha256.to_string());
        fs::write(&cached, &payload[..payload.len() / 2]).unwrap();
        fs::set_permissions(&cached, Permissions::from_mode(0o444)).unwrap();
        let server = tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = [0; 4096];
                let n = socket.read(&mut request).await.unwrap();
                let body = if request[..n].starts_with(b"GET /blob ") {
                    payload.to_owned()
                } else {
                    format!(r#"{{"url":"http://{addr}/blob"}}"#)
                };
                let response = format!("HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n{body}");
                socket.write_all(response.as_bytes()).await.unwrap();
            }
        });
        (root, pointer, server)
    }

    #[tokio::test]
    async fn fetch_replaces_a_cached_file_of_another_size_under_a_live_run() {
        let payload = "the whole file, not the half a power loss left behind";
        let (root, pointer, server) = node_with_truncated_cache(payload).await;
        let cached = root.path().join("files").join(pointer.sha256.to_string());
        let live = root.path().join("tasks/live/work/large/film.mp4");
        link_only(&cached, &live).unwrap();
        let already_open = fs::File::open(&live).unwrap();
        let work = root.path().join("tasks/next/work");
        fs::create_dir_all(&work).unwrap();
        fs::write(work.join("film.mp4"), pointer.bytes()).unwrap();

        let fetch = fetch_in(&work, "film.mp4", 50, None, None);
        tokio::time::timeout(Duration::from_secs(10), fetch)
            .await
            .expect("fetch ended")
            .unwrap();

        let fetched = fs::read_to_string(work.join("large/film.mp4")).unwrap();
        assert_eq!(fetched, payload);
        assert_eq!(fs::read_to_string(&live).unwrap(), payload);
        // The live run's open file keeps its bytes: they are not cut or rewritten in place.
        assert_eq!(
            io::read_to_string(already_open).unwrap(),
            payload[..payload.len() / 2]
        );
        server.abort();
    }

    #[tokio::test]
    async fn no_task_is_handed_a_cached_file_of_the_right_size_with_other_content() {
        let payload = "the file the pointer names, as the core has it";
        let mut wrong = Vec::new();
        for case in ["host", "container"] {
            let (root, pointer, server) = node_with_truncated_cache(payload).await;
            let cached = root.path().join("files").join(pointer.sha256.to_string());
            // Another file of the same size at the name.
            fs::remove_file(&cached).unwrap();
            fs::write(&cached, "x".repeat(payload.len())).unwrap();
            fs::set_permissions(&cached, Permissions::from_mode(0o444)).unwrap();
            let work = root.path().join("tasks/next/work");
            fs::create_dir_all(&work).unwrap();
            fs::write(work.join("film.mp4"), pointer.bytes()).unwrap();
            let host = FetchServer::start(root.path().to_path_buf(), 50)
                .await
                .unwrap();
            let (socket, token) = match case {
                "host" => (None, None),
                _ => (Some(host.socket_path.as_path()), Some(host.token.clone())),
            };

            let fetch = fetch_in(&work, "film.mp4", 50, socket, token);
            tokio::time::timeout(Duration::from_secs(10), fetch)
                .await
                .expect("fetch ended")
                .unwrap();

            if fs::read_to_string(work.join("large/film.mp4")).unwrap() != payload {
                wrong.push(case);
            }
            server.abort();
        }
        assert!(
            wrong.is_empty(),
            "a task was handed content of another sha256: {wrong:?}"
        );
    }

    #[tokio::test]
    async fn a_cached_file_is_checked_when_the_fetch_names_no_size() {
        let payload = "the file a bare sha256 names";
        for case in ["cut short", "a link"] {
            let (root, pointer, server) = node_with_truncated_cache(payload).await;
            let sha256 = pointer.sha256.to_string();
            let cached = root.path().join("files").join(&sha256);
            if case == "a link" {
                let other = root.path().join("other");
                fs::write(&other, payload).unwrap();
                fs::remove_file(&cached).unwrap();
                symlink(&other, &cached).unwrap();
            }
            let work = root.path().join("tasks/next/work");
            fs::create_dir_all(&work).unwrap();

            let fetch = fetch_in(&work, &sha256, 50, None, None);
            tokio::time::timeout(Duration::from_secs(10), fetch)
                .await
                .expect("fetch ended")
                .unwrap();

            let fetched = fs::read_to_string(work.join("large").join(&sha256)).unwrap();
            assert_eq!(fetched, payload, "{case}");
            let kept = fs::symlink_metadata(&cached).unwrap();
            assert!(kept.is_file(), "{case}: the cache holds no file of its own");
            server.abort();
        }
    }

    /// The runtime has one thread for blocking work, and it is busy until the change is made. The fetch is polled first,
    /// so by then it has looked at the cache and waits for that thread: to hash the file, or for the downloads lock.
    #[test]
    fn a_cached_file_that_changes_during_a_fetch_is_checked_again() {
        let payload = "the file as the core has it";
        let run = async |case: &str| {
            let (root, pointer, server) = node_with_truncated_cache(payload).await;
            let cached = root.path().join("files").join(pointer.sha256.to_string());
            let dest = root.path().join("tasks/next/work/large/film.mp4");
            let next = root.path().join("next");
            fs::remove_file(&cached).unwrap();
            if case == "replaced while it is checked" {
                fs::write(&cached, payload).unwrap();
                fs::write(&next, "x".repeat(payload.len())).unwrap();
            } else {
                // Without a core, so that only the file made meanwhile can be used.
                server.abort();
                fs::write(&next, payload).unwrap();
            }
            let (changed, busy) = std::sync::mpsc::channel::<()>();
            let blocked = tokio::task::spawn_blocking(move || busy.recv());

            let size = Some(pointer.size);
            let fetch = ensure_cached(root.path(), pointer.sha256, size, 50, Some(&dest), None);
            let change = async {
                for lock in [Lock::Gate, Lock::Downloads] {
                    let free = lock.try_hold(root.path(), "test").unwrap();
                    assert!(free.is_ok(), "{case}: others wait for this fetch: {free:?}");
                }
                fs::rename(&next, &cached).unwrap();
                drop(changed);
            };
            let both = async { tokio::join!(biased; fetch, change).0 };
            let ended = tokio::time::timeout(Duration::from_secs(10), both).await;

            let ended = ended.expect("fetch ended");
            assert!(ended.is_ok(), "{case}: {ended:?}");
            assert_eq!(fs::read_to_string(&dest).unwrap(), payload, "{case}");
            assert!(blocked.await.unwrap().is_err());
            server.abort();
        };
        for case in ["replaced while it is checked", "made while the fetch waits"] {
            let mut runtime = tokio::runtime::Builder::new_current_thread();
            let runtime = runtime.enable_all().max_blocking_threads(1).build();
            runtime.unwrap().block_on(run(case));
        }
    }

    /// Mode 0000 does not keep root from reading. Run as root, this shows only that the fetch gives the right content.
    #[tokio::test]
    async fn a_cached_file_that_cannot_be_read_is_downloaded_again() {
        let payload = "the file as the core has it";
        for case in ["of another size", "of the right size"] {
            let (root, pointer, server) = node_with_truncated_cache(payload).await;
            let cached = root.path().join("files").join(pointer.sha256.to_string());
            if case == "of the right size" {
                fs::remove_file(&cached).unwrap();
                fs::write(&cached, payload).unwrap();
            }
            fs::set_permissions(&cached, Permissions::from_mode(0o000)).unwrap();
            let dest = root.path().join("tasks/next/work/large/film.mp4");

            let size = Some(pointer.size);
            let fetch = ensure_cached(root.path(), pointer.sha256, size, 50, Some(&dest), None);
            let ended = tokio::time::timeout(Duration::from_secs(10), fetch).await;

            let ended = ended.expect("fetch ended");
            assert!(ended.is_ok(), "{case}: {ended:?}");
            assert_eq!(fs::read_to_string(&dest).unwrap(), payload, "{case}");
            server.abort();
        }
    }

    #[tokio::test]
    async fn restore_downloads_a_cached_file_with_other_content_again() {
        let payload = "the whole file a resumed run was promised";
        let (root, pointer, server) = node_with_truncated_cache(payload).await;
        let cached = root.path().join("files").join(pointer.sha256.to_string());
        fs::remove_file(&cached).unwrap();
        fs::write(&cached, "x".repeat(payload.len())).unwrap();

        let restore = restore_cache(root.path(), pointer, 50);
        tokio::time::timeout(Duration::from_secs(10), restore)
            .await
            .expect("restore ended")
            .unwrap();

        assert_eq!(fs::read_to_string(&cached).unwrap(), payload);
        server.abort();
    }

    #[tokio::test]
    async fn restore_replaces_a_cached_file_of_another_size() {
        let payload = "the whole file a resumed run was promised";
        let (root, pointer, server) = node_with_truncated_cache(payload).await;
        let cached = root.path().join("files").join(pointer.sha256.to_string());

        let restore = restore_cache(root.path(), pointer, 50);
        tokio::time::timeout(Duration::from_secs(10), restore)
            .await
            .expect("restore ended")
            .unwrap();

        assert_eq!(fs::read_to_string(&cached).unwrap(), payload);
        server.abort();
    }

    #[test]
    fn brief_note_uses_container_binary_path_in_container_slots() {
        let container = brief_note(50, true).unwrap();
        assert!(
            container.contains(&format!(
                "{NODE_BIN_IN_CONTAINER} fetch --disk 50 <pointer path or sha256>"
            )),
            "{container}"
        );

        let host = brief_note(50, false).unwrap();
        assert!(
            host.contains(" fetch --disk 50 <pointer path or sha256>"),
            "{host}"
        );
        assert!(!host.contains(NODE_BIN_IN_CONTAINER), "{host}");
    }

    #[tokio::test]
    async fn host_mediated_fetch_caches_blob_without_slot_credentials_or_cache_writes() {
        let payload = b"container-slot large file payload over host fetch gate".to_vec();
        let sha256 = Sha256(Hasher::digest(&payload).into());
        let sha_hex = sha256.to_string();

        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let meta_calls = Arc::new(AtomicUsize::new(0));
        let meta_calls_srv = Arc::clone(&meta_calls);
        let payload_srv = payload.clone();
        let sha_srv = sha_hex.clone();
        let server_task = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let calls = Arc::clone(&meta_calls_srv);
                let data = payload_srv.clone();
                let want_sha = sha_srv.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let Ok(n) = stream.read(&mut buf).await else {
                        return;
                    };
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let first = req.lines().next().unwrap_or_default();
                    let resp = if first
                        .starts_with(&format!("GET /api/lina/node/large-files/{want_sha} "))
                    {
                        calls.fetch_add(1, Ordering::SeqCst);
                        let body = format!(r#"{{"url":"http://{addr}/blob"}}"#);
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        )
                        .into_bytes()
                    } else if first.starts_with("GET /blob ") {
                        let mut out = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            data.len()
                        )
                        .into_bytes();
                        out.extend_from_slice(&data);
                        out
                    } else {
                        b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                            .to_vec()
                    };
                    let _ = stream.write_all(&resp).await;
                    let _ = stream.shutdown().await;
                });
            }
        });

        let host_dir = TempDir::new("fetch_host");
        fs::create_dir_all(host_dir.path().join("files")).unwrap();
        fs::write(
            host_dir.path().join("state.json"),
            format!(r#"{{"core":"http://{addr}","token":"host-token","room":1}}"#),
        )
        .unwrap();

        let fetch_server = FetchServer::start(host_dir.path().to_path_buf(), 50)
            .await
            .unwrap();

        // Simulate the container slot's isolated view: no state.json, only work/ and read-only
        // view of host files/.
        let slot_dir = TempDir::new("fetch_slot");
        symlink(host_dir.path().join("files"), slot_dir.path().join("files")).unwrap();
        let slot_work = slot_dir.path().join("tasks/t1/work");
        fs::create_dir_all(slot_work.join("clips")).unwrap();
        let pointer = Pointer {
            sha256,
            size: payload.len() as u64,
        };
        fs::write(slot_work.join("clips/film.mp4"), pointer.bytes()).unwrap();
        assert!(!slot_dir.path().join("state.json").exists());

        // Reject wrong per-run token.
        let denied = fetch_in(
            &slot_work,
            "clips/film.mp4",
            50,
            Some(&fetch_server.socket_path),
            Some("wrong-token".to_owned()),
        )
        .await;
        assert!(
            matches!(denied, Err(FetchError::Host(msg)) if msg.contains("unauthorized")),
            "expected unauthorized error"
        );

        // Fetch uncached pointer via host server.
        fetch_in(
            &slot_work,
            "clips/film.mp4",
            50,
            Some(&fetch_server.socket_path),
            Some(fetch_server.token.clone()),
        )
        .await
        .unwrap();

        let cached = host_dir.path().join("files").join(&sha_hex);
        assert_eq!(fs::read(&cached).unwrap(), payload);
        assert_eq!(
            fs::metadata(&cached).unwrap().permissions().mode() & 0o777,
            0o444
        );
        let linked = slot_work.join("large/clips/film.mp4");
        assert!(fs::symlink_metadata(&linked).unwrap().is_symlink());
        assert_eq!(fs::read(&linked).unwrap(), payload);
        assert_eq!(meta_calls.load(Ordering::SeqCst), 1);

        // Second fetch by raw sha256 hits the host cache without hitting the core again.
        fetch_in(
            &slot_work,
            &sha_hex,
            50,
            Some(&fetch_server.socket_path),
            Some(fetch_server.token.clone()),
        )
        .await
        .unwrap();
        let linked_sha = slot_work.join("large").join(&sha_hex);
        assert!(fs::symlink_metadata(&linked_sha).unwrap().is_symlink());
        assert_eq!(fs::read(&linked_sha).unwrap(), payload);
        assert_eq!(meta_calls.load(Ordering::SeqCst), 1);

        // So does a fetch by pointer, which also notes the use of a file not used for long. The next one leaves the
        // file as it is, so that it disturbs no other fetch that is checking the file.
        let long_ago = SystemTime::UNIX_EPOCH;
        let file = fs::File::open(&cached).unwrap();
        file.set_modified(long_ago).unwrap();
        let mut stamps = Vec::new();
        for _ in 0..2 {
            fetch_in(
                &slot_work,
                "clips/film.mp4",
                50,
                Some(&fetch_server.socket_path),
                Some(fetch_server.token.clone()),
            )
            .await
            .unwrap();
            assert_eq!(meta_calls.load(Ordering::SeqCst), 1);
            stamps.push(Stamp::at(&cached).unwrap());
        }
        assert_ne!(file.metadata().unwrap().modified().unwrap(), long_ago);
        assert_eq!(
            stamps[0], stamps[1],
            "a second use soon after changed the file"
        );

        let sock_dir = fetch_server.socket_dir.clone();
        let pin_dir = fetch_server.pin_dir.clone();
        drop(fetch_server);
        assert!(!sock_dir.exists());
        assert!(!pin_dir.exists());
        server_task.abort();
    }

    #[tokio::test]
    async fn host_fetched_blob_stays_pinned_against_sweep_until_server_drops() {
        let payload = b"pinned blob survives sweep before container symlinks it".to_vec();
        let sha256 = Sha256(Hasher::digest(&payload).into());
        let sha_hex = sha256.to_string();

        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let payload_srv = payload.clone();
        let sha_srv = sha_hex.clone();
        let server_task = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let data = payload_srv.clone();
                let want_sha = sha_srv.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let Ok(n) = stream.read(&mut buf).await else {
                        return;
                    };
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let first = req.lines().next().unwrap_or_default();
                    let resp = if first
                        .starts_with(&format!("GET /api/lina/node/large-files/{want_sha} "))
                    {
                        let body = format!(r#"{{"url":"http://{addr}/blob"}}"#);
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        )
                        .into_bytes()
                    } else if first.starts_with("GET /blob ") {
                        let mut out = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            data.len()
                        )
                        .into_bytes();
                        out.extend_from_slice(&data);
                        out
                    } else {
                        b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                            .to_vec()
                    };
                    let _ = stream.write_all(&resp).await;
                    let _ = stream.shutdown().await;
                });
            }
        });

        let host_dir = TempDir::new("fetch_pin");
        fs::create_dir_all(host_dir.path().join("files")).unwrap();
        fs::write(
            host_dir.path().join("state.json"),
            format!(r#"{{"core":"http://{addr}","token":"host-token","room":1}}"#),
        )
        .unwrap();

        let fetch_server = FetchServer::start(host_dir.path().to_path_buf(), 50)
            .await
            .unwrap();

        // Request host fetch without creating any work/large/ symlink yet.
        request_host_fetch(
            &fetch_server.socket_path,
            fetch_server.token.clone(),
            sha256,
            Some(payload.len() as u64),
            50,
        )
        .await
        .unwrap();

        let cached = host_dir.path().join("files").join(&sha_hex);
        assert!(cached.is_file());

        // Under maximum disk pressure (0-byte limit), the pinned blob must not be evicted.
        assert!(!disk::sweep(host_dir.path(), 0, 0, true).unwrap());
        assert!(cached.is_file());
        assert_eq!(fs::read(&cached).unwrap(), payload);

        // A stale unlocked pin dir (e.g. after SIGKILL) is cleaned up by sweep.
        let stale_pin = host_dir.path().join(disk::FETCH_PINS_DIR).join("stale");
        fs::create_dir_all(&stale_pin).unwrap();
        fs::write(stale_pin.join(disk::FETCH_PIN_LOCK), b"").unwrap();
        fs::write(stale_pin.join(&sha_hex), b"").unwrap();
        assert!(!disk::sweep(host_dir.path(), 0, 0, true).unwrap());
        assert!(!stale_pin.exists());
        assert!(cached.is_file());

        // Once the run's FetchServer drops, the unlinked blob becomes evictable.
        let pin_dir = fetch_server.pin_dir.clone();
        drop(fetch_server);
        assert!(!pin_dir.exists());
        assert!(disk::sweep(host_dir.path(), 0, 0, true).unwrap());
        assert!(!cached.exists());

        server_task.abort();
    }

    #[tokio::test]
    async fn dropping_fetch_server_cancels_in_flight_handlers_and_releases_downloads_lock() {
        let payload = b"stalled download payload".to_vec();
        let sha256 = Sha256(Hasher::digest(&payload).into());
        let sha_hex = sha256.to_string();

        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (started_tx, started_rx) = tokio::sync::oneshot::channel::<()>();
        let started_tx = Arc::new(std::sync::Mutex::new(Some(started_tx)));
        let stall = Arc::new(tokio::sync::Notify::new());
        let stall_srv = Arc::clone(&stall);
        let sha_srv = sha_hex.clone();
        let server_task = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let want_sha = sha_srv.clone();
                let started = Arc::clone(&started_tx);
                let hold = Arc::clone(&stall_srv);
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let Ok(n) = stream.read(&mut buf).await else {
                        return;
                    };
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let first = req.lines().next().unwrap_or_default();
                    if first.starts_with(&format!("GET /api/lina/node/large-files/{want_sha} ")) {
                        let body = format!(r#"{{"url":"http://{addr}/blob"}}"#);
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = stream.write_all(resp.as_bytes()).await;
                        let _ = stream.shutdown().await;
                    } else if first.starts_with("GET /blob ") {
                        let head = "HTTP/1.1 200 OK\r\nContent-Length: 1048576\r\nConnection: close\r\n\r\npartial-bytes";
                        let _ = stream.write_all(head.as_bytes()).await;
                        let _ = stream.flush().await;
                        if let Some(tx) = started.lock().unwrap().take() {
                            let _ = tx.send(());
                        }
                        hold.notified().await;
                    }
                });
            }
        });

        let host_dir = TempDir::new("fetch_cancel");
        fs::create_dir_all(host_dir.path().join("files")).unwrap();
        fs::write(
            host_dir.path().join("state.json"),
            format!(r#"{{"core":"http://{addr}","token":"host-token","room":1}}"#),
        )
        .unwrap();

        let fetch_server = FetchServer::start(host_dir.path().to_path_buf(), 50)
            .await
            .unwrap();
        let sock = fetch_server.socket_path.clone();
        let tok = fetch_server.token.clone();
        let client_task = tokio::spawn(async move {
            request_host_fetch(&sock, tok, sha256, Some(1_048_576), 50).await
        });

        // Wait until the handler has started writing the partial file and holds the downloads lock.
        tokio::time::timeout(Duration::from_secs(5), started_rx)
            .await
            .expect("blob transfer started")
            .unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            let has_partial = fs::read_dir(host_dir.path().join("files"))
                .unwrap()
                .flatten()
                .any(|e| e.file_name().to_string_lossy().starts_with('.'));
            let lock = disk::downloads(host_dir.path()).unwrap();
            let lock_held = match lock.try_lock() {
                Ok(()) => {
                    let _ = lock.unlock();
                    false
                }
                Err(_) => true,
            };
            if has_partial && lock_held {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for active download state"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        let busy = Lock::Downloads.try_hold(host_dir.path(), "test").unwrap();
        let busy = busy.err().unwrap().to_string();
        assert!(busy.contains("by large-file download (pid"), "{busy}");

        // Dropping FetchServer must abort the in-flight handler, release the downloads lock, and
        // remove its partial file.
        drop(fetch_server);

        let release_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            let lock = disk::downloads(host_dir.path()).unwrap();
            let lock_free = match lock.try_lock() {
                Ok(()) => {
                    let _ = lock.unlock();
                    true
                }
                Err(_) => false,
            };
            let partials_left = fs::read_dir(host_dir.path().join("files"))
                .unwrap()
                .flatten()
                .any(|e| e.file_name().to_string_lossy().starts_with('.'));
            if lock_free && !partials_left {
                break;
            }
            assert!(
                tokio::time::Instant::now() < release_deadline,
                "in-flight handler did not cancel cleanly (lock_free={lock_free}, partials_left={partials_left})"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        let client_res = tokio::time::timeout(Duration::from_secs(5), client_task)
            .await
            .expect("client future ended after FetchServer drop")
            .unwrap();
        assert!(client_res.is_err(), "expected error after server drop");

        stall.notify_waiters();
        server_task.abort();
    }
}
