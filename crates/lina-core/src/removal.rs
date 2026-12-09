//! The daily removal pass (docs/design/storage-by-address.md, "Objects of a run that is never verified"): it removes
//! from the large-file store's buckets and from staging what nothing names, once it has been so for [`UNNAMED_FOR`],
//! and the scratch folders [`SCRATCH_FOR`] after their last write. The core cannot put back what it removed, so a
//! bucket or staging loses nothing on a day the pass could not read everything that might name it.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::Path;
use std::time::{Duration, SystemTime};

use uuid::Uuid;

use crate::forge::{self, Git};
use crate::large_files::{Bucket, LargeFiles, Sha256};
use crate::store::Store;
use crate::work;

/// How long something nothing names stays.
pub const UNNAMED_FOR: Duration = Duration::from_secs(7 * 24 * 3600);
/// How long a scratch folder stays after its last write.
pub const SCRATCH_FOR: Duration = Duration::from_secs(30 * 24 * 3600);
/// How often the pass runs.
pub const EVERY: Duration = Duration::from_secs(24 * 3600);

/// The folders of the home that are scratch, each entry removed [`SCRATCH_FOR`] after its last write.
const SCRATCH: [&str; 2] = ["tool-results", "scratch"];

/// The large files of runs whose rows have no commit: by sha256, whether a run that is not rejected or cancelled names
/// it, and when the last run that names it reached its state.
const ROWS: &str = "SELECT a.sha256, bool_or(r.state NOT IN ('rejected', 'cancelled')),
        extract(epoch FROM max(r.state_at))::bigint
    FROM work.artifacts a JOIN work.runs r USING (run_id)
    WHERE a.large AND a.commit IS NULL
    GROUP BY a.sha256";

/// Status of each staged run folder `$1`: its run state and timestamp if known in `work.runs`, plus whether any
/// uncommitted artifact row still points at staging.
const STAGED_RUNS: &str = "SELECT u.run_id, r.state, extract(epoch FROM r.state_at)::bigint,
        EXISTS (SELECT 1 FROM work.artifacts a WHERE a.run_id = u.run_id AND a.commit IS NULL)
    FROM unnest($1::uuid[]) AS u(run_id)
    LEFT JOIN work.runs r USING (run_id)";

#[derive(Debug, Clone, PartialEq, Eq)]
struct StagedRun {
    state: String,
    state_at: i64,
    has_uncommitted: bool,
}

/// What the rows name in the first bucket.
#[derive(Default)]
struct Rows {
    live: HashSet<Sha256>,
    /// When the last run that named an object was rejected or cancelled, for an object no live run names.
    ended: HashMap<Sha256, i64>,
}

/// The pointers of the forge, by bucket. A bucket's read is its error when any repository of it could not be read in
/// full; the brain's is None when the forge has no `brain` repository.
struct Named {
    files: Result<HashSet<Sha256>, String>,
    brain: Result<Option<HashSet<Sha256>>, String>,
}

/// Runs [`pass`] at once and then every [`EVERY`], with the clock of the day.
pub async fn daily(
    store: &Store,
    home: &Path,
    forge: Option<&Git>,
    large_files: Option<&LargeFiles>,
) {
    loop {
        pass(store, home, forge, large_files, unix(SystemTime::now())).await;
        tokio::time::sleep(EVERY).await;
    }
}

