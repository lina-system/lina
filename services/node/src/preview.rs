//! A run's preview (docs/core/preview.md): the run may serve its web result on the port named by `LINA_PREVIEW_PORT`
//! on 127.0.0.1, under the base path `LINA_PREVIEW_BASE`, and while a server of the run's own process group listens there, the node carries the owner's
//! requests to it over calls it makes to the core. Nothing here listens or accepts a connection.

use std::collections::BTreeSet;
use std::io::{self, Write as _};
use std::net::{Ipv4Addr, Shutdown, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use futures_util::StreamExt as _;
use futures_util::stream::FuturesUnordered;
use reqwest::{Method, Url, redirect};
use rustix::process::Pid;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use uuid::Uuid;

use crate::PAUSE;
use crate::protocol::{Core, Handed, Held, Next, PreviewAnswer, PreviewAsk};
use crate::secrets::Search;
use crate::slot::NODE_BIN_IN_CONTAINER;

mod modules;

pub const PORT_ENV: &str = "LINA_PREVIEW_PORT";
/// The path the owner opens the preview at, for a server that takes a base path.
pub const BASE_ENV: &str = "LINA_PREVIEW_BASE";
/// Default in-container loopback port used for container slots (never published on the host).
pub const CONTAINER_PREVIEW_PORT: u16 = 18080;
/// Added to the brief only of a run whose task asked for a preview and that holds a port with both variables set.
pub const NOTICE: &str = "\n\nFor this requested preview, you may run one server at 127.0.0.1:$LINA_PREVIEW_PORT under \
    $LINA_PREVIEW_BASE. Serve only this run's web result. Stop the server when the run ends. Start no other background \
    process. All approval rules still apply.\n";
/// How often a run whose port nothing of it listens on is looked at again.
const LOOK_AGAIN: Duration = Duration::from_secs(2);
/// Under the core's 30 s wait for the answer.
const RUN_ANSWER: Duration = Duration::from_secs(25);
const ANSWER_LIMIT: usize = 8 * 1024 * 1024;
const HEADER_LIMIT: usize = 64 * 1024;
const MAX_INFORMATIONAL_RESPONSES: usize = 16;
const LISTEN: &str = "0A";

/// Ports handed to runs on this node, so two runs never get the same one.
static TAKEN: Mutex<BTreeSet<u16>> = Mutex::new(BTreeSet::new());

fn taken() -> std::sync::MutexGuard<'static, BTreeSet<u16>> {
    TAKEN.lock().unwrap_or_else(|p| p.into_inner())
}

/// A port of 127.0.0.1 handed to a run. For host runs it reserves a free host port until dropped;
/// for container slots it names a container-internal loopback port without opening any host port.
pub struct Port {
    number: u16,
    host_reserved: bool,
}

impl Port {
    pub fn reserve() -> io::Result<Self> {
        loop {
            let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?
                .local_addr()?
                .port();
            if taken().insert(port) {
                return Ok(Self {
                    number: port,
                    host_reserved: true,
                });
            }
        }
    }

    pub fn container() -> Self {
        Self {
            number: CONTAINER_PREVIEW_PORT,
            host_reserved: false,
        }
    }

    pub fn number(&self) -> u16 {
        self.number
    }
}

/// Where the run's preview server listens.
#[derive(Clone, Debug)]
pub enum Target {
    Host {
        port: u16,
    },
    Container {
        port: u16,
        runtime: PathBuf,
        container: String,
    },
}

/// A run's share of a preview, all or none: a port only for a task that asked, and the notice in its brief only when
/// the port is held. `reserve` is asked only for such a task.
pub fn grant(
    asked: bool,
    brief: &mut String,
    reserve: impl FnOnce() -> io::Result<Port>,
) -> Option<Port> {
    let port = asked.then(reserve)?.ok()?;
    brief.push_str(NOTICE);
    Some(port)
}

/// The run's two variables, both or none; the base names this run.
pub fn variables(port: Option<&Port>, run: Uuid) -> Vec<(&'static str, String)> {
    port.map_or_else(Vec::new, |port| {
        vec![
            (PORT_ENV, port.number().to_string()),
            (BASE_ENV, format!("/preview/{run}/")),
        ]
    })
}

impl Drop for Port {
    fn drop(&mut self) {
        if self.host_reserved {
            taken().remove(&self.number);
        }
    }
}

