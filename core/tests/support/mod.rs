//! A throwaway store for each test binary, bootstrapped as a real install bootstraps it, and one database for each
//! test made from it. The store is a temporary cluster of the machine's own Postgres when that Postgres has the
//! vector extension, as on the project's runners, which have no Docker; otherwise a container of the tests' own image
//! (`postgres-image`), or of the installed one when asked for by name. Either way it has to be that image's major version.

use std::env;
use std::ffi::OsStr;
use std::fs;
use std::io::Write;
use std::net::TcpListener;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{self, Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Once, OnceLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[allow(dead_code, reason = "the test binaries use the parts they need")]
pub mod s3;

use rustix::io::Errno;
use rustix::process::{Pid, setpgid, test_kill_process};

/// Every column of the whole store that holds the text `$1`, read from the catalog: each one of a text, JSON or search
/// type, also in an array, whatever schema a later migration puts it in. A search vector holds its words in small letters.
#[allow(dead_code, reason = "the test binaries use the parts they need")]
pub const HOLDERS: &str = "SELECT format('%s.%s.%s', n.nspname, c.relname, a.attname)
    FROM pg_attribute AS a JOIN pg_class AS c ON c.oid = a.attrelid JOIN pg_namespace AS n ON n.oid = c.relnamespace
        JOIN pg_type AS t ON t.oid = a.atttypid
        LEFT JOIN pg_type AS e ON e.oid = CASE t.typtype WHEN 'd' THEN t.typbasetype ELSE t.typelem END
    WHERE c.relkind IN ('r', 'm') AND a.attnum > 0 AND NOT a.attisdropped
        AND n.nspname <> 'information_schema' AND n.nspname !~ '^pg_'
        AND ('S' IN (t.typcategory, e.typcategory) OR t.typname IN ('json', 'jsonb', 'tsvector') OR e.typname IN ('json', 'jsonb'))
        AND (xpath('/row/n/text()', query_to_xml(format('SELECT count(*) AS n FROM %I.%I WHERE strpos(%I::text, %L) > 0',
            n.nspname, c.relname, a.attname, CASE t.typname WHEN 'tsvector' THEN lower($1::text) ELSE $1::text END),
            false, true, '')))[1]::text <> '0'
    ORDER BY 1";

const OWNER_PASSWORD: &str = "owner";
const APP_PASSWORD: &str = "app";
/// A binary runs a test per CPU at once, each with a core that may hold its lock and a pool of 8 connections, and its
/// background tasks grow that pool; Postgres's default of 100 runs out on a machine of many CPUs.
const MAX_CONNECTIONS: &str = "max_connections=400";

enum Postgres {
    /// A cluster of the machine's Postgres whose tools are in this bin directory.
    Local {
        bin: PathBuf,
    },
    Container {
        name: String,
    },
}

struct Store {
    postgres: Postgres,
    port: String,
    // The pipe closes when this process ends, and that is what wakes the child.
    _watchdog: Child,
}

static STORE: OnceLock<Store> = OnceLock::new();

fn output(command: &mut Command) -> Output {
    command
        .output()
        .unwrap_or_else(|error| panic!("could not run {command:?}: {error}"))
}

/// macOS refuses to start Postgres when the locale is empty ("postmaster became multithreaded during
/// startup"). `en_US.UTF-8` is on the macOS runners. A Linux host may only have `C.UTF-8`, and `initdb`
/// rejects a locale that is not installed.
fn postgres_locale() -> &'static str {
    static LOCALE: OnceLock<String> = OnceLock::new();
    LOCALE
        .get_or_init(|| {
            let listed = Command::new("locale")
                .arg("-a")
                .output()
                .ok()
                .filter(|output| output.status.success())
                .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
                .unwrap_or_default();
            let names: Vec<&str> = listed
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .collect();
            for wanted in ["en_US.UTF-8", "en_US.utf8", "C.UTF-8", "C.utf8", "C"] {
                if let Some(found) = names.iter().find(|name| name.eq_ignore_ascii_case(wanted)) {
                    return (*found).to_string();
                }
            }
            // `locale` missing: keep the locale the macOS runners have.
            "en_US.UTF-8".to_string()
        })
        .as_str()
}

