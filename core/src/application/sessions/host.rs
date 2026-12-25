//! What the core answers one engine session of a conversation's turn (docs/core/engine.md): the result of each host
//! tool it runs, and the verdict on each call of the engine's own tools. A call that needs the person never waits: its
//! question becomes a card, the person's to-do (crate::goals::question_open), and their answer comes as a new turn
//! (crate::serve::items). An approval given there is a stored grant (crate::permissions::ask::grant) that lets the call through
//! once when it comes again.
//!
//! Before a command it lets run deletes or writes over files, or a file tool writes an instruction file or a file in
//! `.git` or `.ssh`, the core keeps a copy and writes a decision row whose undo handle names it (crate::permissions::keep, crate::permissions::decision). When the call's result line comes,
//! the row records how the kept paths looked then, which an undo compares with.
//!
//! Each host tool call and each mutating engine/MCP call (plus any call that opened a card or used a grant) has a row
//! of `talk.tool_calls` under the model's call id: the history reads its question from it (crate::talk::history) and the
//! record of secret uses its agent (crate::permissions::secret_use). Mutating calls record `writes = true` and track
//! `dispatch`; `lina-core` (`talk.recover_turns` / `talk.settle_turn_calls`) owns `outcome_unknown` recording and replay
//! blocking (owner decision Q14), while `lina-engine` only replays stored lines.
//!
//! Each verdict is a decision row that names its rule and its call (lina#586). A call runs only on the
//! [`Allowed`] its row gives, which commits with the call's own row and its `dispatch`: a call whose verdict cannot be stored
//! does not run, and one that cannot be marked as possibly sent stores no `allowed` row.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};
use uuid::Uuid;

use crate::goals;
use crate::memory::exclusion;
use crate::permissions::ask::grant::{self, Spent};
use crate::permissions::ask::todo::{self, Todo, content_version};
use crate::permissions::ask::{Question, act_key};
use crate::permissions::decision::{self, Allowed, CallRef, Refusal};
use crate::permissions::floor;
use crate::permissions::keep::{
    self, Place, Unkept,
    remote::{Operation, Outcome},
};
use crate::permissions::mcp_oauth::checks::{self, Check, Kind};
use crate::permissions::mcp_oauth::proxy::HeldSignIn;
use crate::permissions::policy::{self, AllowRule, BlockRule, Roots, Rule, command, write};
use crate::permissions::redact;
use crate::services::mcp;
use crate::settings;
use crate::store::{AgentId, Store, StoreError, Transaction, report};
use crate::talk::kinds;
use crate::talk::lines::{self, Derived};
use crate::talk::subagent;
use crate::tools::Tools;
use crate::wire::frame::{Ask, Call, McpListed, Tier, Verdict};
use crate::wire::landlock;
use crate::wire::servers::Access;

/// Whether a mutating call's executor sent any input capable of causing the change (lina#653).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallDispatch {
    NotSent,
    Sent,
    Unknown,
}

impl CallDispatch {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NotSent => "not_sent",
            Self::Sent => "sent",
            Self::Unknown => "unknown",
        }
    }
}

pub const CARD: &str = "This call did not run: it needs the person's yes. A card now asks them, and their answer \
                        comes as a new message. Do not ask again, and do not try another way to the same end. End \
                        the turn now.";

/// The result of a question the person already answered in this conversation (lina#766).
pub const ANSWERED_BEFORE: &str = "The person already answered this question in this conversation, and no card was opened: go on with \
their answer.";

pub const ASKED: &str = "The question is now a card for the person, and their answer comes as a new message. Do not \
                         ask again. End the turn now.";

const UNKEPT: &str = "This call did not run: the core could not store its record of it.";
const TAKEN_BACK: &str = "This call did not run: the person took back their yes to it.";
const UNREAD_YES: &str =
    "This call did not run: the core could not check that the person's yes to it still holds.";
const CALL_CONFLICT: &str = "This call did not run: a call record for this call ID already exists.";
const MUTATION_BLOCKED: &str =
    "This call did not run: an earlier mutating call's result could not be saved in this turn.";

pub struct Host<'a> {
    pub store: &'a Store,
    pub agent: &'a AgentId,
    pub conversation: Uuid,
    pub turn: Uuid,
    pub tools: Tools,
    /// The folder the engine runs in, against which its relative paths resolve.
    pub workdir: PathBuf,
    /// The LINA home, whose credential stores no tool reads.
    pub home: PathBuf,
    /// The access of each MCP server the turn was given.
    pub servers: BTreeMap<String, Access>,
    /// The conversation's scratch folder, the one folder its commands may write to; None for a turn that has none.
    pub scratch: Option<PathBuf>,
    /// The agent's role, whose skills are the ones the engine's tools may read.
    pub role: String,
    /// Granted calls and kept copies that await the engine's result line.
    pub settling: Mutex<Vec<Settling>>,
    /// Non-granted mutating engine/MCP calls staged by `ask` and awaiting the engine's result line.
    pub staged_asks: Mutex<BTreeMap<String, String>>,
    /// Host tool calls a subagent asked about and was allowed, by call and tool, until each comes to run.
    pub hosted: Mutex<Vec<(String, String, Allowed)>>,
    /// Per-turn latch tripped when saving a mutating call's result fails.
    pub mutations_blocked: AtomicBool,
    /// The checks of the turn's MCP servers that are on their way to the store.
    pub saves: Saves,
}

