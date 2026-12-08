//! `lina-mock-magpie <script.json>`: a mock magpie that answers the core's model requests with the steps of a script
//! file, in order, so a core can be served with no model outside. `lina-mock-magpie --play` answers each model request
//! with the step that request carries as its body, for a test that decides the reply itself, and exits when its
//! standard input ends (docs/core/mock.md).

use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;
use std::{env, fs, io, process, thread};

use lina_mock_magpie::{Magpie, Part, Reply, started};
use serde::Deserialize;
use serde_json::{Value, json};

/// One step: the reply to one model request.
#[derive(Deserialize)]
#[serde(rename_all = "lowercase", deny_unknown_fields)]
enum Step {
    Say(Vec<String>),
    Call(Vec<Call>),
    Slow {
        chunks: Vec<String>,
        pause_ms: u64,
    },
    Fail(u16),
    Refuse {
        status: u16,
        body: String,
        #[serde(default)]
        headers: BTreeMap<String, String>,
    },
    Parts {
        parts: Vec<Piece>,
        #[serde(default)]
        usage: Option<Value>,
    },
    Hold(Vec<String>),
    Cut,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Call {
    name: String,
    arguments: Value,
}

/// One part of a `parts` step.
#[derive(Deserialize)]
#[serde(rename_all = "lowercase", deny_unknown_fields)]
enum Piece {
    Text(String),
    Call(Call),
}

impl Step {
    /// The reply of the step at `position` to a request at `path`. The ids of its calls name the position, so they are
    /// unique in a script; a played step is always at 0, so the same step gives the same bytes in every run.
    fn reply(self, position: usize, path: &str) -> Reply {
        let id = |index: usize| format!("call_{position}_{index}");
        match self {
            Step::Say(chunks) => Reply::Stream(chunks, None),
            Step::Call(calls) => Reply::Calls(
                calls
                    .into_iter()
                    .enumerate()
                    .map(|(index, call)| (id(index), call.name, call.arguments))
                    .collect(),
            ),
            Step::Slow { chunks, pause_ms } => Reply::Slow(chunks, Duration::from_millis(pause_ms)),
            Step::Fail(status) => error(status, "the script says this step fails"),
            Step::Refuse {
                status,
                body,
                headers,
            } => Reply::Headed(status, headers.into_iter().collect(), body),
            Step::Parts { parts, usage } => Reply::Mixed(
                parts
                    .into_iter()
                    .enumerate()
                    .map(|(index, piece)| match piece {
                        Piece::Text(text) => Part::Text(text),
                        Piece::Call(call) => Part::Call(id(index), call.name, call.arguments),
                    })
                    .collect(),
                usage,
            ),
            Step::Hold(chunks) => Reply::Hold(chunks),
            Step::Cut => started(path),
        }
    }
}

/// Where the step of a request comes from.
enum Steps {
    /// The next one of the script file.
    Script(VecDeque<Step>),
    /// The body of the request.
    Played,
}

fn main() -> ExitCode {
    match steps() {
        Ok(steps) => serve(steps),
        Err(problem) => {
            eprintln!("lina-mock-magpie: {problem}");
            ExitCode::FAILURE
        }
    }
}

fn steps() -> Result<Steps, String> {
    let argument = env::args_os()
        .nth(1)
        .ok_or("usage: lina-mock-magpie <script.json> | --play")?;
    if argument == "--play" {
        return Ok(Steps::Played);
    }
    let path = PathBuf::from(argument);
    let text = fs::read_to_string(&path)
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    let steps: Vec<Step> = serde_json::from_str(&text)
        .map_err(|error| format!("{} is not a script: {error}", path.display()))?;
    Ok(Steps::Script(steps.into()))
}

fn serve(mut steps: Steps) -> ! {
    if matches!(steps, Steps::Played) {
        // A played mock belongs to the test that started it and holds its standard input: when that ends, however the
        // test ended, the mock exits and lets go of the output it inherited.
        thread::spawn(|| {
            let _ = io::copy(&mut io::stdin(), &mut io::sink());
            process::exit(0);
        });
    }
    let mut position = 0;
    let magpie = Magpie::answering(move |request| {
        let path = request.path.split('?').next().unwrap_or(&request.path);
        let model = ["/chat/completions", "/v1/messages", "/responses"]
            .iter()
            .any(|end| path.ends_with(end));
        if request.method != "POST" || !model {
            return error(404, "the mock magpie answers model requests only");
        }
        // A 400, so the core does not retry it.
        let step = match &mut steps {
            Steps::Script(script) => {
                position += 1;
                script
                    .pop_front()
                    .map(|step| (position - 1, step))
                    .ok_or_else(|| "the script has no reply left".to_owned())
            }
            Steps::Played => serde_json::from_value(request.body.clone())
                .map(|step| (0, step))
                .map_err(|error| format!("the request's body is not a step: {error}")),
        };
        match step {
            Ok((position, step)) => step.reply(position, path),
            Err(problem) => error(400, &problem),
        }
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
