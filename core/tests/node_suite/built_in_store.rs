//! The built-in large-file store (lina#907): a core with no `--large-files` keeps large files in its home and moves
//! their bytes through its own signed paths, for a node, the Desk and the real `lina-node`.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::IntoResponse as _;
use lina_core::goals::{self, RunId};
use lina_core::large_files::Threshold;
use lina_core::store::Store;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use tokio::io::AsyncWriteExt as _;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

use super::large_files::{BIG_SIZE, desk_read, desk_write, queued_task, refused, sizes};
use super::lina_node::{self, Runner, Scratch, git};
use super::magpie::Magpie;
use super::server::{Core, TOKEN, owner_args};
use super::support::Database;
use super::{
    ScriptedRunner, TaskOpts, env, eventually, join_machine, queue_one, run_state, shared,
};

fn core_on(db: &Database, magpie: &Magpie, home: &Path, args: &[&str]) -> Core {
    Core::launch(db, magpie, &[("LINA_HOME", home.to_str().unwrap())], args)
}

fn kept(home: &Path, folder: &str) -> Vec<String> {
    let Ok(entries) = fs::read_dir(home.join("large-files").join(folder)) else {
        return Vec::new();
    };
    entries
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect()
}

fn film(len: u64) -> (Vec<u8>, String) {
    let bytes: Vec<u8> = (0..len).map(|at| (at % 251) as u8).collect();
    let sha256 = base16ct::lower::encode_string(&Sha256::digest(&bytes));
    (bytes, sha256)
}

fn signed(core: &Core, method: Method, url: &str) -> reqwest::RequestBuilder {
    assert!(url.starts_with("/api/lina/large-files/"), "{url}");
    lina_core::http_client::new().request(method, format!("{}{url}", lina_node::base(core)))
}

async fn put(core: &Core, url: &str, body: Vec<u8>) -> reqwest::Response {
    signed(core, Method::PUT, url)
        .body(body)
        .send()
        .await
        .unwrap()
}

async fn get(core: &Core, url: &str) -> reqwest::Response {
    signed(core, Method::GET, url).send().await.unwrap()
}

#[derive(Clone, Copy, Debug)]
enum Fault {
    Drop,
    Answer(StatusCode),
}

/// Stands between a node and its core. Each `PUT` to the store takes the next fault, and reaches the core when none is
/// left; every other call reaches the core.
struct FaultyStore {
    base: String,
    faults: Arc<Mutex<Box<dyn Iterator<Item = Fault> + Send>>>,
    puts: watch::Receiver<usize>,
}

impl FaultyStore {
    async fn before(core: &Core) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (count, puts) = watch::channel(0);
        let store = Self {
            base,
            faults: Arc::new(Mutex::new(Box::new(std::iter::empty()))),
            puts,
        };
        let (faults, count) = (store.faults.clone(), Arc::new(count));
        let (core, client) = (
            lina_node::base(core).to_owned(),
            lina_core::http_client::new(),
        );
        let router = Router::new().fallback(
            move |method: Method, uri: Uri, headers: HeaderMap, body: Body| {
                let (faults, count) = (faults.clone(), count.clone());
                let sent = client.request(method.clone(), format!("{core}{uri}"));
                async move {
                    // Read whole first, so an early answer cannot race the send.
                    let body = to_bytes(body, usize::MAX).await.unwrap();
                    if method == Method::PUT && uri.path().starts_with("/api/lina/large-files/") {
                        let fault = faults.lock().unwrap().next();
                        count.send_modify(|n| *n += 1);
                        match fault {
                            // Unwinding ends the connection's task, which closes it with no answer.
                            Some(Fault::Drop) => std::panic::resume_unwind(Box::new("dropped")),
                            Some(Fault::Answer(status)) => return status.into_response(),
                            None => {}
                        }
                    }
                    let mut resp = sent.headers(headers).body(body).send().await.unwrap();
                    let (status, headers) = (resp.status(), std::mem::take(resp.headers_mut()));
                    (status, headers, resp.bytes().await.unwrap()).into_response()
                }
            },
        );
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        store
    }

    fn fail(&self, faults: impl Iterator<Item = Fault> + Send + 'static) {
        *self.faults.lock().unwrap() = Box::new(faults);
    }
}

