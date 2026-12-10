use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use std::time::SystemTime;

use chrono::{DateTime, Days, NaiveDate, Utc};
use lina_core::goals::{self, GoalId};
use lina_core::store::AgentId;
use uuid::Uuid;

use crate::{cli_ok, git_cfg, owner_cli, set_agents, store, support, tmp_dir};

fn git(dir: &Path, args: &[&str]) -> String {
    git_cfg(dir, &[], args)
}

fn repo(forge: &Path, name: &str) -> String {
    git(
        forge,
        &["init", "--quiet", "--bare", &format!("{name}.git")],
    );
    let bare = forge.join(format!("{name}.git"));
    let tree = git(&bare, &["mktree"]);
    let c = git(&bare, &["commit-tree", &tree, "-m", name]);
    git(&bare, &["update-ref", "refs/heads/main", &c]);
    c
}

async fn open_album(db: &support::Database) -> lina_core::store::Store {
    set_agents(db, &["alpha"]);
    let s = store(db, 2).await;
    let conv: Uuid = sc! { &s, "alpha", |tx| Ok(tx.query_one("INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt) VALUES (gen_random_uuid(), 'alpha', 'goal', 'You are alpha, a LINA agent.') RETURNING conversation_id", &[]).await?.get(0)) };
    let owner = AgentId::new("alpha");
    sh! { &s, |tx| goals::goal_open(tx, &owner, conv, "write", "do it", Some("album"), None).await };
    s
}

fn backup(db: &support::Database, folder: &Path, forge: &Path, more: &[&str]) -> Output {
    let url = format!("file://{}/{{repo}}.git", forge.display());
    let mut args = vec![
        "storage",
        "backup",
        folder.to_str().unwrap(),
        "--forge",
        &url,
    ];
    args.extend_from_slice(more);
    owner_cli(db, &args)
}

fn today() -> NaiveDate {
    DateTime::<Utc>::from(SystemTime::now()).date_naive()
}
fn names(d: &Path) -> Vec<String> {
    let mut ns: Vec<_> = fs::read_dir(d)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    ns.sort();
    ns
}
fn assert_bundles(day: &Path, bs: &[(&str, String)]) {
    for (b, c) in bs {
        assert!(git(day, &["bundle", "list-heads", b]).contains(&format!("{c} refs/heads/main")));
    }
}

#[tokio::test]
async fn a_backup_holds_the_dump_and_the_bundles_and_removes_what_is_past_its_time() {
    let db = support::database("storage_backup");
    open_album(&db).await;
    let (forge, backups) = (
        tmp_dir("storage_backup_forge"),
        tmp_dir("storage_backup_folder"),
    );
    let (album, inbox) = (repo(&forge, "album"), repo(&forge, "inbox"));
    let ago = |d| (today() - Days::new(d)).to_string();
    let (too_old, month_old, stray) = (ago(61), ago(31), format!("{}.partial", ago(1)));
    for (day, files) in [
        (&too_old, &["album.bundle"][..]),
        (&month_old, &["db.dump", "brain.bundle", "album.bundle"][..]),
        (&stray, &["db.dump"][..]),
    ] {
        fs::create_dir(backups.join(day)).unwrap();
        for f in files {
            fs::write(backups.join(day).join(f), "old").unwrap();
        }
    }
    cli_ok(&backup(&db, &backups, &forge, &["--keep", "60"]));
    let day = today().to_string();
    eq! { names(&backups), [month_old.clone(), day.clone()] };
    eq! { names(&backups.join(&month_old)), ["album.bundle"] };
    let day = backups.join(day);
    eq! { names(&day), ["album.bundle", "db.dump", "inbox.bundle"] };
    let listed = Command::new("pg_restore")
        .arg("--list")
        .arg(day.join("db.dump"))
        .output()
        .unwrap();
    assert!(
        listed.status.success()
            && String::from_utf8_lossy(&listed.stdout).contains("TABLE DATA goals goals")
    );
    assert_bundles(&day, &[("album.bundle", album), ("inbox.bundle", inbox)]);
}

#[tokio::test]
async fn a_backup_keeps_a_repository_after_the_last_goal_leaves_it() {
    let db = support::database("storage_backup_left");
    let s = open_album(&db).await;
    assert!(
        sh! { &s, |tx| { let id: Uuid = tx.query_one("SELECT goal_id FROM goals.goals", &[]).await?.get(0); goals::goal_area(tx, GoalId(id), "shelf").await } }
    );
    let (forge, backups) = (
        tmp_dir("storage_backup_left_forge"),
        tmp_dir("storage_backup_left_folder"),
    );
    let (album, shelf, _) = (
        repo(&forge, "album"),
        repo(&forge, "shelf"),
        repo(&forge, "inbox"),
    );
    cli_ok(&backup(&db, &backups, &forge, &["--keep", "60"]));
    let day = backups.join(today().to_string());
    eq! { names(&day), ["album.bundle", "db.dump", "inbox.bundle", "shelf.bundle"].map(str::to_owned) };
    assert_bundles(&day, &[("album.bundle", album), ("shelf.bundle", shelf)]);
}

#[tokio::test]
async fn a_backup_that_cannot_reach_the_forge_says_so_and_leaves_no_days_folder() {
    let db = support::database("storage_backup_no_forge");
    let backups = tmp_dir("storage_backup_no_forge_folder");
    let out = backup(&db, &backups, &backups.join("nowhere"), &[]);
    eq! { out.status.code(), Some(1) };
    let said = String::from_utf8(out.stderr).unwrap();
    assert!(
        said.starts_with("lina-core: git clone of inbox failed: fatal:")
            && said.lines().count() == 1,
        "{said}"
    );
    eq! { names(&backups), [format!("{}.partial", today())] };
}
