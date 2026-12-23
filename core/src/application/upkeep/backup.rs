//! Backups the core starts by itself (docs/core/storage.md): when one is due, the run of `lina-core storage backup`,
//! and the one notice that says a backup failed or is overdue.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, SystemTime};

use chrono::{DateTime, NaiveDate, Utc};
use tokio::process::Command;

use super::withdrawals;
use crate::goals::cards;
use crate::settings::{self, BackupPlan};
use crate::store::{OwnerStore, Store, StoreError};

/// How often the core looks whether a backup is due.
const LOOK_EVERY: Duration = Duration::from_secs(60);
/// The least time between two looks for a new withdrawal while the store changes.
const SETTLE: Duration = Duration::from_secs(1);
/// How long after a failed backup the next one starts.
pub const RETRY: chrono::Duration = chrono::Duration::hours(1);

const START: &str =
    "INSERT INTO public.backup_runs (target, started_at) VALUES ($1, $2) RETURNING backup_id";
const END: &str =
    "UPDATE public.backup_runs SET finished_at = $2, failure = $3 WHERE backup_id = $1";
const HISTORY: &str = "SELECT
        (SELECT started_at FROM public.backup_runs WHERE target = $1 ORDER BY backup_id DESC LIMIT 1),
        (SELECT failure FROM public.backup_runs WHERE target = $1 ORDER BY backup_id DESC LIMIT 1),
        good.backup_id, good.started_at
    FROM (SELECT 1) AS one LEFT JOIN LATERAL (
        SELECT backup_id, started_at FROM public.backup_runs
        WHERE target = $1 AND finished_at IS NOT NULL AND failure IS NULL
        ORDER BY backup_id DESC LIMIT 1) AS good ON true";

/// How this core runs a backup: its own program, with what `serve` was started with.
#[derive(Clone, Debug)]
pub struct Launch {
    pub program: PathBuf,
    pub home: PathBuf,
    pub forge: Option<String>,
    pub store_container: Option<String>,
    /// The external store's address and region, when large files are not kept in `home`.
    pub large_files: Option<(String, String)>,
}

struct History {
    last: Option<DateTime<Utc>>,
    failure: Option<String>,
    good: Option<(i64, DateTime<Utc>)>,
}

/// The folders named by a day in a backup folder, oldest first, each with whether its backup never finished.
pub fn days(folder: &Path) -> io::Result<Vec<(NaiveDate, PathBuf, bool)>> {
    let mut found = Vec::new();
    for entry in fs::read_dir(folder)? {
        let path = entry?.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let (day, partial) = name
            .strip_suffix(".partial")
            .map_or((name, false), |day| (day, true));
        if let Ok(date) = day.parse::<NaiveDate>()
            && date.to_string() == day
            && path.is_dir()
        {
            found.push((date, path, partial));
        }
    }
    found.sort();
    Ok(found)
}

/// The day of the oldest backup that still holds a database.
pub(super) fn oldest_dump(folder: &Path) -> io::Result<Option<NaiveDate>> {
    Ok(days(folder)?
        .into_iter()
        .find(|(_, path, _)| path.join("db.dump").is_file())
        .map(|(day, ..)| day))
}

/// Takes the backups that come due and keeps the withdrawals beside them, each at its own pace: a long backup never
/// holds up a withdrawal.
pub async fn run(store: Store, owner: OwnerStore, launch: Launch) {
    tokio::join!(backups(&store, &launch), withdrawals_kept(&store, &owner));
}

fn look_every() -> tokio::time::Interval {
    let mut every = tokio::time::interval(LOOK_EVERY);
    every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    every
}

async fn backups(store: &Store, launch: &Launch) {
    let mut every = look_every();
    loop {
        every.tick().await;
        if let Err(error) = pass(store, launch, DateTime::<Utc>::from(SystemTime::now())).await {
            crate::store::report(&error);
        }
    }
}

/// Looks when the store changes, and every minute for a change another program made or a folder that was away.
async fn withdrawals_kept(store: &Store, owner: &OwnerStore) {
    let (mut changed, mut kept, mut every) = (store.subscribe(), None, look_every());
    loop {
        tokio::select! {
            _ = every.tick() => {}
            woken = changed.changed() => {
                if woken.is_err() { return; }
                tokio::time::sleep(SETTLE).await;
                changed.mark_unchanged();
            }
        }
        if let Err(error) = keep_withdrawals(store, owner, &mut kept).await {
            eprintln!("lina-core: the backup folder's withdrawals are not up to date: {error}");
        }
    }
}

/// Writes the store's withdrawals beside the backups when there is one that `kept`, the last mark written, lacks.
pub async fn keep_withdrawals(
    store: &Store,
    owner: &OwnerStore,
    kept: &mut Option<(PathBuf, String)>,
) -> Result<(), withdrawals::Error> {
    let Some(plan) = store.shared_quiet(settings::backup).await? else {
        return Ok(());
    };
    // A disk that is not there is the failed backup's to report.
    if !plan.target.is_dir() {
        return Ok(());
    }
    let mut client = owner.client().await?;
    let tx = client.transaction().await?;
    let mark = (plan.target.clone(), withdrawals::mark(&tx).await?);
    tx.commit().await?;
    if kept.as_ref() != Some(&mark) {
        withdrawals::sync(&mut client, &plan.target).await?;
        *kept = Some(mark);
    }
    Ok(())
}

