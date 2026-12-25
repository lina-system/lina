use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::SystemTime;

use chrono::{DateTime, Days, NaiveDate, Utc};
use lina_core::goals::{self, GoalId};
use lina_core::store::AgentId;
use uuid::Uuid;

use crate::git_host::guarded;
use crate::{
    cli_err, cli_ok, git_cfg, lina_cli, owner, owner_cli, set_agents, store, support, tmp_dir,
};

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
/// The finished set, by the day the backup gave it: the clock can be past midnight since.
fn made(backups: &Path) -> String {
    let mut sets = names(backups).into_iter();
    sets.rfind(|name| name.parse::<NaiveDate>().is_ok())
        .unwrap()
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
    let now = today();
    let ago = |d| (now - Days::new(d)).to_string();
    let (too_old, month_old, stray) = (ago(61), ago(31), format!("{}.partial", ago(1)));
    // Earlier sets of those days that were kept for what the later ones lack end with them.
    let (too_old_kept, month_old_kept) = (format!("{too_old}.1"), format!("{month_old}.1"));
    let whole = [
        "db.dump",
        "brain.bundle",
        "manifest.json",
        "files/env",
        "album.bundle",
    ];
    for (day, files) in [
        (&too_old, &["album.bundle"][..]),
        (&too_old_kept, &whole),
        (&month_old, &whole),
        (&month_old_kept, &whole),
        (&stray, &["db.dump"][..]),
    ] {
        fs::create_dir_all(backups.join(day).join("files")).unwrap();
        for f in files {
            fs::write(backups.join(day).join(f), "old").unwrap();
        }
    }
    cli_ok(&backup(&db, &backups, &forge, &["--keep", "60"]));
    let day = made(&backups);
    eq! { names(&backups), [month_old.clone(), month_old_kept.clone(), day.clone()] };
    eq! { names(&backups.join(&month_old)), ["album.bundle"] };
    eq! { names(&backups.join(&month_old_kept)), ["album.bundle"] };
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
    let day = backups.join(made(&backups));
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
    let left = names(&backups);
    let unfinished = |name: &str| {
        name.strip_suffix(".partial")
            .is_some_and(|day| day.parse::<NaiveDate>().is_ok())
    };
    ok! { left.len() == 1 && unfinished(&left[0]), "{left:?}" };
}

#[tokio::test]
async fn a_failed_backup_is_one_incident_until_a_good_one_and_stores_no_path() {
    let db = support::database("storage_backup_incident");
    set_agents(&db, &["alpha"]);
    db.lina_core(&["person", "set", "--lina-agent", "alpha"]);
    let c = owner(&db).await;
    let (forge, backups) = (
        tmp_dir("storage_backup_incident_forge"),
        tmp_dir("storage_backup_incident_folder"),
    );
    let open = async || -> Vec<bool> {
        rows! { c, "SELECT resolved_at IS NULL FROM public.outgoing WHERE kind = 'risk' ORDER BY created_at" }
    };
    let result = async || -> (String, Option<String>, bool) {
        let sql = "SELECT target, code, failing_since IS NOT NULL FROM public.storage_results WHERE operation = 'backup'";
        let row = c.query_one(sql, &[]).await.unwrap();
        (row.get(0), row.get(1), row.get(2))
    };

    for wrong in [["--record", "../usb"], ["--large-files", "nowhere"]] {
        let bad = cli_err(&backup(&db, &backups, &forge, &wrong));
        assert!(bad.contains("usage"), "{bad}");
    }
    eq! { cnt!(c, "public.storage_results"), 0 };

    for _ in 0..2 {
        cli_err(&backup(&db, &backups, &forge, &[]));
        eq! { result().await, ("main".into(), Some("bundle_failed".into()), true) };
        eq! { open().await, [true] };
    }
    let stored: String = q1! { c, "SELECT string_agg(r::text, '') || (SELECT string_agg(title || body, '') FROM public.outgoing) FROM public.storage_results r" };
    assert!(!stored.contains('/'), "{stored}");

    repo(&forge, "inbox");
    cli_ok(&backup(&db, &backups, &forge, &[]));
    eq! { result().await, ("main".into(), None, false) };
    eq! { open().await, [false] };

    fs::remove_dir_all(forge.join("inbox.git")).unwrap();
    cli_err(&backup(&db, &backups, &forge, &[]));
    eq! { open().await, [false, true] };
}

