//! The plain subagent: a worker that needs no install. A run whose tool is `subagent` is never offered to a machine;
//! the core starts it, asks the goal agent's model for a few replies, and ends it with the last reply as its result.
//! With `serve --engine` the replies come from one engine session (docs/core/engine.md).

use std::time::{Duration, SystemTime};

use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio::time::Instant;

use crate::artifacts::{self, KeepError};
use crate::model::{self, Call, Message, Model, Purpose, Request};
use crate::store::{self, AgentId, Store, StoreError};
use crate::talk::{self, run::Engine};
use crate::turn::Services;
use crate::verify;
use crate::wire::frame::{
    CommandEnv, Effort, Open, Outcome, Tool, UnknownEffort, Usage, Verdict, When,
};
use crate::wire::lines::{self, Derived};
use crate::wire::pump::{self, Launch, Report};
use crate::wire::session::Event;
use crate::work::{self, Claimed, End};

const AGENT: &str =
    "SELECT g.agent FROM work.tasks t JOIN work.goals g USING (goal_id) WHERE t.task_id = $1";

/// The most model replies one run may use; a run that is still asking for tools after them ends in error.
const REPLIES: usize = 8;

const SYSTEM: &str = "You are a plain subagent of LINA, started for one short look-up. Do the task you are given with \
what you know and the tools you have. When you are done, reply with the result of your run as your final reply and \
nothing else: header lines of `key: value`, then a blank line, then the notes as free text. `result` (`done`, or \
`blocked` when you cannot finish), `stands` (one line on where the work stands against the task) and `next` (one line \
on the next step) are required. `title` and `artifacts` (a comma list of the files you made) are optional. Save each \
file you name under `artifacts` with the `artifact` tool before you reply.";

/// What every `ask` of the engine's own tools is answered with.
const NOT_HERE: &str = "This tool is not available in a subagent run.";

/// The agent whose model a run asks.
struct Worker {
    agent: AgentId,
    model: String,
    effort: String,
    window: i32,
}

/// What the `artifact` tool takes.
#[derive(Deserialize)]
struct Artifact {
    name: String,
    text: String,
}

fn definitions() -> Vec<Value> {
    vec![json!({
        "name": "artifact",
        "description": "Saves a text file of this run under its name, replacing one of the same name.",
        "parameters": {
            "type": "object",
            "properties": {
                "name": {"type": "string", "description": "The file's name, a relative path with no `..`."},
                "text": {"type": "string", "description": "The file's whole text."}
            },
            "required": ["name", "text"]
        }
    })]
}

/// Claims every queued run of the plain subagent, for the core to run.
pub async fn claim(store: &Store, lease: Duration) -> Vec<Claimed> {
    let claimed = store
        .shared(async |transaction| {
            let mut claimed = Vec::new();
            while let Some(run) = work::run_start(transaction, lease).await? {
                claimed.push(run);
            }
            Ok(claimed)
        })
        .await;
    claimed.unwrap_or_else(|error| {
        store::report(&error);
        Vec::new()
    })
}

/// Runs one claimed run to its end and verifies it. A store error is reported and leaves the run to its lease: the
/// lost-run rule queues it again.
pub async fn run(services: &Services, engine: Option<&Engine>, claimed: Claimed, lease: Duration) {
    let run = claimed.run;
    let replied = match worker(services, &claimed).await {
        Ok(Some(worker)) => match engine {
            Some(engine) => on_engine(services, engine, &worker, &claimed, lease).await,
            None => converse(services, &worker, &claimed, lease).await,
        },
        Ok(None) => Ok(Some(None)),
        Err(error) => Err(error),
    };
    let result = match replied {
        Ok(Some(result)) => result,
        Ok(None) => return,
        Err(error) => return store::report(&error),
    };
    let end = End {
        cause: "exit",
        exit_code: Some(i32::from(result.is_none())),
        result: result.as_deref(),
        head: None,
    };
    let ended = services
        .store
        .shared(async |transaction| work::run_end(transaction, run, claimed.claim, end).await)
        .await;
    match ended {
        Ok(true) => {
            if let Err(error) = verify::one(&services.store, run).await {
                store::report(&error);
            }
        }
        Ok(false) => {}
        Err(error) => store::report(&error),
    }
}

/// The goal's agent with its model; None when the agent is no longer served.
async fn worker(services: &Services, claimed: &Claimed) -> Result<Option<Worker>, StoreError> {
    let agent = services
        .store
        .shared(async |transaction| {
            Ok(AgentId::new(
                transaction
                    .query_one(AGENT, &[&claimed.task.0])
                    .await?
                    .get::<_, String>(0),
            ))
        })
        .await?;
    let row = services
        .store
        .scoped(&agent, async |transaction| {
            talk::agent(transaction, &agent).await
        })
        .await?;
    Ok(row.map(|row| Worker {
        model: row.get("model"),
        effort: row.get("reasoning_effort"),
        window: row.get("context_window"),
        agent,
    }))
}

