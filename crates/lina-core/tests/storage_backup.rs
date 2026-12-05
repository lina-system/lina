//! `lina-core storage backup` (lina#1595; docs/design/storage-by-address.md, "Backup and restore"), through the real
//! binary against a real store and a `file://` forge: what a day's folder holds, what is removed past its time, and
//! that a backup that failed leaves no day's folder.

mod support;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::SystemTime;

use chrono::{DateTime, Days, NaiveDate, Utc};
use lina_core::store::{AgentId, Store};
use lina_core::work::{self, GoalId};
use support::Database;
use uuid::Uuid;

/// A new empty folder of this test.
fn folder(name: &str) -> PathBuf {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_dir_all(&folder);
    fs::create_dir_all(&folder).unwrap();
    folder
}

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(dir)
        .args(args)
        .stdin(Stdio::null())
        .env("GIT_AUTHOR_NAME", "test")
        .env("GIT_AUTHOR_EMAIL", "test@localhost")
        .env("GIT_COMMITTER_NAME", "test")
        .env("GIT_COMMITTER_EMAIL", "test@localhost")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

/// A bare repository of the forge with one commit; the commit.
fn repository(forge: &Path, name: &str) -> String {
    let bare = format!("{name}.git");
    git(forge, &["init", "--quiet", "--bare", &bare]);
    let bare = forge.join(bare);
    // With nothing on stdin, the empty tree.
    let tree = git(&bare, &["mktree"]);
    let commit = git(&bare, &["commit-tree", &tree, "-m", name]);
    git(&bare, &["update-ref", "refs/heads/main", &commit]);
    commit
}

/// A goal in `area`, which makes the area's repository a Desk repository.
async fn goal_in(database: &Database, area: &str) {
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
                None,
            )
            .await
        })
        .await
        .unwrap();
}

/// `lina-core storage backup` of the database into `folder`, from the forge of the bare repositories in `forge`.
fn backup(database: &Database, folder: &Path, forge: &Path, more: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_lina-core"))
        .args(["storage", "backup"])
        .arg(folder)
        .arg("--forge")
        .arg(format!("file://{}/{{repo}}.git", forge.display()))
        .args(more)
        .env("LINA_STORE_OWNER_DSN", database.owner_dsn())
        .output()
        .unwrap()
}

fn today() -> NaiveDate {
    DateTime::<Utc>::from(SystemTime::now()).date_naive()
}

fn names(folder: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

#[tokio::test]
async fn a_backup_holds_the_dump_and_the_bundles_and_removes_what_is_past_its_time() {
    let database = support::database("storage_backup");
    goal_in(&database, "album").await;
    let forge = folder("storage_backup_forge");
    let album = repository(&forge, "album");
    let inbox = repository(&forge, "inbox");
    let backups = folder("storage_backup_folder");

    let ago = |days| (today() - Days::new(days)).to_string();
    let (too_old, month_old) = (ago(61), ago(31));
    let stray = format!("{}.partial", ago(1));
    for (day, files) in [
        (&too_old, &["album.bundle"][..]),
        (&month_old, &["db.dump", "brain.bundle", "album.bundle"][..]),
        (&stray, &["db.dump"][..]),
    ] {
        fs::create_dir(backups.join(day)).unwrap();
        for file in files {
            fs::write(backups.join(day).join(file), "old").unwrap();
        }
    }

    let output = backup(&database, &backups, &forge, &["--keep", "60"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let day = today().to_string();
    assert_eq!(names(&backups), [month_old.clone(), day.clone()]);
    assert_eq!(names(&backups.join(&month_old)), ["album.bundle"]);

    let day = backups.join(day);
    assert_eq!(names(&day), ["album.bundle", "db.dump", "inbox.bundle"]);
    let listed = Command::new("pg_restore")
        .arg("--list")
        .arg(day.join("db.dump"))
        .output()
        .unwrap();
    assert!(listed.status.success());
    assert!(String::from_utf8_lossy(&listed.stdout).contains("TABLE DATA work goals"));
    for (bundle, commit) in [("album.bundle", album), ("inbox.bundle", inbox)] {
        let heads = git(&day, &["bundle", "list-heads", bundle]);
        assert!(heads.contains(&format!("{commit} refs/heads/main")));
    }
}

#[tokio::test]
async fn a_backup_keeps_a_repository_after_the_last_goal_leaves_it() {
    let database = support::database("storage_backup_left");
    goal_in(&database, "album").await;
    let store = Store::connect(&database.app_dsn(), 1).await.unwrap();
    let changed = store
        .shared(async |transaction| {
            let id: Uuid = transaction
                .query_one("SELECT goal_id FROM work.goals", &[])
                .await?
                .get(0);
            work::goal_area(transaction, GoalId(id), "shelf").await
        })
        .await
        .unwrap();
    assert!(changed);
    let forge = folder("storage_backup_left_forge");
    let album = repository(&forge, "album");
    let shelf = repository(&forge, "shelf");
    repository(&forge, "inbox");
    let backups = folder("storage_backup_left_folder");

    let output = backup(&database, &backups, &forge, &["--keep", "60"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let day = backups.join(today().to_string());
    assert_eq!(
        names(&day),
        [
            "album.bundle".to_owned(),
            "db.dump".to_owned(),
            "inbox.bundle".to_owned(),
            "shelf.bundle".to_owned(),
        ]
    );
    for (bundle, commit) in [("album.bundle", album), ("shelf.bundle", shelf)] {
        let heads = git(&day, &["bundle", "list-heads", bundle]);
        assert!(heads.contains(&format!("{commit} refs/heads/main")));
    }
}

#[tokio::test]
async fn a_backup_that_cannot_reach_the_forge_says_so_and_leaves_no_days_folder() {
    let database = support::database("storage_backup_no_forge");
    let backups = folder("storage_backup_no_forge_folder");

    let output = backup(&database, &backups, &backups.join("nowhere"), &[]);

    assert_eq!(output.status.code(), Some(1));
    let said = String::from_utf8(output.stderr).unwrap();
    assert!(
        said.starts_with("lina-core: git clone of inbox failed: fatal:"),
        "{said}"
    );
    assert_eq!(said.lines().count(), 1, "{said}");
    assert_eq!(names(&backups), [format!("{}.partial", today())]);
}
