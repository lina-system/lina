use std::cell::Cell;
use std::collections::BTreeMap;
use std::fs::{File, TryLockError};
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::SystemTime;
use std::{env, fs, io};

use chrono::{DateTime, NaiveDate, Utc};
use lina_core::backup::{BY_CORE, LOST, REPLACED, days, sync};
use lina_core::forge::sign_in::{self, FORGE};
use lina_core::forge::{self, ForgeError};
use lina_core::large_files::Address;
use lina_core::storage_results::{self, Operation, Outcome};
use lina_core::store::{OwnerStore, StoreError};
use lina_core::withdrawals;
use tokio::process::Command;
use tokio_postgres::{Config, GenericClient, IsolationLevel, Transaction};
use uuid::Uuid;

use super::storage_check::{Places, inspect};
use super::storage_set::{
    self, Earlier, FILES, FORMAT, MANIFEST, Manifest, Repository, copy_home, known_repository,
    payload,
};
use super::storage_tool::{
    absent_is_removed, failed, finish, git, postgres, run_postgres, to_disk,
};
use super::{data_report, storage_rights};
use crate::{
    DEFAULT_LARGE_FILES_REGION, Error, MIGRATIONS, area_repos, large_files, owner_client,
    owner_config, owner_store, parse_pairs,
};

/// DB dumps, brain bundles and copied files are pruned after 30 days to enforce forgetting regardless of `--keep`.
pub const FORGET_DAYS: i64 = 30;
/// How often a set is taken again when what the database names moved while it was copied.
const ATTEMPTS: usize = 3;
/// The bare clones the bundles are made from. They are gone from a finished set.
const CLONES: &str = "clones";

struct Source<'a> {
    config: Config,
    container: Option<&'a str>,
    forge: &'a str,
    large_files: Option<&'a str>,
    region: &'a str,
    /// What a failure at this point is stored as.
    step: Cell<Outcome>,
}

/// What a backup is called in the store when the caller gives it no name.
const TARGET: &str = "main";

pub async fn run(folder: &str, flags: &[&str]) -> Result<(), Error> {
    let (mut url, mut keep, mut container) = (None, FORGET_DAYS, None);
    let (mut large_files, mut region) = (None, DEFAULT_LARGE_FILES_REGION);
    let mut target = TARGET;
    parse_pairs(flags, |flag, value| {
        match flag {
            "--forge" => url = Some(value),
            "--store-container" => container = Some(value),
            "--record" => target = crate::storage_target(value)?,
            "--keep" => keep = value.parse().ok().filter(|d| *d > 0).ok_or(Error::Usage)?,
            "--large-files" => {
                // Wrong arguments are no result, so they are refused before anything is taken.
                Address::parse(value).ok_or(Error::Usage)?;
                large_files = Some(value);
            }
            "--large-files-region" => region = value,
            _ => return Err(Error::Usage),
        }
        Ok(())
    })?;
    let forge = FORGE.address(url.ok_or(Error::Usage)?)?;
    let source = Source {
        forge: &forge,
        config: owner_config()?,
        container,
        large_files,
        region,
        step: Cell::new(Outcome::FolderFailed),
    };
    let folder = Path::new(folder);
    let made = source.make(folder).await;
    // The core keeps the results of the backups it starts and tells the person itself, and `install.sh` sets the same
    // variable for upgrade backups so they never mix with manual ones under `main`.
    // One that was refused because another still runs is no result: that one's own counts.
    if env::var_os(BY_CORE).is_none() && !matches!(made, Err(Error::BackupRuns(_))) {
        let outcome = made
            .as_ref()
            .map_or_else(|_| source.step.get(), |_| Outcome::Good);
        // The backup stands or falls by itself: a store that cannot keep its result changes neither.
        if let Err(error) = record(source.config, target, outcome).await {
            eprintln!("lina-core: the result of this backup was not stored: {error}");
        }
    }
    let made = made?;
    finish_replacements(folder, &made.lock)?;
    prune(folder, made.day, keep)?;
    if let Some(home) = made.withdrawals {
        // The set does not know what was withdrawn while it was taken.
        withdrawals::sync(&mut owner_store().await?, folder, &home).await?;
    }
    Ok(())
}