/// Starts the backup that is due at `now`, if one is, and opens or settles the notice.
pub async fn pass(store: &Store, launch: &Launch, now: DateTime<Utc>) -> Result<(), StoreError> {
    let Some(plan) = store.shared_quiet(settings::backup).await? else {
        return store.shared_quiet(cards::settle_backup).await;
    };
    let mut past = history(store, &plan).await?;
    if past.due(&plan, now) {
        attempt(store, launch, &plan, now).await?;
        past = history(store, &plan).await?;
    }
    if past.failure.is_none() && !past.overdue(&plan, now) {
        if past.good.is_some() {
            store.shared_quiet(cards::settle_backup).await?;
        }
        return Ok(());
    }
    let last_good = past.good.map_or_else(
        || "There is no good backup yet.".to_owned(),
        |(_, at)| {
            format!(
                "The last good backup is from {}.",
                at.format("%F %H:%M UTC")
            )
        },
    );
    let what = format!(
        "{} {}",
        if past.failure.is_some() {
            "Backups fail:"
        } else {
            "Backups are overdue:"
        },
        plan.target.display()
    );
    let cause = past
        .failure
        .as_deref()
        .unwrap_or("No backup finished in time");
    let why = format!("{last_good} {cause}. The core tries again every hour.");
    let outage = past.good.map_or(0, |(id, _)| id);
    let opened = store
        .shared(async |tx| cards::open_backup(tx, outage, &what, &why).await)
        .await?;
    if opened {
        eprintln!("lina-core: {what}: {why}");
    }
    Ok(())
}

async fn history(store: &Store, plan: &BackupPlan) -> Result<History, StoreError> {
    let target = plan.target.to_string_lossy();
    store
        .shared_quiet(async |tx| {
            let row = tx.query_one(HISTORY, &[&target]).await?;
            let at = |i| {
                row.get::<_, Option<SystemTime>>(i)
                    .map(DateTime::<Utc>::from)
            };
            Ok(History {
                last: at(0),
                failure: row.get(1),
                good: row.get::<_, Option<i64>>(2).zip(at(3)),
            })
        })
        .await
}

impl History {
    fn due(&self, plan: &BackupPlan, now: DateTime<Utc>) -> bool {
        self.last.is_none_or(|last| {
            let good = self.good.is_some_and(|(_, at)| at == last);
            let wait = if good { plan.every } else { RETRY };
            now >= last + wait
        })
    }

    fn overdue(&self, plan: &BackupPlan, now: DateTime<Utc>) -> bool {
        let since = self.good.map_or(plan.since, |(_, at)| at.max(plan.since));
        now >= since + plan.every * 2
    }
}

async fn attempt(
    store: &Store,
    launch: &Launch,
    plan: &BackupPlan,
    now: DateTime<Utc>,
) -> Result<(), StoreError> {
    let (target, started) = (plan.target.to_string_lossy(), SystemTime::from(now));
    let id: i64 = store
        .shared_quiet(async |tx| Ok(tx.query_one(START, &[&target, &started]).await?.get(0)))
        .await?;
    let clock = tokio::time::Instant::now();
    let failure = launch.backup(plan).await.err();
    let ended = started + clock.elapsed();
    store
        .shared_quiet(async |tx| Ok(tx.execute(END, &[&id, &ended, &failure]).await?))
        .await?;
    Ok(())
}

impl Launch {
    /// Runs `lina-core storage backup`, for one interval at most, so a stuck one is a failed one.
    async fn backup(&self, plan: &BackupPlan) -> Result<(), String> {
        let Some(forge) = &self.forge else {
            return Err(
                "The core runs with no --forge, so it has no repositories to back up".into(),
            );
        };
        if !plan.target.is_dir() {
            return Err("The folder is not there: is its disk mounted?".into());
        }
        let mut command = Command::new(&self.program);
        command.args(["storage", "backup"]).arg(&plan.target).args([
            "--forge",
            forge,
            "--keep",
            &plan.keep_days.to_string(),
        ]);
        if let Some(container) = &self.store_container {
            command.args(["--store-container", container]);
        }
        if let Some((address, region)) = &self.large_files {
            command.args(["--large-files", address, "--large-files-region", region]);
        }
        let child = command
            .env("LINA_HOME", &self.home)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .output();
        let limit = plan
            .every
            .to_std()
            .expect("a schedule is a whole number of days");
        let out = tokio::time::timeout(limit, child)
            .await
            .map_err(|_| "It did not finish before the next one was due".to_owned())?
            .map_err(|e| format!("{} did not start: {e}", self.program.display()))?;
        if out.status.success() {
            return Ok(());
        }
        let said = String::from_utf8_lossy(&out.stderr);
        let line = said.lines().last().unwrap_or("It stopped and said nothing");
        Err(line.strip_prefix("lina-core: ").unwrap_or(line).to_owned())
    }
}
