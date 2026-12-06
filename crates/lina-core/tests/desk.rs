//! The Desk's paths over the forge (lina#1422): the real `lina-core serve` with `--forge` over throwaway bare
//! repositories, asserted by what the app and the forge observe.

use lina_mock_magpie as magpie;
#[expect(
    dead_code,
    reason = "these tests start their core with arguments and the gate"
)]
mod server;
mod support;

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use lina_core::large_files::{Pointer, Sha256};
use lina_core::store::{AgentId, Store};
use lina_core::work::{self, GoalId, NewRun, NewTask, RunId, StartedBy, TaskId, TaskKind};
use magpie::Magpie;
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use server::{Core, OWNER_ADDRESS, TOKEN, owner_args};
use support::Database;
use uuid::Uuid;

/// Who the seeded commits are by unless a test says otherwise.
const SOMEONE: (&str, &str) = ("Someone", "someone@example.com");
/// The core itself, as it commits what the agents made.
const CORE: (&str, &str) = ("LINA", "lina@localhost");

/// A folder of this test, made empty.
fn folder(name: &str) -> PathBuf {
    let folder = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("desk-{name}"));
    let _ = fs::remove_dir_all(&folder);
    fs::create_dir_all(&folder).unwrap();
    folder
}

fn git(dir: &Path, args: &[&str]) -> Vec<u8> {
    let output = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}: {output:?}");
    output.stdout
}

/// Throwaway bare repositories under `forge`, one for each name, that serve partial clones; the `--forge` URL of them.
fn repositories(forge: &Path, names: &[&str]) -> String {
    fs::create_dir_all(forge).unwrap();
    for name in names {
        let repo = format!("{name}.git");
        git(forge, &["init", "--quiet", "--bare", &repo]);
        git(
            &forge.join(&repo),
            &["config", "uploadpack.allowFilter", "true"],
        );
    }
    format!("file://{}/{{repo}}.git", forge.display())
}

/// Commits these files to the default branch of a repository of the forge, by `author` as (name, email), through a
/// scratch clone; the new commit. A `.sh` file is committed executable.
fn seed(
    forge: &Path,
    repo: &str,
    files: &[(&str, &[u8])],
    author: (&str, &str),
    message: &str,
) -> String {
    seed_at(forge, repo, files, author, message, None)
}