/// One pass at `now` (Unix epoch seconds). With no forge nothing is committed, so the buckets and staging are left
/// alone; the scratch folders are swept either way.
pub async fn pass(
    store: &Store,
    home: &Path,
    forge: Option<&Git>,
    large_files: Option<&LargeFiles>,
    now: i64,
) {
    sweep_scratch(home, now).await;
    let Some(forge) = forge else {
        return;
    };
    // Reset pins and snapshot uncommitted artifact rows BEFORE reading the forge so a concurrent `forge::drive`
    // commit or `using()` reuse cannot slip between the two reads.
    let rows_res = match large_files {
        Some(large_files) => {
            large_files.begin_gc().await;
            Some(rows(store).await)
        }
        None => None,
    };
    let named = read_forge(store, forge).await;
    if let (Some(large_files), Some(rows_res)) = (large_files, rows_res) {
        match rows_res {
            Ok(rows) => {
                remove_objects(large_files, Bucket::Files, named.files.clone(), &rows, now).await;
                let brain = match &named.brain {
                    Ok(Some(pointers)) => Ok(pointers.clone()),
                    Ok(None) => Err("the forge has no brain repository".to_owned()),
                    Err(why) => Err(why.clone()),
                };
                remove_objects(large_files, Bucket::Brain, brain, &Rows::default(), now).await;
            }
            Err(why) => {
                for bucket in [Bucket::Files, Bucket::Brain] {
                    removed_nothing(&large_files.name(bucket), &why);
                }
            }
        }
    }
    match named.files.and(named.brain) {
        Ok(_) => remove_staged(store, home, now).await,
        Err(why) => removed_nothing("staging", &why),
    }
}

fn removed_nothing(from: &str, why: &str) {
    eprintln!("lina-core: the removal pass removed nothing from {from}: {why}");
}

/// The pointers of the inbox and of every area, and of the brain repository.
async fn read_forge(store: &Store, forge: &Git) -> Named {
    let files = async {
        let (current, repos) = store
            .shared(async |transaction| {
                Ok((
                    work::areas(transaction).await?,
                    work::area_repos(transaction).await?,
                ))
            })
            .await
            .map_err(|error| format!("the store could not be read: {error}"))?;
        let mut named = HashSet::new();
        let inbox = forge
            .pointers(forge::INBOX)
            .await
            .map_err(|error| format!("{} could not be read: {error}", forge::INBOX))?;
        named.extend(inbox.iter().map(|pointer| pointer.sha256));
        for repo in repos {
            match forge.pointers(&repo).await {
                Ok(pointers) => named.extend(pointers.iter().map(|pointer| pointer.sha256)),
                // A name the last goal left, whose repository was never created, names nothing.
                Err(error)
                    if forge::repository_absent(&error)
                        && !current.iter().any(|one| one == &repo) => {}
                Err(error) => return Err(format!("{repo} could not be read: {error}")),
            }
        }
        Ok(named)
    };
    let brain = match forge.pointers(forge::BRAIN).await {
        Ok(pointers) => Ok(Some(
            pointers.iter().map(|pointer| pointer.sha256).collect(),
        )),
        Err(error) if forge::repository_absent(&error) => Ok(None),
        Err(error) => Err(format!("{} could not be read: {error}", forge::BRAIN)),
    };
    Named {
        files: files.await,
        brain,
    }
}

async fn rows(store: &Store) -> Result<Rows, String> {
    let found = store
        .shared(async |transaction| Ok(transaction.query(ROWS, &[]).await?))
        .await
        .map_err(|error| format!("the store could not be read: {error}"))?;
    let mut rows = Rows::default();
    for row in found {
        let sha256: Vec<u8> = row.get(0);
        let Ok(sha256) = <[u8; 32]>::try_from(sha256).map(Sha256) else {
            continue;
        };
        if row.get(1) {
            rows.live.insert(sha256);
        } else {
            rows.ended.insert(sha256, row.get(2));
        }
    }
    Ok(rows)
}

/// Removes each object of `bucket` that neither `pointers` nor `rows` name and that has been so for [`UNNAMED_FOR`].
async fn remove_objects(
    large_files: &LargeFiles,
    bucket: Bucket,
    pointers: Result<HashSet<Sha256>, String>,
    rows: &Rows,
    now: i64,
) {
    let name = large_files.name(bucket);
    let objects = match large_files.list(bucket).await {
        Ok(objects) => objects,
        Err(error) => return removed_nothing(&name, &error.to_string()),
    };
    if objects.is_empty() {
        return;
    }
    let pointers = match pointers {
        Ok(pointers) => pointers,
        Err(why) => return removed_nothing(&name, &why),
    };
    let unnamed_for = UNNAMED_FOR.as_secs().cast_signed();
    for object in objects {
        let sha256 = object.key.parse::<Sha256>().ok();
        if sha256.is_some_and(|sha256| pointers.contains(&sha256) || rows.live.contains(&sha256)) {
            continue;
        }
        let ended = sha256.and_then(|sha256| rows.ended.get(&sha256).copied());
        let since = ended.map_or(object.modified, |ended| ended.max(object.modified));
        if now - since < unnamed_for {
            continue;
        }
        if let Err(error) = large_files.delete_if_unpinned(bucket, &object.key).await {
            eprintln!("lina-core: removing {} from {name}: {error}", object.key);
        }
    }
}

