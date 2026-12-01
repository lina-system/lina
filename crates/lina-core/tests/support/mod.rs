//! A throwaway store for each test binary, in a container of the store's own image bootstrapped as a real
//! install bootstraps it, and one database for each test made from it.

use std::path::Path;
use std::process::{self, Child, Command, Output, Stdio};
use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const OWNER_PASSWORD: &str = "owner";
const APP_PASSWORD: &str = "app";

struct Container {
    name: String,
    port: String,
    // The pipe to its stdin closes when this process ends, however it ends; the watchdog then removes the container.
    _watchdog: Child,
}

static CONTAINER: OnceLock<Container> = OnceLock::new();

fn output(command: &mut Command) -> Output {
    command
        .output()
        .unwrap_or_else(|error| panic!("could not run {command:?}: {error}"))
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

fn docker(args: &[&str]) -> Command {
    let mut command = Command::new("docker");
    command.args(args);
    command
}

fn owner_dsn(port: &str, database: &str) -> String {
    format!("host=127.0.0.1 port={port} user=lina password={OWNER_PASSWORD} dbname={database}")
}

/// The db service's image line, so the tests always run the image the store runs.
fn image() -> &'static str {
    include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../services/store/compose.yaml"
    ))
    .lines()
    .find_map(|line| {
        line.trim()
            .strip_prefix("image: ")
            .filter(|image| image.starts_with("pgvector/pgvector:"))
    })
    .unwrap()
}

fn container() -> &'static Container {
    CONTAINER.get_or_init(|| {
        let started = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let name = format!("lina-core-test-{}-{}", process::id(), started.as_nanos());
        // An absolute path, so a PATH without sh still lets the missing docker be the reported failure.
        let mut watchdog = Command::new("/bin/sh");
        watchdog
            .args([
                "-c",
                r#"cat >/dev/null; docker rm --force "$1""#,
                "sh",
                &name,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let watchdog = watchdog
            .spawn()
            .unwrap_or_else(|error| panic!("could not run {watchdog:?}: {error}"));

        let initdb = Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(2)
            .unwrap()
            .join("services/store/initdb");
        run(docker(&["run", "--detach", "--rm", "--name", &name])
            .args(["--publish", "127.0.0.1::5432"])
            .args(["--tmpfs", "/var/lib/postgresql/data"])
            .args(["-e", "POSTGRES_USER=lina", "-e", "POSTGRES_DB=lina"])
            .args(["-e", &format!("POSTGRES_PASSWORD={OWNER_PASSWORD}")])
            .args(["-e", &format!("LINA_APP_PASSWORD={APP_PASSWORD}")])
            .args(["-e", "HONCHO_DB_PASSWORD=honcho"])
            .arg("--volume")
            .arg(format!(
                "{}:/docker-entrypoint-initdb.d:ro",
                initdb.display()
            ))
            .args([image(), "postgres", "-c", "fsync=off"]));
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

        run(Command::new(env!("CARGO_BIN_EXE_lina-core"))
            .arg("migrate")
            .env("LINA_STORE_OWNER_DSN", owner_dsn(&port, "lina")));

        Container {
            name,
            port,
            _watchdog: watchdog,
        }
    })
}

/// A fresh database holding the migrated store, with nothing written to it.
pub struct Database {
    container: &'static Container,
    name: String,
}

pub fn database(name: &str) -> Database {
    let container = container();
    run(&mut docker(&[
        "exec",
        &container.name,
        "createdb",
        "--username",
        "lina",
        "--template",
        "lina",
        name,
    ]));
    Database {
        container,
        name: name.to_owned(),
    }
}

impl Database {
    pub fn app_dsn(&self) -> String {
        format!(
            "host=127.0.0.1 port={} user=lina_app password={APP_PASSWORD} dbname={}",
            self.container.port, self.name
        )
    }

    /// Runs the lina-core binary as the store owner of this database; it must succeed.
    pub fn lina_core(&self, args: &[&str]) {
        run(Command::new(env!("CARGO_BIN_EXE_lina-core"))
            .args(args)
            .env(
                "LINA_STORE_OWNER_DSN",
                owner_dsn(&self.container.port, &self.name),
            ));
    }
}
