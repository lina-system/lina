// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The app API over HTTP on a loopback address. `contracts/openapi/` is the
//! source for every route and field here.
//!
//! This file has the listener, who gets in and which file answers. [`app`] has the routes of
//! LINA's clients. [`node`] and [`telegram`] have those that Psyche replaces (LINA 0001):
//! each leaves with its file, its `mod` line and its arm in [`route`].

use std::collections::HashMap;
use std::io::{self, BufReader};
use std::net::{SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::backend::{Channels, Fault, RuntimeBackend, StoreBackend, Uuid};
use crate::engine::{Config, Engine, Refusal};
use crate::http::{self, Request};
use crate::json::Json;

mod actions;
mod app;
mod node;
mod settings;
mod telegram;

const CONNECTIONS: usize = 64;

struct Shared {
    engine: Engine,
    token: String,
    tickets: Mutex<HashMap<String, Instant>>,
    connections: AtomicUsize,
    closing: AtomicBool,
}

/// A running core. Dropping it ends the reply that runs and closes the port.
pub struct Server {
    addr: SocketAddr,
    shared: Arc<Shared>,
    threads: Vec<JoinHandle<()>>,
}

impl Server {
    /// Binds first and starts up behind the open port, so liveness and readiness
    /// can be told apart. A client gets in only with `token`.
    pub fn start(
        listen: impl ToSocketAddrs,
        token: String,
        config: Config,
        store: Box<dyn StoreBackend>,
        channels: Channels,
        runtime: Box<dyn RuntimeBackend>,
    ) -> io::Result<Self> {
        let invalid = |message| io::Error::new(io::ErrorKind::InvalidInput, message);
        if token.is_empty() || config.nodes.iter().any(|node| node.token.is_empty()) {
            return Err(invalid("a token is required"));
        }
        if config.node_lease.is_zero() {
            return Err(invalid("a node needs a lease"));
        }
        let addrs: Vec<_> = listen.to_socket_addrs()?.collect();
        if addrs.is_empty() || !addrs.iter().all(|addr| addr.ip().is_loopback()) {
            return Err(invalid(
                "plain HTTP carries the token, so only a loopback address is served",
            ));
        }
        let listener = TcpListener::bind(addrs.as_slice())?;
        let addr = listener.local_addr()?;
        let shared = Arc::new(Shared {
            engine: Engine::new(config, store, channels, runtime)?,
            token,
            tickets: Mutex::default(),
            connections: AtomicUsize::new(0),
            closing: AtomicBool::new(false),
        });
        let accept = {
            let shared = shared.clone();
            thread::spawn(move || accept(&listener, &shared))
        };
        let run = {
            let shared = shared.clone();
            thread::spawn(move || shared.engine.run())
        };
        let review = {
            let shared = shared.clone();
            thread::spawn(move || shared.engine.review())
        };
        Ok(Self {
            addr,
            shared,
            threads: vec![accept, run, review],
        })
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Withdraws a message of the owner: its text, the reply and what it asked to send leave the
    /// journal, the runtime and the memory of this process. That something was sent stays.
    pub fn withdraw(&self, request: Uuid) -> Result<(), Fault> {
        self.shared.engine.withdraw(request)
    }

    /// Serves until the process ends.
    pub fn wait(mut self) {
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.shared.closing.store(true, Ordering::SeqCst);
        self.shared.engine.close();
        // The accept loop notices the end on its next connection.
        let _ = TcpStream::connect(self.addr);
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}

fn accept(listener: &TcpListener, shared: &Arc<Shared>) {
    for stream in listener.incoming() {
        if shared.closing.load(Ordering::SeqCst) {
            return;
        }
        let Ok(mut stream) = stream else {
            // Out of file descriptors, for example. Do not spin on it.
            thread::sleep(Duration::from_millis(50));
            continue;
        };
        if http::prepare(&stream).is_err() {
            continue;
        }
        if shared.connections.fetch_add(1, Ordering::SeqCst) >= CONNECTIONS {
            shared.connections.fetch_sub(1, Ordering::SeqCst);
            let busy = Refusal::new(503, "transient", "too many connections");
            let _ = http::refuse(&mut stream, &busy);
            continue;
        }
        let guard = Connection(shared.clone());
        // A failed spawn drops the closure, and the guard with it.
        let _ = thread::Builder::new().spawn(move || serve(&guard.0, stream));
    }
}

struct Connection(Arc<Shared>);

impl Drop for Connection {
    fn drop(&mut self) {
        self.0.connections.fetch_sub(1, Ordering::SeqCst);
    }
}

/// What a route leaves to send. A stream has written everything itself.
enum Answer {
    Json(Json),
    Created(Json),
    /// An answer with its version. Without a body the client has it already.
    Tagged(String, Option<Json>),
    /// The client knows an older version than this one.
    Stale(String, Refusal),
    Empty,
    Streamed,
}

fn serve(shared: &Shared, stream: TcpStream) {
    let Ok(mut out) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(stream);
    let Some(request) = Request::read(&mut reader) else {
        return;
    };
    let result = request.and_then(|request| route(shared, &request, &mut reader, &mut out));
    // The peer may be gone. What it asked for is recorded either way.
    let _ = match result {
        Ok(Answer::Json(body)) => http::respond(&mut out, 200, Some(&body)),
        Ok(Answer::Created(body)) => http::respond(&mut out, 201, Some(&body)),
        Ok(Answer::Tagged(etag, body)) => {
            let status = if body.is_some() { 200 } else { 304 };
            http::respond_tagged(&mut out, status, body.as_ref(), Some(&etag))
        }
        Ok(Answer::Stale(etag, refusal)) => http::refuse_tagged(&mut out, &refusal, Some(&etag)),
        Ok(Answer::Empty) => http::respond(&mut out, 204, None),
        Ok(Answer::Streamed) => Ok(()),
        Err(refusal) => http::refuse(&mut out, &refusal),
    };
    http::finish(out);
}

fn same(given: &str, token: &str) -> bool {
    given.len() == token.len()
        && given
            .bytes()
            .zip(token.bytes())
            .fold(0, |diff, (a, b)| diff | (a ^ b))
            == 0
}

fn route(
    shared: &Shared,
    request: &Request,
    reader: &mut BufReader<TcpStream>,
    out: &mut TcpStream,
) -> Result<Answer, Refusal> {
    let path: Vec<&str> = request.path.iter().map(String::as_str).collect();
    if let ["health", probe] = path[..] {
        request.expect("GET")?;
        return match probe {
            // Answers without the core's lock, which a slow store can hold.
            "live" => Ok(Answer::Json(Json::object([("live", true.into())]))),
            "ready" => {
                shared.engine.core().ready()?;
                Ok(Answer::Json(Json::object([("ready", true.into())])))
            }
            _ => Err(not_found()),
        };
    }
    let ["api", "lina", path @ ..] = &path[..] else {
        return Err(not_found());
    };
    if let ["node", path @ ..] = path {
        return node::route(&shared.engine, request, path, reader);
    }
    let admitted = request
        .header("x-lina-token")
        .is_some_and(|given| same(given, &shared.token))
        || (path == ["events"]
            && request
                .query("ticket")
                .is_some_and(|ticket| app::redeem(shared, ticket)));
    if !admitted {
        return Err(Refusal::new(
            401,
            "unauthorized",
            "a valid token is required",
        ));
    }
    shared.engine.core().ready()?;
    match path {
        ["telegram", path @ ..] => telegram::route(&shared.engine, request, path, reader),
        ["settings", path @ ..] => settings::route(&shared.engine, request, path, reader),
        _ => app::route(shared, request, path, reader, out),
    }
}

fn not_found() -> Refusal {
    Refusal::new(404, "not_found", "no such route in this core")
}
