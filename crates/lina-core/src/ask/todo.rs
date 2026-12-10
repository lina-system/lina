//! To-dos opened from unanswered questions (`question:<conv>:<kind>:<version>[:<secret>]`) and tier-3 decisions.

use std::time::SystemTime;

use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::Question;
use crate::point;
use crate::shells::Shells;
use crate::store::{AgentId, StoreError, Transaction};
use crate::work::{self, EndedBy, NewTodo, OpenedBy};

pub const APPROVE: &str = "approve";
pub const REJECT: &str = "reject";
pub const KEEP: &str = "keep";
pub const CHANGE: &str = "change";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Approval,
    Clarify,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Key {
    Question {
        kind: Kind,
        conversation: Uuid,
        content_version: String,
        secret: Option<String>,
    },
    Decision {
        id: i64,
    },
}

pub struct Todo {
    what: String,
    options: Vec<String>,
    recommend: String,
    judgement: bool,
    approval: Option<Value>,
    key: Key,
}

pub fn secret(once_key: &str) -> Option<String> {
    match Key::parse(once_key)? {
        Key::Question { secret, .. } => secret,
        Key::Decision { .. } => None,
    }
}

pub struct Setting {
    pub conversation: Uuid,
    pub variable: String,
    pub value: Option<String>,
}

impl Setting {
    pub fn of(once_key: &str, words: &str) -> Option<Self> {
        let value = words.trim();
        (!value.is_empty())
            .then(|| {
                Self::declined(once_key).map(|d| Self {
                    value: Some(value.to_owned()),
                    ..d
                })
            })
            .flatten()
    }

    pub fn long_enough(&self) -> bool {
        self.value
            .as_ref()
            .is_none_or(|v| v.chars().count() >= crate::work::secrets::SHORTEST)
    }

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

    pub fn set(self, shells: &Shells) {
        match &self.value {
            Some(value) => shells.set(self.conversation, &self.variable, value),
            None => shells.decline(self.conversation, &self.variable),
        }
    }
}

pub fn content_version(name: &str, arguments: &Value) -> String {
    let body = sorted(&json!({"name": name, "args": arguments})).to_string();
    format!("{:x}", Sha256::digest(body))
}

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
    pub fn parse(once_key: &str) -> Option<Self> {
        if let Some(suffix) = once_key.strip_prefix("decision:") {
            return decision_id(suffix).map(|id| Self::Decision { id });
        }
        let rest = once_key.strip_prefix("question:")?;
        let (conversation, rest) = rest.split_once(':')?;
        let (kind, rest) = rest.split_once(':')?;
        // Content version is hex, so the first colon after it starts the variable (which may itself contain colons).
        let (content_version, secret) = match rest.split_once(':') {
            Some((cv, var)) => (cv, Some(var.to_owned())),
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
                secret
                    .as_ref()
                    .map_or(key.clone(), |var| format!("{key}:{var}"))
            }
            Self::Decision { id } => format!("decision:{id}"),
        }
    }
}

fn decision_id(s: &str) -> Option<i64> {
    (!s.is_empty()
        && s.bytes().all(|b| b.is_ascii_digit())
        && (s.len() == 1 || !s.starts_with('0')))
    .then(|| s.parse().ok())
    .flatten()
}

impl Todo {
    pub fn new(conversation: Uuid, name: &str, arguments: &Value, question: &Question) -> Self {
        let asked = question.asked();
        let approval = asked.target.map(|target| {
            let mut a = json!({"target": target});
            if let Some(c) = asked.code {
                a["code"] = json!(c);
            }
            if let Some(d) = asked.data {
                a["data"] = d;
            }
            a
        });
        Self {
            what: asked.what,
            options: asked.options,
            recommend: asked.recommend.unwrap_or_default(),
            judgement: asked.judgement,
            approval,
            key: Key::Question {
                kind: asked.kind,
                conversation,
                content_version: content_version(name, arguments),
                secret: asked.secret,
            },
        }
    }

    pub async fn open(
        &self,
        transaction: &Transaction<'_>,
        keeper: &AgentId,
        asked_in: Uuid,
    ) -> Result<(), StoreError> {
        let Key::Question { conversation, .. } = &self.key else {
            return Ok(());
        };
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
        if let Some(todo) = work::todo_open(transaction, keeper, new).await? {
            if let Some(approval) = &self.approval {
                work::todo_approval(transaction, todo, approval).await?;
            }
            point::card_asked_in(transaction, *conversation, todo.0, asked_in).await?;
        }
        Ok(())
    }
}

/// `$3` is NULL for a secret answer, which is never stored.
const ANSWERED: &str = "UPDATE memory.tool_calls SET answer = $3, answered_at = now()
    WHERE conversation_id = $1 AND question ->> 'version' = $2 AND asked_at >= $4 AND answered_at IS NULL";
const ASKED_IN: &str =
    "SELECT DISTINCT conversation_id, question ->> 'kind', question ->> 'version'
    FROM memory.tool_calls WHERE turn_id = $1 AND question IS NOT NULL AND answered_at IS NULL";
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

/// Closes open to-dos from an interrupted turn so later answers cannot fire or grant.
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

fn sorted(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            Value::Object(
                keys.into_iter()
                    .map(|k| (k.clone(), sorted(&map[k])))
                    .collect(),
            )
        }
        Value::Array(items) => Value::Array(items.iter().map(sorted).collect()),
        other => other.clone(),
    }
}
