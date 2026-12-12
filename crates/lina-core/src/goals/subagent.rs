//! Plain subagent execution (docs/core/engine.md): runs `subagent` tasks on `lina-engine` with the goal agent's model.

use std::time::{Duration, SystemTime};

use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio::time::Instant;

use crate::artifacts::{self, KeepError};
use crate::goals::drive::{or_report, shared_or};
use crate::goals::verify;
use crate::goals::{self, Claimed, End};
use crate::model::{self, Purpose};
use crate::services::Services;
use crate::store::{self, AgentId, Store, StoreError};
use crate::talk::repeats::{self, Repeats, Step};
use crate::talk::{self, run::Engine};
use crate::wire::frame::{
    CommandEnv, Effort, Open, Outcome, Tool, UnknownEffort, Usage, Verdict, When,
};
use crate::wire::lines::{self, Derived};
use crate::wire::pump::{self, Launch, Report};
use crate::wire::session::Event;

const AGENT: &str =
    "SELECT g.agent FROM goals.tasks t JOIN goals.goals g USING (goal_id) WHERE t.task_id = $1";
const REPLIES: usize = 8;
const SYSTEM: &str = "You are a plain subagent of LINA, started for one short look-up. Do the task you are given with \
what you know and the tools you have. When you are done, reply with the result of your run as your final reply and \
nothing else: header lines of `key: value`, then a blank line, then the notes as free text. `result` (`done`, or \
`blocked` when you cannot finish), `stands` (one line on where the work stands against the task) and `next` (one line \
on the next step) are required. `title` and `artifacts` (a comma list of the files you made) are optional. Save each \
file you name under `artifacts` with the `artifact` tool before you reply.";
const NOT_HERE: &str = "This tool is not available in a subagent run.";

/// How a run ended: the text of its last reply, if it left one, and the cause the run records.
struct Ended {
    result: Option<String>,
    cause: &'static str,
}

impl Ended {
    fn exited(result: Option<String>) -> Self {
        Self {
            result,
            cause: "exit",
        }
    }
}

struct Worker {
    agent: AgentId,
    model: String,
    effort: String,
    window: i32,
}

#[derive(Deserialize)]
struct Artifact {
    name: String,
    text: String,
}

pub async fn claim(store: &Store, lease: Duration) -> Vec<Claimed> {
    shared_or(store, async |tx| {
        let mut claimed = Vec::new();
        while let Some(run) = goals::run_start(tx, lease).await? {
            claimed.push(run);
        }
        Ok(claimed)
    })
    .await
}

pub async fn run(services: &Services, engine: &Engine, claimed: Claimed, lease: Duration) {
    let run = claimed.run;
    let replied = match worker(services, &claimed).await {
        Ok(Some(w)) => on_engine(services, engine, &w, &claimed, lease).await,
        Ok(None) => Ok(Some(Ended::exited(None))),
        Err(e) => Err(e),
    };
    let ended = match replied {
        Ok(Some(ended)) => ended,
        Ok(None) => return,
        Err(e) => return store::report(&e),
    };
    let end = End {
        cause: ended.cause,
        exit_code: Some(i32::from(ended.result.is_none())),
        result: ended.result.as_deref(),
        head: None,
    };
    if shared_or(&services.store, async |tx| {
        goals::run_end(tx, run, claimed.claim, end).await
    })
    .await
    {
        or_report(verify::one(&services.store, run).await);
    }
}

async fn worker(services: &Services, claimed: &Claimed) -> Result<Option<Worker>, StoreError> {
    let agent = services
        .store
        .shared(async |tx| {
            Ok(AgentId::new(
                tx.query_one(AGENT, &[&claimed.task.0])
                    .await?
                    .get::<_, String>(0),
            ))
        })
        .await?;
    let row = services
        .store
        .scoped(&agent, async |tx| talk::agent(tx, &agent).await)
        .await?;
    Ok(row.map(|r| Worker {
        model: r.get("model"),
        effort: r.get("reasoning_effort"),
        window: r.get("context_window"),
        agent,
    }))
}

