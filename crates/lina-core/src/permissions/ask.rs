//! Questions to the person: unanswered calls become to-dos, and approvals store grants.

pub mod grant;
pub mod todo;

use serde::Serialize;
use serde_json::Value;

use crate::permissions::redact;

pub enum Question {
    Approval {
        target: String,
        summary: String,
        code: Option<&'static str>,
        data: Option<Value>,
    },
    Clarify {
        question: String,
        choices: Vec<String>,
        recommend: Option<String>,
        judgement: bool,
        /// Shell variable set by a secret answer (secret answers are never stored).
        secret: Option<String>,
    },
}

#[derive(Debug, Serialize)]
pub struct Asked {
    pub kind: todo::Kind,
    pub what: String,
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
                options: vec![todo::APPROVE.to_owned(), todo::REJECT.to_owned()],
                recommend: None,
                judgement: true,
                target: Some(redact::card(target, &[])),
                code: *code,
                data: data.clone(),
                secret: None,
            },
            Question::Clarify {
                question,
                choices,
                recommend,
                judgement,
                secret,
            } => Asked {
                kind: todo::Kind::Clarify,
                what: question.clone(),
                options: choices.clone(),
                recommend: recommend.clone(),
                judgement: *judgement,
                target: None,
                code: None,
                data: None,
                secret: secret.clone(),
            },
        }
    }
}