/// Saves of one turn, made one after the other in a task of their own. A save waits for a sign-in and the events lock,
/// which a tool call of the same turn can hold, and the turn's loop polls that call: a loop that waited for the save
/// would stop the call it waits for. The task ends once the host is gone and every save is made, so a turn that stops
/// or fails loses none. A shutdown of the core ends a save with its transaction, and that check is not saved.
#[derive(Default)]
pub struct Saves(OnceLock<mpsc::UnboundedSender<BoxFuture<'static, ()>>>);

impl Saves {
    fn push(&self, save: impl Future<Output = ()> + Send + 'static) {
        let queue = self.0.get_or_init(|| {
            let (queue, mut saves) = mpsc::unbounded_channel::<BoxFuture<'static, ()>>();
            tokio::spawn(async move {
                while let Some(save) = saves.recv().await {
                    save.await;
                }
            });
            queue
        });
        let _ = queue.send(Box::pin(save));
    }

    /// Waits until every save pushed so far is made.
    async fn made(&self) {
        if self.0.get().is_none() {
            return;
        }
        let (done, made) = oneshot::channel();
        self.push(async move {
            let _ = done.send(());
        });
        let _ = made.await;
    }
}

pub struct Settling {
    call: String,
    pending: Pending,
}

enum Pending {
    Granted(String, bool),
    /// The row of a call `ask` allowed, and the grant it took, for [`Host::give_back`].
    Allowed(String, Option<Spent>),
    Kept(i64, keep::Handle),
    Remote(i64, decision::Remote),
    Held {
        command: String,
        folder: PathBuf,
    },
    /// A read of an MCP server: its server and tool.
    Read {
        server: String,
        tool: String,
    },
}

/// Why a call does not run.
struct Block {
    rule: BlockRule,
    reason: String,
    /// Whether later judgments may rest on it, as in [`Refusal`].
    stands: bool,
}

impl Block {
    fn of_call(rule: BlockRule, reason: impl Into<String>) -> Self {
        Self {
            rule,
            reason: reason.into(),
            stands: false,
        }
    }
}

/// The rule that keeps a call from being staged, and the reason the model reads.
type Barred = (BlockRule, &'static str);

enum Staged {
    Card,
    /// The call's row, its verdict, and the grant it took.
    Ready(String, Allowed, Option<Spent>),
    Barred(Barred),
}

/// A host tool call that may run, whose verdict is stored (lina#586).
pub struct Admitted {
    allowed: Allowed,
    /// Its row of `talk.tool_calls`, which a subagent's call has none of.
    record: Option<String>,
    question: Option<Question>,
    mutating: bool,
}

/// The engine's answer to an ask: a block carries the reason the model reads.
impl From<Result<Allowed, String>> for Verdict {
    fn from(verdict: Result<Allowed, String>) -> Self {
        match verdict {
            Ok(_) => Self::Allow,
            Err(reason) => Self::Block { reason },
        }
    }
}

/// A check of an MCP server, with the access the turn was given to it.
struct Seen {
    store: Store,
    home: PathBuf,
    agent: AgentId,
    server: String,
    access: Access,
    kind: Kind,
    ok: bool,
    detail: Value,
}

impl Seen {
    /// Records the check. A result that comes after a newer sign-in is dropped, so it cannot replace what that one
    /// showed. A read that worked also starts the goal steps that wait for it, in the same transaction.
    async fn save(self) {
        // Held until the check is saved, so no sign-in or sign-out comes between the two.
        let held = match &self.access.sign_in {
            Some(sign_in) => match sign_in.hold().await {
                Some(held) => Some(held),
                None => return,
            },
            None => None,
        };
        let worked = matches!(self.kind, Kind::Read)
            && self.ok
            && held.as_ref().is_none_or(HeldSignIn::active);
        let check = Check {
            kind: self.kind,
            entry: &self.access.entry,
            sign_in: self.access.sign_in.as_ref().and_then(|s| s.id),
            ok: self.ok,
            detail: &self.detail,
        };
        if let Err(error) = self
            .store
            .scoped(&self.agent, async |tx| {
                // The lock comes before the check's row, as in every writer that takes both. The order alone does not
                // keep a turn from waiting for itself: that takes the task of its own this runs in ([`Saves`]).
                if worked {
                    tx.execute(crate::events::LOCK, &[]).await?;
                }
                checks::record(tx, &self.agent, &self.server, &check).await?;
                if worked {
                    mcp::read_worked(tx, &self.home, &self.agent, &self.server, &self.access)
                        .await?;
                }
                Ok(())
            })
            .await
        {
            report(&error);
        }
    }
}

impl Host<'_> {
    /// Classifies an engine or MCP tool call as mutating, defaulting to `true` when unclassified.
    pub fn ask_mutating(ask: &Ask) -> bool {
        if ask.server.is_some() {
            return ask.tier != Tier::Read;
        }
        if ask.tool == "bash" {
            return !ask
                .arguments
                .get("command")
                .and_then(Value::as_str)
                .is_some_and(command::scope::read_only);
        }
        if ask.tier == Tier::Read
            && matches!(
                ask.tool.as_str(),
                "read" | "grep" | "glob" | "find" | "ls" | "web_search" | "wait"
            )
        {
            return false;
        }
        true
    }

    /// Records dispatch evidence monotonically on a staged call row.
    pub async fn record_dispatch(
        &self,
        record: &str,
        dispatch: CallDispatch,
    ) -> Result<(), StoreError> {
        self.scoped(async |tx| {
            crate::talk::tool_calls::record_dispatch(
                tx,
                self.conversation,
                record,
                self.turn,
                dispatch.as_str(),
            )
            .await
        })
        .await
    }

    /// The `tool_result` of a host tool call: its result object as JSON, and whether it has a top-level `error`.
    pub async fn tool_call(&self, call: &Call) -> (String, bool) {
        let admitted = self.admit(call).await;
        self.run(call, &admitted).await
    }

    /// Stores the verdict of a host tool call. An error is the result of a call that does not run.
    /// The call's row is stored before the tool runs, which a secret use and crash recovery need.
    pub async fn admit(&self, call: &Call) -> Result<Admitted, Value> {
        let arguments = Value::Object(call.arguments.clone());
        let question = self.tools.question(&call.tool, &arguments);
        if call.subagent {
            return self.admit_subagent(call, question.is_some()).await;
        }
        if call.tool == "plan" {
            // A plan looks for the reads made before it. It holds no lock yet, so no save waits for it.
            self.saved().await;
        }
        let mutating = self.tools.mutating(&call.tool, &arguments);
        if mutating && self.mutations_blocked.load(Ordering::SeqCst) {
            return Err(self
                .refuse_call(call, BlockRule::UnsavedResult, MUTATION_BLOCKED)
                .await);
        }
        if mutating
            && call.tool != "exclude"
            && let Some((rule, reason)) = self.withheld(&arguments).await
        {
            return Err(self.refuse_call(call, rule, reason).await);
        }
        let staged = match &question {
            Some(q @ Question::Approval { .. }) => {
                self.stage_or_ask(&hosted_call(self.turn, call), &arguments, &[], q, mutating)
                    .await
            }
            _ => {
                // A question only opens a card, so nothing of it is ever sent.
                let sends = mutating && question.is_none();
                let dispatch = if sends {
                    CallDispatch::Unknown
                } else {
                    CallDispatch::NotSent
                };
                self.store
                    .scoped_attempt(self.agent, async |tx| {
                        let row = crate::talk::tool_calls::stage(
                            tx,
                            self.conversation,
                            &call.call,
                            self.agent.as_str(),
                            self.turn,
                            &call.tool,
                            mutating,
                            dispatch.as_str(),
                            &call.call,
                            None,
                        )
                        .await?;
                        let record = match row {
                            Some(record) => record,
                            None if mutating => {
                                return Ok(Err((BlockRule::ReusedCall, CALL_CONFLICT)));
                            }
                            // Read-only calls keep the first stored row when the model reuses a call id.
                            None => call.call.clone(),
                        };
                        if sends && self.mutations_blocked.load(Ordering::SeqCst) {
                            return Ok(Err((BlockRule::UnsavedResult, MUTATION_BLOCKED)));
                        }
                        let allowed = self.allow_host_tool(tx, call).await?;
                        Ok(Ok(Staged::Ready(record, allowed, None)))
                    })
                    .await
                    .map(|made| made.unwrap_or_else(Staged::Barred))
            }
        };
        match staged {
            Ok(Staged::Ready(record, allowed, _)) => Ok(Admitted {
                allowed,
                record: Some(record),
                question,
                mutating,
            }),
            Ok(Staged::Card) => Err(json!({"error": CARD})),
            Ok(Staged::Barred((rule, reason))) => Err(self.refuse_call(call, rule, reason).await),
            Err(error) => {
                report(&error);
                Err(self.refuse_call(call, BlockRule::Unrecorded, UNKEPT).await)
            }
        }
    }

    /// Runs a host tool call on the verdict [`Self::admit`] stored, or gives its refusal, as [`Self::tool_call`] does. A
    /// call whose result went stale is run again on the same verdict.
    pub async fn run(&self, call: &Call, admitted: &Result<Admitted, Value>) -> (String, bool) {
        let result = match admitted {
            Ok(admitted) => self.run_admitted(call, admitted).await,
            Err(refused) => refused.clone(),
        };
        let is_error = result.get("error").is_some();
        (
            self.tools
                .fit(self.conversation, &call.tool, result.to_string()),
            is_error,
        )
    }

    async fn run_admitted(&self, call: &Call, admitted: &Admitted) -> Value {
        let arguments = Value::Object(call.arguments.clone());
        let Some(record) = &admitted.record else {
            return self
                .tools
                .run(&call.tool, &arguments, &call.call, admitted.allowed)
                .await;
        };
        if let Some(q @ Question::Clarify { .. }) = &admitted.question {
            let result = self.clarify(call, &arguments, q, admitted.mutating).await;
            self.finish_call(record, false).await;
            return result;
        }
        let result = self
            .tools
            .run(&call.tool, &arguments, record, admitted.allowed)
            .await;
        if admitted.mutating {
            // Keep mutating host calls staged until their toolResult line persists.
            self.staged_asks
                .lock()
                .expect("staged_asks is never poisoned")
                .insert(call.call.clone(), record.clone());
        } else {
            self.finish_call(record, false).await;
        }
        result
    }

    pub async fn close(&self) {
        if let Err(error) = self
            .scoped(async |tx| crate::talk::settle_turn_calls(tx, self.turn).await)
            .await
        {
            report(&error);
        }
        self.close_detached().await;
    }

    /// Drains pending engine/MCP call records (`(wire_call_id, db_record_id)`) so a deferred
    /// pre-send commit can mark them `done` atomically with `Held::commit_in_tx`.
    pub(crate) fn take_pending_calls(&self) -> Vec<(String, String)> {
        let mut pending: Vec<(String, String)> = std::mem::take(
            &mut *self
                .staged_asks
                .lock()
                .expect("staged_asks is never poisoned"),
        )
        .into_iter()
        .collect();
        let mut settling = self.settling.lock().expect("settling is never poisoned");
        let (granted, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut *settling)
            .into_iter()
            .partition(|s| matches!(s.pending, Pending::Granted(..)));
        *settling = rest;
        for s in granted {
            if let Pending::Granted(record, _) = s.pending {
                pending.push((s.call, record));
            }
        }
        pending
    }

    /// Whether the person can take back what let this allowed call run: its MCP server, or their one-time yes.
    pub(crate) fn can_lapse(&self, ask: &Ask) -> bool {
        ask.server.is_some() || self.allowed(ask).is_some_and(|(_, spent)| spent.is_some())
    }

    fn allowed(&self, ask: &Ask) -> Option<(String, Option<Spent>)> {
        self.settling
            .lock()
            .expect("settling is never poisoned")
            .iter()
            .find_map(|s| match &s.pending {
                Pending::Allowed(record, spent) if s.call == ask.call => {
                    Some((record.clone(), spent.clone()))
                }
                _ => None,
            })
    }

    /// Judges a call again that [`Self::ask`] allowed and no engine was told of. A refused one leaves the record of a
    /// call that was never sent, its yes stays spent, and the refusal takes the place of `allowed` as its verdict.
    pub(crate) async fn ask_again(&self, ask: &Ask, allowed: Allowed) -> Result<Allowed, String> {
        let (record, spent) = self.allowed(ask).unzip();
        let mut block = self.block_of(ask).await;
        if block.is_none()
            && let Some(spent) = spent.flatten()
        {
            block = match self
                .scoped(async |tx| grant::stands(tx, self.conversation, &spent).await)
                .await
            {
                Ok(true) => None,
                Ok(false) => Some(Block::of_call(BlockRule::TakenBack, TAKEN_BACK)),
                Err(error) => {
                    report(&error);
                    Some(Block::of_call(BlockRule::UnreadYes, UNREAD_YES))
                }
            };
        }
        let Some(block) = block else {
            return Ok(allowed);
        };
        // A read that was never sent is no check of its server.
        self.settling
            .lock()
            .expect("settling is never poisoned")
            .retain(|s| s.call != ask.call || !matches!(s.pending, Pending::Read { .. }));
        let reason = self.store_block(ask, block, Some(allowed)).await;
        if let Some(record) = record {
            let stored = self
                .scoped(async |tx| {
                    let not_sent = CallDispatch::NotSent.as_str();
                    crate::talk::tool_calls::record_dispatch(
                        tx,
                        self.conversation,
                        &record,
                        self.turn,
                        not_sent,
                    )
                    .await?;
                    crate::talk::tool_calls::mark_done(tx, self.conversation, &record, self.turn)
                        .await
                })
                .await;
            if let Err(error) = stored {
                report(&error);
            }
            self.forget_allowed(&ask.call, &record);
        }
        Err(reason)
    }

    /// Nothing awaits the result line of a call that no engine was told to run.
    fn forget_allowed(&self, call: &str, record: &str) {
        self.staged_asks
            .lock()
            .expect("staged_asks is never poisoned")
            .remove(call);
        self.settling
            .lock()
            .expect("settling is never poisoned")
            .retain(|s| {
                !matches!(&s.pending, Pending::Allowed(r, _) | Pending::Granted(r, _) if r == record)
            });
    }

    /// Undoes what [`Self::ask`] stored for the allowed calls `unsent` picks: the row, as the call never started, and the
    /// person's yes, which is still theirs to use for that exact call. Only for a verdict no engine was told: one that
    /// was may have run its call. When this cannot be stored, the yes stays spent. When it is dropped halfway, a later
    /// call does it.
    pub(crate) async fn give_back(&self, unsent: impl Fn(&str) -> bool) {
        // A read that was never sent is no check of its server.
        self.settling
            .lock()
            .expect("settling is never poisoned")
            .retain(|s| !(matches!(s.pending, Pending::Read { .. }) && unsent(&s.call)));
        let due: Vec<(String, String, Option<Spent>)> = self
            .settling
            .lock()
            .expect("settling is never poisoned")
            .iter()
            .filter_map(|s| match &s.pending {
                Pending::Allowed(record, spent) if unsent(&s.call) => {
                    Some((s.call.clone(), record.clone(), spent.clone()))
                }
                _ => None,
            })
            .collect();
        for (call, record, spent) in due {
            let undone = self
                .scoped(async |tx| {
                    if crate::talk::tool_calls::unstage(tx, self.conversation, &record, self.turn)
                        .await?
                        && let Some(spent) = &spent
                    {
                        grant::give_back(tx, self.conversation, spent).await?;
                    }
                    Ok(())
                })
                .await;
            match undone {
                Ok(()) => self.forget_allowed(&call, &record),
                Err(error) => {
                    report(&error);
                    self.settling
                        .lock()
                        .expect("settling is never poisoned")
                        .retain(|s| !matches!(&s.pending, Pending::Allowed(r, _) if *r == record));
                }
            }
        }
    }

    /// Settles pending records belonging to this host without marking another turn's staged calls `unknown`.
    pub async fn close_detached(&self) {
        let mut rest =
            std::mem::take(&mut *self.settling.lock().expect("settling is never poisoned"));
        rest.retain(|s| {
            !matches!(
                s.pending,
                Pending::Granted(..) | Pending::Held { .. } | Pending::Read { .. }
            )
        });
        self.settle(rest, None, false).await;
    }

    /// Keeps which tools a server listed to this agent.
    pub fn listed(&self, listed: &McpListed) {
        let detail = json!({"tools": listed.tools});
        self.checked(&listed.server, Kind::Tools, listed.ok, detail);
    }

    /// Saves a check of an MCP server with the entry and the sign-in this turn was given, without waiting for it.
    fn checked(&self, server: &str, kind: Kind, ok: bool, detail: Value) {
        let Some(access) = self.servers.get(server) else {
            return;
        };
        let seen = Seen {
            store: self.store.clone(),
            home: self.home.clone(),
            agent: self.agent.clone(),
            server: server.to_owned(),
            access: access.clone(),
            kind,
            ok,
            detail,
        };
        self.saves.push(seen.save());
    }

    /// Waits until the checks this turn has seen so far are saved. Whoever waits here keeps every call of the turn
    /// polled, or has dropped them all: one of them can hold a lock a save needs.
    pub(crate) async fn saved(&self) {
        self.saves.made().await;
    }

    /// Records the engine's result and the final state of any paths the call changed.
    /// Synthetic or interrupted cutoff lines (`assistant_stop_*`, `interrupt_skipped`,
    /// `core_outcome_unknown`, `synthetic`/`__synthetic`/`__interrupted: true`) cannot settle a call.
    pub async fn ended(&self, line: &str) {
        let calls = settled_tool_calls(line);
        if calls.is_empty() {
            return;
        }
        let due_asks: Vec<String> = {
            let mut staged = self
                .staged_asks
                .lock()
                .expect("staged_asks is never poisoned");
            calls.iter().filter_map(|id| staged.remove(id)).collect()
        };
        for record in due_asks {
            self.finish_call(&record, true).await;
        }
        if self
            .settling
            .lock()
            .expect("settling is never poisoned")
            .is_empty()
        {
            return;
        }
        let refused = scratch_refused_call(line);
        let derived = refused.as_ref().map(|_| lines::derive(line, None));
        let refused_content =
            refused
                .as_deref()
                .zip(derived.as_deref())
                .and_then(|(id, derived)| {
                    derived.iter().find_map(|d| match d {
                        Derived::Tool {
                            call_id, content, ..
                        } if call_id == id => Some((id, content.as_str())),
                        _ => None,
                    })
                });
        let due: Vec<Settling> = {
            let mut settling = self.settling.lock().expect("settling is never poisoned");
            let (due, wait) = std::mem::take(&mut *settling)
                .into_iter()
                .partition(|s| calls.contains(&s.call));
            *settling = wait;
            due
        };
        let failed = serde_json::from_str::<Value>(line)
            .is_ok_and(|entry| entry["message"]["isError"] == Value::Bool(true));
        self.settle(due, refused_content, failed).await;
    }

    async fn settle(
        &self,
        due: Vec<Settling>,
        scratch_refused: Option<(&str, &str)>,
        failed: bool,
    ) {
        for s in due {
            let (decision, after) = match s.pending {
                Pending::Granted(record, mutating) => {
                    self.finish_call(&record, mutating).await;
                    continue;
                }
                Pending::Allowed(..) => continue,
                Pending::Read { server, tool } => {
                    self.checked(&server, Kind::Read, !failed, json!({"tool": tool}));
                    continue;
                }
                Pending::Held { command, folder } => {
                    if let Some((id, content)) = scratch_refused
                        && id == s.call.as_str()
                        && !command::scope::read_only(&command)
                        && policy::outside_permission_denied(
                            content,
                            &command,
                            &self.workdir,
                            &folder,
                        )
                    {
                        let folder = folder.display().to_string();
                        if let Err(error) = self
                            .scoped(async |tx| {
                                decision::refused_outside(
                                    tx,
                                    self.agent,
                                    Some(self.conversation),
                                    &command,
                                    &folder,
                                    decision::SCRATCH_ONLY_REASON,
                                )
                                .await
                            })
                            .await
                        {
                            report(&error);
                        }
                    }
                    continue;
                }
                Pending::Kept(decision, handle) => {
                    let kept = self.home.join(keep::FOLDER);
                    let after = tokio::task::spawn_blocking(move || keep::prints(&kept, &handle))
                        .await
                        .unwrap_or_default();
                    (decision, after)
                }
                Pending::Remote(decision, remote) => {
                    let Some(Outcome::Finished { after }) = self
                        .store
                        .copies
                        .call(
                            crate::nodes::MachineId(remote.ssh_node),
                            Operation::Finish {
                                id: remote.snapshot,
                            },
                        )
                        .await
                    else {
                        continue;
                    };
                    (decision, after)
                }
            };
            if let Err(error) = self
                .scoped(async |tx| decision::settle(tx, decision, &after).await)
                .await
            {
                report(&error);
            }
        }
    }

    fn held_scratch(&self) -> Option<&std::path::Path> {
        self.scratch.as_deref().filter(|_| landlock::available())
    }

    fn watch_held(&self, call: &str, text: &str) {
        if let Some(scratch) = self.held_scratch()
            && !command::scope::read_only(text)
        {
            self.settling
                .lock()
                .expect("settling is never poisoned")
                .push(Settling {
                    call: call.to_owned(),
                    pending: Pending::Held {
                        command: text.to_owned(),
                        folder: scratch.to_owned(),
                    },
                });
        }
    }

    /// Keeps a snapshot of what `text` may change (lina#609). Nothing is kept for a command that only reads, or where the
    /// terminal is held to its scratch folder, which is disposable. An error is a command whose snapshot could not be
    /// kept, which then asks.
    async fn keep(&self, text: &str) -> Result<Option<keep::Handle>, Unkept> {
        if (landlock::available() && self.scratch.is_some()) || command::scope::read_only(text) {
            return Ok(None);
        }
        let owned = text.to_owned();
        self.kept(move |place| keep::command(&owned, place)).await
    }

    /// Lets a call of a file tool run on a copy of the files it writes over (lina#613). The hold of a terminal does not
    /// reach a file tool, so it keeps them on every machine.
    async fn allow_files(
        &self,
        ask: &Ask,
        mutating: bool,
    ) -> Result<Result<Allowed, String>, Unkept> {
        let targets = ask.targets.as_deref().unwrap_or_default();
        let paths: Vec<PathBuf> = targets.iter().map(PathBuf::from).collect();
        // Unlike a command's, a kept file write runs with no card only on a copy, so one with nothing to keep asks.
        let handle = self
            .kept(move |place| keep::files(&paths, place))
            .await?
            .ok_or_else(|| Unkept::Failed("nothing it writes could be kept".into()))?;
        let mut rules: Vec<&str> = targets
            .iter()
            .filter_map(|t| match write::gate(t, Some(&self.workdir)) {
                Some(write::Gate::Kept(why)) => Some(why),
                _ => None,
            })
            .collect();
        rules.dedup();
        let shown: Vec<String> = targets
            .iter()
            .map(|t| redact::file_content(t, false))
            .collect();
        let what = format!("{} {}", ask.tool, shown.join(" "));
        self.allow_on_copy(ask, mutating, &what, &rules, handle)
            .await
    }

    async fn kept(
        &self,
        take: impl FnOnce(&Place) -> Result<Option<keep::Handle>, Unkept> + Send + 'static,
    ) -> Result<Option<keep::Handle>, Unkept> {
        let (workdir, scratch, store) = (
            self.workdir.clone(),
            self.scratch.clone(),
            self.home.join(keep::FOLDER),
        );
        tokio::task::spawn_blocking(move || {
            let home = std::env::home_dir();
            take(&Place {
                workdir: &workdir,
                home: home.as_deref(),
                scratch: scratch.as_deref(),
                kept: &store,
            })
        })
        .await
        .unwrap_or_else(|e| Err(Unkept::Failed(e.to_string())))
    }

    /// Lets a call run on the snapshot kept for it, whose decision row is the call's verdict and is settled when the
    /// call's result comes. An error is a row that could not be written, and the call then asks.
    async fn allow_on_copy(
        &self,
        ask: &Ask,
        mutating: bool,
        what: &str,
        rules: &[&str],
        handle: keep::Handle,
    ) -> Result<Result<Allowed, String>, Unkept> {
        let call = self.call_of(ask);
        let verdict = self
            .let_through(ask, mutating, async |tx| {
                decision::kept(
                    tx,
                    self.agent,
                    self.conversation,
                    what,
                    rules,
                    &handle,
                    &call,
                )
                .await
            })
            .await;
        match verdict {
            Ok(Ok(allowed)) => {
                self.await_result(&ask.call, Pending::Kept(allowed.id(), handle));
                Ok(Ok(allowed))
            }
            Ok(Err(reason)) => {
                keep::discard(&self.home.join(keep::FOLDER), &handle);
                Ok(Err(reason))
            }
            Err(error) => {
                report(&error);
                keep::discard(&self.home.join(keep::FOLDER), &handle);
                Err(Unkept::Failed(
                    "its decision row could not be written".into(),
                ))
            }
        }
    }

    /// Keeps a copy for a command the person approved, which runs even where none can be kept. The approval is the
    /// call's verdict, so the copy's row names no call.
    async fn keep_approved(&self, call: &str, text: &str) {
        let Ok(Some(handle)) = self.keep(text).await else {
            return;
        };
        let rules = command::asked_codes(text);
        let row = self
            .scoped(async |tx| {
                decision::kept_approved(tx, self.agent, self.conversation, text, &rules, &handle)
                    .await
            })
            .await;
        match row {
            Ok(kept) => self.await_result(call, Pending::Kept(kept, handle)),
            Err(error) => {
                report(&error);
                keep::discard(&self.home.join(keep::FOLDER), &handle);
            }
        }
    }

    fn await_result(&self, call: &str, pending: Pending) {
        self.settling
            .lock()
            .expect("settling is never poisoned")
            .push(Settling {
                call: call.to_owned(),
                pending,
            });
    }

    fn call_of<'b>(&self, ask: &'b Ask) -> CallRef<'b> {
        CallRef {
            turn: self.turn,
            call: &ask.call,
            tool: &ask.tool,
            server: ask.server.as_deref(),
            subagent: ask.subagent,
            search: ask.search,
        }
    }

    /// The person's own machines this command may name. Only a command over `ssh` (lina#614) or a copy with `scp` or
    /// `rsync` (lina#574) needs them, and a copy only those with a joined node.
    async fn own(&self, text: Option<&str>) -> Vec<String> {
        let over_ssh = text.and_then(command::ssh).is_some();
        if !over_ssh && text.and_then(command::copy_host).is_none() {
            return Vec::new();
        }
        self.store
            .shared(async |tx| {
                if over_ssh {
                    crate::nodes::own_hosts(tx).await
                } else {
                    crate::nodes::node_hosts(tx).await
                }
            })
            .await
            .unwrap_or_else(|error| {
                report(&error);
                Vec::new()
            })
    }

    /// Lets a command over `ssh` run on the copy its node kept, whose decision row is the call's verdict. `None` when the
    /// node kept none, and the call then asks.
    async fn allow_on_node_copy(
        &self,
        ask: &Ask,
        mutating: bool,
        text: &str,
        host: &str,
        paths: Vec<String>,
    ) -> Option<Result<Allowed, String>> {
        let machine = self
            .store
            .shared(async |tx| crate::nodes::ssh_machine(tx, host).await)
            .await
            .ok()??;
        let user = host.rsplit_once('@').map(|(user, _)| user.to_owned());
        let keep::Caps { files, bytes } = keep::remote::caps();
        let Outcome::Kept { id, paths } = self
            .store
            .copies
            .call(
                machine,
                Operation::Take {
                    user,
                    paths,
                    files,
                    bytes,
                },
            )
            .await?
        else {
            return None;
        };
        if paths.is_empty() {
            return None;
        }
        let remote = decision::Remote {
            ssh_node: machine.0,
            snapshot: id,
            after: None,
        };
        let rules = command::asked_codes(text);
        let call = self.call_of(ask);
        let made = self
            .store
            .scoped_attempt(self.agent, async |tx| {
                if crate::nodes::ssh_machine(tx, host).await? != Some(machine) {
                    return Ok(Err(None));
                }
                let record = match self.stage_ask(tx, ask, mutating).await? {
                    Ok(record) => record,
                    Err(barred) => return Ok(Err(Some(barred))),
                };
                let allowed = decision::kept_on_node(
                    tx,
                    self.agent,
                    self.conversation,
                    text,
                    &rules,
                    &remote,
                    &paths,
                    &call,
                )
                .await?;
                Ok(Ok((allowed, record)))
            })
            .await
            .map_err(|e| report(&e))
            .ok()?;
        match made {
            Ok((allowed, record)) => {
                self.track(ask, record);
                self.await_result(&ask.call, Pending::Remote(allowed.id(), remote));
                Some(Ok(allowed))
            }
            Err(Some((rule, reason))) => Some(Err(self.refuse(ask, rule, reason).await)),
            Err(None) => None,
        }
    }

    /// The rule for one call of an MCP server. The person may take the server off the agent's list while the turn runs,
    /// so each call reads the list again, and a list that cannot be read refuses the call.
    async fn served(&self, ask: &Ask, server: &str) -> Rule {
        let agent = self.agent.as_str();
        let listed = self
            .scoped(async |tx| {
                let sql = crate::world::agent::allowed_mcp_agent!();
                Ok(tx.query_opt(sql, &[&agent, &server]).await?.is_some())
            })
            .await;
        match listed {
            Ok(true) => policy::served(ask, server, &self.servers),
            Ok(false) => Rule::Block(
                BlockRule::McpRemoved,
                format!(
                    "The tool {} is not available here: the agent no longer has the MCP server '{server}'.",
                    ask.tool
                ),
            ),
            Err(error) => {
                report(&error);
                Rule::Block(
                    BlockRule::McpUnread,
                    format!(
                        "This call did not run: the core could not check that the agent still has the MCP server '{server}'."
                    ),
                )
            }
        }
    }

    /// Evaluates hardline/denial policy rules without opening an approval card or writing to `talk.tool_calls`. A block is
    /// stored as the call's verdict.
    pub async fn block_reason(&self, ask: &Ask) -> Option<String> {
        let block = self.block_of(ask).await?;
        Some(self.store_block(ask, block, None).await)
    }

    async fn block_of(&self, ask: &Ask) -> Option<Block> {
        let text = (ask.server.is_none() && ask.tool == "bash")
            .then(|| ask.arguments.get("command").and_then(Value::as_str))
            .flatten();
        let own = self.own(text).await;
        let roots = Roots {
            workdir: &self.workdir,
            home: &self.home,
            scratch: self.scratch.as_deref(),
            role: &self.role,
            own: &own,
        };
        let rule = match &ask.server {
            Some(server) => self.served(ask, server).await,
            None => policy::rule(ask, &roots),
        };
        match rule {
            Rule::Block(rule, reason) => Some(Block::of_call(rule, reason)),
            Rule::Refused(rule, reason) => Some(Block {
                stands: true,
                ..Block::of_call(rule, reason)
            }),
            Rule::Allow(_) | Rule::Card(_) | Rule::Keep(_) => None,
        }
    }

    /// Why a call that would keep a detail the person excluded does not run: its record would outlive the turn.
    async fn withheld(&self, arguments: &Value) -> Option<Barred> {
        let text = arguments.to_string();
        match self
            .scoped(async |tx| exclusion::withholds(tx, self.turn, &text).await)
            .await
        {
            Ok(false) => None,
            Ok(true) => Some((BlockRule::Excluded, exclusion::REFUSED)),
            Err(error) => {
                report(&error);
                Some((BlockRule::Unrecorded, UNKEPT))
            }
        }
    }

    /// Stores a block as the verdict of `ask` and gives its reason. The call does not run whether or not the row is
    /// written.
    pub async fn refuse(&self, ask: &Ask, rule: BlockRule, reason: &str) -> String {
        self.store_block(ask, Block::of_call(rule, reason), None)
            .await
    }

    async fn store_block(&self, ask: &Ask, block: Block, replaces: Option<Allowed>) -> String {
        let asked = asked_for(ask);
        // A decision row is never deleted, so it names only the tool when the call holds a detail the person excluded.
        let withheld = self.withheld(&json!([asked, block.reason])).await;
        // A bare tool name is no ground for a later judgment.
        let (what, reason, stands) = match withheld {
            Some((_, instead)) => (&ask.tool, instead, false),
            None => (&asked, block.reason.as_str(), block.stands),
        };
        let refusal = Refusal {
            rule: block.rule,
            what,
            reason,
            stands,
            replaces,
        };
        self.store_refusal(&self.call_of(ask), refusal).await;
        block.reason
    }

    /// Stores a block as the verdict of a host tool call, and gives the call's result. A subagent's call that was let
    /// through at its ask keeps that one verdict.
    pub async fn refuse_call(&self, call: &Call, rule: BlockRule, reason: &str) -> Value {
        if call.subagent && self.take_hosted(call).is_some() {
            return json!({"error": reason});
        }
        let refusal = Refusal {
            rule,
            what: &call.tool,
            reason,
            stands: false,
            replaces: None,
        };
        self.store_refusal(&hosted_call(self.turn, call), refusal)
            .await;
        json!({"error": reason})
    }

    async fn store_refusal(&self, call: &CallRef<'_>, refusal: Refusal<'_>) {
        if let Err(error) = self
            .scoped(async |tx| {
                decision::blocked(tx, self.agent, self.conversation, refusal, call).await
            })
            .await
        {
            report(&error);
        }
    }

    /// The verdict on a call of the engine's own tools or of an MCP server's: why it may run, or the reason it may not.
    pub async fn ask(&self, ask: &Ask) -> Result<Allowed, String> {
        let mutating = Self::ask_mutating(ask);
        // A command and its paths go into append-only decision rows, also when it only reads.
        if (mutating || ask.tool == "bash" || ask.targets.is_some())
            && let Some((rule, reason)) = self.withheld(&json!([ask.arguments, ask.targets])).await
        {
            return Err(self.refuse(ask, rule, reason).await);
        }
        let text = (ask.server.is_none() && ask.tool == "bash")
            .then(|| ask.arguments.get("command").and_then(Value::as_str))
            .flatten();
        let ssh = text.and_then(command::ssh);
        let own = self.own(text).await;
        let roots = Roots {
            workdir: &self.workdir,
            home: &self.home,
            scratch: self.scratch.as_deref(),
            role: &self.role,
            own: &own,
        };
        let rule = match &ask.server {
            Some(server) => self.served(ask, server).await,
            None => policy::rule(ask, &roots),
        };
        if let (Some(text), Some((host, inner))) = (text, ssh)
            && matches!(
                &rule,
                Rule::Allow(_)
                    | Rule::Card(Question::Approval {
                        code: floor::UNKEPT,
                        ..
                    })
            )
        {
            let paths = command::remote_paths(inner);
            let joined = command::own_host(host, &own);
            if paths.is_some() || (joined && !command::scope::read_only(inner)) {
                if joined
                    && let Some(paths) = paths
                    && let Some(verdict) = self
                        .allow_on_node_copy(ask, mutating, text, host, paths)
                        .await
                {
                    return verdict;
                }
                return self
                    .asked(
                        ask,
                        &policy::unkept_card(text, "the node could not keep the affected paths"),
                        mutating,
                    )
                    .await;
            }
        }
        let rule = match rule {
            Rule::Allow(allowed) => allowed,
            Rule::Block(rule, reason) => return Err(self.refuse(ask, rule, &reason).await),
            Rule::Refused(rule, reason) => {
                let block = Block {
                    stands: true,
                    ..Block::of_call(rule, reason)
                };
                return Err(self.store_block(ask, block, None).await);
            }
            Rule::Card(question) => return self.approved(ask, &question, mutating, text).await,
            // Commands share the snapshot and unkept approval path below.
            Rule::Keep(_) if text.is_some() => AllowRule::NothingToKeep,
            Rule::Keep(question) => {
                return match self.allow_files(ask, mutating).await {
                    Ok(verdict) => verdict,
                    Err(_) => self.asked(ask, &question, mutating).await,
                };
            }
        };
        let Some(text) = text else {
            let read = matches!(rule, AllowRule::McpRead) && !ask.subagent;
            let verdict = self.allow(ask, mutating, rule).await;
            if read
                && verdict.is_ok()
                && let Some(server) = &ask.server
            {
                self.await_result(
                    &ask.call,
                    Pending::Read {
                        server: server.clone(),
                        tool: ask.tool.clone(),
                    },
                );
            }
            return verdict;
        };
        if let Some(scratch) = self.held_scratch()
            && !command::scope::read_only(text)
        {
            let folder = scratch.display().to_string();
            match self
                .scoped(async |tx| {
                    decision::prior_outside_refusal(
                        tx,
                        self.agent,
                        Some(self.conversation),
                        text,
                        &folder,
                    )
                    .await
                })
                .await
            {
                Ok(Some((id, choice))) => {
                    let reason = format!("Refused (following decision {id}): {choice}");
                    return Err(self.refuse(ask, BlockRule::OutsideScratch, &reason).await);
                }
                Ok(None) => {}
                Err(error) => report(&error),
            }
        }
        let verdict = match self.keep(text).await {
            Ok(Some(handle)) => {
                self.allow_on_copy(ask, mutating, text, &command::asked_codes(text), handle)
                    .await
            }
            Ok(None) => {
                // A copy to an own machine reaches out of the hold, so it keeps the rule that let it.
                let rule = match rule {
                    AllowRule::BashAllowed | AllowRule::NothingToKeep
                        if self.held_scratch().is_some() =>
                    {
                        AllowRule::BashScratchHeld
                    }
                    rule => rule,
                };
                Ok(self.allow(ask, mutating, rule).await)
            }
            Err(unkept) => Err(unkept),
        };
        match verdict {
            Ok(verdict) => {
                if verdict.is_ok() {
                    self.watch_held(&ask.call, text);
                }
                verdict
            }
            Err(unkept) => {
                self.asked(ask, &policy::unkept_card(text, &unkept.why()), mutating)
                    .await
            }
        }
    }

    /// Lets a call run under `rule`, once its verdict is stored.
    async fn allow(&self, ask: &Ask, mutating: bool, rule: AllowRule) -> Result<Allowed, String> {
        let targets: Vec<String> = ask
            .targets
            .as_deref()
            .unwrap_or_default()
            .iter()
            .map(|t| match t.strip_prefix(policy::TREE) {
                Some(dir) => format!("tree:{}", redact::stored(dir)),
                None => redact::stored(t),
            })
            .collect();
        let evidence = if targets.is_empty() {
            json!({})
        } else {
            json!({"targets": targets})
        };
        let verdict = self
            .let_through(ask, mutating, async |tx| {
                decision::allowed(
                    tx,
                    self.agent,
                    Some(self.conversation),
                    &asked_for(ask),
                    rule,
                    evidence,
                    Some(&self.call_of(ask)),
                )
                .await
            })
            .await;
        match verdict {
            Ok(verdict) => verdict,
            Err(error) => {
                report(&error);
                Err(self.refuse(ask, BlockRule::Unrecorded, UNKEPT).await)
            }
        }
    }

    /// Lets a subagent's ask about a host tool through: its `tool_call`, which meets the tool's own rules, runs on this
    /// verdict.
    pub async fn allow_hosted(&self, ask: &Ask) -> Result<Allowed, String> {
        let allowed = self.allow(ask, false, AllowRule::HostTool).await?;
        self.hosted.lock().expect("hosted is never poisoned").push((
            ask.call.clone(),
            ask.tool.clone(),
            allowed,
        ));
        Ok(allowed)
    }

    /// Stores a mutating call's row and its verdict together, so neither stands without the other.
    async fn let_through(
        &self,
        ask: &Ask,
        mutating: bool,
        verdict: impl AsyncFnOnce(&Transaction<'_>) -> Result<Allowed, StoreError>,
    ) -> Result<Result<Allowed, String>, StoreError> {
        let made = self
            .store
            .scoped_attempt(self.agent, async |tx| {
                match self.stage_ask(tx, ask, mutating).await? {
                    Ok(record) => Ok(Ok((verdict(tx).await?, record))),
                    Err(barred) => Ok(Err(barred)),
                }
            })
            .await?;
        Ok(match made {
            Ok((allowed, record)) => {
                self.track(ask, record);
                Ok(allowed)
            }
            Err((rule, reason)) => Err(self.refuse(ask, rule, reason).await),
        })
    }

    /// Stages a non-card mutating engine/MCP call, and gives its record.
    async fn stage_ask(
        &self,
        tx: &Transaction<'_>,
        ask: &Ask,
        mutating: bool,
    ) -> Result<Result<Option<String>, Barred>, StoreError> {
        if !mutating {
            return Ok(Ok(None));
        }
        if self.mutations_blocked.load(Ordering::SeqCst) {
            return Ok(Err((BlockRule::UnsavedResult, MUTATION_BLOCKED)));
        }
        // A subagent's lines are not the conversation's and its call ids are not unique in it;
        // the enclosing parent `task` call tracks the turn's staged mutation instead.
        if ask.subagent {
            return Ok(Ok(None));
        }
        let record = crate::talk::tool_calls::stage(
            tx,
            self.conversation,
            &ask.call,
            self.agent.as_str(),
            self.turn,
            &ask.tool,
            true,
            CallDispatch::Unknown.as_str(),
            &ask.call,
            None,
        )
        .await?;
        Ok(record
            .map(Some)
            .ok_or((BlockRule::ReusedCall, CALL_CONFLICT)))
    }

    fn track(&self, ask: &Ask, record: Option<String>) {
        if let Some(record) = record {
            self.staged_asks
                .lock()
                .expect("staged_asks is never poisoned")
                .insert(ask.call.clone(), record.clone());
            self.await_result(&ask.call, Pending::Allowed(record, None));
        }
    }

    /// The person's answer to a card the rules ask with, and the copy an approved command keeps where it can.
    async fn approved(
        &self,
        ask: &Ask,
        question: &Question,
        mutating: bool,
        text: Option<&str>,
    ) -> Result<Allowed, String> {
        let allowed = self.asked(ask, question, mutating).await?;
        if let Some(text) = text {
            self.keep_approved(&ask.call, text).await;
            self.watch_held(&ask.call, text);
        }
        Ok(allowed)
    }

    /// The person's answer to `question` for this call: a grant lets it run, and none yet opens its card.
    async fn asked(
        &self,
        ask: &Ask,
        question: &Question,
        mutating: bool,
    ) -> Result<Allowed, String> {
        if mutating && self.mutations_blocked.load(Ordering::SeqCst) {
            return Err(self
                .refuse(ask, BlockRule::UnsavedResult, MUTATION_BLOCKED)
                .await);
        }
        let args = Value::Object(ask.arguments.clone());
        let targets = ask.targets.as_deref().unwrap_or_default();
        let track = mutating && !ask.subagent;
        match self
            .stage_or_ask(&self.call_of(ask), &args, targets, question, track)
            .await
        {
            Ok(Staged::Ready(record, allowed, spent)) => {
                self.await_result(&ask.call, Pending::Allowed(record.clone(), spent));
                self.await_result(&ask.call, Pending::Granted(record, track));
                Ok(allowed)
            }
            Ok(Staged::Card) => Err(CARD.to_owned()),
            Ok(Staged::Barred((rule, reason))) => Err(self.refuse(ask, rule, reason).await),
            Err(error) => {
                report(&error);
                Err(self.refuse(ask, BlockRule::Unrecorded, UNKEPT).await)
            }
        }
    }

    /// Stores why a host tool call that needs no card runs.
    async fn allow_host_tool(
        &self,
        tx: &Transaction<'_>,
        call: &Call,
    ) -> Result<Allowed, StoreError> {
        decision::allowed(
            tx,
            self.agent,
            Some(self.conversation),
            &call.tool,
            AllowRule::HostTool,
            json!({}),
            Some(&hosted_call(self.turn, call)),
        )
        .await
    }

    /// A subagent's call has no `talk.tool_calls` row: its lines are not the conversation's, and its call ids are not unique
    /// in it. Its tool is one a subagent may use, checked here whether or not the engine asked first, and it asks the
    /// person nothing. It runs on the verdict of its ask, or on one stored now when the engine did not ask.
    async fn admit_subagent(&self, call: &Call, asks: bool) -> Result<Admitted, Value> {
        if !subagent::TOOLS.contains(&call.tool.as_str()) {
            return Err(self
                .refuse_call(call, BlockRule::TurnLimits, subagent::NOT_AVAILABLE)
                .await);
        }
        if asks {
            return Err(self
                .refuse_call(call, BlockRule::TurnLimits, subagent::NO_QUESTION)
                .await);
        }
        let allowed = match self.take_hosted(call) {
            Some(allowed) => Ok(allowed),
            None => {
                self.scoped(async |tx| self.allow_host_tool(tx, call).await)
                    .await
            }
        };
        match allowed {
            Ok(allowed) => Ok(Admitted {
                allowed,
                record: None,
                question: None,
                mutating: false,
            }),
            Err(error) => {
                report(&error);
                Err(self.refuse_call(call, BlockRule::Unrecorded, UNKEPT).await)
            }
        }
    }

    /// The verdict a subagent's host tool call was given at its ask.
    fn take_hosted(&self, call: &Call) -> Option<Allowed> {
        let mut hosted = self.hosted.lock().expect("hosted is never poisoned");
        hosted
            .iter()
            .position(|(id, tool, _)| *id == call.call && *tool == call.tool)
            .map(|at| hosted.swap_remove(at).2)
    }

    async fn clarify(
        &self,
        call: &Call,
        arguments: &Value,
        question: &Question,
        mutating: bool,
    ) -> Value {
        let asked = self.scoped(async |tx| {
            let same = Todo::new(self.conversation, &call.tool, arguments, question);
            if same.can_reuse_answer()
                && let Some(answer) = goals::question_answered_before(
                    tx,
                    &todo::prefix(self.conversation),
                    &same.key().once_key(),
                    same.what(),
                    same.options(),
                )
                .await?
            {
                return Ok(Some(answer));
            }
            self.card(
                tx, &call.call, &call.tool, arguments, question, None, mutating,
            )
            .await?;
            Ok(None)
        });
        match asked.await {
            Ok(Some(answer)) => json!({"answered": answer, "note": ANSWERED_BEFORE}),
            Ok(None) => json!({"asked": ASKED}),
            Err(error) => unkept(&error),
        }
    }

    async fn scoped<R>(
        &self,
        work: impl AsyncFnOnce(&Transaction<'_>) -> Result<R, StoreError>,
    ) -> Result<R, StoreError> {
        self.store.scoped(self.agent, work).await
    }

    /// Marks a staged call `done`. If a mutating call's result update fails or cannot be confirmed,
    /// trips `mutations_blocked` for this turn alone so queued mutations do not run.
    async fn finish_call(&self, record: &str, mutating: bool) {
        let res = self
            .scoped(async |tx| {
                crate::talk::tool_calls::mark_done(tx, self.conversation, record, self.turn).await
            })
            .await;
        match res {
            Ok(1) => {}
            Ok(_) if !mutating => {}
            Ok(_) => {
                self.mutations_blocked.store(true, Ordering::SeqCst);
                eprintln!(
                    "lina-core: turn {} could not confirm completion of mutating call {record}; blocking further mutations in this turn",
                    self.turn
                );
            }
            Err(error) => {
                if mutating {
                    self.mutations_blocked.store(true, Ordering::SeqCst);
                }
                report(&error);
            }
        }
    }

    /// A card this opens on the approval floor carries the label of the pair the turn named, when it named one.
    /// Naming a pair never lets a call through or skips its card.
    async fn stage_or_ask(
        &self,
        asking: &CallRef<'_>,
        arguments: &Value,
        targets: &[String],
        question: &Question,
        mutating: bool,
    ) -> Result<Staged, StoreError> {
        let (call, name) = (asking.call, asking.tool);
        let exact = (content_version(name, arguments), question.asked().what);
        let command = (name == "bash")
            .then(|| arguments["command"].as_str())
            .flatten();
        let on_floor = floor::on_floor(question, command);
        let acts: Vec<(String, String)> = match command {
            _ if on_floor => Vec::new(),
            Some(text) => vec![act_key("bash", text)],
            None => std::iter::once(act_key(name, ""))
                .chain(targets.iter().map(|t| act_key(name, t)))
                .collect(),
        };
        self.scoped(async |tx| {
            // A yes to a question carries no passkey, so one given before the check was on lets no act run (lina#84). It
            // is taken back here, or it would count again once the check is off, whatever the act's own card said.
            let acts: &[(String, String)] = if settings::passkey_approvals(tx).await? {
                if !acts.is_empty() {
                    // Before the row, as every writer does: the act's card takes this lock next.
                    tx.execute(crate::events::LOCK, &[]).await?;
                }
                for (key, _) in &acts {
                    grant::revoke_act(tx, self.conversation, key).await?;
                }
                &[]
            } else {
                &acts
            };
            for (key, what) in std::iter::once(&exact).chain(acts) {
                tx.batch_execute("SAVEPOINT stage_approved").await?;
                if let Some(spent) =
                    crate::talk::approval::take_with_answer(tx, self.conversation, key, what, None)
                        .await?
                {
                    let row = crate::talk::tool_calls::stage_approved(
                        tx,
                        self.conversation,
                        call,
                        self.agent.as_str(),
                        self.turn,
                        name,
                        key,
                        mutating,
                    )
                    .await?;
                    let barred = match row {
                        None => (BlockRule::ReusedCall, CALL_CONFLICT),
                        Some(_) if mutating && self.mutations_blocked.load(Ordering::SeqCst) => {
                            (BlockRule::UnsavedResult, MUTATION_BLOCKED)
                        }
                        Some(record) => {
                            let rule = if key.starts_with("act:") {
                                AllowRule::ApprovalActGrant
                            } else {
                                AllowRule::ApprovalGrant
                            };
                            let allowed = decision::allowed(
                                tx,
                                self.agent,
                                Some(self.conversation),
                                what,
                                rule,
                                json!({"grant_key": key, "answer_id": spent.answer}),
                                Some(asking),
                            )
                            .await?;
                            tx.batch_execute("RELEASE SAVEPOINT stage_approved").await?;
                            return Ok(Staged::Ready(record, allowed, Some(spent)));
                        }
                    };
                    // Preserve the single-use grant of a call that does not run.
                    tx.batch_execute("ROLLBACK TO SAVEPOINT stage_approved")
                        .await?;
                    tx.batch_execute("RELEASE SAVEPOINT stage_approved").await?;
                    return Ok(Staged::Barred(barred));
                }
                tx.batch_execute("RELEASE SAVEPOINT stage_approved").await?;
            }
            let label = match on_floor {
                true => kinds::named_label(tx, self.turn).await?,
                false => None,
            };
            self.card(
                tx,
                call,
                name,
                arguments,
                question,
                label.as_deref(),
                mutating,
            )
            .await?;
            // The card holds the words. A decision row is never deleted, and a card of `forget` shows what is to go.
            let refusal = Refusal {
                rule: BlockRule::AwaitsApproval,
                what: name,
                reason: CARD,
                stands: false,
                replaces: None,
            };
            decision::blocked(tx, self.agent, self.conversation, refusal, asking).await?;
            Ok(Staged::Card)
        })
        .await
    }

    /// The card and the question on the call's row, which commit together.
    #[expect(
        clippy::too_many_arguments,
        reason = "forwards call metadata and mutating classification to record_card_with_writes"
    )]
    async fn card(
        &self,
        tx: &Transaction<'_>,
        call: &str,
        name: &str,
        arguments: &Value,
        question: &Question,
        label: Option<&str>,
        mutating: bool,
    ) -> Result<(), StoreError> {
        record_card_with_writes(
            tx,
            (self.agent, self.conversation, self.turn),
            call,
            name,
            arguments,
            question,
            label,
            mutating,
        )
        .await
    }
}