/// The model's replies: Some(Some(result)) when it ended with its result, Some(None) when the model failed or never
/// stopped asking for tools, and None when the claim no longer holds the run.
async fn converse(
    services: &Services,
    worker: &Worker,
    claimed: &Claimed,
    lease: Duration,
) -> Result<Option<Option<String>>, StoreError> {
    let Worker {
        agent,
        model,
        effort,
        ..
    } = worker;
    let session = claimed.run.0.to_string();
    let tools = definitions();
    let mut messages = vec![Message::User {
        content: claimed.brief.clone(),
        parts: Vec::new(),
    }];
    for _ in 0..REPLIES {
        let request = Request {
            purpose: Purpose::Subagent {
                agent,
                run: claimed.run.0,
            },
            model,
            effort,
            conversation: &session,
            system: SYSTEM,
            messages: &messages,
            tools: &tools,
        };
        // Nobody reads the text as it comes: the final reply is stored whole. A reply slower than the lease keeps the
        // run by renewing while it is pending; a claim that no longer holds the run drops the request, which cancels it.
        let completion = {
            let reply = async {
                let (text, mut deltas) = mpsc::channel(32);
                let (completion, ()) =
                    tokio::join!(services.model.complete(request, text), async {
                        while deltas.recv().await.is_some() {}
                    });
                completion
            };
            tokio::pin!(reply);
            let third = lease / 3;
            let mut tick = tokio::time::interval_at(Instant::now() + third, third);
            loop {
                tokio::select! {
                    completion = &mut reply => break completion,
                    _ = tick.tick() => {
                        if !renew(services, claimed, lease).await? {
                            return Ok(None);
                        }
                    }
                }
            }
        };
        let completion = match completion {
            Ok(completion) => completion,
            Err(error) => {
                let message = error.into_message();
                eprintln!("lina-core: subagent run {}: {message}", claimed.run.0);
                return Ok(Some(None));
            }
        };
        // So a subagent of many short replies is not lost either.
        if !renew(services, claimed, lease).await? {
            return Ok(None);
        }
        if completion.calls.is_empty() {
            return Ok(Some(Some(completion.text)));
        }
        let mut results = Vec::new();
        for call in &completion.calls {
            let content = save(services, claimed, call).await?;
            results.push(Message::Tool {
                call: call.id.clone(),
                content,
                parts: Vec::new(),
            });
        }
        messages.push(Message::Assistant {
            content: completion.text,
            calls: completion.calls,
        });
        messages.extend(results);
    }
    Ok(Some(None))
}

/// The replies of one engine session, as [`converse`] returns them. The session has the one host tool `artifact`,
/// starts with no stored lines and stores none: only the result of the run is kept.
async fn on_engine(
    services: &Services,
    engine: &Engine,
    worker: &Worker,
    claimed: &Claimed,
    lease: Duration,
) -> Result<Option<Option<String>>, StoreError> {
    let failed = |message: String| {
        eprintln!("lina-core: subagent run {}: {message}", claimed.run.0);
        Ok(Some(None))
    };
    let effort: Effort = match worker.effort.parse() {
        Ok(effort) => effort,
        Err(error @ UnknownEffort(_)) => return failed(error.to_string()),
    };
    let open = Open {
        system_prompt: SYSTEM.to_owned(),
        tools: definitions()
            .into_iter()
            .map(|tool| Tool {
                name: tool["name"].as_str().unwrap_or_default().to_owned(),
                description: tool["description"].as_str().unwrap_or_default().to_owned(),
                parameters: tool["parameters"].clone(),
            })
            .collect(),
        models: vec![services.model.engine_model(
            &worker.model,
            u64::try_from(worker.window).unwrap_or(0),
            true,
        )],
        model: worker.model.clone(),
        effort,
        session: claimed.run.0.to_string(),
        mcp_servers: Vec::new(),
        tool_limit: services.tool_limit.as_secs(),
        env: CommandEnv::default(),
    };
    let mut launch = Launch::new(
        engine.program.clone(),
        engine.home.clone(),
        engine.home.clone(),
    );
    launch.args = vec!["lina".into()];
    let (handle, mut reports) = match pump::start(open, Vec::new(), launch) {
        Ok(started) => started,
        Err(error) => return failed(format!("the engine did not start: {error}")),
    };
    handle.say(claimed.brief.clone(), When::Now, None);
    // The text of the last answer, and the model calls that gave one.
    let mut retries = talk::run::Retries::default();
    let mut again: Option<Instant> = None;
    let mut result = None;
    let mut replies = 0;
    let third = lease / 3;
    let mut tick = tokio::time::interval_at(Instant::now() + third, third);
    loop {
        let report = tokio::select! {
            report = reports.recv() => report,
            _ = tick.tick() => {
                if !renew(services, claimed, lease).await? {
                    return Ok(None);
                }
                continue;
            }
            () = tokio::time::sleep_until(again.unwrap_or_else(Instant::now)), if again.is_some() => {
                again = None;
                handle.retry();
                continue;
            }
        };
        let said = match report {
            Some(Report::Event(Event::Line(line))) => vec![line],
            Some(Report::Event(Event::Rewrite { lines, .. })) => lines,
            Some(Report::Event(Event::ToolCall(call))) => {
                let call = Call {
                    id: call.id,
                    name: call.tool,
                    arguments: Value::Object(call.arguments).to_string(),
                };
                let content = save(services, claimed, &call).await?;
                // A call of the last reply runs, as on the core's own loop; its result would only ask the model once
                // more, so the run stops in its place.
                if replies >= REPLIES {
                    handle.stop();
                } else {
                    handle.tool_result(call.id, content, false);
                }
                continue;
            }
            Some(Report::Event(Event::Ask(ask))) => {
                let reason = NOT_HERE.to_owned();
                handle.verdict(ask.id, Verdict::Block { reason });
                if replies >= REPLIES {
                    handle.stop();
                }
                continue;
            }
            Some(Report::Event(Event::Usage(usage))) => {
                record(services, worker, claimed, &usage).await;
                retries.usage(&usage);
                replies += usize::from(!usage.failed);
                if replies > REPLIES {
                    handle.stop();
                }
                continue;
            }
            Some(Report::Event(Event::Piece { answer, text })) => {
                retries.piece(&answer, &text);
                continue;
            }
            Some(Report::Event(Event::Read(_) | Event::Held)) => continue,
            Some(Report::Event(Event::Settled { outcome, .. })) => {
                if let Some(wait) = retries.wait(&outcome) {
                    again = Some(Instant::now() + wait);
                    continue;
                }
                return match outcome {
                    Outcome::Completed if replies <= REPLIES => Ok(Some(result)),
                    Outcome::Completed | Outcome::Stopped => Ok(Some(None)),
                    Outcome::Failed(error) => failed(error.message),
                    Outcome::RateLimited { message, .. } => failed(message),
                };
            }
            Some(Report::End(end)) => {
                let stderr = handle.stderr();
                return failed(format!(
                    "the engine session ended: {}\n{stderr}",
                    end.name()
                ));
            }
            // The pump always reports its end before it drops the channel.
            None => return failed("the engine session ended".to_owned()),
        };
        // The result is the text of the last answer, an empty one too: an answer with no text makes no row, and the
        // text of an earlier reply is not the run's result.
        for line in &said {
            if answers(line) {
                result = Some(String::new());
            }
            for row in lines::derive(line, None) {
                if let Derived::Assistant { content, .. } = row {
                    result = Some(content);
                }
            }
        }
    }
}

