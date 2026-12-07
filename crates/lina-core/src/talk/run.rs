//! A turn of an app conversation on the engine (docs/core/engine.md), with `lina-core serve --engine`. The switch is
//! temporary: it goes when the old loop (crate::turn) is deleted. One engine process runs the turn: it starts on the
//! conversation's stored lines, hears the turn's opening message as one `say`, and ends when the turn settles. The core
//! keeps the prompt and the lines, runs the host tools and answers every "may I" (crate::host); the turn row goes
//! through the states the old loop gives it (crate::talk).
//!
//! Not yet on this path: the per-turn notes, messages that steer a running turn (one that arrives opens the next
//! turn), usage rows, images, hooks, MCP tools and compression. The app's stream gets the turn's messages when it
//! settles, not while they are written.

use std::path::PathBuf;
use std::pin::pin;
use std::time::SystemTime;

use futures_util::StreamExt as _;
use futures_util::future::BoxFuture;
use futures_util::stream::FuturesUnordered;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};

use super::{Kind, Turn, send};
use crate::events;
use crate::failure::{Cause, Failure};
use crate::frames::Frame;
use crate::host::Host;
use crate::store::{StoreError, Transaction};
use crate::tools::{Needs, Tools};
use crate::turn::Services;
use crate::wire::frame::{self, Open, Outcome, When};
use crate::wire::kept;
use crate::wire::lines::Conversation;
use crate::wire::pump::{Handle, Launch, Report};
use crate::wire::session::Event;

/// The engine program `serve --engine` names, and its home: one folder for the install, `<LINA home>/engine`.
pub struct Engine {
    pub program: PathBuf,
    pub home: PathBuf,
}

/// What the turn reads of its rows when it starts, after its stored prompt is kept.
const SETUP: &str =
    "SELECT turns.model, turns.reasoning_effort, agents.workdir, agents.context_window, agents.role,
        conversations.system_prompt
    FROM memory.turns JOIN memory.conversations USING (conversation_id)
        JOIN memory.agents ON agents.agent_id = turns.agent_id
    WHERE turns.turn_id = $1";

/// The turn's messages with text, in the order they were stored.
const SAID: &str = "SELECT uid, content FROM memory.messages
    WHERE turn_id = $1 AND role = 'assistant' AND content <> '' ORDER BY message_id";

/// Where a running turn is: a stop sent to the engine waits for its `settled`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Course {
    Running,
    Stopping,
}

/// How the turn ended.
enum Ended {
    Completed,
    Failed(Failure),
    Stopped,
}

/// The core's answer to one request of the engine.
enum Answer {
    Result {
        id: String,
        text: String,
        is_error: bool,
    },
    Verdict {
        id: String,
        verdict: frame::Verdict,
    },
}

/// What the turn reads when it starts.
struct Setup {
    model: String,
    effort: String,
    workdir: Option<PathBuf>,
    window: i32,
    role: String,
    prompt: String,
}

/// Runs an admitted turn of an app conversation on the engine, sending its frames from `run.started` to `done`. When
/// `stop` resolves first the engine is told to stop and the turn ends as interrupted; one stopped before it started
/// sends no `run.started`.
pub async fn run(
    services: &Services,
    engine: &Engine,
    turn: Turn,
    frames: UnboundedSender<Frame>,
    stop: impl Future<Output = ()>,
) {
    let mut stop = pin!(stop);
    let started = tokio::select! {
        biased;
        () = &mut stop => None,
        started = async {
            send(&frames, Frame::RunStarted { content: turn.content.clone() });
            start(services, engine, &turn, &frames).await
        } => Some(started),
    };
    let ended = match started {
        None => Ended::Stopped,
        Some(Err(failure)) => Ended::Failed(failure),
        Some(Ok(Started {
            setup,
            tools,
            handle,
            mut reports,
        })) => {
            handle.say(turn.content.clone(), When::Now);
            let host = Host {
                store: &services.store,
                agent: &turn.agent,
                conversation: turn.conversation,
                tools,
                workdir: folder(engine, &setup),
                home: services.home.clone(),
            };
            converse(&host, &handle, &mut reports, stop).await
            // The handle drops here: the engine's input closes and the process ends, its last lines still stored.
        }
    };
    match ended {
        Ended::Completed => completed(services, &turn, &frames).await,
        Ended::Failed(failure) => {
            eprintln!(
                "lina-core: turn {} failed on the engine ({}): {}",
                turn.id,
                failure.cause.name(),
                failure.text
            );
            super::fail(&services.store, &turn, &failure).await;
            send(&frames, Frame::Error(failure));
            send(&frames, Frame::Done);
        }
        Ended::Stopped => {
            let last = interrupt(services, &turn).await;
            send(&frames, Frame::RunCancelled { message_id: last });
            send(&frames, Frame::Done);
        }
    }
}

