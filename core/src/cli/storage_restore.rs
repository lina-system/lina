//! `lina-core storage restore`: one backup set into a clean cluster and a clean `LINA_HOME` (docs/core/storage.md).
//!
//! Everything is restored beside its place first: the database under another name, the files and the repositories in
//! folders nothing reads. Only once the contents are checked and the withdrawals made since are applied do they get
//! their names, the database last, so no reader can open a restore that stopped half way. The next run starts it over.

use std::fs::{self, File};
use std::io::{self, Write as _};
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::path::{self, Path, PathBuf};
use std::process::Stdio;
use std::time::SystemTime;

use deadpool_postgres::ClientWrapper;
use lina_core::backup::REPLACED;
use lina_core::forge::{self, Git};
use lina_core::goals::browser_profiles;
use lina_core::large_files::Address;
use lina_core::memory::pages;
use lina_core::permissions::withdrawn::close_mcp_installs;
use lina_core::store::{CoreLock, Store};
use lina_core::withdrawals::{self, Brain, NO_PASSKEY_LEFT, Withdrawals};
use serde::{Deserialize, Serialize};
use tokio_postgres::error::SqlState;
use tokio_postgres::{Client, Config, IsolationLevel};

use super::storage_check::{Places, inspect};
use super::storage_set::{self, Manifest, Repository, payload};
use super::storage_tool::{
    absent_is_removed, failed, finish, git, ident, literal, name_to_disk, postgres, remove,
    run_postgres, to_disk,
};
use super::{data_report, storage_rights};
use crate::{
    DEFAULT_LARGE_FILES_REGION, Error, MIGRATIONS, home, large_files, migrate_run, owner_config,
    parse_pairs, pg_connect, required,
};

/// The way out when the list beside the set is of no use.
const NO_GOOD_LIST: &str = "Put the right file back. If there is none, move it out of the folder. If the old store still \
     answers, write a new one with `lina-core storage withdrawals`. Only if it does not, add \
     `--missing-withdrawals accept`: what you made LINA forget, leave out or revoke, and what you told it not to keep or to keep again, is then as it \
     was at the backup";
/// Where the files are put together, in `LINA_HOME` so that giving them their names is a rename.
const STAGE: &str = ".restoring";
/// What a restore adds when the list does not hold these switches.
const SWITCHES_UNKNOWN: &str = "messenger, mail or calendar reading that you switched off after the backup is on again, one whose account or vault item you changed reads the earlier one, and outside messages or agents that you no longer let start work by themselves do so again: switch them off again";
/// What this restore makes outside the database, written before it makes any of it.
const MADE: &str = "made.json";
/// The list until all of it is written.
const MADE_PARTIAL: &str = "made.json.partial";

/// The last words of a restore: the settings it does not bring up to date, which the person has to look at.
const LOOK_AGAIN: &str = "Settings are those of the day of the backup: what you changed after it is not in this store. Look again at:
- spending allowances and limits: one you raised is as low as before. What was spent after the backup is not counted, and a call you approved before it can run once more
- nodes with --os-only: one you restricted takes other work again
- tool servers in mcp.json: an entry you deleted is there again with its keys
- messenger, mail and calendar reading: one you switched on is off again. One whose account or vault item you changed is off too, unless this restore said above that it reads the earlier one
- outside messages and agents that may start work by themselves (accept mode auto): if you allowed it, it is off again
- routines and goals: one you switched off, removed or stopped goes on
- notices: they are on again if you switched them off, also in a browser you unsubscribed
- World and each agent's self refiner: one you switched off is on again";

#[derive(Default, Deserialize, Serialize)]
struct Made {
    /// What starting over removes.
    paths: Vec<PathBuf>,
    /// The folders above the repositories that were not there, the inner ones first. Somebody else can use them
    /// meanwhile, so they go only when they are empty.
    #[serde(default)]
    folders: Vec<PathBuf>,
    /// The place of each file and repository, and which one gets it, from just before the first one moves. Anything else
    /// in that place is somebody else's.
    #[serde(default)]
    moves: Vec<(PathBuf, Option<Mark>)>,
    /// Set just before the database gets its name. From then on a missing staging database means that the restore was
    /// finished, and that `paths` are the files of a store in use.
    #[serde(default)]
    opening: bool,
}

