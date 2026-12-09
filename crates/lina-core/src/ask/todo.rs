//! A question whose wait ran out becomes the person's to-do: a to-do of the work record with no goal and no task, kept
//! by the agent whose turn asked. Its once_key, `question:<conversation>:<approval|clarify>:<content version>`, ties
//! a later answer back to the conversation and the call that asked, so the same call left unanswered twice in one
//! conversation is one open to-do, with one card in that conversation. A goal's end uses the same parse for a
//! decision it opens after the fact: `decision:<decision_id>`. A secret question's key ends in `:<variable>`, the
//! variable of the conversation's shell its answer sets, so the answer to its to-do is not stored.

use std::time::SystemTime;

use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::{Asked, Question};
use crate::point;
use crate::shells::Shells;
use crate::store::{AgentId, StoreError, Transaction};
use crate::work::{self, EndedBy, NewTodo, OpenedBy};

/// The option that approves an approval's to-do.
pub const APPROVE: &str = "approve";
/// The option that refuses an approval's to-do.
pub const REJECT: &str = "reject";
/// The option that leaves a decision a goal's end opened as it stands. It ends the to-do and starts no turn.
pub const KEEP: &str = "keep";
/// The option that asks the agent to change a decision a goal's end opened.
pub const CHANGE: &str = "change";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Approval,
    Clarify,
}

/// What a to-do's once_key names: the question that became it, or the decision a goal's end opened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Key {
    Question {
        kind: Kind,
        conversation: Uuid,
        content_version: String,
        /// The variable a secret answer sets; None for every other question.
        secret: Option<String>,
    },
    /// `decision_id` of a tier-3 decision the goal's agent made.
    Decision { id: i64 },
}

/// A question whose wait ran out, as the person's to-do shows it.
pub struct Todo {
    what: String,
    options: Vec<String>,
    /// The Clarify's `recommend`, or "" for none.
    recommend: String,
    judgement: bool,
    /// What an approval asks the person's yes for, as the card shows it: its target, masked, its code and its data.
    approval: Option<Value>,
    key: Key,
}

/// The variable a secret answer to the to-do of this once_key sets; None for any other to-do, whose answer is stored.
pub fn secret(once_key: &str) -> Option<String> {
    match Key::parse(once_key)? {
        Key::Question { secret, .. } => secret,
        Key::Decision { .. } => None,
    }
}

/// What the person's answer to the to-do of this once_key sets in the conversation's shell, on the item or typed to
/// the conversation: a value, or that they chose an option and gave none. None for a to-do whose question is not
/// secret, and for words that are empty.
pub struct Setting {
    pub conversation: Uuid,
    pub variable: String,
    pub value: Option<String>,
}

impl Setting {
    /// The person's words.
    pub fn of(once_key: &str, words: &str) -> Option<Self> {
        let value = words.trim();
        if value.is_empty() {
            return None;
        }
        Self::declined(once_key).map(|declined| Self {
            value: Some(value.to_owned()),
            ..declined
        })
    }

    /// Whether a value it sets is long enough to mask ([`crate::work::secrets::SHORTEST`]); a declined one sets none.
    pub fn long_enough(&self) -> bool {
        self.value
            .as_ref()
            .is_none_or(|value| value.chars().count() >= crate::work::secrets::SHORTEST)
    }

    /// An option the person chose, which gives no value.
    pub fn declined(once_key: &str) -> Option<Self> {
        let Key::Question {
            conversation,
            secret: Some(variable),
            ..
        } = Key::parse(once_key)?
        else {
            return None;
        };
        Some(Self {
            conversation,
            variable,
            value: None,
        })
    }