/// Carries the owner's requests to the run's server for as long as it is polled; the drive drops it when the run
/// ends, which ends every request still being carried. It returns early only when it has no HTTP client.
pub async fn carry(
    core: &Core,
    held: Held,
    target: Target,
    led: &OnceLock<Pid>,
    secrets: &[Handed],
) {
    let client = lina_core::http_client::builder()
        .no_proxy()
        .redirect(redirect::Policy::none())
        .timeout(RUN_ANSWER)
        .build();
    let Ok(client) = client else {
        return;
    };
    let mut carrying = FuturesUnordered::new();
    loop {
        // Offered only while a server of the run listens: the owner sees no preview before it is up.
        let Some(&group) = led.get() else {
            tokio::time::sleep(LOOK_AGAIN).await;
            continue;
        };
        if !target_ready(&target, group).await {
            drain_for(&mut carrying, LOOK_AGAIN).await;
            continue;
        }
        let next = core.preview_next(held);
        tokio::pin!(next);
        let next = loop {
            tokio::select! {
                next = &mut next => break next,
                Some(()) = carrying.next(), if !carrying.is_empty() => {}
            }
        };
        match next {
            Ok(Next::Ask(ask)) => {
                carrying.push(answer(core, &client, held, &target, group, secrets, ask))
            }
            Ok(Next::Idle) => {}
            // Also a refused claim: a late renewal gives it back, and a run that is lost is stopped by the poll.
            Err(_) => drain_for(&mut carrying, PAUSE).await,
        }
    }
}

async fn target_ready(target: &Target, group: Pid) -> bool {
    match target {
        Target::Host { port } => owned(*port, group).await,
        Target::Container {
            port,
            runtime,
            container,
        } => container_listening(runtime, container, *port).await,
    }
}

async fn drain_for(carrying: &mut FuturesUnordered<impl Future<Output = ()>>, wait: Duration) {
    let until = tokio::time::Instant::now() + wait;
    while let Ok(Some(())) = tokio::time::timeout_at(until, carrying.next()).await {}
    tokio::time::sleep_until(until).await;
}

async fn answer(
    core: &Core,
    client: &reqwest::Client,
    held: Held,
    target: &Target,
    group: Pid,
    secrets: &[Handed],
    ask: PreviewAsk,
) {
    let id = ask.ask;
    let answer = if target_ready(target, group).await {
        let base = format!("/preview/{}/", held.run);
        match target {
            Target::Host { port } => relay(client, *port, &base, ask, secrets).await,
            Target::Container {
                port,
                runtime,
                container,
            } => relay_container(runtime, container, *port, &base, ask, secrets).await,
        }
    } else {
        None
    };
    let answer = answer.unwrap_or(PreviewAnswer {
        status: 502,
        headers: Vec::new(),
        body: Vec::new(),
    });
    let _ = core.preview_answer(held, id, &answer).await;
}

/// The run's server's answer to `ask`, or `None` when it did not answer in time, answered above the limit, or its
/// answer holds a value of the run's secrets. A page with module scripts comes with its modules in it.
async fn relay(
    client: &reqwest::Client,
    port: u16,
    base: &str,
    ask: PreviewAsk,
    secrets: &[Handed],
) -> Option<PreviewAnswer> {
    let started = tokio::time::Instant::now();
    let url = address(port, &ask.path)?;
    let method = Method::from_bytes(ask.method.as_bytes()).ok()?;
    let get = method == Method::GET;
    let mut req = client.request(method, url.clone()).body(ask.body);
    for (name, value) in &ask.headers {
        req = req.header(name, value);
    }
    let mut resp = req.send().await.ok()?;
    let status = resp.status().as_u16();
    let mut headers: Vec<(String, String)> = resp
        .headers()
        .iter()
        .filter_map(|(k, v)| Some((k.as_str().to_owned(), v.to_str().ok()?.to_owned())))
        .collect();
    let mut body = Vec::new();
    while let Some(chunk) = resp.chunk().await.ok()? {
        body.extend_from_slice(&chunk);
        if body.len() > ANSWER_LIMIT {
            return None;
        }
    }
    let html = headers
        .iter()
        .any(|(k, v)| k == "content-type" && v.to_ascii_lowercase().starts_with("text/html"));
    if get && status == 200 && html {
        let page = std::str::from_utf8(&body).ok();
        let read = |file: Url| self::file(client, file);
        let carried = match page {
            Some(page) => tokio::time::timeout_at(
                started + RUN_ANSWER,
                modules::carried(&url, base, page, ANSWER_LIMIT, read),
            )
            .await
            .ok()
            .flatten(),
            None => None,
        };
        if let Some(carried) = carried {
            body = carried.into_bytes();
            // Validators and the length were the page's alone, not of the page with its modules.
            headers.retain(|(k, _)| {
                !matches!(k.as_str(), "content-length" | "etag" | "last-modified")
            });
        }
    }
    // Checked after the modules are in: a secret in a module never leaves either.
    let leaks = |bytes: &[u8]| Search::new(secrets).feed(bytes).is_some();
    if leaks(&body) || headers.iter().any(|(_, v)| leaks(v.as_bytes())) {
        return None;
    }
    Some(PreviewAnswer {
        status,
        headers,
        body,
    })
}