async fn record(config: Config, target: &str, outcome: Outcome) -> Result<(), StoreError> {
    let store = OwnerStore::connect(config, 1).await?;
    let mut client = store.client().await?;
    let tx = client.transaction().await?;
    let now = SystemTime::now();
    storage_results::record(&tx, Operation::Backup, target, outcome, now).await?;
    Ok(tx.commit().await?)
}

/// A set that has its day's name.
struct Made {
    day: NaiveDate,
    /// The `LINA_HOME` whose withdrawals the folder keeps.
    withdrawals: Option<PathBuf>,
    /// Held until the older sets are gone.
    lock: File,
}

/// The core reads these lines for its notice.
fn tell_lost(lost: &[String]) {
    for line in lost {
        eprintln!("lina-core: lost, nothing holds it: {line}");
        println!("{LOST}{line}");
    }
}

fn private(options: &mut fs::OpenOptions, file: &Path) -> io::Result<File> {
    options.mode(0o600).open(file)
}

/// Locks the folder for a whole run, because two backups into it would write the same `<date>.partial`. The lock ends with
/// the process.
fn alone(folder: &Path) -> Result<File, Error> {
    let lock = File::open(folder)?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => {
            return Err(Error::BackupRuns(folder.display().to_string()));
        }
        // Some network filesystems cannot lock a folder: a backup without the guard is better than none.
        Err(TryLockError::Error(e)) => {
            eprintln!(
                "lina-core: could not lock the backup folder, so do not start a second backup: {e}"
            );
        }
    }
    Ok(lock)
}

/// Ends the replacement of a day's set, also one that a stopped run left: the earlier set goes once the new one has the
/// day's name for good, and gets the name back when no new one took it. `opened` is the folder.
fn finish_replacements(folder: &Path, opened: &File) -> io::Result<()> {
    for entry in fs::read_dir(folder)? {
        let replaced = entry?.path();
        let Some(day) = replaced
            .file_name()
            .and_then(|n| n.to_str()?.strip_suffix(REPLACED)?.strip_suffix('.'))
            .filter(|d| {
                d.parse::<NaiveDate>()
                    .is_ok_and(|date| date.to_string() == **d)
            })
        else {
            continue;
        };
        let day = folder.join(day);
        if day.exists() {
            sync(opened)?;
            fs::remove_dir_all(replaced)?;
        } else {
            fs::rename(replaced, day)?;
        }
    }
    Ok(())
}

/// Gives the finished set its day's name. An earlier set of that day keeps a name [`days`] knows until then, so a stop
/// between any two steps leaves a set to restore. [`finish_replacements`] removes it. One that has what the new set lacks
/// stays under a number, until a later set of that day has it all or its days are over. `opened` is the folder.
fn publish(folder: &Path, opened: &File, partial: &Path, today: NaiveDate) -> Result<(), Error> {
    let day = folder.join(today.to_string());
    let new = storage_set::read(partial)?;
    let (mut next, mut covered) = (1, Vec::new());
    for (_, set, unfinished) in days(folder)?.into_iter().filter(|(d, ..)| *d == today) {
        if unfinished {
            continue;
        }
        let number = set
            .extension()
            .and_then(|n| n.to_str()?.parse::<u32>().ok());
        let covers = storage_set::covers(new.as_ref(), &set);
        if let Some(number) = number {
            next = number + 1;
            if covers {
                covered.push(set);
            }
        } else if !covers {
            let kept = format!("{today}.{next}");
            fs::rename(set, folder.join(&kept))?;
            eprintln!(
                "lina-core: an earlier backup of today has what this one lacks, so it stays: restore it as {kept}"
            );
        }
    }
    if day.exists() {
        let replaced = day.with_extension(REPLACED);
        absent_is_removed(fs::remove_dir_all(&replaced))?;
        fs::rename(&day, replaced)?;
    }
    fs::rename(partial, day)?;
    // The new name first, then the removal of the earlier sets.
    sync(opened)?;
    for set in covered {
        fs::remove_dir_all(set)?;
    }
    Ok(())
}

