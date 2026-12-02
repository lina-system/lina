//! `lina-core serve` against a test database and a mock magpie, for the tests that talk to it over its paths.

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};

use crate::magpie::Magpie;
use crate::support::Database;

pub const TOKEN: &str = "synthetic-app-token";
pub const KEY: &str = "synthetic-magpie-key";

/// `lina-core serve` on a port it chose itself, killed when dropped.
pub struct Core {
    child: Child,
    pub agents: String,
}

/// `lina-core serve` against this database and magpie, with nothing set on where its output goes.
pub fn command(database: &Database, magpie: &Magpie) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_lina-core"));
    command
        .args(["serve", "--listen", "127.0.0.1:0"])
        .env("LINA_STORE_DSN", database.app_dsn())
        .env("LINA_APP_TOKEN", TOKEN)
        .env("MAGPIE_API_KEY", KEY)
        .env("MAGPIE_BASE_URL", magpie.base_url());
    command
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
            .spawn()
            .unwrap();
        // The line comes after the bind, so the port accepts from here on.
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        Self::listening(child, &line)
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
        }
    }
}

impl Drop for Core {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
