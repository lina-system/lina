//! The plain subagent: a worker that needs no install. A run whose tool is `subagent` is never offered to a machine;
//! the core starts it, asks the goal agent's model for a few replies, and ends it with the last reply as its result.

use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio::time::Instant;

use crate::artifacts::{self, KeepError};
use crate::model::{Call, Message, Model, Purpose, Request};
use crate::store::{self, AgentId, Store, StoreError};
use crate::talk;
use crate::turn::Services;
use crate::verify;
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
pub async fn run(services: &Services, claimed: Claimed, lease: Duration) {
    let run = claimed.run;
    let result = match converse(services, &claimed, lease).await {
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

/// The model's replies: Some(Some(result)) when it ended with its result, Some(None) when the model failed or never
/// stopped asking for tools, and None when the claim no longer holds the run.
async fn converse(
    services: &Services,
    claimed: &Claimed,
    lease: Duration,
) -> Result<Option<Option<String>>, StoreError> {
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
    let Some((model, effort)) = services
        .store
        .scoped(&agent, async |transaction| {
            Ok(talk::agent(transaction, &agent).await?.map(|row| {
                (
                    row.get::<_, String>("model"),
                    row.get::<_, String>("reasoning_effort"),
                )
            }))
        })
        .await?
    else {
        return Ok(Some(None));
    };
    let session = claimed.run.0.to_string();
    let tools = definitions();
    let mut messages = vec![Message::User {
        content: claimed.brief.clone(),
        parts: Vec::new(),
    }];
    for _ in 0..REPLIES {
        let request = Request {
            purpose: Purpose::Subagent {
                agent: &agent,
                run: claimed.run.0,
            },
            model: &model,
            effort: &effort,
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
