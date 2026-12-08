//! Questions to the person: a call that needs approval or an answer does not wait. The question becomes the person's
//! to-do (todo), and an approval given there is a stored grant (grant) that lets the call through in a later turn.

pub mod grant;
pub mod todo;

use serde::Serialize;
use serde_json::Value;

use crate::redact;

/// The question a call puts to the person before it runs.
pub enum Question {
    /// May the call run? The answer is bound to the call's name and arguments.
    Approval {
        target: String,
        summary: String,
        code: Option<&'static str>,
        /// Named values the app lays out beside the agent that asks, for a code whose card the app words.
        data: Option<Value>,
    },
    /// A question in words with the choices offered; no choices for a free-form answer. `recommend` is one of
    /// `choices` when the call names one. A `secret` answer is never stored: the history shows only that it came.
    Clarify {
        question: String,
        choices: Vec<String>,
        recommend: Option<String>,
        /// A decision on the person's ground: the to-do an unanswered question becomes is a judgement.
        judgement: bool,
        secret: bool,
    },
}

/// What the person is asked, as their to-do and the history show it.
#[derive(Debug, Serialize)]
pub struct Asked {
    pub kind: todo::Kind,
    /// A clarify question's words, or an approval's summary masked as its approval.request shows it.
    pub what: String,
    /// A clarify question's choices, or approve and reject for an approval.
    pub options: Vec<String>,
    pub recommend: Option<String>,
    pub judgement: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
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
                what: redact::file_content(summary, true),
                options: vec![todo::APPROVE.to_owned(), todo::REJECT.to_owned()],
                recommend: None,
                judgement: true,
                target: Some(redact::file_content(target, true)),
                code: *code,
                data: data.clone(),
            },
            Question::Clarify {
                question,
                choices,
                recommend,
                judgement,
                ..
            } => Asked {
                kind: todo::Kind::Clarify,
                what: question.clone(),
                options: choices.clone(),
                recommend: recommend.clone(),
                judgement: *judgement,
                target: None,
                code: None,
                data: None,
            },
        }
    }
}
