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

/// Of the runs `$1`, those rejected or cancelled, and when.
const ENDED: &str = "SELECT run_id, extract(epoch FROM state_at)::bigint FROM work.runs
    WHERE run_id = ANY($1) AND state IN ('rejected', 'cancelled')";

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
    let named = read_forge(store, forge).await;
    if let Some(large_files) = large_files {
        match rows(store).await {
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
        if let Err(error) = large_files.delete(bucket, &object.key).await {
            eprintln!("lina-core: removing {} from {name}: {error}", object.key);
        }
    }
}

/// Removes the staged folder of each run rejected or cancelled [`UNNAMED_FOR`] ago or more.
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
    let ended = match store
        .shared(async |transaction| Ok(transaction.query(ENDED, &[&runs]).await?))
        .await
    {
        Ok(ended) => ended,
        Err(error) => {
            return removed_nothing("staging", &format!("the store could not be read: {error}"));
        }
    };
    let unnamed_for = UNNAMED_FOR.as_secs().cast_signed();
    for row in ended {
        let (run, at): (Uuid, i64) = (row.get(0), row.get(1));
        if now - at < unnamed_for {
            continue;
        }
        let folder = staging.join(run.to_string());
        if let Err(error) = tokio::fs::remove_dir_all(&folder).await {
            eprintln!("lina-core: removing {}: {error}", folder.display());
        }
    }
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
