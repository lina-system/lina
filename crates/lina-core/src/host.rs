//! What the core answers one engine session of a conversation's turn (docs/core/engine.md): the result of each host
//! tool it runs, and the verdict on each call of the engine's own tools. A call that needs the person never waits: its
//! question becomes a card, the person's to-do (crate::permissions::ask::todo), and their answer comes as a new turn
//! (crate::serve::items). An approval given there is a stored grant (crate::permissions::ask::grant) that lets the call through
//! once when it comes again.
//!
//! Each host tool call, and each call of the engine's own tools that became a card, has a row of `talk.tool_calls`
//! under the model's call id: the history reads its question from it (crate::talk::history) and the record of secret
//! uses its agent (crate::permissions::secret_use). A row never says `writes`: the engine closes a cut-off call with a line
//! of its own, so recovery (talk.recover_turns) must add none.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde_json::{Value, json};
use tokio_postgres::types::{Json, ToSql};
use uuid::Uuid;

use crate::permissions::ask::todo::{Todo, content_version};
use crate::permissions::ask::{Question, grant};
use crate::permissions::policy::{self, Roots, Rule};
use crate::store::{AgentId, Store, StoreError, Transaction, report};
use crate::tools::Tools;
use crate::wire::frame::{Ask, Call, Verdict};
use crate::wire::servers::Access;

/// What the model reads of a call that waits for the person's yes, for a host tool and for the engine's own alike.
pub const CARD: &str = "This call did not run: it needs the person's yes. A card now asks them, and their answer \
                        comes as a new message. Do not ask again, and do not try another way to the same end. End \
                        the turn now.";

/// What the model reads once its question is the person's to-do.
pub const ASKED: &str = "The question is now a card for the person, and their answer comes as a new message. Do not \
                         ask again. End the turn now.";

/// What the model reads when the core could not keep the call's row, card or grant: nothing ran.
const UNKEPT: &str = "This call did not run: the core could not store its record of it.";

/// A call id comes from the model. One the conversation has already keeps its first row.
const STAGE: &str =
    "INSERT INTO talk.tool_calls (conversation_id, call_id, agent_id, turn_id, state, tool_name)
    VALUES ($1, $2, $3, $4, 'staged', $5) ON CONFLICT DO NOTHING";

/// What the call asked the person, with the content version its to-do is keyed by (crate::permissions::ask::todo::answered). A call
/// of the engine's own tools has no row yet and gets one that is done: it did not run. The time is the statement's,
/// never before the creation of the to-do that was open for it.
const QUESTION: &str = "INSERT INTO talk.tool_calls AS calls
        (conversation_id, call_id, agent_id, turn_id, state, tool_name, question, asked_at)
    VALUES ($1, $2, $3, $4, 'done', $5, $6, clock_timestamp())
    ON CONFLICT (conversation_id, call_id)
        DO UPDATE SET question = excluded.question, asked_at = excluded.asked_at
        WHERE calls.turn_id = excluded.turn_id";

const DONE: &str = "UPDATE talk.tool_calls SET state = 'done'
    WHERE conversation_id = $1 AND call_id = $2 AND turn_id = $3 AND state = 'staged'";

/// A call a stopped or failed turn left with no result.
const UNKNOWN: &str =
    "UPDATE talk.tool_calls SET state = 'unknown' WHERE turn_id = $1 AND state = 'staged'";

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
}

