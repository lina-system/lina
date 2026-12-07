//! One turn: admit, call, then commit or fail, each step one scoped transaction, none open while the model answers or
//! a tool runs. A reply that asks for tools is a round (crate::round), and the model is called again. A stop drops the
//! turn wherever it waits and one more transaction ends it as interrupted. The turn row holds the committed state.
//! What a running turn has said and not stored is [`Running`], on [`Services`], and a restart forgets it.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use chrono::NaiveDate;
use serde_json::{Value, json};
use tokio::sync::Notify;
use tokio::sync::mpsc::{self, UnboundedSender};
use uuid::Uuid;

use crate::ask::Questions;
use crate::compress::compress;
use crate::events;
use crate::failure::{Cause, Failure};
use crate::forge::Git;
use crate::frames::{Frame, ToolCall};
use crate::goal;
use crate::hooks::{At, Hooks};
use crate::mcp::Servers;
use crate::model::{
    self, Call, Embedding, Magpie, Message, Model, ModelError, Out, Purpose, Request,
};
use crate::prompt;
use crate::round::{self, Outcome, Round};
use crate::skills;
use crate::split::{Piece, Splitter};
use crate::steer::{self, Steers};
use crate::store::{AgentId, Store, StoreError, Transaction, report};
use crate::talk::{Kind, Reply, Said, Turn, agent, insert_note, insert_reply, send, system, uid};
use crate::tools::{Needs, Shells, Tools};
use crate::wire::before::{TRANSCRIPT, answered, message};
use crate::work::secrets::Vault;

/// The stored prompt of the conversation `$1` when none of its turns ended within the cache life of `$2` seconds. A
/// turn ends right after its last answer, so its end bounds the conversation's last model request.
const PAUSED: &str = "SELECT system_prompt FROM memory.conversations AS c
    WHERE conversation_id = $1 AND NOT EXISTS (SELECT FROM memory.turns AS t
        WHERE t.conversation_id = c.conversation_id AND t.ended_at > now() - make_interval(secs => $2))";

const RENDERED: &str =
    "UPDATE memory.conversations SET system_prompt = $2 WHERE conversation_id = $1";

/// The conversation's task starts a turn when every earlier one has ended.
const START_TURN: &str =
    "UPDATE memory.turns SET state = 'running' WHERE turn_id = $1 AND state = 'queued'";

/// What every request of the turn shares, and the prompt tokens of the conversation's last answer before the turn.
const REQUEST: &str =
    "SELECT turns.model, turns.reasoning_effort, agents.workdir, agents.timezone, agents.context_window,
        (SELECT (last.usage ->> 'prompt_tokens')::numeric::bigint FROM memory.turns AS last
         WHERE last.conversation_id = turns.conversation_id AND last.seq < turns.seq
             AND jsonb_typeof(last.usage -> 'prompt_tokens') = 'number'
         ORDER BY last.seq DESC LIMIT 1),
        conversations.kind, agents.role, (SELECT name FROM work.person),
        EXISTS (SELECT FROM memory.messages WHERE uid = $2 AND speaker = 'owner')
    FROM memory.turns JOIN memory.conversations USING (conversation_id)
        JOIN memory.agents ON agents.agent_id = turns.agent_id
    WHERE turns.turn_id = $1";

/// The stored system prompt, the summary block that follows it, whether the block holds what the store lost,
/// today's date in the agent's time zone `$2` by the store's clock, and the cut.
const PROMPT: &str =
    "SELECT system_prompt, summary, stale, to_char(now() AT TIME ZONE $2::text, 'YYYY-MM-DD'), coalesce(after_turn, 0)
    FROM memory.conversations WHERE conversation_id = $1";

const COMPLETE: &str = "UPDATE memory.turns SET state = 'complete', usage = $2, ended_at = now()
    WHERE turn_id = $1 AND state = 'running'";

const STATE: &str = "SELECT state FROM memory.turns WHERE turn_id = $1";