/// What a backup looks like to others each time it starts `pg_dump` or `git` and once it is complete. The listing needs GNU
/// find, and the ACL is Linux's own.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_backup_is_never_open_to_others_even_in_a_folder_that_is() {
    let db = support::database("storage_backup_private");
    let forge = tmp_dir("storage_backup_private_forge");
    repo(&forge, "inbox");
    let path = std::env::var("PATH").unwrap();
    for acl in [false, true] {
        let backups = tmp_dir(&format!("storage_backup_private_folder_{acl}"));
        let bin = tmp_dir(&format!("storage_backup_private_bin_{acl}"));
        fs::set_permissions(&backups, fs::Permissions::from_mode(0o777)).unwrap();
        if acl {
            // Version 2, then tag, rights and no id: the owner may do all, the group and others may read and enter.
            let mut default = 2_u32.to_le_bytes().to_vec();
            for (tag, rights) in [(1_u16, 7_u16), (4, 5), (0x20, 5)] {
                default.extend(tag.to_le_bytes());
                default.extend(rights.to_le_bytes());
                default.extend(u32::MAX.to_le_bytes());
            }
            let name = "system.posix_acl_default";
            rustix::fs::setxattr(&backups, name, &default, rustix::fs::XattrFlags::empty())
                .unwrap();
        }
        let seen = bin.join("seen");
        let list = format!(
            "find '{}' -mindepth 1 ! -type l -printf '%m %P\\n' >> '{}'",
            backups.display(),
            seen.display()
        );
        for tool in ["pg_dump", "git"] {
            let script = format!("#!/bin/sh\n{list}\nPATH='{path}' exec {tool} \"$@\"\n");
            fs::write(bin.join(tool), script).unwrap();
            fs::set_permissions(bin.join(tool), fs::Permissions::from_mode(0o755)).unwrap();
        }
        let out = Command::new("sh")
            .args(["-c", "umask 000; exec \"$@\"", "sh"])
            .args([env!("CARGO_BIN_EXE_lina-core"), "storage", "backup"])
            .arg(&backups)
            .arg("--forge")
            .arg(format!("file://{}/{{repo}}.git", forge.display()))
            .env("LINA_STORE_OWNER_DSN", db.owner_dsn())
            .env("PATH", format!("{}:{path}", bin.display()))
            // The person's git may share what it writes.
            .env("GIT_CONFIG_COUNT", "1")
            .env("GIT_CONFIG_KEY_0", "core.sharedRepository")
            .env("GIT_CONFIG_VALUE_0", "world")
            .output()
            .unwrap();
        cli_ok(&out);
        let last = Command::new("sh").args(["-c", &list]).status().unwrap();
        assert!(last.success());
        let seen = fs::read_to_string(seen).unwrap();
        let day = made(&backups);
        let entries: Vec<(u32, &str)> = seen
            .lines()
            .map(|l| l.split_once(' ').unwrap())
            .map(|(mode, name)| (u32::from_str_radix(mode, 8).unwrap(), name))
            .collect();
        for part in [
            format!("{day}.partial"),
            format!("{day}.partial/db.dump"),
            format!("{day}.partial/clones/inbox.git/HEAD"),
            format!("{day}/db.dump"),
            format!("{day}/inbox.bundle"),
        ] {
            assert!(
                entries.iter().any(|(_, name)| *name == part),
                "{part}: {seen}"
            );
        }
        // With the ACL, what git writes is closed by the day's folder and not by its own mode.
        let open: Vec<_> = entries
            .iter()
            .filter(|(mode, name)| {
                mode & 0o077 != 0 && (!acl || !name.contains('/') || name.ends_with("/db.dump"))
            })
            .collect();
        assert!(open.is_empty(), "acl {acl}: {open:?}");
    }
}

