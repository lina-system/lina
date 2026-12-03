//! A question whose wait ran out becomes the person's to-do: a to-do of the work record with no goal and no task, kept
//! by the agent whose turn asked. Its once_key, `question:<conversation>:<approval|clarify>:<content version>`, ties
//! a later answer back to the conversation and the call that asked, so the same call left unanswered twice in one
//! conversation is one open to-do, with one card in that conversation.

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::Question;
use crate::point;
use crate::redact;
use crate::store::{AgentId, StoreError, Transaction};
use crate::tools::guard::canonical;
use crate::work::{self, NewTodo};

/// The option that approves an approval's to-do.
pub const APPROVE: &str = "approve";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Approval,
    Clarify,
}

/// What a to-do's once_key names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Key {
    pub kind: Kind,
    pub conversation: Uuid,
    pub content_version: String,
}

/// A question whose wait ran out, as the person's to-do shows it.
pub struct Todo {
    what: String,
    options: Vec<String>,
    /// The Clarify's `recommend`, or "" for none.
    recommend: String,
    key: Key,
}

/// The SHA-256 hex of a call's name and arguments in canonical JSON: the content an approval is given for.
pub fn content_version(name: &str, arguments: &Value) -> String {
    Sha256::digest(canonical(&json!({"name": name, "args": arguments})))
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The start of the once_key of every to-do of the conversation.
pub fn prefix(conversation: Uuid) -> String {
    format!("question:{conversation}:")
}

impl Kind {
    fn as_str(self) -> &'static str {
        match self {
            Kind::Approval => "approval",
            Kind::Clarify => "clarify",
        }
    }
}

impl Key {
    /// The key of a to-do a question became; None for any other once_key.
    pub fn parse(once_key: &str) -> Option<Self> {
        let rest = once_key.strip_prefix("question:")?;
        let (conversation, rest) = rest.split_once(':')?;
        let (kind, content_version) = rest.split_once(':')?;
        let kind = match kind {
            "approval" => Kind::Approval,
            "clarify" => Kind::Clarify,
            _ => return None,
        };
        Some(Self {
            kind,
            conversation: conversation.parse().ok()?,
            content_version: content_version.to_owned(),
        })
    }

    fn once_key(&self) -> String {
        format!(
            "{}{}:{}",
            prefix(self.conversation),
            self.kind.as_str(),
            self.content_version
        )
    }
}

impl Todo {
    /// The to-do of a call's question: a Clarify's question, choices and recommendation, or an approval's summary
    /// masked as its approval.request shows it, with the options approve and reject.
    pub fn new(conversation: Uuid, name: &str, arguments: &Value, question: &Question) -> Self {
        let (kind, what, options, recommend) = match question {
            Question::Approval { summary, .. } => (
                Kind::Approval,
                redact::file_content(summary, true),
                vec![APPROVE.to_owned(), "reject".to_owned()],
                String::new(),
            ),
            Question::Clarify {
                question,
                choices,
                recommend,
            } => (
                Kind::Clarify,
                question.clone(),
                choices.clone(),
                recommend.clone().unwrap_or_default(),
            ),
        };
        Self {
            what,
            options,
            recommend,
            key: Key {
                kind,
                conversation,
                content_version: content_version(name, arguments),
            },
        }
    }

    /// Opens the to-do on the person, kept by `keeper`, with its card in the conversation that asked; an open one with
    /// the same key stays as it is, with the card it has.
    pub async fn open(
        &self,
        transaction: &Transaction<'_>,
        keeper: &AgentId,
    ) -> Result<(), StoreError> {
        let once_key = self.key.once_key();
        let new = NewTodo {
            goal: None,
            task: None,
            what: &self.what,
            why: "",
            recommend: &self.recommend,
            material: "",
            awaited: None,
            once_key: Some(&once_key),
            options: &self.options,
            due: None,
        };
        if let Some(todo) = work::todo_open(transaction, keeper, new).await? {
            point::card(transaction, self.key.conversation, todo.0).await?;
        }
        Ok(())
    }
}