/// One file the page imports, read from the run's server; `None` for anything but a whole `200` under the limit.
async fn file(client: &reqwest::Client, url: Url) -> Option<modules::Fetched> {
    let mut resp = client.get(url).send().await.ok()?;
    if resp.status() != reqwest::StatusCode::OK {
        return None;
    }
    let kind = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let mut body = Vec::new();
    while let Some(chunk) = resp.chunk().await.ok()? {
        body.extend_from_slice(&chunk);
        if body.len() > ANSWER_LIMIT {
            return None;
        }
    }
    Some(modules::Fetched { kind, body })
}

/// The run's server at `path`; `None` for a path that would name another host or port.
fn address(port: u16, path: &str) -> Option<Url> {
    if !path.starts_with('/') {
        return None;
    }
    let url = Url::parse(&format!("http://127.0.0.1:{port}{path}")).ok()?;
    (url.host_str() == Some("127.0.0.1") && url.port() == Some(port)).then_some(url)
}

/// Bridges stdin/stdout to `127.0.0.1:<port>` inside a container (`lina-node preview-connect <port>`).
pub fn connect_loopback(port: u16) -> io::Result<()> {
    let mut reader = TcpStream::connect((Ipv4Addr::LOCALHOST, port))?;
    let mut writer = reader.try_clone()?;
    let send = std::thread::spawn(move || {
        let mut stdin = io::stdin().lock();
        let _ = io::copy(&mut stdin, &mut writer);
        let _ = writer.shutdown(Shutdown::Write);
    });
    let mut stdout = io::stdout().lock();
    let res = io::copy(&mut reader, &mut stdout).and_then(|_| stdout.flush());
    drop(reader);
    drop(send);
    res
}

/// Relays one preview request to `127.0.0.1:<port>` inside `container` via `runtime exec -i` without
/// opening any host port.
async fn relay_container(
    runtime: &Path,
    container: &str,
    port: u16,
    base: &str,
    ask: PreviewAsk,
    secrets: &[Handed],
) -> Option<PreviewAnswer> {
    let started = tokio::time::Instant::now();
    let url = address(port, &ask.path)?;
    let method = Method::from_bytes(ask.method.as_bytes()).ok()?;
    let get = method == Method::GET;
    let path_and_query = url_path_and_query(&url);
    let (status, mut headers, mut body) = container_http_request(
        runtime,
        container,
        port,
        method.as_str(),
        &path_and_query,
        &ask.headers,
        &ask.body,
        started + RUN_ANSWER,
    )
    .await?;
    let html = headers
        .iter()
        .any(|(k, v)| k == "content-type" && v.to_ascii_lowercase().starts_with("text/html"));
    if get && status == 200 && html {
        let page = std::str::from_utf8(&body).ok();
        let deadline = started + RUN_ANSWER;
        let read = |file: Url| container_file(runtime, container, port, file, deadline);
        let carried = match page {
            Some(page) => tokio::time::timeout_at(
                deadline,
                modules::carried(&url, base, page, ANSWER_LIMIT, read),
            )
            .await
            .ok()
            .flatten(),
            None => None,
        };
        if let Some(carried) = carried {
            body = carried.into_bytes();
            headers.retain(|(k, _)| {
                !matches!(k.as_str(), "content-length" | "etag" | "last-modified")
            });
        }
    }
    let leaks = |bytes: &[u8]| Search::new(secrets).feed(bytes).is_some();
    if leaks(&body) || headers.iter().any(|(_, v)| leaks(v.as_bytes())) {
        return None;
    }
    Some(PreviewAnswer {
        status,
        headers,
        body,
    })
}

async fn container_file(
    runtime: &Path,
    container: &str,
    port: u16,
    url: Url,
    deadline: tokio::time::Instant,
) -> Option<modules::Fetched> {
    let path_and_query = url_path_and_query(&url);
    let (status, headers, body) = container_http_request(
        runtime,
        container,
        port,
        "GET",
        &path_and_query,
        &[],
        &[],
        deadline,
    )
    .await?;
    if status != 200 {
        return None;
    }
    let kind = headers
        .iter()
        .find(|(k, _)| k == "content-type")
        .map(|(_, v)| v.clone())
        .unwrap_or_default();
    Some(modules::Fetched { kind, body })
}