/// Which file or folder it is: this stays through a rename. The number of a removed one goes to a new one soon, so its
/// time of birth counts too. The disk's own number is left out, because it can change when the machine starts again.
#[derive(Deserialize, PartialEq, Serialize)]
struct Mark {
    inode: u64,
    born: SystemTime,
}

impl Mark {
    /// `None` when nothing is there, or on a disk that keeps no time of birth.
    fn of(path: &Path) -> Option<Self> {
        let found = fs::symlink_metadata(path).ok()?;
        Some(Self {
            inode: found.ino(),
            born: found.created().ok()?,
        })
    }
}

struct Restore<'a> {
    set: PathBuf,
    manifest: Manifest,
    withdrawals: Option<Withdrawals>,
    owner: Config,
    app_dsn: String,
    /// The database readers open, and the one this restore fills.
    database: String,
    staging: String,
    container: Option<&'a str>,
    forge: &'a str,
    home: PathBuf,
    large_files: Option<Address>,
    region: &'a str,
    /// The person said that the set may open although its list of withdrawals is gone.
    without_list: bool,
}

pub async fn run(folder: &str, day: &str, flags: &[&str]) -> Result<(), Error> {
    let (mut forge, mut container, mut large_files) = (None, None, None);
    let mut region = DEFAULT_LARGE_FILES_REGION;
    let mut without_list = false;
    parse_pairs(flags, |flag, value| {
        match flag {
            "--forge" => forge = Some(value),
            "--store-container" => container = Some(value),
            "--large-files" => large_files = Some(Address::parse(value).ok_or(Error::Usage)?),
            "--large-files-region" => region = value,
            "--missing-withdrawals" if value == "accept" => without_list = true,
            _ => return Err(Error::Usage),
        }
        Ok(())
    })?;
    let (folder, forge) = (Path::new(folder), forge.ok_or(Error::Usage)?);
    let mut set = folder.join(day);
    let replaced = folder.join(format!("{day}.{REPLACED}"));
    if !set.exists() && replaced.is_dir() {
        set = replaced;
    }
    let manifest = storage_set::read(&set)?.ok_or_else(|| {
        refused(&format!(
            "{} is not a whole backup set: see `lina-core storage list {}`",
            set.display(),
            folder.display()
        ))
    })?;
    let owner = owner_config()?;
    let database = owner.get_dbname().ok_or(Error::OwnerDsn)?.to_owned();
    let restore = Restore {
        withdrawals: withdrawals::read(folder).map_err(|e| match e {
            withdrawals::Error::Unreadable(_) => refused(&format!("{e}. {NO_GOOD_LIST}")),
            e => e.into(),
        })?,
        staging: format!("{database}_restoring"),
        app_dsn: required("LINA_STORE_DSN")?,
        home: home()?,
        set,
        manifest,
        owner,
        database,
        container,
        forge,
        large_files,
        region,
        without_list,
    };
    restore.check_set()?;
    restore.run().await
}

fn refused(why: &str) -> Error {
    Error::Storage(format!("{why}. Nothing was restored"))
}

/// `dsn` with another database: the last one named wins in both forms.
fn with_database(dsn: &str, database: &str) -> String {
    if dsn.starts_with("postgres://") || dsn.starts_with("postgresql://") {
        let and = if dsn.contains('?') { '&' } else { '?' };
        return format!("{dsn}{and}dbname={database}");
    }
    format!(
        "{dsn} dbname='{}'",
        database.replace('\\', "\\\\").replace('\'', "\\'")
    )
}

