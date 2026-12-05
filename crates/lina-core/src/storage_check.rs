//! `lina-core storage check` (docs/design/storage-by-address.md, "Backup and restore"): after a restore, the DB, the
//! forge and the large-file store are checked against each other. It only reads and changes nothing, so its output is
//! the record of what was restored.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, SystemTime};

use chrono::{DateTime, SecondsFormat, Utc};
use lina_core::artifacts;
use lina_core::forge::{self, ForgeError};
use lina_core::large_files::{Address, Bucket, LargeFiles, Object, Pointer};
use lina_core::work::RunId;
use tokio::io::AsyncWriteExt as _;
use tokio::process::Command;
use tokio_postgres::{Config, NoTls};
use uuid::Uuid;

use crate::{DEFAULT_LARGE_FILES_REGION, Error, home, required};

/// A pointer is under this, so only smaller blobs of a history are read.
const POINTER_BELOW: usize = 200;

const NEWEST: &str =
    "SELECT greatest((SELECT max(at) FROM memory.events), (SELECT max(state_at) FROM work.runs))";

const ROWS: &str = "SELECT a.run_id, a.name, a.repo, a.commit, a.sha256, a.bytes, a.large,
        r.state IN ('rejected', 'cancelled')
    FROM work.artifacts a JOIN work.runs r USING (run_id)
    ORDER BY a.run_id, a.name";

struct Flags<'a> {
    forge: &'a str,
    large_files: Option<Address>,
    region: &'a str,
    snapshot: Option<&'a str>,
}

fn parse<'a>(flags: &[&'a str]) -> Result<Flags<'a>, Error> {
    let mut forge = None;
    let mut large_files = None;
    let mut region = DEFAULT_LARGE_FILES_REGION;
    let mut snapshot = None;
    for pair in flags.chunks(2) {
        let &[flag, value] = pair else {
            return Err(Error::Usage);
        };
        match flag {
            "--forge" => forge = Some(value),
            "--large-files" => large_files = Some(Address::parse(value).ok_or(Error::Usage)?),
            "--large-files-region" => region = value,
            "--snapshot" => snapshot = Some(value),
            _ => return Err(Error::Usage),
        }
    }
    Ok(Flags {
        forge: forge.ok_or(Error::Usage)?,
        large_files,
        region,
        snapshot,
    })
}

/// One row of `work.artifacts`.
struct Row {
    run: Uuid,
    name: String,
    /// The repository and the commit, which a row has both of or neither.
    committed: Option<(String, String)>,
    sha256: Vec<u8>,
    bytes: i64,
    large: bool,
    /// Its run was rejected or cancelled, so the removal pass removes its file while it has no commit.
    ended: bool,
}

/// What the check reads of the DB.
struct Db {
    newest: Option<SystemTime>,
    areas: Vec<String>,
    /// Areas a goal names now. An inventory name that is not among them may have no repository.
    current: Vec<String>,
    rows: Vec<Row>,
}

const CURRENT_AREAS: &str = "SELECT DISTINCT area FROM work.goals WHERE area IS NOT NULL";

async fn read_db(dsn: &str) -> Result<Db, Error> {
    let mut config: Config = dsn.parse().map_err(|_| Error::Connect)?;
    config.connect_timeout(Duration::from_secs(10));
    let (client, connection) = config.connect(NoTls).await.map_err(|_| Error::Connect)?;
    tokio::spawn(connection);
    let newest = client.query_one(NEWEST, &[]).await?.get(0);
    let current = client.query(CURRENT_AREAS, &[]).await?;
    let areas = client.query(lina_core::work::AREA_REPOS, &[]).await?;
    let rows = client.query(ROWS, &[]).await?;
    Ok(Db {
        newest,
        current: current.iter().map(|row| row.get(0)).collect(),
        areas: areas.iter().map(|row| row.get(0)).collect(),
        rows: rows
            .iter()
            .map(|row| Row {
                run: row.get(0),
                name: row.get(1),
                committed: row.get::<_, Option<String>>(2).zip(row.get(3)),
                sha256: row.get(4),
                bytes: row.get(5),
                large: row.get(6),
                ended: row.get(7),
            })
            .collect(),
    })
}

