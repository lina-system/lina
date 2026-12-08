//! Questions to the person through the app: a call that needs approval or an answer asks before it runs and waits
//! until the app answers on the routes of crate::serve::questions, the person writes to the conversation
//! (crate::serve::talk), the wait is dropped, or the question limit runs out, when the question becomes the person's
//! to-do (todo). The pending questions of the whole core live in memory, in asked order.

pub mod grant;
pub mod todo;

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::Value;
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::oneshot;
use uuid::Uuid;

use crate::frames::Frame;
use crate::redact;
use crate::talk::{Turn, send};

const WITHDRAWN: &str =
    "only its own wait withdraws a question, and an answer is sent as its question is taken";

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
    /// `choices` when the call names one.
    Clarify {
        question: String,
        choices: Vec<String>,
        recommend: Option<String>,
        /// A decision on the person's ground: the to-do an unanswered question becomes is a judgement.
        judgement: bool,
        /// The variable of the conversation's shell a secret answer sets. A secret answer is never stored, on the call
        /// or on the to-do the question becomes: the history shows only that it came, by whom and when.
        secret: Option<String>,
    },
}

pub(crate) struct ApprovalAsk<'a> {
    pub target: &'a str,
    pub summary: &'a str,
    pub code: Option<&'static str>,
    pub data: Option<&'a Value>,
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
    /// The variable a secret answer sets, kept with the question so its to-do's answer is not stored either.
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
                what: redact::file_content(summary, true),
                options: vec![todo::APPROVE.to_owned(), todo::REJECT.to_owned()],
                recommend: None,
                judgement: true,
                target: Some(redact::file_content(target, true)),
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

/// What the app is shown of a pending approval: the data of its approval.request frame and its item in the list.
#[derive(Clone, Serialize)]
pub struct Approval {
    agent: String,
    request_id: String,
    target: String,
    action_summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    code: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    data: Option<Box<Value>>,
    content_version: String,
    expires_at: f64,
    state: &'static str,
}

impl Approval {
    pub(crate) fn seen(&self) -> String {
        format!("{}\n{}", self.target, self.action_summary)
    }

    pub(crate) fn request_id(&self) -> &str {
        &self.request_id
    }

    pub(crate) fn content_version(&self) -> &str {
        &self.content_version
    }
}

/// The person's answer to an approval.
pub enum Verdict {
    Approved,
    Rejected,
    /// They wrote to the conversation instead; the call does not run, and the model reads their words.
    Said(String),
}

/// Why a decision on an approval was not taken.
pub enum Undecided {
    /// No approval with this id is pending.
    NotPending,
    /// The pending request is not the content the decision names.
    Changed,
}

/// A pending question with its conversation and the sender of its answer.
enum Waiting {
    Approval {
        shown: Approval,
        run_id: String,
        conversation: Uuid,
        answer: oneshot::Sender<Verdict>,
    },
    Clarify {
        conversation: Uuid,
        answer: oneshot::Sender<String>,
    },
}

/// The pending questions of the whole core by request id, in asked order. The locks are never held across an await.
pub struct Questions {
    pending: Mutex<Vec<(String, Waiting)>>,
    /// The longest a question waits for its answer.
    limit: Duration,
    /// Each approval the person gave on its to-do, by conversation and content version, with the summary they approved,
    /// until the call it was asked for starts.
    granted: Mutex<HashMap<(Uuid, String), String>>,
}

/// Withdraws its question when its wait ends or is dropped, so a stopped turn leaves nothing listed and a late answer
/// finds nothing.
struct Withdraw<'a> {
    questions: &'a Questions,
    request_id: String,
}

impl Drop for Withdraw<'_> {
    fn drop(&mut self) {
        self.questions
            .pending()
            .retain(|(id, _)| *id != self.request_id);
    }
}

impl Questions {
    pub fn new(limit: Duration) -> Self {
        Self {
            pending: Mutex::default(),
            limit,
            granted: Mutex::default(),
        }
    }

    /// Asks the person whether the call may run and waits for their answer; None when the limit ran out first. A call
    /// the person approved on its to-do is approved without asking again while its summary is the one they saw: a
    /// summary may say what the call finds, as a write says create or overwrite.
    pub async fn approval(
        &self,
        turn: &Turn,
        name: &str,
        arguments: &Value,
        ask: ApprovalAsk<'_>,
        frames: &UnboundedSender<Frame>,
    ) -> Option<Verdict> {
        if self.granted(turn.conversation, name, arguments, ask.summary) {
            return Some(Verdict::Approved);
        }
        let content_version = todo::content_version(name, arguments);
        let action_summary = redact::file_content(ask.summary, true);
        let shown = Approval {
            agent: turn.agent.as_str().to_owned(),
            request_id: Uuid::new_v4().simple().to_string(),
            target: redact::file_content(ask.target, true),
            action_summary,
            code: ask.code,
            data: ask.data.cloned().map(Box::new),
            content_version,
            expires_at: self.expiry(),
            state: "pending",
        };
        let (answer, answered) = oneshot::channel();
        let _withdraw = self.ask(
            shown.request_id.clone(),
            Waiting::Approval {
                shown: shown.clone(),
                run_id: turn.id.to_string(),
                conversation: turn.conversation,
                answer,
            },
        );
        send(frames, Frame::ApprovalRequest(shown));
        self.wait(answered).await
    }

