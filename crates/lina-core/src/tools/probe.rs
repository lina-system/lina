//! probe: a tool that exists only in test builds, for the stop and kill tests of the talk route, because the table has
//! no tool yet that writes or runs long. Each run appends `run` to the log its arguments name, so a test sees how often
//! it ran; `writes` sets its effect class, and a run with `hold` starts a process, appends `pid <pid>`, and never ends,
//! so a test sees that dropping a tool's future ends the process it started.

use std::fs::OpenOptions;
use std::io::{self, Write as _};
use std::process::{Child, Command};

use serde_json::{Value, json};

use super::{Entry, Sharing};

/// The process a held run started; it ends when the run's future is dropped.
struct Held(Child);

impl Drop for Held {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub fn entry() -> Entry {
    Entry {
        description: "Test only: appends a line to a log; with hold it runs until it is stopped."
            .into(),
        parameters: json!({"type": "object"}),
        preview: Box::new(|_| String::new()),
        sharing: Box::new(|args| Sharing {
            paths: Vec::new(),
            writes: args["writes"].as_bool().unwrap_or(false),
        }),
        budget: None,
        body: Box::new(|args| Box::pin(run(args))),
    }
}

async fn run(args: Value) -> Value {
    let Some(log) = args["log"].as_str() else {
        return json!({"error": "probe needs a log path"});
    };
    if let Err(error) = append(log, "run") {
        return json!({"error": error.to_string()});
    }
    if args["hold"].as_bool().unwrap_or(false) {
        let held = match Command::new("sleep").arg("600").spawn() {
            Ok(child) => Held(child),
            Err(error) => return json!({"error": error.to_string()}),
        };
        if let Err(error) = append(log, &format!("pid {}", held.0.id())) {
            return json!({"error": error.to_string()});
        }
        std::future::pending::<()>().await;
    }
    json!({"ran": true})
}

fn append(log: &str, line: &str) -> io::Result<()> {
    writeln!(
        OpenOptions::new().create(true).append(true).open(log)?,
        "{line}"
    )
}