/// One git command in `dir` with `input` on its stdin; its stdout.
async fn git(dir: &Path, args: &[&str], input: &[u8]) -> Result<Vec<u8>, ForgeError> {
    let mut child = Command::new("git")
        .current_dir(dir)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let mut stdin = child.stdin.take().expect("stdin is piped");
    // Written while the output is read: git answers a batch line by line, and two full pipes would stop both sides.
    let (written, output) = tokio::join!(
        async move { stdin.write_all(input).await },
        child.wait_with_output()
    );
    let output = output?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(ForgeError::Git(args[0].to_owned(), stderr));
    }
    written?;
    Ok(output.stdout)
}

/// A pointer of a repository's history, with the first path and commit that have it.
struct Found {
    pointer: Pointer,
    path: String,
    commit: String,
}

/// What the check reads of one Desk repository.
struct Repo {
    name: String,
    /// The default branch's commit and that commit's time; None while the repository is empty.
    head: Option<(String, i64)>,
    commits: HashSet<String>,
    pointers: Vec<Found>,
}

impl Repo {
    /// A pointer of the brain repository lives in the second bucket, any other in the first.
    fn bucket(&self) -> Bucket {
        if self.name == forge::BRAIN {
            Bucket::Brain
        } else {
            Bucket::Files
        }
    }
}

/// The pointers in every commit of HEAD, one for each blob.
async fn pointers(dir: &Path) -> Result<Vec<Found>, ForgeError> {
    // Oldest first, and a merge against its first parent, so a blob that only a merge brought in is seen too.
    let args = [
        "log",
        "--reverse",
        "--topo-order",
        "--diff-merges=first-parent",
        "--no-renames",
        "--root",
        "--raw",
        "--no-abbrev",
        "-z",
        "--format=%H",
        "HEAD",
        "--",
    ];
    let log = git(dir, &args, &[]).await?;
    let mut seen = HashSet::new();
    let (mut blobs, mut ids) = (Vec::new(), String::new());
    let mut commit = String::new();
    let mut tokens = log.split(|&byte| byte == 0);
    while let Some(token) = tokens.next() {
        // A commit's id, or `:<old mode> <new mode> <old> <new> <status>` with its path as the next token.
        let token = String::from_utf8_lossy(token.strip_prefix(b"\n").unwrap_or(token));
        let Some(change) = token.strip_prefix(':') else {
            commit = token.into_owned();
            continue;
        };
        let path = String::from_utf8_lossy(tokens.next().unwrap_or_default()).into_owned();
        let mut fields = change.split(' ');
        let (Some(mode), Some(blob)) = (fields.nth(1), fields.nth(1)) else {
            continue;
        };
        // Only a mode of 100 is a file.
        if mode.starts_with("100") && seen.insert(blob.to_owned()) {
            ids.push_str(blob);
            ids.push('\n');
            blobs.push((blob.to_owned(), path, commit.clone()));
        }
    }
    let sizes = git(
        dir,
        &["cat-file", "--batch-check=%(objectsize)"],
        ids.as_bytes(),
    )
    .await?;
    let small: Vec<_> = blobs
        .into_iter()
        .zip(String::from_utf8_lossy(&sizes).lines())
        .filter_map(|(blob, size)| Some((blob, size.parse::<usize>().ok()?)))
        .filter(|(_, size)| *size < POINTER_BELOW)
        .collect();
    let ids: String = small
        .iter()
        .map(|((blob, ..), _)| format!("{blob}\n"))
        .collect();
    let contents = git(dir, &["cat-file", "--batch=%(objectsize)"], ids.as_bytes()).await?;
    let mut rest = contents.as_slice();
    let mut found = Vec::new();
    for ((_, path, commit), size) in small {
        // `<size>\n<contents>\n`
        let start = size.to_string().len() + 1;
        let pointer = Pointer::parse(&rest[start..start + size]);
        rest = &rest[start + size + 1..];
        found.extend(pointer.map(|pointer| Found {
            pointer,
            path,
            commit,
        }));
    }
    Ok(found)
}

