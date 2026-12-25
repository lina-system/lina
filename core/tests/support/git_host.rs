//! A Git host over HTTP that asks for a sign-in and looks at the machine's processes while git waits for its answer.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::middleware::{Next, from_fn_with_state};
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use uuid::Uuid;

/// The end of the synthetic password: characters an address has to encode, one that ends a user name and one a shell reads.
const REST: &str = ":%/@'$HOME";
const REST_ENCODED: &str = "%3A%25%2F%40%27%24HOME";

/// What a host that asks for a sign-in saw.
#[derive(Clone)]
pub struct Guard {
    /// How the password begins, in letters no encoding changes, so one search finds it however it was written. Each test
    /// has its own, because the process list is the whole machine's.
    pub mark: String,
    /// The arguments of every process of the machine, read while each request waited for its answer.
    processes: Arc<Mutex<Vec<String>>>,
    signed_in: Arc<Mutex<usize>>,
}

impl Guard {
    /// The sign-in as it is, `<user>:<password>`.
    pub fn sign_in(&self) -> String {
        format!("some one:{}{REST}", self.mark)
    }

    /// The sign-in as an address holds it.
    pub fn encoded(&self) -> String {
        format!("some%20one:{}{REST_ENCODED}", self.mark)
    }

    /// How many requests came with the sign-in.
    pub fn signed_in(&self) -> usize {
        *self.signed_in.lock().unwrap()
    }

    /// The processes whose arguments held the password. The look is only worth something if git ran during it.
    pub fn showed(&self) -> Vec<String> {
        let all = self.processes.lock().unwrap();
        assert!(all.iter().any(|line| line.contains("remote-http")));
        all.iter()
            .filter(|l| l.contains(&self.mark))
            .cloned()
            .collect()
    }
}

async fn asks_for_a_sign_in(
    State(guard): State<Guard>,
    headers: HeaderMap,
    request: Request,
    next: Next,
) -> Response {
    let listed = Command::new("ps")
        .args(["-A", "-ww", "-o", "args="])
        .output()
        .unwrap();
    let listed = String::from_utf8_lossy(&listed.stdout).into_owned();
    guard
        .processes
        .lock()
        .unwrap()
        .extend(listed.lines().map(str::to_owned));
    let pair = base64::prelude::BASE64_STANDARD.encode(guard.sign_in());
    let given = headers.get(header::AUTHORIZATION);
    if given.is_some_and(|given| *given == format!("Basic {pair}")) {
        *guard.signed_in.lock().unwrap() += 1;
        return next.run(request).await;
    }
    let ask = [(header::WWW_AUTHENTICATE, "Basic realm=\"outside\"")];
    (StatusCode::UNAUTHORIZED, ask).into_response()
}

/// Serves the repositories under `root` to who signs in. The answer is `<host>/{repo}.git`, without a scheme.
pub async fn guarded(root: &Path) -> (String, Guard) {
    let guard = Guard {
        mark: format!("synthetic{}", Uuid::new_v4().simple()),
        processes: Arc::default(),
        signed_in: Arc::default(),
    };
    let routes = Router::new()
        .fallback(git_over_http)
        .layer(from_fn_with_state(guard.clone(), asks_for_a_sign_in))
        .with_state(root.to_owned());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let host = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    (format!("{host}/{{repo}}.git"), guard)
}

/// Serves the repositories under a folder over git's HTTP protocol. The router's body limit answers 413, as a reverse
/// proxy in front of a git host does.
pub async fn git_over_http(
    State(root): State<PathBuf>,
    uri: Uri,
    body: Bytes,
) -> impl IntoResponse {
    let (dir, asked) = uri.path()[1..].split_once('/').unwrap();
    let listing = uri.query().and_then(|q| q.strip_prefix("service="));
    let service = listing.unwrap_or(asked);
    let mut serve = Command::new("git");
    serve
        .arg(service.strip_prefix("git-").unwrap())
        .arg("--stateless-rpc");
    let mut answer = Vec::new();
    if listing.is_some() {
        serve.arg("--advertise-refs");
        let line = format!("# service={service}\n");
        answer = format!("{:04x}{line}0000", line.len() + 4).into_bytes();
    }
    let mut child = serve
        .arg(root.join(dir))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(&body).unwrap();
    answer.extend(child.wait_with_output().unwrap().stdout);
    let kind = if listing.is_some() {
        "advertisement"
    } else {
        "result"
    };
    (
        [(
            header::CONTENT_TYPE,
            format!("application/x-{service}-{kind}"),
        )],
        answer,
    )
}