async fn on_engine(
    services: &Services,
    engine: &Engine,
    worker: &Worker,
    claimed: &Claimed,
    lease: Duration,
) -> Result<Option<Ended>, StoreError> {
    let failed = |msg: String| {
        eprintln!("lina-core: subagent run {}: {msg}", claimed.run.0);
        Ok(Some(Ended::exited(None)))
    };
    let effort: Effort = match worker.effort.parse() {
        Ok(e) => e,
        Err(e @ UnknownEffort(_)) => return failed(e.to_string()),
    };
    let tool = Tool {
        name: "artifact".into(),
        description:
            "Saves a text file of this run under its name, replacing one of the same name.".into(),
        parameters: json!({"type": "object", "properties": {
            "name": {"type": "string", "description": "The file's name, a relative path with no `..`."},
            "text": {"type": "string", "description": "The file's whole text."}
        }, "required": ["name", "text"]}),
    };
    let open = Open {
        system_prompt: SYSTEM.to_owned(),
        tools: vec![tool],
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
        ended_lines: 0,
    };
    let mut launch = Launch::new(
        engine.program.clone(),
        engine.home.clone(),
        engine.home.clone(),
    );
    launch.args = vec!["lina".into()];
    let (handle, mut reports) = match pump::start(open, Vec::new(), launch) {
        Ok(started) => started,
        Err(e) => return failed(format!("the engine did not start: {e}")),
    };
    handle.say(claimed.brief.clone(), When::Now, None);
    let mut retries = talk::run::Retries::default();
    let (mut again, mut result, mut replies): (Option<Instant>, Option<String>, usize) =
        (None, None, 0);
    let mut repeats = Repeats::default();
    let mut repeated = false;
    let third = lease / 3;
    let mut tick = tokio::time::interval_at(Instant::now() + third, third);
    loop {
        let report = tokio::select! {
            report = reports.recv() => report,
            _ = tick.tick() => {
                if !services.store.shared(async |tx| goals::run_renew(tx, claimed.run, claimed.claim, lease).await).await? { return Ok(None); }
                continue;
            }
            () = tokio::time::sleep_until(again.unwrap_or_else(Instant::now)), if again.is_some() => {
                again = None; handle.retry(); continue;
            }
        };
        let Some(report) = report else {
            return failed("the engine session ended".into());
        };
        let said = match report {
            Report::End(end) => {
                return failed(format!(
                    "the engine session ended: {}\n{}",
                    end.name(),
                    handle.stderr()
                ));
            }
            Report::Event(Event::Line(line)) => vec![line],
            Report::Event(Event::Rewrite { lines, .. }) => lines,
            Report::Event(Event::ToolCall(call)) => {
                let step = repeats.call(
                    &call.call,
                    &call.tool,
                    &Value::Object(call.arguments.clone()),
                );
                match step {
                    Step::Run | Step::Warn => {
                        let out = save(services, claimed, call.arguments).await?;
                        if replies >= REPLIES {
                            handle.stop();
                        } else {
                            let note = (step == Step::Warn).then(|| repeats::note(&call.tool));
                            handle.tool_result(call.id, out, false, note);
                        }
                    }
                    Step::Refuse | Step::End => {
                        handle.tool_result(call.id, repeats::refusal(&call.tool), true, None);
                    }
                }
                if step == Step::End {
                    repeated = true;
                    handle.stop();
                }
                continue;
            }
            Report::Event(Event::Ask(ask)) => {
                let step =
                    repeats.call(&ask.call, &ask.tool, &Value::Object(ask.arguments.clone()));
                let reason = match step {
                    Step::Run => NOT_HERE.to_owned(),
                    Step::Warn => format!("{NOT_HERE}\n{}", repeats::note(&ask.tool)),
                    Step::Refuse | Step::End => repeats::refusal(&ask.tool),
                };
                handle.verdict(ask.id, Verdict::Block { reason }, None);
                if step == Step::End {
                    repeated = true;
                    handle.stop();
                }
                if replies >= REPLIES {
                    handle.stop();
                }
                continue;
            }
            Report::Event(Event::Usage(usage)) => {
                record(services, worker, claimed, &usage).await;
                retries.usage(&usage);
                replies += usize::from(!usage.failed);
                if replies > REPLIES {
                    handle.stop();
                }
                continue;
            }
            Report::Event(Event::Piece { answer, text }) => {
                retries.piece(&answer, &text);
                continue;
            }
            Report::Event(Event::Read(_) | Event::Held | Event::Stopped) => continue,
            Report::Event(Event::Settled { outcome, .. }) => {
                if repeated {
                    return Ok(Some(Ended {
                        result: None,
                        cause: "repeated",
                    }));
                }
                if let Some(wait) = retries.wait(&outcome) {
                    again = Some(Instant::now() + wait);
                    continue;
                }
                return match outcome {
                    Outcome::Completed if replies <= REPLIES => Ok(Some(Ended::exited(result))),
                    Outcome::Completed | Outcome::Stopped => Ok(Some(Ended::exited(None))),
                    Outcome::Failed(error) => failed(error.message),
                    Outcome::RateLimited { message, .. } => failed(message),
                };
            }
        };
        // Result is the last answer's text (including an empty answer, which emits no Derived::Assistant row).
        for line in &said {
            if serde_json::from_str::<Value>(line)
                .is_ok_and(|e| e["message"]["role"] == "assistant")
            {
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
    if let Err(e) = services
        .store
        .scoped(&worker.agent, async |tx| {
            model::record(tx, purpose, &usage.model, &course).await
        })
        .await
    {
        eprintln!("lina-core: a model call's row is not written: {e}");
    }
}

async fn save(
    services: &Services,
    claimed: &Claimed,
    args: Map<String, Value>,
) -> Result<String, StoreError> {
    let Ok(file) = serde_json::from_value::<Artifact>(Value::Object(args)) else {
        return Ok("the arguments are not {name, text}".to_owned());
    };
    if !artifacts::valid(&file.name) {
        return Ok("the name is empty, absolute or leaves the run's folder".to_owned());
    }
    let kept = artifacts::keep(
        &services.store,
        &services.home,
        claimed.run,
        claimed.claim,
        &file.name,
        file.text.into_bytes(),
    )
    .await;
    Ok(match kept {
        Ok(true) => format!("saved {}", file.name),
        Ok(false) => "the run is no longer running".to_owned(),
        Err(KeepError::Store(e)) => return Err(e),
        Err(KeepError::Io(e)) => format!("the file could not be saved: {e}"),
        Err(KeepError::Pointer) => {
            "the text is a large-file pointer, which only the core writes".to_owned()
        }
        Err(KeepError::StagingFull) => {
            "the core's staging is full until the forge takes its files; save it again later"
                .to_owned()
        }
    })
}
