//! probe: a tool that exists only in test builds, for the stop, kill and question tests of the talk route, because the
//! table has no tool yet that writes, runs long or asks. Each run appends `run` to the log its arguments name, so a test
//! sees how often it ran; `writes` sets its effect class, and a run with `hold` starts a process, appends `pid <pid>`,
//! and never ends, so a test sees that dropping a tool's future ends the process it started. A call with a string
//! `approve` asks for approval with that summary, and one with a string `ask` asks that question with the strings of
//! `choices`; a run that got an answer returns it beside `ran`.

use std::fs::OpenOptions;
use std::io::{self, Write as _};
use std::process::{Child, Command};

use serde_json::{Value, json};

use super::{Entry, Sharing, Step, Tools};
use crate::ask::Question;

/// The process a held run started; it ends when the run's future is dropped.
struct Held(Child);

impl Drop for Held {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The probe is in the table only when the test run asks for it.
pub fn register(tools: &mut Tools) {
    if std::env::var_os("LINA_CORE_PROBE").is_some() {
        tools.register("probe", entry());
    }
}

fn entry() -> Entry {
    Entry {
        description: "Test only: appends a line to a log; with hold it runs until it is stopped."
            .into(),
        parameters: json!({"type": "object"}),
        step: Step::Other,
        preview: Box::new(|_| String::new()),
        sharing: Box::new(|args| Sharing {
            paths: Vec::new(),
            writes: args["writes"].as_bool().unwrap_or(false),
        }),
        budget: None,
        ask: Box::new(ask),
        body: Box::new(|args, answer, _, _| Box::pin(run(args, answer))),
    }
}

fn ask(args: &Value) -> Option<Question> {
    if let Some(summary) = args["approve"].as_str() {
        return Some(Question::Approval {
            target: "probe".to_owned(),
            summary: summary.to_owned(),
            code: None,
            data: None,
        });
    }
    let question = args["ask"].as_str()?.to_owned();
    let choices = args["choices"]
        .as_array()
        .map(|choices| {
            choices
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    Some(Question::Clarify {
        question,
        choices,
        recommend: None,
        judgement: false,
        secret: false,
    })
}

async fn run(args: Value, answer: Option<String>) -> Value {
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
    match answer {
        Some(answer) => json!({"ran": true, "answer": answer}),
        None => json!({"ran": true}),
    }
}

fn append(log: &str, line: &str) -> io::Result<()> {
    writeln!(
        OpenOptions::new().create(true).append(true).open(log)?,
        "{line}"
    )
}