/// Removes the staged folder of each run rejected or cancelled [`UNNAMED_FOR`] ago or more, and any orphan staging
/// folder absent from `work.runs` (or finished with no uncommitted rows) whose modified time is at least
/// [`UNNAMED_FOR`] older than `now`.
async fn remove_staged(store: &Store, home: &Path, now: i64) {
    let staging = home.join("artifacts");
    let runs: Vec<Uuid> = match fs::read_dir(&staging) {
        Ok(entries) => entries
            .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
            .collect(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return,
        Err(error) => return removed_nothing("staging", &error.to_string()),
    };
    if runs.is_empty() {
        return;
    }
    let rows = match store
        .shared(async |transaction| Ok(transaction.query(STAGED_RUNS, &[&runs]).await?))
        .await
    {
        Ok(rows) => rows,
        Err(error) => {
            return removed_nothing("staging", &format!("the store could not be read: {error}"));
        }
    };
    let mut known = HashMap::new();
    for row in rows {
        let run: Uuid = row.get(0);
        let state: Option<String> = row.get(1);
        let state_at: Option<i64> = row.get(2);
        let has_uncommitted: bool = row.get(3);
        if let (Some(state), Some(state_at)) = (state, state_at) {
            known.insert(
                run,
                StagedRun {
                    state,
                    state_at,
                    has_uncommitted,
                },
            );
        }
    }
    prune_staged_dirs(&staging, &runs, &known, now).await;
}

async fn prune_staged_dirs(
    staging: &Path,
    runs: &[Uuid],
    known: &HashMap<Uuid, StagedRun>,
    now: i64,
) {
    let unnamed_for = UNNAMED_FOR.as_secs().cast_signed();
    for run in runs {
        let folder = staging.join(run.to_string());
        let remove = match known.get(run) {
            None => folder_modified(&folder)
                .await
                .is_some_and(|at| now - at >= unnamed_for),
            Some(info) if matches!(info.state.as_str(), "rejected" | "cancelled") => {
                now - info.state_at >= unnamed_for
            }
            Some(info)
                if matches!(info.state.as_str(), "proven" | "accepted")
                    && !info.has_uncommitted
                    && now - info.state_at >= unnamed_for =>
            {
                folder_modified(&folder)
                    .await
                    .is_some_and(|at| now - at >= unnamed_for)
            }
            Some(_) => false,
        };
        if remove && let Err(error) = tokio::fs::remove_dir_all(&folder).await {
            eprintln!("lina-core: removing {}: {error}", folder.display());
        }
    }
}

async fn folder_modified(folder: &Path) -> Option<i64> {
    tokio::fs::symlink_metadata(folder)
        .await
        .ok()?
        .modified()
        .ok()
        .map(unix)
}

/// Removes each entry of the scratch folders whose last write, at any depth, is [`SCRATCH_FOR`] ago or more.
async fn sweep_scratch(home: &Path, now: i64) {
    let home = home.to_owned();
    // A file walk may be slow, so it leaves the async threads alone.
    let swept = tokio::task::spawn_blocking(move || {
        let limit = now - SCRATCH_FOR.as_secs().cast_signed();
        for folder in SCRATCH {
            let Ok(entries) = fs::read_dir(home.join(folder)) else {
                continue;
            };
            for entry in entries.filter_map(Result::ok) {
                let path = entry.path();
                if last_write(&path).is_ok_and(|at| at <= limit)
                    && let Err(error) = remove(&path)
                {
                    eprintln!("lina-core: removing {}: {error}", path.display());
                }
            }
        }
    })
    .await;
    if let Err(error) = swept {
        eprintln!("lina-core: sweeping the scratch folders: {error}");
    }
}

/// The newest write to `path` or anything under it, not following links.
fn last_write(path: &Path) -> io::Result<i64> {
    let meta = fs::symlink_metadata(path)?;
    let mut newest = unix(meta.modified()?);
    if meta.is_dir() {
        for entry in fs::read_dir(path)? {
            newest = newest.max(last_write(&entry?.path())?);
        }
    }
    Ok(newest)
}

fn remove(path: &Path) -> io::Result<()> {
    if fs::symlink_metadata(path)?.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    }
}