fn hosted_call(turn: Uuid, call: &Call) -> CallRef<'_> {
    CallRef {
        turn,
        call: &call.call,
        tool: &call.tool,
        server: None,
        subagent: call.subagent,
        search: false,
    }
}

/// What an ask is about, as its decision row says it: the command, or the tool and its targets.
fn asked_for(ask: &Ask) -> String {
    let command = (ask.server.is_none() && ask.tool == "bash")
        .then(|| ask.arguments.get("command").and_then(Value::as_str))
        .flatten();
    if let Some(command) = command {
        return command.to_owned();
    }
    std::iter::once(&ask.tool)
        .chain(ask.targets.iter().flatten())
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(" ")
}

pub(crate) fn settled_tool_calls(line: &str) -> Vec<String> {
    if let Ok(entry) = serde_json::from_str::<Value>(line) {
        let details = &entry["message"]["details"];
        if details["synthetic"] == true
            || details["__synthetic"] == true
            || details["__interrupted"] == true
            || matches!(
                details["source"].as_str(),
                Some(
                    "assistant_stop_error"
                        | "assistant_stop_aborted"
                        | "assistant_stop_skipped"
                        | "assistant_stop_length"
                        | "interrupt_skipped"
                        | "core_outcome_unknown"
                )
            )
        {
            return Vec::new();
        }
    }
    lines::derive(line, None)
        .into_iter()
        .filter_map(|d| match d {
            Derived::Tool { call_id, .. } => Some(call_id),
            Derived::Assistant { .. } => None,
        })
        .collect()
}

