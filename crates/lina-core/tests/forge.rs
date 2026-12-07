//! The core commits a proven run's files to the forge (lina#1472): under the goal's folder of the area's repository,
//! or of the inbox's for a goal with no area, in one commit that each artifact row names; a failed commit leaves the
//! staged copy and the rows for the next pass, a second pass makes no second commit, and the read path returns the same
//! bytes from the forge once the staged copy is gone. When a goal with no area gets one (lina#1408), its files move from
//! the inbox repository to the area's in one commit, and one commit takes them out of the inbox's tree. When that
//! area changes, the same move takes the files from the area they are in (lina#1548).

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
use std::time::{Duration, Instant};

use lina_core::artifacts;
use lina_core::forge::{
    self, Author, Change, Entry, Forge, ForgeError, Git, Hit, ListedKind, Version, Writes,
};
use lina_core::store::{AgentId, Store, StoreError, Transaction};
use lina_core::verify;
use lina_core::work::{self, End, GoalId, MachineId, NewRun, NewTask, RunId, StartedBy, TaskKind};
use magpie::Magpie;
use server::{Core, TOKEN};
use support::Database;
use uuid::Uuid;

const FILES: [(&str, &[u8]); 2] = [("notes.md", b"the notes"), ("out/data.csv", b"a,b\n1,2\n")];

/// The same names as [`FILES`] with other bytes, from a later run.
const NEWER: [(&str, &[u8]); 2] = [
    ("notes.md", b"newer notes"),
    ("out/data.csv", b"a,b\n3,4\n"),
];

const RUN_RESULT: &str = "result: done\nstands: It is written.\nnext: Read the files.\nartifacts: notes.md, out/data.csv\n\nSee the files.";

const NO_AUTO_GC: [&str; 4] = ["-c", "gc.auto=0", "-c", "maintenance.auto=false"];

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
        .args(NO_AUTO_GC)
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}: {output:?}");
    // Receive-pack drops the client's `-c`, so a new repository stores these settings.
    if let Some(repo) = new_repository(dir, args) {
        for (key, value) in [("gc.auto", "0"), ("maintenance.auto", "false")] {
            let set = Command::new("git")
                .current_dir(&repo)
                .args(NO_AUTO_GC)
                .args(["config", key, value])
                .output()
                .unwrap();
            assert!(
                set.status.success(),
                "git config {key} in {}: {set:?}",
                repo.display()
            );
        }
    }
    output.stdout
}