impl Restore<'_> {
    /// What the backup folder alone can tell, before anything is changed.
    fn check_set(&self) -> Result<(), Error> {
        let newest = MIGRATIONS.last().map_or("", |(v, ..)| *v);
        if self.manifest.schema.as_str() > newest {
            return Err(refused(&format!(
                "the set is of store migration {} and this lina-core knows {newest} at most: use the lina-core in its \
                 files folder",
                self.manifest.schema
            )));
        }
        let missing = self.manifest.missing(&self.set);
        if !missing.is_empty() {
            return Err(refused(&format!(
                "{} lacks {}",
                self.set.display(),
                missing.join(", ")
            )));
        }
        let whole = |name: &str, was: &storage_set::Payload| -> Result<(), Error> {
            if payload(&self.set.join(name))? == *was {
                return Ok(());
            }
            Err(refused(&format!("{name} of the set is damaged")))
        };
        whole("db.dump", &self.manifest.dump)?;
        for repo in &self.manifest.repositories {
            if let Some(bundle) = &repo.bundle {
                whole(&format!("{}.bundle", repo.name), bundle)?;
            }
        }
        if self.manifest.large_files_elsewhere != self.large_files.is_some() {
            return Err(refused(if self.manifest.large_files_elsewhere {
                "the set's large files are in an external store: name it with --large-files"
            } else {
                "the set holds its large files itself: leave --large-files out"
            }));
        }
        // Without them a restore would bring back what the person withdrew, and nobody would know.
        let Some(withdrawals) = &self.withdrawals else {
            return if self.manifest.installation.is_none() || self.without_list {
                Ok(())
            } else {
                Err(refused(&format!(
                    "{} is not beside the set, so what you made LINA forget, leave out or revoke, and what you told it not to \
                     keep or to keep again, after {} is not known. \
                     Put the file back, or write it with `lina-core storage withdrawals` if the old store still answers. \
                     If neither can be done, `--missing-withdrawals accept` opens the set without it, and all of \
                     that is then as it was at the backup",
                    withdrawals::FILE,
                    self.manifest.database.taken_at()
                )))
            };
        };
        if self
            .manifest
            .installation
            .is_some_and(|id| id != withdrawals.installation)
        {
            return Err(refused(&format!(
                "{} is another installation's. {NO_GOOD_LIST}",
                withdrawals::FILE
            )));
        }
        Ok(())
    }

    fn at(&self, database: &str) -> Config {
        let mut config = self.owner.clone();
        config.dbname(database);
        config
    }

    fn stage(&self) -> PathBuf {
        self.home.join(STAGE)
    }

    /// The address of each repository while it is not in its place yet.
    fn staged_forge(&self) -> String {
        format!("{}.restoring", self.forge)
    }

    fn folder_of(&self, url: &str, repo: &str) -> Result<PathBuf, Error> {
        Git::new(url, &self.home)
            .local_folder(repo)
            .map(PathBuf::from)
            .ok_or_else(|| refused("--forge must name a folder of this machine"))
    }

    async fn run(&self) -> Result<(), Error> {
        let (server, _) = pg_connect(self.at("postgres")).await?;
        // The server can take a moment to close the session of a restore that has just ended, and it holds the lock until then.
        let alone = "BEGIN; SET LOCAL lock_timeout = '5s';
            SELECT pg_advisory_lock(hashtextextended('lina.restore', 0)); COMMIT";
        if let Err(error) = server.batch_execute(alone).await {
            if error.code() == Some(&SqlState::LOCK_NOT_AVAILABLE) {
                return Err(refused("another restore into this cluster is running"));
            }
            return Err(error.into());
        }
        self.check_store(&server).await?;
        self.clear(&server).await?;
        self.check_folders()?;
        let mut made = self.to_make()?;
        self.write_made(&made)?;

        self.restore_database(&server).await?;
        self.restore_repositories().await?;
        let files = self.stage().join("home");
        fs::create_dir_all(&files)?;
        self.manifest.restore_files(&self.set, &files)?;
        println!(
            "files: {} of {} bytes, each as the backup read it",
            self.manifest.files.len(),
            self.manifest.bytes()
        );
        self.reconcile(&files).await?;
        self.check_references(&files).await?;
        self.publish(&server, &files, &mut made).await
    }

    async fn exists(&self, server: &Client, database: &str) -> Result<bool, Error> {
        let sql = "SELECT EXISTS (SELECT FROM pg_database WHERE datname = $1)";
        Ok(server.query_one(sql, &[&database]).await?.get(0))
    }

    /// The database of this name must be absent, or as the first start of a cluster leaves it.
    async fn check_store(&self, server: &Client) -> Result<(), Error> {
        if !self.exists(server, &self.database).await? {
            return Ok(());
        }
        let (client, _) = pg_connect(self.at(&self.database)).await?;
        // The first start makes roles, schemas and functions, and no table. Any table is somebody's data.
        let sql = "SELECT NOT EXISTS (SELECT FROM pg_tables
                WHERE schemaname NOT IN ('pg_catalog', 'information_schema')),
            to_regclass('talk.turns') IS NOT NULL AND to_regclass('goals.runs') IS NOT NULL";
        let found = client.query_one(sql, &[]).await?;
        if found.get(0) {
            return Ok(());
        }
        let holds_data = refused(&format!(
            "the store {} already holds data: restore into a clean cluster",
            self.database
        ));
        if !found.get::<_, bool>(1) {
            return Err(holds_data);
        }
        let (turns, runs) = (
            lina_core::talk::queries::running_turns(&client).await?,
            lina_core::goals::running_runs(&client).await?,
        );
        let serving = CoreLock::is_held(&client).await?;
        if turns + runs > 0 || serving {
            return Err(refused(&format!(
                "the store {} is at work ({turns} conversation turns and {runs} runs in progress, lina-core {}): wait \
                 for the work to end and stop lina-core",
                self.database,
                if serving { "running" } else { "stopped" }
            )));
        }
        Err(holds_data)
    }

    /// Removes what a restore that stopped half way made. Its list was written before it made anything, when none of it
    /// was there.
    async fn clear(&self, server: &Client) -> Result<(), Error> {
        let list = self.stage().join(MADE);
        let text = match fs::read_to_string(&list) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                // Without the list nothing says that a restore made it.
                return if self.exists(server, &self.staging).await? {
                    Err(refused(&format!(
                        "the database {} is there and this LINA_HOME has no restore to start over: drop it if it is \
                         of an earlier restore",
                        self.staging
                    )))
                } else {
                    // Nothing else is made before the list has its name.
                    absent_is_removed(fs::remove_file(self.stage().join(MADE_PARTIAL)))?;
                    match fs::remove_dir(self.stage()) {
                        Err(e) if e.kind() == io::ErrorKind::DirectoryNotEmpty => Ok(()),
                        removed => Ok(absent_is_removed(removed)?),
                    }
                };
            }
            other => other?,
        };
        let made: Made = serde_json::from_str(&text)
            .map_err(|e| Error::Storage(format!("{}: {e}", list.display())))?;
        if made.opening && !self.exists(server, &self.staging).await? {
            // The folder check speaks for the files.
            return self.clear_stage();
        }
        println!("starting over a restore that stopped half way");
        let staging = ident(&self.staging);
        let drop = format!("DROP DATABASE IF EXISTS {staging} WITH (FORCE)");
        server.batch_execute(&drop).await?;
        for path in &made.paths {
            remove(path)?;
        }
        for (place, mark) in &made.moves {
            if mark.is_some() && Mark::of(place) == *mark {
                remove(place)?;
            }
        }
        for folder in &made.folders {
            match fs::remove_dir(folder) {
                Err(e) if e.kind() == io::ErrorKind::DirectoryNotEmpty => {}
                removed => absent_is_removed(removed)?,
            }
        }
        self.clear_stage()
    }

    /// The list goes last: without it the next run would not know the rest as a restore's.
    fn clear_stage(&self) -> Result<(), Error> {
        for entry in fs::read_dir(self.stage())? {
            let path = entry?.path();
            if !path.ends_with(MADE) {
                remove(&path)?;
            }
        }
        Ok(remove(&self.stage())?)
    }

    fn check_folders(&self) -> Result<(), Error> {
        if self.home.is_dir() && fs::read_dir(&self.home)?.next().is_some() {
            return Err(refused(&format!(
                "LINA_HOME {} is not empty: restore into a clean folder",
                self.home.display()
            )));
        }
        for repo in &self.manifest.repositories {
            for url in [self.forge, &self.staged_forge()] {
                let folder = self.folder_of(url, &repo.name)?;
                if folder.exists() {
                    return Err(refused(&format!("{} is already there", folder.display())));
                }
            }
        }
        Ok(())
    }

    /// The top folders and files of the set, by the name each gets in `LINA_HOME`.
    fn tops(&self) -> impl Iterator<Item = &Path> {
        self.manifest
            .files
            .iter()
            .map(|e| Path::new(&e.path))
            .filter(|p| p.components().count() == 1)
    }

    fn to_make(&self) -> Result<Made, Error> {
        // Before the list, so that the list never names the folder it is in: starting over removes what it names.
        let home = path::absolute(&self.home)?;
        let new: Vec<_> = home.ancestors().take_while(|path| !path.exists()).collect();
        fs::create_dir_all(&home)?;
        for path in new {
            name_to_disk(path)?;
        }
        let mut made = Made::default();
        for repo in &self.manifest.repositories {
            let folder = self.folder_of(&self.staged_forge(), &repo.name)?;
            // git makes the folders above a repository too.
            let above = folder.ancestors().skip(1).take_while(|path| !path.exists());
            made.folders.extend(above.map(Path::to_owned));
            made.paths.push(folder);
        }
        Ok(made)
    }

    fn write_made(&self, made: &Made) -> Result<(), Error> {
        let json = serde_json::to_vec_pretty(made).map_err(io::Error::other)?;
        let partial = self.stage().join(MADE_PARTIAL);
        fs::create_dir_all(self.stage())?;
        fs::set_permissions(self.stage(), fs::Permissions::from_mode(0o700))?;
        let mut file = File::create(&partial)?;
        file.write_all(&json)?;
        file.sync_all()?;
        let list = self.stage().join(MADE);
        fs::rename(partial, &list)?;
        // What the list allows happens after this, so a power loss must not bring the earlier one back.
        Ok(name_to_disk(&list)?)
    }

    async fn restore_database(&self, server: &Client) -> Result<(), Error> {
        let app: Config = self.app_dsn.parse().map_err(|_| Error::Connect)?;
        let user = app.get_user().unwrap_or_default().to_owned();
        let password = String::from_utf8_lossy(app.get_password().unwrap_or_default()).into_owned();
        storage_rights::ensure(server, &self.manifest.rights, (&user, &password)).await?;
        let create = format!(
            "CREATE DATABASE {} TEMPLATE template0 ENCODING {} LC_COLLATE {} LC_CTYPE {}",
            ident(&self.staging),
            literal(&self.manifest.encoding),
            literal(&self.manifest.collate),
            literal(&self.manifest.ctype)
        );
        server.batch_execute(&create).await?;
        let mut cmd = postgres(&self.at(&self.staging), self.container, "pg_restore");
        cmd.stdin(fs::File::open(self.set.join("db.dump"))?)
            .stdout(Stdio::null());
        run_postgres(cmd, "pg_restore", self.container, "restore there").await?;
        storage_rights::apply(server, &self.staging, &self.manifest.rights).await?;

        let (mut client, _) = pg_connect(self.at(&self.staging)).await?;
        let tx = client
            .build_transaction()
            .isolation_level(IsolationLevel::RepeatableRead)
            .read_only(true)
            .start()
            .await?;
        let rights = storage_rights::read(&tx).await?;
        let rows = data_report::take(&tx, None).await?;
        tx.commit().await?;
        let mut wrong = rows.differences(&self.manifest.database);
        let options = self.manifest.rights.members.is_some();
        let (had, has) = (self.manifest.rights.lines(options), rights.lines(options));
        let lacks = had.iter().filter(|l| !has.contains(l));
        wrong.extend(lacks.map(|l| format!("not in the restored store: {l}")));
        let more = has.iter().filter(|l| !had.contains(l));
        wrong.extend(more.map(|l| format!("not in the set: {l}")));
        self.all_right("the restored database is not the one backed up", &wrong)?;
        println!(
            "database: {} tables and {} rows, each table as in the set\nrights: {} roles and {} grants and rules, as in \
             the set",
            rows.tables(),
            rows.rows(),
            rights.roles.len(),
            rights.held.len()
        );
        if !options && rights.members.iter().flatten().next().is_some() {
            eprintln!(
                "lina-core: the set is of an earlier version, so the options of its role memberships were not compared"
            );
        }
        Ok(())
    }

    fn all_right(&self, what: &str, wrong: &[String]) -> Result<(), Error> {
        for line in wrong {
            eprintln!("lina-core: {line}");
        }
        if wrong.is_empty() {
            return Ok(());
        }
        Err(Error::Storage(format!(
            "{what}, so {} was not opened",
            self.database
        )))
    }

    async fn restore_repositories(&self) -> Result<(), Error> {
        for repo in &self.manifest.repositories {
            let folder = self.folder_of(&self.staged_forge(), &repo.name)?;
            self.repository(repo, &folder)
                .await
                .map_err(|e| failed(&format!("restoring the repository {}", repo.name), &e))?;
            println!(
                "repository {}: {} refs, as in the set",
                repo.name,
                repo.refs.len()
            );
        }
        Ok(())
    }

    async fn repository(&self, repo: &Repository, folder: &Path) -> Result<(), String> {
        let branch = repo.head.trim_start_matches("refs/heads/");
        let format = format!("--object-format={}", repo.object_format);
        let mut init = git();
        init.args([
            "init",
            "--quiet",
            "--bare",
            &format,
            "--initial-branch",
            branch,
            "--",
        ])
        .arg(folder);
        finish(&mut init).await?;
        if repo.bundle.is_none() {
            return Ok(());
        }
        let inside = || {
            let mut c = git();
            c.arg("--git-dir").arg(folder);
            c
        };
        let bundle = fs::canonicalize(self.set.join(format!("{}.bundle", repo.name)))
            .map_err(|e| e.to_string())?;
        let mut fetch = inside();
        fetch
            .args(["fetch", "--quiet", "--"])
            .arg(bundle)
            .arg("+refs/*:refs/*");
        finish(&mut fetch).await?;
        finish(inside().args(["fsck", "--connectivity-only", "--no-dangling"])).await?;
        let args = ["for-each-ref", "--format=%(refname) %(objectname)"];
        let refs = finish(inside().args(args)).await?;
        let is = String::from_utf8_lossy(&refs);
        let was: Vec<_> = repo
            .refs
            .iter()
            .map(|(n, id)| format!("{n} {id}"))
            .collect();
        if is.lines().ne(was.iter().map(String::as_str)) {
            return Err("its refs are not the ones the backup read".to_owned());
        }
        Ok(())
    }

    /// Applies the withdrawals made since the backup, to the database, to the Brain repository and to `files`.
    async fn reconcile(&self, files: &Path) -> Result<(), Error> {
        let (client, task) = pg_connect(self.at(&self.staging)).await?;
        let mut client = ClientWrapper::new(client, task);
        let settings_at = withdrawals::settings_at(&client).await?;
        migrate_run(&mut client).await?;
        // Its scheduled backups must not replace the ones of the server it was copied from.
        let sql = "UPDATE public.installation SET copy_id = gen_random_uuid()";
        client.execute(sql, &[]).await?;
        let tx = client.transaction().await?;
        close_mcp_installs(&tx).await?;
        tx.commit().await?;
        let Some(withdrawals) = &self.withdrawals else {
            let tx = client.transaction().await?;
            browser_profiles::renumber(&tx).await?;
            tx.commit().await?;
            println!(
                "withdrawals since the backup: not known, {} is not beside the set: what was forgotten, left out or revoked after {} may be back, tool servers you took off an agent too, spending you lowered may be as high as before, and what LINA was told not to keep, or may keep again, is as it was then",
                withdrawals::FILE,
                self.manifest.database.taken_at()
            );
            println!("{SWITCHES_UNKNOWN}");
            return Ok(());
        };
        if self.manifest.installation.is_none() {
            // The store had no id when it was backed up. It is the one these backups are of.
            let sql = "UPDATE public.installation SET installation_id = $1";
            client.execute(sql, &[&withdrawals.installation]).await?;
        }
        let applied = withdrawals
            .apply(&mut client, Brain::PutBack, settings_at)
            .await?;
        let signed_out = withdrawals.sign_out(files)?;
        if self
            .manifest
            .repositories
            .iter()
            .any(|r| r.name == forge::BRAIN)
        {
            let dsn = with_database(&self.app_dsn, &self.staging);
            let store = Store::connect(&dsn, 2).await?;
            let git = Git::new(&self.staged_forge(), files);
            pages::drain_pending_repo_purges(&store, &git)
                .await
                .map_err(|e| {
                    Error::Storage(format!("the Brain repository keeps withdrawn text: {e}"))
                })?;
            // The clones it worked in.
            remove(&git.scratch)?;
        }
        println!(
            "withdrawals since the backup: {} forgotten, {} exclusions, {} rooms left out, {} access revoked, known through {}",
            applied.forgotten,
            applied.excluded,
            applied.left_out,
            applied.revoked + signed_out,
            withdrawals.through.format("%F %H:%M:%S UTC")
        );
        if !withdrawals.knows_switches() {
            println!("{SWITCHES_UNKNOWN}");
        }
        if applied.no_passkey_left {
            println!("{NO_PASSKEY_LEFT}");
        }
        Ok(())
    }

    async fn check_references(&self, files: &Path) -> Result<(), Error> {
        let (client, _) = pg_connect(self.at(&self.staging)).await?;
        let store = large_files(self.large_files.clone(), None, self.region, files)?;
        let forge = self.staged_forge();
        let places = Places {
            forge: &forge,
            home: files,
            store: &store,
            scratch: &self.stage(),
        };
        let found = inspect(&client, &places).await?;
        let known = self.manifest.lost_before.clone().unwrap_or_default();
        let (before, new): (Vec<_>, Vec<_>) =
            found.lost().into_iter().partition(|l| known.contains(l));
        self.all_right("the restored store names what nothing holds", &new)?;
        for line in &before {
            println!("already lost before the backup: {line}");
        }
        for repo in &found.repos {
            let head = repo.head.as_ref().map_or("-", |(commit, _)| commit);
            println!("head {} {head}", repo.name);
        }
        println!("references: every other one has its commit or file");
        Ok(())
    }

    /// Gives everything its name, the database last: until then nothing can open the store.
    async fn publish(&self, server: &Client, files: &Path, made: &mut Made) -> Result<(), Error> {
        let mut moves = Vec::new();
        for repo in &self.manifest.repositories {
            let from = self.folder_of(&self.staged_forge(), &repo.name)?;
            moves.push((from, self.folder_of(self.forge, &repo.name)?));
        }
        let tops = self
            .tops()
            .map(|top| (files.join(top), self.home.join(top)));
        moves.extend(tops);
        let marked = moves.iter().map(|(from, to)| (to.clone(), Mark::of(from)));
        made.moves = marked.collect();
        self.write_made(made)?;
        for (from, to) in &moves {
            let failed = |why: &str| {
                let (to, name) = (to.display(), &self.database);
                Error::Storage(format!("{to} {why}, so {name} was not opened"))
            };
            // A rename would take the place of a file.
            if fs::symlink_metadata(to).is_ok() {
                return Err(failed("came to be while the restore ran"));
            }
            fs::rename(from, to).map_err(|e| failed(&format!("could not be put in place: {e}")))?;
        }
        self.manifest.set_folders(&self.home, 0)?;
        // The database is on the disk once it has its name, so what it names has to be there first.
        for (_, to) in &moves {
            to_disk(to)?;
            name_to_disk(to)?;
        }
        for folder in &made.folders {
            name_to_disk(folder)?;
        }
        // Somebody may have started an install here since the first look.
        self.check_store(server).await?;
        let (name, staging) = (ident(&self.database), ident(&self.staging));
        let empty = format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)");
        server.batch_execute(&empty).await?;
        let sql = "SELECT pg_terminate_backend(pid, 5000) FROM pg_stat_activity WHERE datname = $1";
        server.query(sql, &[&self.staging]).await?;
        made.opening = true;
        self.write_made(made)?;
        let open = format!("ALTER DATABASE {staging} RENAME TO {name}");
        if let Err(error) = server.batch_execute(&open).await {
            if error.code() == Some(&SqlState::OBJECT_IN_USE) {
                return Err(Error::Storage(format!(
                    "{} is still in use, so it was not opened: run the restore again",
                    self.staging
                )));
            }
            return Err(error.into());
        }
        self.clear_stage()?;
        println!(
            "restored: {} of {} into the store {} and {}",
            self.set.display(),
            self.manifest.database.taken_at(),
            self.database,
            self.home.display()
        );
        println!("{LOOK_AGAIN}");
        Ok(())
    }
}