/// [`seed`], the commit made at `at` in epoch seconds when given.
fn seed_at(
    forge: &Path,
    repo: &str,
    files: &[(&str, &[u8])],
    author: (&str, &str),
    message: &str,
    at: Option<i64>,
) -> String {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let bare = forge.join(format!("{repo}.git"));
    let branch = String::from_utf8(git(&bare, &["symbolic-ref", "--short", "HEAD"])).unwrap();
    let scratch = forge.join(format!("seed-{}", NEXT.fetch_add(1, Ordering::Relaxed)));
    git(
        forge,
        &[
            "clone",
            "--quiet",
            bare.to_str().unwrap(),
            scratch.to_str().unwrap(),
        ],
    );
    for (path, bytes) in files {
        let file = scratch.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, bytes).unwrap();
        if path.ends_with(".sh") {
            fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
    git(&scratch, &["add", "--all"]);
    let (name, email) = author;
    let mut commit = Command::new("git");
    commit
        .current_dir(&scratch)
        .args(["commit", "--quiet", "--message", message])
        .envs([
            ("GIT_AUTHOR_NAME", name),
            ("GIT_AUTHOR_EMAIL", email),
            ("GIT_COMMITTER_NAME", name),
            ("GIT_COMMITTER_EMAIL", email),
        ]);
    if let Some(at) = at {
        let date = format!("@{at} +0000");
        commit
            .env("GIT_AUTHOR_DATE", &date)
            .env("GIT_COMMITTER_DATE", &date);
    }
    let output = commit.output().unwrap();
    assert!(output.status.success(), "git commit: {output:?}");
    let refspec = format!("HEAD:refs/heads/{}", branch.trim());
    git(&scratch, &["push", "--quiet", "origin", &refspec]);
    let commit = String::from_utf8(git(&scratch, &["rev-parse", "HEAD"])).unwrap();
    fs::remove_dir_all(&scratch).unwrap();
    commit.trim().to_owned()
}

/// `git log` of the default branch of a repository of the forge, one line of `format` for each commit, newest first.
fn log(forge: &Path, repo: &str, format: &str) -> Vec<String> {
    let bare = forge.join(format!("{repo}.git"));
    let log = git(&bare, &["log", &format!("--format={format}")]);
    String::from_utf8(log)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect()
}

/// `git show` of one commit of a repository of the forge.
fn show(forge: &Path, repo: &str, args: &[&str]) -> String {
    let bare = forge.join(format!("{repo}.git"));
    String::from_utf8(git(&bare, &[&["show"], args].concat())).unwrap()
}

/// A store with alpha served and a goal of alpha's in `area`, which makes the area's repository a Desk repository.
async fn goal_in(database: &Database, area: &str) -> (Store, GoalId) {
    database.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    let store = Store::connect(&database.app_dsn(), 2).await.unwrap();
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
    let goal = store
        .shared(async |transaction| {
            work::goal_open(
                transaction,
                &owner,
                conversation,
                "write",
                "do it",
                Some(area),
                None,
            )
            .await
        })
        .await
        .unwrap();
    (store, goal)
}

/// A task of the goal and its run, which left `notes.md` in the area's repository `repo` at `commit`.
async fn ran(store: &Store, goal: GoalId, repo: &str, commit: &str) -> (TaskId, RunId) {
    store
        .shared(async |transaction| {
            let new = NewTask {
                title: "Write the notes".to_owned(),
                purpose: "Write the notes".to_owned(),
                done_when: "written".to_owned(),
                kind: TaskKind::Other { doer: None },
                brief: "write".to_owned(),
                skills: Vec::new(),
                tool: None,
                after: Vec::new(),
                needs: Default::default(),
                secrets: Vec::new(),
            };
            let task = work::plan_change(transaction, goal, &[new], &[]).await?[0];
            let new = NewRun {
                brief: "write",
                started_by: StartedBy::Plan,
                tool: None,
            };
            let run = work::run_queue(transaction, task, new).await?.unwrap();
            transaction
                .execute(
                    "INSERT INTO work.artifacts (run_id, name, sha256, bytes, repo, commit)
                     VALUES ($1, 'notes.md', '\\x00', 1, $2, $3)",
                    &[&run.0, &repo, &commit],
                )
                .await?;
            Ok((task, run))
        })
        .await
        .unwrap()
}

/// The core accepts the run, as its verdict does, and marks its task done.
async fn verified(store: &Store, task: TaskId, run: RunId) {
    store
        .shared(async |transaction| {
            transaction
                .execute(
                    "UPDATE work.runs SET state = 'accepted', verified_by = 'alpha' WHERE run_id = $1",
                    &[&run.0],
                )
                .await?;
            transaction
                .execute(
                    "UPDATE work.tasks SET state = 'done' WHERE task_id = $1",
                    &[&task.0],
                )
                .await?;
            Ok(())
        })
        .await
        .unwrap();
}

/// The kind the lookup gives the goal's `notes.md` in `repo`.
async fn kind(core: &Core, repo: &str, goal: GoalId) -> Value {
    let lookup = format!("/desk/lookup?repo={repo}&path={}/notes.md", goal.0);
    ok_json(get(core, &lookup).await).await["artifacts"][0]["kind"].clone()
}

/// The core over the forge at `url`, its writes behind the owner's gate with the fake tailscale in `root`.
fn launch(database: &Database, magpie: &Magpie, root: &Path, url: &str) -> Core {
    let mut args = vec!["--forge".to_owned(), url.to_owned()];
    args.extend(owner_args(root));
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    Core::launch(database, magpie, &[], &args)
}

/// `GET /api/lina<path>` with the app's token.
async fn get(core: &Core, path: &str) -> reqwest::Response {
    let base = core.agents.strip_suffix("/agents").unwrap();
    reqwest::Client::new()
        .get(format!("{base}{path}"))
        .header("x-hermes-session-token", TOKEN)
        .send()
        .await
        .unwrap()
}

/// A write of the app's from the owner's phone, which the gate lets through.
async fn write(core: &Core, method: Method, path: &str, body: Vec<u8>) -> reqwest::Response {
    let base = core.agents.strip_suffix("/agents").unwrap();
    reqwest::Client::new()
        .request(method, format!("{base}{path}"))
        .header("x-hermes-session-token", TOKEN)
        .header("x-forwarded-for", OWNER_ADDRESS)
        .body(body)
        .send()
        .await
        .unwrap()
}

/// The bytes and `Content-Type` of an answer that must be 200.
async fn ok_bytes(response: reqwest::Response) -> (Vec<u8>, String) {
    let status = response.status();
    let kind = response.headers()["content-type"]
        .to_str()
        .unwrap()
        .to_owned();
    let bytes = response.bytes().await.unwrap().to_vec();
    assert_eq!(
        status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&bytes)
    );
    (bytes, kind)
}

