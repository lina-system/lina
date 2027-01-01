// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! A machine that works for a core. It runs one program, which its owner named on this machine, and
//! gives it the brief on standard input. The core never says what to run.

use std::fs::{self, DirBuilder, File};
use std::io::{self, Read};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use lina_contract::backend::{Fault, Uuid};
use psyche_system::phoebe::BoxFuture;
use psyche_system::phoebe::http::HttpLink;
use psyche_system::phoebe::key::Token;
use psyche_system::phoebe::process::{Processes, Program};
use psyche_system::phoebe::records::Exit;
use psyche_system::phoebe::spool::{Left, Spool};
use psyche_system::phoebe::worker::{self, Ended, Pace, Quit, Runner, Task, Worker};
use serde_json::{Value, json};
use tokio::sync::watch;

use crate::database::down;
use crate::workers::{failed, runtime};

/// The longest report of a tool, in bytes.
const REPORT: u64 = 128 * 1024;
/// A machine that cannot run a tool keeps the job for so long, so that it does not get it back at
/// once while another machine is free.
const HOLD_BACK: Duration = Duration::from_secs(10);
/// Each poll says that the machine is there. The shortest silence that a core allows is the one of
/// the local demo, and it is longer than two of them.
const PACE: Pace = Pace {
    poll: Duration::from_secs(2),
    pause: Duration::from_millis(500),
    patience: Duration::from_secs(5),
};
/// The report goes to a file, because the hub would otherwise keep each piece of it. A shell can
/// add variables of its own, and the tool gets none of them.
const START: &str = r#"unset PWD OLDPWD SHLVL; exec "$0" <"$1" >"$2" 2>/dev/null"#;

/// Joins the core at `hub`, such as `https://192.168.0.4:7431`, with an invitation. The membership
/// stays in `folder`.
pub fn join(folder: &Path, hub: &str, invitation: &str, name: &str) -> Result<(), Fault> {
    let token = Token::parse(invitation).ok_or_else(|| down("this is not an invitation"))?;
    let spool = Spool::open(folder).map_err(failed)?;
    runtime("lina-worker")?.block_on(async {
        let link = HttpLink::new(hub, token.pin.as_ref()).map_err(failed)?;
        let joined = worker::join(&spool, &link, hub, &token, name).await;
        joined.map_err(|error| down(error.to_string()))?;
        Ok(())
    })
}

/// Works for the core that this machine joined, until `quit` returns. What runs then is ended.
pub fn work(
    folder: &Path,
    tool: &str,
    program: &Path,
    quit: impl FnOnce() + Send + 'static,
) -> Result<(), Fault> {
    let program = std::path::absolute(program).map_err(|error| down(error.to_string()))?;
    if !is_program(&program) {
        return Err(down(format!("{} is not a program", program.display())));
    }
    let spool = Spool::open(folder).map_err(failed)?;
    let who = spool.identity().map_err(failed)?;
    let who = who.ok_or_else(|| down("this machine has not joined a core yet"))?;
    let runner = Tool::new(folder, tool, program)
        .map_err(|error| down(format!("cannot prepare the folder of the worker: {error}")))?;
    let (ending, ended) = watch::channel(false);
    std::thread::spawn(move || {
        quit();
        let _ = ending.send(true);
    });
    let quit = runtime("lina-worker")?.block_on(async {
        let link = HttpLink::new(&who.hub, who.pin.as_ref()).map_err(failed)?;
        let worker = Worker::new(spool, Arc::new(link), Arc::new(runner), 1, PACE);
        worker.work(ended).await.map_err(failed)
    })?;
    match quit {
        Quit::Asked => Ok(()),
        Quit::Removed(why) => Err(down(format!("the core does not take this machine: {why}"))),
    }
}

fn is_program(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|file| file.is_file() && file.permissions().mode() & 0o111 != 0)
}

#[derive(Clone)]
struct Tool {
    name: String,
    program: PathBuf,
    /// The brief and the report of the present run.
    runs: PathBuf,
}

impl Tool {
    fn new(folder: &Path, name: &str, program: PathBuf) -> io::Result<Self> {
        let runs = folder.join("runs");
        // Left by a worker that was killed.
        match fs::remove_dir_all(&runs) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
        DirBuilder::new().mode(0o700).create(&runs)?;
        let (name, runs) = (name.to_owned(), std::path::absolute(runs)?);
        Ok(Self {
            name,
            program,
            runs,
        })
    }

    async fn work(self, mut task: Task) -> Ended {
        let brief = task.payload["brief"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        if task.payload["tool"] != self.name.as_str() || !is_program(&self.program) {
            tokio::select! {
                () = tokio::time::sleep(HOLD_BACK) => {}
                () = task.stopping() => {}
            }
            return Ended::Terminated(Exit::note("this machine cannot run the tool"));
        }
        let Ok(id) = Uuid::random() else {
            return interrupted();
        };
        let [input, output] = ["brief", "report"].map(|end| self.runs.join(format!("{id}.{end}")));
        let ended = if fs::write(&input, brief).is_ok() {
            let shell = ["/bin/sh", "-c", START].map(str::to_owned);
            let paths = [&self.program, &input, &output].map(|path| path.display().to_string());
            let program = Program {
                argv: shell.into_iter().chain(paths).collect(),
                dir: None,
                env: Default::default(),
            };
            task.payload = program.into();
            reported(nothing_inherited().run(task).await, &output)
        } else {
            interrupted()
        };
        let _ = fs::remove_file(&input);
        let _ = fs::remove_file(&output);
        ended
    }
}

/// Every variable begins with nothing, so the tool inherits none. Psyche adds a mark of its own, by
/// which it finds everything that the tool started.
fn nothing_inherited() -> Processes {
    Processes::without(&[""])
}

impl Runner for Tool {
    fn run(&self, task: Task) -> BoxFuture<'static, Ended> {
        Box::pin(self.clone().work(task))
    }

    fn recover(&self, left: Left) -> BoxFuture<'static, Ended> {
        // Psyche writes the mark down before it starts anything.
        let started = left.trace["mark"].is_string();
        let ended = nothing_inherited().recover(left);
        Box::pin(async move {
            match ended.await {
                Ended::Terminated(_) if started => interrupted(),
                ended => ended,
            }
        })
    }
}

/// It may have done something. Without a result the hub would hand it out again, so this is one.
fn interrupted() -> Ended {
    finished(None, None)
}

fn finished(exit_code: Option<i64>, report: Option<String>) -> Ended {
    Ended::Finished {
        ok: exit_code == Some(0) && report.is_some(),
        result: json!({ "exit_code": exit_code, "result": report }),
    }
}

/// What the run of the shell means for the tool.
fn reported(ended: Ended, output: &Path) -> Ended {
    let exit_code = match ended {
        Ended::Finished { result, .. } => result["exit"].get("code").and_then(Value::as_i64),
        Ended::Terminated(_) => None,
        Ended::Unconfirmed(why) => return Ended::Unconfirmed(why),
    };
    match (exit_code, read(output)) {
        // A report that is too long or no text is a failure of the tool.
        (Some(0), None) => finished(Some(1), None),
        (Some(code), report) => finished(Some(code), report),
        (None, _) => interrupted(),
    }
}

fn read(output: &Path) -> Option<String> {
    let mut report = String::new();
    let mut file = File::open(output).ok()?.take(REPORT + 1);
    let length = file.read_to_string(&mut report).ok()?;
    (length as u64 <= REPORT).then_some(report)
}
