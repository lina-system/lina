//! `lina-mock-magpie <script.json>`: a mock magpie that answers the core's chat requests with the steps of a script
//! file, in order, so a core can be served with no model outside (docs/core/mock.md).

use std::collections::VecDeque;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;
use std::{env, fs, thread};

use lina_mock_magpie::{Magpie, Reply};
use serde::Deserialize;
use serde_json::{Value, json};

/// One step of a script file: the reply to one chat request.
#[derive(Deserialize)]
#[serde(rename_all = "lowercase", deny_unknown_fields)]
enum Step {
    Say(Vec<String>),
    Call(Vec<Call>),
    Slow { chunks: Vec<String>, pause_ms: u64 },
    Fail(u16),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Call {
    name: String,
    arguments: Value,
}

impl Step {
    /// The reply of the step at `position`; the ids of its calls are unique in the script.
    fn reply(self, position: usize) -> Reply {
        match self {
            Step::Say(chunks) => Reply::Stream(chunks, None),
            Step::Call(calls) => Reply::Calls(
                calls
                    .into_iter()
                    .enumerate()
                    .map(|(index, call)| {
                        (
                            format!("call_{position}_{index}"),
                            call.name,
                            call.arguments,
                        )
                    })
                    .collect(),
            ),
            Step::Slow { chunks, pause_ms } => Reply::Slow(chunks, Duration::from_millis(pause_ms)),
            Step::Fail(status) => error(status, "the script says this step fails"),
        }
    }
}

fn main() -> ExitCode {
    match script() {
        Ok(replies) => serve(replies),
        Err(problem) => {
            eprintln!("lina-mock-magpie: {problem}");
            ExitCode::FAILURE
        }
    }
}

fn script() -> Result<Vec<Reply>, String> {
    let path = PathBuf::from(
        env::args_os()
            .nth(1)
            .ok_or("usage: lina-mock-magpie <script.json>")?,
    );
    let text = fs::read_to_string(&path)
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    let steps: Vec<Step> = serde_json::from_str(&text)
        .map_err(|error| format!("{} is not a script: {error}", path.display()))?;
    Ok(steps
        .into_iter()
        .enumerate()
        .map(|(position, step)| step.reply(position))
        .collect())
}

fn serve(replies: Vec<Reply>) -> ! {
    let mut replies = VecDeque::from(replies);
    let magpie = Magpie::answering(move |request| {
        if request.method != "POST" || !request.path.ends_with("/chat/completions") {
            return error(404, "the mock magpie answers chat requests only");
        }
        // A 400, so the core does not retry it.
        replies
            .pop_front()
            .unwrap_or_else(|| error(400, "the script has no reply left"))
    });
    // stdout is line-buffered, so the line is out before the wait.
    println!("lina-mock-magpie: listening on {}", magpie.base_url());
    loop {
        thread::park();
    }
}

fn error(status: u16, message: &str) -> Reply {
    Reply::Status(status, json!({"error": {"message": message}}).to_string())
}
