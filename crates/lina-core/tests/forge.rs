//! The core commits a proven run's files to the forge (lina#1472): under the goal's folder of the area's repository,
//! or of the inbox's for a goal with no area, in one commit that each artifact row names; a failed commit leaves the
//! staged copy and the rows for the next pass, a second pass makes no second commit, and the read path returns the same
//! bytes from the forge once the staged copy is gone. When a goal with no area gets one (lina#1408), its files move from
//! the inbox repository to the area's in one commit, and one commit takes them out of the inbox's tree.

use lina_mock_magpie as magpie;
#[expect(
    dead_code,
    reason = "these tests start their core with variables and arguments"
)]
mod server;
mod support;

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use lina_core::artifacts;
use lina_core::forge::{self, Author, Change, Entry, Forge, ForgeError, Git, Hit, Version, Writes};
use lina_core::judge;
use lina_core::store::{AgentId, Store, StoreError, Transaction};
use lina_core::work::{self, End, GoalId, MachineId, NewRun, NewTask, RunId, StartedBy, TaskKind};
use magpie::Magpie;
use server::{Core, TOKEN};
use support::Database;
use tokio::sync::Notify;
use uuid::Uuid;

const FILES: [(&str, &[u8]); 2] = [("notes.md", b"the notes"), ("out/data.csv", b"a,b\n1,2\n")];

/// The same names as [`FILES`] with other bytes, from a later run.
const NEWER: [(&str, &[u8]); 2] = [
    ("notes.md", b"newer notes"),
    ("out/data.csv", b"a,b\n3,4\n"),
];

const MEMO: &str =
    "result: done\nstands: It is written.\nartifacts: notes.md, out/data.csv\n\nSee the files.";

/// A folder of this test, made empty.
fn folder(name: &str) -> PathBuf {
    let folder = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("forge-{name}"));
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

fn lines(bytes: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(bytes)
        .lines()
        .map(str::to_owned)
        .collect()
}

/// A forge of throwaway bare repositories under `forge`, one for each name.
fn repositories(forge: &Path, names: &[&str]) -> Git {
    for name in names {
        git(
            forge,
            &["init", "--quiet", "--bare", &format!("{name}.git")],
        );
    }
    Git::new(&format!("file://{}/{{repo}}.git", forge.display()), forge)
}

/// The commits on the default branch of a repository of the forge, newest first; none while the branch is unborn.
fn commits(forge: &Path, repo: &str) -> Vec<String> {
    let output = Command::new("git")
        .current_dir(forge.join(format!("{repo}.git")))
        .args(["log", "--format=%H"])
        .output()
        .unwrap();
    lines(&output.stdout)
}

/// The paths the commit changed, in order.
fn changed(forge: &Path, repo: &str, commit: &str) -> Vec<String> {
    lines(&git(
        &forge.join(format!("{repo}.git")),
        &["show", "--format=", "--name-only", commit],
    ))
}

/// The message of a commit of a repository of the forge.
fn message(forge: &Path, repo: &str, commit: &str) -> String {
    let dir = forge.join(format!("{repo}.git"));
    String::from_utf8(git(&dir, &["log", "-1", "--format=%B", commit])).unwrap()
}

/// Makes the repository refuse every push, as it does a token without write access; the hook's path.
fn refuse(forge: &Path, repo: &str) -> PathBuf {
    let hook = forge.join(format!("{repo}.git/hooks/pre-receive"));
    fs::write(&hook, "#!/bin/sh\necho 'write access denied' >&2\nexit 1\n").unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    hook
}