/// The JSON of an answer that must be 200.
async fn ok_json(response: reqwest::Response) -> Value {
    let status = response.status();
    let body = response.text().await.unwrap();
    assert_eq!(status, StatusCode::OK, "{body}");
    serde_json::from_str(&body).unwrap()
}

#[tokio::test]
async fn the_tree_holds_every_folder_and_file_with_its_size_last_change_and_author() {
    let database = support::database("desk_tree");
    let root = folder("tree");
    let forge = root.join("forge");
    let url = repositories(&forge, &["album", "inbox"]);
    let video = Pointer {
        sha256: Sha256([7; 32]),
        size: 5_000_000,
    }
    .bytes();
    seed_at(
        &forge,
        "album",
        &[
            ("lyrics/draft.md", b"the draft"),
            ("lyrics/takes/one.md", b"take one"),
            ("video.mp4", &video),
        ],
        SOMEONE,
        "Write the lyrics",
        Some(1_700_000_000),
    );
    seed_at(
        &forge,
        "album",
        &[("lyrics/takes/one.md", b"take one, again")],
        CORE,
        "Take it again",
        Some(1_700_000_100),
    );
    seed_at(
        &forge,
        "inbox",
        &[("hello.md", b"hello")],
        SOMEONE,
        "Say hello",
        Some(1_700_000_200),
    );
    let (_, goal) = goal_in(&database, "album").await;
    let magpie = Magpie::start(Vec::new());
    let core = launch(&database, &magpie, &root, &url);

    let tree = ok_json(get(&core, "/desk/tree").await).await;
    let id = goal.0.to_string();
    let started = tree["areas"][0]["repos"][0]["entries"][0]["goal"]["started_at"].clone();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let opened = started.as_i64().unwrap();
    assert!((now - 600..=now).contains(&opened), "{opened}");
    let someone = json!({"kind": "person", "name": "Someone"});
    assert_eq!(
        tree,
        json!({
            "areas": [{
                "area": "album",
                "repos": [{
                    "repo": "album",
                    "entries": [
                        {
                            "path": id,
                            "kind": "folder",
                            "changed_at": started,
                            "goal": {"id": id, "title": "write", "started_at": started, "state": "open"},
                        },
                        {"path": "lyrics", "kind": "folder", "changed_at": 1_700_000_100},
                        {
                            "path": "lyrics/draft.md",
                            "kind": "file",
                            "size": 9,
                            "changed_at": 1_700_000_000,
                            "changed_by": someone,
                        },
                        {"path": "lyrics/takes", "kind": "folder", "changed_at": 1_700_000_100},
                        {
                            "path": "lyrics/takes/one.md",
                            "kind": "file",
                            "size": 15,
                            "changed_at": 1_700_000_100,
                            "changed_by": {"kind": "agent", "name": "LINA"},
                        },
                        {
                            "path": "video.mp4",
                            "kind": "file",
                            "size": 5_000_000,
                            "changed_at": 1_700_000_000,
                            "changed_by": someone,
                        },
                    ],
                }],
            }],
            "inbox": {"repo": "inbox", "entries": [{
                "path": "hello.md",
                "kind": "file",
                "size": 5,
                "changed_at": 1_700_000_200,
                "changed_by": someone,
            }]},
        })
    );
    // The goal's folder is the store's alone: nothing was committed for it.
    assert_eq!(
        log(&forge, "album", "%s"),
        ["Take it again", "Write the lyrics"]
    );
}