fn unix(time: SystemTime) -> i64 {
    time.duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        .cast_signed()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("lina-removal-test-{}", Uuid::new_v4()));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn make_staged_dir(staging: &Path, run: Uuid, modified: SystemTime) -> PathBuf {
        let dir = staging.join(run.to_string());
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("blob"), b"staged").unwrap();
        fs::File::open(&dir)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        dir
    }

    #[tokio::test]
    async fn prune_staged_dirs_removes_old_orphans_and_preserves_live_or_fresh_ones() {
        let root = TempDir::new();
        let now_sys = SystemTime::now();
        let now = unix(now_sys);
        let old_time = now_sys - UNNAMED_FOR - Duration::from_secs(60);
        let fresh_time = now_sys - Duration::from_secs(60);
        let old_epoch = now - UNNAMED_FOR.as_secs().cast_signed() - 60;
        let fresh_epoch = now - 60;

        let orphan_old = Uuid::new_v4();
        let orphan_fresh = Uuid::new_v4();
        let live_old = Uuid::new_v4();
        let cancelled_old = Uuid::new_v4();
        let cancelled_fresh = Uuid::new_v4();
        let proven_clean_old = Uuid::new_v4();
        let proven_uncommitted_old = Uuid::new_v4();

        let orphan_old_dir = make_staged_dir(&root.0, orphan_old, old_time);
        let orphan_fresh_dir = make_staged_dir(&root.0, orphan_fresh, fresh_time);
        let live_old_dir = make_staged_dir(&root.0, live_old, old_time);
        let cancelled_old_dir = make_staged_dir(&root.0, cancelled_old, fresh_time);
        let cancelled_fresh_dir = make_staged_dir(&root.0, cancelled_fresh, old_time);
        let proven_clean_old_dir = make_staged_dir(&root.0, proven_clean_old, old_time);
        let proven_uncommitted_old_dir = make_staged_dir(&root.0, proven_uncommitted_old, old_time);

        let mut known = HashMap::new();
        known.insert(
            live_old,
            StagedRun {
                state: "running".to_owned(),
                state_at: old_epoch,
                has_uncommitted: false,
            },
        );
        known.insert(
            cancelled_old,
            StagedRun {
                state: "cancelled".to_owned(),
                state_at: old_epoch,
                has_uncommitted: false,
            },
        );
        known.insert(
            cancelled_fresh,
            StagedRun {
                state: "cancelled".to_owned(),
                state_at: fresh_epoch,
                has_uncommitted: false,
            },
        );
        known.insert(
            proven_clean_old,
            StagedRun {
                state: "proven".to_owned(),
                state_at: old_epoch,
                has_uncommitted: false,
            },
        );
        known.insert(
            proven_uncommitted_old,
            StagedRun {
                state: "proven".to_owned(),
                state_at: old_epoch,
                has_uncommitted: true,
            },
        );

        let runs = vec![
            orphan_old,
            orphan_fresh,
            live_old,
            cancelled_old,
            cancelled_fresh,
            proven_clean_old,
            proven_uncommitted_old,
        ];
        prune_staged_dirs(&root.0, &runs, &known, now).await;

        assert!(!orphan_old_dir.exists());
        assert!(orphan_fresh_dir.exists());
        assert!(live_old_dir.exists());
        assert!(!cancelled_old_dir.exists());
        assert!(cancelled_fresh_dir.exists());
        assert!(!proven_clean_old_dir.exists());
        assert!(proven_uncommitted_old_dir.exists());
    }
}