async fn shared<R>(
    store: &Store,
    work: impl AsyncFnOnce(&Transaction<'_>) -> Result<R, StoreError>,
) -> R {
    store.shared(work).await.unwrap()
}

/// A store with alpha served, and alpha's goal of this area with a proven run of a task of another kind than code that
/// uploaded [`FILES`], staged in `home`.
async fn proven(database: &Database, home: &Path, area: Option<&str>) -> (Store, GoalId, RunId) {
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
    let (goal, machine) = shared(&store, async |transaction| {
        let goal =
            work::goal_open(transaction, &owner, conversation, "write", "do it", area).await?;
        work::machine_invite(transaction, "box", &owner, "box", Duration::from_secs(600)).await?;
        let machine = work::machine_join(transaction, "box", "synthetic-token-box", 1)
            .await?
            .unwrap();
        Ok((goal, machine))
    })
    .await;
    let run = prove(&store, home, goal, machine, &FILES).await;
    (store, goal, run)
}

/// A new task of the goal with a run on `machine` that uploads `files`, staged in `home`, and is proven.
async fn prove(
    store: &Store,
    home: &Path,
    goal: GoalId,
    machine: MachineId,
    files: &[(&str, &[u8])],
) -> RunId {
    let run = shared(store, async |transaction| {
        let new = NewTask {
            title: "Write it".to_owned(),
            done_when: "it is written".to_owned(),
            kind: TaskKind::Other { doer: None },
            brief: "write".to_owned(),
            skills: Vec::new(),
            tool: None,
            after: Vec::new(),
        };
        let task = work::plan_change(transaction, goal, &[new], &[]).await?[0];
        let new = NewRun {
            brief: "write",
            started_by: StartedBy::Plan,
            tool: None,
        };
        Ok(work::run_queue(transaction, task, new).await?.unwrap())
    })
    .await;
    let claimed = shared(store, async |transaction| {
        work::run_claim(
            transaction,
            machine,
            &["claude".to_owned()],
            Duration::from_secs(600),
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(claimed.run, run);
    for (name, bytes) in files {
        let kept = artifacts::keep(store, home, run, claimed.claim, name, bytes.to_vec());
        assert!(kept.await.unwrap());
    }
    let end = End {
        cause: "exit",
        exit_code: Some(0),
        memo: Some(MEMO),
        head: None,
    };
    let ended = shared(store, async |transaction| {
        work::run_end(transaction, run, claimed.claim, end).await
    });
    assert!(ended.await);
    judge::judge(store, run).await.unwrap();
    let state: String = shared(store, async |transaction| {
        Ok(transaction
            .query_one("SELECT state FROM work.runs WHERE run_id = $1", &[&run.0])
            .await?
            .get(0))
    })
    .await;
    assert_eq!(state, "proven");
    run
}

/// Each artifact row of the run: its name, its hex sha256 and its commit.
async fn rows(store: &Store, run: RunId) -> Vec<(String, String, Option<String>)> {
    shared(store, async |transaction| {
        Ok(transaction
            .query(
                "SELECT name, encode(sha256, 'hex'), commit FROM work.artifacts WHERE run_id = $1 ORDER BY name",
                &[&run.0],
            )
            .await?
            .iter()
            .map(|row| (row.get(0), row.get(1), row.get(2)))
            .collect())
    })
    .await
}

fn hex(bytes: &[u8]) -> String {
    artifacts::sha256(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// After the pass, the repository holds the run's files under the goal's folder, added by one commit that each row
/// names with the file's hash, and the staged copy is gone.
async fn committed_to(
    forge: &Path,
    repo: &str,
    store: &Store,
    home: &Path,
    goal: GoalId,
    run: RunId,
) {
    let commits = commits(forge, repo);
    assert_eq!(commits.len(), 1, "one commit in {repo}");
    let paths: Vec<String> = FILES
        .iter()
        .map(|(name, _)| format!("{}/{name}", goal.0))
        .collect();
    assert_eq!(changed(forge, repo, &commits[0]), paths);
    for ((name, bytes), path) in FILES.iter().zip(&paths) {
        let shown = git(
            &forge.join(format!("{repo}.git")),
            &["show", &format!("HEAD:{path}")],
        );
        assert_eq!(&shown, bytes, "{name}");
    }
    let expected: Vec<_> = FILES
        .iter()
        .map(|(name, bytes)| ((*name).to_owned(), hex(bytes), Some(commits[0].clone())))
        .collect();
    assert_eq!(rows(store, run).await, expected);
    assert!(!home.join("artifacts").join(run.0.to_string()).exists());
}

#[tokio::test]
async fn a_proven_runs_files_are_committed_once_under_the_goals_folder_of_its_areas_repository() {
    let database = support::database("forge_area");
    let root = folder("area");
    let home = root.join("home");
    let forge_folder = root.join("forge");
    fs::create_dir_all(&forge_folder).unwrap();
    let forge = repositories(&forge_folder, &["album", "inbox"]);
    let (store, goal, run) = proven(&database, &home, Some("album")).await;

    forge::drive(&store, &home, &forge).await;
    committed_to(&forge_folder, "album", &store, &home, goal, run).await;
    assert!(commits(&forge_folder, "inbox").is_empty());

    // A second pass, and a pass that finds the rows uncommitted though the forge holds the files, make no new commit.
    forge::drive(&store, &home, &forge).await;
    for (_, bytes) in FILES {
        let path = artifacts::blob(&home, run, &artifacts::sha256(bytes));
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }
    shared(&store, async |transaction| {
        transaction
            .execute(
                "UPDATE work.artifacts SET repo = NULL, commit = NULL WHERE run_id = $1",
                &[&run.0],
            )
            .await?;
        Ok(())
    })
    .await;
    forge::drive(&store, &home, &forge).await;
    committed_to(&forge_folder, "album", &store, &home, goal, run).await;
}

#[tokio::test]
async fn a_goal_with_no_area_commits_its_files_to_the_inbox_repository() {
    let database = support::database("forge_inbox");
    let root = folder("inbox");
    let home = root.join("home");
    let forge_folder = root.join("forge");
    fs::create_dir_all(&forge_folder).unwrap();
    let forge = repositories(&forge_folder, &["inbox"]);
    let (store, goal, run) = proven(&database, &home, None).await;

    forge::drive(&store, &home, &forge).await;
    committed_to(&forge_folder, "inbox", &store, &home, goal, run).await;
}

#[tokio::test]
async fn a_commit_that_fails_leaves_the_staged_files_and_rows_for_the_next_pass() {
    let database = support::database("forge_failed");
    let root = folder("failed");
    let home = root.join("home");
    let forge_folder = root.join("forge");
    fs::create_dir_all(&forge_folder).unwrap();
    // The area's repository is missing: the forge cannot be reached.
    let forge = repositories(&forge_folder, &[]);
    let (store, goal, run) = proven(&database, &home, Some("album")).await;
    forge::drive(&store, &home, &forge).await;
    let uncommitted: Vec<_> = FILES
        .iter()
        .map(|(name, bytes)| ((*name).to_owned(), hex(bytes), None))
        .collect();
    assert_eq!(rows(&store, run).await, uncommitted);
    for (_, bytes) in FILES {
        assert!(artifacts::blob(&home, run, &artifacts::sha256(bytes)).exists());
    }

    // The repository refuses the push, as it does a token without write access.
    git(&forge_folder, &["init", "--quiet", "--bare", "album.git"]);
    let refuse = refuse(&forge_folder, "album");
    forge::drive(&store, &home, &forge).await;
    assert_eq!(rows(&store, run).await, uncommitted);
    assert!(commits(&forge_folder, "album").is_empty());

    // Once the forge takes the write, the next pass commits.
    fs::remove_file(&refuse).unwrap();
    forge::drive(&store, &home, &forge).await;
    committed_to(&forge_folder, "album", &store, &home, goal, run).await;
}

#[tokio::test]
async fn the_read_path_returns_the_same_bytes_from_the_forge_once_the_staged_copy_is_gone() {
    let database = support::database("forge_read");
    let root = folder("read");
    let home = root.join("home");
    let forge_folder = root.join("forge");
    fs::create_dir_all(&forge_folder).unwrap();
    let forge = repositories(&forge_folder, &["inbox"]);
    let (store, _, run) = proven(&database, &home, None).await;
    let read = async |core: &Core| {
        let base = core.agents.strip_suffix("/agents").unwrap();
        let mut read = Vec::new();
        for (name, _) in FILES {
            let response = reqwest::Client::new()
                .get(format!("{base}/runs/{}/artifacts/{name}", run.0))
                .header("x-hermes-session-token", TOKEN)
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), reqwest::StatusCode::OK, "{name}");
            read.push(response.bytes().await.unwrap().to_vec());
        }
        read
    };
    let expected: Vec<Vec<u8>> = FILES.iter().map(|(_, bytes)| bytes.to_vec()).collect();
    let magpie = Magpie::start(Vec::new());
    let vars = [("LINA_HOME", home.to_str().unwrap())];

    let mut staged = Core::launch(&database, &magpie, &vars, &[]);
    assert_eq!(read(&staged).await, expected);
    staged.terminate();

    let core = Core::launch(&database, &magpie, &vars, &["--forge", &forge.url]);
    let deadline = Instant::now() + Duration::from_secs(30);
    while rows(&store, run)
        .await
        .iter()
        .any(|(_, _, commit)| commit.is_none())
    {
        assert!(
            Instant::now() < deadline,
            "the core did not commit the files"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(!home.join("artifacts").join(run.0.to_string()).exists());
    assert_eq!(read(&core).await, expected);
}

/// Each file of the run: its name and the repository and commit its row names.
async fn placed(store: &Store, run: RunId) -> Vec<(String, String, String)> {
    let mut placed = Vec::new();
    for (name, _) in FILES {
        let artifact = shared(store, async |transaction| {
            work::artifact(transaction, run, name).await
        });
        let commit = artifact.await.unwrap().commit.expect("committed");
        placed.push((name.to_owned(), commit.repo, commit.id));
    }
    placed
}

/// Each file read from the forge at the repository and commit its row names is the run's file.
async fn readable(store: &Store, forge: &Git, goal: GoalId, run: RunId) {
    for ((name, repo, commit), (_, bytes)) in placed(store, run).await.into_iter().zip(FILES) {
        let path = forge::path(goal.0, &name);
        let read = forge.read(&repo, Some(&commit), &path).await.unwrap();
        assert_eq!(read, bytes, "{name} at {repo} {commit}");
    }
}

/// The run's files are under the goal's folder of the inbox repository, committed there, and the goal gets the area.
async fn in_inbox(
    store: &Store,
    home: &Path,
    forge: &Git,
    folder: &Path,
    goal: GoalId,
    run: RunId,
) -> String {
    forge::drive(store, home, forge).await;
    committed_to(folder, "inbox", store, home, goal, run).await;
    let given = shared(store, async |transaction| {
        work::goal_area(transaction, goal, "album").await
    });
    assert!(given.await);
    commits(folder, "inbox")[0].clone()
}

#[tokio::test]
async fn a_goal_given_an_area_moves_its_files_to_the_areas_repository_in_one_commit() {
    let database = support::database("forge_move");
    let root = folder("move");
    let home = root.join("home");
    let forge_folder = root.join("forge");
    fs::create_dir_all(&forge_folder).unwrap();
    let forge = repositories(&forge_folder, &["inbox", "album"]);
    let (store, goal, run) = proven(&database, &home, None).await;
    let paths: Vec<String> = FILES
        .iter()
        .map(|(name, _)| format!("{}/{name}", goal.0))
        .collect();
    let read = async |core: &Core| {
        let base = core.agents.strip_suffix("/agents").unwrap();
        let mut read = Vec::new();
        for (name, _) in FILES {
            let response = reqwest::Client::new()
                .get(format!("{base}/runs/{}/artifacts/{name}", run.0))
                .header("x-hermes-session-token", TOKEN)
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), reqwest::StatusCode::OK, "{name}");
            read.push(response.bytes().await.unwrap().to_vec());
        }
        read
    };
    let until = async |repo: &str| {
        let deadline = Instant::now() + Duration::from_secs(30);
        while rows(&store, run)
            .await
            .iter()
            .any(|(_, _, commit)| commit.is_none())
            || placed(&store, run)
                .await
                .iter()
                .any(|(_, at, _)| at != repo)
            // The folder leaves the inbox after the rows.
            || (repo != "inbox" && commits(&forge_folder, "inbox").len() < 2)
        {
            assert!(Instant::now() < deadline, "the files did not reach {repo}");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    };
    let magpie = Magpie::start(Vec::new());
    let vars = [("LINA_HOME", home.to_str().unwrap())];
    let core = Core::launch(&database, &magpie, &vars, &["--forge", &forge.url]);
    until("inbox").await;
    let before = read(&core).await;
    let inbox = commits(&forge_folder, "inbox")[0].clone();

    let given = shared(&store, async |transaction| {
        work::goal_area(transaction, goal, "album").await
    });
    assert!(given.await);
    until("album").await;

    let album = commits(&forge_folder, "album");
    assert_eq!(album.len(), 1, "one commit in album");
    assert_eq!(changed(&forge_folder, "album", &album[0]), paths);
    assert!(message(&forge_folder, "album", &album[0]).contains(&inbox));
    for ((_, bytes), path) in FILES.iter().zip(&paths) {
        let shown = git(
            &forge_folder.join("album.git"),
            &["show", &format!("HEAD:{path}")],
        );
        assert_eq!(&shown, bytes);
    }
    let after = commits(&forge_folder, "inbox");
    assert_eq!(after.len(), 2, "one commit in inbox removes the folder");
    assert_eq!(changed(&forge_folder, "inbox", &after[0]), paths);
    assert!(message(&forge_folder, "inbox", &after[0]).contains(&album[0]));
    let inbox_dir = forge_folder.join("inbox.git");
    let tree = git(&inbox_dir, &["ls-tree", "HEAD", "--", &goal.0.to_string()]);
    assert!(tree.is_empty(), "the inbox's tree holds no goal folder");
    for ((_, bytes), path) in FILES.iter().zip(&paths) {
        let shown = git(&inbox_dir, &["show", &format!("{inbox}:{path}")]);
        assert_eq!(&shown, bytes, "the earlier version of {path}");
    }
    for (_, repo, commit) in placed(&store, run).await {
        assert_eq!(
            (repo.as_str(), commit.as_str()),
            ("album", album[0].as_str())
        );
    }
    assert_eq!(read(&core).await, before);
}

#[tokio::test]
async fn a_move_that_stops_half_way_stays_readable_and_finishes_with_no_second_copy() {
    let database = support::database("forge_move_half");
    let root = folder("move-half");
    let home = root.join("home");
    let forge_folder = root.join("forge");
    fs::create_dir_all(&forge_folder).unwrap();
    let forge = repositories(&forge_folder, &["inbox", "album"]);
    let (store, goal, run) = proven(&database, &home, None).await;
    let inbox = in_inbox(&store, &home, &forge, &forge_folder, goal, run).await;

    // The move stops after the area's commit and the rows: the inbox refuses the commit that removes the folder.
    let hook = refuse(&forge_folder, "inbox");
    forge::drive(&store, &home, &forge).await;
    let album = commits(&forge_folder, "album");
    assert_eq!(album.len(), 1);
    assert_eq!(
        commits(&forge_folder, "inbox"),
        std::slice::from_ref(&inbox)
    );
    for (_, repo, commit) in placed(&store, run).await {
        assert_eq!(
            (repo.as_str(), commit.as_str()),
            ("album", album[0].as_str())
        );
    }
    readable(&store, &forge, goal, run).await;

    // The next pass finishes the removal from the goal alone: no row names the inbox any more.
    fs::remove_file(hook).unwrap();
    forge::drive(&store, &home, &forge).await;
    assert_eq!(
        commits(&forge_folder, "album"),
        album,
        "no second copy in album"
    );
    assert_eq!(commits(&forge_folder, "inbox").len(), 2);
    for (_, repo, commit) in placed(&store, run).await {
        assert_eq!(
            (repo.as_str(), commit.as_str()),
            ("album", album[0].as_str())
        );
    }
    readable(&store, &forge, goal, run).await;
    forge::drive(&store, &home, &forge).await;
    assert_eq!(commits(&forge_folder, "album"), album);
    assert_eq!(commits(&forge_folder, "inbox").len(), 2);
}

#[tokio::test]
async fn a_move_without_write_access_to_the_areas_repository_leaves_the_files_where_they_are() {
    let database = support::database("forge_move_refused");
    let root = folder("move-refused");
    let home = root.join("home");
    let forge_folder = root.join("forge");
    fs::create_dir_all(&forge_folder).unwrap();
    let forge = repositories(&forge_folder, &["inbox", "album"]);
    let (store, goal, run) = proven(&database, &home, None).await;
    let inbox = in_inbox(&store, &home, &forge, &forge_folder, goal, run).await;
    let before = placed(&store, run).await;

    refuse(&forge_folder, "album");
    forge::drive(&store, &home, &forge).await;
    assert!(commits(&forge_folder, "album").is_empty());
    assert_eq!(commits(&forge_folder, "inbox"), [inbox]);
    assert_eq!(placed(&store, run).await, before);
    readable(&store, &forge, goal, run).await;
}

/// The goal's folder at the head of the inbox repository.
fn inbox_folder(forge: &Path, goal: GoalId) -> Vec<u8> {
    git(
        &forge.join("inbox.git"),
        &["ls-tree", "HEAD", "--", &goal.0.to_string()],
    )
}

fn shown(forge: &Path, repo: &str, at: &str) -> Vec<u8> {
    git(&forge.join(format!("{repo}.git")), &["show", at])
}

#[tokio::test]
async fn a_move_takes_the_folder_as_the_inbox_holds_it_and_keeps_each_runs_version_readable() {
    let database = support::database("forge_move_desk");
    let root = folder("move-desk");
    let home = root.join("home");
    let forge_folder = root.join("forge");
    fs::create_dir_all(&forge_folder).unwrap();
    let forge = repositories(&forge_folder, &["inbox", "album"]);
    let (store, goal, run) = proven(&database, &home, None).await;
    let inbox = in_inbox(&store, &home, &forge, &forge_folder, goal, run).await;

    // The owner edits a file of the run and adds one through the Desk, which commits to the inbox and no row.
    let notes = forge::path(goal.0, "notes.md");
    let plan = forge::path(goal.0, "plan.txt");
    let owner = Author {
        name: "owner".to_owned(),
        email: "owner@example.com".to_owned(),
    };
    let saved = [
        (notes.clone(), b"the owner's notes".to_vec()),
        (plan.clone(), b"a plan".to_vec()),
    ];
    let save = forge.commit(forge::INBOX, Change::Write(&saved), &owner, "Save");
    save.await.unwrap();
    forge::drive(&store, &home, &forge).await;

    let album = commits(&forge_folder, "album");
    assert_eq!(album.len(), 1, "one commit in album");
    for (path, bytes) in &saved {
        assert_eq!(
            &shown(&forge_folder, "album", &format!("HEAD:{path}")),
            bytes
        );
    }
    let data = forge::path(goal.0, "out/data.csv");
    assert_eq!(
        shown(&forge_folder, "album", &format!("HEAD:{data}")),
        FILES[1].1
    );
    assert!(inbox_folder(&forge_folder, goal).is_empty());
    // The run's notes.md is not the folder's any more: its row keeps the inbox commit that holds its bytes.
    assert_eq!(
        placed(&store, run).await,
        [
            ("notes.md".to_owned(), "inbox".to_owned(), inbox),
            (
                "out/data.csv".to_owned(),
                "album".to_owned(),
                album[0].clone()
            ),
        ]
    );
    readable(&store, &forge, goal, run).await;
}

#[tokio::test]
async fn a_goal_whose_newest_files_went_straight_to_the_area_still_leaves_the_inbox() {
    let database = support::database("forge_move_newer");
    let root = folder("move-newer");
    let home = root.join("home");
    let forge_folder = root.join("forge");
    fs::create_dir_all(&forge_folder).unwrap();
    let forge = repositories(&forge_folder, &["inbox", "album"]);
    let (store, goal, run) = proven(&database, &home, None).await;
    let inbox = in_inbox(&store, &home, &forge, &forge_folder, goal, run).await;
    let machine: Uuid = shared(&store, async |transaction| {
        Ok(transaction
            .query_one(
                "SELECT machine_id FROM work.machines WHERE name = 'box'",
                &[],
            )
            .await?
            .get(0))
    })
    .await;

    // A later run writes every name again; the pass commits it straight to the area's repository.
    prove(&store, &home, goal, MachineId(machine), &NEWER).await;
    forge::drive(&store, &home, &forge).await;

    let album = commits(&forge_folder, "album");
    assert_eq!(
        album.len(),
        1,
        "the older files do not replace the newer ones"
    );
    for (name, bytes) in NEWER {
        let path = forge::path(goal.0, name);
        assert_eq!(
            shown(&forge_folder, "album", &format!("HEAD:{path}")),
            bytes
        );
    }
    assert!(inbox_folder(&forge_folder, goal).is_empty());
    assert_eq!(commits(&forge_folder, "inbox").len(), 2);
    for (_, repo, commit) in placed(&store, run).await {
        assert_eq!((repo.as_str(), commit.as_str()), ("inbox", inbox.as_str()));
    }
    readable(&store, &forge, goal, run).await;
}

/// The forge of a move during which the owner saves through the Desk: `read` is told once the move has read the area's
/// folder, and the move goes on only after the saves had the time to land.
struct Watched {
    git: Arc<Git>,
    read: Arc<Notify>,
}

impl Forge for Watched {
    async fn lock(&self) -> Writes<'_> {
        self.git.lock().await
    }

    async fn commit_held(
        &self,
        writes: &Writes<'_>,
        repo: &str,
        change: Change<'_>,
        author: &Author,
        message: &str,
    ) -> Result<String, ForgeError> {
        self.git
            .commit_held(writes, repo, change, author, message)
            .await
    }

    async fn read(
        &self,
        repo: &str,
        commit: Option<&str>,
        path: &str,
    ) -> Result<Vec<u8>, ForgeError> {
        self.git.read(repo, commit, path).await
    }

    async fn tree(&self, repo: &str) -> Result<Vec<Entry>, ForgeError> {
        let tree = self.git.tree(repo).await;
        if repo == "album" {
            self.read.notify_one();
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
        tree
    }

    async fn history(&self, repo: &str, path: &str) -> Result<Vec<Version>, ForgeError> {
        self.git.history(repo, path).await
    }

    async fn diff(
        &self,
        repo: &str,
        path: &str,
        from: &str,
        to: &str,
    ) -> Result<String, ForgeError> {
        self.git.diff(repo, path, from, to).await
    }

    async fn search(&self, repo: &str, query: &str) -> Result<Vec<Hit>, ForgeError> {
        self.git.search(repo, query).await
    }
}

#[tokio::test]
async fn a_desk_save_made_during_the_move_survives() {
    let database = support::database("forge_move_race");
    let root = folder("move-race");
    let home = root.join("home");
    let forge_folder = root.join("forge");
    fs::create_dir_all(&forge_folder).unwrap();
    let git = Arc::new(repositories(&forge_folder, &["inbox", "album"]));
    let (store, goal, run) = proven(&database, &home, None).await;
    in_inbox(&store, &home, &git, &forge_folder, goal, run).await;

    // A file the move is about to copy, saved in the area; and one it copies and a new one, saved in the inbox.
    let saves = [
        ("album", "notes.md", "the owner's notes"),
        ("inbox", "out/data.csv", "the owner's data"),
        ("inbox", "late.txt", "late"),
    ];
    let read = Arc::new(Notify::new());
    let desk = tokio::spawn({
        let (git, read) = (Arc::clone(&git), Arc::clone(&read));
        async move {
            read.notified().await;
            let owner = Author {
                name: "owner".to_owned(),
                email: "owner@example.com".to_owned(),
            };
            for (repo, name, text) in saves {
                let file = [(forge::path(goal.0, name), text.as_bytes().to_vec())];
                let save = git.commit(repo, Change::Write(&file), &owner, "Save");
                save.await.unwrap();
            }
        }
    });
    let watched = Watched {
        git: Arc::clone(&git),
        read,
    };
    forge::drive(&store, &home, &watched).await;
    desk.await.unwrap();
    forge::drive(&store, &home, &*git).await;

    for (_, name, text) in saves {
        let at = format!("HEAD:{}", forge::path(goal.0, name));
        let bytes = shown(&forge_folder, "album", &at);
        assert_eq!(String::from_utf8_lossy(&bytes), text, "{name}");
    }
    assert!(inbox_folder(&forge_folder, goal).is_empty());
    readable(&store, &git, goal, run).await;
}

#[tokio::test]
async fn a_save_in_the_area_made_in_the_same_second_as_the_inbox_file_survives_the_move() {
    let database = support::database("forge_move_second");
    let root = folder("move-second");
    let home = root.join("home");
    let forge_folder = root.join("forge");
    fs::create_dir_all(&forge_folder).unwrap();
    let forge = repositories(&forge_folder, &["inbox", "album"]);
    let (store, goal, run) = proven(&database, &home, None).await;
    let inbox = in_inbox(&store, &home, &forge, &forge_folder, goal, run).await;

    // The owner saves notes.md in the area, in the very second the inbox's notes.md was committed.
    let at = lines(&git(
        &forge_folder.join("inbox.git"),
        &["log", "-1", "--format=%at"],
    ))[0]
        .clone();
    let date = format!("@{at} +0000");
    let work = root.join("save");
    git(
        &root,
        &[
            "clone",
            "-q",
            forge_folder.join("album.git").to_str().unwrap(),
            work.to_str().unwrap(),
        ],
    );
    fs::create_dir_all(work.join(goal.0.to_string())).unwrap();
    fs::write(
        work.join(forge::path(goal.0, "notes.md")),
        "the owner's notes",
    )
    .unwrap();
    git(&work, &["add", "-A"]);
    let saved = Command::new("git")
        .current_dir(&work)
        .args([
            "-c",
            "user.name=owner",
            "-c",
            "user.email=owner@example.com",
            "commit",
            "-qm",
            "Save",
        ])
        .env("GIT_AUTHOR_DATE", &date)
        .env("GIT_COMMITTER_DATE", &date)
        .status()
        .unwrap();
    assert!(saved.success());
    git(&work, &["push", "-q", "origin", "HEAD"]);
    forge::drive(&store, &home, &forge).await;

    let notes = format!("HEAD:{}", forge::path(goal.0, "notes.md"));
    assert_eq!(shown(&forge_folder, "album", &notes), b"the owner's notes");
    let data = format!("HEAD:{}", forge::path(goal.0, "out/data.csv"));
    assert_eq!(shown(&forge_folder, "album", &data), FILES[1].1);
    assert!(inbox_folder(&forge_folder, goal).is_empty());
    // The run's notes.md did not move: its row keeps the inbox commit, which holds its bytes.
    let placed = placed(&store, run).await;
    assert_eq!(
        (placed[0].1.as_str(), placed[0].2.as_str()),
        ("inbox", inbox.as_str())
    );
    readable(&store, &forge, goal, run).await;
}