/// Also from `queued`: a turn whose start failed never became `running`.
const FAIL: &str = "UPDATE memory.turns SET state = 'failed', error = $2, cause = $3, resets_at = $4, ended_at = now()
    WHERE turn_id = $1 AND state IN ('queued', 'running')";

/// The most of a stopped reply's text a stop stores, in bytes. Storing grows with the text, and a stop ends its turn
/// at once however much has streamed.
const STOPPED_KEPT: usize = 256 << 10;

/// Also from `queued`: a turn stopped while it waited never started.
const INTERRUPT: &str = "UPDATE memory.turns SET state = 'interrupted', ended_at = now()
    WHERE turn_id = $1 AND state IN ('queued', 'running')";

/// The turn's last message as the history shows it, so never a note or a goal turn's digest; a goal session's wake may
/// have none.
const LAST: &str = "SELECT uid FROM memory.messages
    WHERE turn_id = $1 AND (native ?| array['skills', 'machines', 'hook', 'note']) IS NOT TRUE
        AND (role = 'user' OR (role = 'assistant' AND content <> ''))
    ORDER BY message_id DESC LIMIT 1";

const NO_TEXT: &str = "the model answered with no text";
const LOST: &str = "the turn ended before its reply was stored";

/// The most times the pre_verify hooks may keep one turn going.
const NUDGES: u32 = 3;

/// The waits before the second and the third attempt when magpie names none. A longer one that it names is not waited
/// out: a usage limit that resets in an hour is told now.
const WAITS: [Duration; 2] = [Duration::from_secs(2), Duration::from_secs(4)];

/// Which tools an app turn offers. A goal turn offers the goal tools either way.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum AppTools {
    /// Every app tool, and the home's MCP servers.
    All,
    /// `goal_open`, `todo_open`, `search` and `open`, and `secrets` when [`Services::secrets`] is some, since
    /// `--secrets <vault>` is the switch that names a vault for the check to write to.
    Cards,
}

/// What turns are served with. The fields are in name order: a part that serves turns adds its field here and its value
/// where serve builds it, so run and answer take no argument for it.
pub struct Services {
    /// Which tools an app turn offers.
    pub app_tools: AppTools,
    /// Embeds what the search and the embed refiner read.
    pub embed: Embedding,
    /// Where a proven run's files are committed, and whose inbox is checked out for the agents' file tools; None when
    /// the core has no forge.
    pub forge: Option<Arc<Git>>,
    /// The LINA home, whose credential stores the tools never read.
    pub home: PathBuf,
    /// The shell hooks of the home, run at points of each turn.
    pub hooks: Hooks,
    pub model: Magpie,
    /// The questions the turns wait on. They are this process's memory, so a restart forgets them.
    pub questions: Arc<Questions>,
    /// Wakes the refine loop (crate::refine) when a turn ends; nothing waits for what it does.
    pub refine: Notify,
    /// The unstored reply of each conversation's running turn. This process's memory, as the steers are.
    pub running: Running,
    /// The install's vault: `terminal` reads an item from it for one command, a task reaches it through the plan tool
    /// and the claim, and the `secrets` tool lists and writes. None answers `secrets_off`.
    pub secrets: Option<Arc<Vault>>,
    /// The MCP servers of the home. An app turn offers their tools when [`AppTools`] is [`AppTools::All`].
    pub servers: Servers,
    /// Where each conversation's shell stands. They are this process's memory, so a restart forgets them.
    pub shells: Shells,
    /// The messages the person sent while a turn of their conversation ran. This process's memory, as the questions.
    pub steers: Steers,
    pub store: Store,
    /// The longest a tool call may hold a turn.
    pub tool_limit: Duration,
}

/// What each running turn has said and not stored, keyed by conversation. One turn runs per conversation. A restart
/// forgets it, as it forgets a steer, and a kill of the core stores none of a stream.
#[derive(Default)]
pub struct Running {
    messages: Mutex<HashMap<Uuid, Vec<Said>>>,
}

