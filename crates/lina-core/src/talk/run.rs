//! A conversation's turn on the engine (docs/core/engine.md). One engine process runs the turn: it starts on an app
//! conversation's stored lines, or empty for a goal's, hears the turn's opening messages as one `say` with the turn's
//! notes, takes each message that steers the turn as another `say`, and ends when the session is idle. The core keeps
//! the prompt and an app conversation's lines, runs the host tools, answers every "may I" (crate::host) and writes a
//! usage row for each model call; the turn row goes through the states of crate::talk. The answer
//! streams in bubbles named as their rows are. A long app conversation is compacted by the core (crate::talk::compact),
//! before the engine starts or while the turn runs: the core then ends the engine and starts another on the shortened
//! lines, which goes on with the same turn. What the engine's `read` tool read is kept as the turn's sources
//! (crate::sources).
//!
//! The images sent with a message go with its `say`. A model that refuses them is asked again in the same turn without
//! them and remembered (crate::model::Magpie).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::future;
use std::iter;
use std::mem;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::time::{Duration, SystemTime};

use chrono::NaiveDate;
use futures_util::StreamExt as _;
use futures_util::future::BoxFuture;
use futures_util::stream::FuturesUnordered;
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use tokio::time::Instant;
use tokio_postgres::Row;
use tokio_postgres::types::Json;
use uuid::Uuid;

use super::{Kind, Turn, compact, send};
use crate::events;
use crate::failure::{Cause, Failure};
use crate::frames::{Frame, Step, ToolCall};
use crate::goal;
use crate::host::Host;
use crate::model::{self, Call, Part, Purpose};
use crate::policy;
use crate::prompt;
use crate::redact;
use crate::services::{AppTools, Services};
use crate::skills;
use crate::sources::{self, Held, Original};
use crate::split::{Piece, Splitter};
use crate::store::{STORE_FAILED, StoreError, Transaction};
use crate::talk::steer;
use crate::tools::{Needs, Tools, secrets};
use crate::wire::before;
use crate::wire::frame::{
    self, Body, CommandEnv, Effort, McpServer, Open, Outcome, Tier, UnknownEffort, Usage, When,
    Words,
};
use crate::wire::kept;
use crate::wire::lines::{self, Conversation, Derived, Rows};
use crate::wire::pump::{Handle, Launch, Report};
use crate::wire::servers::{self, Access, Granted};
use crate::wire::session::{End, Event};

/// The engine program `serve --engine` names, and its home: one folder for the install, `<LINA home>/engine`.
pub struct Engine {
    pub program: PathBuf,
    pub home: PathBuf,
}

/// What the turn reads of its rows when it starts, after its stored prompt is kept.
const SETUP: &str =
    "SELECT turns.model, turns.reasoning_effort, agents.workdir, agents.context_window, agents.role,
        conversations.system_prompt, agents.timezone,
        to_char(now() AT TIME ZONE agents.timezone, 'YYYY-MM-DD'), (SELECT name FROM work.person),
        EXISTS (SELECT FROM memory.messages WHERE uid = $2 AND speaker = 'owner'), agents.mcp_servers
    FROM memory.turns JOIN memory.conversations USING (conversation_id)
        JOIN memory.agents ON agents.agent_id = turns.agent_id
    WHERE turns.turn_id = $1";

/// The messages the turn was admitted with, in order, read before it stores a note: the person's message or a
/// routine's, and for a goal's turn the digest, then the person's words when they opened it.
const OPENING: &str = "SELECT message_id, content, native->'parts' FROM memory.messages
    WHERE turn_id = $1 AND role = 'user' ORDER BY message_id";

/// The place of the turn in its conversation.
const SEQ: &str = "SELECT seq FROM memory.turns WHERE turn_id = $1";

/// The notes of the turn, in the order they were stored: those after its opening messages (`$2`, the last of them),
/// since a goal's digest is marked as a note too.
const NOTES: &str = "SELECT content FROM memory.messages
    WHERE turn_id = $1 AND message_id > $2 AND native ?| array['skills', 'note'] ORDER BY message_id";

/// What a call of the engine's own tools reads in a goal's turn when it does more than read.
const GOAL_WORK: &str = "This call did not run: a goal session never does the work itself. Hand the work to a worker \
                         with plan.";

/// What a call of the engine's own tools reads in a voice check's turn, which offers none.
const NO_OWN_TOOLS: &str = "This tool is not available here.";

/// The tool row of a call of the turn: the last one, should a call id come twice.
const READ_ROW: &str = "SELECT message_id FROM memory.messages
    WHERE turn_id = $1 AND role = 'tool' AND tool_call_id = $2 ORDER BY message_id DESC LIMIT 1";

/// The turn's messages with text, in the order they were stored.
const SAID: &str = "SELECT uid, content FROM memory.messages
    WHERE turn_id = $1 AND role = 'assistant' AND content <> '' ORDER BY message_id";

/// Where a running turn is: a stop sent to the engine waits for its `settled`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Course {
    Running,
    Stopping,
}

/// What a running turn is doing about its length. Only an app conversation's turn leaves `Idle`.
enum Length<'a> {
    Idle,
    /// The last prompt reached the trigger. Only a tool round has a next request to shorten: an answer that ends the
    /// turn leaves the cover to the start of the next one.
    Long,
    /// A round follows the long prompt and the cover runs. The round's answers are kept until it ends, so the
    /// engine reads `hold` before the round can end and no request goes out on the long context meanwhile.
    Covering {
        cover: Cover<'a>,
        kept: Vec<Answer>,
    },
    /// `hold` is out.
    Holding,
    /// The request was refused as too long with `outcome`: no turn runs while the cover does.
    Refused {
        cover: Cover<'a>,
        outcome: Outcome,
    },
}

/// A cover that runs, resolving to whether a place would then change the conversation's row.
type Cover<'a> = BoxFuture<'a, Result<bool, StoreError>>;

impl Length<'_> {
    /// Resolves when the cover that runs ends; never when none does.
    async fn covered(&mut self) -> Result<bool, StoreError> {
        match self {
            Self::Covering { cover, .. } | Self::Refused { cover, .. } => cover.await,
            Self::Idle | Self::Long | Self::Holding => future::pending().await,
        }
    }
}

/// How the turn ended.
enum Ended {
    Completed,
    Failed(Failure),
    Stopped,
}

/// The waits before the second and the third attempt when magpie names none. A longer one that it names is not waited
/// out: a usage limit that resets in an hour is told now.
const WAITS: [Duration; 2] = [Duration::from_secs(2), Duration::from_secs(4)];

/// The wait before another attempt at a model call that failed in a way worth retrying, after `tried` retries of it:
/// the wait the gateway named, else the next of [`WAITS`]. None when no attempt is left, or the named wait is longer
/// than the last of them: a usage limit is told now.
fn backoff(tried: usize, after: Option<Duration>) -> Option<Duration> {
    let wait = *WAITS.get(tried)?;
    match after {
        Some(after) => (after <= WAITS[WAITS.len() - 1]).then_some(after),
        None => Some(wait),
    }
}