#[tokio::test]
async fn an_area_the_last_goal_left_stays_readable_on_the_desk() {
    let database = support::database("desk_left_area");
    let root = folder("left-area");
    let forge = root.join("forge");
    let url = repositories(&forge, &["album", "shelf", "inbox"]);
    seed(
        &forge,
        "album",
        &[("lyrics/draft.md", b"the draft")],
        SOMEONE,
        "Write the lyrics",
    );
    seed(
        &forge,
        "shelf",
        &[("note.md", b"a note")],
        SOMEONE,
        "A note",
    );
    seed(
        &forge,
        "inbox",
        &[("hello.md", b"hello")],
        SOMEONE,
        "Say hello",
    );
    let (store, goal) = goal_in(&database, "album").await;
    let moved = store
        .shared(async |transaction| work::goal_area(transaction, goal, "shelf").await)
        .await
        .unwrap();
    assert!(moved);
    let magpie = Magpie::start(Vec::new());
    let core = launch(&database, &magpie, &root, &url);

    let tree = ok_json(get(&core, "/desk/tree").await).await;
    let names: Vec<&str> = tree["areas"]
        .as_array()
        .unwrap()
        .iter()
        .map(|area| area["area"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["album", "shelf"]);
    let (bytes, _) = ok_bytes(get(&core, "/desk/file?repo=album&path=lyrics/draft.md").await).await;
    assert_eq!(bytes, b"the draft");
}

fn inbox_entry<'a>(tree: &'a Value, path: &str) -> &'a Value {
    tree["inbox"]["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["path"] == path)
        .unwrap_or_else(|| panic!("no inbox entry {path}"))
}

#[tokio::test]
async fn a_started_goal_has_its_folder_at_its_id_named_by_its_current_title_and_state() {
    let database = support::database("desk_tree_goal");
    let root = folder("tree-goal");
    let forge = root.join("forge");
    let url = repositories(&forge, &["inbox"]);
    database.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    let store = Store::connect(&database.app_dsn(), 2).await.unwrap();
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
    let title = "Ship the record";
    let goal = store
        .shared(async |transaction| {
            work::goal_open(
                transaction,
                &owner,
                conversation,
                title,
                "do it",
                None,
                None,
            )
            .await
        })
        .await
        .unwrap();
    let id = goal.0.to_string();
    seed(
        &forge,
        "inbox",
        &[("hello.md", b"hello")],
        SOMEONE,
        "Say hello",
    );
    let magpie = Magpie::start(Vec::new());
    let core = launch(&database, &magpie, &root, &url);

    // Started, with no file yet: the folder is there, changed at the goal's start, and nothing was committed for it.
    let tree = ok_json(get(&core, "/desk/tree").await).await;
    let entry = inbox_entry(&tree, &id);
    let started = entry["goal"]["started_at"].clone();
    assert!(started.is_i64(), "{entry}");
    assert_eq!(
        entry,
        &json!({
            "path": id,
            "kind": "folder",
            "changed_at": started,
            "goal": {"id": id, "title": title, "started_at": started, "state": "open"},
        })
    );
    assert_eq!(log(&forge, "inbox", "%s"), ["Say hello"]);

    // A run's file lands at `{goal}/{name}` (forge::path). The folder is the goal's id.
    let notes = format!("{id}/notes.md");
    let data = format!("{id}/out/data.csv");
    seed(
        &forge,
        "inbox",
        &[(notes.as_str(), b"the notes"), (data.as_str(), b"a,b\n")],
        SOMEONE,
        "Write the notes",
    );
    let written: i64 = log(&forge, "inbox", "%at")[0].parse().unwrap();
    let tree = ok_json(get(&core, "/desk/tree").await).await;
    assert_eq!(inbox_entry(&tree, &id)["changed_at"], written);
    let folders = tree["inbox"]["entries"].as_array().unwrap();
    assert_eq!(
        folders.iter().filter(|entry| entry["path"] == id).count(),
        1
    );
    for path in [notes, format!("{id}/out"), data, "hello.md".to_owned()] {
        assert!(inbox_entry(&tree, &path).get("goal").is_none(), "{path}");
    }

    let renamed = "Ship the notes";
    assert!(
        store
            .shared(async |transaction| work::goal_rename(transaction, goal, renamed).await)
            .await
            .unwrap()
    );
    let tree = ok_json(get(&core, "/desk/tree").await).await;
    assert_eq!(
        &inbox_entry(&tree, &id)["goal"],
        &json!({"id": id, "title": renamed, "started_at": started, "state": "open"})
    );

    let marked = store
        .shared(async |transaction| work::goal_done_by_person(transaction, goal).await)
        .await
        .unwrap();
    assert_eq!(marked, work::Marked::Done);
    let tree = ok_json(get(&core, "/desk/tree").await).await;
    assert_eq!(inbox_entry(&tree, &id)["goal"]["state"], "done");
}