fn empty(partial: &Path) -> io::Result<()> {
    absent_is_removed(fs::remove_dir_all(partial))?;
    fs::DirBuilder::new().mode(0o700).create(partial)
}

impl Source<'_> {
    /// Writes today's set and gives it its name. A failure is of the kind `step` holds then.
    async fn make(&self, folder: &Path) -> Result<Made, Error> {
        // The dump holds the whole store without its row security, so nothing here or from pg_dump and git is ever
        // open to others. The umask is the process's own, and this command is all it runs. A default ACL on the folder
        // replaces the umask, so what stands in the folder itself asks for its mode as well.
        rustix::process::umask(rustix::fs::Mode::from_raw_mode(0o077));
        fs::create_dir_all(folder)?;
        let lock = alone(folder)?;
        finish_replacements(folder, &lock)?;
        let today = DateTime::<Utc>::from(SystemTime::now()).date_naive();
        let partial = folder.join(format!("{today}.partial"));

        self.step.set(Outcome::SetFailed);
        let home = env::var_os("LINA_HOME")
            .filter(|h| !h.is_empty())
            .map(PathBuf::from);
        let keeps_withdrawals = match &home {
            Some(home) => self.set(home, folder, &partial).await?,
            None => {
                self.empty(&partial)?;
                self.dump(&partial, None).await?;
                let made = self.bundles(&owner_client().await?, &partial).await?;
                if let Some(earlier) = storage_set::earlier(folder)? {
                    tell_lost(&earlier.gone(&made));
                }
                absent_is_removed(fs::remove_dir_all(partial.join(CLONES)))?;
                eprintln!(
                    "lina-core: LINA_HOME is not set: this backup holds the database and the repositories, and no large \
                     files, installation files or uncommitted uploads"
                );
                false
            }
        };

        self.step.set(Outcome::FolderFailed);
        // A set replaces an older one only once a power loss cannot take its contents.
        to_disk(&partial)?;
        publish(folder, &lock, &partial, today)?;
        Ok(Made {
            day: today,
            withdrawals: home.filter(|_| keeps_withdrawals),
            lock,
        })
    }

    fn empty(&self, partial: &Path) -> io::Result<()> {
        self.step.set(Outcome::FolderFailed);
        empty(partial)?;
        self.step.set(Outcome::SetFailed);
        Ok(())
    }

    /// Takes one consistent set: the dump, the counts beside it and the references checked at the end all see one
    /// snapshot, and what they name is copied after it. A running core can still move a file in between, so a set that
    /// lacks one is taken again. Answers whether the folder has the store's withdrawals.
    async fn set(&self, home: &Path, folder: &Path, partial: &Path) -> Result<bool, Error> {
        if storage_set::copies(home, folder)? {
            return Err(Error::Storage(format!(
                "{} is in a part of LINA_HOME that the backup copies: choose another folder",
                folder.display()
            )));
        }
        let mut client = owner_client().await?;
        let schema: Option<String> = client
            .query_one("SELECT max(version) FROM public.schema_migrations", &[])
            .await?
            .get(0);
        let schema = schema.unwrap_or_default();
        let current = MIGRATIONS.last().is_some_and(|(v, ..)| *v == schema);
        if current {
            // First, because it also refuses a folder that holds another installation's backups.
            withdrawals::sync(&mut owner_store().await?, folder, home).await?;
        }
        let earlier = storage_set::earlier(folder)?;
        let mut before = None;
        for _ in 0..ATTEMPTS {
            self.empty(partial)?;
            let tx = client
                .build_transaction()
                .isolation_level(IsolationLevel::RepeatableRead)
                .read_only(true)
                .start()
                .await?;
            let mut manifest = self
                .take(&tx, home, partial, earlier.as_ref(), (&schema, current))
                .await?;
            tx.commit().await?;
            let mut lost = manifest.lost_before.clone().unwrap_or_default();
            if let Some(earlier) = &earlier {
                lost.extend(earlier.gone(&manifest.repositories));
            }
            manifest.lost_before = manifest.lost_before.map(|_| lost.clone());
            let known = earlier.iter().flat_map(|e| &e.lost).collect::<Vec<_>>();
            if lost.iter().all(|l| known.contains(&l)) || before.as_ref() == Some(&lost) {
                tell_lost(&lost);
                absent_is_removed(fs::remove_dir_all(partial.join(CLONES)))?;
                let json = serde_json::to_vec_pretty(&manifest).map_err(io::Error::other)?;
                fs::write(partial.join(MANIFEST), json)?;
                return Ok(current);
            }
            before = Some(lost);
        }
        Err(Error::Storage(format!(
            "the store changed during each of {ATTEMPTS} backups, so none is consistent"
        )))
    }

    async fn take(
        &self,
        tx: &Transaction<'_>,
        home: &Path,
        partial: &Path,
        earlier: Option<&Earlier>,
        (schema, current): (&str, bool),
    ) -> Result<Manifest, Error> {
        let snapshot: String = tx
            .query_one("SELECT pg_export_snapshot()", &[])
            .await?
            .get(0);
        self.dump(partial, Some(&snapshot)).await?;
        let repositories = self.bundles(tx, partial).await?;
        let files = partial.join(FILES);
        let entries = copy_home(home, &files, self.large_files.is_none(), earlier)?;
        let clones = partial.join(CLONES);
        let lost_before = if current {
            let address = match self.large_files {
                Some(url) => Some(Address::parse(url).ok_or(Error::Usage)?),
                None => None,
            };
            let store = large_files(address, None, self.region, &files)?;
            let places = Places {
                forge: &format!("{}/{{repo}}.git", clones.display()),
                home: &files,
                store: &store,
                scratch: &clones,
            };
            Some(inspect(tx, &places).await?.lost())
        } else {
            None
        };
        // Also of a store that is not migrated yet: a restore opens a set without an id although it has no withdrawals.
        let named = "SELECT to_regclass('public.installation') IS NOT NULL";
        let installation: Option<Uuid> = if tx.query_one(named, &[]).await?.get(0) {
            let sql = "SELECT installation_id FROM public.installation";
            tx.query_one(sql, &[]).await?.get(0)
        } else {
            None
        };
        let made = tx
            .query_one(
                "SELECT pg_encoding_to_char(encoding)::text, datcollate::text, datctype::text
                 FROM pg_database WHERE datname = current_database()",
                &[],
            )
            .await?;
        Ok(Manifest {
            format: FORMAT,
            lina: lina_core::VERSION.to_owned(),
            schema: schema.to_owned(),
            installation,
            encoding: made.get(0),
            collate: made.get(1),
            ctype: made.get(2),
            rights: storage_rights::read(tx).await?,
            dump: payload(&partial.join("db.dump"))?,
            repositories,
            large_files_elsewhere: self.large_files.is_some(),
            files: entries,
            lost_before,
            database: data_report::take(tx, None).await?,
        })
    }

    async fn dump(&self, into: &Path, snapshot: Option<&str>) -> Result<(), Error> {
        self.step.set(Outcome::DumpFailed);
        let mut cmd = postgres(&self.config, self.container, "pg_dump");
        cmd.arg("--format=custom");
        if let Some(snapshot) = snapshot {
            cmd.args(["--snapshot", snapshot]);
        }
        let dump = private(
            File::options().write(true).create_new(true),
            &into.join("db.dump"),
        )?;
        cmd.stdin(Stdio::null()).stdout(dump);
        run_postgres(cmd, "pg_dump", self.container, "take the dump there").await?;
        self.step.set(Outcome::SetFailed);
        Ok(())
    }

    /// Bundles every repository the database can name. The dump comes first, so the bundles hold every commit its rows
    /// name.
    async fn bundles(
        &self,
        client: &impl GenericClient,
        into: &Path,
    ) -> Result<Vec<Repository>, Error> {
        self.step.set(Outcome::BundleFailed);
        let (current, areas) = area_repos(client).await?;
        let wanted = areas
            .iter()
            .map(|name| (name.as_str(), current.contains(name)))
            .chain([(forge::INBOX, true), (forge::BRAIN, false)]);
        let mut made = Vec::new();
        for (name, required) in wanted {
            made.extend(bundle(self.forge, name, into, required).await?);
        }
        self.step.set(Outcome::SetFailed);
        Ok(made)
    }
}