    /// Asks the person a question and waits for their answer; None when the limit ran out first.
    pub async fn clarify(
        &self,
        conversation: Uuid,
        question: String,
        choices: Vec<String>,
        recommend: Option<String>,
        frames: &UnboundedSender<Frame>,
    ) -> Option<String> {
        let request_id = Uuid::new_v4().simple().to_string();
        let (answer, answered) = oneshot::channel();
        let _withdraw = self.ask(
            request_id.clone(),
            Waiting::Clarify {
                conversation,
                answer,
            },
        );
        send(
            frames,
            Frame::ClarifyRequest {
                request_id,
                question,
                choices,
                recommend,
            },
        );
        self.wait(answered).await
    }

    /// Whether the person approved this call on its to-do, while its summary is the one they saw, so it runs without
    /// asking. Not used up here: the round may still skip the call.
    pub fn granted(
        &self,
        conversation: Uuid,
        name: &str,
        arguments: &Value,
        summary: &str,
    ) -> bool {
        self.grants()
            .get(&(conversation, todo::content_version(name, arguments)))
            .is_some_and(|seen| *seen == redact::file_content(summary, true))
    }

    /// Lets the call of the conversation with this content version run once without asking: the person approved it on
    /// its to-do, which showed `summary`. This process's memory, as the questions; after a restart the call asks again.
    pub fn grant(&self, conversation: Uuid, content_version: String, summary: String) {
        self.grants()
            .insert((conversation, content_version), summary);
    }

    /// Uses up the approval given on the to-do of this call, as the call starts. A call its round skipped keeps it,
    /// so its repeat still runs without asking.
    pub fn spend(&self, conversation: Uuid, name: &str, arguments: &Value) {
        let mut granted = self.grants();
        if !granted.is_empty() {
            granted.remove(&(conversation, todo::content_version(name, arguments)));
        }
    }

    /// The pending approvals as the app is shown them, in asked order.
    pub fn approvals(&self) -> Vec<Approval> {
        self.pending()
            .iter()
            .filter_map(|(_, waiting)| match waiting {
                Waiting::Approval { shown, .. } => Some(shown.clone()),
                Waiting::Clarify { .. } => None,
            })
            .collect()
    }

    /// Answers a pending approval when the decision was made on the request as it stands, and returns the run id of
    /// its turn.
    pub fn decide(
        &self,
        request_id: &str,
        content_version: &str,
        approved: bool,
    ) -> Result<String, Undecided> {
        let mut pending = self.pending();
        let found = pending
            .iter()
            .enumerate()
            .find_map(|(index, (id, waiting))| match waiting {
                Waiting::Approval { shown, .. } if id == request_id => Some((index, shown)),
                _ => None,
            });
        let (index, shown) = found.ok_or(Undecided::NotPending)?;
        if shown.content_version != content_version {
            return Err(Undecided::Changed);
        }
        let (_, Waiting::Approval { run_id, answer, .. }) = pending.remove(index) else {
            unreachable!("the question at the index is the approval just found");
        };
        // A wait dropped while this held the lock hears nothing; its turn has ended.
        let _ = answer.send(if approved {
            Verdict::Approved
        } else {
            Verdict::Rejected
        });
        Ok(run_id)
    }

    /// Answers a pending clarify question; false when none with this id is pending.
    pub fn answer(&self, request_id: &str, text: String) -> bool {
        let mut pending = self.pending();
        let found = pending.iter().position(|(id, waiting)| {
            id == request_id && matches!(waiting, Waiting::Clarify { .. })
        });
        let Some(index) = found else {
            return false;
        };
        let (_, Waiting::Clarify { answer, .. }) = pending.remove(index) else {
            unreachable!("the question at the index is the clarify question just found");
        };
        // A wait dropped while this held the lock hears nothing; its turn has ended.
        let _ = answer.send(text);
        true
    }

    /// Answers the pending question of the conversation in the person's words; false when none is pending. A Clarify
    /// question gets them as its answer; an approval is neither given nor refused, and its call does not run.
    pub fn say(&self, conversation: Uuid, text: &str) -> bool {
        let mut pending = self.pending();
        let found = pending.iter().position(|(_, waiting)| match waiting {
            Waiting::Approval {
                conversation: asked,
                ..
            }
            | Waiting::Clarify {
                conversation: asked,
                ..
            } => *asked == conversation,
        });
        let Some(index) = found else {
            return false;
        };
        // A wait dropped while this held the lock hears nothing; its turn has ended.
        match pending.remove(index).1 {
            Waiting::Approval { answer, .. } => {
                let _ = answer.send(Verdict::Said(text.to_owned()));
            }
            Waiting::Clarify { answer, .. } => {
                let _ = answer.send(text.to_owned());
            }
        }
        true
    }

    /// Lists a question until the returned guard drops.
    fn ask(&self, request_id: String, waiting: Waiting) -> Withdraw<'_> {
        self.pending().push((request_id.clone(), waiting));
        Withdraw {
            questions: self,
            request_id,
        }
    }

    /// The answer, or None once the limit ran out; the question's guard withdraws it either way.
    async fn wait<T>(&self, answered: oneshot::Receiver<T>) -> Option<T> {
        let answered = tokio::time::timeout(self.limit, answered).await.ok()?;
        Some(answered.expect(WITHDRAWN))
    }

    /// The Unix time a question asked now stops waiting.
    fn expiry(&self) -> f64 {
        (SystemTime::now() + self.limit)
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs_f64()
    }

    fn pending(&self) -> MutexGuard<'_, Vec<(String, Waiting)>> {
        self.pending.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn grants(&self) -> MutexGuard<'_, HashMap<(Uuid, String), String>> {
        self.granted.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