#[tokio::test]
async fn a_goal_in_an_area_whose_repository_is_not_created_yet_has_its_folder_there() {
    let database = support::database("desk_tree_absent_area");
    let root = folder("tree-absent-area");
    let forge = root.join("forge");
    let url = repositories(&forge, &["inbox"]);
    let (store, goal) = goal_in(&database, "old").await;
    let moved = store
        .shared(async |transaction| work::goal_area(transaction, goal, "album").await)
        .await
        .unwrap();
    assert!(moved);
    let magpie = Magpie::start(Vec::new());
    let core = launch(&database, &magpie, &root, &url);

    // Neither area has a repository: the one the goal left is not listed, the one it is in holds its folder.
    let tree = ok_json(get(&core, "/desk/tree").await).await;
    let id = goal.0.to_string();
    let areas = tree["areas"].as_array().unwrap();
    assert_eq!(areas.len(), 1, "{tree}");
    assert_eq!(areas[0]["area"], "album");
    let entries = &areas[0]["repos"][0]["entries"];
    assert_eq!(entries.as_array().unwrap().len(), 1, "{tree}");
    assert_eq!(entries[0]["path"], id);
    assert_eq!(entries[0]["goal"]["id"], id);
}

#[tokio::test]
async fn a_goals_start_is_the_second_it_opened_in_never_the_next() {
    let database = support::database("desk_tree_started_floor");
    let root = folder("tree-started-floor");
    let forge = root.join("forge");
    let url = repositories(&forge, &["inbox"]);
    let (store, goal) = goal_in(&database, "album").await;
    store
        .shared(async |transaction| {
            transaction
                .execute(
                    "UPDATE work.goals SET created_at = to_timestamp(1796512860.9) WHERE goal_id = $1",
                    &[&goal.0],
                )
                .await?;
            Ok(())
        })
        .await
        .unwrap();
    let magpie = Magpie::start(Vec::new());
    let core = launch(&database, &magpie, &root, &url);

    let tree = ok_json(get(&core, "/desk/tree").await).await;
    let folder = &tree["areas"][0]["repos"][0]["entries"][0];
    assert_eq!(folder["path"], goal.0.to_string(), "{tree}");
    assert_eq!(folder["goal"]["started_at"], 1_796_512_860);
    assert_eq!(folder["changed_at"], 1_796_512_860);
}