pub(crate) async fn record_card(
    tx: &Transaction<'_>,
    scope: (&AgentId, Uuid, Uuid),
    call: &str,
    name: &str,
    arguments: &Value,
    question: &Question,
    label: Option<&str>,
) -> Result<(), StoreError> {
    record_card_with_writes(tx, scope, call, name, arguments, question, label, true).await
}

#[expect(
    clippy::too_many_arguments,
    reason = "matches record_card plus the tool's mutating classification"
)]
async fn record_card_with_writes(
    tx: &Transaction<'_>,
    (agent, conversation, turn): (&AgentId, Uuid, Uuid),
    call: &str,
    name: &str,
    arguments: &Value,
    question: &Question,
    label: Option<&str>,
    mutating: bool,
) -> Result<(), StoreError> {
    let mut card = Todo::new(conversation, name, arguments, question);
    if let Some(target) = card
        .approval()
        .and_then(|a| a["target"].as_str())
        .map(str::to_owned)
    {
        let applicable = decision::applicable(tx, agent, Some(conversation), &target).await?;
        card = card.with_decision(applicable);
    }
    if let Some(conv) = card.conversation() {
        let new = goals::QuestionCard {
            prefix: &todo::prefix(conv),
            once_key: &card.key().once_key(),
            what: card.what(),
            why: card.why(),
            options: card.options(),
            recommend: card.recommend(),
            judgement: card.judgement(),
            approval: card.approval(),
            asking: card.asking_question(),
            secret: card.is_secret(),
        };
        if let Some(todo) = goals::question_open(tx, agent, new).await? {
            crate::talk::point::card_asked_in(tx, conv, todo.0, turn, label).await?;
        }
    }
    let mut asked = json!(question.asked());
    asked["version"] = json!(content_version(name, arguments));
    crate::talk::tool_calls::record_question(
        tx,
        conversation,
        call,
        agent.as_str(),
        turn,
        name,
        mutating,
        &asked,
    )
    .await?;
    Ok(())
}

