//! A run's preview (docs/core/preview.md): the run may serve its web result on the port named by `LINA_PREVIEW_PORT`
//! on 127.0.0.1, under the base path `LINA_PREVIEW_BASE`, and while a server of the run's own process group listens there, the node carries the owner's
//! requests to it over calls it makes to the core. Nothing here listens or accepts a connection.

use std::collections::BTreeSet;
use std::io;
use std::net::{Ipv4Addr, TcpListener};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use futures_util::StreamExt as _;
use futures_util::stream::FuturesUnordered;
use reqwest::{Method, Url, redirect};
use rustix::process::Pid;
use uuid::Uuid;

use crate::PAUSE;
use crate::protocol::{Core, Handed, Held, Next, PreviewAnswer, PreviewAsk};
use crate::secrets::Search;

mod modules;

pub const PORT_ENV: &str = "LINA_PREVIEW_PORT";
/// The path the owner opens the preview at, for a server that takes a base path.
pub const BASE_ENV: &str = "LINA_PREVIEW_BASE";
/// Added to the brief only of a run whose task asked for a preview and that holds a port with both variables set.
pub const NOTICE: &str = "\n\nFor this requested preview, you may run one server at 127.0.0.1:$LINA_PREVIEW_PORT under \
    $LINA_PREVIEW_BASE. Serve only this run's web result. Stop the server when the run ends. Start no other background \
    helper. All approval rules still apply.\n";
/// How often a run whose port nothing of it listens on is looked at again.
const LOOK_AGAIN: Duration = Duration::from_secs(2);
/// Under the core's 30 s wait for the answer.
const RUN_ANSWER: Duration = Duration::from_secs(25);
const ANSWER_LIMIT: usize = 8 * 1024 * 1024;

/// Ports handed to runs on this node, so two runs never get the same one.
static TAKEN: Mutex<BTreeSet<u16>> = Mutex::new(BTreeSet::new());

fn taken() -> std::sync::MutexGuard<'static, BTreeSet<u16>> {
    TAKEN.lock().unwrap_or_else(|p| p.into_inner())
}

/// A port of 127.0.0.1 that was free when the run started, given back when the run's drive ends.
pub struct Port(u16);

impl Port {
    pub fn reserve() -> io::Result<Self> {
        loop {
            let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?
                .local_addr()?
                .port();
            if taken().insert(port) {
                return Ok(Self(port));
            }
        }
    }

    pub fn number(&self) -> u16 {
        self.0
    }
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
        taken().remove(&self.0);
    }
}

/// Carries the owner's requests to the run's server for as long as it is polled; the drive drops it when the run
/// ends, which ends every request still being carried. It returns early only when it can carry nothing more: no HTTP
/// client, or the claim no longer holds the run.
pub async fn carry(core: &Core, held: Held, port: u16, led: &OnceLock<Pid>, secrets: &[Handed]) {
    let client = reqwest::Client::builder()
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
        if !owned(port, group).await {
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
                carrying.push(answer(core, &client, held, port, group, secrets, ask))
            }
            Ok(Next::Idle) => {}
            Ok(Next::Stale) => {
                while carrying.next().await.is_some() {}
                return;
            }
            Err(_) => drain_for(&mut carrying, PAUSE).await,
        }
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
    port: u16,
    group: Pid,
    secrets: &[Handed],
    ask: PreviewAsk,
) {
    let id = ask.ask;
    let answer = if owned(port, group).await {
        let base = format!("/preview/{}/", held.run);
        relay(client, port, &base, ask, secrets).await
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
        let read = async |file: Url| self::file(client, file).await;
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

    const LISTEN: &str = "0A";

    /// The socket inodes listening on `port` in `/proc/net/tcp*`.
    pub fn sockets(table: &str, port: u16) -> BTreeSet<u64> {
        table
            .lines()
            .skip(1)
            .filter_map(|line| {
                let fields: Vec<&str> = line.split_whitespace().collect();
                let local = fields.get(1)?;
                let (_, hex) = local.rsplit_once(':')?;
                let listens =
                    u16::from_str_radix(hex, 16).ok()? == port && *fields.get(3)? == LISTEN;
                listens.then(|| fields.get(9)?.parse().ok()).flatten()
            })
            .collect()
    }

    pub fn listeners(port: u16) -> Option<Vec<Pid>> {
        let mut sockets: BTreeSet<u64> = ["/proc/net/tcp", "/proc/net/tcp6"]
            .iter()
            .filter_map(|t| fs::read_to_string(t).ok())
            .flat_map(|t| self::sockets(&t, port))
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
}