/// The longest preview line of a command, in characters.
const PREVIEW: usize = 120;

/// The command's first line, secrets masked, cut to PREVIEW characters.
fn preview(command: &str) -> String {
    let masked = redact::file_content(command, true);
    let line = masked.lines().next().unwrap_or_default();
    match line.char_indices().nth(PREVIEW) {
        Some((end, _)) => format!("{}…", &line[..end]),
        None => line.to_owned(),
    }
}

/// The core's retries of a failed model call in one engine session, by [`backoff`]:
/// the engine does not retry. Of a model call's failure, no status stands for a call that got no answer.
#[derive(Default)]
pub(crate) struct Retries {
    /// The retries of the call that fails now.
    tried: usize,
    /// The answer the last piece with text belonged to.
    spoke: Option<String>,
    /// The last model call had written text when it ended.
    heard: bool,
    /// The session was told to send no more images.
    stripped: bool,
}

impl Retries {
    pub(crate) fn piece(&mut self, answer: &str, text: &str) {
        if !text.is_empty() {
            self.spoke = Some(answer.to_owned());
        }
    }

    pub(crate) fn usage(&mut self, usage: &Usage) {
        self.heard = self.spoke.as_deref() == Some(usage.started_at.to_string().as_str());
        if !usage.failed {
            self.tried = 0;
        }
    }

    /// Whether to run a turn that settled with `outcome` again at once with no image, as the core's own client does
    /// (crate::model::Magpie): the gateway refused for good a request that carried images. Once in a session.
    fn without_images(&mut self, outcome: &Outcome) -> bool {
        let refused = !self.stripped
            && !self.heard
            && matches!(outcome, Outcome::Failed(failed) if failed.model_call
                && failed.images
                && matches!(failed.status, Some(400..=407 | 409..=499))
                && !too_long(failed));
        self.stripped |= refused;
        refused
    }

    /// A run the person's next words start has all its attempts.
    fn reset(&mut self) {
        self.tried = 0;
    }

    /// How long to wait before sending `retry` for a turn that settled with `outcome`; None when it ends as it is. A
    /// call whose text already went out is not asked again.
    pub(crate) fn wait(&mut self, outcome: &Outcome) -> Option<Duration> {
        let after = match outcome {
            Outcome::RateLimited {
                retry_after,
                model_call: true,
                ..
            } => *retry_after,
            Outcome::Failed(failed)
                if failed.model_call && matches!(failed.status, None | Some(408 | 500..=599)) =>
            {
                failed.retry_after
            }
            Outcome::RateLimited { .. }
            | Outcome::Failed(_)
            | Outcome::Completed
            | Outcome::Stopped => return None,
        };
        if self.heard {
            return None;
        }
        let wait = backoff(self.tried, after)?;
        self.tried += 1;
        Some(wait)
    }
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
    kind: Kind,
    /// The opening `say`: the turn's opening messages, their texts joined by a blank line, and their images.
    said: Words,
    model: String,
    effort: String,
    workdir: Option<PathBuf>,
    window: i32,
    role: String,
    prompt: String,
    /// The agent's time zone, for the first line of a steer the turn takes.
    timezone: String,
    /// The person opened the turn in their conversation with the agent, so a blank line between blocks ends a bubble.
    talk: bool,
    /// What the opening `say` puts before its messages: the calendar, the setup and the turn's note rows.
    notes: String,
    /// The names of the MCP servers the agent may use.
    mcp: Vec<String>,
    /// The servers of `mcp` that `mcp.json` defines, read once at the start of the turn: an engine started again for
    /// the turn is given the same ones.
    servers: Vec<McpServer>,
}

/// What the app's stream has of the turn: the bubbles of the answer the engine writes now, and every bubble started.
struct Stream<'a> {
    frames: &'a UnboundedSender<Frame>,
    turn: &'a Turn,
    talk: bool,
    /// What the rows' names are within (crate::wire::lines::named).
    scope: Option<Uuid>,
    answer: Option<Answering>,
    started: HashSet<String>,
    /// The tool calls started on the stream that have no result yet, by call id.
    calls: HashMap<String, ToolCall>,
}

/// The engine's own tools the stream names, which the host table does not hold: the step of each, and the argument
/// its preview shows.
const ENGINE_TOOLS: [(&str, Step, &str); 8] = [
    ("bash", Step::RunningACommand, "command"),
    ("read", Step::ReadingAFile, "path"),
    ("ls", Step::ReadingAFile, "path"),
    ("grep", Step::ReadingAFile, "pattern"),
    ("glob", Step::ReadingAFile, "path"),
    ("find", Step::ReadingAFile, "query"),
    ("edit", Step::WritingAFile, "path"),
    ("write", Step::WritingAFile, "path"),
];

/// The call as the stream names it: a host tool as the table says, an engine tool as [`ENGINE_TOOLS`] does, any other
/// as [`Step::Other`] with no preview.
fn tool_call(tools: &Tools, call: &Call) -> ToolCall {
    let arguments: Value = serde_json::from_str(&call.arguments).unwrap_or(Value::Null);
    let (preview, step) = match ENGINE_TOOLS.iter().find(|(name, ..)| *name == call.name) {
        Some((_, step, key)) => (
            arguments[*key].as_str().map(preview).unwrap_or_default(),
            *step,
        ),
        None => (
            tools.preview(&call.name, &arguments),
            tools.step(&call.name),
        ),
    };
    ToolCall {
        call_id: call.id.clone(),
        tool_name: call.name.clone(),
        preview,
        step,
    }
}

/// The answer the pieces stream, named by its `timestamp`, and how many bubbles of it have started.
struct Answering {
    id: String,
    splitter: Splitter,
    bubbles: usize,
}