async fn url_of(resp: reqwest::Response) -> String {
    assert!(resp.status().is_success(), "{}", resp.status());
    let answer: Value = resp.json().await.unwrap();
    assert!(answer["expires_at"].is_i64(), "{answer}");
    answer["url"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn a_core_with_no_store_named_keeps_a_nodes_large_file_in_its_home_across_a_restart() {
    let (db, store, magpie) = env("built_in_node").await;
    let (_, _, run_id) = queued_task(&store, "sleep 20").await;
    let (_, token) = join_machine(&store, "plain").await;
    let scratch = Scratch::new("built-in-node");
    let home = scratch.0.join("home");
    let mut core = core_on(&db, &magpie, &home, &[]);
    let line = format!(
        "lina-core: no --large-files: large files are kept in {}",
        home.join("large-files").display()
    );
    eventually("startup line missing", async || {
        core.stderr().contains(&line).then_some(())
    })
    .await;
    let m = ScriptedRunner::of(&core, token.clone());
    let (run, claim) = m.take().await;
    let (bytes, sha256) = film(BIG_SIZE + 1);
    let (size, name) = (bytes.len() as u64, "film.mp4");
    let nothing_kept = || {
        assert_eq!(
            (kept(&home, "files"), kept(&home, "partial")),
            (vec![], vec![])
        );
    };
    let row = async || shared(&store, async |tx| goals::artifact(tx, run_id, name).await).await;

    let asked = m.ask(&run, &claim, name, &sha256, size).await;
    assert_eq!(asked.status(), StatusCode::ACCEPTED);
    let upload: Value = asked.json().await.unwrap();
    let url = upload["url"].as_str().unwrap();
    assert!(
        url.starts_with(&format!("/api/lina/large-files/files/{sha256}?")),
        "{url}"
    );
    assert_eq!(upload["headers"], json!({}));
    assert!(upload["expires_at"].is_i64(), "{upload}");

    let mut other = bytes.clone();
    other[0] ^= 1;
    let (short, long) = (bytes[1..].to_vec(), [&bytes[..], &[0]].concat());
    for wrong in [other, short, long] {
        let sent = put(&core, url, wrong).await;
        refused(sent, StatusCode::UNPROCESSABLE_ENTITY, "hash_mismatch").await;
        nothing_kept();
        assert_eq!(
            m.ask(&run, &claim, name, &sha256, size).await.status(),
            StatusCode::ACCEPTED
        );
    }

    let address = lina_node::base(&core).strip_prefix("http://").unwrap();
    let mut half = TcpStream::connect(address).await.unwrap();
    let head = format!("PUT {url} HTTP/1.1\r\nhost: {address}\r\ncontent-length: {size}\r\n\r\n");
    half.write_all(head.as_bytes()).await.unwrap();
    half.write_all(&bytes[..bytes.len() / 2]).await.unwrap();
    eventually("the core wrote none of the upload", async || {
        (!kept(&home, "partial").is_empty()).then_some(())
    })
    .await;
    assert!(kept(&home, "files").is_empty());
    drop(half);
    eventually("the unfinished upload stayed", async || {
        kept(&home, "partial").is_empty().then_some(())
    })
    .await;
    nothing_kept();
    assert_eq!(
        m.ask(&run, &claim, name, &sha256, size).await.status(),
        StatusCode::ACCEPTED
    );
    assert!(row().await.is_none(), "no reference before the bytes");

    assert_eq!(
        put(&core, url, bytes.clone()).await.status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        (kept(&home, "files"), kept(&home, "partial")),
        (vec![sha256.clone()], vec![])
    );
    assert_eq!(
        m.ask(&run, &claim, name, &sha256, size).await.status(),
        StatusCode::NO_CONTENT
    );
    let recorded = row().await.unwrap();
    assert_eq!(
        (recorded.sha256, recorded.bytes, recorded.large),
        (Sha256::digest(&bytes).to_vec(), size.cast_signed(), true)
    );
    refused(
        m.send(&run, &claim, "big.bin", bytes.clone()).await,
        StatusCode::PAYLOAD_TOO_LARGE,
        "large_file",
    )
    .await;

    let read = url_of(m.download(&sha256).await).await;
    assert!(
        read.starts_with(&format!("/api/lina/large-files/files/{sha256}?")),
        "{read}"
    );
    let fetched = get(&core, &read).await;
    assert_eq!(
        (
            fetched.status(),
            fetched.headers()["content-type"].to_str().unwrap()
        ),
        (StatusCode::OK, "application/octet-stream")
    );
    assert_eq!(fetched.bytes().await.unwrap(), bytes);

    let expires = read.split_once("expires=").unwrap().1;
    let expires = expires.split_once('&').unwrap().0;
    let later = (expires.parse::<i64>().unwrap() + 1).to_string();
    let (other_sha, last) = (
        base16ct::lower::encode_string(&Sha256::digest(b"another file")),
        read.len() - 1,
    );
    let flipped = if read.ends_with('0') { "1" } else { "0" };
    let unsigned = read.split_once('?').unwrap().0;
    for (changed, altered) in [
        ("hash", read.replace(&sha256, &other_sha)),
        ("bucket", read.replace("/files/", "/brain/")),
        ("lifetime", read.replace(expires, &later)),
        ("type", read.replace("octet-stream", "html")),
        ("signature", format!("{}{flipped}", &read[..last])),
        ("no signature", unsigned.to_owned()),
    ] {
        assert_ne!(altered, read, "{changed}");
        let sent = get(&core, &altered).await;
        assert_eq!(sent.status(), StatusCode::FORBIDDEN, "{changed}");
        refused(sent, StatusCode::FORBIDDEN, "address_refused").await;
    }
    let grown = url.replace(&format!("size={size}"), &format!("size={}", size + 1));
    assert_ne!(grown, url);
    // The core refuses these before it reads a body, so a short one keeps the answer from racing the send.
    for (method, address) in [
        (Method::PUT, read.as_str()),
        (Method::PUT, grown.as_str()),
        (Method::GET, url),
    ] {
        let sent = signed(&core, method, address).body("x");
        let sent = sent.send().await.unwrap();
        refused(sent, StatusCode::FORBIDDEN, "address_refused").await;
    }
    let head = signed(&core, Method::HEAD, &read).send().await.unwrap();
    assert_eq!(head.status(), StatusCode::FORBIDDEN);
    let delete = signed(&core, Method::DELETE, &read).send().await.unwrap();
    assert_eq!(delete.status(), StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(kept(&home, "files"), std::slice::from_ref(&sha256));

    core.terminate();
    let core = core_on(&db, &magpie, &home, &[]);
    let m = ScriptedRunner::of(&core, token);
    refused(
        get(&core, &read).await,
        StatusCode::FORBIDDEN,
        "address_refused",
    )
    .await;
    let read = url_of(m.download(&sha256).await).await;
    assert_eq!(get(&core, &read).await.bytes().await.unwrap(), bytes);
    assert_eq!(
        m.ask(&run, &claim, name, &sha256, size).await.status(),
        StatusCode::NO_CONTENT
    );
}

#[tokio::test]
async fn a_desk_file_over_8_mib_is_kept_apart_from_the_brains_and_read_after_a_restart() {
    let (db, store, magpie) = env("built_in_desk").await;
    let (_, token) = join_machine(&store, "reader").await;
    let scratch = Scratch::new("built-in-desk");
    let home = scratch.0.join("home");
    for repo in ["inbox.git", "brain.git"] {
        git(&scratch.0, &["init", "--quiet", "--bare", repo]);
        git(
            &scratch.0.join(repo),
            &["config", "uploadpack.allowFilter", "true"],
        );
    }
    let old: Vec<u8> = vec![b'o'; 9 * 1024 * 1024];
    let work = scratch.0.join("inbox-work");
    git(
        &scratch.0,
        &["clone", "--quiet", "inbox.git", work.to_str().unwrap()],
    );
    let id = ["-c", "user.name=t", "-c", "user.email=t@example.com"];
    for (bytes, message) in [(&old[..], "raw"), (&b"short\n"[..], "short")] {
        fs::write(work.join("raw.bin"), bytes).unwrap();
        git(&work, &["add", "raw.bin"]);
        git(
            &work,
            &[&id[..], &["commit", "--quiet", "-m", message]].concat(),
        );
    }
    git(&work, &["push", "--quiet", "origin", "HEAD"]);
    let old_commit = git(&work, &["rev-parse", "HEAD~1"]);

    let mut args = vec![
        "--forge".to_owned(),
        format!("file://{}/{{repo}}.git", scratch.0.display()),
    ];
    args.extend(owner_args(&scratch.0));
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let mut core = core_on(&db, &magpie, &home, &args);

    let (film_bytes, film_sha) = film(9 * 1024 * 1024);
    let (page_bytes, page_sha) = film(Threshold::DEFAULT.bytes() + 7);
    let saved = [
        ("inbox", "files", "media/talk.mp4", &film_bytes, &film_sha),
        ("brain", "brain", "media/talk.mp4", &film_bytes, &film_sha),
        ("brain", "brain", "scans/page.pdf", &page_bytes, &page_sha),
    ];
    for (repo, folder, path, bytes, sha256) in saved {
        let size = bytes.len() as u64;
        let ask = async || {
            desk_write(
                &core,
                Method::POST,
                &format!("/desk/large-file?repo={repo}&path={path}"),
            )
            .json(&json!({"sha256": sha256, "size": size}))
            .send()
            .await
            .unwrap()
        };
        let first = ask().await;
        assert_eq!(first.status(), StatusCode::ACCEPTED, "{repo}/{path}");
        let url = url_of(first).await;
        assert!(
            url.starts_with(&format!("/api/lina/large-files/{folder}/{sha256}?")),
            "{url}"
        );
        assert_eq!(
            put(&core, &url, bytes.clone()).await.status(),
            StatusCode::NO_CONTENT
        );
        let done = ask().await;
        assert_eq!(done.status(), StatusCode::OK, "{repo}/{path}");
        let bare = scratch.0.join(format!("{repo}.git"));
        assert_eq!(
            done.json::<Value>().await.unwrap(),
            json!({"commit": git(&bare, &["rev-parse", "HEAD"])})
        );
        assert_eq!(
            git(&bare, &["show", &format!("HEAD:{path}")]),
            format!("lina-large-file 1\nsha256 {sha256}\nsize {size}")
        );
    }
    let sorted = |mut names: Vec<String>| {
        names.sort();
        names
    };
    let mut brain = vec![film_sha.clone(), page_sha.clone()];
    brain.sort();
    assert_eq!(kept(&home, "files"), std::slice::from_ref(&film_sha));
    assert_eq!(sorted(kept(&home, "brain")), brain);
    assert!(kept(&home, "partial").is_empty());

    let m = ScriptedRunner::of(&core, token);
    let of_brain = url_of(m.download(&page_sha).await).await;
    assert!(of_brain.contains("/files/"), "{of_brain}");
    refused(
        get(&core, &of_brain).await,
        StatusCode::NOT_FOUND,
        "no_object",
    )
    .await;
    refused(
        get(&core, &of_brain.replace("/files/", "/brain/")).await,
        StatusCode::FORBIDDEN,
        "address_refused",
    )
    .await;

    let read = async |core: &Core, repo: &str, folder: &str, path: &str, sha256: &str| {
        let resp = desk_read(core, &format!("/desk/file?repo={repo}&path={path}")).await;
        assert_eq!(
            resp.headers()["content-type"],
            "application/vnd.lina.large-file+json"
        );
        let answer: Value = resp.json().await.unwrap();
        assert_eq!(answer["sha256"], sha256, "{answer}");
        let url = answer["url"].as_str().unwrap().to_owned();
        assert!(
            url.starts_with(&format!("/api/lina/large-files/{folder}/{sha256}?")),
            "{url}"
        );
        url
    };
    let film_url = read(&core, "inbox", "files", "media/talk.mp4", &film_sha).await;
    let whole = get(&core, &film_url).await;
    let header = |resp: &reqwest::Response, name: &str| {
        resp.headers()
            .get(name)
            .map(|v| v.to_str().unwrap().to_owned())
    };
    let length = film_bytes.len().to_string();
    for (name, value) in [
        ("content-type", "video/mp4"),
        ("content-length", length.as_str()),
        ("accept-ranges", "bytes"),
        ("x-content-type-options", "nosniff"),
        ("content-security-policy", "sandbox"),
    ] {
        assert_eq!(header(&whole, name).as_deref(), Some(value), "{name}");
    }
    assert_eq!(whole.status(), StatusCode::OK);
    assert_eq!(whole.bytes().await.unwrap(), film_bytes);
    let part = signed(&core, Method::GET, &film_url).header("range", "bytes=1000-1999");
    let part = part.send().await.unwrap();
    assert_eq!(
        (
            part.status(),
            header(&part, "content-range"),
            header(&part, "content-length")
        ),
        (
            StatusCode::PARTIAL_CONTENT,
            Some(format!("bytes 1000-1999/{}", film_bytes.len())),
            Some("1000".to_owned())
        )
    );
    assert_eq!(part.bytes().await.unwrap(), film_bytes[1000..2000]);
    let past = signed(&core, Method::GET, &film_url)
        .header("range", format!("bytes={}-", film_bytes.len()));
    assert_eq!(
        past.send().await.unwrap().status(),
        StatusCode::RANGE_NOT_SATISFIABLE
    );

    let raw = "/desk/file?repo=inbox&path=raw.bin";
    let before = desk_read(&core, &format!("{raw}&commit={old_commit}")).await;
    assert_eq!(before.bytes().await.unwrap(), old);
    let now = desk_read(&core, raw).await;
    let version = now.headers()["etag"].clone();
    assert_eq!(now.bytes().await.unwrap().as_ref(), b"short\n");
    let restored = desk_write(&core, Method::POST, "/desk/restore")
        .header("if-match", version)
        .json(&json!({"repo": "inbox", "path": "raw.bin", "commit": old_commit}))
        .send()
        .await
        .unwrap();
    assert_eq!(restored.status(), StatusCode::OK);
    assert_eq!(desk_read(&core, raw).await.bytes().await.unwrap(), old);
    assert_eq!(kept(&home, "files"), std::slice::from_ref(&film_sha));

    core.terminate();
    let core = core_on(&db, &magpie, &home, &args);
    for (repo, folder, path, bytes, sha256) in saved {
        let url = read(&core, repo, folder, path, sha256).await;
        assert_eq!(&get(&core, &url).await.bytes().await.unwrap(), bytes);
    }
    assert_eq!(desk_read(&core, raw).await.bytes().await.unwrap(), old);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lina_node_sends_a_runs_large_file_to_the_built_in_store_and_fetches_it_back() {
    const BIG_AND_SMALL: &str = "yes lina | head -c 8388708 > big.mp4; echo notes > notes.md\nprintf 'result: done\\nstands: It is filmed.\\nnext: Watch the film.\\nartifacts: big.mp4, notes.md\\n\\nSee the files.\\n' > RESULT.md\n";
    let (db, store, magpie) = env("built_in_lina_node").await;
    let scratch = Scratch::new("built-in-lina-node");
    let (home, forge) = (scratch.0.join("home"), scratch.0.join("forge"));
    fs::create_dir_all(&forge).unwrap();
    git(&forge, &["init", "--quiet", "--bare", "inbox.git"]);
    let forge_url = format!("file://{}/{{repo}}.git", forge.display());
    let opts = TaskOpts {
        title: "film",
        purpose: "film",
        done_when: r#"{"nonempty_files":["big.mp4","notes.md"]}"#,
        brief: BIG_AND_SMALL,
        ..Default::default()
    };
    let (goal, task, run) = queue_one(&store, "film", opts).await;
    let (_, token) = join_machine(&store, "filmer").await;
    let core = core_on(&db, &magpie, &home, &["--forge", &forge_url]);
    let bin = lina_node::stand_in(&scratch.0);
    let folder = scratch.0.join("machine");
    let _runner = Runner::start(&folder, &core, &token, 1, &bin, &[]);

    eventually("run not proven", async || {
        (run_state(&store, run).await == "proven").then_some(())
    })
    .await;
    let big = fs::read(folder.join(format!("tasks/{}/work/big.mp4", task.0))).unwrap();
    assert_eq!(big.len() as u64, BIG_SIZE);
    let big_hex = base16ct::lower::encode_string(&Sha256::digest(&big));
    assert_eq!(kept(&home, "files"), std::slice::from_ref(&big_hex));
    assert!(!sizes(&home.join("artifacts")).contains(&BIG_SIZE));
    let row = async |name: &str| {
        shared(&store, async |tx| goals::artifact(tx, run, name).await)
            .await
            .unwrap()
    };
    assert!(row("big.mp4").await.large && !row("notes.md").await.large);

    let commit = eventually("the pointer is not committed", async || {
        row("big.mp4").await.commit
    })
    .await;
    let inbox = forge.join("inbox.git");
    assert_eq!(commit.repo, "inbox");
    assert_eq!(
        git(
            &inbox,
            &["show", &format!("{}:{}/big.mp4", commit.id, goal.0)]
        ),
        format!("lina-large-file 1\nsha256 {big_hex}\nsize {BIG_SIZE}")
    );

    let resp = lina_core::http_client::new()
        .get(format!(
            "{}/api/lina/runs/{}/artifacts/big.mp4",
            lina_node::base(&core),
            run.0
        ))
        .header("x-lina-token", TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.headers()["content-type"],
        "application/vnd.lina.large-file+json"
    );
    let read = url_of(resp).await;
    let fetched = get(&core, &read).await;
    assert_eq!(fetched.headers()["content-type"], "video/mp4");
    assert_eq!(fetched.bytes().await.unwrap(), big);

    let runner_bin = crate::support::sibling_bin("lina-node");
    let runner_bin = runner_bin.display();
    let brief = format!(
        "if '{runner_bin}' fetch {big_hex} 2> said; then said=fetched; else said=$(cat said); fi\nprintf 'result: done\\nstands: It is fetched.\\nnext: none\\n\\n%s\\n' \"$said\" > RESULT.md\n"
    );
    let (_, fetching, _) = queued_task(&store, &brief).await;
    let result = folder.join(format!("tasks/{}/work/RESULT.md", fetching.0));
    let said = eventually("no RESULT.md", async || {
        fs::read_to_string(&result)
            .ok()
            .filter(|r| r.lines().count() >= 5)
    })
    .await;
    assert!(said.ends_with("\nfetched\n"), "{said}");
    let copy = folder.join("files").join(&big_hex);
    assert_eq!(fs::read(&copy).unwrap(), big);
    assert_eq!(
        fs::metadata(&copy).unwrap().permissions().mode() & 0o777,
        0o444
    );
}

/// A task whose run names one file over the limit. The store keeps one copy of equal bytes, so each `word` is its own
/// upload.
async fn queue_film(store: &Store, word: &str) -> RunId {
    let brief = format!(
        "yes {word} | head -c {BIG_SIZE} > big.mp4\nprintf 'result: done\\nstands: It is filmed.\\nnext: Watch the film.\\nartifacts: big.mp4\\n' > RESULT.md\n"
    );
    let opts = TaskOpts {
        done_when: r#"{"nonempty_files":["big.mp4"]}"#,
        brief: &brief,
        ..Default::default()
    };
    queue_one(store, word, opts).await.2
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_large_file_outlives_a_store_that_is_away_and_not_one_that_refuses_it() {
    let (db, store, magpie) = env("built_in_store_away").await;
    let scratch = Scratch::new("built-in-store-away");
    let (_, token) = join_machine(&store, "filmer").await;
    let core = core_on(&db, &magpie, &scratch.0.join("home"), &[]);
    let proxy = FaultyStore::before(&core).await;
    let bin = lina_node::stand_in(&scratch.0);
    let folder = scratch.0.join("machine");
    let _runner = Runner::start_at(&folder, &proxy.base, &token, 1, &bin, &[]);

    let mut ends = Vec::new();
    for (word, fault) in [
        ("dropped", Fault::Drop),
        ("failed", Fault::Answer(StatusCode::BAD_GATEWAY)),
        ("refused", Fault::Answer(StatusCode::FORBIDDEN)),
    ] {
        proxy.fail(std::iter::once(fault));
        let run = queue_film(&store, word).await;
        let end = eventually("the run did not end", async || {
            let state = run_state(&store, run).await;
            ["proven", "rejected"]
                .contains(&state.as_str())
                .then_some(state)
        })
        .await;
        ends.push((word, end));
    }
    let expected = [
        ("dropped", "proven"),
        ("failed", "proven"),
        ("refused", "rejected"),
    ];
    assert_eq!(ends, expected.map(|(word, end)| (word, end.to_owned())));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stopped_run_gives_its_place_back_while_the_store_stays_away() {
    let (db, store, magpie) = env("built_in_store_stop").await;
    let scratch = Scratch::new("built-in-store-stop");
    let (_, token) = join_machine(&store, "filmer").await;
    let core = core_on(&db, &magpie, &scratch.0.join("home"), &["--lease", "30"]);
    let mut proxy = FaultyStore::before(&core).await;
    proxy.fail(std::iter::repeat(Fault::Answer(
        StatusCode::SERVICE_UNAVAILABLE,
    )));
    let bin = lina_node::stand_in(&scratch.0);
    let folder = scratch.0.join("machine");
    let _runner = Runner::start_at(&folder, &proxy.base, &token, 1, &bin, &[]);

    let filming = queue_film(&store, "endless").await;
    tokio::time::timeout(Duration::from_secs(60), proxy.puts.wait_for(|n| *n >= 2))
        .await
        .expect("the node did not send the file again")
        .unwrap();
    assert_eq!(run_state(&store, filming).await, "running");
    assert!(shared(&store, async |tx| goals::run_cancel(tx, filming).await).await);

    let opts = TaskOpts {
        done_when: r#"{"nonempty_files":["notes.md"]}"#,
        brief: "echo notes > notes.md\nprintf 'result: done\\nstands: It is noted.\\nnext: none\\nartifacts: notes.md\\n' > RESULT.md\n",
        ..Default::default()
    };
    let (_, _, next) = queue_one(&store, "notes", opts).await;
    eventually("the stopped run kept the node's only place", async || {
        (run_state(&store, next).await == "proven").then_some(())
    })
    .await;
    assert_eq!(run_state(&store, filming).await, "cancelled");
}