#[tokio::test]
async fn a_file_is_saved_as_one_commit_read_at_any_version_listed_diffed_and_restored() {
    let database = support::database("desk_file");
    let root = folder("file");
    let forge = root.join("forge");
    let url = repositories(&forge, &["album", "inbox"]);
    let draft = "lyrics/draft.md";
    let (v1, v2, v3) = (
        "first line\nsecond line\n",
        "first line\nsecond line, changed\n",
        "first line\nsecond line, changed\nthird line\n",
    );
    let picture = b"\x89PNG\r\n\x1a\n a cover";
    let c1 = seed(
        &forge,
        "album",
        &[
            (draft, v1.as_bytes()),
            ("cover.png", picture),
            ("run.sh", b"#!/bin/sh\n"),
        ],
        CORE,
        "Write the lyrics",
    );
    let _ = goal_in(&database, "album").await;
    let magpie = Magpie::start(Vec::new());
    let core = launch(&database, &magpie, &root, &url);
    let save = format!("/desk/file?repo=album&path={draft}");
    let commit = |answer: &Value| answer["commit"].as_str().unwrap().to_owned();

    // A write is one commit that changes only that path, by the person, with a short message; an upload of a new
    // version is the same path and one more commit.
    let put1 = commit(&ok_json(write(&core, Method::PUT, &save, v2.into()).await).await);
    assert_eq!(log(&forge, "album", "%H"), [put1.clone(), c1.clone()]);
    let put2 = commit(&ok_json(write(&core, Method::PUT, &save, v3.into()).await).await);
    assert_eq!(
        log(&forge, "album", "%H"),
        [put2.clone(), put1.clone(), c1.clone()]
    );
    for (put, bytes) in [(&put1, v2), (&put2, v3)] {
        assert_eq!(
            show(
                &forge,
                "album",
                &["--format=%an <%ae>%n%s", "--name-only", put]
            ),
            format!("owner@example.com <owner@example.com>\nSave {draft}\n\n{draft}\n")
        );
        assert_eq!(show(&forge, "album", &[&format!("{put}:{draft}")]), bytes);
    }
    // Only the core writes a large-file pointer.
    let pointer = format!(
        "lina-large-file 1\nsha256 {}\nsize 9000000\n",
        "ab".repeat(32)
    );
    let refused = write(&core, Method::PUT, &save, pointer.into()).await;
    assert_eq!(
        (
            refused.status(),
            refused.json::<Value>().await.unwrap()["error"]["code"].clone()
        ),
        (StatusCode::UNPROCESSABLE_ENTITY, json!("pointer_as_file"))
    );

    // A read is the file's bytes at the head or at a given commit, with its type.
    let at = |commit: Option<&str>, path: &str| {
        let commit = commit.map(|commit| format!("&commit={commit}"));
        format!(
            "/desk/file?repo=album&path={path}{}",
            commit.unwrap_or_default()
        )
    };
    assert_eq!(
        ok_bytes(get(&core, &at(None, draft)).await).await,
        (v3.into(), "text/markdown; charset=utf-8".to_owned())
    );
    assert_eq!(
        ok_bytes(get(&core, &at(Some(&c1), draft)).await).await,
        (v1.into(), "text/markdown; charset=utf-8".to_owned())
    );
    assert_eq!(
        ok_bytes(get(&core, &at(Some(&c1), "cover.png")).await).await,
        (picture.to_vec(), "image/png".to_owned())
    );

    // The history is the file's versions, newest first, with the time and whether a person or an agent wrote it.
    let times = log(&forge, "album", "%at");
    let history =
        ok_json(get(&core, &format!("/desk/history?repo=album&path={draft}")).await).await;
    let person = json!({"kind": "person", "name": "owner@example.com"});
    assert_eq!(
        history,
        json!({"versions": [
            {"commit": put2, "at": times[0].parse::<i64>().unwrap(), "author": person,
             "message": format!("Save {draft}")},
            {"commit": put1, "at": times[1].parse::<i64>().unwrap(), "author": person,
             "message": format!("Save {draft}")},
            {"commit": c1, "at": times[2].parse::<i64>().unwrap(), "author": {"kind": "agent", "name": "LINA"},
             "message": "Write the lyrics"},
        ]})
    );
    // The diff between two versions holds the line removed and the line added.
    let diff = ok_json(
        get(
            &core,
            &format!("/desk/diff?repo=album&path={draft}&from={c1}&to={put1}"),
        )
        .await,
    )
    .await;
    let lines: Vec<&str> = diff["diff"].as_str().unwrap().lines().collect();
    assert!(lines.contains(&"-second line"), "{diff}");
    assert!(lines.contains(&"+second line, changed"), "{diff}");

    // A restore brings the first version back as one new commit on top; the history before it stays as it was.
    let restore = json!({"repo": "album", "path": draft, "commit": c1});
    let restored = commit(
        &ok_json(
            write(
                &core,
                Method::POST,
                "/desk/restore",
                restore.to_string().into(),
            )
            .await,
        )
        .await,
    );
    assert_eq!(
        log(&forge, "album", "%H"),
        [restored.clone(), put2, put1, c1.clone()]
    );
    assert_eq!(
        show(
            &forge,
            "album",
            &["--format=%an <%ae>%n%s", "--name-only", &restored]
        ),
        format!(
            "owner@example.com <owner@example.com>\nRestore {draft} to {}\n\n{draft}\n",
            &c1[..12]
        )
    );
    assert_eq!(
        ok_bytes(get(&core, &at(None, draft)).await).await.0,
        v1.as_bytes()
    );

    // A new version of an executable file is still executable.
    let script = "/desk/file?repo=album&path=run.sh";
    ok_json(write(&core, Method::PUT, script, "#!/bin/sh\nexit 0\n".into()).await).await;
    let bare = forge.join("album.git");
    let listed = String::from_utf8(git(&bare, &["ls-tree", "HEAD", "run.sh"])).unwrap();
    assert!(listed.starts_with("100755 "), "{listed}");
}