/// Reads `name` from a whole bare clone of it at `dir`.
async fn read_repo(url: &str, dir: &Path, name: String) -> Result<Repo, ForgeError> {
    std::fs::create_dir_all(dir)?;
    git(dir, &["clone", "--quiet", "--bare", "--", url, "."], &[]).await?;
    let listed = git(dir, &["rev-list", "--all"], &[]).await?;
    let commits = String::from_utf8_lossy(&listed)
        .lines()
        .map(str::to_owned)
        .collect();
    let mut repo = Repo {
        name,
        head: None,
        commits,
        pointers: Vec::new(),
    };
    let verify = ["rev-parse", "--quiet", "--verify", "HEAD^{commit}"];
    // An unborn branch: no head and no history.
    if git(dir, &verify, &[]).await.is_err() {
        return Ok(repo);
    }
    let head = git(dir, &["log", "-1", "--format=%H %ct", "HEAD", "--"], &[]).await?;
    repo.head = String::from_utf8_lossy(&head)
        .trim()
        .split_once(' ')
        .and_then(|(commit, at)| Some((commit.to_owned(), at.parse().ok()?)));
    repo.pointers = pointers(dir).await?;
    Ok(repo)
}

/// The Desk repositories the forge has: the inbox, the brain repository when the forge has it, and the areas. Their
/// clones are in `scratch`.
async fn read_forge(
    url: &str,
    areas: &[String],
    current: &[String],
    scratch: &Path,
) -> Result<Vec<Repo>, Error> {
    let areas = areas
        .iter()
        .map(String::as_str)
        .filter(|area| ![forge::INBOX, forge::BRAIN].contains(area));
    let mut repos = Vec::new();
    for (n, name) in [forge::INBOX, forge::BRAIN]
        .into_iter()
        .chain(areas)
        .enumerate()
    {
        let dir = scratch.join(n.to_string());
        match read_repo(&url.replace("{repo}", name), &dir, name.to_owned()).await {
            Ok(repo) => repos.push(repo),
            // The brain is optional, and so is an area the last goal left before its repository existed.
            // The inbox is not: a Desk that holds only the inbox must still be read.
            Err(error)
                if forge::repository_absent(&error)
                    && name != forge::INBOX
                    && (name == forge::BRAIN || !current.iter().any(|one| one == name)) => {}
            Err(error) => return Err(Error::Storage(format!("the forge: {name}: {error}"))),
        }
    }
    Ok(repos)
}

/// [`read_forge`] in a scratch folder of the LINA home, where the forge's other clones are, removed however it ended.
async fn clone_forge(
    url: &str,
    areas: &[String],
    current: &[String],
    home: &Path,
) -> Result<Vec<Repo>, Error> {
    let scratch = home.join("forge").join(Uuid::new_v4().to_string());
    let repos = read_forge(url, areas, current, &scratch).await;
    let _ = std::fs::remove_dir_all(&scratch);
    repos
}

/// What the large-file store lists of its two buckets.
#[derive(Default)]
struct Held {
    files: Vec<Object>,
    brain: Vec<Object>,
}

impl Held {
    async fn list(store: &LargeFiles) -> Result<Self, Error> {
        let list = async |bucket| {
            store
                .list(bucket)
                .await
                .map_err(|error| Error::Storage(format!("the {} bucket: {error}", word(bucket))))
        };
        Ok(Self {
            files: list(Bucket::Files).await?,
            brain: list(Bucket::Brain).await?,
        })
    }

    fn bucket(&self, bucket: Bucket) -> &[Object] {
        match bucket {
            Bucket::Files => &self.files,
            Bucket::Brain => &self.brain,
        }
    }

    /// The (key, size) of each object of the bucket.
    fn keys(&self, bucket: Bucket) -> HashSet<(&str, u64)> {
        self.bucket(bucket)
            .iter()
            .map(|object| (object.key.as_str(), object.size))
            .collect()
    }
}

fn word(bucket: Bucket) -> &'static str {
    match bucket {
        Bucket::Files => "files",
        Bucket::Brain => "brain",
    }
}

