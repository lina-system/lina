//! Question and approval card keys (`question:<conv>:<kind>:<version>[:<secret>]`, `decision:<id>`) and pure card data.

use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::Question;

pub const APPROVE: &str = "approve";
pub const REJECT: &str = "reject";
pub const KEEP: &str = "keep";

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

/// Whose answer a card takes. The serve gate says which devices that admits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnswerGate {
    Anyone,
    Approval,
    Connection,
    Spending,
    /// Whether a stopped goal goes on.
    Resume,
    /// A question that names an act. It gates only its reopening: every device answers it.
    Act,
}

impl AnswerGate {
    /// `is_approval` is the store's own rule for what only an approval's options end; `approval` is what the card holds.
    pub fn of(spending: bool, resume: bool, is_approval: bool, approval: Option<&Value>) -> Self {
        if spending {
            Self::Spending
        } else if resume {
            Self::Resume
        } else if approval.is_some_and(|a| a["code"] == "mcp_connect") {
            Self::Connection
        } else if is_approval {
            Self::Approval
        } else {
            Self::Anyone
        }
    }
}

pub struct Todo {
    what: String,
    why: String,
    options: Vec<String>,
    recommend: String,
    judgement: bool,
    approval: Option<Value>,
    /// The question asks whether to do one act (lina#610).
    act: bool,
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
        if value.is_empty() {
            return None;
        }
        Some(Self {
            value: Some(value.to_owned()),
            ..Self::declined(once_key)?
        })
    }

    pub fn long_enough(&self) -> bool {
        self.value
            .as_ref()
            .is_none_or(|v| v.chars().count() >= crate::permissions::secrets::SHORTEST)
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
}

pub fn content_version(name: &str, arguments: &Value) -> String {
    let body = sorted(&json!({"name": name, "args": arguments})).to_string();
    base16ct::lower::encode_string(&Sha256::digest(body))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApprovalBinding {
    pub action: String,
    pub target: String,
    pub revision: String,
    pub decision_id: Option<i64>,
}

pub fn approval_action(code: Option<&str>, data: Option<&Value>, fallback: &str) -> String {
    data.and_then(|d| d.get("action"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .or(code)
        .unwrap_or(fallback)
        .to_owned()
}

pub fn approval_binding(
    approval: Option<&Value>,
    once_key: Option<&str>,
) -> Option<ApprovalBinding> {
    let approval = approval?;
    let target = approval["target"].as_str()?.to_owned();
    let code = approval["code"].as_str();
    let data = approval.get("data");
    let action = approval["action"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| approval_action(code, data, &target));
    let key_revision = once_key.and_then(|k| match Key::parse(k) {
        Some(Key::Question {
            content_version, ..
        }) => Some(content_version),
        _ => None,
    });
    let revision = approval["revision"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            data.and_then(|d| d["digest"].as_str())
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        })
        .or(key_revision)
        .unwrap_or_default();
    let decision_id = approval
        .pointer("/decision/id")
        .and_then(Value::as_i64)
        .or_else(|| approval.get("decision").and_then(Value::as_i64));
    Some(ApprovalBinding {
        action,
        target,
        revision,
        decision_id,
    })
}

/// Whether a to-do asks for an approval, which only its own approve or reject ends.
pub(crate) fn is_approval(approval: Option<&Value>, once_key: Option<&str>) -> bool {
    approval.is_some()
        || once_key.is_some_and(|key| {
            key.starts_with("outward:")
                || matches!(
                    Key::parse(key),
                    Some(Key::Question {
                        kind: Kind::Approval,
                        ..
                    })
                )
        })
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

    pub fn once_key(&self) -> String {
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
        let revision = content_version(name, arguments);
        let approval = asked.target.map(|target| {
            let action = approval_action(asked.code, asked.data.as_ref(), name);
            let mut a = json!({
                "action": action,
                "target": target,
                "revision": revision,
            });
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
            why: asked.why,
            options: asked.options,
            recommend: asked.recommend.unwrap_or_default(),
            judgement: asked.judgement,
            approval,
            act: asked.act.is_some(),
            key: Key::Question {
                kind: asked.kind,
                conversation,
                content_version: revision,
                secret: asked.secret,
            },
        }
    }

    pub fn with_decision(mut self, decision: Option<Value>) -> Self {
        if let (Some(approval), Some(decision)) = (&mut self.approval, decision) {
            approval["decision"] = decision;
        }
        self
    }

    pub fn conversation(&self) -> Option<Uuid> {
        match &self.key {
            Key::Question { conversation, .. } => Some(*conversation),
            Key::Decision { .. } => None,
        }
    }

    pub fn key(&self) -> &Key {
        &self.key
    }

    pub fn what(&self) -> &str {
        &self.what
    }

    pub fn why(&self) -> &str {
        &self.why
    }

    pub fn options(&self) -> &[String] {
        &self.options
    }

    pub fn recommend(&self) -> &str {
        &self.recommend
    }

    pub fn judgement(&self) -> bool {
        self.judgement
    }

    pub fn approval(&self) -> Option<&Value> {
        self.approval.as_ref()
    }

    /// One clarification card at a time in a conversation (lina#112); a secret card is not one.
    pub fn asking_question(&self) -> bool {
        matches!(
            &self.key,
            Key::Question {
                kind: Kind::Clarify,
                secret: None,
                ..
            }
        )
    }

    pub fn is_secret(&self) -> bool {
        matches!(
            &self.key,
            Key::Question {
                secret: Some(_),
                ..
            }
        )
    }

    /// A question at the gate is always asked: a judgement, a question about an act (its grant needs a fresh yes),
    /// and a secret.
    pub fn can_reuse_answer(&self) -> bool {
        self.asking_question() && !self.judgement && self.approval.is_none() && !self.act
    }
}

pub(crate) fn clarification(key: &str) -> bool {
    matches!(
        Key::parse(key),
        Some(Key::Question {
            kind: Kind::Clarify,
            secret: None,
            ..
        })
    )
}

pub(crate) fn sorted(value: &Value) -> Value {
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