#[tokio::test]
async fn a_file_is_found_by_name_and_by_text_and_looked_up_to_the_runs_that_wrote_it() {
    let database = support::database("desk_find");
    let root = folder("find");
    let forge = root.join("forge");
    let url = repositories(&forge, &["album", "inbox"]);
    seed(
        &forge,
        "inbox",
        &[("notes/Umbrella-list.txt", b"pack light\n")],
        SOMEONE,
        "Leave a list",
    );
    let written = seed(
        &forge,
        "album",
        &[("lyrics/draft.md", b"first line\nbring the UMBRELLA\n")],
        SOMEONE,
        "Write the lyrics",
    );
    let (store, goal) = goal_in(&database, "album").await;
    let (task, run) = ran(&store, goal, "album", &written).await;
    let magpie = Magpie::start(Vec::new());
    let core = launch(&database, &magpie, &root, &url);

    // A search finds a file by its name and a line of a file by its text, in two repositories, ignoring case.
    let found = ok_json(get(&core, "/desk/search?q=umbrella").await).await;
    assert_eq!(
        found,
        json!({"hits": [
            {"repo": "inbox", "path": "notes/Umbrella-list.txt", "line": null, "text": null},
            {"repo": "album", "path": "lyrics/draft.md", "line": 2, "text": "bring the UMBRELLA"},
        ]})
    );

    // A lookup of a run's file names the run, task and goal that wrote it: a draft, still a draft once the core accepted
    // the run, and final once the person accepted the file.
    let path = format!("{}/notes.md", goal.0);
    let lookup = format!("/desk/lookup?repo=album&path={path}");
    let looked_up = |kind: &str| {
        json!({
            "repo": "album",
            "path": path,
            "artifacts": [{"run": run.0, "task": task.0, "goal": goal.0, "repo": "album", "path": path,
                           "commit": written, "kind": kind}],
            "runs": [run.0],
            "tasks": [task.0],
            "goals": [goal.0],
        })
    };
    assert_eq!(ok_json(get(&core, &lookup).await).await, looked_up("draft"));
    verified(&store, task, run).await;
    assert_eq!(ok_json(get(&core, &lookup).await).await, looked_up("draft"));
    let accept = json!({"repo": "album", "path": path})
        .to_string()
        .into_bytes();
    assert_eq!(
        ok_json(write(&core, Method::POST, "/desk/accept", accept).await).await,
        looked_up("final")
    );
    assert_eq!(ok_json(get(&core, &lookup).await).await, looked_up("final"));
}