/// The person's own setting could open the clones and the bundles to a group.
fn private_git() -> Command {
    let mut c = git();
    c.args(["-c", "core.sharedRepository=umask"]);
    c
}

async fn bundle(
    url: &str,
    repo: &str,
    into: &Path,
    required: bool,
) -> Result<Option<Repository>, Error> {
    if !known_repository(repo) {
        return Err(Error::Storage(format!(
            "invalid area repository name: {repo}"
        )));
    }
    let clone = into.join(CLONES).join(format!("{repo}.git"));
    fs::create_dir_all(into.join(CLONES))?;
    let url = url.replace("{repo}", repo);
    let mut c = private_git();
    sign_in::arguments(&mut c, &["clone", "--quiet", "--mirror", "--", &url]);
    c.arg(&clone);
    if let Err(stderr) = finish(&mut c).await {
        let err = ForgeError::Git("clone".to_owned(), stderr.clone());
        if forge::repository_absent(&err) && (repo == forge::BRAIN || !required) {
            return Ok(None);
        }
        return Err(failed(&format!("git clone of {repo}"), &stderr));
    }
    let ask = async |args: &[&str]| -> Result<String, Error> {
        let out = finish(git().arg("--git-dir").arg(&clone).args(args)).await;
        out.map(|said| String::from_utf8_lossy(&said).trim().to_owned())
            .map_err(|e| failed(&format!("git {} of {repo}", args[0]), &e))
    };
    let refs: BTreeMap<_, _> = ask(&["for-each-ref", "--format=%(refname) %(objectname)"])
        .await?
        .lines()
        .filter_map(|line| line.split_once(' '))
        .map(|(name, id)| (name.to_owned(), id.to_owned()))
        .collect();
    let file = into.join(format!("{repo}.bundle"));
    if !refs.is_empty() {
        let mut b = private_git();
        b.arg("--git-dir")
            .arg(&clone)
            .args(["bundle", "create"])
            .arg(&file)
            .arg("--all");
        finish(&mut b)
            .await
            .map_err(|e| failed(&format!("git bundle of {repo}"), &e))?;
    }
    Ok(Some(Repository {
        name: repo.to_owned(),
        head: ask(&["symbolic-ref", "HEAD"]).await?,
        object_format: ask(&["rev-parse", "--show-object-format"]).await?,
        bundle: if refs.is_empty() {
            None
        } else {
            Some(payload(&file)?)
        },
        refs,
    }))
}

fn prune(folder: &Path, today: NaiveDate, keep: i64) -> io::Result<()> {
    for (date, path, partial) in days(folder)? {
        let age = today.signed_duration_since(date).num_days();
        if partial || age > keep {
            fs::remove_dir_all(path)?;
        } else if age > FORGET_DAYS {
            for file in ["db.dump", "brain.bundle", MANIFEST] {
                absent_is_removed(fs::remove_file(path.join(file)))?;
            }
            absent_is_removed(fs::remove_dir_all(path.join(FILES)))?;
        }
    }
    Ok(())
}