    /// Sets the variable, or notes that it was declined, once the to-do's end is committed.
    pub fn set(self, shells: &Shells) {
        match &self.value {
            Some(value) => shells.set(self.conversation, &self.variable, value),
            None => shells.decline(self.conversation, &self.variable),
        }
    }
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
    /// The key of a to-do a question became, or of a decision a goal's end opened. None for any other once_key.
    pub fn parse(once_key: &str) -> Option<Self> {
        if let Some(suffix) = once_key.strip_prefix("decision:") {
            return decision_id(suffix).map(|id| Self::Decision { id });
        }
        let rest = once_key.strip_prefix("question:")?;
        let (conversation, rest) = rest.split_once(':')?;
        let (kind, rest) = rest.split_once(':')?;
        // A content version is hex, so the first colon after it starts the variable, which may hold more.
        let (content_version, secret) = match rest.split_once(':') {
            Some((content_version, variable)) => (content_version, Some(variable.to_owned())),
            None => (rest, None),
        };
        let kind = match kind {
            "approval" => Kind::Approval,
            "clarify" => Kind::Clarify,
            _ => return None,
        };
        Some(Self::Question {
            kind,
            conversation: conversation.parse().ok()?,
            content_version: content_version.to_owned(),
            secret,
        })
    }

    fn once_key(&self) -> String {
        match self {
            Self::Question {
                kind,
                conversation,
                content_version,
                secret,
            } => {
                let key = format!(
                    "{}{}:{content_version}",
                    prefix(*conversation),
                    kind.as_str()
                );
                match secret {
                    Some(variable) => format!("{key}:{variable}"),
                    None => key,
                }
            }
            Self::Decision { id } => format!("decision:{id}"),
        }
    }
}

/// The canonical decimal of a decision id: digits only, no sign and no leading zero.
fn decision_id(suffix: &str) -> Option<i64> {
    if suffix.is_empty() || !suffix.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    if suffix.len() > 1 && suffix.starts_with('0') {
        return None;
    }
    suffix.parse().ok()
}

impl Todo {
    /// The to-do of a call's question: a Clarify's question, choices, recommendation and judgement mark, or an
    /// approval's summary, masked, with the options approve and reject.
    pub fn new(conversation: Uuid, name: &str, arguments: &Value, question: &Question) -> Self {
        let Asked {
            kind,
            what,
            options,
            recommend,
            judgement,
            target,
            code,
            data,
            secret,
        } = question.asked();
        let approval = target.map(|target| {
            let mut approval = json!({"target": target});
            if let Some(code) = code {
                approval["code"] = json!(code);
            }
            if let Some(data) = data {
                approval["data"] = data;
            }
            approval
        });
        Self {
            what,
            options,
            recommend: recommend.unwrap_or_default(),
            judgement,
            approval,
            key: Key::Question {
                kind,
                conversation,
                content_version: content_version(name, arguments),
                secret,
            },
        }
    }

    /// Opens the to-do on the person, kept by `keeper`, with its card in the conversation that asked, in the place of
    /// the turn `asked_in`; an open one with the same key stays as it is, with the card it has.
    pub async fn open(
        &self,
        transaction: &Transaction<'_>,
        keeper: &AgentId,
        asked_in: Uuid,
    ) -> Result<(), StoreError> {
        let once_key = self.key.once_key();
        let new = NewTodo {
            goal: None,
            task: None,
            what: &self.what,
            why: "",
            recommend: &self.recommend,
            material: "",
            once_key: Some(&once_key),
            options: &self.options,
            due: None,
            judgement: self.judgement,
            held: false,
            opened_by: OpenedBy::Agent,
        };
        let Key::Question { conversation, .. } = &self.key else {
            return Ok(());
        };
        if let Some(todo) = work::todo_open(transaction, keeper, new).await? {
            if let Some(approval) = &self.approval {
                work::todo_approval(transaction, todo, approval).await?;
            }
            point::card_asked_in(transaction, *conversation, todo.0, asked_in).await?;
        }
        Ok(())
    }
}

/// The calls of the conversation that asked this question while its to-do, made at `$4`, was open
/// (crate::host). `$3` is NULL for a secret answer, which is not stored.
const ANSWERED: &str = "UPDATE memory.tool_calls SET answer = $3, answered_at = now()
    WHERE conversation_id = $1 AND question ->> 'version' = $2 AND asked_at >= $4 AND answered_at IS NULL";