fn localized(command: &mut Command) -> &mut Command {
    let locale = postgres_locale();
    // An inherited LANGUAGE would translate the server's log, which start_cluster reads.
    command
        .env("LANG", locale)
        .env("LC_ALL", locale)
        .env_remove("LANGUAGE")
}

fn run(command: &mut Command) -> String {
    let output = output(command);
    assert!(
        output.status.success(),
        "{command:?} failed:\n{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

/// Whether process `pid` still runs `command`. A dead child nobody reaped does not, nor does another process that got the
/// number, so `command` must be one no other process runs. macOS has no `/proc`; both systems have this `ps`.
#[allow(dead_code)]
pub fn runs(pid: &str, command: &str) -> bool {
    let listed = output(Command::new("ps").args(["-ww", "-o", "stat=", "-o", "args=", "-p", pid]));
    let line = String::from_utf8_lossy(&listed.stdout);
    line.trim()
        .split_once(char::is_whitespace)
        .is_some_and(|(state, args)| !state.starts_with('Z') && args.trim() == command)
}

fn docker(args: &[&str]) -> Command {
    let mut command = Command::new("docker");
    command.args(args);
    command
}

fn owner_dsn(port: &str, database: &str) -> String {
    format!("host=127.0.0.1 port={port} user=lina password={OWNER_PASSWORD} dbname={database}")
}

/// The tests' own pin. An installed store stays on the image of storage/postgres/compose.yaml, because a new major
/// version does not open its data.
const IMAGE: &str = include_str!("postgres-image").trim_ascii();

/// `LINA_TEST_POSTGRES=installed` asks for the image an installed LINA runs. It ends when LINA is built anew on Psyche,
/// and does not go to Psyche's repository.
fn installed() -> bool {
    match env::var("LINA_TEST_POSTGRES") {
        Ok(name) => {
            assert_eq!(name, "installed", "LINA_TEST_POSTGRES names no known image");
            true
        }
        Err(_) => false,
    }
}

fn pinned() -> &'static str {
    if !installed() {
        return IMAGE;
    }
    include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../storage/postgres/compose.yaml"
    ))
    .lines()
    .find_map(|line| line.trim().strip_prefix("image: "))
    .unwrap()
}

/// On CI, `LINA_TEST_IMAGE` names the pinned image already on the runner (scripts/ci/test_image.py checks its digest),
/// so a test never pulls it.
fn image() -> String {
    env::var("LINA_TEST_IMAGE").unwrap_or_else(|_| pinned().to_owned())
}

fn initdb() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(1)
        .unwrap()
        .join("storage/postgres/initdb")
}

fn watchdog<S: AsRef<OsStr>>(script: &str, args: &[S]) -> Child {
    // An absolute path, so a PATH without sh still lets the missing docker be the reported failure.
    let mut watchdog = Command::new("/bin/sh");
    watchdog
        .args(["-c", script, "sh"])
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .env("LANG", postgres_locale())
        .env("LC_ALL", postgres_locale());
    // A terminal interrupt or a job kill signals this process's whole group. The child that removes the
    // store has to be outside that group, or it dies before the removal and the store stays up.
    unsafe {
        // SAFETY: setpgid is a plain syscall on integers, safe between fork and exec.
        watchdog.pre_exec(|| Ok(setpgid(None, None)?));
    }
    watchdog
        .spawn()
        .unwrap_or_else(|error| panic!("could not run {watchdog:?}: {error}"))
}

/// The pid recorded in a container name this helper minted (`lina-core-test-<pid>-<nanos>`).
fn test_container_pid(name: &str) -> Option<u32> {
    let rest = name.strip_prefix("lina-core-test-")?;
    let (pid, started) = rest.split_once('-')?;
    if started.is_empty() || !started.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    pid.parse().ok()
}

/// `ESRCH` is the only answer that means the owner is gone. A permission error means the pid exists
/// and may belong to a live run, so that container stays.
fn owner_is_dead(pid: u32) -> bool {
    let Ok(raw) = i32::try_from(pid) else {
        return false;
    };
    let Some(pid) = Pid::from_raw(raw) else {
        return false;
    };
    matches!(test_kill_process(pid), Err(Errno::SRCH))
}