fn url_path_and_query(url: &Url) -> String {
    match url.query() {
        Some(q) => format!("{}?{q}", url.path()),
        None => url.path().to_owned(),
    }
}

fn container_connect_script() -> String {
    format!(
        r#"port="$1"
if [ -x "{node_bin}" ] && "{node_bin}" --version >/dev/null 2>&1; then
  exec "{node_bin}" preview-connect "$port"
elif command -v python3 >/dev/null 2>&1; then
  exec python3 -c '
import select, socket, sys
s = socket.create_connection(("127.0.0.1", int(sys.argv[1])), timeout=10)
s.settimeout(25)
stdin_fd = sys.stdin.buffer.fileno()
stdout = sys.stdout.buffer
stdin_open = True
while True:
    rlist = [s] + ([stdin_fd] if stdin_open else [])
    r, _, _ = select.select(rlist, [], [], 25)
    if not r:
        break
    if stdin_fd in r:
        data = sys.stdin.buffer.read1(65536)
        if not data:
            stdin_open = False
            try:
                s.shutdown(socket.SHUT_WR)
            except OSError:
                pass
        else:
            s.sendall(data)
    if s in r:
        data = s.recv(65536)
        if not data:
            break
        stdout.write(data)
        stdout.flush()
' "$port"
elif command -v socat >/dev/null 2>&1; then
  exec socat STDIO "TCP:127.0.0.1:$port"
elif command -v nc >/dev/null 2>&1; then
  exec nc 127.0.0.1 "$port"
else
  exit 127
fi"#,
        node_bin = NODE_BIN_IN_CONTAINER,
    )
}

type ParsedHttpResponse = (u16, Vec<(String, String)>, Vec<u8>);

#[allow(
    clippy::too_many_arguments,
    reason = "forwards runtime, container, HTTP request parts, and deadline to one exec helper"
)]
async fn container_http_request(
    runtime: &Path,
    container: &str,
    port: u16,
    method: &str,
    path: &str,
    headers: &[(String, String)],
    body: &[u8],
    deadline: tokio::time::Instant,
) -> Option<ParsedHttpResponse> {
    let raw_req = build_http_request(method, path, port, headers, body);
    let mut cmd = tokio::process::Command::new(runtime);
    cmd.args([
        "exec",
        "-i",
        container,
        "/bin/sh",
        "-c",
        &container_connect_script(),
        "sh",
        &port.to_string(),
    ])
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::null())
    .kill_on_drop(true);
    let mut child = cmd.spawn().ok()?;
    let mut stdin = child.stdin.take()?;
    let mut stdout = child.stdout.take()?;

    let io_fut = async {
        stdin.write_all(&raw_req).await.ok()?;
        let _ = stdin.shutdown().await;
        drop(stdin);

        let max_wire = HEADER_LIMIT + ANSWER_LIMIT + (ANSWER_LIMIT / 16) + 4096;
        let mut raw_resp = Vec::new();
        let mut chunk = [0u8; 16 * 1024];
        loop {
            let n = stdout.read(&mut chunk).await.ok()?;
            if n == 0 {
                break;
            }
            if raw_resp.len().saturating_add(n) > max_wire {
                return None;
            }
            raw_resp.extend_from_slice(&chunk[..n]);
        }
        let _ = child.wait().await;
        parse_http_response(&raw_resp, ANSWER_LIMIT, method)
    };
    tokio::time::timeout_at(deadline, io_fut)
        .await
        .ok()
        .flatten()
}

fn build_http_request(
    method: &str,
    path: &str,
    port: u16,
    headers: &[(String, String)],
    body: &[u8],
) -> Vec<u8> {
    let mut out = Vec::with_capacity(256 + body.len());
    out.extend_from_slice(format!("{method} {path} HTTP/1.1\r\n").as_bytes());
    out.extend_from_slice(format!("Host: 127.0.0.1:{port}\r\n").as_bytes());
    out.extend_from_slice(b"Connection: close\r\n");
    for (name, value) in headers {
        let lower = name.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "host" | "connection" | "content-length" | "transfer-encoding"
        ) || name.contains(['\r', '\n'])
            || value.contains(['\r', '\n'])
        {
            continue;
        }
        out.extend_from_slice(format!("{name}: {value}\r\n").as_bytes());
    }
    if !body.is_empty() || matches!(method, "POST" | "PUT" | "PATCH") {
        out.extend_from_slice(format!("Content-Length: {}\r\n", body.len()).as_bytes());
    }
    out.extend_from_slice(b"\r\n");
    out.extend_from_slice(body);
    out
}

