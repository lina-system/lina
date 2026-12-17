//! `lina-mock-magpie <script.json> | --play`: CLI mock magpie server (docs/core/mock.md).

#![cfg_attr(not(test), warn(clippy::allow_attributes_without_reason))]

use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;
use std::{env, fs, io, process, thread};

use lina_mock_magpie::{Magpie, Part, Reply, started};
use serde::Deserialize;
use serde_json::{Value, json};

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
        /// The model every chunk names; none names one without it.
        #[serde(default)]
        model: Option<String>,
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

#[derive(Deserialize)]
#[serde(rename_all = "lowercase", deny_unknown_fields)]
enum Piece {
    Text(String),
    Call(Call),
}

impl Step {
    fn reply(self, pos: usize, path: &str) -> Reply {
        let id = |i: usize| format!("call_{pos}_{i}");
        match self {
            Step::Say(c) => Reply::Stream(c, None),
            Step::Call(cs) => {
                let it = cs.into_iter().enumerate();
                Reply::Calls(it.map(|(i, c)| (id(i), c.name, c.arguments)).collect())
            }
            Step::Slow { chunks, pause_ms } => Reply::Slow(chunks, Duration::from_millis(pause_ms)),
            Step::Fail(s) => error(s, "the script says this step fails"),
            Step::Refuse {
                status,
                body,
                headers,
            } => Reply::Headed(status, headers.into_iter().collect(), body),
            Step::Parts {
                parts,
                usage,
                model,
            } => {
                let one = |(i, p)| match p {
                    Piece::Text(t) => Part::Text(t),
                    Piece::Call(c) => Part::Call(id(i), c.name, c.arguments),
                };
                let parts = parts.into_iter().enumerate().map(one).collect();
                match model {
                    Some(model) => Reply::Named(model, parts, usage),
                    None => Reply::Mixed(parts, usage),
                }
            }
            Step::Hold(c) => Reply::Hold(c),
            Step::Cut => started(path),
        }
    }
}

fn load_steps() -> Result<Option<VecDeque<Step>>, String> {
    let usage = "usage: lina-mock-magpie <script.json> | --play";
    let arg = env::args_os().nth(1).ok_or(usage)?;
    if arg == "--play" {
        return Ok(None);
    }
    let path = PathBuf::from(arg);
    let text =
        fs::read_to_string(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let steps: Vec<Step> = serde_json::from_str(&text)
        .map_err(|e| format!("{} is not a script: {e}", path.display()))?;
    Ok(Some(steps.into()))
}

fn main() -> ExitCode {
    let mut script = match load_steps() {
        Ok(s) => s,
        Err(problem) => {
            eprintln!("lina-mock-magpie: {problem}");
            return ExitCode::FAILURE;
        }
    };
    if script.is_none() {
        // Exit as soon as the parent test drops stdin so the mock releases inherited fds.
        thread::spawn(|| {
            let _ = io::copy(&mut io::stdin(), &mut io::sink());
            process::exit(0);
        });
    }
    let mut position = 0;
    let eps = ["/chat/completions", "/v1/messages", "/responses"];
    let magpie = Magpie::answering(move |req| {
        let path = req.path.split('?').next().unwrap_or(&req.path);
        if req.method != "POST" || !eps.iter().any(|e| path.ends_with(e)) {
            return error(404, "the mock magpie answers model requests only");
        }
        // 400 prevents the core from retrying invalid step payloads.
        match &mut script {
            Some(s) => {
                position += 1;
                match s.pop_front() {
                    Some(st) => st.reply(position - 1, path),
                    None => error(400, "the script has no reply left"),
                }
            }
            None => match serde_json::from_value::<Step>(req.body.clone()) {
                Ok(st) => st.reply(0, path),
                Err(e) => error(400, &format!("the request's body is not a step: {e}")),
            },
        }
    });
    println!("lina-mock-magpie: listening on {}", magpie.base_url());
    loop {
        thread::park();
    }
}

fn error(status: u16, message: &str) -> Reply {
    Reply::Status(status, json!({"error": {"message": message}}).to_string())
}