#[tokio::test]
async fn the_person_marking_a_goal_done_accepts_its_files_and_a_goal_its_agent_ends_accepts_none() {
    let database = support::database("desk_goal_done");
    let root = folder("goal_done");
    let forge = root.join("forge");
    let url = repositories(&forge, &["album", "inbox"]);
    let written = seed(
        &forge,
        "album",
        &[("notes.md", b"the notes")],
        SOMEONE,
        "Write",
    );
    let (store, by_agent) = goal_in(&database, "album").await;
    let (_, by_person) = goal_in(&database, "album").await;
    let (task, run) = ran(&store, by_agent, "album", &written).await;
    verified(&store, task, run).await;
    store
        .shared(async |transaction| work::goal_done(transaction, by_agent, None, &[], &[]).await)
        .await
        .unwrap();
    let (task, run) = ran(&store, by_person, "album", &written).await;
    let magpie = Magpie::start(Vec::new());
    let core = launch(&database, &magpie, &root, &url);

    verified(&store, task, run).await;
    let done = format!("/work/items/{}/done", by_person.0);
    let item = ok_json(write(&core, Method::POST, &done, Vec::new()).await).await;
    assert_eq!(item["state"], "done");
    assert_eq!(kind(&core, "album", by_person).await, "final");
    assert_eq!(kind(&core, "album", by_agent).await, "draft");
    // A draft waits on nobody: no to-do is opened for it.
    let on_person = ok_json(get(&core, "/work/items?on_person=true").await).await;
    assert_eq!(on_person["items"], json!([]));
}

#[tokio::test]
async fn the_brain_repository_is_listed_read_and_saved_and_the_index_takes_the_save() {
    let database = support::database("desk_brain");
    let root = folder("brain");
    let forge = root.join("forge");
    let url = repositories(&forge, &["album", "inbox", "brain"]);
    let page = "peach.md";
    let planted = "The peach is green.\n";
    let ripe = "The peach is ripe.\n";
    seed(
        &forge,
        "brain",
        &[(page, planted.as_bytes())],
        SOMEONE,
        "Plant the peach",
    );
    seed(
        &forge,
        "inbox",
        &[("hello.md", b"hello")],
        SOMEONE,
        "Say hello",
    );
    let (store, _) = goal_in(&database, "album").await;
    let magpie = Magpie::start(Vec::new());
    let core = launch(&database, &magpie, &root, &url);

    let tree = ok_json(get(&core, "/desk/tree").await).await;
    assert_eq!(tree["brain"]["repo"], "brain");
    let pages: Vec<(&Value, &Value)> = tree["brain"]["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| (&entry["path"], &entry["kind"]))
        .collect();
    assert_eq!(pages, [(&json!(page), &json!("file"))]);
    assert_eq!(tree["inbox"]["repo"], "inbox");
    assert_eq!(tree["areas"][0]["area"], "album");
    assert_eq!(
        ok_bytes(get(&core, &format!("/desk/file?repo=brain&path={page}")).await).await,
        (planted.into(), "text/markdown; charset=utf-8".to_owned())
    );

    let save = format!("/desk/file?repo=brain&path={page}");
    let saved = ok_json(write(&core, Method::PUT, &save, ripe.into()).await).await;
    let commit = saved["commit"].as_str().unwrap();
    assert_eq!(
        show(
            &forge,
            "brain",
            &["--format=%an <%ae>%n%s", "--name-only", commit]
        ),
        format!("owner@example.com <owner@example.com>\nSave {page}\n\n{page}\n")
    );
    assert_eq!(show(&forge, "brain", &[&format!("{commit}:{page}")]), ripe);

    let mut compiled: Option<String> = None;
    for _ in 0..30 {
        compiled = store
            .shared(async |transaction| {
                let row = transaction
                    .query_opt(
                        "SELECT compiled_truth FROM brain.pages WHERE path = 'peach.md'",
                        &[],
                    )
                    .await?;
                Ok(row.map(|row| row.get::<_, String>(0)))
            })
            .await
            .unwrap();
        if compiled.as_deref() == Some(ripe) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
    assert_eq!(compiled.as_deref(), Some(ripe));
}