fn hex(sha256: &[u8]) -> String {
    sha256.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn rfc3339(time: DateTime<Utc>) -> String {
    time.to_rfc3339_opts(SecondsFormat::Secs, true)
}

fn epoch(seconds: i64) -> String {
    rfc3339(DateTime::from_timestamp(seconds, 0).unwrap_or_default())
}

/// The rows whose commit the forge lacks, and the rows with no commit whose file is neither staged nor, for a large
/// file, in the store. Staging is not backed up, so a restore can lose it. A rejected or cancelled run's file with no
/// commit is left out: the removal pass removes it on purpose.
fn lost_rows(rows: &[Row], repos: &[Repo], held: &Held, home: &Path) -> Result<Vec<String>, Error> {
    let files = held.keys(Bucket::Files);
    let mut lost = Vec::new();
    for row in rows {
        let there = match &row.committed {
            Some((repo, commit)) => repos
                .iter()
                .any(|had| had.name == *repo && had.commits.contains(commit)),
            None if row.ended => true,
            None if row.large => {
                files.contains(&(hex(&row.sha256).as_str(), row.bytes.cast_unsigned()))
            }
            None => artifacts::blob(home, RunId(row.run), &row.sha256).try_exists()?,
        };
        if !there {
            let (repo, commit) = row
                .committed
                .as_ref()
                .map_or(("-", "-"), |(repo, commit)| (repo, commit));
            lost.push(format!("{}\t{}\t{repo}\t{commit}", row.run, row.name));
        }
    }
    Ok(lost)
}

/// The pointers whose bucket has no object of their hash and size.
fn lost_pointers(repos: &[Repo], held: &Held) -> Vec<String> {
    let mut lost = Vec::new();
    for repo in repos {
        let keys = held.keys(repo.bucket());
        for found in &repo.pointers {
            let key = found.pointer.sha256.to_string();
            if !keys.contains(&(key.as_str(), found.pointer.size)) {
                lost.push(format!("{}\t{}\t{}", repo.name, found.path, found.commit));
            }
        }
    }
    lost
}

/// The objects no pointer of their bucket names, each with the runs whose rows still name it.
fn unnamed(rows: &[Row], repos: &[Repo], held: &Held) -> Vec<String> {
    let mut runs: HashMap<String, Vec<String>> = HashMap::new();
    for row in rows.iter().filter(|row| row.large) {
        let named = runs.entry(hex(&row.sha256)).or_default();
        let run = row.run.to_string();
        if !named.contains(&run) {
            named.push(run);
        }
    }
    let mut lines = Vec::new();
    for bucket in [Bucket::Files, Bucket::Brain] {
        let named: HashSet<String> = repos
            .iter()
            .filter(|repo| repo.bucket() == bucket)
            .flat_map(|repo| &repo.pointers)
            .map(|found| found.pointer.sha256.to_string())
            .collect();
        for object in held.bucket(bucket) {
            if named.contains(&object.key) {
                continue;
            }
            // A run's large file is always in the first bucket.
            let by = runs
                .get(&object.key)
                .filter(|_| bucket == Bucket::Files)
                .map_or_else(|| "-".to_owned(), |runs| runs.join(","));
            lines.push(format!(
                "{}\t{}\t{}\t{}\t{by}",
                word(bucket),
                object.key,
                object.size,
                epoch(object.modified)
            ));
        }
    }
    lines
}

fn print_list(heading: &str, lines: &[String]) {
    println!("{heading}");
    for line in lines {
        println!("{line}");
    }
}

pub async fn run(flags: &[&str]) -> Result<(), Error> {
    let flags = parse(flags)?;
    let dsn = required("LINA_STORE_DSN")?;
    let store = match flags.large_files {
        Some(address) => Some(LargeFiles::new(
            address,
            None,
            flags.region,
            required("LINA_LARGE_FILES_KEY_ID")?,
            required("LINA_LARGE_FILES_SECRET")?,
        )),
        None => None,
    };
    let home = home()?;
    // The DB first and the store last: an object arrives before the row or the pointer that names it.
    let db = read_db(&dsn).await?;
    let repos = clone_forge(flags.forge, &db.areas, &db.current, &home).await?;
    let held = match &store {
        Some(store) => Held::list(store).await?,
        None => Held::default(),
    };
    let rows = lost_rows(&db.rows, &repos, &held, &home)?;
    let pointers = lost_pointers(&repos, &held);

    println!("snapshot {}", flags.snapshot.unwrap_or("-"));
    let newest = db
        .newest
        .map_or_else(|| "-".to_owned(), |at| rfc3339(at.into()));
    println!("db {newest}");
    for repo in &repos {
        match &repo.head {
            Some((commit, at)) => println!("head {} {commit} {}", repo.name, epoch(*at)),
            None => println!("head {} -", repo.name),
        }
    }
    print_list("rows whose commit the forge lacks", &rows);
    print_list("pointers whose object the store lacks", &pointers);
    print_list(
        "objects no pointer names",
        &unnamed(&db.rows, &repos, &held),
    );
    if rows.is_empty() && pointers.is_empty() {
        Ok(())
    } else {
        Err(Error::CheckFound)
    }
}