impl Running {
    fn lock(&self) -> MutexGuard<'_, HashMap<Uuid, Vec<Said>>> {
        self.messages.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn clear(&self, conversation: Uuid) {
        self.lock().remove(&conversation);
    }

    pub(crate) fn snapshot(&self, conversation: Uuid) -> Vec<Said> {
        self.lock().get(&conversation).cloned().unwrap_or_default()
    }

    fn apply(&self, conversation: Uuid, piece: Piece, agent: &AgentId) -> Frame {
        let mut messages = self.lock();
        let said = messages.entry(conversation).or_default();
        match piece {
            Piece::Start => {
                let id = uid(agent);
                said.push(Said {
                    uid: id.clone(),
                    content: String::new(),
                });
                Frame::MessageStarted {
                    id,
                    pointer: None,
                    call_id: None,
                }
            }
            Piece::Text(delta) => {
                let message = said
                    .last_mut()
                    .expect("the splitter starts a message before its text");
                message.content.push_str(&delta);
                Frame::AssistantDelta {
                    message_id: message.uid.clone(),
                    delta,
                }
            }
        }
    }
}

/// Clears the conversation's unstored reply when dropped. [`run`] holds it across the `select`, so a stop can store
/// the text before the drop.
struct Unstored<'a> {
    running: &'a Running,
    conversation: Uuid,
}

impl Drop for Unstored<'_> {
    fn drop(&mut self) {
        self.running.clear(self.conversation);
    }
}

/// What every request of the turn shares, read once when the turn starts.
struct Context {
    model: String,
    effort: String,
    workdir: Option<PathBuf>,
    /// The agent's time zone, for the first line of a steer or a note the turn takes.
    timezone: String,
    kind: Kind,
    /// The model's context window in tokens.
    window: i64,
    /// The prompt tokens of the conversation's last answer before the turn.
    tokens: Option<i64>,
    /// The agent's role, which decides the skills it is offered.
    role: String,
    /// The person's display name, when the install has one.
    person: Option<String>,
    /// The person opened the turn in their conversation with the agent, so a blank line between blocks ends a message.
    talk: bool,
}

/// One model request as the store holds it: the system message, which is the stored prompt and the summary block, and
/// the messages after the cut.
struct Prompt {
    system: String,
    messages: Vec<Message>,
    /// The block holds what the store no longer has.
    stale: bool,
}

impl Context {
    /// What every hook event of `turn` shares.
    fn at<'a>(&'a self, turn: &'a Turn) -> At<'a> {
        At {
            agent: &turn.agent,
            conversation: turn.conversation,
            turn: turn.id,
            model: &self.model,
            workdir: self.workdir.as_deref(),
        }
    }
}

/// A committed turn: every message with text it said in any round, its last message, and the usage of its last call.
struct Answer {
    said: Vec<Said>,
    last: String,
    usage: Option<Value>,
}

/// After a pause longer than the cache life, the conversation's cached start is written again anyway, so the turn
/// renders its stored prompt again and stores it when it differs. The summary block stays as it was.
async fn keep_prompt(transaction: &Transaction<'_>, turn: &Turn) -> Result<(), StoreError> {
    let Some(stored) = transaction
        .query_opt(
            PAUSED,
            &[&turn.conversation, &model::CACHE_LIFE.as_secs_f64()],
        )
        .await?
    else {
        return Ok(());
    };
    let Some(row) = agent(transaction, &turn.agent).await? else {
        return Ok(());
    };
    let system = system(transaction, &turn.agent, &row).await?;
    if system != stored.get::<_, &str>(0) {
        transaction
            .execute(RENDERED, &[&turn.conversation, &system])
            .await?;
    }
    Ok(())
}

/// Stores what a hook told the model as a note of `turn`, so a request never changes a message it already sent.
async fn hook_note(
    transaction: &Transaction<'_>,
    turn: &Turn,
    words: &str,
) -> Result<(), StoreError> {
    let content = format!("[LINA hook]\n\n{words}");
    insert_note(transaction, turn, &content, json!({"hook": true})).await
}