/// A turn whose engine has started.
struct Started {
    setup: Setup,
    tools: Tools,
    handle: Handle,
    reports: UnboundedReceiver<Report>,
}

/// Marks the turn running, keeps its stored prompt, and starts the engine on the conversation's lines with that prompt,
/// the host tools and the turn's model.
async fn start(
    services: &Services,
    engine: &Engine,
    turn: &Turn,
    frames: &UnboundedSender<Frame>,
) -> Result<Started, Failure> {
    let setup = services
        .store
        .scoped(&turn.agent, async |transaction| {
            setup(transaction, turn).await
        })
        .await
        .map_err(Failure::store)?;
    let tools = Tools::host(&Needs {
        agent: &turn.agent,
        conversation: turn.conversation,
        frames,
        kind: Kind::App,
        role: &setup.role,
        services,
        turn,
        workdir: setup.workdir.clone(),
    });
    let open = Open {
        system_prompt: setup.prompt.clone(),
        tools: tools.engine_tools(),
        models: vec![services.model.engine_model(
            &setup.model,
            u64::try_from(setup.window).unwrap_or(0),
            setup.effort != "none",
        )],
        model: setup.model.clone(),
    };
    let mut launch = Launch::new(
        engine.program.clone(),
        folder(engine, &setup),
        engine.home.clone(),
    );
    launch.args = vec!["lina".into()];
    let session = Conversation {
        agent: turn.agent.clone(),
        id: turn.conversation,
    };
    let (handle, reports) = kept::start(&services.store, session, Some(turn.id), open, launch)
        .await
        .map_err(|error| Failure {
            cause: Cause::Unreachable,
            text: error.to_string(),
        })?;
    Ok(Started {
        setup,
        tools,
        handle,
        reports,
    })
}

async fn setup(transaction: &Transaction<'_>, turn: &Turn) -> Result<Setup, StoreError> {
    super::begin(transaction, turn).await?;
    super::keep_prompt(transaction, turn).await?;
    let row = transaction.query_one(SETUP, &[&turn.id]).await?;
    Ok(Setup {
        model: row.get(0),
        effort: row.get(1),
        workdir: row.get::<_, Option<String>>(2).map(PathBuf::from),
        window: row.get(3),
        role: row.get(4),
        prompt: row.get(5),
    })
}

/// The folder the engine runs in: the agent's working folder, else the engine's home.
fn folder(engine: &Engine, setup: &Setup) -> PathBuf {
    setup.workdir.clone().unwrap_or_else(|| engine.home.clone())
}