/// A `docker` that stands in for `docker exec --env PGPASSWORD <container> pg_dump ...`: it records its arguments and
/// runs this machine's `pg_dump` against the test store, as the container's own would over its socket.
fn fake_docker(dir: &Path, port: &str) {
    let log = dir.join("docker.args");
    let script = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\n[ \"$1 $2 $3\" = 'exec --env PGPASSWORD' ] && [ \"$5\" = pg_dump ] && [ -n \"$PGPASSWORD\" ] || exit 97\nshift 5\nexec pg_dump --host 127.0.0.1 --port {port} \"$@\"\n",
        log.display()
    );
    let path = dir.join("docker");
    fs::write(&path, script).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn port(dsn: &str) -> &str {
    dsn.split_whitespace()
        .find_map(|pair| pair.strip_prefix("port="))
        .unwrap()
}

#[tokio::test]
async fn a_backup_takes_the_dump_in_the_store_container_when_asked() {
    let db = support::database("storage_backup_container");
    open_album(&db).await;
    let (forge, backups, bin) = (
        tmp_dir("storage_backup_container_forge"),
        tmp_dir("storage_backup_container_folder"),
        tmp_dir("storage_backup_container_bin"),
    );
    repo(&forge, "album");
    repo(&forge, "inbox");
    let dsn = db.owner_dsn();
    fake_docker(&bin, port(&dsn));
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let url = format!("file://{}/{{repo}}.git", forge.display());
    cli_ok(&lina_cli(
        &[("LINA_STORE_OWNER_DSN", &dsn), ("PATH", &path)],
        &[
            "storage",
            "backup",
            backups.to_str().unwrap(),
            "--forge",
            &url,
            "--store-container",
            "lina-server-db-1",
        ],
    ));
    let args = fs::read_to_string(bin.join("docker.args")).unwrap();
    let args: Vec<&str> = args.lines().collect();
    eq! { args[..5], ["exec", "--env", "PGPASSWORD", "lina-server-db-1", "pg_dump"] };
    // The DSN's host and port are this machine's, not the container's.
    assert!(
        !args.contains(&"--host") && !args.contains(&"--port") && !args.contains(&"--file"),
        "{args:?}"
    );
    let day = backups.join(made(&backups));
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
}

#[tokio::test]
async fn a_backup_folder_the_command_makes_is_closed_to_others() {
    let db = support::database("storage_backup_new_folder");
    let backups = tmp_dir("storage_backup_new_folder").join("backups");
    let out = Command::new("sh")
        .args(["-c", "umask 000; exec \"$@\"", "sh"])
        .args([env!("CARGO_BIN_EXE_lina-core"), "storage", "backup"])
        .arg(&backups)
        .args(["--forge", "file:///nowhere/{repo}.git"])
        .env("LINA_STORE_OWNER_DSN", db.owner_dsn())
        .output()
        .unwrap();
    cli_err(&out);
    eq! { fs::metadata(&backups).unwrap().permissions().mode() & 0o777, 0o700 };
}

#[tokio::test]
async fn a_second_backup_is_refused_while_one_runs_and_the_first_keeps_its_dump() {
    use std::io::{Read as _, Write as _};
    let db = support::database("storage_backup_overlap");
    open_album(&db).await;
    let (forge, backups, bin) = (
        tmp_dir("storage_backup_overlap_forge"),
        tmp_dir("storage_backup_overlap_folder"),
        tmp_dir("storage_backup_overlap_bin"),
    );
    repo(&forge, "album");
    repo(&forge, "inbox");
    let dsn = db.owner_dsn();
    // The first run's dump says that it started, then waits until the test lets it go on.
    fake_docker(&bin, port(&dsn));
    fs::rename(bin.join("docker"), bin.join("dump")).unwrap();
    let script = format!(
        "#!/bin/sh\necho > '{0}/started'\nread -r _ < '{0}/go'\nexec '{0}/dump' \"$@\"\n",
        bin.display()
    );
    fs::write(bin.join("docker"), script).unwrap();
    fs::set_permissions(bin.join("docker"), fs::Permissions::from_mode(0o755)).unwrap();
    let [mut started, mut go] = ["started", "go"].map(|name| {
        let fifo = bin.join(name);
        assert!(
            Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success()
        );
        fs::File::options()
            .read(true)
            .write(true)
            .open(fifo)
            .unwrap()
    });
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let url = format!("file://{}/{{repo}}.git", forge.display());
    let folder = backups.to_str().unwrap().to_owned();
    let first = std::thread::spawn(move || {
        lina_cli(
            &[("LINA_STORE_OWNER_DSN", &dsn), ("PATH", &path)],
            &[
                "storage",
                "backup",
                &folder,
                "--forge",
                &url,
                "--store-container",
                "lina-server-db-1",
            ],
        )
    });
    let (tell, told) = std::sync::mpsc::channel();
    std::thread::spawn(move || tell.send(started.read(&mut [0]).unwrap()));
    told.recv_timeout(std::time::Duration::from_secs(60))
        .expect("the first backup reached its dump");

    let second = backup(&db, &backups, &forge, &[]);
    // The first still runs, so a refusal says nothing about the backup and stores no result.
    eq! { cnt!(owner(&db).await, "public.storage_results"), 0 };
    go.write_all(b"\n").unwrap();
    cli_ok(&first.join().unwrap());
    let day = backups.join(today().to_string());
    eq! { names(&day), ["album.bundle", "db.dump", "inbox.bundle"] };
    let said = cli_err(&second);
    eq! { said.trim_end(), format!("lina-core: another backup is running in {}", backups.display()) };
    // The lock ends with its run.
    cli_ok(&backup(&db, &backups, &forge, &[]));
    eq! { names(&backups), [today().to_string()] };
}

#[tokio::test]
async fn a_day_whose_replacement_was_cut_off_gets_its_earlier_backup_back() {
    let db = support::database("storage_backup_cut_off");
    let backups = tmp_dir("storage_backup_cut_off_folder");
    let (before, day) = ((today() - Days::new(1)).to_string(), today().to_string());
    for (name, holds) in [
        (format!("{before}.lina-replaced"), "earlier"),
        (format!("{day}.lina-replaced"), "earlier"),
        (day.clone(), "newer"),
        // A copy the person keeps is not the command's.
        (format!("{day}.old"), "the person's"),
    ] {
        fs::create_dir(backups.join(&name)).unwrap();
        fs::write(backups.join(name).join("db.dump"), holds).unwrap();
    }
    // Even a run that then fails leaves both days with a complete backup.
    cli_err(&backup(&db, &backups, &backups.join("nowhere"), &[]));
    eq! { names(&backups), [before.clone(), day.clone(), format!("{day}.old"), format!("{day}.partial")] };
    let dump = |day: &str| fs::read_to_string(backups.join(day).join("db.dump")).unwrap();
    eq! { dump(&before), "earlier" };
    eq! { dump(&day), "newer" };
    eq! { dump(&format!("{day}.old")), "the person's" };
}

#[tokio::test]
async fn the_new_backup_is_in_place_before_the_earlier_one_is_deleted() {
    let db = support::database("storage_backup_replace_order");
    open_album(&db).await;
    let (forge, backups) = (
        tmp_dir("storage_backup_replace_order_forge"),
        tmp_dir("storage_backup_replace_order_folder"),
    );
    repo(&forge, "album");
    repo(&forge, "inbox");
    let day = today().to_string();
    // The earlier backup holds a folder that cannot be emptied, so its deletion stops half way.
    let locked = backups.join(&day).join("locked");
    fs::create_dir_all(&locked).unwrap();
    fs::write(locked.join("file"), "earlier").unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).unwrap();
    let _ = backup(&db, &backups, &forge, &[]);
    let stored = "SELECT count(*) FROM public.storage_results WHERE good_at IS NOT NULL AND failing_since IS NULL";
    eq! { owner(&db).await.query_one(stored, &[]).await.unwrap().get::<_, i64>(0), 1, "the new set is whole" };
    for name in [day.clone(), format!("{day}.lina-replaced")] {
        let locked = backups.join(name).join("locked");
        if locked.exists() {
            fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
    eq! { names(&backups.join(&day)), ["album.bundle", "db.dump", "inbox.bundle"] };
    cli_ok(&backup(&db, &backups, &forge, &[]));
    eq! { names(&backups), [day] };
}

#[tokio::test]
async fn a_backup_with_no_pg_dump_here_says_to_name_the_store_container() {
    let db = support::database("storage_backup_no_pg_dump");
    let (forge, backups, bin) = (
        tmp_dir("storage_backup_no_pg_dump_forge"),
        tmp_dir("storage_backup_no_pg_dump_folder"),
        tmp_dir("storage_backup_no_pg_dump_bin"),
    );
    let url = format!("file://{}/{{repo}}.git", forge.display());
    let said = cli_err(&lina_cli(
        &[
            ("LINA_STORE_OWNER_DSN", &db.owner_dsn()),
            ("PATH", bin.to_str().unwrap()),
        ],
        &[
            "storage",
            "backup",
            backups.to_str().unwrap(),
            "--forge",
            &url,
        ],
    ));
    eq! { said.trim_end(), "lina-core: pg_dump is not on this machine: pass --store-container <the store's container> to take the dump there" };
}

/// What a backup from a Git host that asks for a sign-in needs.
struct Hosted {
    db: support::Database,
    forge: PathBuf,
    backups: PathBuf,
    heads: [(&'static str, String); 3],
    // Its goal names the area `album`.
    _store: lina_core::store::Store,
}

impl Hosted {
    async fn setup(name: &str) -> Self {
        let db = support::database(name);
        let store = open_album(&db).await;
        let forge = tmp_dir(&format!("{name}_forge"));
        let heads = [
            ("album.bundle", "album"),
            ("brain.bundle", "brain"),
            ("inbox.bundle", "inbox"),
        ];
        Self {
            heads: heads.map(|(bundle, name)| (bundle, repo(&forge, name))),
            backups: tmp_dir(&format!("{name}_folder")),
            db,
            forge,
            _store: store,
        }
    }

    fn backup(&self, address: &str, sign_in: &str) -> Output {
        let folder = self.backups.to_str().unwrap();
        lina_cli(
            &[
                ("LINA_STORE_OWNER_DSN", &self.db.owner_dsn()),
                ("LINA_FORGE_SIGN_IN", sign_in),
            ],
            &["storage", "backup", folder, "--forge", address],
        )
    }

    /// The files under the backup folder that hold `text`.
    fn on_disk(&self, text: &str) -> String {
        let found = Command::new("grep")
            .args(["-rlF", "--", text])
            .arg(&self.backups)
            .output()
            .unwrap();
        // 1 is none found, 2 a folder that could not be read.
        assert_ne!(found.status.code(), Some(2), "{found:?}");
        String::from_utf8(found.stdout).unwrap()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_backup_gives_git_the_address_of_the_forge_without_its_sign_in() {
    let h = Hosted::setup("storage_backup_address").await;
    let (host, guard) = guarded(&h.forge).await;
    let address = format!("http://{}@{host}", guard.encoded());
    let out = h.backup(&address, "");
    cli_ok(&out);
    assert_bundles(&h.backups.join(made(&h.backups)), &h.heads);
    ok! { guard.signed_in() > 0 };
    // The person's own command shows what they wrote into it.
    let by_git = |line: &String| !line.contains(" --forge ");
    let showed: Vec<_> = guard.showed().into_iter().filter(by_git).collect();
    assert_eq!(showed, [""; 0]);
    let said = String::from_utf8(out.stderr).unwrap();
    ok! { said.contains("LINA_FORGE_SIGN_IN") && !said.contains(&guard.mark), "{said}" };
    eq! { h.on_disk(&guard.mark), "" };
}

#[tokio::test(flavor = "multi_thread")]
async fn a_backup_that_was_cut_off_leaves_no_sign_in_in_its_folder() {
    let h = Hosted::setup("storage_backup_unfinished").await;
    let (host, guard) = guarded(&h.forge).await;
    // The area comes first, so its clone is there when the inbox fails.
    fs::remove_dir_all(h.forge.join("inbox.git")).unwrap();
    let said = cli_err(&h.backup(&format!("http://{}@{host}", guard.encoded()), ""));
    ok! { said.contains("git clone of inbox failed") && !said.contains(&guard.mark), "{said}" };
    let left = h.backups.join(&names(&h.backups)[0]);
    ok! { left.join("clones/album.git/config").is_file() };
    eq! { h.on_disk(&guard.mark), "" };
}

/// Some hosts take a token as the user name, so a name alone can be the secret.
#[tokio::test(flavor = "multi_thread")]
async fn a_backup_repeats_no_token_that_stands_alone_in_the_address() {
    let h = Hosted::setup("storage_backup_token").await;
    let (host, guard) = guarded(&h.forge).await;
    let said = cli_err(&h.backup(&format!("http://{}@{host}", guard.mark), ""));
    ok! { said.contains("LINA_FORGE_SIGN_IN") && !said.contains(&guard.mark), "{said}" };
    eq! { h.on_disk(&guard.mark), "" };
}

#[tokio::test(flavor = "multi_thread")]
async fn a_backup_takes_the_sign_in_from_its_environment_and_shows_it_nowhere() {
    let h = Hosted::setup("storage_backup_sign_in").await;
    let (host, guard) = guarded(&h.forge).await;
    let address = format!("http://{host}");
    let refused = cli_err(&h.backup(&address, &format!("some one:{}", guard.mark)));
    eq! { guard.signed_in(), 0 };
    let out = h.backup(&address, &guard.sign_in());
    cli_ok(&out);
    assert_bundles(&h.backups.join(made(&h.backups)), &h.heads);
    assert_eq!(guard.showed(), [""; 0]);
    let said = refused + &String::from_utf8(out.stderr).unwrap();
    ok! { !said.contains(&guard.mark), "{said}" };
    eq! { h.on_disk(&guard.mark), "" };
    // A folder of this machine takes no sign-in, so one that is set for another address does not stop it.
    let here = format!("file://{}/{{repo}}.git", h.forge.display());
    cli_ok(&h.backup(&here, &guard.sign_in()));
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn an_upgrade_backup_does_not_open_or_close_manual_backup_alerts() {
    fn db_name(dsn: &str) -> &str {
        dsn.split_whitespace()
            .find_map(|pair| pair.strip_prefix("dbname="))
            .unwrap()
    }

    fn write_exec(path: &Path, body: &str) {
        fs::write(path, body).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn make_candidate(dir: &Path) {
        let arch = match std::env::consts::ARCH {
            "x86_64" => "x86_64",
            "aarch64" => "arm64",
            other => panic!("unsupported arch for install.sh test: {other}"),
        };
        let folder_name = format!("lina-server-0.1.0-alpha.2-linux-{arch}");
        let pkg = dir.join("pkg").join(&folder_name);
        fs::create_dir_all(&pkg).unwrap();
        write_exec(&pkg.join("install.sh"), "#!/usr/bin/env bash\nexit 0\n");
        write_exec(
            &pkg.join("lina-core"),
            "#!/usr/bin/env bash\n[ \"$1\" = \"--version\" ] && echo 'lina-core 0.1.0-alpha.2'\n",
        );
        let archive = format!("{folder_name}.tar.gz");
        let tar = Command::new("tar")
            .args(["-czf", dir.join(&archive).to_str().unwrap(), "-C"])
            .arg(dir.join("pkg"))
            .arg(&folder_name)
            .status()
            .unwrap();
        assert!(tar.success());
        let sum = Command::new("sha256sum")
            .arg(&archive)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(sum.status.success());
        fs::write(dir.join("SHA256SUMS"), sum.stdout).unwrap();
    }

    fn setup_install(
        label: &str,
        db: &support::Database,
        refuse_record: bool,
    ) -> (PathBuf, PathBuf, PathBuf) {
        let home = tmp_dir(&format!("install_home_{label}"));
        let root = home.join("lina-server");
        let bin = tmp_dir(&format!("install_bin_{label}"));
        fs::create_dir_all(root.join("repos")).unwrap();
        fs::create_dir_all(root.join("store")).unwrap();
        fs::write(root.join("store/compose.yaml"), "services: {}\n").unwrap();
        fs::write(root.join("install.sh"), "#!/usr/bin/env bash\nexit 0\n").unwrap();
        fs::write(
            root.join("env"),
            format!(
                "LINA_HOME={}\nLINA_STORE_OWNER_DSN={}\nLINA_STORE_DSN={}\n",
                root.display(),
                db.owner_dsn(),
                db.app_dsn()
            ),
        )
        .unwrap();
        let record_guard = if refuse_record {
            r#"for arg in "$@"; do
    if [ "$arg" = "--record" ]; then
        echo "usage: lina-core storage backup <folder> --forge <url>" >&2
        exit 2
    fi
done
"#
        } else {
            ""
        };
        write_exec(
            &root.join("lina-core"),
            &format!(
                "#!/usr/bin/env bash\nif [ \"${{1:-}}\" = \"--version\" ]; then\n    echo 'lina-core 0.1.0-alpha.1'\n    exit 0\nfi\n{record_guard}exec '{}' \"$@\"\n",
                env!("CARGO_BIN_EXE_lina-core")
            ),
        );
        let owner_dsn = db.owner_dsn();
        let pg_port = port(&owner_dsn);
        let dbname = db_name(&owner_dsn);
        let real_pg_dump = String::from_utf8(
            Command::new("sh")
                .args(["-c", "command -v pg_dump"])
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap()
        .trim()
        .to_owned();
        let real_pg_restore = String::from_utf8(
            Command::new("sh")
                .args(["-c", "command -v pg_restore"])
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap()
        .trim()
        .to_owned();
        let real_psql = String::from_utf8(
            Command::new("sh")
                .args(["-c", "command -v psql"])
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap()
        .trim()
        .to_owned();
        write_exec(
            &bin.join("docker"),
            &format!(
                r#"#!/usr/bin/env bash
case "${{1:-}} ${{2:-}}" in
    "info " | "compose version" | "volume inspect")
        exit 0
        ;;
    "compose --env-file")
        if [[ " $* " == *" ps -q db"* ]]; then
            echo fake-db
            exit 0
        fi
        ;;
    "inspect -f")
        if [[ "$3" == *State.Status* ]]; then
            echo "running healthy"
        else
            echo "/lina-server-db-1"
        fi
        exit 0
        ;;
    "exec --env")
        if [ "${{5:-}}" = "pg_dump" ]; then
            if [ "${{FAIL_DUMP:-0}}" = "1" ]; then
                echo "pg_dump: error: No space left on device" >&2
                exit 1
            fi
            shift 5
            exec '{real_pg_dump}' --host 127.0.0.1 --port {pg_port} "$@"
        fi
        ;;
    "exec -i")
        shift 4
        exec '{real_pg_restore}' "$@"
        ;;
    "exec lina-server-db-1")
        if [ "${{3:-}}" = "psql" ]; then
            query=${{@: -1}}
            PGPASSWORD=owner exec '{real_psql}' --host 127.0.0.1 --port {pg_port} -U lina -d '{dbname}' -Atc "$query"
            exit $?
        fi
        ;;
esac
echo "unexpected docker call: $*" >&2
exit 97
"#,
            ),
        );
        write_exec(
            &bin.join("systemctl"),
            r#"#!/usr/bin/env bash
case "$*" in
    "--user show-environment")
        exit 0
        ;;
    "--user is-active lina-server")
        echo inactive
        exit 3
        ;;
esac
echo "unexpected systemctl call: $*" >&2
exit 98
"#,
        );
        (home, root, bin)
    }

    fn run_install(home: &Path, bin: &Path, candidate: &Path, fail_dump: bool) -> Output {
        use std::io::Write as _;
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../deploy/server/install.sh");
        let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
        let mut cmd = Command::new("bash");
        cmd.args(["-s", "--", "--from"])
            .arg(candidate)
            .env("HOME", home)
            .env("PATH", path)
            .env("FAIL_DUMP", if fail_dump { "1" } else { "0" })
            .env_remove("LINA_BACKUP_BY_CORE")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let mut child = cmd.spawn().unwrap();
        let bytes = fs::read(&script).unwrap();
        child.stdin.take().unwrap().write_all(&bytes).unwrap();
        child.wait_with_output().unwrap()
    }

    fn find_dump(root: &Path) -> Option<PathBuf> {
        let backups = fs::read_dir(root.join("backups")).ok()?;
        for entry in backups.flatten() {
            let name = entry.file_name();
            if !name.to_string_lossy().contains("-from-0.1.0-alpha.1") {
                continue;
            }
            for inner in fs::read_dir(entry.path()).ok()?.flatten() {
                let dump = inner.path().join("db.dump");
                if dump.is_file() {
                    return Some(inner.path());
                }
            }
        }
        None
    }

    let candidate = tmp_dir("install_candidate_2840");
    make_candidate(&candidate);

    // 1. A good upgrade backup leaves an open alert for a failed manual backup open.
    {
        let db = support::database("storage_backup_upgrade_keeps_alert");
        set_agents(&db, &["alpha"]);
        db.lina_core(&["person", "set", "--lina-agent", "alpha"]);
        let (home, root, bin) = setup_install("good", &db, false);
        let manual_folder = tmp_dir("storage_backup_upgrade_manual");
        let missing_forge = tmp_dir("storage_backup_upgrade_missing_forge");
        cli_err(&backup(&db, &manual_folder, &missing_forge, &[]));
        let c = owner(&db).await;
        let open_before: Vec<bool> =
            rows! { c, "SELECT resolved_at IS NULL FROM public.outgoing WHERE kind = 'risk'" };
        eq! { open_before, [true] };
        let failing_before: bool = q1! { c, "SELECT failing_since IS NOT NULL FROM public.storage_results WHERE operation = 'backup' AND target = 'main'" };
        ok! { failing_before };

        repo(&root.join("repos"), "inbox");
        let out = run_install(&home, &bin, &candidate, false);
        cli_ok(&out);
        let day = find_dump(&root).expect("upgrade backup created");
        ok! { day.join("inbox.bundle").is_file() };
        let open_after: Vec<bool> =
            rows! { c, "SELECT resolved_at IS NULL FROM public.outgoing WHERE kind = 'risk'" };
        eq! { open_after, [true], "a good upgrade backup must leave the manual backup alert open" };
        let failing_after: bool = q1! { c, "SELECT failing_since IS NOT NULL FROM public.storage_results WHERE operation = 'backup' AND target = 'main'" };
        ok! { failing_after, "a good upgrade backup must not clear the manual backup failure" };
    }

    // 2. A failed upgrade backup opens no alert and still says what failed and that nothing was upgraded.
    {
        let db = support::database("storage_backup_upgrade_no_alert");
        set_agents(&db, &["alpha"]);
        db.lina_core(&["person", "set", "--lina-agent", "alpha"]);
        let (home, root, bin) = setup_install("fail", &db, false);
        repo(&root.join("repos"), "inbox");
        let out = run_install(&home, &bin, &candidate, true);
        let err = cli_err(&out);
        ok! { err.contains("No space left on device"), "{err}" };
        ok! { err.contains("the backup failed, so nothing was upgraded"), "{err}" };
        let c = owner(&db).await;
        eq! { cnt!(c, "public.storage_results"), 0, "a failed upgrade backup must store no result" };
        let alerts: i64 = q1! { c, "SELECT count(*) FROM public.outgoing WHERE kind = 'risk'" };
        eq! { alerts, 0, "a failed upgrade backup must open no alert" };
    }

    // 3. An installed release that does not know --record still takes its backup.
    {
        let db = support::database("storage_backup_upgrade_old_release");
        let (home, root, bin) = setup_install("old", &db, true);
        repo(&root.join("repos"), "inbox");
        let out = run_install(&home, &bin, &candidate, false);
        cli_ok(&out);
        let day = find_dump(&root).expect("upgrade backup created by older release");
        ok! { day.join("inbox.bundle").is_file() };
    }
}