/// Keeps that the person answered on the calls the to-do of this once_key stands for, with their answer unless the
/// question is secret, for the history; nothing for the to-do of anything else. The transaction is the keeper's.
pub async fn answered(
    transaction: &Transaction<'_>,
    once_key: &str,
    made: SystemTime,
    answer: &str,
) -> Result<(), StoreError> {
    if let Some(Key::Question {
        conversation,
        content_version,
        secret,
        ..
    }) = Key::parse(once_key)
    {
        let answer = secret.is_none().then_some(answer);
        transaction
            .execute(ANSWERED, &[&conversation, &content_version, &answer, &made])
            .await?;
    }
    Ok(())
}

/// The questions the turn's calls asked that the person has not answered.
const ASKED_IN: &str =
    "SELECT DISTINCT conversation_id, question ->> 'kind', question ->> 'version'
    FROM memory.tool_calls WHERE turn_id = $1 AND question IS NOT NULL AND answered_at IS NULL";

/// Ends, as the core's and with no answer, each open to-do a call of the turn asked for: the person stopped the turn,
/// so its cards no longer wait, and a later answer on one is refused before it starts a turn or gives a grant
/// (crate::serve::items). The transaction is the keeper's.
pub async fn withdraw(transaction: &Transaction<'_>, turn: Uuid) -> Result<(), StoreError> {
    for asked in transaction.query(ASKED_IN, &[&turn]).await? {
        let (kind, version): (&str, &str) = (asked.get(1), asked.get(2));
        let once_key = format!("{}{kind}:{version}", prefix(asked.get(0)));
        for todo in work::todos_raised(transaction, &once_key).await? {
            work::todo_close(transaction, todo, None, EndedBy::Core, None).await?;
        }
    }
    Ok(())
}

/// What the calls of the stopped turns just before the turn `$1` in its conversation asked, with no answer of the
/// person's: every interrupted turn since the last one that ended another way.
const WITHDRAWN: &str = "SELECT calls.question ->> 'what'
    FROM memory.turns AS mine
        JOIN memory.turns AS stopped ON stopped.conversation_id = mine.conversation_id
            AND stopped.seq < mine.seq AND stopped.state = 'interrupted'
        JOIN memory.tool_calls AS calls ON calls.turn_id = stopped.turn_id
    WHERE mine.turn_id = $1 AND calls.question IS NOT NULL AND calls.answered_at IS NULL
        AND NOT EXISTS (SELECT FROM memory.turns AS later
            WHERE later.conversation_id = mine.conversation_id AND later.seq > stopped.seq
                AND later.seq < mine.seq AND later.state <> 'interrupted')
    ORDER BY stopped.seq, calls.asked_at, calls.call_id";

/// What the turn tells the model of the questions a stop withdrew ([`withdraw`]) since the conversation's last turn
/// that was not stopped, or None when there is none. The result each of those calls got says a card asks the person
/// and their answer comes as a new message, and after the stop no answer comes.
pub async fn withdrawn(
    transaction: &Transaction<'_>,
    turn: Uuid,
) -> Result<Option<String>, StoreError> {
    let asked = transaction.query(WITHDRAWN, &[&turn]).await?;
    if asked.is_empty() {
        return Ok(None);
    }
    let mut note = "The person stopped the turn while these questions were open, so they are withdrawn, no answer \
                    to them will come, and their calls did not run. Do not ask them again unless the person brings \
                    them up:"
        .to_owned();
    for row in &asked {
        note.push_str("\n- ");
        note.push_str(row.get(0));
    }
    Ok(Some(note))
}

/// The JSON text of a value with every object's keys sorted, so two arguments that differ only in key order are one.
fn canonical(value: &Value) -> String {
    sorted(value).to_string()
}

fn sorted(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            Value::Object(
                keys.into_iter()
                    .map(|key| (key.clone(), sorted(&map[key])))
                    .collect(),
            )
        }
        Value::Array(items) => Value::Array(items.iter().map(sorted).collect()),
        other => other.clone(),
    }
}
