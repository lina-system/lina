//! What the core answers one engine session of a conversation's turn (docs/core/engine.md): the result of each host
//! tool it runs, and the verdict on each call of the engine's own tools. A call that needs the person never waits: its
//! question becomes a card, the person's to-do (crate::ask::todo), and their answer comes as a new turn
//! (crate::serve::items). An approval given there is a stored grant (crate::ask::grant) that lets the call through
//! once when it comes again.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde_json::{Value, json};
use uuid::Uuid;

use crate::ask::todo::{Todo, content_version};
use crate::ask::{Question, grant};
use crate::policy::{self, Roots, Rule};
use crate::store::{AgentId, Store, StoreError, report};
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

/// What the model reads when the core could not keep the card or the grant: nothing ran.
const UNKEPT: &str =
    "This call did not run: the core could not store what it needed to ask the person.";

pub struct Host<'a> {
    pub store: &'a Store,
    pub agent: &'a AgentId,
    pub conversation: Uuid,
    pub tools: Tools,
    /// The folder the engine runs in, against which its relative paths resolve.
    pub workdir: PathBuf,
    /// The LINA home, whose credential stores no tool reads.
    pub home: PathBuf,
    /// The access of each MCP server the turn was given.
    pub servers: BTreeMap<String, Access>,
}

impl Host<'_> {
    /// The `tool_result` of a host tool call: its result object as JSON, and whether it has a top-level `error`.
    pub async fn tool_call(&self, call: &Call) -> (String, bool) {
        let arguments = Value::Object(call.arguments.clone());
        let result = match self.tools.question(&call.tool, &arguments) {
            None => self.run(call, &arguments).await,
            Some(question @ Question::Clarify { .. }) => {
                match self.carded(&call.tool, &arguments, &question).await {
                    Ok(()) => json!({"asked": ASKED}),
                    Err(error) => unkept(&error),
                }
            }
            Some(question @ Question::Approval { .. }) => {
                match self.granted(&call.tool, &arguments, &question).await {
                    Ok(true) => self.run(call, &arguments).await,
                    Ok(false) => json!({"error": CARD}),
                    Err(error) => unkept(&error),
                }
            }
        };
        let is_error = result.get("error").is_some();
        let text = self
            .tools
            .fit(vec![(&call.tool, result.to_string())])
            .remove(0);
        (text, is_error)
    }

    /// The verdict on a call of the engine's own tools, by the rule table (crate::policy::rule), or on a call of an MCP
    /// server's tool, by the server's trust (crate::policy::served).
    pub async fn ask(&self, ask: &Ask) -> Verdict {
        let roots = Roots {
            workdir: &self.workdir,
            home: &self.home,
        };
        let rule = match &ask.server {
            Some(server) => policy::served(ask, server, &self.servers),
            None => policy::rule(ask, &roots),
        };
        match rule {
            Rule::Allow => Verdict::Allow,
            Rule::Block(reason) => Verdict::Block { reason },
            Rule::Card(question) => match self
                .granted(&ask.tool, &Value::Object(ask.arguments.clone()), &question)
                .await
            {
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
            },
        }
    }

    /// One call of the table, never steered: a host tool call is answered on its own.
    async fn run(&self, call: &Call, arguments: &Value) -> Value {
        self.tools
            .run(
                &[(&call.tool, arguments, None, &call.id)],
                || false,
                |_, _| {},
            )
            .await
            .remove(0)
    }

    /// True when a stored grant lets the call through, which uses it up; else the call's card is opened, in the
    /// same transaction.
    async fn granted(
        &self,
        name: &str,
        arguments: &Value,
        question: &Question,
    ) -> Result<bool, StoreError> {
        let version = content_version(name, arguments);
        let summary = question.asked().what;
        self.store
            .scoped(self.agent, async |transaction| {
                if grant::take(transaction, self.conversation, &version, &summary).await? {
                    return Ok(true);
                }
                Todo::new(self.conversation, name, arguments, question)
                    .open(transaction, self.agent)
                    .await?;
                Ok(false)
            })
            .await
    }

    /// Opens the call's card, once for the same call in the conversation.
    async fn carded(
        &self,
        name: &str,
        arguments: &Value,
        question: &Question,
    ) -> Result<(), StoreError> {
        self.store
            .scoped(self.agent, async |transaction| {
                Todo::new(self.conversation, name, arguments, question)
                    .open(transaction, self.agent)
                    .await
            })
            .await
    }
}

fn unkept(error: &StoreError) -> Value {
    report(error);
    json!({"error": UNKEPT})
}