impl Host<'_> {
    /// The `tool_result` of a host tool call: its result object as JSON, and whether it has a top-level `error`.
    /// The call's row is stored before the tool runs, which a secret use needs, and is done after its result.
    pub async fn tool_call(&self, call: &Call) -> (String, bool) {
        let staged = self
            .scoped(async |tx| {
                tx.execute(
                    STAGE,
                    &[
                        &self.conversation,
                        &call.call,
                        &self.agent.as_str(),
                        &self.turn,
                        &call.tool,
                    ],
                )
                .await?;
                Ok(())
            })
            .await;
        let result = match staged {
            Ok(()) => {
                let result = self.answer(call).await;
                self.write(DONE, &[&self.conversation, &call.call, &self.turn])
                    .await;
                result
            }
            Err(error) => unkept(&error),
        };
        let is_error = result.get("error").is_some();
        (self.tools.fit(&call.tool, result.to_string()), is_error)
    }

    /// Marks the calls the turn leaves with no result, once its engine session has ended.
    pub async fn close(&self) {
        self.write(UNKNOWN, &[&self.turn]).await;
    }

    /// The verdict on a call of the engine's own tools, by the rule table (crate::permissions::policy::rule), or on a call of an MCP
    /// server's tool, by the server's trust (crate::permissions::policy::served).
    pub async fn ask(&self, ask: &Ask) -> Verdict {
        let roots = Roots {
            workdir: &self.workdir,
            home: &self.home,
            scratch: self.scratch.as_deref(),
            role: &self.role,
        };
        let rule = match &ask.server {
            Some(server) => policy::served(ask, server, &self.servers),
            None => policy::rule(ask, &roots),
        };
        match rule {
            Rule::Allow => Verdict::Allow,
            Rule::Block(reason) => Verdict::Block { reason },
            Rule::Card(question) => {
                let args = Value::Object(ask.arguments.clone());
                match self.granted(&ask.call, &ask.tool, &args, &question).await {
                    Ok(true) => Verdict::Allow,
                    Ok(false) => Verdict::Block {
                        reason: CARD.to_owned(),
                    },
                    Err(error) => {
                        report(&error);
                        Verdict::Block {
                            reason: UNKEPT.to_owned(),
                        }
                    }
                }
            }
        }
    }

    /// The result of the call: the tool's, or what the model reads of a question that is now the person's card.
    async fn answer(&self, call: &Call) -> Value {
        let arguments = Value::Object(call.arguments.clone());
        match self.tools.question(&call.tool, &arguments) {
            None => self.tools.run(&call.tool, &arguments, &call.call).await,
            Some(q @ Question::Clarify { .. }) => {
                match self
                    .scoped(async |tx| self.card(tx, &call.call, &call.tool, &arguments, &q).await)
                    .await
                {
                    Ok(()) => json!({"asked": ASKED}),
                    Err(error) => unkept(&error),
                }
            }
            Some(q @ Question::Approval { .. }) => {
                match self.granted(&call.call, &call.tool, &arguments, &q).await {
                    Ok(true) => self.tools.run(&call.tool, &arguments, &call.call).await,
                    Ok(false) => json!({"error": CARD}),
                    Err(error) => unkept(&error),
                }
            }
        }
    }

    async fn scoped<R>(
        &self,
        work: impl AsyncFnOnce(&Transaction<'_>) -> Result<R, StoreError>,
    ) -> Result<R, StoreError> {
        self.store.scoped(self.agent, work).await
    }

    /// A change of call rows after their result is decided. One that cannot be written is only reported.
    async fn write(&self, statement: &str, parameters: &[&(dyn ToSql + Sync)]) {
        if let Err(error) = self
            .scoped(async |tx| {
                tx.execute(statement, parameters).await?;
                Ok(())
            })
            .await
        {
            report(&error);
        }
    }

    /// True when stored grants let the call through: one that lasts the conversation for each rule that asks about it
    /// on its `ssh` machine, or one for this call, which it uses up. Else the call's card is opened, in the same transaction.
    async fn granted(
        &self,
        call: &str,
        name: &str,
        arguments: &Value,
        question: &Question,
    ) -> Result<bool, StoreError> {
        let version = content_version(name, arguments);
        let summary = question.asked().what;
        let lasting = policy::lasting_keys(question);
        self.scoped(async |tx| {
            if !lasting.is_empty() && grant::lasts(tx, self.conversation, &lasting).await? {
                return Ok(true);
            }
            if grant::take(tx, self.conversation, &version, &summary).await? {
                return Ok(true);
            }
            self.card(tx, call, name, arguments, question).await?;
            Ok(false)
        })
        .await
    }

    /// The card and the question on the call's row, which commit together.
    async fn card(
        &self,
        tx: &Transaction<'_>,
        call: &str,
        name: &str,
        arguments: &Value,
        question: &Question,
    ) -> Result<(), StoreError> {
        Todo::new(self.conversation, name, arguments, question)
            .open(tx, self.agent, self.turn)
            .await?;
        let mut asked = json!(question.asked());
        asked["version"] = json!(content_version(name, arguments));
        tx.execute(
            QUESTION,
            &[
                &self.conversation,
                &call,
                &self.agent.as_str(),
                &self.turn,
                &name,
                &Json(asked),
            ],
        )
        .await?;
        Ok(())
    }
}

fn unkept(error: &StoreError) -> Value {
    report(error);
    json!({"error": UNKEPT})
}