/// Answers the engine until the turn settles or the session ends. The answers run beside each other and beside the
/// reading, so a slow tool holds neither the engine's other requests nor a stop.
async fn converse(
    host: &Host<'_>,
    handle: &Handle,
    reports: &mut UnboundedReceiver<Report>,
    mut stop: impl Future<Output = ()> + Unpin,
) -> Ended {
    let mut course = Course::Running;
    let mut answers: FuturesUnordered<BoxFuture<'_, Answer>> = FuturesUnordered::new();
    loop {
        tokio::select! {
            () = &mut stop, if course == Course::Running => {
                handle.stop();
                course = Course::Stopping;
            }
            Some(answer) = answers.next() => match answer {
                Answer::Result { id, text, is_error } => handle.tool_result(id, text, is_error),
                Answer::Verdict { id, verdict } => handle.verdict(id, verdict),
            },
            report = reports.recv() => match report {
                Some(Report::Event(Event::ToolCall(call))) => answers.push(Box::pin(async move {
                    let (text, is_error) = host.tool_call(&call).await;
                    Answer::Result { id: call.id, text, is_error }
                })),
                Some(Report::Event(Event::Ask(call))) => answers.push(Box::pin(async move {
                    let verdict = host.ask(&call).await;
                    Answer::Verdict { id: call.id, verdict }
                })),
                Some(Report::Event(Event::Settled(outcome))) => return settled(course, outcome),
                // The lines are stored before they are reported; pieces, usage and reads are not used yet.
                Some(Report::Event(_)) => {}
                Some(Report::End(end)) => {
                    return match course {
                        Course::Stopping => Ended::Stopped,
                        Course::Running => Ended::Failed(Failure {
                            cause: Cause::EndedEarly,
                            text: format!("the engine session ended: {}", end.name()),
                        }),
                    };
                }
                // The pump always reports its end before it drops the channel.
                None => return Ended::Failed(Failure {
                    cause: Cause::EndedEarly,
                    text: "the engine session ended".to_owned(),
                }),
            },
        }
    }
}

/// A stop the core sent ends the turn as interrupted whatever the engine settled it as: the person asked for the stop.
fn settled(course: Course, outcome: Outcome) -> Ended {
    match (course, outcome) {
        (Course::Stopping, _) | (Course::Running, Outcome::Stopped) => Ended::Stopped,
        (Course::Running, Outcome::Completed) => Ended::Completed,
        (Course::Running, Outcome::Failed(failed)) => Ended::Failed(Failure {
            cause: match failed.status {
                Some(400..=499) => Cause::Refused,
                _ => Cause::Unreachable,
            },
            text: failed.message,
        }),
        (
            Course::Running,
            Outcome::RateLimited {
                message,
                retry_after,
            },
        ) => Ended::Failed(Failure {
            cause: Cause::Limit {
                resets: retry_after.map(|wait| SystemTime::now() + wait),
            },
            text: message,
        }),
    }
}

/// Completes the turn and streams each of its messages with text, then the turn's end. Its rows were stored as the
/// engine wrote its lines.
async fn completed(services: &Services, turn: &Turn, frames: &UnboundedSender<Frame>) {
    let committed = services
        .store
        .scoped(&turn.agent, async |transaction| {
            if super::complete(transaction, turn, &None).await? {
                events::append(transaction, &turn.agent).await?;
            }
            let said: Vec<(String, String)> = transaction
                .query(SAID, &[&turn.id])
                .await?
                .iter()
                .map(|row| (row.get(0), row.get(1)))
                .collect();
            let last = super::last(transaction, turn).await?;
            Ok((said, last))
        })
        .await;
    let (said, last) = match committed {
        Ok(committed) => committed,
        Err(error) => {
            let failure = Failure::store(error);
            super::fail(&services.store, turn, &failure).await;
            send(frames, Frame::Error(failure));
            send(frames, Frame::Done);
            return;
        }
    };
    for (uid, content) in said {
        send(
            frames,
            Frame::MessageStarted {
                id: uid.clone(),
                pointer: None,
                call_id: None,
            },
        );
        send(
            frames,
            Frame::AssistantDelta {
                message_id: uid.clone(),
                delta: content.clone(),
            },
        );
        send(
            frames,
            Frame::AssistantCompleted {
                message_id: uid,
                content,
            },
        );
    }
    send(
        frames,
        Frame::RunCompleted {
            message_id: last.unwrap_or_else(|| turn.message.clone()),
            usage: None,
        },
    );
    send(frames, Frame::Done);
}

/// Ends the turn as interrupted and returns its last message the history shows, else its opening message.
async fn interrupt(services: &Services, turn: &Turn) -> String {
    let interrupted = services
        .store
        .scoped(&turn.agent, async |transaction| {
            if super::interrupted(transaction, turn).await? {
                events::append(transaction, &turn.agent).await?;
            }
            super::last(transaction, turn).await
        })
        .await;
    match interrupted {
        Ok(last) => last.unwrap_or_else(|| turn.message.clone()),
        Err(error) => {
            crate::store::report(&error);
            turn.message.clone()
        }
    }
}