fn parse_http_response(
    raw: &[u8],
    limit: usize,
    request_method: &str,
) -> Option<ParsedHttpResponse> {
    let mut remaining = raw;
    let mut total_header_bytes = 0usize;
    let mut skipped = 0usize;

    loop {
        let header_end = remaining.windows(4).position(|w| w == b"\r\n\r\n")?;
        let block_len = header_end.checked_add(4)?;
        total_header_bytes = total_header_bytes.saturating_add(block_len);
        if header_end > HEADER_LIMIT || total_header_bytes > HEADER_LIMIT {
            return None;
        }
        let head = std::str::from_utf8(&remaining[..header_end]).ok()?;
        let mut lines = head.split("\r\n");
        let status_line = lines.next()?;
        let mut parts = status_line.split_whitespace();
        let version = parts.next()?;
        if !version.starts_with("HTTP/1.") {
            return None;
        }
        let status: u16 = parts.next()?.parse().ok()?;
        let mut headers = Vec::new();
        let mut chunked = false;
        let mut content_length: Option<usize> = None;
        for line in lines {
            if line.is_empty() {
                continue;
            }
            let (name, value) = line.split_once(':')?;
            let key = name.trim().to_ascii_lowercase();
            let val = value.trim().to_owned();
            if key == "transfer-encoding" && val.to_ascii_lowercase().contains("chunked") {
                chunked = true;
            } else if key == "content-length" {
                content_length = val.parse().ok();
            }
            headers.push((key, val));
        }
        let rest = &remaining[block_len..];
        // Skip 1xx interim responses (100 Continue, 102 Processing, 103 Early Hints, etc.)
        // until the final response. 101 Switching Protocols ends HTTP/1.x framing.
        if matches!(status, 100..=199) && status != 101 {
            skipped += 1;
            if skipped > MAX_INFORMATIONAL_RESPONSES {
                return None;
            }
            remaining = rest;
            continue;
        }
        let no_body =
            request_method.eq_ignore_ascii_case("HEAD") || matches!(status, 101 | 204 | 304);
        let body = if no_body {
            Vec::new()
        } else if chunked {
            decode_chunked(rest, limit)?
        } else if let Some(len) = content_length {
            if len > limit || rest.len() < len {
                return None;
            }
            rest[..len].to_vec()
        } else {
            if rest.len() > limit {
                return None;
            }
            rest.to_vec()
        };
        return Some((status, headers, body));
    }
}

fn decode_chunked(mut input: &[u8], limit: usize) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let crlf = input.windows(2).position(|w| w == b"\r\n")?;
        let size_line = std::str::from_utf8(&input[..crlf]).ok()?;
        let hex = size_line.split(';').next()?.trim();
        let size = usize::from_str_radix(hex, 16).ok()?;
        input = &input[crlf + 2..];
        if size == 0 {
            return Some(out);
        }
        if out.len().saturating_add(size) > limit || input.len() < size + 2 {
            return None;
        }
        out.extend_from_slice(&input[..size]);
        if &input[size..size + 2] != b"\r\n" {
            return None;
        }
        input = &input[size + 2..];
    }
}

/// Checks whether a process inside `container` is listening on `port` by reading its `/proc/net/tcp*`.
/// Because the container has its own network namespace, any listener there belongs to this run.
async fn container_listening(runtime: &Path, container: &str, port: u16) -> bool {
    let mut cmd = tokio::process::Command::new(runtime);
    cmd.args([
        "exec",
        container,
        "/bin/sh",
        "-c",
        "cat /proc/net/tcp /proc/net/tcp6 2>/dev/null || true",
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::null())
    .kill_on_drop(true);
    let Ok(Ok(out)) = tokio::time::timeout(Duration::from_secs(5), cmd.output()).await else {
        return false;
    };
    if !out.status.success() {
        return false;
    }
    let table = String::from_utf8_lossy(&out.stdout);
    !proc_net_tcp_sockets(&table, port).is_empty()
}

/// Socket inodes listening on `port` in `/proc/net/tcp*`.
pub(crate) fn proc_net_tcp_sockets(table: &str, port: u16) -> BTreeSet<u64> {
    table
        .lines()
        .filter_map(|line| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            let local = fields.get(1)?;
            let (_, hex) = local.rsplit_once(':')?;
            let listens = u16::from_str_radix(hex, 16).ok()? == port && *fields.get(3)? == LISTEN;
            listens.then(|| fields.get(9)?.parse().ok()).flatten()
        })
        .collect()
}