impl Stream<'_> {
    fn piece(&mut self, answer: String, text: &str) {
        let mut open = match self.answer.take() {
            Some(open) if open.id == answer => open,
            earlier => {
                // An answer whose line never came, as one a rewrite carried: what its splitter holds still goes out.
                if let Some(Answering {
                    id,
                    splitter,
                    mut bubbles,
                }) = earlier
                {
                    self.send(&id, &mut bubbles, splitter.finish(false));
                }
                Answering {
                    id: answer,
                    splitter: Splitter::new(self.talk),
                    bubbles: 0,
                }
            }
        };
        // No text column holds a NUL, so the row is cut without it (crate::wire::lines) and the stream is too.
        let pieces = open.splitter.push(&text.replace('\0', ""));
        self.send(&open.id, &mut open.bubbles, pieces);
        self.answer = Some(open);
    }

    /// A line is stored. For an answer's line what its splitter still holds goes out, the next piece starts a new
    /// answer, and each of its tool calls starts; a tool result's line ends its call.
    fn line(&mut self, line: &str, tools: &Tools) {
        let rows = lines::derive(line, Some(self.talk));
        let mut calls: Vec<&Call> = Vec::new();
        let mut answer = false;
        for row in &rows {
            match row {
                Derived::Assistant { calls: made, .. } => {
                    answer = true;
                    calls.extend(made);
                }
                // Only a call this turn started: a reopened session closes the calls of a killed turn with results.
                Derived::Tool {
                    call_id, failed, ..
                } => {
                    if let Some(call) = self.calls.remove(call_id) {
                        send(
                            self.frames,
                            Frame::ToolEnded {
                                call,
                                failed: *failed,
                            },
                        );
                    }
                }
            }
        }
        if !answer {
            return;
        }
        if let Some(Answering {
            id,
            splitter,
            mut bubbles,
        }) = self.answer.take()
        {
            self.send(&id, &mut bubbles, splitter.finish(!calls.is_empty()));
        }
        for call in calls {
            let call = tool_call(tools, call);
            self.calls.insert(call.call_id.clone(), call.clone());
            send(self.frames, Frame::ToolStarted(call));
        }
    }

    /// Sends the pieces of the answer `answer`, of which `bubbles` have started.
    fn send(&mut self, answer: &str, bubbles: &mut usize, pieces: Vec<Piece>) {
        let answer = &lines::named(self.scope, answer);
        for piece in pieces {
            let frame = match piece {
                Piece::Start => {
                    let id = lines::uid(&self.turn.agent, self.turn.conversation, answer, *bubbles);
                    *bubbles += 1;
                    self.started.insert(id.clone());
                    Frame::MessageStarted {
                        id,
                        pointer: None,
                        call_id: None,
                    }
                }
                Piece::Text(delta) => Frame::AssistantDelta {
                    message_id: lines::uid(
                        &self.turn.agent,
                        self.turn.conversation,
                        answer,
                        bubbles.saturating_sub(1),
                    ),
                    delta,
                },
            };
            send(self.frames, frame);
        }
    }
}

