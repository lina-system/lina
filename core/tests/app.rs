//! `lina-core serve --app <folder>` serves the web app build under `/app/` (lina#557), as public files beside the token
//! gated API.

use lina_mock_magpie as magpie;
#[allow(dead_code)]
mod server;
#[allow(dead_code)]
mod support;

use std::fs;
use std::path::{Path, PathBuf};

use magpie::Magpie;
use server::Core;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;

const INDEX: &[u8] = b"<!doctype html><title>LINA</title>";
const BUNDLE: &[u8] = b"export const bundle = 1;";
const MANIFEST: &[u8] = br#"{"name":"LINA"}"#;
const SECRET: &str = "outside the app folder";

struct Reply {
    status: u16,
    headers: String,
    body: Vec<u8>,
}

impl Reply {
    fn header(&self, name: &str) -> Option<&str> {
        let prefix = format!("{name}: ");
        self.headers.lines().find_map(|line| {
            line.to_lowercase()
                .starts_with(&prefix)
                .then(|| &line[prefix.len()..])
        })
    }
}

/// A folder with the app build in `site/` and a file `secret` beside it, which no request may reach.
fn build(name: &str) -> PathBuf {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("app-{name}"));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("site/assets")).unwrap();
    fs::write(root.join("site/index.html"), INDEX).unwrap();
    for name in ["x.js", "worker.mjs", "x.unknown"] {
        fs::write(root.join("site/assets").join(name), BUNDLE).unwrap();
    }
    fs::write(root.join("site/manifest.webmanifest"), MANIFEST).unwrap();
    fs::write(root.join("secret"), SECRET).unwrap();
    root
}

/// The database and gateway are returned with the core: they must outlive it.
fn start(name: &str, args: &[&str]) -> (support::Database, Magpie, Core) {
    let db = support::database(name);
    let magpie = Magpie::start(Vec::new());
    let core = Core::start_with_args(&db, &magpie, args);
    (db, magpie, core)
}

/// The target goes on the wire as written, which no HTTP client library does with `..` and `%2e%2e`.
async fn request(core: &Core, method: &str, target: &str) -> Reply {
    let address = core
        .agents
        .strip_prefix("http://")
        .unwrap()
        .split('/')
        .next()
        .unwrap();
    let mut stream = TcpStream::connect(address).await.unwrap();
    let head =
        format!("{method} {target} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n");
    stream.write_all(head.as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.unwrap();
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let head = String::from_utf8_lossy(&raw[..split]).into_owned();
    let (status, headers) = head.split_once("\r\n").unwrap();
    Reply {
        status: status.split(' ').nth(1).unwrap().parse().unwrap(),
        headers: headers.to_owned(),
        body: raw[split + 4..].to_vec(),
    }
}

fn app_arg(root: &Path) -> String {
    root.join("site").to_str().unwrap().to_owned()
}

#[tokio::test]
async fn the_app_folder_is_served_under_app_without_a_token() {
    let root = build("served");
    let (_db, _magpie, core) = start("app_served", &["--app", &app_arg(&root)]);

    let index = request(&core, "GET", "/app/").await;
    assert_eq!((index.status, index.body.as_slice()), (200, INDEX));
    assert!(
        index
            .header("content-type")
            .unwrap()
            .starts_with("text/html")
    );
    assert_eq!(index.header("cache-control"), Some("no-cache"));
    let head = request(&core, "HEAD", "/app/").await;
    assert_eq!((head.status, head.body.len()), (200, 0));

    for (name, mime) in [
        ("x.js", "text/javascript; charset=utf-8"),
        ("x.unknown", "application/octet-stream"),
        ("worker.mjs", "text/javascript; charset=utf-8"),
    ] {
        let asset = request(&core, "GET", &format!("/app/assets/{name}")).await;
        assert_eq!(
            (asset.status, asset.body.as_slice()),
            (200, BUNDLE),
            "{name}"
        );
        assert_eq!(asset.header("content-type"), Some(mime), "{name}");
    }

    let manifest = request(&core, "GET", "/app/manifest.webmanifest").await;
    assert_eq!(manifest.body, MANIFEST);
    assert_eq!(
        manifest.header("content-type"),
        Some("application/manifest+json")
    );

    assert_eq!(request(&core, "GET", "/app/missing.js").await.status, 404);
    assert_eq!(request(&core, "GET", "/app/assets/").await.status, 404);
    // The API keeps its token.
    assert_eq!(request(&core, "GET", "/api/lina/agents").await.status, 401);
}

#[tokio::test]
async fn a_path_out_of_the_app_folder_reads_nothing() {
    let root = build("escape");
    let (_db, _magpie, core) = start("app_escape", &["--app", &app_arg(&root)]);
    let absolute = format!("/app/{}", root.join("secret").display());

    for target in [
        "/app/../secret",
        "/app/%2e%2e/secret",
        "/app/%2E%2E%2Fsecret",
        "/app/assets/..%2f..%2fsecret",
        "/app/assets/../../secret",
        &absolute,
    ] {
        let reply = request(&core, "GET", target).await;
        assert!(
            reply.status != 200 && !reply.body.starts_with(SECRET.as_bytes()),
            "{target} answered {}",
            reply.status
        );
    }
    // The same folder still answers a file inside it, so the refusals above are not a dead route.
    assert_eq!(request(&core, "GET", "/app/assets/x.js").await.status, 200);
}

#[tokio::test]
async fn without_app_nothing_is_served_under_app() {
    let (_db, _magpie, core) = start("app_absent", &[]);
    assert_eq!(request(&core, "GET", "/app/").await.status, 404);
}