/// Removes containers a dead run left. A name that carries this process's own id is one too: this runs
/// before the run starts its container, so that name can only be a pid reused from a dead run.
fn reap_dead_containers() {
    let listed = run(&mut docker(&[
        "ps",
        "--all",
        "--filter",
        "name=^lina-core-test-",
        "--format",
        "{{.Names}}",
    ]));
    for name in listed.lines() {
        let Some(pid) = test_container_pid(name) else {
            continue;
        };
        if pid == process::id() || owner_is_dead(pid) {
            output(&mut docker(&["rm", "--force", name]));
        }
    }
}

/// Uses `pg_config --bindir` so a Postgres bin directory off PATH still works when `pgvector` is installed.
fn local_postgres() -> Option<PathBuf> {
    let output = Command::new("pg_config")
        .args(["--bindir", "--sharedir"])
        .output()
        .ok()?;
    let stdout = String::from_utf8(output.stdout).ok()?;
    let (bin, share) = stdout.trim_end().split_once('\n')?;
    Path::new(share)
        .join("extension/vector.control")
        .is_file()
        .then(|| PathBuf::from(bin))
}

impl Store {
    /// Every store is made here, so none runs on a PostgreSQL of another major version than the tests asked for, or
    /// with the client programs of another one, which the core and some tests find on PATH.
    fn new(postgres: Postgres, port: String, watchdog: Child) -> Self {
        let store = Self {
            postgres,
            port,
            _watchdog: watchdog,
        };
        let version = run(store
            .client("psql")
            .args(["-XAtc", "SHOW server_version", "postgres"]));
        let fits = |version: &str| {
            let major = version.split('.').next().unwrap();
            pinned().contains(&format!("-pg{major}-"))
        };
        assert!(
            fits(&version),
            "the tests need the PostgreSQL of {}, and this one is {version}",
            pinned()
        );
        // Without one, a test that needs it fails with the core's own message.
        if let Ok(client) = Command::new("pg_dump").arg("--version").output() {
            let client = String::from_utf8(client.stdout).unwrap();
            let version = client.split_whitespace().nth(2).unwrap_or_default();
            assert!(
                fits(version),
                "the tests need the client programs of {}, and pg_dump on PATH is {version:?}: scripts/ci/test_image.py takes them out of the image",
                pinned()
            );
        }
        store
    }

    /// A client tool such as createdb, run against this store as the superuser lina.
    fn client(&self, tool: &str) -> Command {
        match &self.postgres {
            Postgres::Local { bin } => {
                let mut command = Command::new(bin.join(tool));
                command.args(["--host", "127.0.0.1", "--port", &self.port]);
                command.args(["--username", "lina"]);
                command
            }
            Postgres::Container { name } => docker(&["exec", name, tool, "--username", "lina"]),
        }
    }

    /// Runs a shell line where this store's client tools are, connecting as the superuser lina; it must succeed.
    fn sh(&self, line: &str) {
        let mut command = match &self.postgres {
            Postgres::Local { bin } => {
                let path = format!("{}:{}", bin.display(), env::var("PATH").unwrap_or_default());
                let mut command = Command::new("/bin/sh");
                command
                    .args(["-c", line])
                    .envs([("PATH", path.as_str()), ("PGPORT", self.port.as_str())])
                    .envs([("PGHOST", "127.0.0.1"), ("PGUSER", "lina")]);
                command
            }
            Postgres::Container { name } => {
                docker(&["exec", "--env", "PGUSER=lina", name, "sh", "-c", line])
            }
        };
        run(&mut command);
    }