/// Runs an admitted turn on the engine, sending its frames from `run.started` to `done`. When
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
    let mut stream = Stream {
        frames: &frames,
        turn: &turn,
        talk: false,
        scope: None,
        answer: None,
        started: HashSet::new(),
        calls: HashMap::new(),
    };
    let mut usage = None;
    // The engine's last standard error, redacted, when the turn failed on it: for the core's log only.
    let mut stderr = String::new();
    // What an app turn said to its engines, and where its own lines start.
    let mut said: Option<(usize, Vec<Words>)> = None;
    let ended = match started {
        None => Ended::Stopped,
        Some(Err(failure)) => Ended::Failed(failure),
        Some(Ok(Started {
            setup,
            tools,
            servers,
            handle,
            reports,
            base,
        })) => {
            handle.say(setup.said.clone(), When::Now, Some(setup.notes.clone()));
            stream.talk = setup.talk;
            stream.scope = (setup.kind == Kind::Goal).then_some(turn.id);
            let host = Host {
                store: &services.store,
                agent: &turn.agent,
                conversation: turn.conversation,
                turn: turn.id,
                tools,
                workdir: folder(engine, &setup),
                home: services.home.clone(),
                servers,
                scratch: (setup.kind == Kind::App).then(|| {
                    let folder = secrets::scratch(&services.home, turn.conversation);
                    fs::canonicalize(&folder).unwrap_or(folder)
                }),
                role: setup.role.clone(),
            };
            let mut conversing = Conversing {
                services,
                engine,
                turn: &turn,
                setup,
                handle,
                reports,
                base,
                stream: &mut stream,
                steered: Vec::new(),
                usage: &mut usage,
                reads: HashMap::new(),
            };
            let ended = conversing.converse(&host, stop).await;
            let Conversing {
                handle,
                mut reports,
                setup,
                base,
                steered,
                ..
            } = conversing;
            if setup.kind == Kind::App {
                // The opening `say` as the engine makes its user message of it.
                let opening = Words {
                    text: format!("{}\n\n{}", setup.notes, setup.said.text),
                    images: setup.said.images,
                };
                said = Some((base, iter::once(opening).chain(steered).collect()));
            }
            if matches!(ended, Ended::Failed(_)) {
                stderr = handle.stderr();
            }
            // The turn ends only after the session has: until then a line or a rewrite the engine wrote as its input
            // closed is on its way to the store, and the next turn would read the lines, or a compaction replace
            // them, without it.
            drop(handle);
            while reports.recv().await.is_some() {}
            host.close().await;
            ended
        }
    };
    let Stream { started, calls, .. } = stream;
    if !matches!(ended, Ended::Completed) {
        // A call the engine never answered ends with the turn, so the app does not show it running.
        for call in calls.into_values() {
            send(&frames, Frame::ToolEnded { call, failed: true });
        }
    }
    match ended {
        Ended::Completed => completed(services, &turn, &frames, &started, usage).await,
        Ended::Failed(failure) => {
            carry(services, &turn, said, false).await;
            let stderr = if stderr.is_empty() {
                String::new()
            } else {
                format!("\nthe engine's last standard error:\n{stderr}")
            };
            eprintln!(
                "lina-core: turn {} failed on the engine ({}): {}{stderr}",
                turn.id,
                failure.cause.name(),
                failure.text
            );
            super::fail(&services.store, &turn, &failure).await;
            send(&frames, Frame::Error(failure));
            send(&frames, Frame::Done);
        }
        Ended::Stopped => {
            carry(services, &turn, said, true).await;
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
    servers: BTreeMap<String, Access>,
    handle: Handle,
    reports: UnboundedReceiver<Report>,
    /// How many lines an app conversation held when the engine started: the turn's own come after them.
    base: usize,
}

/// Marks the turn running, keeps its stored prompt, stores its notes, compacts a long app conversation and starts the
/// engine.
async fn start(
    services: &Services,
    engine: &Engine,
    turn: &Turn,
    frames: &UnboundedSender<Frame>,
) -> Result<Started, Failure> {
    let mut setup = services
        .store
        .scoped(&turn.agent, async |transaction| {
            setup(transaction, services, turn).await
        })
        .await
        .map_err(Failure::store)?;
    let session = Conversation {
        agent: turn.agent.clone(),
        id: turn.conversation,
    };
    let mut base = 0;
    if setup.kind == Kind::App {
        if let Some(prompt) = compact::compact(services, turn)
            .await
            .map_err(Failure::store)?
        {
            setup.prompt = prompt;
        }
        base = services
            .store
            .scoped(&turn.agent, async |transaction| {
                lines::count(transaction, &session).await
            })
            .await
            .map_err(Failure::store)?;
    }
    let tools = Tools::host(&Needs {
        agent: &turn.agent,
        conversation: turn.conversation,
        frames,
        kind: setup.kind,
        role: &setup.role,
        services,
        turn,
    });
    // A goal's turn does no work itself, so it is given no server.
    let granted = match setup.kind {
        Kind::App => servers::read(&services.home, &setup.mcp),
        Kind::Goal => Granted::default(),
    };
    setup.servers = granted.servers;
    let (handle, reports) = launch(services, engine, turn, &setup, &tools, base).await?;
    Ok(Started {
        setup,
        tools,
        servers: granted.access,
        handle,
        reports,
        base,
    })
}

/// Starts an engine for the turn with the stored prompt, the host tools and the turn's model: on an app conversation's
/// lines, or on none for a goal's turn, which stands alone. The lines before `base` are of turns that have ended.
async fn launch(
    services: &Services,
    engine: &Engine,
    turn: &Turn,
    setup: &Setup,
    tools: &Tools,
    base: usize,
) -> Result<(Handle, UnboundedReceiver<Report>), Failure> {
    let effort: Effort = setup
        .effort
        .parse()
        .map_err(|error: UnknownEffort| Failure {
            cause: Cause::Store,
            text: format!("the turn's stored effort: {error}"),
        })?;
    let open = Open {
        system_prompt: setup.prompt.clone(),
        tools: tools.engine_tools(),
        models: vec![services.model.engine_model(
            &setup.model,
            u64::try_from(setup.window).unwrap_or(0),
            true,
        )],
        model: setup.model.clone(),
        effort,
        session: turn.conversation.to_string(),
        mcp_servers: setup.servers.clone(),
        tool_limit: services.tool_limit.as_secs(),
        // Read at each launch, as each turn starts its own engine: a value given since the last turn is there.
        env: CommandEnv(services.shells.given(turn.conversation)),
        ended_lines: base,
    };
    let mut launch = Launch::new(
        engine.program.clone(),
        folder(engine, setup),
        engine.home.clone(),
    );
    launch.args = vec!["lina".into()];
    if setup.kind == Kind::App {
        launch.tmp = Some(scratch(services, turn)?);
        launch.held = true;
    }
    let session = Conversation {
        agent: turn.agent.clone(),
        id: turn.conversation,
    };
    let rows = Rows {
        turn: turn.id,
        blank: setup.talk,
        fresh: setup.kind == Kind::Goal,
    };
    let started = match setup.kind {
        Kind::App => kept::start(&services.store, session, Some(rows), open, launch).await,
        Kind::Goal => kept::start_fresh(&services.store, session, rows, open, launch),
    };
    started.map_err(|error| Failure {
        cause: Cause::Unreachable,
        text: error.to_string(),
    })
}

/// The conversation's scratch folder, made when it is not there: the `TMPDIR` of the turn's engine, so a command writes
/// where the secrets tool's `file` source reads (crate::tools::secrets). Absolute, as a command reads `TMPDIR` from its
/// own folder, not the core's.
fn scratch(services: &Services, turn: &Turn) -> Result<PathBuf, Failure> {
    let folder = secrets::scratch(&services.home, turn.conversation);
    fs::create_dir_all(&folder)
        .and_then(|()| fs::canonicalize(&folder))
        .map_err(|error| {
            // The folder's path stays in the core's log.
            eprintln!("lina-core: making {}: {error}", folder.display());
            Failure {
                cause: Cause::Store,
                text: STORE_FAILED.to_owned(),
            }
        })
}

/// A row of [`OPENING`] as the engine is said it: its text, and its images in order.
fn words(row: &Row) -> Words {
    let parts: Option<Json<Vec<Part>>> = row.get(2);
    let images: Vec<String> = parts
        .into_iter()
        .flat_map(|Json(parts)| parts)
        .filter_map(|part| match part {
            Part::ImageUrl { image_url } => Some(image_url.url),
            Part::Text { .. } => None,
        })
        .collect();
    Words {
        text: model::text(row.get(1), images.len()).to_owned(),
        images,
    }
}

/// Starts the turn and stores its notes: the skills the session was not told of and the goals that changed, as the old
/// loop does, or in a goal's turn the library its tasks may name and what the person said about it elsewhere. Those
/// rows are how a later turn of a conversation knows what was told.
async fn setup(
    transaction: &Transaction<'_>,
    services: &Services,
    turn: &Turn,
) -> Result<Setup, StoreError> {
    super::begin(transaction, turn).await?;
    let kind = super::kind(transaction, turn).await?;
    match kind {
        Kind::App => super::keep_prompt(transaction, turn).await?,
        Kind::Goal => goal::keep_rules(transaction, turn).await?,
    }
    let opening = transaction.query(OPENING, &[&turn.id]).await?;
    let (texts, images): (Vec<String>, Vec<Vec<String>>) = opening
        .iter()
        .map(words)
        .map(|words| (words.text, words.images))
        .unzip();
    let opened: i64 = opening.last().map_or(0, |row| row.get(0));
    let row = transaction
        .query_one(SETUP, &[&turn.id, &turn.message])
        .await?;
    let model: String = row.get(0);
    let effort: String = row.get(1);
    let role: String = row.get(4);
    let timezone: String = row.get(6);
    let today =
        NaiveDate::parse_from_str(row.get(7), "%Y-%m-%d").expect("to_char writes YYYY-MM-DD");
    let person: Option<String> = row.get(8);
    match kind {
        Kind::App => skills::note(transaction, &services.home, turn, &role).await?,
        // A goal loads no skill: it names them on a task.
        Kind::Goal => skills::library_note(transaction, &services.home, turn, &role).await?,
    }
    goal::note(transaction, turn, kind, &timezone).await?;
    let mut head = format!(
        "{}\n{}",
        prompt::calendar(today, &timezone),
        prompt::setup(&model, &effort, person.as_deref())
    );
    // In the notes, not the stored prompt, which a conversation keeps from its first turn: a forge set since then is
    // named on the next turn, and the cached prefix stays as it was.
    if let Some(forge) = &services.forge {
        head = format!("{head}\n{}", prompt::inbox(&forge.inbox));
    }
    let mut notes = vec![head];
    notes.extend(
        transaction
            .query(NOTES, &[&turn.id, &opened])
            .await?
            .iter()
            .map(|row| row.get::<_, String>(0)),
    );
    if kind == Kind::App {
        // A goal's turn starts with no history, so it holds no call of a stopped one.
        notes.extend(crate::ask::todo::withdrawn(transaction, turn.id).await?);
    }
    Ok(Setup {
        kind,
        said: Words {
            text: texts.join("\n\n"),
            images: images.concat(),
        },
        model,
        effort,
        workdir: row.get::<_, Option<String>>(2).map(PathBuf::from),
        window: row.get(3),
        role,
        prompt: row.get(5),
        timezone,
        talk: kind == Kind::App && row.get::<_, bool>(9),
        notes: notes.join("\n\n"),
        mcp: row.get(10),
        servers: Vec::new(),
    })
}

/// The folder the engine runs in: the agent's working folder, else the engine's home. A working folder that is gone
/// counts as none: no process starts in a folder that is not there, and the turn would end before the model is asked.
fn folder(engine: &Engine, setup: &Setup) -> PathBuf {
    setup
        .workdir
        .clone()
        .filter(|workdir| workdir.is_dir())
        .unwrap_or_else(|| engine.home.clone())
}

/// The note a goal's turn stored when one of its answers was ready, to say before that answer.
type Heard = Result<Option<String>, StoreError>;

/// Reads, beside an answer of the turn, what the person said about its goal elsewhere since the goal's session last
/// read it. The old loop stored that note before every model request; on the engine a request follows a round's
/// answers, so each answer reads it. On a task of the answer, not the turn's: an answer that waits may hold a
/// connection of the store.
struct Hearing<'a> {
    services: &'a Services,
    turn: &'a Turn,
    /// The agent's time zone in a goal's turn; None in any other, which hears nothing here.
    timezone: Option<String>,
}