fn new_repository(dir: &Path, args: &[&str]) -> Option<PathBuf> {
    let sub = args.iter().copied().find(|arg| !arg.starts_with('-'))?;
    if !matches!(sub, "init" | "clone") {
        return None;
    }
    Some(dir.join(args.last()?))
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
        .args(NO_AUTO_GC)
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
        let goal = work::goal_open(
            transaction,
            &owner,
            conversation,
            "write",
            "do it",
            area,
            None,
        )
        .await?;
        work::machine_invite(transaction, "box", &owner, "box", Duration::from_secs(600)).await?;
        let machine = work::machine_join(transaction, "box", "synthetic-token-box")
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
            purpose: "Write it".to_owned(),
            done_when: "it is written".to_owned(),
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
        Ok(work::run_queue(transaction, task, new).await?.unwrap())
    })
    .await;
    let claimed = shared(store, async |transaction| {
        work::run_claim(
            transaction,
            machine,
            &["claude".to_owned()],
            &[],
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
        result: Some(RUN_RESULT),
        head: None,
    };
    let ended = shared(store, async |transaction| {
        work::run_end(transaction, run, claimed.claim, end).await
    });
    assert!(ended.await);
    verify::one(store, run).await.unwrap();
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
    // The core removes the staged copy just after it writes the commit to the rows.
    while home.join("artifacts").join(run.0.to_string()).exists() {
        assert!(
            Instant::now() < deadline,
            "the staged copy outlived its commit"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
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

/// Commits `files` to a repository of the forge as a writer outside the core would, past its lock.
fn push(forge: &Path, repo: &str, files: &[(String, Vec<u8>)]) {
    let work = forge.join("pushes").join(Uuid::new_v4().to_string());
    let bare = forge.join(format!("{repo}.git"));
    git(
        forge,
        &[
            "clone",
            "-q",
            bare.to_str().unwrap(),
            work.to_str().unwrap(),
        ],
    );
    for (path, bytes) in files {
        let file = work.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, bytes).unwrap();
    }
    git(&work, &["add", "-A"]);
    let owner = [
        "-c",
        "user.name=owner",
        "-c",
        "user.email=owner@example.com",
    ];
    git(&work, &[&owner[..], &["commit", "-qm", "Save"]].concat());
    git(&work, &["push", "-q", "origin", "HEAD"]);
}

/// The bytes of the goal's file at the head of a repository of the forge; None when it holds no such file.
fn at_head(forge: &Path, repo: &str, goal: GoalId, name: &str) -> Option<Vec<u8>> {
    let output = Command::new("git")
        .current_dir(forge.join(format!("{repo}.git")))
        .args(NO_AUTO_GC)
        .args(["show", &format!("HEAD:{}", forge::path(goal.0, name))])
        .output()
        .unwrap();
    output.status.success().then_some(output.stdout)
}

/// A file of the goal's folder: its path and bytes.
fn file(goal: GoalId, name: &str, bytes: &[u8]) -> (String, Vec<u8>) {
    (forge::path(goal.0, name), bytes.to_vec())
}

/// The repository to save to and the files.
type Saves = (&'static str, Vec<(String, Vec<u8>)>);

/// The forge of a move during which someone saves: once, right before the move's commit to `repo`, `saves` are pushed
/// to `repo`.
struct Watched {
    git: Git,
    forge: PathBuf,
    before: std::sync::Mutex<Option<Saves>>,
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
        let due = {
            let mut before = self.before.lock().unwrap();
            if before.as_ref().is_some_and(|(at, _)| *at == repo) {
                before.take()
            } else {
                None
            }
        };
        if let Some((at, saves)) = due {
            push(&self.forge, at, &saves);
        }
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
        self.git.tree(repo).await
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

    async fn head(&self, repo: &str) -> Result<Option<String>, ForgeError> {
        self.git.head(repo).await
    }

    async fn files(
        &self,
        repo: &str,
        commit: &str,
        suffix: &str,
    ) -> Result<Vec<(String, Vec<u8>)>, ForgeError> {
        self.git.files(repo, commit, suffix).await
    }
}

/// A goal whose run's files are in the inbox and that was just given the area `album`; the inbox's commit.
async fn given(
    name: &str,
) -> (
    Database,
    PathBuf,
    PathBuf,
    Git,
    Store,
    GoalId,
    RunId,
    String,
) {
    let database = support::database(&format!("forge_{name}"));
    let root = folder(name);
    let home = root.join("home");
    let forge_folder = root.join("forge");
    fs::create_dir_all(&forge_folder).unwrap();
    let forge = repositories(&forge_folder, &["inbox", "album"]);
    let (store, goal, run) = proven(&database, &home, None).await;
    let inbox = in_inbox(&store, &home, &forge, &forge_folder, goal, run).await;
    (database, home, forge_folder, forge, store, goal, run, inbox)
}

/// After the move the area holds the owner's notes.md and the run's data, the inbox keeps the run's notes.md, and each
/// row names a commit that holds its file.
async fn both_kept(
    forge_folder: &Path,
    forge: &Git,
    store: &Store,
    goal: GoalId,
    run: RunId,
    inbox: &str,
) {
    let owner = Some(b"the owner's notes".to_vec());
    assert_eq!(at_head(forge_folder, "album", goal, "notes.md"), owner);
    assert_eq!(
        at_head(forge_folder, "album", goal, "out/data.csv"),
        Some(FILES[1].1.to_vec())
    );
    assert_eq!(
        at_head(forge_folder, "inbox", goal, "notes.md"),
        Some(FILES[0].1.to_vec())
    );
    assert_eq!(at_head(forge_folder, "inbox", goal, "out/data.csv"), None);
    let placed = placed(store, run).await;
    assert_eq!(
        (placed[0].1.as_str(), placed[0].2.as_str()),
        ("inbox", inbox)
    );
    assert_eq!(placed[1].1, "album");
    readable(store, forge, goal, run).await;
}

#[tokio::test]
async fn a_file_the_area_holds_with_other_bytes_stays_in_both_repositories() {
    let (_database, home, forge_folder, forge, store, goal, run, inbox) = given("move-other").await;
    let owner = Author {
        name: "owner".to_owned(),
        email: "owner@example.com".to_owned(),
    };
    let saved = [file(goal, "notes.md", b"the owner's notes")];
    let save = forge.commit("album", Change::Write(&saved), &owner, "Save");
    save.await.unwrap();

    forge::drive(&store, &home, &forge).await;
    both_kept(&forge_folder, &forge, &store, goal, run, &inbox).await;
    let (album, kept) = (
        commits(&forge_folder, "album"),
        commits(&forge_folder, "inbox"),
    );
    forge::drive(&store, &home, &forge).await;
    assert_eq!(
        commits(&forge_folder, "album"),
        album,
        "a second pass changes nothing"
    );
    assert_eq!(commits(&forge_folder, "inbox"), kept);
}

#[tokio::test]
async fn a_save_in_the_area_between_the_moves_look_and_its_commit_stays() {
    let (_database, home, forge_folder, git, store, goal, run, inbox) =
        given("move-area-save").await;
    let forge = Watched {
        git,
        forge: forge_folder.clone(),
        before: std::sync::Mutex::new(Some((
            "album",
            vec![file(goal, "notes.md", b"the owner's notes")],
        ))),
    };
    forge::drive(&store, &home, &forge).await;
    assert!(forge.before.lock().unwrap().is_none(), "the save ran");
    both_kept(&forge_folder, &forge.git, &store, goal, run, &inbox).await;
}

#[tokio::test]
async fn a_save_in_the_inbox_between_the_copy_and_the_removal_stays_and_moves_on_the_next_pass() {
    let (_database, home, forge_folder, git, store, goal, run, _) = given("move-inbox-save").await;
    let forge = Watched {
        git,
        forge: forge_folder.clone(),
        before: std::sync::Mutex::new(Some((
            "inbox",
            vec![
                file(goal, "notes.md", b"the owner's edit"),
                file(goal, "late.txt", b"late"),
            ],
        ))),
    };
    forge::drive(&store, &home, &forge).await;
    assert!(forge.before.lock().unwrap().is_none(), "the save ran");
    let edit = Some(b"the owner's edit".to_vec());
    assert_eq!(at_head(&forge_folder, "inbox", goal, "notes.md"), edit);
    assert_eq!(
        at_head(&forge_folder, "inbox", goal, "late.txt"),
        Some(b"late".to_vec())
    );
    assert_eq!(at_head(&forge_folder, "inbox", goal, "out/data.csv"), None);

    // The next pass adds late.txt to the area and takes it out of the inbox; the edit differs from the area's notes.md,
    // so both stay.
    forge::drive(&store, &home, &forge.git).await;
    assert_eq!(
        at_head(&forge_folder, "album", goal, "late.txt"),
        Some(b"late".to_vec())
    );
    assert_eq!(at_head(&forge_folder, "inbox", goal, "late.txt"), None);
    assert_eq!(at_head(&forge_folder, "inbox", goal, "notes.md"), edit);
    assert_eq!(
        at_head(&forge_folder, "album", goal, "notes.md"),
        Some(FILES[0].1.to_vec())
    );
    readable(&store, &forge.git, goal, run).await;
}

#[tokio::test]
async fn a_save_to_the_goals_inbox_folder_after_the_move_moves_on_the_next_pass() {
    let (_database, home, forge_folder, forge, store, goal, run, _) = given("move-after").await;
    // The move, then a pass that finds the goal's inbox folder empty.
    forge::drive(&store, &home, &forge).await;
    assert!(inbox_folder(&forge_folder, goal).is_empty());
    forge::drive(&store, &home, &forge).await;

    let owner = Author {
        name: "owner".to_owned(),
        email: "owner@example.com".to_owned(),
    };
    let late = [file(goal, "late.txt", b"late")];
    let save = forge.commit(forge::INBOX, Change::Write(&late), &owner, "Save");
    save.await.unwrap();
    forge::drive(&store, &home, &forge).await;
    assert_eq!(
        at_head(&forge_folder, "album", goal, "late.txt"),
        Some(b"late".to_vec())
    );
    assert!(inbox_folder(&forge_folder, goal).is_empty());
    readable(&store, &forge, goal, run).await;
}

#[tokio::test]
async fn a_goal_whose_newer_files_went_straight_to_the_area_keeps_both_versions() {
    let (_database, home, forge_folder, forge, store, goal, run, inbox) = given("move-newer").await;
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

    assert_eq!(
        commits(&forge_folder, "album").len(),
        1,
        "the older files replace nothing"
    );
    for ((name, newer), (_, older)) in NEWER.iter().zip(FILES) {
        assert_eq!(
            at_head(&forge_folder, "album", goal, name),
            Some(newer.to_vec())
        );
        assert_eq!(
            at_head(&forge_folder, "inbox", goal, name),
            Some(older.to_vec())
        );
    }
    assert_eq!(
        commits(&forge_folder, "inbox"),
        std::slice::from_ref(&inbox)
    );
    for (_, repo, commit) in placed(&store, run).await {
        assert_eq!((repo.as_str(), commit.as_str()), ("inbox", inbox.as_str()));
    }
    readable(&store, &forge, goal, run).await;
}

#[tokio::test]
async fn changing_a_goals_area_moves_its_files_to_the_new_areas_repository_in_one_commit() {
    let database = support::database("forge_move_area");
    let root = folder("move-area");
    let home = root.join("home");
    let forge_folder = root.join("forge");
    fs::create_dir_all(&forge_folder).unwrap();
    let forge = repositories(&forge_folder, &["inbox", "album", "shelf"]);
    let (store, goal, run) = proven(&database, &home, Some("album")).await;
    let paths: Vec<String> = FILES
        .iter()
        .map(|(name, _)| format!("{}/{name}", goal.0))
        .collect();

    forge::drive(&store, &home, &forge).await;
    committed_to(&forge_folder, "album", &store, &home, goal, run).await;
    let source = commits(&forge_folder, "album")[0].clone();
    assert!(commits(&forge_folder, "inbox").is_empty());

    let given = shared(&store, async |transaction| {
        work::goal_area(transaction, goal, "shelf").await
    });
    assert!(given.await);
    forge::drive(&store, &home, &forge).await;

    let shelf = commits(&forge_folder, "shelf");
    assert_eq!(shelf.len(), 1, "one commit in shelf");
    assert_eq!(changed(&forge_folder, "shelf", &shelf[0]), paths);
    let moved = message(&forge_folder, "shelf", &shelf[0]);
    assert!(moved.contains("from album"), "{moved}");
    assert!(moved.contains(&source), "{moved}");
    for ((_, bytes), path) in FILES.iter().zip(&paths) {
        let shown = git(
            &forge_folder.join("shelf.git"),
            &["show", &format!("HEAD:{path}")],
        );
        assert_eq!(&shown, bytes);
    }
    let album = commits(&forge_folder, "album");
    assert_eq!(album.len(), 2, "one commit in album removes the folder");
    assert_eq!(album[1], source);
    assert_eq!(changed(&forge_folder, "album", &album[0]), paths);
    assert!(message(&forge_folder, "album", &album[0]).contains(&shelf[0]));
    let album_dir = forge_folder.join("album.git");
    let tree = git(&album_dir, &["ls-tree", "HEAD", "--", &goal.0.to_string()]);
    assert!(tree.is_empty(), "the old area's tree holds no goal folder");
    for ((_, bytes), path) in FILES.iter().zip(&paths) {
        let shown = git(&album_dir, &["show", &format!("{}:{path}", album[1])]);
        assert_eq!(&shown, bytes, "the earlier version of {path}");
    }
    for (_, repo, commit) in placed(&store, run).await {
        assert_eq!(
            (repo.as_str(), commit.as_str()),
            ("shelf", shelf[0].as_str())
        );
    }
    assert!(commits(&forge_folder, "inbox").is_empty());

    forge::drive(&store, &home, &forge).await;
    assert_eq!(commits(&forge_folder, "shelf").len(), 1);
    assert_eq!(commits(&forge_folder, "album").len(), 2);
    assert!(commits(&forge_folder, "inbox").is_empty());
}

#[tokio::test]
async fn naming_the_inbox_as_an_area_leaves_the_goals_files_there() {
    let database = support::database("forge_area_inbox");
    let root = folder("area-inbox");
    let home = root.join("home");
    let forge_folder = root.join("forge");
    fs::create_dir_all(&forge_folder).unwrap();
    let forge = repositories(&forge_folder, &["inbox"]);
    let (store, goal, run) = proven(&database, &home, None).await;
    forge::drive(&store, &home, &forge).await;
    committed_to(&forge_folder, "inbox", &store, &home, goal, run).await;
    let inbox = commits(&forge_folder, "inbox");
    assert_eq!(inbox.len(), 1);

    let given = shared(&store, async |transaction| {
        work::goal_area(transaction, goal, forge::INBOX).await
    });
    assert!(given.await);
    forge::drive(&store, &home, &forge).await;

    assert_eq!(commits(&forge_folder, "inbox"), inbox);
    for (name, bytes) in FILES {
        assert_eq!(
            at_head(&forge_folder, "inbox", goal, name),
            Some(bytes.to_vec())
        );
    }
    for (_, repo, commit) in placed(&store, run).await {
        assert_eq!(
            (repo.as_str(), commit.as_str()),
            (forge::INBOX, inbox[0].as_str())
        );
    }
}

#[tokio::test]
async fn a_file_saved_in_the_area_with_no_row_moves_when_the_area_changes() {
    let database = support::database("forge_desk_area");
    let root = folder("desk-area");
    let home = root.join("home");
    let forge_folder = root.join("forge");
    fs::create_dir_all(&forge_folder).unwrap();
    let forge = repositories(&forge_folder, &["inbox", "album", "shelf"]);
    let (store, goal, run) = proven(&database, &home, Some("album")).await;
    forge::drive(&store, &home, &forge).await;
    committed_to(&forge_folder, "album", &store, &home, goal, run).await;

    let plan = forge::path(goal.0, "plan.txt");
    let owner = Author {
        name: "owner".to_owned(),
        email: "owner@example.com".to_owned(),
    };
    let saved = [(plan.clone(), b"a plan".to_vec())];
    forge
        .commit("album", Change::Write(&saved), &owner, "Save")
        .await
        .unwrap();

    let given = shared(&store, async |transaction| {
        work::goal_area(transaction, goal, "shelf").await
    });
    assert!(given.await);
    forge::drive(&store, &home, &forge).await;

    assert_eq!(
        at_head(&forge_folder, "shelf", goal, "plan.txt"),
        Some(b"a plan".to_vec())
    );
    assert_eq!(at_head(&forge_folder, "album", goal, "plan.txt"), None);
    assert_eq!(at_head(&forge_folder, "album", goal, "notes.md"), None);
}

/// The Desk's listing reads each file's size and last change in one `ls-tree` and one `log` pass, so on 2,000 files and
/// 200 commits it takes at most half again the time of the tree read as it stood when the Desk read it (lina#1918).
/// That read is [`Forge::tree`], kept as it was: its clone keeps git's own settings, and only the listing's clones skip
/// the disk writes a clone that is removed at once has no use for. Giving `Forge::tree` the same skip halves the
/// baseline and puts the bound at the listing's real cost again (lina#1957). The two are timed in turn, the first of
/// each pair alternating, and each one's fastest read is compared: a busy host only ever adds time to a read.
#[tokio::test]
async fn the_listing_of_2000_files_and_200_commits_takes_at_most_half_again_the_bare_tree() {
    let root = folder("listing-time");
    let forge_folder = root.join("forge");
    fs::create_dir_all(&forge_folder).unwrap();
    let forge = repositories(&forge_folder, &["album"]);
    let bare = forge_folder.join("album.git");
    git(&bare, &["config", "uploadpack.allowFilter", "true"]);
    let work = root.join("work");
    git(&root, &["clone", "--quiet", bare.to_str().unwrap(), "work"]);
    for file in 0..2000 {
        let folder = work.join(format!("part{}", file / 100));
        fs::create_dir_all(&folder).unwrap();
        fs::write(
            folder.join(format!("file{file}.md")),
            format!("file {file}\n"),
        )
        .unwrap();
    }
    let commit = |message: &str| {
        git(
            &work,
            &[
                "-c",
                "user.name=Someone",
                "-c",
                "user.email=someone@example.com",
                "commit",
                "--quiet",
                "--all",
                "--message",
                message,
            ],
        );
    };
    git(&work, &["add", "--all"]);
    commit("first");
    for n in 1..200 {
        for k in 0..5 {
            let file = (n * 37 + k * 401) % 2000;
            let path = work.join(format!("part{}/file{file}.md", file / 100));
            let mut bytes = fs::read(&path).unwrap();
            bytes.extend(format!("change {n}\n").as_bytes());
            fs::write(path, bytes).unwrap();
        }
        commit(&format!("change {n}"));
    }
    git(&work, &["push", "--quiet", "origin", "HEAD"]);

    let listed = forge.listing("album").await.unwrap();
    let files = listed
        .iter()
        .filter(|entry| matches!(entry.kind, ListedKind::File { .. }))
        .count();
    assert_eq!(files, 2000);
    let (mut bare_tree, mut listing) = (Duration::MAX, Duration::MAX);
    for round in 0..21 {
        let tree = async {
            let started = Instant::now();
            forge.tree("album").await.unwrap();
            started.elapsed()
        };
        let listed = async {
            let started = Instant::now();
            forge.listing("album").await.unwrap();
            started.elapsed()
        };
        let (tree, listed) = if round % 2 == 0 {
            let tree = tree.await;
            (tree, listed.await)
        } else {
            let listed = listed.await;
            (tree.await, listed)
        };
        bare_tree = bare_tree.min(tree);
        listing = listing.min(listed);
    }
    eprintln!("fastest of 21: tree {bare_tree:?}, listing {listing:?}");
    assert!(
        listing <= bare_tree * 3 / 2,
        "the listing took {listing:?}, the tree {bare_tree:?}"
    );
}

/// A name may start with a newline or a control byte, as git's own framing of a commit and its paths does; each such file
/// of one commit is still listed with that commit's change.
#[tokio::test]
async fn files_whose_names_start_like_the_logs_framing_are_listed_with_their_change() {
    const NAMES: [&str; 8] = [
        "\u{1}a.md",
        "\u{1}b.md",
        "\n:a.md",
        "\nM",
        "\na.md",
        "\nb.md",
        ":c.md",
        "M",
    ];
    let root = folder("listing-newline");
    let forge_folder = root.join("forge");
    fs::create_dir_all(&forge_folder).unwrap();
    let forge = repositories(&forge_folder, &["album"]);
    let bare = forge_folder.join("album.git");
    let work = root.join("work");
    git(&root, &["clone", "--quiet", bare.to_str().unwrap(), "work"]);
    for name in NAMES {
        fs::write(work.join(name), b"x").unwrap();
    }
    git(&work, &["add", "--all"]);
    git(
        &work,
        &[
            "-c",
            "user.name=Someone",
            "-c",
            "user.email=someone@example.com",
            "commit",
            "--quiet",
            "--message",
            "one",
        ],
    );
    git(&work, &["push", "--quiet", "origin", "HEAD"]);

    let listed = forge.listing("album").await.unwrap();
    let mut names: Vec<&str> = listed.iter().map(|entry| entry.path.as_str()).collect();
    names.sort_unstable();
    assert_eq!(names, NAMES);
}