    #[allow(dead_code)]
    fn dump(&self, database: &str) -> Vec<u8> {
        let mut command = self.client("pg_dump");
        command.args(["--format=custom", database]);
        let output = output(&mut command);
        assert!(
            output.status.success(),
            "{command:?} failed:\n{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        output.stdout
    }

    #[allow(dead_code)]
    fn restore(&self, database: &str, dump: &[u8]) {
        run(self.client("dropdb").args(["--force", database]));
        let mut command = match &self.postgres {
            Postgres::Local { bin } => {
                let mut command = Command::new(bin.join("pg_restore"));
                command.args(["--host", "127.0.0.1", "--port", &self.port]);
                command.args(["--username", "lina"]);
                command
            }
            Postgres::Container { name } => {
                docker(&["exec", "-i", name, "pg_restore", "--username", "lina"])
            }
        };
        command
            .args(["--create", "--exit-on-error", "--dbname", "postgres"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command
            .spawn()
            .unwrap_or_else(|error| panic!("could not run {command:?}: {error}"));
        let mut stdin = child.stdin.take().unwrap();
        let (output, wrote) = thread::scope(|scope| {
            let writer = scope.spawn(move || stdin.write_all(dump));
            let output = child
                .wait_with_output()
                .unwrap_or_else(|error| panic!("could not wait on {command:?}: {error}"));
            let wrote = writer.join().unwrap();
            (output, wrote)
        });
        assert!(
            output.status.success(),
            "{command:?} failed:\n{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        wrote.unwrap();
    }
}

/// The folder that holds the test clusters: `LINA_TEST_PG_ROOT` when it is set, otherwise cargo's temporary folder
/// in the target directory. A self-hosted runner sets it to a memory-backed folder, so the clusters write nothing to
/// its disk, as on GitHub's runners, where the store runs in a container on tmpfs.
fn cluster_root() -> PathBuf {
    env::var_os("LINA_TEST_PG_ROOT")
        .filter(|root| !root.is_empty())
        .map_or_else(|| PathBuf::from(env!("CARGO_TARGET_TMPDIR")), PathBuf::from)
}

/// A port nothing listens on now. Another process may take it before its user does.
pub fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// How many ports a cluster is started on before its test fails.
const PORTS: usize = 5;

/// Starts the cluster in `dir` on a port from `ports` and returns that port. Postgres cannot choose a free port itself,
/// so one that was taken since it was chosen is replaced; any other failure ends the test at once. Each failed start
/// prints the server's log, which is removed with the cluster.
fn start_cluster(bin: &Path, dir: &Path, mut ports: impl FnMut() -> u16) -> String {
    for attempt in 1..=PORTS {
        let port = ports();
        // No unix socket, so the length of the checkout's path never matters. The cluster is thrown away, so its WAL
        // serves no replica, holds no full-page images and is never zero-filled: on a runner whose disk holds the
        // cluster, that WAL was much of what a test run wrote.
        let options = format!(
            "-c listen_addresses=127.0.0.1 -c port={port} -c unix_socket_directories='' -c fsync=off -c {MAX_CONNECTIONS} -c wal_level=minimal -c max_wal_senders=0 -c full_page_writes=off"
        );
        let log = dir.join(format!("log-{attempt}"));
        let mut command = Command::new(bin.join("pg_ctl"));
        command
            .args(["-w", "-o", &options, "-D"])
            .arg(dir.join("data"))
            .arg("-l")
            .arg(&log)
            .arg("start");
        let started = output(localized(&mut command));
        if started.status.success() {
            return port.to_string();
        }
        let said = fs::read(&log).map_or_else(
            |error| format!("no log: {error}"),
            |said| String::from_utf8_lossy(&said).into_owned(),
        );
        let failure = format!(
            "{command:?} failed:\n{}{}the server's log:\n{said}",
            String::from_utf8_lossy(&started.stdout),
            String::from_utf8_lossy(&started.stderr)
        );
        let taken = said.contains("Address already in use");
        assert!(taken && attempt < PORTS, "{failure}");
        eprintln!("{failure}");
    }
    unreachable!("the last attempt returns or panics")
}

fn start_local(bin: PathBuf, name: &str, ports: impl FnMut() -> u16) -> Store {
    let dir = cluster_root().join(name);
    let data = dir.join("data");
    let watchdog = watchdog(
        r#"cat >/dev/null; "$1/pg_ctl" -D "$2/data" -m immediate stop; rm -rf "$2""#,
        &[bin.as_os_str(), dir.as_os_str()],
    );

    run(localized(
        Command::new(bin.join("initdb"))
            .args([
                "-U",
                "lina",
                "--auth=trust",
                "-E",
                "UTF8",
                "--no-sync",
                "-D",
            ])
            .arg(&data),
    ));
    let port = start_cluster(&bin, &dir, ports);

    // The script calls psql by name.
    let path = format!("{}:{}", bin.display(), env::var("PATH").unwrap_or_default());
    let store = Store::new(Postgres::Local { bin }, port, watchdog);
    run(store.client("createdb").arg("lina"));
    run(Command::new("sh")
        .arg(initdb().join("10-lina-store.sh"))
        .envs([
            ("POSTGRES_USER", "lina"),
            ("POSTGRES_DB", "lina"),
            ("LINA_APP_PASSWORD", APP_PASSWORD),
            ("PGHOST", "127.0.0.1"),
            ("PGPORT", &store.port),
            ("PATH", &path),
        ]));
    store
}

fn start_container(name: String) -> Store {
    // Once for the process: a later store's reaping would take this process's earlier container for a dead run's.
    static REAPED: Once = Once::new();
    REAPED.call_once(reap_dead_containers);
    let watchdog = watchdog(r#"cat >/dev/null; docker rm --force "$1""#, &[&name]);
    let image = image();

    // Each image's volume: PostgreSQL 18 moved it up one folder.
    let volume = if installed() {
        "/var/lib/postgresql/data"
    } else {
        "/var/lib/postgresql"
    };
    run(docker(&["run", "--detach", "--rm", "--name", &name])
        .args(["--publish", "127.0.0.1::5432"])
        .args(["--tmpfs", volume])
        .args(["-e", "POSTGRES_USER=lina", "-e", "POSTGRES_DB=lina"])
        .args(["-e", &format!("POSTGRES_PASSWORD={OWNER_PASSWORD}")])
        .args(["-e", &format!("LINA_APP_PASSWORD={APP_PASSWORD}")])
        .arg("--volume")
        .arg(format!(
            "{}:/docker-entrypoint-initdb.d:ro",
            initdb().display()
        ))
        .args([
            image.as_str(),
            "postgres",
            "-c",
            "fsync=off",
            "-c",
            MAX_CONNECTIONS,
        ]));
    let published = run(&mut docker(&["port", &name, "5432/tcp"]));
    let port = published.trim().rsplit_once(':').unwrap().1.to_owned();

    // The bootstrap server listens on its unix socket only, so TCP answers once initdb.d has run.
    let deadline = Instant::now() + Duration::from_secs(60);
    let ready = [
        "exec",
        &name,
        "pg_isready",
        "--host",
        "127.0.0.1",
        "--username",
        "lina",
        "--dbname",
        "lina",
    ];
    while !output(&mut docker(&ready)).status.success() {
        if Instant::now() > deadline {
            let logs = output(&mut docker(&["logs", &name]));
            panic!(
                "the store in {name} was not ready after 60 s:\n{}{}",
                String::from_utf8_lossy(&logs.stdout),
                String::from_utf8_lossy(&logs.stderr)
            );
        }
        thread::sleep(Duration::from_millis(200));
    }

    Store::new(Postgres::Container { name }, port, watchdog)
}

/// A name no other store can have: the pid separates processes, and the number after it rises on every call. The
/// clock supplies that number, so a pid reused from a dead run does not meet its leftover folder; the clock alone
/// ticks in whole microseconds on macOS, so two threads that read it together would get one number.
#[allow(dead_code)]
pub fn store_name() -> String {
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let now = u64::try_from(now.as_nanos()).unwrap();
    let mut number = 0;
    LAST.try_update(Ordering::Relaxed, Ordering::Relaxed, |last| {
        number = now.max(last + 1);
        Some(number)
    })
    .unwrap();
    format!("lina-core-test-{}-{number}", process::id())
}

/// A store as an install's first start leaves it, before any migration.
fn start() -> Store {
    let name = store_name();
    match local_postgres() {
        Some(bin) => start_local(bin, &name, free_port),
        None => start_container(name),
    }
}

fn migrate(store: &Store, database: &str) {
    run(Command::new(env!("CARGO_BIN_EXE_lina-core"))
        .arg("migrate")
        .env("LINA_STORE_OWNER_DSN", owner_dsn(&store.port, database)));
}

fn store() -> &'static Store {
    STORE.get_or_init(|| {
        let store = start();
        migrate(&store, "lina");
        store
    })
}

#[allow(dead_code)]
pub fn client_headers(client: &'static str) -> reqwest::header::HeaderMap {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        "x-lina-client",
        reqwest::header::HeaderValue::from_static(client),
    );
    headers
}

/// A store of its own that no migration has run on: what an install's first `lina-core migrate` meets. It is
/// removed when the test process ends.
#[allow(dead_code)]
pub struct Unmigrated(Store);

#[allow(dead_code)]
pub fn unmigrated() -> Unmigrated {
    Unmigrated(start())
}

/// The same store on a port from `ports`, or nothing on a machine whose stores are containers: there Docker chooses
/// the port as it takes it.
#[allow(dead_code)]
pub fn unmigrated_on(ports: impl FnMut() -> u16) -> Option<Unmigrated> {
    local_postgres().map(|bin| Unmigrated(start_local(bin, &store_name(), ports)))
}

#[allow(dead_code)]
impl Unmigrated {
    pub fn owner_dsn(&self, database: &str) -> String {
        owner_dsn(&self.0.port, database)
    }

    pub fn app_dsn(&self, database: &str) -> String {
        format!(
            "host=127.0.0.1 port={} user=lina_app password={APP_PASSWORD} dbname={database}",
            self.0.port
        )
    }

    /// Runs `lina-core migrate` on one of this store's databases; it must succeed.
    pub fn migrate(&self, database: &str) {
        migrate(&self.0, database);
    }

    /// Runs a shell line where this store's client tools are, connecting as the superuser lina; it must succeed.
    pub fn sh(&self, line: &str) {
        self.0.sh(line);
    }

    /// Takes a custom-format `pg_dump` of `database` from this cluster.
    pub fn dump(&self, database: &str) -> Vec<u8> {
        self.0.dump(database)
    }

    /// Drops `database` and restores a custom-format dump into this cluster with `--create --exit-on-error`.
    pub fn restore(&self, database: &str, dump: &[u8]) {
        self.0.restore(database, dump);
    }
}

/// Path to a sibling workspace binary (`lina-node`, `lina-telegram`) built alongside `lina-core`.
#[allow(dead_code)]
pub fn sibling_bin(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_lina-core"))
        .with_file_name(format!("{name}{}", std::env::consts::EXE_SUFFIX))
}

/// A fresh database holding the migrated store, with nothing written to it.
pub struct Database {
    store: &'static Store,
    name: String,
}

pub fn database(name: &str) -> Database {
    let store = store();
    // file_copy copies the template's files; the default strategy writes the whole template to the WAL as well.
    run(store
        .client("createdb")
        .args(["--template", "lina", "--strategy", "file_copy", name]));
    Database {
        store,
        name: name.to_owned(),
    }
}

impl Drop for Database {
    // Gone before the kernel writes most of its copied files out, so a test's database seldom reaches the disk.
    fn drop(&mut self) {
        output(self.store.client("dropdb").args(["--force", &self.name]));
    }
}

impl Database {
    pub fn app_dsn(&self) -> String {
        format!(
            "host=127.0.0.1 port={} user=lina_app password={APP_PASSWORD} dbname={}",
            self.store.port, self.name
        )
    }

    pub fn owner_dsn(&self) -> String {
        owner_dsn(&self.store.port, &self.name)
    }

    /// Runs a shell line where the client tools of this database's store are, connecting as the superuser lina; it
    /// must succeed.
    #[allow(dead_code)]
    pub fn sh(&self, line: &str) {
        self.store.sh(line);
    }

    /// Turns the owner's World switch on, from before any time a test uses: a new store has World off and refuses new
    /// World rows.
    #[allow(dead_code)]
    pub fn world_on(&self) {
        self.sh(&format!(
            "psql -qX -v ON_ERROR_STOP=1 -U lina -d {} -c \"SELECT world.set_enabled(true, '2000-01-01T00:00:00Z')\"",
            self.name
        ));
    }

    /// Runs the lina-core binary with the owner's and the app's connection strings of this database; it must succeed.
    /// Returns what it printed. A real-model check runs with a gateway key of its own, which the binary does not get: it
    /// would look for the tests' models there.
    pub fn lina_core(&self, args: &[&str]) -> String {
        run(Command::new(env!("CARGO_BIN_EXE_lina-core"))
            .args(args)
            .env_remove("MAGPIE_API_KEY")
            .env("LINA_STORE_OWNER_DSN", self.owner_dsn())
            .env("LINA_STORE_DSN", self.app_dsn()))
    }
}