impl Hearing<'_> {
    /// Stores the words as the turn's note row and marks them told by it. Returns the row's content.
    async fn hear(&self) -> Heard {
        let Some(timezone) = &self.timezone else {
            return Ok(None);
        };
        self.services
            .store
            .scoped(&self.turn.agent, async |transaction| {
                goal::hear(transaction, self.turn, timezone).await
            })
            .await
    }
}

/// What the turn keeps while an engine runs it.
struct Conversing<'a, 's> {
    services: &'a Services,
    engine: &'a Engine,
    turn: &'a Turn,
    setup: Setup,
    /// The engine that runs the turn now, and what it reports.
    handle: Handle,
    reports: UnboundedReceiver<Report>,
    /// Where the turn's own lines start among the stored ones.
    base: usize,
    stream: &'a mut Stream<'s>,
    /// The usage object of the last model call.
    usage: &'a mut Option<Value>,
    /// What each call read, by call id, until the line that stores the call's tool row.
    reads: HashMap<String, Vec<frame::Read>>,
    /// The steers said to an engine of the turn, as stored.
    steered: Vec<Words>,
}

impl<'a> Conversing<'a, '_> {
    /// Answers the engine until the session is idle or ends. The answers run beside each other and beside the
    /// reading, so a slow tool holds neither the engine's other requests nor a stop. A steer joins the turn as a `say`
    /// while it runs; a `settled` that a steer crossed is passed over, since that steer's run is part of the turn.
    /// A turn grown too long for the window goes on in a new engine on shortened lines ([`Length`]).
    async fn converse(
        &mut self,
        host: &Host<'_>,
        mut stop: impl Future<Output = ()> + Unpin,
    ) -> Ended {
        let mut course = Course::Running;
        // The says sent that no `settled` has counted yet: the opening one so far.
        let mut pending: u32 = 1;
        let mut pushes = self.services.steers.pushes();
        let mut answers: FuturesUnordered<BoxFuture<'_, (Answer, Heard)>> = FuturesUnordered::new();
        match self.steers().await {
            Ok(said) => pending += said,
            Err(failure) => return Ended::Failed(failure),
        }
        let mut retries = Retries::default();
        // When to send the `retry` of a failed turn; no turn runs until then.
        let mut again: Option<Instant> = None;
        let mut length = Length::Idle;
        loop {
            tokio::select! {
                () = &mut stop, if course == Course::Running => {
                    // Between attempts, and after a refusal, the engine has no turn to settle.
                    if again.is_some() || matches!(length, Length::Refused { .. }) {
                        return Ended::Stopped;
                    }
                    // What ran is on record before the stop ends the round.
                    if let Length::Covering { kept, .. } = mem::replace(&mut length, Length::Idle) {
                        kept.into_iter().for_each(|answer| self.answer(answer));
                    }
                    self.handle.stop();
                    course = Course::Stopping;
                }
                Ok(()) = pushes.changed(), if course == Course::Running => match self.steers().await {
                    Ok(said) => {
                        pending += said;
                        // The steer runs the model itself.
                        if said > 0 {
                            let refused = matches!(length, Length::Refused { .. });
                            if refused {
                                length = Length::Idle;
                            }
                            if again.take().is_some() || refused {
                                retries.reset();
                            }
                        }
                    }
                    Err(failure) => return Ended::Failed(failure),
                },
                () = tokio::time::sleep_until(again.unwrap_or_else(Instant::now)), if again.is_some() => {
                    again = None;
                    self.handle.retry();
                    pending += 1;
                }
                covered = length.covered() => {
                    let due = match covered {
                        Ok(due) => due,
                        Err(error) => return Ended::Failed(Failure::store(error)),
                    };
                    match mem::replace(&mut length, Length::Idle) {
                        Length::Covering { kept, .. } => {
                            // Between attempts no turn runs for a hold to reach.
                            if due && again.is_none() {
                                self.handle.hold();
                                length = Length::Holding;
                            }
                            kept.into_iter().for_each(|answer| self.answer(answer));
                        }
                        Length::Refused { outcome, .. } => {
                            match self.shorten_or_stop(&mut stop).await {
                                None => return Ended::Stopped,
                                Some(Ok(true)) => {}
                                Some(Ok(false)) => return settled(course, outcome, retries.heard),
                                Some(Err(failure)) => return Ended::Failed(failure),
                            }
                            pending = match self.resume(&host.tools, retries.stripped).await {
                                Ok(said) => said,
                                Err(failure) => return Ended::Failed(failure),
                            };
                        }
                        Length::Idle | Length::Long | Length::Holding => unreachable!("only a cover ends"),
                    }
                }
                Some((answer, heard)) = answers.next() => {
                    match heard {
                        // A model request follows a round's answers: the engine holds what is said before the last
                        // one for that request. A turn that is stopping says nothing more, and ends interrupted, so
                        // the words its note holds are read again by the goal's next turn.
                        Ok(Some(note)) if course == Course::Running => {
                            let note = Words::from(note);
                            self.handle.say(note.clone(), When::Now, None);
                            self.steered.push(note);
                            pending += 1;
                        }
                        Ok(_) => {}
                        Err(error) => return Ended::Failed(Failure::store(error)),
                    }
                    match &mut length {
                        Length::Covering { kept, .. } => kept.push(answer),
                        _ => self.answer(answer),
                    }
                }
                report = self.reports.recv() => match report {
                    Some(Report::Event(Event::ToolCall(call))) => {
                        self.covers(&mut length);
                        let hearing = self.hearing();
                        answers.push(Box::pin(async move {
                            let (text, is_error) = host.tool_call(&call).await;
                            (Answer::Result { id: call.id, text, is_error }, hearing.hear().await)
                        }));
                    }
                    Some(Report::Event(Event::Ask(ask))) => {
                        self.covers(&mut length);
                        let refused = self.refused(ask.tier);
                        let hearing = self.hearing();
                        answers.push(Box::pin(async move {
                            let verdict = match refused {
                                Some(reason) => frame::Verdict::Block { reason: reason.to_owned() },
                                None => host.ask(&ask).await,
                            };
                            (Answer::Verdict { id: ask.id, verdict }, hearing.hear().await)
                        }));
                    }
                    Some(Report::Event(Event::Piece { answer, text })) => {
                        retries.piece(&answer, &text);
                        self.stream.piece(answer, &text);
                    }
                    // The lines are stored before they are reported.
                    Some(Report::Event(Event::Line(line))) => {
                        self.stream.line(&line, &host.tools);
                        self.keep_reads(host, &line).await;
                    }
                    Some(Report::Event(Event::Usage(usage))) => {
                        retries.usage(&usage);
                        self.usage(&usage).await;
                        if course == Course::Running && matches!(length, Length::Idle) && self.long(&usage) {
                            length = Length::Long;
                        }
                    }
                    Some(Report::Event(Event::Settled { says, outcome })) => {
                        pending = pending.saturating_sub(says);
                        // The engine drops a hold its turn did not reach, and a turn that ended has no next request.
                        if matches!(length, Length::Holding | Length::Long) {
                            length = Length::Idle;
                        }
                        // The model answered without the images. A stopped call has not shown that.
                        if retries.stripped && matches!(outcome, Outcome::Completed) {
                            self.services.model.refuse(&self.setup.model);
                        }
                        if course == Course::Running && pending == 0 && retries.without_images(&outcome) {
                            // At once: a steer cancels a retry that waits, and this one is not sent again.
                            self.handle.retry_without_images();
                            pending += 1;
                        } else if course == Course::Running && pending == 0
                            && let Some(wait) = retries.wait(&outcome)
                        {
                            again = Some(Instant::now() + wait);
                        } else if course == Course::Stopping || pending == 0 {
                            if course == Course::Running && self.setup.kind == Kind::App
                                && matches!(&outcome, Outcome::Failed(failed) if too_long(failed))
                            {
                                length = Length::Refused { cover: self.cover(), outcome };
                            } else {
                                return settled(course, outcome, retries.heard);
                            }
                        }
                    }
                    // A tool result's line can come in a rewrite instead.
                    Some(Report::Event(Event::Rewrite { lines, .. })) => {
                        for line in &lines {
                            self.keep_reads(host, line).await;
                        }
                    }
                    Some(Report::Event(Event::Read(read))) => {
                        self.reads.entry(read.call.clone()).or_default().push(read);
                    }
                    // The engine waits for its session to end, whatever the core has made of the hold since.
                    Some(Report::Event(Event::Held)) => {
                        if course == Course::Stopping {
                            return Ended::Stopped;
                        }
                        length = Length::Idle;
                        // The turn goes on whether or not the place changed the row.
                        match self.shorten_or_stop(&mut stop).await {
                            None => return Ended::Stopped,
                            Some(Err(failure)) => return Ended::Failed(failure),
                            Some(Ok(_)) => {}
                        }
                        pending = match self.resume(&host.tools, retries.stripped).await {
                            Ok(said) => said,
                            Err(failure) => return Ended::Failed(failure),
                        };
                    }
                    Some(Report::End(end)) => {
                        return match course {
                            Course::Stopping => Ended::Stopped,
                            Course::Running => Ended::Failed(ended_early(&end)),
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

    fn answer(&self, answer: Answer) {
        match answer {
            Answer::Result { id, text, is_error } => self.handle.tool_result(id, text, is_error),
            Answer::Verdict { id, verdict } => self.handle.verdict(id, verdict),
        }
    }

    /// Whether the call's prompt reached 3/4 of the window in a turn that can be compacted.
    fn long(&self, usage: &Usage) -> bool {
        let window = u64::try_from(self.setup.window).unwrap_or(0);
        self.setup.kind == Kind::App && !usage.failed && prompt_tokens(usage) * 4 >= window * 3
    }

    /// Starts the cover when a tool round follows a long prompt.
    fn covers(&self, length: &mut Length<'a>) {
        if matches!(length, Length::Long) {
            *length = Length::Covering {
                cover: self.cover(),
                kept: Vec::new(),
            };
        }
    }

    fn cover(&self) -> Cover<'a> {
        let (services, turn) = (self.services, self.turn);
        let window = i64::from(self.setup.window);
        Box::pin(async move {
            compact::cover(services, turn, window).await?;
            compact::due(services, turn).await
        })
    }

    /// [`Self::shorten`], unless a stop comes first: None. Dropping it cancels the place's writes with their connection
    /// (crate::store), so the session stays as the old engine stored it, and the stop cuts the old engine's lines that
    /// still wait for the store (crate::wire::kept).
    async fn shorten_or_stop(
        &mut self,
        stop: &mut (impl Future<Output = ()> + Unpin),
    ) -> Option<Result<bool, Failure>> {
        let shortened = tokio::select! {
            biased;
            () = stop => None,
            shortened = self.shorten() => Some(shortened),
        };
        if shortened.is_none() {
            self.handle.stop();
        }
        shortened
    }

    /// Ends the engine's session and then shortens the one it stored: in this order, so no line of the old engine lands
    /// after the new ones. True when the row changed.
    async fn shorten(&mut self) -> Result<bool, Failure> {
        // Not by dropping the handle, which keeps the engine's standard error for a turn that fails here.
        self.handle.ender().end(End::Reopened);
        while let Some(report) = self.reports.recv().await {
            if let Report::End(end @ (End::Size | End::Store)) = report {
                return Err(ended_early(&end));
            }
        }
        let placed = compact::place_running(self.services, self.turn, self.base)
            .await
            .map_err(Failure::store)?;
        let Some(placed) = placed else {
            return Ok(false);
        };
        self.setup.prompt = placed.prompt;
        self.base = placed.base;
        Ok(true)
    }

    /// Starts a new engine on the stored lines and has it go on with the turn they end in. A steer the engine before it
    /// had not taken in has no line, so the person's words would be lost with that engine: it is said again. Returns
    /// how many frames the new engine has to settle.
    async fn resume(&mut self, tools: &Tools, stripped: bool) -> Result<u32, Failure> {
        let mut heard = compact::heard(self.services, self.turn, self.base)
            .await
            .map_err(Failure::store)?;
        (self.handle, self.reports) = launch(
            self.services,
            self.engine,
            self.turn,
            &self.setup,
            tools,
            self.base,
        )
        .await?;
        // The engine before this one was told to send no images, and no call has yet shown the model takes none.
        if stripped {
            self.handle.retry_without_images();
        } else {
            self.handle.retry();
        }
        let mut said = 1;
        for steer in &self.steered {
            match heard.iter().position(|text| *text == steer.text) {
                Some(at) => drop(heard.swap_remove(at)),
                None => {
                    self.handle.say(steer.clone(), When::Now, None);
                    said += 1;
                }
            }
        }
        Ok(said)
    }

    /// Why a call of the engine's own tools does not reach the rule table, when the turn's kind does not offer it: a
    /// voice check offers none, and a goal's turn only those that read.
    fn refused(&self, tier: Tier) -> Option<&'static str> {
        match (self.setup.kind, self.services.app_tools) {
            (Kind::App, AppTools::All) => None,
            (Kind::App, AppTools::Cards) => Some(NO_OWN_TOOLS),
            (Kind::Goal, _) => (tier != Tier::Read).then_some(GOAL_WORK),
        }
    }

    /// Stores the steers that wait as user rows of the turn and says each to the engine. Returns how many it said.
    async fn steers(&mut self) -> Result<u32, Failure> {
        let stored = steer::take(self.services, self.turn, &self.setup.timezone).await?;
        for words in &stored {
            self.handle.say(words.clone(), When::Now, None);
        }
        let said = u32::try_from(stored.len()).unwrap_or(u32::MAX);
        self.steered.extend(stored);
        Ok(said)
    }

    /// What an answer of this turn reads of the goal's words once it is ready.
    fn hearing(&self) -> Hearing<'a> {
        Hearing {
            services: self.services,
            turn: self.turn,
            timezone: (self.setup.kind == Kind::Goal).then(|| self.setup.timezone.clone()),
        }
    }

    /// Keeps what the call of a tool result's stored `line` read as the turn's sources, linked to that row. A read
    /// whose line never comes goes with the turn. A row that cannot be written is reported and never fails the turn.
    async fn keep_reads(&mut self, host: &Host<'_>, line: &str) {
        if self.reads.is_empty() {
            return;
        }
        // What an MCP server answered may hold a value of the server's own sign-in.
        let mut secrets: Vec<String> = host
            .servers
            .values()
            .flat_map(|access| access.secrets.iter().cloned())
            .collect();
        secrets.sort_by_key(|secret| std::cmp::Reverse(secret.len()));
        for row in lines::derive(line, None) {
            let Derived::Tool { call_id, .. } = row else {
                continue;
            };
            let Some(reads) = self.reads.remove(&call_id) else {
                continue;
            };
            let turn = self.turn;
            for read in reads {
                let secrets = secrets.clone();
                // Masking a large file's text is not work for the thread that serves the turn's stream.
                let original = tokio::task::spawn_blocking(move || original(read, &secrets))
                    .await
                    .expect("masking a text does not panic");
                let written = self
                    .services
                    .store
                    .scoped(&turn.agent, async |transaction| {
                        let row = transaction
                            .query_one(READ_ROW, &[&turn.id, &call_id])
                            .await?;
                        sources::keep(transaction, turn, row.get(0), &original).await
                    })
                    .await;
                if let Err(error) = written {
                    eprintln!("lina-core: a read's source is not written: {error}");
                }
            }
        }
    }

    /// Writes the call's row of `memory.model_calls` and keeps its usage as the turn's last. A row that cannot be
    /// written is reported and never fails the turn, as for the core's own calls.
    async fn usage(&mut self, usage: &Usage) {
        // The engine counts nothing for a call whose reply reported no usage, or that failed before one. No call has
        // a prompt of no tokens, so that is no usage, as on the old loop: a stored 0 would be read as the prompt's
        // size by the next turn's compaction trigger.
        let object = (prompt_tokens(usage) + usage.output > 0).then(|| gateway(usage));
        let course = model::Course {
            started: SystemTime::UNIX_EPOCH + Duration::from_millis(usage.started_at),
            duration: Duration::from_millis(usage.duration_ms),
            first_token: usage.first_token_ms.map(Duration::from_millis),
            usage: object.clone(),
            failed: usage.failed,
        };
        let (agent, turn) = (&self.turn.agent, self.turn.id);
        let purpose = match self.setup.kind {
            Kind::App => Purpose::Turn { agent, turn },
            Kind::Goal => Purpose::GoalTurn { agent, turn },
        };
        let written = self
            .services
            .store
            .scoped(&self.turn.agent, async |transaction| {
                model::record(transaction, purpose, &usage.model, &course).await
            })
            .await;
        if let Err(error) = written {
            eprintln!("lina-core: a model call's row is not written: {error}");
        }
        *self.usage = object;
    }
}

/// A `read` as the original kept of it: the path or address and the text masked as the core's own file read masks them,
/// and each of `secrets`, the values of the turn's MCP servers, masked too, so no secret reaches the store as it is.
fn original(read: frame::Read, secrets: &[String]) -> Original {
    let (origin, secret) = match read.kind {
        sources::Kind::WebPage => (redact::url_credentials(&read.source), false),
        // The tool's name, which names no file.
        sources::Kind::ToolResult => (read.source.clone(), false),
        sources::Kind::File => (
            read.source.clone(),
            policy::read::is_secret_file(Path::new(&read.source)),
        ),
    };
    let held = match read.body {
        Body::Text { text } => Held::text(redact::file_content(
            &redact::key_blocks(&redact::exact(secrets, &text)),
            secret,
        )),
        Body::Digest { sha256, bytes } => Held::Reference { sha256, bytes },
    };
    Original {
        kind: read.kind,
        // A fetched address may carry a value of the server's own sign-in too.
        origin: redact::file_content(&redact::exact(secrets, &origin), false),
        held,
    }
}

/// The whole prompt of a call, what the provider cached of it included.
fn prompt_tokens(usage: &Usage) -> u64 {
    usage.input + usage.cache_read + usage.cache_write
}

/// A `usage` frame in the gateway's shape, which the usage routes and `turns.usage ->> 'prompt_tokens'` read.
pub(crate) fn gateway(usage: &Usage) -> Value {
    let prompt = prompt_tokens(usage);
    let mut object = json!({
        "prompt_tokens": prompt,
        "completion_tokens": usage.output,
        "total_tokens": prompt + usage.output,
        "prompt_tokens_details": {"cached_tokens": usage.cache_read},
    });
    if let Some(cost) = usage.cost {
        object["cost"] = json!(cost);
    }
    object
}

/// Whether the model refused the request as longer than its context window, by the rule of the core's own client. The
/// engine passes the gateway's error code on in its message, as `(type=context_length_exceeded)`.
fn too_long(failed: &frame::Failed) -> bool {
    let message = failed.message.to_lowercase();
    matches!(failed.status, Some(400 | 413))
        && (message.contains("context_length_exceeded")
            || model::TOO_LONG.iter().any(|words| message.contains(words)))
}

/// Why a session that ended under a running turn fails it. The store's own words went to the core's log when the
/// line was refused.
fn ended_early(end: &End) -> Failure {
    match end {
        End::Store => Failure {
            cause: Cause::Store,
            text: STORE_FAILED.to_owned(),
        },
        _ => Failure {
            cause: Cause::EndedEarly,
            text: format!("the engine session ended: {}", end.name()),
        },
    }
}

/// A stop the core sent ends the turn as interrupted whatever the engine settled it as: the person asked for the stop.
/// A model call that failed after its text went out (`heard`) broke off: the model was reached. A turn that could not
/// go on ended no call, so what an earlier call said does not count.
fn settled(course: Course, outcome: Outcome, heard: bool) -> Ended {
    match (course, outcome) {
        (Course::Stopping, _) | (Course::Running, Outcome::Stopped) => Ended::Stopped,
        (Course::Running, Outcome::Completed) => Ended::Completed,
        (Course::Running, Outcome::Failed(failed)) => Ended::Failed(Failure {
            cause: match failed.status {
                Some(400..=499) => Cause::Refused,
                _ if heard && failed.model_call => Cause::EndedEarly,
                _ => Cause::Unreachable,
            },
            text: failed.message,
        }),
        (
            Course::Running,
            Outcome::RateLimited {
                message,
                retry_after,
                ..
            },
        ) => Ended::Failed(Failure {
            cause: Cause::Limit {
                resets: retry_after.map(|wait| SystemTime::now() + wait),
            },
            text: message,
        }),
    }
}

/// Completes the turn with the last call's usage and ends each of its messages with text on the stream, then the
/// turn. A message the stream never started, because no piece named it, is sent whole first. Its rows were stored as
/// the engine wrote its lines.
async fn completed(
    services: &Services,
    turn: &Turn,
    frames: &UnboundedSender<Frame>,
    started: &HashSet<String>,
    usage: Option<Value>,
) {
    let committed = services
        .store
        .scoped(&turn.agent, async |transaction| {
            if super::complete(transaction, turn, &usage).await? {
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
        if !started.contains(&uid) {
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
        }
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
            usage,
        },
    );
    send(frames, Frame::Done);
}

/// Keeps in the session what the turn said and the engine took no line of, and after a stop the text of the answer it
/// cut, so the next turn's request carries them as the history shows them (lina#282, lina#251). An engine drops a say
/// it had not run when it stops or dies, and leaves an answer it aborted out of every later request. `said` is None
/// when no engine started: the turn's opening messages are then carried as they are stored. Nothing for a goal's turn,
/// whose session stands alone. Runs after the last engine of the turn is gone. A failure to keep them is reported:
/// the turn has ended already.
async fn carry(services: &Services, turn: &Turn, said: Option<(usize, Vec<Words>)>, stopped: bool) {
    let session = Conversation {
        agent: turn.agent.clone(),
        id: turn.conversation,
    };
    let kept = services
        .store
        .scoped(&turn.agent, async |transaction| {
            if super::kind(transaction, turn).await? == Kind::Goal {
                return Ok(());
            }
            let mut stored = lines::read(transaction, &session).await?;
            // An engine opens a session with no line empty, so one the turn's engine kept no line of starts from its
            // rows before the turn, as `data lines` writes them, and the turn's own messages follow.
            let seeded = stored.is_empty();
            if seeded {
                let seq: i64 = transaction.query_one(SEQ, &[&turn.id]).await?.get(0);
                stored = before::image(transaction, turn.conversation, Some(seq))
                    .await?
                    .lines;
                lines::seed(transaction, &session, &stored).await?;
            }
            let (base, says) = match said {
                Some((_, says)) if seeded => (stored.len(), says),
                Some(said) => said,
                None => (
                    stored.len(),
                    transaction
                        .query(OPENING, &[&turn.id])
                        .await?
                        .iter()
                        .map(words)
                        .collect(),
                ),
            };
            let own: Vec<Value> = stored
                .get(base..)
                .unwrap_or_default()
                .iter()
                .filter_map(|line| serde_json::from_str(line).ok())
                .collect();
            let mut heard: Vec<String> = own
                .iter()
                .filter(|entry| entry["type"] == "message" && entry["message"]["role"] == "user")
                .map(|entry| compact::text(&entry["message"]["content"]))
                .collect();
            let at = SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .map_or(0, |since| {
                    i64::try_from(since.as_millis()).unwrap_or(i64::MAX)
                });
            let timestamp = chrono::DateTime::from_timestamp_millis(at)
                .expect("now is within chrono's range")
                .format("%Y-%m-%dT%H:%M:%S%.3fZ")
                .to_string();
            let mut messages: Vec<Value> = Vec::new();
            for say in says {
                match heard.iter().position(|text| *text == say.text) {
                    Some(at) => drop(heard.swap_remove(at)),
                    None => {
                        let content: Vec<Value> =
                            iter::once(json!({"type": "text", "text": say.text}))
                                .chain(say.images.iter().map(|url| before::image_block(url)))
                                .collect();
                        messages.push(json!({"role": "user", "content": content, "timestamp": at}));
                    }
                }
            }
            // The copy keeps the answer's own time, which names its row (crate::wire::lines::derive).
            if stopped
                && let Some(cut) = own
                    .iter()
                    .rev()
                    .find(|entry| {
                        entry["type"] == "message"
                            && entry["message"]["role"] == "assistant"
                            && entry["message"]["stopReason"] == "aborted"
                    })
                    .and_then(|entry| mended(&entry["message"]))
            {
                messages.push(cut);
            }
            // The title slot and the header are no entry: a message after them alone has no parent.
            let mut parent = stored
                .iter()
                .rev()
                .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                .find(|entry| entry.get("parentId").is_some())
                .map_or(Value::Null, |entry| entry["id"].clone());
            let lines: Vec<String> = messages
                .into_iter()
                .map(|message| {
                    let id = Uuid::new_v4().simple().to_string()[..8].to_owned();
                    let line = json!({"type": "message", "id": id, "parentId": parent,
                        "timestamp": timestamp, "message": message});
                    parent = json!(id);
                    line.to_string()
                })
                .collect();
            lines::carry(transaction, &session, &lines).await
        })
        .await;
    if let Err(error) = kept {
        crate::store::report(&error);
    }
}

/// An aborted answer as one that ended: its text alone, which the person read. None when it has no text.
fn mended(message: &Value) -> Option<Value> {
    let parts: Vec<&Value> = message["content"]
        .as_array()?
        .iter()
        .filter(|part| {
            part["type"] == "text" && part["text"].as_str().is_some_and(|text| !text.is_empty())
        })
        .collect();
    if parts.is_empty() {
        return None;
    }
    let mut mended = message.clone();
    mended["content"] = json!(parts);
    mended["stopReason"] = json!("stop");
    if let Some(fields) = mended.as_object_mut() {
        fields.remove("errorMessage");
        fields.remove("errorId");
    }
    Some(mended)
}

/// Ends the turn as interrupted and returns its last message the history shows, else its opening message.
async fn interrupt(services: &Services, turn: &Turn) -> String {
    let interrupted = services
        .store
        .scoped(&turn.agent, async |transaction| {
            // The cards the turn's calls opened end with it. Before the turn's row: a work change takes the events
            // lock first.
            crate::ask::todo::withdraw(transaction, turn.id).await?;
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
