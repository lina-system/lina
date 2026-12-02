//! `lina-core serve` against a test database and a mock magpie, for the tests that talk to it over its paths.

use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{self, Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::magpie::Magpie;
use crate::support::Database;

pub const TOKEN: &str = "synthetic-app-token";
pub const KEY: &str = "synthetic-magpie-key";

/// `lina-core serve` on a port it chose itself, killed when dropped.
pub struct Core {
    child: Child,
    pub agents: String,
    stderr: Arc<Mutex<Vec<String>>>,
}

/// `lina-core serve` against this database and magpie, with nothing set on where its output goes.
pub fn command(database: &Database, magpie: &Magpie) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_lina-core"));
    command
        .args(["serve", "--listen", "127.0.0.1:0"])
        .env("LINA_HOME", home())
        .env("LINA_STORE_DSN", database.app_dsn())
        .env("LINA_APP_TOKEN", TOKEN)
        .env("MAGPIE_API_KEY", KEY)
        .env("MAGPIE_BASE_URL", magpie.base_url());
    command
}

/// A fresh LINA_HOME with no MCP server: a home without an mcp.json would get one that reaches the internet.
fn home() -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let next = NEXT.fetch_add(1, Ordering::Relaxed);
    let home =
        Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("core-home-{}-{next}", process::id()));
    let _ = fs::remove_dir_all(&home);
    fs::create_dir_all(&home).unwrap();
    fs::write(home.join("mcp.json"), r#"{"mcpServers":{}}"#).unwrap();
    home
}

impl Core {
    pub fn start(database: &Database, magpie: &Magpie) -> Self {
        Self::start_with(database, magpie, &[])
    }

    /// A core with these variables set on top of the test's own environment.
    pub fn start_with(database: &Database, magpie: &Magpie, vars: &[(&str, &str)]) -> Self {
        Self::launch(database, magpie, vars, &[])
    }

    /// A core started with these arguments after `serve --listen`.
    #[allow(
        dead_code,
        reason = "not every test binary passes extra serve arguments"
    )]
    pub fn start_with_args(database: &Database, magpie: &Magpie, args: &[&str]) -> Self {
        Self::launch(database, magpie, &[], args)
    }

    fn launch(database: &Database, magpie: &Magpie, vars: &[(&str, &str)], args: &[&str]) -> Self {
        let mut child = command(database, magpie)
            .args(args)
            .envs(vars.iter().copied())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // Read to its end, so a core that logs much never stops on a full pipe; a failing test still shows the lines.
        let stderr = Arc::new(Mutex::new(Vec::new()));
        let lines = Arc::clone(&stderr);
        let pipe = child.stderr.take().unwrap();
        thread::spawn(move || {
            for line in BufReader::new(pipe).lines().map_while(Result::ok) {
                eprintln!("{line}");
                lines.lock().unwrap().push(line);
            }
        });
        // The line comes after the bind, so the port accepts from here on.
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let mut core = Self::listening(child, &line);
        core.stderr = stderr;
        core
    }

    /// The core `child`, which printed `line` first.
    pub fn listening(child: Child, line: &str) -> Self {
        let address = line
            .trim()
            .strip_prefix("lina-core: listening on ")
            .unwrap_or_else(|| panic!("lina-core serve did not start: {line:?}"))
            .to_owned();
        Self {
            child,
            agents: format!("http://{address}/api/lina/agents"),
            stderr: Arc::default(),
        }
    }

    /// Sends the core SIGTERM and waits for it to exit.
    #[allow(dead_code, reason = "not every test binary shuts the core down")]
    pub fn terminate(&mut self) {
        let pid = self.child.id().to_string();
        assert!(
            Command::new("kill")
                .args(["-TERM", &pid])
                .status()
                .unwrap()
                .success()
        );
        let deadline = Instant::now() + Duration::from_secs(30);
        while self.child.try_wait().unwrap().is_none() {
            assert!(
                Instant::now() < deadline,
                "the core did not exit on SIGTERM"
            );
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// The lines the core wrote to its stderr so far.
    #[allow(dead_code, reason = "not every test binary reads the log")]
    pub fn stderr(&self) -> Vec<String> {
        self.stderr.lock().unwrap().clone()
    }
}

impl Drop for Core {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