fn scratch_refused_call(line: &str) -> Option<String> {
    let entry: Value = serde_json::from_str(line).ok()?;
    if entry["type"] != "message" {
        return None;
    }
    let msg = &entry["message"];
    let failed = msg["isError"] == Value::Bool(true)
        || msg["details"]["exitCode"].as_i64().is_some_and(|c| c != 0);
    (failed
        && msg["role"] == "toolResult"
        && msg["toolName"] == "bash"
        && msg["details"]["source"] != "assistant_stop_error"
        && msg["details"]["scratchRefused"] == Value::Bool(true))
    .then(|| msg["toolCallId"].as_str().map(str::to_owned))?
}

fn unkept(error: &StoreError) -> Value {
    report(error);
    json!({"error": UNKEPT})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scratch_refused_call_requires_structured_extension_flag() {
        let flagged = json!({
            "type": "message",
            "id": "m1",
            "message": {
                "role": "toolResult",
                "toolCallId": "call_1",
                "toolName": "bash",
                "content": [{"type": "text", "text": "Permission denied"}],
                "details": {"exitCode": 1, "scratchRefused": true}
            }
        })
        .to_string();
        assert_eq!(scratch_refused_call(&flagged).as_deref(), Some("call_1"));

        let spoofed_prose = json!({
            "type": "message",
            "id": "m2",
            "message": {
                "role": "toolResult",
                "toolCallId": "call_2",
                "toolName": "bash",
                "content": [{"type": "text", "text": "Permission denied\nThis terminal writes only in its scratch folder ($TMPDIR): this needs a run, hand it to a goal."}],
                "details": {"exitCode": 0}
            }
        })
        .to_string();
        assert_eq!(scratch_refused_call(&spoofed_prose), None);

        let wrong_tool = json!({
            "type": "message",
            "id": "m3",
            "message": {
                "role": "toolResult",
                "toolCallId": "call_3",
                "toolName": "read",
                "details": {"scratchRefused": true}
            }
        })
        .to_string();
        assert_eq!(scratch_refused_call(&wrong_tool), None);

        let stop_error = json!({
            "type": "message",
            "id": "m4",
            "message": {
                "role": "toolResult",
                "toolCallId": "call_4",
                "toolName": "bash",
                "isError": true,
                "details": {"source": "assistant_stop_error", "scratchRefused": true}
            }
        })
        .to_string();
        assert_eq!(scratch_refused_call(&stop_error), None);

        let succeeded = json!({
            "type": "message",
            "id": "m5",
            "message": {
                "role": "toolResult",
                "toolCallId": "call_5",
                "toolName": "bash",
                "isError": false,
                "content": [{"type": "text", "text": "Permission denied"}],
                "details": {"exitCode": 0, "scratchRefused": true}
            }
        })
        .to_string();
        assert_eq!(scratch_refused_call(&succeeded), None);
    }
}
