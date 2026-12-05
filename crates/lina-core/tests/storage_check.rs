//! `lina-core storage check` (lina#1595, "Backup and restore" of docs/design/storage-by-address.md) through the real
//! binary, on file:// repositories and a fake store that only lists its buckets: it exits 0 when every row and pointer
//! has what it names, and else exits 1 with each in its list.

mod support;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{self, Command, Output};
use std::sync::Arc;

use axum::Router;
use axum::extract::State;
use axum::http::{Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use lina_core::artifacts;
use lina_core::store::{AgentId, Store};
use lina_core::work::{self, NewRun, NewTask, RunId, StartedBy, TaskKind};
use sha2::{Digest as _, Sha256};
use support::Database;
use tokio::net::TcpListener;
use tokio_postgres::NoTls;
use uuid::Uuid;

/// When the repositories' commits were made, and the same instant as the check prints it.
const COMMITTED_AT: &str = "2026-02-03T04:05:06+09:00";
const COMMITTED_AT_UTC: &str = "2026-02-02T19:05:06Z";
const UPLOADED_AT: &str = "2026-01-02T03:04:05";

/// The objects of the fake store: (bucket, key, size).
type Objects = Arc<Vec<(&'static str, String, u64)>>;

async fn list(State(objects): State<Objects>, method: Method, uri: Uri) -> Response {
    if method != Method::GET || !uri.query().is_some_and(|q| q.contains("list-type=2")) {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    let bucket = uri.path().trim_start_matches('/');
    let contents: String = objects
        .iter()
        .filter(|(at, ..)| *at == bucket)
        .map(|(_, key, size)| {
            format!(
                "<Contents><Key>{key}</Key><LastModified>{UPLOADED_AT}.000Z</LastModified>\
                 <Size>{size}</Size></Contents>"
            )
        })
        .collect();
    format!("<ListBucketResult><IsTruncated>false</IsTruncated>{contents}</ListBucketResult>")
        .into_response()
}

/// The `--large-files` address of a fake store that holds these objects.
async fn fake_store(objects: Vec<(&'static str, String, u64)>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}/files", listener.local_addr().unwrap());
    let router = Router::new().fallback(list).with_state(Arc::new(objects));
    tokio::spawn(async move { axum::serve(listener, router).await });
    address
}

/// The hex and the pointer of a large file with these bytes.
fn large(bytes: &[u8]) -> (String, String) {
    let hex: String = Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let pointer = format!("lina-large-file 1\nsha256 {hex}\nsize {}\n", bytes.len());
    (hex, pointer)
}

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
        .args(args)
        .env("GIT_AUTHOR_DATE", COMMITTED_AT)
        .env("GIT_COMMITTER_DATE", COMMITTED_AT)
        .output()
        .unwrap();
    assert!(output.status.success(), "{args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

/// The folder of one test: the forge's repositories, their working copies and the LINA home.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let folder = Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("storage-check-{name}-{}", process::id()));
        fs::create_dir_all(folder.join("home")).unwrap();
        Self(folder)
    }

    /// An empty repository of the forge, and its working copy.
    fn repo(&self, name: &str) -> PathBuf {
        let bare = self.0.join(format!("{name}.git"));
        let work = self.0.join(format!("{name}-work"));
        git(
            &self.0,
            &["init", "-q", "--bare", "-b", "main", path(&bare)],
        );
        git(&self.0, &["init", "-q", "-b", "main", path(&work)]);
        git(&work, &["remote", "add", "origin", path(&bare)]);
        work
    }

    async fn check(&self, database: &Database, store: &str) -> Output {
        let forge = format!("file://{}/{{repo}}.git", self.0.display());
        tokio::process::Command::new(env!("CARGO_BIN_EXE_lina-core"))
            .args(["storage", "check", "--forge", &forge])
            .args(["--large-files", store, "--snapshot", "snap-1"])
            .env("LINA_STORE_DSN", database.app_dsn())
            .env("LINA_HOME", self.0.join("home"))
            .env("LINA_LARGE_FILES_KEY_ID", "synthetic-key-id")
            .env("LINA_LARGE_FILES_SECRET", "synthetic-secret")
            .output()
            .await
            .unwrap()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn path(path: &Path) -> &str {
    path.to_str().unwrap()
}

/// Commits the working copy as it now is, with this file written or, for None, removed, and pushes it.
fn commit(work: &Path, name: &str, contents: Option<&str>) -> String {
    match contents {
        Some(contents) => fs::write(work.join(name), contents).unwrap(),
        None => fs::remove_file(work.join(name)).unwrap(),
    }
    git(work, &["add", "-A"]);
    git(work, &["commit", "-q", "-m", name]);
    git(work, &["push", "-q", "origin", "main"]);
    git(work, &["rev-parse", "HEAD"])
}

/// A run of a goal of alpha in the area `films`.
async fn run_in_films(database: &Database) -> RunId {
    database.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    let store = Store::connect(&database.app_dsn(), 1).await.unwrap();
    let owner = AgentId::new("alpha");
    let conversation: Uuid = store
        .scoped(&owner, async |transaction| {
            Ok(transaction
                .query_one(
                    "INSERT INTO memory.conversations (conversation_id, agent_id, kind, system_prompt)
                     VALUES (gen_random_uuid(), 'alpha', 'goal', 'You are alpha, a LINA agent.')
                     RETURNING conversation_id",
                    &[],
                )
                .await?
                .get(0))
        })
        .await
        .unwrap();
    store
        .shared(async |transaction| {
            let goal = work::goal_open(
                transaction,
                &owner,
                conversation,
                "film",
                "do it",
                Some("films"),
                None,
            )
            .await?;
            let task = NewTask {
                title: "film".to_owned(),
                purpose: "film".to_owned(),
                done_when: "it is filmed".to_owned(),
                kind: TaskKind::Other { doer: None },
                brief: "film".to_owned(),
                skills: Vec::new(),
                tool: None,
                after: Vec::new(),
                needs: Default::default(),
                secrets: Vec::new(),
            };
            let task = work::plan_change(transaction, goal, &[task], &[]).await?[0];
            let new = NewRun {
                brief: "film",
                started_by: StartedBy::Plan,
                tool: None,
            };
            Ok(work::run_queue(transaction, task, new).await?.unwrap())
        })
        .await
        .unwrap()
}

/// A row of the run for a file with these bytes, in this commit of `films` or with none yet.
async fn row(
    database: &Database,
    run: RunId,
    name: &str,
    bytes: &[u8],
    commit: Option<&str>,
    large: bool,
) {
    let (client, connection) = tokio_postgres::connect(&database.owner_dsn(), NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    let sha256 = Sha256::digest(bytes).to_vec();
    let size = i64::try_from(bytes.len()).unwrap();
    let repo = commit.map(|_| "films");
    client
        .execute(
            "INSERT INTO work.artifacts (run_id, name, sha256, bytes, repo, commit, large)
             VALUES ($1, $2, $3, $4, $5, $6, $7)",
            &[&run.0, &name, &sha256, &size, &repo, &commit, &large],
        )
        .await
        .unwrap();
}

fn lines(output: &Output) -> Vec<&str> {
    std::str::from_utf8(&output.stdout)
        .unwrap()
        .lines()
        .collect()
}

#[tokio::test]
async fn a_whole_restore_exits_0_and_prints_the_three_points() {
    let database = support::database("storage_check_whole");
    let run = run_in_films(&database).await;
    let scratch = Scratch::new("whole");
    scratch.repo("inbox");
    let brain = scratch.repo("brain");
    let films = scratch.repo("films");
    let (film, film_pointer) = large(b"a film");
    let (voice, voice_pointer) = large(b"a voice note");
    let brain_head = commit(&brain, "voice.ogg", Some(&voice_pointer));
    let films_head = commit(&films, "film.mp4", Some(&film_pointer));
    row(
        &database,
        run,
        "film.mp4",
        b"a film",
        Some(&films_head),
        true,
    )
    .await;
    // An area named and left before its repository existed stays in the inventory and is not a failure.
    let (client, connection) = tokio_postgres::connect(&database.owner_dsn(), NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    client
        .execute("INSERT INTO work.area_repos (area) VALUES ('unused')", &[])
        .await
        .unwrap();
    let store = fake_store(vec![("files", film, 6), ("files-brain", voice, 12)]).await;

    let output = scratch.check(&database, &store).await;

    assert!(output.status.success(), "{output:?}");
    let mut said = lines(&output);
    let newest = said.remove(1);
    assert!(
        newest.starts_with("db 2") && newest.ends_with('Z'),
        "{newest}"
    );
    assert_eq!(
        said,
        [
            "snapshot snap-1".to_owned(),
            "head inbox -".to_owned(),
            format!("head brain {brain_head} {COMMITTED_AT_UTC}"),
            format!("head films {films_head} {COMMITTED_AT_UTC}"),
            "rows whose commit the forge lacks".to_owned(),
            "pointers whose object the store lacks".to_owned(),
            "objects no pointer names".to_owned(),
        ]
    );
}

#[tokio::test]
async fn what_has_nothing_behind_it_is_listed_and_the_check_exits_1() {
    let database = support::database("storage_check_lacking");
    let run = run_in_films(&database).await;
    // No brain repository: a forge without one is whole.
    let scratch = Scratch::new("lacking");
    scratch.repo("inbox");
    let films = scratch.repo("films");
    let (_, gone_pointer) = large(b"gone from the store");
    let first = commit(&films, "gone.mp4", Some(&gone_pointer));
    // Only the history still has the pointer.
    let head = commit(&films, "gone.mp4", None);

    let lacked = "0".repeat(40);
    row(&database, run, "kept.md", b"kept", Some(&head), false).await;
    row(&database, run, "lost.md", b"lost", Some(&lacked), false).await;
    row(&database, run, "staged.md", b"staged", None, false).await;
    row(&database, run, "unstaged.md", b"unstaged", None, false).await;
    row(&database, run, "uploaded.mp4", b"uploaded", None, true).await;
    row(&database, run, "never.mp4", b"never uploaded", None, true).await;
    let staged = artifacts::blob(&scratch.0.join("home"), run, &Sha256::digest(b"staged"));
    fs::create_dir_all(staged.parent().unwrap()).unwrap();
    fs::write(staged, b"staged").unwrap();
    let (uploaded, _) = large(b"uploaded");
    let (stray, _) = large(b"stray");
    let store = fake_store(vec![
        ("files", uploaded.clone(), 8),
        ("files-brain", stray.clone(), 5),
    ])
    .await;

    let output = scratch.check(&database, &store).await;

    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        "lina-core: the check found rows or pointers with nothing behind them\n"
    );
    let said = lines(&output);
    let from = said
        .iter()
        .position(|line| *line == "rows whose commit the forge lacks")
        .unwrap();
    let run = run.0;
    assert_eq!(
        said[from..],
        [
            "rows whose commit the forge lacks".to_owned(),
            format!("{run}\tlost.md\tfilms\t{lacked}"),
            format!("{run}\tnever.mp4\t-\t-"),
            format!("{run}\tunstaged.md\t-\t-"),
            "pointers whose object the store lacks".to_owned(),
            format!("films\tgone.mp4\t{first}"),
            "objects no pointer names".to_owned(),
            format!("files\t{uploaded}\t8\t{UPLOADED_AT}Z\t{run}"),
            format!("brain\t{stray}\t5\t{UPLOADED_AT}Z\t-"),
        ]
    );
}

/// Puts the run in `state`, judged by alpha when the state is a judgment.
async fn set_state(database: &Database, run: RunId, state: &str) {
    let (client, connection) = tokio_postgres::connect(&database.owner_dsn(), NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    client
        .execute(
            "UPDATE work.runs SET state = $2,
                 verified_by = CASE WHEN $2 IN ('proven', 'accepted', 'rejected') THEN 'alpha' END
             WHERE run_id = $1",
            &[&run.0, &state],
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn a_file_the_removal_pass_removed_is_not_lost() {
    let database = support::database("storage_check_removed");
    let rejected = run_in_films(&database).await;
    let cancelled = run_in_films(&database).await;
    let proven = run_in_films(&database).await;
    set_state(&database, rejected, "rejected").await;
    set_state(&database, cancelled, "cancelled").await;
    set_state(&database, proven, "proven").await;
    let scratch = Scratch::new("removed");
    scratch.repo("inbox");
    scratch.repo("films");
    row(&database, rejected, "draft.md", b"draft", None, false).await;
    row(&database, rejected, "draft.mp4", b"draft film", None, true).await;
    row(&database, cancelled, "half.md", b"half", None, false).await;
    row(&database, proven, "done.md", b"done", None, false).await;
    let store = fake_store(Vec::new()).await;

    let output = scratch.check(&database, &store).await;

    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let said = lines(&output);
    let from = said
        .iter()
        .position(|line| *line == "rows whose commit the forge lacks")
        .unwrap();
    assert_eq!(
        said[from..],
        [
            "rows whose commit the forge lacks".to_owned(),
            format!("{}\tdone.md\t-\t-", proven.0),
            "pointers whose object the store lacks".to_owned(),
            "objects no pointer names".to_owned(),
        ]
    );
}

#[tokio::test]
async fn a_restore_without_the_inbox_repository_fails_the_check() {
    let database = support::database("storage_check_no_inbox");
    let _run = run_in_films(&database).await;
    let scratch = Scratch::new("no-inbox");
    scratch.repo("films");
    let store = fake_store(vec![]).await;

    let output = scratch.check(&database, &store).await;
    let err = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{err}");
    assert!(err.contains("inbox"), "{err}");
}
