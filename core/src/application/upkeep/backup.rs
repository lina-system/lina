//! Backups the core starts by itself (docs/core/storage.md): when one is due, the run of `lina-core storage backup`,
//! and the one notice that says a backup failed or is overdue.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, SystemTime};

use chrono::{DateTime, NaiveDate, Utc};
use tokio::process::Command;
use uuid::Uuid;

use super::withdrawals;
use crate::goals::cards::{self, Backup};
use crate::settings::{self, BackupPlan};
use crate::store::{OwnerStore, Store, StoreError, Transaction};

/// How often the core looks whether a backup is due.
const LOOK_EVERY: Duration = Duration::from_secs(60);
/// The least time between two looks for a new withdrawal while the store changes.
const SETTLE: Duration = Duration::from_secs(1);
/// How long after a failed backup the next one starts.
pub const RETRY: chrono::Duration = chrono::Duration::hours(1);

/// Ends the name of an earlier set of a day while a newer one takes the day's name.
pub const REPLACED: &str = "replaced";
/// Starts each line of `lina-core storage backup`'s output that names what the store names and nothing holds.
pub const LOST: &str = "lost\t";
/// How many lost files a notice names.
const LOST_NAMED: usize = 5;

const START: &str =
    "INSERT INTO public.backup_runs (target, started_at) VALUES ($1, $2) RETURNING backup_id";
const END: &str =
    "UPDATE public.backup_runs SET finished_at = $2, failure = $3, lost = $4 WHERE backup_id = $1";
const LOST_BEFORE: &str = "SELECT lost FROM public.backup_runs
    WHERE backup_id < $1 AND finished_at IS NOT NULL AND failure IS NULL ORDER BY backup_id DESC LIMIT 1";
const HISTORY: &str = "SELECT
        (SELECT started_at FROM public.backup_runs WHERE target = $1 ORDER BY backup_id DESC LIMIT 1),
        (SELECT failure FROM public.backup_runs WHERE target = $1 ORDER BY backup_id DESC LIMIT 1),
        good.backup_id, good.started_at, installation.installation_id, installation.copy_id
    FROM public.installation LEFT JOIN LATERAL (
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
    installation: Uuid,
    copy: Uuid,
}

/// The folders named by a day in a backup folder, oldest first, each with whether its backup never finished. A set that
/// was to be replaced stands for its day while no other one does.
pub fn days(folder: &Path) -> io::Result<Vec<(NaiveDate, PathBuf, bool)>> {
    let mut found = Vec::new();
    for entry in fs::read_dir(folder)? {
        let path = entry?.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let (day, partial) = match name.split_once('.') {
            None => (name, false),
            Some((day, "partial")) => (day, true),
            Some((day, REPLACED)) if !folder.join(day).exists() => (day, false),
            Some(_) => continue,
        };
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
    // The failed backup reports it.
    if history(store, &plan).await?.closed(&plan).is_some() {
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
        return store
            .shared_quiet(async |tx| cards::settle_backup(tx, Backup::Fails).await)
            .await;
    };
    let mut past = history(store, &plan).await?;
    if past.due(&plan, now) {
        attempt(store, launch, &plan, &past, now).await?;
        past = history(store, &plan).await?;
    }
    if past.failure.is_none() && !past.overdue(&plan, now) {
        if past.good.is_some() {
            store
                .shared_quiet(async |tx| cards::settle_backup(tx, Backup::Fails).await)
                .await?;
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
    // An outage starts with the target or with the last good backup into it.
    let good = past.good.map_or(0, |(id, _)| id);
    let outage = format!("{}:{good}", plan.since.timestamp_micros());
    let opened = store
        .shared(async |tx| cards::open_backup(tx, Backup::Fails, &outage, &what, &why).await)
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
                installation: row.get(4),
                copy: row.get(5),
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

    /// Why the core must not write into the plan's folder by itself. A backup the person runs opens the folder again.
    fn closed(&self, plan: &BackupPlan) -> Option<&'static str> {
        if !plan.target.is_dir() {
            return Some("The folder is not there: is its disk mounted?");
        }
        match withdrawals::read(&plan.target) {
            // Every backup leaves the file, so this is the empty folder a disk is mounted on.
            Ok(None) if self.good.is_some() => {
                Some("The folder has none of the earlier backups: is its disk mounted?")
            }
            Ok(Some(kept)) if kept.installation == self.installation && kept.copy != self.copy => {
                Some(
                    "The folder has the backups of another copy of this server. Choose another folder, or if that \
                     copy is gone, run the backup by hand to go on in this one",
                )
            }
            // What cannot be read is the backup's to refuse.
            _ => None,
        }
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
    past: &History,
    now: DateTime<Utc>,
) -> Result<(), StoreError> {
    let (target, started) = (plan.target.to_string_lossy(), SystemTime::from(now));
    let id: i64 = store
        .shared_quiet(async |tx| Ok(tx.query_one(START, &[&target, &started]).await?.get(0)))
        .await?;
    let clock = tokio::time::Instant::now();
    let done = match past.closed(plan) {
        Some(why) => Err(why.to_owned()),
        None => launch.backup(plan).await,
    };
    let ended = started + clock.elapsed();
    let (lost, failure) = match done {
        Ok(lost) => (lost, None),
        Err(why) => (Vec::new(), Some(why)),
    };
    store
        .shared(async |tx| {
            tx.execute(END, &[&id, &ended, &failure, &lost]).await?;
            if failure.is_none() {
                tell_lost(tx, id, &lost).await?;
            }
            Ok(())
        })
        .await
}

/// Opens a notice when a good backup lacks files the one before it did not, and settles it once none is lost.
async fn tell_lost(tx: &Transaction<'_>, id: i64, lost: &[String]) -> Result<(), StoreError> {
    if lost.is_empty() {
        return cards::settle_backup(tx, Backup::Lost).await;
    }
    let before: Vec<String> = tx
        .query_opt(LOST_BEFORE, &[&id])
        .await?
        .map_or_else(Vec::new, |row| row.get(0));
    let new: Vec<_> = lost
        .iter()
        .filter(|line| !before.contains(line))
        .map(|line| line.replace('\t', " "))
        .collect();
    if new.is_empty() {
        return Ok(());
    }
    let more = new.len().saturating_sub(LOST_NAMED);
    let why = format!(
        "The store names them and nothing holds them: {}{}.",
        new[..new.len() - more].join("; "),
        if more == 0 {
            String::new()
        } else {
            format!(" and {more} more")
        }
    );
    let what = format!("Files are lost and not in the backup: {}", new.len());
    cards::open_backup(tx, Backup::Lost, &id.to_string(), &what, &why).await?;
    Ok(())
}

impl Launch {
    /// Runs `lina-core storage backup`, for one interval at most, so a stuck one is a failed one. Answers what the
    /// store names and nothing holds.
    async fn backup(&self, plan: &BackupPlan) -> Result<Vec<String>, String> {
        let Some(forge) = &self.forge else {
            return Err(
                "The core runs with no --forge, so it has no repositories to back up".into(),
            );
        };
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
            .stdout(Stdio::piped())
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
            return Ok(String::from_utf8_lossy(&out.stdout)
                .lines()
                .filter_map(|line| Some(line.strip_prefix(LOST)?.to_owned()))
                .collect());
        }
        let said = String::from_utf8_lossy(&out.stderr);
        let line = said.lines().last().unwrap_or("It stopped and said nothing");
        Err(line.strip_prefix("lina-core: ").unwrap_or(line).to_owned())
    }
}