/// Runs an admitted turn to its end, sending its frames from `run.started` to `done`. When `stop` resolves first, the
/// turn is dropped where it waits and ends as interrupted; one stopped before it started sends no `run.started`. A turn
/// that completed is then heard by the post_llm_call hooks.
pub async fn run(
    services: &Services,
    turn: Turn,
    frames: UnboundedSender<Frame>,
    stop: impl Future<Output = ()>,
) {
    // The calls of the round that runs now whose results are not stored yet, each with the result a stop stores for it.
    let mut open = Vec::new();
    // Outlives the select, so a stop still has the stream to store before this drop clears it.
    let _unstored = Unstored {
        running: &services.running,
        conversation: turn.conversation,
    };
    let ended = tokio::select! {
        biased;
        () = stop => None,
        ended = async {
            send(
                &frames,
                Frame::RunStarted {
                    content: turn.content.clone(),
                },
            );
            let context = start(services, &turn).await?;
            let answer = answer(services, &context, &turn, &frames, &mut open).await?;
            Ok::<_, Failure>((answer, context))
        } => Some(ended),
    };
    let failure = match ended {
        None => {
            let streaming = services.running.snapshot(turn.conversation);
            let last = interrupt(&services.store, &turn, &open, streaming).await;
            send(&frames, Frame::RunCancelled { message_id: last });
            send(&frames, Frame::Done);
            return;
        }
        Some(Ok((answer, context))) => {
            let response = answer
                .said
                .last()
                .map(|said| said.content.clone())
                .unwrap_or_default();
            for said in answer.said {
                send(
                    &frames,
                    Frame::AssistantCompleted {
                        message_id: said.uid,
                        content: said.content,
                    },
                );
            }
            send(
                &frames,
                Frame::RunCompleted {
                    message_id: answer.last,
                    usage: answer.usage,
                },
            );
            send(&frames, Frame::Done);
            // The stream ends when its sender drops, so the person has the whole reply before the hooks hear it.
            drop(frames);
            services
                .hooks
                .post_llm_call(&context.at(&turn), &turn.content, &response)
                .await;
            return;
        }
        Some(Err(failure)) => {
            // A failed turn stores none of the stream, so a reload must not keep showing it.
            services.running.clear(turn.conversation);
            failure
        }
    };
    eprintln!(
        "lina-core: turn {} failed ({}): {}",
        turn.id,
        failure.cause.name(),
        failure.text
    );
    fail(&services.store, &turn, &failure).await;
    send(&frames, Frame::Error(failure));
    send(&frames, Frame::Done);
}

/// Marks the turn running and reads what its requests share.
async fn start(services: &Services, turn: &Turn) -> Result<Context, Failure> {
    services
        .store
        .scoped(&turn.agent, async |transaction| {
            transaction.execute(START_TURN, &[&turn.id]).await?;
            let row = transaction
                .query_one(REQUEST, &[&turn.id, &turn.message])
                .await?;
            let kind = match row.get(6) {
                "goal" => Kind::Goal,
                _ => Kind::App,
            };
            let role: String = row.get(7);
            // A goal turn stands alone. It reads the index with skills_list and names skills on a task; a note would
            // tell it to load them with skill_view, which it is not offered.
            match kind {
                Kind::App => {
                    keep_prompt(transaction, turn).await?;
                    skills::note(transaction, &services.home, turn, &role).await?;
                }
                Kind::Goal => goal::keep_rules(transaction, turn).await?,
            }
            Ok(Context {
                model: row.get(0),
                effort: row.get(1),
                workdir: row.get::<_, Option<String>>(2).map(PathBuf::from),
                timezone: row.get(3),
                window: row.get::<_, i32>(4).into(),
                tokens: row.get(5),
                kind,
                role,
                person: row.get(8),
                talk: kind == Kind::App && row.get::<_, bool>(9),
            })
        })
        .await
        .map_err(Failure::store)
}

