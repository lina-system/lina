//! The Desk's paths over the forge (lina#1422): the real `lina-core serve` with `--forge` over throwaway bare
//! repositories, asserted by what the app and the forge observe.

#[expect(dead_code, reason = "the core asks magpie nothing here")]
mod magpie;
#[expect(
    dead_code,
    reason = "these tests start their core with arguments and the gate"
)]
mod server;
mod support;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use lina_core::store::{AgentId, Store};
use lina_core::work;
use magpie::Magpie;
use reqwest::StatusCode;
use serde_json::{Value, json};
use server::{Core, TOKEN, owner_args};
use support::Database;
use uuid::Uuid;

/// Who the seeded commits are by unless a test says otherwise.
const SOMEONE: (&str, &str) = ("Someone", "someone@example.com");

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
/// scratch clone; the new commit.
fn seed(
    forge: &Path,
    repo: &str,
    files: &[(&str, &[u8])],
    author: (&str, &str),
    message: &str,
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
        fs::write(file, bytes).unwrap();
    }
    git(&scratch, &["add", "--all"]);
    let (name, email) = author;
    let output = Command::new("git")
        .current_dir(&scratch)
        .args(["commit", "--quiet", "--message", message])
        .envs([
            ("GIT_AUTHOR_NAME", name),
            ("GIT_AUTHOR_EMAIL", email),
            ("GIT_COMMITTER_NAME", name),
            ("GIT_COMMITTER_EMAIL", email),
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "git commit: {output:?}");
    let refspec = format!("HEAD:refs/heads/{}", branch.trim());
    git(&scratch, &["push", "--quiet", "origin", &refspec]);
    let commit = String::from_utf8(git(&scratch, &["rev-parse", "HEAD"])).unwrap();
    fs::remove_dir_all(&scratch).unwrap();
    commit.trim().to_owned()
}

/// A store with alpha served and a goal of alpha's in `area`, which makes the area's repository a Desk repository.
async fn goal_in(database: &Database, area: &str) -> Store {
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
    store
        .shared(async |transaction| {
            work::goal_open(
                transaction,
                &owner,
                conversation,
                "write",
                "do it",
                Some(area),
            )
            .await
        })
        .await
        .unwrap();
    store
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

/// The JSON of an answer that must be 200.
async fn ok_json(response: reqwest::Response) -> Value {
    let status = response.status();
    let body = response.text().await.unwrap();
    assert_eq!(status, StatusCode::OK, "{body}");
    serde_json::from_str(&body).unwrap()
}

#[tokio::test]
async fn the_tree_holds_every_folder_and_file_of_each_areas_repository_and_of_the_inbox() {
    let database = support::database("desk_tree");
    let root = folder("tree");
    let forge = root.join("forge");
    let url = repositories(&forge, &["album", "inbox"]);
    seed(
        &forge,
        "album",
        &[
            ("lyrics/draft.md", b"the draft"),
            ("lyrics/takes/one.md", b"take one"),
        ],
        SOMEONE,
        "Write the lyrics",
    );
    seed(
        &forge,
        "inbox",
        &[("hello.md", b"hello")],
        SOMEONE,
        "Say hello",
    );
    let _store = goal_in(&database, "album").await;
    let magpie = Magpie::start(Vec::new());
    let core = launch(&database, &magpie, &root, &url);

    let tree = ok_json(get(&core, "/desk/tree").await).await;
    assert_eq!(
        tree,
        json!({
            "areas": [{
                "area": "album",
                "repos": [{
                    "repo": "album",
                    "entries": [
                        {"path": "lyrics", "kind": "folder"},
                        {"path": "lyrics/draft.md", "kind": "file"},
                        {"path": "lyrics/takes", "kind": "folder"},
                        {"path": "lyrics/takes/one.md", "kind": "file"},
                    ],
                }],
            }],
            "inbox": {"repo": "inbox", "entries": [{"path": "hello.md", "kind": "file"}]},
        })
    );
}
