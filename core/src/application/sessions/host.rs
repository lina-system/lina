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

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};
use uuid::Uuid;

use crate::goals;
use crate::permissions::ask::grant::{self, Spent};
use crate::permissions::ask::todo::{self, Todo, content_version};
use crate::permissions::ask::{Question, act_key};
use crate::permissions::decision;
use crate::permissions::floor;
use crate::permissions::keep::{
    self, Place, Unkept,
    remote::{Operation, Outcome},
};
use crate::permissions::mcp_oauth::checks::{self, Check, Kind};
use crate::permissions::mcp_oauth::proxy::HeldSignIn;
use crate::permissions::policy::{self, AllowRule, Roots, Rule, command, write};
use crate::permissions::redact;
use crate::services::mcp;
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
    /// Per-turn latch tripped when saving a mutating call's result or dispatch update fails.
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

enum Staged {
    Card,
    Ready(String, Option<Spent>),
    Conflict,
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
    /// The call's row is stored before the tool runs, which a secret use and crash recovery need.
    pub async fn tool_call(&self, call: &Call) -> (String, bool) {
        if call.subagent {
            let result = self.subagent_answer(call).await;
            let is_error = result.get("error").is_some();
            return (self.tools.fit(&call.tool, result.to_string()), is_error);
        }
        if call.tool == "plan" {
            // A plan looks for the reads made before it. It holds no lock yet, so no save waits for it.
            self.saved().await;
        }
        let arguments = Value::Object(call.arguments.clone());
        let mutating = self.tools.mutating(&call.tool, &arguments);
        if mutating && self.mutations_blocked.load(Ordering::SeqCst) {
            let result = json!({"error": MUTATION_BLOCKED});
            return (self.tools.fit(&call.tool, result.to_string()), true);
        }
        let question = self.tools.question(&call.tool, &arguments);
        let staged = match &question {
            Some(q @ Question::Approval { .. }) => {
                self.stage_or_ask(&call.call, &call.tool, &arguments, &[], q, mutating)
                    .await
            }
            _ => {
                self.scoped(async |tx| {
                    let row = crate::talk::tool_calls::stage(
                        tx,
                        self.conversation,
                        &call.call,
                        self.agent.as_str(),
                        self.turn,
                        &call.tool,
                        mutating,
                        CallDispatch::NotSent.as_str(),
                        &call.call,
                        None,
                    )
                    .await?;
                    Ok(match row {
                        Some(record) => Staged::Ready(record, None),
                        None if mutating => Staged::Conflict,
                        // Read-only calls keep the first stored row when the model reuses a call id.
                        None => Staged::Ready(call.call.clone(), None),
                    })
                })
                .await
            }
        };
        let result = match staged {
            Ok(Staged::Card) => json!({"error": CARD}),
            Ok(Staged::Conflict) => json!({"error": CALL_CONFLICT}),
            Ok(Staged::Ready(record, _)) => match question {
                Some(q @ Question::Clarify { .. }) => {
                    let result = self.clarify(call, &arguments, &q, mutating).await;
                    self.finish_call(&record, false).await;
                    result
                }
                _ => {
                    if mutating {
                        if self.mutations_blocked.load(Ordering::SeqCst) {
                            json!({"error": MUTATION_BLOCKED})
                        } else if let Err(error) =
                            self.record_dispatch(&record, CallDispatch::Unknown).await
                        {
                            self.mutations_blocked.store(true, Ordering::SeqCst);
                            unkept(&error)
                        } else {
                            let result = self.tools.run(&call.tool, &arguments, &record).await;
                            // Keep mutating host calls staged until their toolResult line persists.
                            self.staged_asks
                                .lock()
                                .expect("staged_asks is never poisoned")
                                .insert(call.call.clone(), record);
                            result
                        }
                    } else {
                        let result = self.tools.run(&call.tool, &arguments, &record).await;
                        self.finish_call(&record, false).await;
                        result
                    }
                }
            },
            Err(error) => unkept(&error),
        };
        let is_error = result.get("error").is_some();
        (self.tools.fit(&call.tool, result.to_string()), is_error)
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
    /// call that was never sent, and its yes stays spent.
    pub(crate) async fn ask_again(&self, ask: &Ask) -> Verdict {
        let (record, spent) = self.allowed(ask).unzip();
        let mut refusal = self.block_reason(ask).await;
        if refusal.is_none()
            && let Some(spent) = spent.flatten()
        {
            refusal = match self
                .scoped(async |tx| grant::stands(tx, self.conversation, &spent).await)
                .await
            {
                Ok(true) => None,
                Ok(false) => Some(TAKEN_BACK.to_owned()),
                Err(error) => {
                    report(&error);
                    Some(UNREAD_YES.to_owned())
                }
            };
        }
        let Some(reason) = refusal else {
            return Verdict::Allow;
        };
        // A read that was never sent is no check of its server.
        self.settling
            .lock()
            .expect("settling is never poisoned")
            .retain(|s| s.call != ask.call || !matches!(s.pending, Pending::Read { .. }));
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
        Verdict::Block { reason }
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

    /// Keeps a snapshot of what `text` may change and writes its decision row (lina#609). Nothing is kept for a
    /// command that only reads, or where the terminal is held to its scratch folder, which is disposable. An error is
    /// a command whose snapshot could not be kept, which then asks.
    async fn keep(&self, call: &str, text: &str) -> Result<bool, Unkept> {
        if (landlock::available() && self.scratch.is_some()) || command::scope::read_only(text) {
            return Ok(false);
        }
        let owned = text.to_owned();
        let made = self.kept(move |place| keep::command(&owned, place)).await;
        self.record(call, text, &command::asked_codes(text), made)
            .await
    }

    /// Keeps the files a call of a file tool writes over and writes its decision row (lina#613). The hold of a terminal
    /// does not reach a file tool, so it keeps them on every machine.
    async fn keep_files(&self, call: &str, tool: &str, targets: &[String]) -> Result<(), Unkept> {
        let paths: Vec<PathBuf> = targets.iter().map(PathBuf::from).collect();
        // Unlike a command's, a kept file write runs with no card only on a copy, so one with nothing to keep asks.
        let made = self
            .kept(move |place| keep::files(&paths, place))
            .await
            .and_then(|h| {
                h.map(Some)
                    .ok_or_else(|| Unkept::Failed("nothing it writes could be kept".into()))
            });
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
        self.record(call, &format!("{tool} {}", shown.join(" ")), &rules, made)
            .await
            .map(drop)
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

    /// Writes the decision row of a kept snapshot, to be settled when the call's result comes.
    async fn record(
        &self,
        call: &str,
        what: &str,
        rules: &[&str],
        made: Result<Option<keep::Handle>, Unkept>,
    ) -> Result<bool, Unkept> {
        let Some(handle) = made? else {
            return Ok(false);
        };
        match self
            .scoped(async |tx| {
                decision::kept(tx, self.agent, self.conversation, what, rules, &handle).await
            })
            .await
        {
            Ok(id) => {
                self.settling
                    .lock()
                    .expect("settling is never poisoned")
                    .push(Settling {
                        call: call.to_owned(),
                        pending: Pending::Kept(id, handle),
                    });
                Ok(true)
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

    async fn record_allowed(&self, ask: &Ask, what: &str, allowed: policy::AllowRule) {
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
        let mut evidence = json!({"tool": ask.tool, "call": ask.call});
        if let Some(server) = &ask.server {
            evidence["server"] = json!(server);
        }
        if !targets.is_empty() {
            evidence["targets"] = json!(targets);
        }
        if let Err(error) = self
            .scoped(async |tx| {
                decision::allowed(
                    tx,
                    self.agent,
                    Some(self.conversation),
                    what,
                    allowed.id(),
                    allowed.reason(),
                    evidence,
                )
                .await
            })
            .await
        {
            report(&error);
        }
    }

    async fn remote_copy(
        &self,
        call: &str,
        text: &str,
        host: &str,
        paths: Vec<String>,
    ) -> Option<()> {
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
        let decision = self
            .scoped(async |tx| {
                if crate::nodes::ssh_machine(tx, host).await? != Some(machine) {
                    return Ok(None);
                }
                decision::kept_on_node(
                    tx,
                    self.agent,
                    self.conversation,
                    text,
                    &rules,
                    &remote,
                    &paths,
                )
                .await
                .map(Some)
            })
            .await
            .map_err(|e| report(&e))
            .ok()??;
        self.settling
            .lock()
            .expect("settling is never poisoned")
            .push(Settling {
                call: call.to_owned(),
                pending: Pending::Remote(decision, remote),
            });
        Some(())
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
            Ok(false) => Rule::Block(format!(
                "The tool {} is not available here: the agent no longer has the MCP server '{server}'.",
                ask.tool
            )),
            Err(error) => {
                report(&error);
                Rule::Block(format!(
                    "This call did not run: the core could not check that the agent still has the MCP server '{server}'."
                ))
            }
        }
    }

    /// Evaluates hardline/denial policy rules without opening an approval card or writing to `talk.tool_calls`.
    pub async fn block_reason(&self, ask: &Ask) -> Option<String> {
        let text = (ask.server.is_none() && ask.tool == "bash")
            .then(|| ask.arguments.get("command").and_then(Value::as_str))
            .flatten();
        let own = if text.and_then(command::ssh).is_some()
            || text.and_then(command::copy_host).is_some()
        {
            self.store
                .shared(async |tx| crate::nodes::own_hosts(tx).await)
                .await
                .unwrap_or_else(|error| {
                    report(&error);
                    Vec::new()
                })
        } else {
            Vec::new()
        };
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
            Rule::Block(reason) | Rule::Refused(reason) => Some(reason),
            _ => None,
        }
    }

    pub async fn ask(&self, ask: &Ask) -> Verdict {
        let mutating = Self::ask_mutating(ask);
        // Only a command over `ssh` (lina#614) or a copy with `scp` or `rsync` (lina#574) needs the person's own machines.
        let text = (ask.server.is_none() && ask.tool == "bash")
            .then(|| ask.arguments.get("command").and_then(Value::as_str))
            .flatten();
        let ssh = text.and_then(command::ssh);
        let own = if ssh.is_some() || text.and_then(command::copy_host).is_some() {
            self.store
                .shared(async |tx| crate::nodes::own_hosts(tx).await)
                .await
                .unwrap_or_else(|error| {
                    report(&error);
                    Vec::new()
                })
        } else {
            Vec::new()
        };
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
                        code: Some("unkept"),
                        ..
                    })
            )
        {
            let paths = command::remote_paths(inner);
            let joined = command::own_host(host, &own);
            if paths.is_some() || (joined && !command::scope::read_only(inner)) {
                if joined
                    && let Some(paths) = paths
                    && self
                        .remote_copy(&ask.call, text, host, paths)
                        .await
                        .is_some()
                {
                    return self.allow_ask(ask, mutating).await;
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
        let (allowed_rule, question) = match rule {
            Rule::Allow(allowed) => (Some(allowed), None),
            Rule::Block(reason) => return Verdict::Block { reason },
            Rule::Refused(reason) => {
                let what = text.map_or_else(
                    || {
                        let targets = ask.targets.as_deref().unwrap_or_default();
                        format!("{} {}", ask.tool, targets.join(" "))
                    },
                    str::to_owned,
                );
                if let Err(error) = self
                    .scoped(async |tx| {
                        decision::refused(tx, self.agent, self.conversation, &what, &reason).await
                    })
                    .await
                {
                    report(&error);
                }
                return Verdict::Block { reason };
            }
            Rule::Card(question) => (None, Some(question)),
            // Commands share the snapshot and unkept approval path below.
            Rule::Keep(_) if text.is_some() => (None, None),
            Rule::Keep(question) => {
                let targets = ask.targets.as_deref().unwrap_or_default();
                if self.keep_files(&ask.call, &ask.tool, targets).await.is_ok() {
                    return self.allow_ask(ask, mutating).await;
                }
                (None, Some(question))
            }
        };
        let Some(text) = text else {
            return match question {
                Some(question) => self.asked(ask, &question, mutating).await,
                None => {
                    let verdict = self.allow_ask(ask, mutating).await;
                    if matches!(verdict, Verdict::Allow)
                        && let Some(allowed) = allowed_rule
                    {
                        let targets = ask.targets.as_deref().unwrap_or_default();
                        let what = if targets.is_empty() {
                            ask.tool.clone()
                        } else {
                            format!("{} {}", ask.tool, targets.join(" "))
                        };
                        if matches!(allowed, AllowRule::McpRead)
                            && !ask.subagent
                            && let Some(server) = &ask.server
                        {
                            self.settling
                                .lock()
                                .expect("settling is never poisoned")
                                .push(Settling {
                                    call: ask.call.clone(),
                                    pending: Pending::Read {
                                        server: server.clone(),
                                        tool: ask.tool.clone(),
                                    },
                                });
                        }
                        self.record_allowed(ask, &what, allowed).await;
                    }
                    verdict
                }
            };
        };
        if let Some(question) = question {
            let verdict = self.asked(ask, &question, mutating).await;
            if matches!(verdict, Verdict::Allow) {
                // The person said yes to the act itself, so it runs even where no copy can be kept.
                let _ = self.keep(&ask.call, text).await;
                self.watch_held(&ask.call, text);
            }
            return verdict;
        }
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
                    return Verdict::Block {
                        reason: format!("Refused (following decision {id}): {choice}"),
                    };
                }
                Ok(None) => {}
                Err(error) => report(&error),
            }
        }
        match self.keep(&ask.call, text).await {
            Ok(kept_row) => {
                let verdict = self.allow_ask(ask, mutating).await;
                if matches!(verdict, Verdict::Allow) {
                    if !kept_row && let Some(allowed) = allowed_rule {
                        let effective =
                            if self.held_scratch().is_some() && !command::scope::read_only(text) {
                                policy::AllowRule::BashScratchHeld
                            } else {
                                allowed
                            };
                        self.record_allowed(ask, text, effective).await;
                    }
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

    /// Stages a non-card mutating engine/MCP call before returning `Verdict::Allow`.
    async fn allow_ask(&self, ask: &Ask, mutating: bool) -> Verdict {
        if !mutating {
            return Verdict::Allow;
        }
        if self.mutations_blocked.load(Ordering::SeqCst) {
            return Verdict::Block {
                reason: MUTATION_BLOCKED.to_owned(),
            };
        }
        // A subagent's lines are not the conversation's and its call ids are not unique in it;
        // the enclosing parent `task` call tracks the turn's staged mutation instead.
        if ask.subagent {
            return Verdict::Allow;
        }
        let staged = self
            .scoped(async |tx| {
                crate::talk::tool_calls::stage(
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
                .await
            })
            .await;
        match staged {
            Ok(Some(record)) => {
                self.staged_asks
                    .lock()
                    .expect("staged_asks is never poisoned")
                    .insert(ask.call.clone(), record.clone());
                self.settling
                    .lock()
                    .expect("settling is never poisoned")
                    .push(Settling {
                        call: ask.call.clone(),
                        pending: Pending::Allowed(record, None),
                    });
                Verdict::Allow
            }
            Ok(None) => Verdict::Block {
                reason: CALL_CONFLICT.to_owned(),
            },
            Err(error) => {
                report(&error);
                Verdict::Block {
                    reason: UNKEPT.to_owned(),
                }
            }
        }
    }

    /// The person's answer to `question` for this call: a grant lets it run, and none yet opens its card.
    async fn asked(&self, ask: &Ask, question: &Question, mutating: bool) -> Verdict {
        if mutating && self.mutations_blocked.load(Ordering::SeqCst) {
            return Verdict::Block {
                reason: MUTATION_BLOCKED.to_owned(),
            };
        }
        let args = Value::Object(ask.arguments.clone());
        let targets = ask.targets.as_deref().unwrap_or_default();
        let track = mutating && !ask.subagent;
        match self
            .stage_or_ask(&ask.call, &ask.tool, &args, targets, question, track)
            .await
        {
            Ok(Staged::Ready(record, spent)) => {
                if track
                    && let Err(error) = self.record_dispatch(&record, CallDispatch::Unknown).await
                {
                    self.mutations_blocked.store(true, Ordering::SeqCst);
                    report(&error);
                    return Verdict::Block {
                        reason: UNKEPT.to_owned(),
                    };
                }
                self.settling
                    .lock()
                    .expect("settling is never poisoned")
                    .extend(
                        [
                            Pending::Allowed(record.clone(), spent),
                            Pending::Granted(record, track),
                        ]
                        .map(|pending| Settling {
                            call: ask.call.clone(),
                            pending,
                        }),
                    );
                Verdict::Allow
            }
            Ok(Staged::Card) => Verdict::Block {
                reason: CARD.to_owned(),
            },
            Ok(Staged::Conflict) => Verdict::Block {
                reason: CALL_CONFLICT.to_owned(),
            },
            Err(error) => {
                report(&error);
                Verdict::Block {
                    reason: UNKEPT.to_owned(),
                }
            }
        }
    }

    /// A subagent's call has no row: its lines are not the conversation's, and its call ids are not unique in it. Its
    /// tool is one a subagent may use, checked here whether or not the engine asked first, and it asks the person nothing.
    async fn subagent_answer(&self, call: &Call) -> Value {
        if !subagent::TOOLS.contains(&call.tool.as_str()) {
            return json!({"error": subagent::NOT_AVAILABLE});
        }
        let arguments = Value::Object(call.arguments.clone());
        match self.tools.question(&call.tool, &arguments) {
            None => self.tools.run(&call.tool, &arguments, &call.call).await,
            Some(_) => json!({"error": subagent::NO_QUESTION}),
        }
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
        call: &str,
        name: &str,
        arguments: &Value,
        targets: &[String],
        question: &Question,
        mutating: bool,
    ) -> Result<Staged, StoreError> {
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
            for (key, what) in std::iter::once(&exact).chain(&acts) {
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
                    if let Some(record) = row {
                        let (rule_id, reason) = if key.starts_with("act:") {
                            (
                                "approval.act_grant",
                                "allowed by the owner's explicit yes to the named act",
                            )
                        } else {
                            (
                                "approval.grant",
                                "allowed by the owner's explicit approval on its card",
                            )
                        };
                        decision::allowed(
                            tx,
                            self.agent,
                            Some(self.conversation),
                            what,
                            rule_id,
                            reason,
                            json!({
                                "tool": name,
                                "call": call,
                                "grant_key": key,
                                "answer_id": spent.answer,
                            }),
                        )
                        .await?;
                        tx.batch_execute("RELEASE SAVEPOINT stage_approved").await?;
                        return Ok(Staged::Ready(record, Some(spent)));
                    }
                    // Preserve the single-use grant when the call row could not be inserted.
                    tx.batch_execute("ROLLBACK TO SAVEPOINT stage_approved")
                        .await?;
                    tx.batch_execute("RELEASE SAVEPOINT stage_approved").await?;
                    return Ok(Staged::Conflict);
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
