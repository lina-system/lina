//! Backups the core takes by itself: off on a new install, the recorded defaults, and one notice (lina#2225).

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc;
use std::time::Instant;

use chrono::{DateTime, Duration, Utc};
use lina_core::backup::{self, Disk, Launch};
use lina_core::settings;
use lina_core::store::{OwnerStore, Store};

use crate::magpie::Magpie;
use crate::server::{Core, TOKEN};
use crate::{cli_err, cli_ok, db_init, lina_cli, owner, read_json, store, support, tmp_dir};

fn schedule(db: &support::Database, args: &[&str]) -> std::process::Output {
    lina_cli(
        &[("LINA_STORE_DSN", &db.app_dsn())],
        &[&["storage", "schedule"], args].concat(),
    )
}

/// A program that records its arguments and does what `then` says, in place of `lina-core`.
pub(super) fn program(dir: &Path, then: &str) -> Launch {
    let path = dir.join("backup-program");
    fs::write(
        &path,
        format!(
            "#!/bin/sh\necho \"$@\" >> '{}/calls'\n{then}\n",
            dir.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    Launch {
        program: path,
        home: dir.to_owned(),
        forge: Some("file:///forge/{repo}.git".to_owned()),
        store_container: None,
        large_files: None,
    }
}

/// A good backup, which leaves the withdrawals in the folder.
const WORKS: &str = "touch \"$3/withdrawals.json\"";

pub(super) fn calls(dir: &Path) -> usize {
    fs::read_to_string(dir.join("calls")).map_or(0, |c| c.lines().count())
}

async fn notices(s: &Store) -> Vec<(String, String, String)> {
    raised(s, "backup:").await
}

pub(super) async fn raised(s: &Store, key: &str) -> Vec<(String, String, String)> {
    sh! { s, |tx| Ok(tx.query("SELECT what, why, state FROM goals.todos WHERE starts_with(once_key, $1) ORDER BY created_at", &[&key]).await?.iter().map(|r| (r.get(0), r.get(1), r.get(2))).collect()) }
}

struct Set {
    db: support::Database,
    s: Store,
    dir: PathBuf,
    target: PathBuf,
}

async fn set(name: &str) -> Set {
    let db = db_init(name, &["alpha"]);
    db.lina_core(&["person", "set", "--lina-agent", "alpha"]);
    let (s, dir) = (store(&db, 2).await, tmp_dir(name));
    let target = dir.join("target");
    fs::create_dir(&target).unwrap();
    Set { db, s, dir, target }
}

#[tokio::test]
async fn backups_are_off_until_a_target_is_set_and_then_daily_for_30_days() {
    let t = set("schedule_defaults").await;
    let target = t.target.to_str().unwrap();
    eq! { cli_ok(&schedule(&t.db, &[])), "backups are off\n" };
    let launch = program(&t.dir, "exit 0");
    let year: DateTime<Utc> = "2030-01-01T00:00:00Z".parse().unwrap();
    backup::pass(&t.s, &launch, &mut Disk::default(), year)
        .await
        .unwrap();
    eq! { (calls(&t.dir), notices(&t.s).await.len()), (0, 0) };

    eq! { cli_ok(&schedule(&t.db, &[target])), format!("backups go to {target} every day and are kept for 30 days\n") };
    let plan = t.s.shared(settings::backup).await.unwrap().unwrap();
    eq! { (plan.every, plan.keep_days), (Duration::days(1), 30) };
    backup::pass(&t.s, &launch, &mut Disk::default(), plan.since)
        .await
        .unwrap();
    eq! { fs::read_to_string(t.dir.join("calls")).unwrap(), format!("storage backup {target} --forge file:///forge/{{repo}}.git --keep 30\n") };

    eq! { cli_ok(&schedule(&t.db, &[target, "--every", "weekly", "--keep", "60"])), format!("backups go to {target} every 7 days and are kept for 60 days: the last 30 can be restored, older ones hold the Desk repositories only\n") };
    for wrong in [
        &["relative"][..],
        &[target, "--every", "hourly"],
        &[target, "--keep", "0"],
    ] {
        cli_err(&schedule(&t.db, wrong));
    }
    eq! { t.s.shared(settings::backup).await.unwrap().unwrap().keep_days, 60 };
    eq! { cli_ok(&schedule(&t.db, &["off"])), "backups are off\n" };
}

/// The arguments of a program are open to every local user, its environment is not.
#[tokio::test]
async fn a_scheduled_backup_gets_the_sign_in_of_the_forge_through_its_environment() {
    let t = set("schedule_sign_in").await;
    let target = t.target.to_str().unwrap();
    cli_ok(&schedule(&t.db, &[target]));
    let since = t.s.shared(settings::backup).await.unwrap().unwrap().since;
    let got = t.dir.join("sign-in");
    let mut launch = program(
        &t.dir,
        &format!(
            "printf %s \"$LINA_FORGE_SIGN_IN\" > '{}'\n{WORKS}",
            got.display()
        ),
    );
    launch.forge = Some("https://some%20one:synthetic%3A%25@git.example.com/{repo}.git".to_owned());
    backup::pass(&t.s, &launch, &mut Disk::default(), since)
        .await
        .unwrap();
    eq! { fs::read_to_string(t.dir.join("calls")).unwrap(), format!("storage backup {target} --forge https://git.example.com/{{repo}}.git --keep 30\n") };
    eq! { fs::read_to_string(got).unwrap(), "some one:synthetic:%" };
}

#[tokio::test]
async fn a_failing_backup_opens_one_notice_that_a_good_one_closes() {
    let t = set("schedule_failing").await;
    cli_ok(&schedule(&t.db, &[t.target.to_str().unwrap()]));
    let start = t.s.shared(settings::backup).await.unwrap().unwrap().since;
    let at = |minutes| start + Duration::minutes(minutes);

    let fails = program(
        &t.dir,
        "echo 'lina-core: pg_dump failed: no space left on device' >&2; exit 1",
    );
    // Tried at once, not again within the hour, then once an hour.
    for (minutes, tries) in [(0, 1), (59, 1), (60, 2), (120, 3)] {
        backup::pass(&t.s, &fails, &mut Disk::default(), at(minutes))
            .await
            .unwrap();
        eq! { calls(&t.dir), tries, "after {minutes} minutes" };
    }
    let said = notices(&t.s).await;
    eq! { said.len(), 1, "{said:?}" };
    ok! { said[0].0.contains(t.target.to_str().unwrap()) && said[0].1.contains("There is no good backup yet.") && said[0].1.contains("no space left on device") && said[0].2 == "open", "{said:?}" };

    let works = program(&t.dir, WORKS);
    backup::pass(&t.s, &works, &mut Disk::default(), at(180))
        .await
        .unwrap();
    eq! { notices(&t.s).await[0].2, "done" };
    // A new outage is a new notice, and it names the last good backup.
    let fails = program(&t.dir, "exit 1");
    backup::pass(
        &t.s,
        &fails,
        &mut Disk::default(),
        at(180) + Duration::days(1),
    )
    .await
    .unwrap();
    let said = notices(&t.s).await;
    ok! { said.len() == 2 && said[1].1.contains(&format!("The last good backup is from {}", at(180).format("%F %H:%M UTC"))), "{said:?}" };
}

#[tokio::test]
async fn a_backup_that_never_ended_is_overdue_after_two_intervals_and_opens_one_notice() {
    let t = set("schedule_overdue").await;
    cli_ok(&schedule(&t.db, &[t.target.to_str().unwrap()]));
    let start = t.s.shared(settings::backup).await.unwrap().unwrap().since;
    let works = program(&t.dir, WORKS);
    backup::pass(&t.s, &works, &mut Disk::default(), start)
        .await
        .unwrap();
    // A core that stopped during each later backup left rows with no end, the last one just now.
    let c = owner(&t.db).await;
    let late = start + Duration::days(2);
    for (shift, open) in [
        (Duration::seconds(-1), 0),
        (Duration::zero(), 1),
        (Duration::minutes(5), 1),
    ] {
        let now = late + shift;
        ex! { c, "INSERT INTO public.backup_runs (target, started_at) VALUES ($1, $2)", t.target.to_str().unwrap(), std::time::SystemTime::from(now) };
        backup::pass(&t.s, &works, &mut Disk::default(), now)
            .await
            .unwrap();
        eq! { notices(&t.s).await.len(), open, "{now}" };
    }
    eq! { calls(&t.dir), 1 };
    ok! { notices(&t.s).await[0].0.starts_with("Backups are overdue") };
}

#[tokio::test]
async fn a_target_that_fails_after_another_one_opens_its_own_notice() {
    let t = set("schedule_two_targets").await;
    let fails = program(&t.dir, "exit 1");
    let other = t.dir.join("other");
    fs::create_dir(&other).unwrap();
    // Each new target takes the place of the open notice about the one before, also when it had failed already.
    for (n, target) in [&t.target, &other, &t.target].into_iter().enumerate() {
        let target = target.to_str().unwrap();
        cli_ok(&schedule(&t.db, &[target]));
        let since = t.s.shared(settings::backup).await.unwrap().unwrap().since;
        backup::pass(
            &t.s,
            &fails,
            &mut Disk::default(),
            since + Duration::hours(2 * i64::try_from(n).unwrap()),
        )
        .await
        .unwrap();
        let said = notices(&t.s).await;
        let open: Vec<_> = said.iter().filter(|(.., state)| state == "open").collect();
        ok! { said.len() == n + 1 && open.len() == 1 && open[0].0.ends_with(target), "{said:?}" };
    }
}

#[tokio::test]
async fn a_good_backup_that_lacks_a_file_opens_one_notice_until_nothing_is_lost() {
    let t = set("schedule_lost").await;
    cli_ok(&schedule(&t.db, &[t.target.to_str().unwrap()]));
    let start = t.s.shared(settings::backup).await.unwrap().unwrap().since;
    let film = "printf 'lost\\tpointer\\ttalk\\tf11m\\n'";
    let both = format!("{film}; printf 'lost\\tpointer\\ttalk\\t50n9\\n'");
    let ten = "for n in 0 1 2 3 4 5 6 7 8 9; do printf 'lost\\tpointer\\ttalk\\tn%s\\n' $n; done";
    let many = format!("{both}; {ten}");
    for (day, prints, states, lost) in [
        (0, film, &["open"][..], 1),
        (1, film, &["open"], 1),
        (2, &both, &["done", "open"], 2),
        (3, &many, &["done", "done", "open"], 12),
        (4, "true", &["done", "done", "done"], 12),
    ] {
        let launch = program(&t.dir, &format!("{WORKS}; {prints}"));
        backup::pass(
            &t.s,
            &launch,
            &mut Disk::default(),
            start + Duration::days(day),
        )
        .await
        .unwrap();
        let said = raised(&t.s, "backup-lost:").await;
        let is: Vec<_> = said.iter().map(|(.., state)| state.as_str()).collect();
        eq! { is, states, "day {day}: {said:?}" };
        // The one open notice names every file that is still lost, also those an earlier notice told of.
        let (what, why, _) = said.last().unwrap();
        let names = ["f11m", "50n9"]
            .map(str::to_owned)
            .into_iter()
            .chain((0..10).map(|n| format!("n{n}")));
        for name in names.take(lost) {
            ok! { why.contains(&format!("pointer talk {name}")), "day {day}: {name}: {why}" };
        }
        ok! { what.ends_with(&format!(": {lost}")), "day {day}: {what}" };
    }
    eq! { notices(&t.s).await.len(), 0 };
}

#[tokio::test]
async fn an_empty_folder_where_the_backups_were_is_not_written_to() {
    let t = set("schedule_unmounted").await;
    cli_ok(&schedule(&t.db, &[t.target.to_str().unwrap()]));
    let start = t.s.shared(settings::backup).await.unwrap().unwrap().since;
    let works = program(&t.dir, WORKS);
    backup::pass(&t.s, &works, &mut Disk::default(), start)
        .await
        .unwrap();
    // The folder the disk was mounted on stays when the disk goes.
    let kept = t.target.join("withdrawals.json");
    fs::remove_file(&kept).unwrap();
    let owner = OwnerStore::connect(t.db.owner_dsn().parse().unwrap(), 1)
        .await
        .unwrap();
    backup::keep_withdrawals(&t.s, &owner, &t.dir, &mut Disk::default(), &mut None)
        .await
        .unwrap();
    backup::pass(
        &t.s,
        &works,
        &mut Disk::default(),
        start + Duration::days(1),
    )
    .await
    .unwrap();
    eq! { (calls(&t.dir), kept.exists()), (1, false) };
    let said = notices(&t.s).await;
    ok! { said.len() == 1 && said[0].1.contains("is its disk mounted?"), "{said:?}" };

    fs::write(&kept, "").unwrap();
    backup::pass(
        &t.s,
        &works,
        &mut Disk::default(),
        start + Duration::days(2),
    )
    .await
    .unwrap();
    eq! { (calls(&t.dir), notices(&t.s).await[0].2.as_str()), (2, "done") };
}

#[tokio::test]
async fn a_folder_that_never_answers_fails_the_backup_and_holds_up_neither_the_server_nor_its_stop()
{
    let t = set("schedule_hung").await;
    cli_ok(&schedule(&t.db, &[t.target.to_str().unwrap()]));
    // Nobody writes into the pipe, so opening it never returns, as on a disk that hangs.
    let pipe = t.target.join("withdrawals.json");
    ok! { Command::new("mkfifo").arg(&pipe).status().unwrap().success() };
    let magpie = Magpie::start(vec![]);
    let mut core = Core::start(&t.db, &magpie);
    let end = Instant::now() + std::time::Duration::from_secs(90);
    let said = loop {
        let said = notices(&t.s).await;
        if !said.is_empty() {
            break said;
        }
        ok! { Instant::now() < end, "no notice: {:?}", core.stderr() };
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    };
    ok! { said.len() == 1 && said[0].2 == "open" && said[0].1.contains("The folder does not answer"), "{said:?}" };
    let settings = core.agents.replace("/agents", "/settings");
    let answer = lina_core::http_client::new()
        .get(settings)
        .header("x-lina-token", TOKEN)
        .timeout(std::time::Duration::from_secs(30))
        .send()
        .await
        .unwrap();
    eq! { answer.status().as_u16(), 200 };
    core.terminate();
}

#[tokio::test(start_paused = true)]
async fn a_folder_that_hangs_is_not_asked_again_until_it_answers() {
    let (mut disk, folder) = (Disk::default(), Path::new("/hangs"));
    let (go, held) = mpsc::channel::<()>();
    ok! { disk.ask(folder, move || held.recv()).await.is_none() };
    // The work is dropped and not left to wait beside the first: its sender is gone without a word.
    for _ in 0..3 {
        let (ran, runs) = mpsc::channel();
        ok! { disk.ask(folder, move || ran.send(())).await.is_none() };
        ok! { runs.recv().is_err() };
    }

    tokio::time::resume();
    go.send(()).unwrap();
    let answers = async {
        while disk.ask(folder, || ()).await.is_none() {
            tokio::task::yield_now().await;
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(60), answers)
        .await
        .unwrap();
    // One folder that hangs does not close another.
    let (_go, held) = mpsc::channel::<()>();
    tokio::time::pause();
    ok! { disk.ask(folder, move || held.recv()).await.is_none() };
    tokio::time::resume();
    eq! { disk.ask(Path::new("/works"), || 1).await, Some(1) };
}

#[tokio::test]
async fn the_advice_of_the_open_notice_follows_the_cause_of_the_outage() {
    let t = set("schedule_advice").await;
    let (target, away) = (t.target.to_str().unwrap(), t.dir.join("away"));
    cli_ok(&schedule(&t.db, &[target]));
    // The folder is another copy's.
    let dsn = t.db.owner_dsn();
    let at = [
        ("LINA_STORE_OWNER_DSN", dsn.as_str()),
        ("LINA_HOME", t.dir.to_str().unwrap()),
    ];
    cli_ok(&lina_cli(&at, &["storage", "withdrawals", target]));
    let list = t.target.join("withdrawals.json");
    let mut kept = read_json(&list);
    kept["copy"] = uuid::Uuid::new_v4().to_string().into();
    fs::write(&list, kept.to_string()).unwrap();

    let (launch, mut disk) = (program(&t.dir, "exit 0"), Disk::default());
    let mut now = t.s.shared(settings::backup).await.unwrap().unwrap().since;
    let mut open = async || {
        backup::pass(&t.s, &launch, &mut disk, now).await.unwrap();
        now += backup::RETRY;
        let open: Vec<String> = sh! { &t.s, |tx| Ok(tx.query("SELECT recommend FROM goals.todos WHERE state = 'open' AND starts_with(once_key, 'backup:')", &[]).await?.iter().map(|r| r.get(0)).collect()) };
        let first = |text: &String| text.split_whitespace().next().unwrap().to_owned();
        open.iter().map(first).collect::<Vec<_>>()
    };
    eq! { open().await, ["Choose"] };
    fs::rename(&t.target, &away).unwrap();
    eq! { open().await, ["Check"] };
    fs::rename(&away, &t.target).unwrap();
    for _ in 0..2 {
        eq! { open().await, ["Choose"] };
    }
    // The person closed it, and nothing has changed since.
    let c = owner(&t.db).await;
    eq! { ex!(c, "UPDATE goals.todos SET state = 'done', ended_by = 'person' WHERE state = 'open'"), 1 };
    ok! { open().await.is_empty() };
    eq! { calls(&t.dir), 0 };
}

#[test]
fn the_lock_beside_the_withdrawals_is_open_to_its_owner_only() {
    let (db, folder) = (
        db_init("schedule_lock", &["alpha"]),
        tmp_dir("schedule_lock"),
    );
    let mut command = Command::new("sh");
    command
        .args(["-c", "umask 000; exec \"$@\"", "sh"])
        .args([env!("CARGO_BIN_EXE_lina-core"), "storage", "withdrawals"])
        .arg(&folder)
        .env("LINA_STORE_OWNER_DSN", db.owner_dsn())
        .env("HOME", &folder)
        .env_remove("LINA_HOME");
    // Without it nobody could tell which sign-ins were ended.
    let out = command.output().unwrap();
    ok! { !out.status.success(), "a list without LINA_HOME" };
    ok! { cli_err(&out).contains("LINA_HOME must be set") };
    cli_ok(&command.env("LINA_HOME", &folder).output().unwrap());
    let mode = |name: &str| {
        fs::metadata(folder.join(name))
            .unwrap()
            .permissions()
            .mode()
            & 0o777
    };
    eq! { (mode(".withdrawals.lock"), mode("withdrawals.json")), (0o600, 0o600) };
}

/// The core keeps the results of the backups it starts and opens a to-do of its own for a failure, so the command they
/// run stores no result and gives no second alert (lina#1589).
#[tokio::test]
async fn a_failed_backup_the_core_started_is_told_once() {
    let t = set("schedule_told_once").await;
    let c = owner(&t.db).await;
    cli_ok(&schedule(&t.db, &[t.target.to_str().unwrap()]));
    let since = t.s.shared(settings::backup).await.unwrap().unwrap().since;
    let command = format!(
        "LINA_STORE_OWNER_DSN='{}' exec '{}' \"$@\"",
        t.db.owner_dsn(),
        env!("CARGO_BIN_EXE_lina-core")
    );
    let told = async || -> (i64, i64) {
        (
            cnt!(c, "public.storage_results"),
            cnt!(c, "public.outgoing WHERE kind = 'risk'"),
        )
    };

    // No repository is behind the address the core was started with.
    let launch = program(&t.dir, &command);
    backup::pass(&t.s, &launch, &mut Disk::default(), since)
        .await
        .unwrap();
    let told_by_core = notices(&t.s).await;
    eq! { told_by_core.len(), 1 };
    let (what, why, state) = &told_by_core[0];
    assert!(what.starts_with("Backups fail:"), "{what}");
    assert!(why.contains("git clone of"), "{why}");
    eq! { state, "open" };
    eq! { told().await, (0, 0) };

    // The same command by hand has nobody else to tell of it.
    let status = Command::new(&launch.program)
        .args(["storage", "backup", t.target.to_str().unwrap()])
        .args(["--forge", launch.forge.as_deref().unwrap()])
        .env("LINA_HOME", &t.dir)
        .status()
        .unwrap();
    assert!(!status.success());
    eq! { told().await, (1, 1) };
}
