//! Questions to the person: unanswered calls become to-dos, and approvals store grants.

pub mod grant;
pub mod todo;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::permissions::floor::Code;
use crate::permissions::redact;

pub enum Question {
    Approval {
        target: String,
        summary: String,
        code: Code,
        data: Option<Value>,
    },
    Clarify {
        question: String,
        choices: Vec<String>,
        recommend: Option<String>,
        judgement: bool,
        /// The reason shown on the card, kept as its to-do's `why`; empty when none is given.
        reason: String,
        /// Shell variable set by a secret answer (secret answers are never stored).
        secret: Option<String>,
        /// The act the question asks about, which the choice `yes` grants (lina#610).
        act: Option<Act>,
    },
}

/// An act a question names: a terminal command, or a tool call with its target. A yes to the question grants the
/// act once in its conversation, as an approval card's yes does, unless the act is on the approval floor
/// (crate::permissions::floor), which asks right before it runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Act {
    /// The grant's key in `permissions.call_grants` (crate::permissions::ask::grant).
    pub key: String,
    /// The command, or the tool and its target, as the person read it.
    pub what: String,
    /// The choice that approves it.
    pub yes: String,
}

impl Act {
    pub fn new(tool: &str, target: &str, yes: String) -> Self {
        let (key, what) = act_key(tool, target);
        Self { key, what, yes }
    }

    /// Whether an answer, tapped or typed, is the choice that approves the act.
    pub fn approves(&self, answer: &str) -> bool {
        answer.trim().eq_ignore_ascii_case(self.yes.trim())
    }
}

/// The grant key and the shown text of the act `tool` on `target`; a command is the act `bash` on its text.
pub fn act_key(tool: &str, target: &str) -> (String, String) {
    let target = target.trim();
    let digest = Sha256::digest(format!("{tool}\0{target}"));
    let what = if tool == "bash" || target.is_empty() {
        target.to_owned()
    } else {
        format!("{tool} {target}")
    };
    let what = if what.is_empty() {
        tool.to_owned()
    } else {
        what
    };
    (
        format!("act:{}", base16ct::lower::encode_string(&digest)),
        what,
    )
}

#[derive(Debug, Serialize)]
pub struct Asked {
    pub kind: todo::Kind,
    pub what: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub why: String,
    pub options: Vec<String>,
    pub recommend: Option<String>,
    pub judgement: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub secret: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub act: Option<Act>,
}

impl Question {
    pub fn asked(&self) -> Asked {
        match self {
            Question::Approval {
                summary,
                target,
                code,
                data,
            } => Asked {
                kind: todo::Kind::Approval,
                what: redact::card(summary, &[]),
                why: String::new(),
                options: vec![todo::APPROVE.to_owned(), todo::REJECT.to_owned()],
                recommend: None,
                judgement: true,
                target: Some(redact::card(target, &[])),
                code: Some(code.as_str()),
                data: data.clone(),
                secret: None,
                act: None,
            },
            Question::Clarify {
                question,
                choices,
                recommend,
                judgement,
                reason,
                secret,
                act,
            } => Asked {
                kind: todo::Kind::Clarify,
                what: question.clone(),
                why: reason.clone(),
                options: choices.clone(),
                recommend: recommend.clone(),
                judgement: *judgement,
                target: None,
                code: None,
                data: None,
                secret: secret.clone(),
                act: act.clone(),
            },
        }
    }
}