/// Whether something listens on `port` and every listener there is a process of the run's group. A port nothing of
/// the run holds, or one another process took, is never carried.
async fn owned(port: u16, group: Pid) -> bool {
    listeners(port)
        .await
        .is_some_and(|groups| !groups.is_empty() && groups.iter().all(|&g| g == group))
}

/// The process groups of the processes listening on `port`.
#[cfg(target_os = "linux")]
async fn listeners(port: u16) -> Option<Vec<Pid>> {
    tokio::task::spawn_blocking(move || linux::listeners(port))
        .await
        .ok()?
}

#[cfg(target_os = "macos")]
async fn listeners(port: u16) -> Option<Vec<Pid>> {
    let mut lsof = tokio::process::Command::new("/usr/sbin/lsof");
    lsof.args(["-nP", &format!("-iTCP:{port}"), "-sTCP:LISTEN", "-Fg"])
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    let out = tokio::time::timeout(Duration::from_secs(5), lsof.output())
        .await
        .ok()?
        .ok()?;
    let groups = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.strip_prefix('g')?.parse().ok())
        .filter_map(Pid::from_raw)
        .collect();
    Some(groups)
}

#[cfg(target_os = "linux")]
mod linux {
    use std::collections::BTreeSet;
    use std::fs;

    use rustix::process::{self, Pid};