/// Whether a session line is an answer of the model.
fn answers(line: &str) -> bool {
    serde_json::from_str::<Value>(line).is_ok_and(|entry| entry["message"]["role"] == "assistant")
}

/// Writes the row of one model call the engine made for the run. A row that cannot be written is reported and never
/// fails the run, as for the core's own calls.
async fn record(services: &Services, worker: &Worker, claimed: &Claimed, usage: &Usage) {
    let course = model::Course {
        started: SystemTime::UNIX_EPOCH + Duration::from_millis(usage.started_at),
        duration: Duration::from_millis(usage.duration_ms),
        first_token: usage.first_token_ms.map(Duration::from_millis),
        usage: Some(talk::run::gateway(usage)),
        failed: usage.failed,
    };
    let purpose = Purpose::Subagent {
        agent: &worker.agent,
        run: claimed.run.0,
    };
    let written = services
        .store
        .scoped(&worker.agent, async |transaction| {
            model::record(transaction, purpose, &usage.model, &course).await
        })
        .await;
    if let Err(error) = written {
        eprintln!("lina-core: a model call's row is not written: {error}");
    }
}

/// Renews the lease of the run under its claim; false when the claim no longer holds the run.
async fn renew(
    services: &Services,
    claimed: &Claimed,
    lease: Duration,
) -> Result<bool, StoreError> {
    services
        .store
        .shared(async |transaction| {
            work::run_renew(transaction, claimed.run, claimed.claim, lease).await
        })
        .await
}

/// The `artifact` tool: keeps the file under the run's claim. What went wrong is the model's result,
/// so it may try again.
async fn save(services: &Services, claimed: &Claimed, call: &Call) -> Result<String, StoreError> {
    let Ok(file) = serde_json::from_str::<Artifact>(&call.arguments) else {
        return Ok("the arguments are not {name, text}".to_owned());
    };
    let run = claimed.run;
    if !artifacts::valid(&file.name) {
        return Ok("the name is empty, absolute or leaves the run's folder".to_owned());
    }
    let kept = artifacts::keep(
        &services.store,
        &services.home,
        run,
        claimed.claim,
        &file.name,
        file.text.into_bytes(),
    )
    .await;
    Ok(match kept {
        Ok(true) => format!("saved {}", file.name),
        Ok(false) => "the run is no longer running".to_owned(),
        Err(KeepError::Store(error)) => return Err(error),
        Err(KeepError::Io(error)) => format!("the file could not be saved: {error}"),
        Err(KeepError::Pointer) => {
            "the text is a large-file pointer, which only the core writes".to_owned()
        }
        Err(KeepError::StagingFull) => {
            "the core's staging is full until the forge takes its files; save it again later"
                .to_owned()
        }
    })
}