/// Calls the model, a round for each reply that asks for tools, until a reply without calls, or the reply of a halted
/// round, is committed. A pre_llm_call hook may veto the turn before its first request, its veto then the answer, or
/// tell the model context, stored before that request; a pre_verify hook may keep a turn that edited files going.
async fn answer(
    services: &Services,
    context: &Context,
    turn: &Turn,
    frames: &UnboundedSender<Frame>,
    open: &mut Vec<(Call, &'static str)>,
) -> Result<Answer, Failure> {
    let at = context.at(turn);
    match services.hooks.pre_llm_call(&at, &turn.content).await {
        Ok(None) => {}
        Ok(Some(told)) => services
            .store
            .scoped(&turn.agent, async |transaction| {
                hook_note(transaction, turn, &told).await
            })
            .await
            .map_err(Failure::store)?,
        Err(message) => {
            let reply = spoken(
                &services.running,
                turn.conversation,
                message,
                None,
                &turn.agent,
                frames,
            );
            return finish(&services.store, turn, Vec::new(), reply, None).await;
        }
    }
    let tools = Tools::offered(&Needs {
        agent: &turn.agent,
        conversation: turn.conversation,
        frames,
        kind: context.kind,
        role: &context.role,
        services,
        turn,
        workdir: context.workdir.clone(),
    })
    .await;
    let mut round = Round::new(tools);
    let mut said = Vec::new();
    let mut nudges = 0;
    let mut tokens = context.tokens;
    // A goal's turn stands alone, and a compression would put the person's prompt in place of the goal's.
    let compresses = context.kind == Kind::App;
    // A request refused as too long is sent once more, after a compression that moved the cut.
    let mut refused = false;
    loop {
        // A step boundary: the steers that wait join the turn, after every call before them has its result, and then
        // the step's one note.
        steer::take(services, turn, &context.timezone).await?;
        goal::note(services, turn, context.kind, &context.timezone).await?;
        let mut prompt = request(&services.store, turn, context)
            .await
            .map_err(Failure::store)?;
        // The trigger: the block lost what it stands for, or the last answer's prompt reached 3/4 of the window.
        if compresses
            && (prompt.stale || tokens.is_some_and(|tokens| tokens * 4 >= context.window * 3))
        {
            tokens = None;
            if compressed(services, turn, context.window).await? {
                prompt = request(&services.store, turn, context)
                    .await
                    .map_err(Failure::store)?;
            }
        }
        let mut reply = match call(services, context, &prompt, &round.tools, turn, frames).await {
            Ok(reply) => reply,
            Err(ModelError::TooLong { message }) if compresses && !refused => {
                refused = true;
                if compressed(services, turn, context.window).await? {
                    continue;
                }
                // The cut cannot move: the running turn alone is larger than the window.
                return Err(Failure {
                    cause: Cause::Refused,
                    text: message,
                });
            }
            Err(error) => return Err(error.into_failure()),
        };
        tokens = reply
            .usage
            .as_ref()
            .and_then(|usage| usage["prompt_tokens"].as_i64());
        if !reply.calls.is_empty() {
            let halt = match round
                .take(services, &at, turn, &mut reply, frames, open)
                .await?
            {
                Outcome::Dropped => {
                    // The call never ran, so the card already sent has no later failure to clear it.
                    retract(&round.tools, &reply.calls, frames);
                    continue;
                }
                Outcome::Stored => None,
                Outcome::Halted(text) => Some(text),
                Outcome::Asked => {
                    said.extend(reply.messages);
                    // A question left to the person ends the turn with no message; its to-do is what they see.
                    let last = said
                        .last()
                        .map_or_else(|| turn.message.clone(), |message| message.uid.clone());
                    let reply = Reply {
                        messages: Vec::new(),
                        calls: Vec::new(),
                        usage: reply.usage,
                    };
                    return finish(&services.store, turn, said, reply, Some(last)).await;
                }
            };
            said.extend(reply.messages);
            let Some(text) = halt else { continue };
            // The halt's reply is the turn's final answer, streamed as one message.
            reply = spoken(
                &services.running,
                turn.conversation,
                text,
                reply.usage,
                &turn.agent,
                frames,
            );
        } else if nudged(services, context, turn, &round, nudges, &reply).await? {
            nudges += 1;
            said.extend(reply.messages);
            continue;
        }
        return finish(&services.store, turn, said, reply, None).await;
    }
}

/// A reply of this one message and no calls, streamed as the model's are. The reply before it is stored already, when
/// there was one, so this replaces the buffer.
fn spoken(
    running: &Running,
    conversation: Uuid,
    text: String,
    usage: Option<Value>,
    agent: &AgentId,
    frames: &UnboundedSender<Frame>,
) -> Reply {
    running.clear(conversation);
    for piece in [Piece::Start, Piece::Text(text)] {
        send(frames, running.apply(conversation, piece, agent));
    }
    Reply {
        messages: running.snapshot(conversation),
        calls: Vec::new(),
        usage,
    }
}

/// Commits the reply that ends the turn, after the messages the turn `said` before it. `run.completed` names `last`
/// when given, else the reply's last message, which it must have.
async fn finish(
    store: &Store,
    turn: &Turn,
    mut said: Vec<Said>,
    reply: Reply,
    last: Option<String>,
) -> Result<Answer, Failure> {
    let last = match last {
        Some(last) => last,
        None => match reply.messages.last() {
            Some(message) => message.uid.clone(),
            None => {
                return Err(Failure {
                    cause: Cause::EndedEarly,
                    text: NO_TEXT.to_owned(),
                });
            }
        },
    };
    match commit(store, turn, &reply).await {
        Ok(true) => {
            said.extend(reply.messages);
            Ok(Answer {
                said,
                last,
                usage: reply.usage,
            })
        }
        Ok(false) => Err(Failure {
            cause: Cause::Store,
            text: LOST.to_owned(),
        }),
        Err(error) => Err(Failure::store(error)),
    }
}

/// Fires pre_verify for a reply without calls that would end a turn that edited files, at most [`NUDGES`] times a turn.
/// True when a hook keeps the turn going: the reply, then the hook's message as a note of the turn, are stored in one
/// transaction, so the next request carries both.
async fn nudged(
    services: &Services,
    context: &Context,
    turn: &Turn,
    round: &Round,
    nudges: u32,
    reply: &Reply,
) -> Result<bool, Failure> {
    let Some(last) = reply.messages.last() else {
        return Ok(false);
    };
    if nudges >= NUDGES || round.edited().is_empty() {
        return Ok(false);
    }
    let edited: Vec<PathBuf> = round.edited().iter().cloned().collect();
    let Some(message) = services
        .hooks
        .pre_verify(&context.at(turn), nudges, &last.content, &edited)
        .await
    else {
        return Ok(false);
    };
    services
        .store
        .scoped(&turn.agent, async |transaction| {
            insert_reply(transaction, turn, reply).await?;
            hook_note(transaction, turn, &message).await
        })
        .await
        .map_err(Failure::store)?;
    Ok(true)
}

/// Whether a compression of the turn's conversation changed its row.
async fn compressed(services: &Services, turn: &Turn, window: i64) -> Result<bool, Failure> {
    compress(services, &turn.agent, turn.conversation, window)
        .await
        .map_err(Failure::store)
}

/// The next model request of the turn, from the conversation's row and its messages after the cut, with today's
/// calendar in the agent's time zone and the agent's setup first; a goal's turn has no summary block.
async fn request(store: &Store, turn: &Turn, context: &Context) -> Result<Prompt, StoreError> {
    let kind = context.kind;
    store
        .scoped(&turn.agent, async |transaction| {
            let row = transaction
                .query_one(PROMPT, &[&turn.conversation, &context.timezone])
                .await?;
            let system: String = row.get(0);
            let today = NaiveDate::parse_from_str(row.get(3), "%Y-%m-%d")
                .expect("to_char writes YYYY-MM-DD");
            let cut: i64 = row.get(4);
            let messages = transaction
                .query(
                    TRANSCRIPT,
                    &[
                        &turn.conversation,
                        &Some(turn.id),
                        &(kind == Kind::Goal),
                        &cut,
                    ],
                )
                .await?
                .iter()
                .map(message)
                .collect();
            let system = match row.get::<_, Option<&str>>(1) {
                Some(block) if kind == Kind::App => format!("{system}\n\n{block}"),
                _ => system,
            };
            Ok(Prompt {
                system: format!(
                    "{}\n{}\n\n{system}",
                    prompt::calendar(today, &context.timezone),
                    prompt::setup(&context.model, &context.effort, context.person.as_deref())
                ),
                messages: answered(messages),
                stale: row.get(2),
            })
        })
        .await
}

/// Calls the model with the request and streams the reply's messages as they arrive, keeping them in [`Running`] until
/// the next call, so a stop that drops the turn mid-stream still has them.
async fn call(
    services: &Services,
    context: &Context,
    prompt: &Prompt,
    tools: &Tools,
    turn: &Turn,
    frames: &UnboundedSender<Frame>,
) -> Result<Reply, ModelError> {
    let conversation = turn.conversation.to_string();
    let purpose = match context.kind {
        Kind::App => Purpose::Turn {
            agent: &turn.agent,
            turn: turn.id,
        },
        Kind::Goal => Purpose::GoalTurn {
            agent: &turn.agent,
            turn: turn.id,
        },
    };
    let request = Request {
        purpose,
        model: &context.model,
        effort: &context.effort,
        conversation: &conversation,
        system: &prompt.system,
        messages: &prompt.messages,
        tools: &tools.definitions(),
    };
    let (text, mut deltas) = mpsc::channel(32);
    let mut splitter = Splitter::new(context.talk);
    let model = &services.model;
    let running = &services.running;
    running.clear(turn.conversation);
    // A retry means no text reached the channel, so the splitter and the buffer start clean.
    let attempts = async move {
        let mut waits = WAITS.iter();
        loop {
            match model.complete(request, text.clone()).await {
                Err(ModelError::Retry {
                    after,
                    cause,
                    message,
                }) => match waits.next() {
                    Some(wait) if after.is_none_or(|after| after <= WAITS[WAITS.len() - 1]) => {
                        tokio::time::sleep(after.unwrap_or(*wait)).await;
                    }
                    _ => break Err(ModelError::Final { cause, message }),
                },
                result => break result,
            }
        }
    };
    let (completion, ()) = tokio::join!(attempts, async {
        while let Some(item) = deltas.recv().await {
            match item {
                Out::Text(delta) => {
                    for piece in splitter.push(&delta) {
                        send(frames, running.apply(turn.conversation, piece, &turn.agent));
                    }
                }
                Out::Report {
                    call_id,
                    title,
                    line,
                } => send(
                    frames,
                    Frame::ReportCard {
                        call_id,
                        title,
                        line,
                    },
                ),
            }
        }
    });
    let completion = completion?;
    for piece in splitter.finish(!completion.calls.is_empty()) {
        send(frames, running.apply(turn.conversation, piece, &turn.agent));
    }
    Ok(Reply {
        messages: running.snapshot(turn.conversation),
        calls: completion.calls,
        usage: completion.usage,
    })
}

pub(crate) fn retract(tools: &Tools, calls: &[Call], frames: &UnboundedSender<Frame>) {
    for call in calls
        .iter()
        .filter(|call| call.name == "report" && !call.id.is_empty())
    {
        send(
            frames,
            Frame::ToolEnded {
                call: ToolCall {
                    call_id: call.id.clone(),
                    tool_name: call.name.clone(),
                    preview: String::new(),
                    step: tools.step(&call.name),
                },
                failed: true,
            },
        );
    }
}

/// Ok(true) when the turn is complete, by this commit or by an earlier attempt whose outcome was unknown.
async fn commit(store: &Store, turn: &Turn, reply: &Reply) -> Result<bool, StoreError> {
    let attempt = async || {
        store
            .scoped(&turn.agent, async |transaction| {
                if transaction
                    .execute(COMPLETE, &[&turn.id, &reply.usage])
                    .await?
                    == 0
                {
                    let state: String = transaction.query_one(STATE, &[&turn.id]).await?.get(0);
                    return Ok(state == "complete");
                }
                insert_reply(transaction, turn, reply).await?;
                events::append(transaction, &turn.agent).await?;
                Ok(true)
            })
            .await
    };
    match attempt().await {
        Err(error) => {
            report(&error);
            attempt().await
        }
        landed => landed,
    }
}

/// Ends the turn as failed; the owner's message stays and the next request carries it.
async fn fail(store: &Store, turn: &Turn, failure: &Failure) {
    let failed = store
        .scoped(&turn.agent, async |transaction| {
            transaction.execute(round::UNKNOWN, &[&turn.id]).await?;
            // A turn that already ended gets no second event.
            let ended = transaction
                .execute(
                    FAIL,
                    &[
                        &turn.id,
                        &failure.text,
                        &failure.cause.name(),
                        &failure.cause.resets(),
                    ],
                )
                .await?;
            if ended == 1 {
                events::append(transaction, &turn.agent).await?;
            }
            Ok(())
        })
        .await;
    if let Err(error) = failed {
        report(&error);
    }
}

/// Ends a stopped turn as interrupted and returns its last message that is stored. Its rows stay, `open` gets
/// their results (crate::round), and what the reply that was `streaming` said so far is stored after them; its
/// messages a round already stored stay as they are. A turn that already ended another way keeps its state. A store
/// error, or a turn with no message the history shows, leaves its opening message as the last.
/// What a stop stores of the messages that were streaming: the ones with text, cut to [`STOPPED_KEPT`] bytes in all
/// at a character boundary.
fn kept(streaming: Vec<Said>) -> Vec<Said> {
    let mut room = STOPPED_KEPT;
    let mut messages = Vec::new();
    for mut said in streaming {
        if said.content.is_empty() || room == 0 {
            continue;
        }
        said.content
            .truncate(said.content.floor_char_boundary(room));
        room -= said.content.len();
        messages.push(said);
    }
    messages
}

async fn interrupt(
    store: &Store,
    turn: &Turn,
    open: &[(Call, &'static str)],
    streaming: Vec<Said>,
) -> String {
    let partial = Reply {
        messages: kept(streaming),
        calls: Vec::new(),
        usage: None,
    };
    let interrupted = store
        .scoped(&turn.agent, async |transaction| {
            if transaction.execute(INTERRUPT, &[&turn.id]).await? == 1 {
                round::interrupted(transaction, turn, open).await?;
                insert_reply(transaction, turn, &partial).await?;
                events::append(transaction, &turn.agent).await?;
            }
            Ok(transaction
                .query_opt(LAST, &[&turn.id])
                .await?
                .map(|row| row.get(0)))
        })
        .await;
    match interrupted {
        Ok(last) => last.unwrap_or_else(|| turn.message.clone()),
        Err(error) => {
            report(&error);
            turn.message.clone()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(content: String) -> Said {
        Said {
            uid: "m".to_owned(),
            content,
        }
    }

    #[test]
    fn a_stopped_reply_is_kept_whole_under_the_limit_and_cut_at_a_character_over_it() {
        let short = "안녕하세요".repeat(10);
        assert_eq!(kept(vec![said(short.clone())])[0].content, short);

        // Each syllable is three bytes and the limit is not a multiple of three, so it falls inside a syllable.
        let long = "가".repeat(STOPPED_KEPT);
        assert_ne!(STOPPED_KEPT % 3, 0);
        let cut = kept(vec![said(long)]).remove(0).content;
        assert!(cut.len() <= STOPPED_KEPT);
        assert!(cut.len() > STOPPED_KEPT - 3);
        assert!(cut.chars().all(|c| c == '가'));
    }
}