    pub fn listeners(port: u16) -> Option<Vec<Pid>> {
        let mut sockets: BTreeSet<u64> = ["/proc/net/tcp", "/proc/net/tcp6"]
            .iter()
            .filter_map(|t| fs::read_to_string(t).ok())
            .flat_map(|t| super::proc_net_tcp_sockets(&t, port))
            .collect();
        let mut groups = Vec::new();
        for entry in fs::read_dir("/proc").ok()?.flatten() {
            if sockets.is_empty() {
                break;
            }
            let Some(pid) = entry
                .file_name()
                .to_str()
                .and_then(|p| p.parse().ok())
                .and_then(Pid::from_raw)
            else {
                continue;
            };
            let Ok(fds) = fs::read_dir(entry.path().join("fd")) else {
                continue;
            };
            let held: Vec<u64> = fds
                .flatten()
                .filter_map(|fd| fs::read_link(fd.path()).ok())
                .filter_map(|link| {
                    link.to_str()?
                        .strip_prefix("socket:[")?
                        .strip_suffix(']')?
                        .parse()
                        .ok()
                })
                .filter(|inode| sockets.contains(inode))
                .collect();
            if held.is_empty() {
                continue;
            }
            groups.push(process::getpgid(Some(pid)).ok()?);
            for inode in held {
                sockets.remove(&inode);
            }
        }
        // A listener no process of ours shows is another user's: not the run's.
        if !sockets.is_empty() {
            groups.push(Pid::from_raw(i32::MAX).expect("positive"));
        }
        Some(groups)
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::process::CommandExt as _;
    use std::process::Command;

    use super::*;

    #[test]
    fn two_runs_never_hold_one_port_and_an_ended_run_gives_its_back() {
        let (a, b) = (Port::reserve().unwrap(), Port::reserve().unwrap());
        assert_ne!(a.number(), b.number());
        let number = a.number();
        assert!(taken().contains(&number));
        drop(a);
        assert!(!taken().contains(&number));
    }

    /// A failed reservation gives the run exactly what a run that never asked gets.
    #[test]
    fn a_reservation_that_fails_leaves_the_run_as_if_it_never_asked() {
        let run = Uuid::new_v4();
        let given = |asked: bool, reserve: fn() -> io::Result<Port>| {
            let mut brief = String::from("do it\n\nRules of this run:\n- one\n");
            let port = grant(asked, &mut brief, reserve);
            let variables = variables(port.as_ref(), run);
            (brief, variables, port.is_some())
        };
        let unasked = given(false, || panic!("a task that did not ask reserves nothing"));
        let failed = given(true, || Err(io::Error::other("no free port")));
        assert_eq!(failed, unasked);
        assert!(unasked.1.is_empty());
        let (brief, variables, held) = given(true, Port::reserve);
        assert!(held && brief.ends_with(NOTICE) && brief.matches(NOTICE).count() == 1);
        assert_eq!(
            variables.iter().map(|(k, _)| *k).collect::<Vec<_>>(),
            [PORT_ENV, BASE_ENV]
        );
        assert_eq!(variables[1].1, format!("/preview/{run}/"));
    }

    #[test]
    fn a_path_never_names_another_host_or_port() {
        for (path, kept) in [
            (
                "/index.html?a=1",
                Some("http://127.0.0.1:4000/index.html?a=1"),
            ),
            (
                "//evil.example/x",
                Some("http://127.0.0.1:4000//evil.example/x"),
            ),
            (
                "/@evil.example",
                Some("http://127.0.0.1:4000/@evil.example"),
            ),
            ("@evil.example/x", None),
            ("http://evil.example/", None),
            (".evil.example", None),
            ("", None),
        ] {
            assert_eq!(
                address(4000, path).map(String::from).as_deref(),
                kept,
                "{path}"
            );
        }
    }

    #[test]
    fn an_answer_holding_a_secret_never_leaves() {
        let secrets = [crate::test_support::handed("API", b"s3cr3t-value")];
        let leaks = |bytes: &[u8]| Search::new(&secrets).feed(bytes).is_some();
        assert!(leaks(b"<p>s3cr3t-value</p>"));
        assert!(!leaks(b"<p>hello</p>"));
    }

    /// A listener of the run's own group is carried; a free port and another group's listener are not.
    #[tokio::test]
    async fn only_a_server_of_the_run_s_own_group_is_carried() {
        let port = Port::reserve().unwrap();
        let script = format!(
            "import socket,time\ns=socket.socket()\ns.bind(('127.0.0.1',{}))\ns.listen()\ntime.sleep(30)",
            port.number()
        );
        let mut server = Command::new("python3")
            .args(["-c", &script])
            .process_group(0)
            .spawn()
            .unwrap();
        let group = Pid::from_raw(i32::try_from(server.id()).unwrap()).unwrap();
        let other = Pid::from_raw(i32::try_from(std::process::id()).unwrap()).unwrap();
        let mut listened = false;
        for _ in 0..100 {
            if listeners(port.number())
                .await
                .is_some_and(|g| !g.is_empty())
            {
                listened = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let (mine, theirs) = (
            owned(port.number(), group).await,
            owned(port.number(), other).await,
        );
        server.kill().unwrap();
        server.wait().unwrap();
        assert!(listened, "the server never listened");
        assert!(mine && !theirs);
        assert!(
            !owned(port.number(), group).await,
            "nothing listens any more"
        );
    }

    /// A renewal that comes late gives the run its lease back, so one refusal must not end its preview.
    #[tokio::test]
    async fn a_run_refused_while_its_lease_had_run_out_is_offered_again() {
        let (asked, mut asks) = tokio::sync::mpsc::unbounded_channel();
        let router = axum::Router::new().fallback(async move || {
            asked.send(()).unwrap();
            axum::http::StatusCode::CONFLICT
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        // The same listener stands in for the run's server: it belongs to this process's group.
        let port = listener.local_addr().unwrap().port();
        let core = Core::new(&format!("http://127.0.0.1:{port}"), "test".into()).unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await });
        let led = OnceLock::from(rustix::process::getpgrp());
        let held = Held {
            run: Uuid::new_v4(),
            claim: Uuid::new_v4(),
        };
        let twice = async {
            asks.recv().await.unwrap();
            asks.recv().await.unwrap();
        };
        tokio::select! {
            () = carry(&core, held, Target::Host { port }, &led, &[]) => panic!("the offer ended at the first refusal"),
            asked = tokio::time::timeout(Duration::from_secs(60), twice) => asked.expect("asked only once"),
        }
    }

    #[test]
    fn container_port_opens_no_host_port_and_parses_proc_net_and_http() {
        let port = Port::container();
        assert_eq!(port.number(), CONTAINER_PREVIEW_PORT);
        assert!(!taken().contains(&port.number()));
        drop(port);

        // 18080 == 0x46A0
        let table = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n   0: 0100007F:46A0 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 424242 1 0000000000000000 100 0 0 10 0\n   1: 0100007F:1F90 00000000:0000 01 00000000:00000000 00:00000000 00000000  1000        0 999999 1 0000000000000000 100 0 0 10 0\n";
        let inodes = proc_net_tcp_sockets(table, CONTAINER_PREVIEW_PORT);
        assert_eq!(inodes, BTreeSet::from([424242]));
        assert!(proc_net_tcp_sockets(table, 8080).is_empty());

        let req = build_http_request(
            "GET",
            "/preview/run/index.html",
            18080,
            &[
                ("Accept".to_owned(), "text/html".to_owned()),
                ("Host".to_owned(), "evil.example".to_owned()),
            ],
            &[],
        );
        let req_str = String::from_utf8(req).unwrap();
        assert!(req_str.starts_with("GET /preview/run/index.html HTTP/1.1\r\n"));
        assert!(req_str.contains("Host: 127.0.0.1:18080\r\n"));
        assert!(!req_str.contains("evil.example"));

        let fixed = b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 5\r\n\r\nhello";
        let (st, hdrs, body) = parse_http_response(fixed, 1024, "GET").unwrap();
        assert_eq!(st, 200);
        assert_eq!(body, b"hello");
        assert!(
            hdrs.iter()
                .any(|(k, v)| k == "content-type" && v == "text/html")
        );

        let chunked = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n";
        let (st, _, body) = parse_http_response(chunked, 1024, "GET").unwrap();
        assert_eq!(st, 200);
        assert_eq!(body, b"hello world");

        assert!(parse_http_response(fixed, 3, "GET").is_none());

        // HEAD and bodyless status codes (204/304) must parse cleanly with an empty body even when
        // Content-Length advertises a non-zero entity length.
        let head_resp =
            b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 123\r\n\r\n";
        let (st, hdrs, body) = parse_http_response(head_resp, 1024, "HEAD").unwrap();
        assert_eq!(st, 200);
        assert!(body.is_empty());
        assert!(
            hdrs.iter()
                .any(|(k, v)| k == "content-length" && v == "123")
        );

        let no_content = b"HTTP/1.1 204 No Content\r\n\r\n";
        let (st, _, body) = parse_http_response(no_content, 1024, "GET").unwrap();
        assert_eq!(st, 204);
        assert!(body.is_empty());

        let not_modified = b"HTTP/1.1 304 Not Modified\r\nContent-Length: 42\r\n\r\n";
        let (st, _, body) = parse_http_response(not_modified, 1024, "GET").unwrap();
        assert_eq!(st, 304);
        assert!(body.is_empty());
    }

    #[test]
    fn parse_http_response_skips_1xx_informational_responses() {
        // (a) 103 Early Hints followed by 200 OK with Content-Length body.
        let early_hints = b"HTTP/1.1 103 Early Hints\r\nLink: </app.js>; rel=preload; as=script\r\n\r\nHTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 11\r\n\r\nhello world";
        let (st, hdrs, body) = parse_http_response(early_hints, 1024, "GET").unwrap();
        assert_eq!(st, 200);
        assert_eq!(body, b"hello world");
        assert!(
            hdrs.iter()
                .any(|(k, v)| k == "content-type" && v == "text/html")
        );
        assert!(!hdrs.iter().any(|(k, _)| k == "link"));

        // (b) Multiple 1xx blocks (100 Continue + 103 Early Hints) followed by 200 OK.
        let multi_1xx = b"HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 103 Early Hints\r\nLink: </style.css>; rel=preload\r\n\r\nHTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 4\r\n\r\ndone";
        let (st, hdrs, body) = parse_http_response(multi_1xx, 1024, "POST").unwrap();
        assert_eq!(st, 200);
        assert_eq!(body, b"done");
        assert!(
            hdrs.iter()
                .any(|(k, v)| k == "content-type" && v == "text/plain")
        );

        // (c) 1xx followed by chunked final response.
        let chunked_after_1xx = b"HTTP/1.1 103 Early Hints\r\nLink: </m.js>; rel=modulepreload\r\n\r\nHTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n6\r\n chunk\r\n0\r\n\r\n";
        let (st, _, body) = parse_http_response(chunked_after_1xx, 1024, "GET").unwrap();
        assert_eq!(st, 200);
        assert_eq!(body, b"hello chunk");

        // 101 Switching Protocols terminates HTTP/1.x framing and returns immediately.
        let switching =
            b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\n";
        let (st, hdrs, body) = parse_http_response(switching, 1024, "GET").unwrap();
        assert_eq!(st, 101);
        assert!(body.is_empty());
        assert!(hdrs.iter().any(|(k, v)| k == "upgrade" && v == "websocket"));

        // Lone 1xx with no final response is rejected.
        let lone_100 = b"HTTP/1.1 100 Continue\r\n\r\n";
        assert!(parse_http_response(lone_100, 1024, "GET").is_none());

        // Excess 1xx blocks hit the loop bound and are rejected.
        let mut flooded = Vec::new();
        for _ in 0..=MAX_INFORMATIONAL_RESPONSES {
            flooded.extend_from_slice(b"HTTP/1.1 100 Continue\r\n\r\n");
        }
        flooded.extend_from_slice(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
        assert!(parse_http_response(&flooded, 1024, "GET").is_none());
    }
}
