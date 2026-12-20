//! The judge (lina#176): a small fast model that answers one decision point with one of the point's answers and one
//! line of reason. Where its switch is off, or the judge is not set, cannot be reached, answers late or answers
//! something else, the point's default stands and the ruling says why.

mod check;
mod point;
mod set;
mod table;
#[cfg(test)]
mod tests;

use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};
use tokio::time::Instant;
use uuid::Uuid;

use crate::model::{Magpie, Purpose, Request};
use crate::store::AgentId;

pub use check::{CheckError, Run, check};
pub use point::{Answers, Bound, DefaultOf, Point, Spec};
pub use set::SetError;
pub use table::{POINTS, Row, TABLE};

const FRAME: &str = include_str!("judge/frame.md");
const REASON_MAX: usize = 200;

/// One decision to make: the point, the facts as data, the answers open in this case and the default's answer.
#[derive(Clone, Debug)]
pub struct Case {
    point: Point,
    facts: Value,
    answers: Vec<String>,
    default: usize,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum Misfit {
    #[error("`{word}` is no answer of {point}")]
    Answer { point: Point, word: String },
    #[error("{point} takes {takes}")]
    Shape { point: Point, takes: &'static str },
}

impl Case {
    /// A case of a point whose default is the same answer every time.
    pub fn fixed(point: Point, facts: Value) -> Result<Self, Misfit> {
        match point.spec() {
            Spec {
                answers: Answers::Fixed(words),
                default: DefaultOf::Fixed(default),
                ..
            } => Self::build(point, facts, words, default),
            _ => Err(Misfit::Shape {
                point,
                takes: "its default from the caller",
            }),
        }
    }

    /// A case of a point with the same answers every time, whose default is the caller's own decision.
    pub fn own(point: Point, facts: Value, default: &str) -> Result<Self, Misfit> {
        match point.spec() {
            Spec {
                answers: Answers::Fixed(words),
                default: DefaultOf::Caller(_),
                ..
            } => Self::build(point, facts, words, default),
            Spec {
                default: DefaultOf::Fixed(_),
                ..
            } => Err(Misfit::Shape {
                point,
                takes: "no default from the caller",
            }),
            _ => Err(Misfit::Shape {
                point,
                takes: "the answers its case lists",
            }),
        }
    }

    /// A case that lists the answers open to it, with the caller's own decision as the default.
    pub fn among(
        point: Point,
        facts: Value,
        answers: &[&str],
        default: &str,
    ) -> Result<Self, Misfit> {
        match point.spec().answers {
            Answers::Fixed(_) => {
                return Err(Misfit::Shape {
                    point,
                    takes: "the same answers in every case",
                });
            }
            Answers::Open(words) => {
                if let Some(word) = answers.iter().find(|word| !words.contains(word)) {
                    return Err(Misfit::Answer {
                        point,
                        word: (*word).to_owned(),
                    });
                }
            }
            Answers::Listed => {}
        }
        Self::build(point, facts, answers, default)
    }

    fn build(point: Point, facts: Value, answers: &[&str], default: &str) -> Result<Self, Misfit> {
        let default = answers
            .iter()
            .position(|answer| *answer == default)
            .ok_or_else(|| Misfit::Answer {
                point,
                word: default.to_owned(),
            })?;
        Ok(Self {
            point,
            facts,
            answers: answers.iter().map(|answer| (*answer).to_owned()).collect(),
            default,
        })
    }

    /// The judge's reply as one of this case's answers with its line of reason; none for any other reply, one with
    /// words around its JSON object too.
    fn said(&self, reply: &str) -> Option<Said> {
        let reply: Reply = serde_json::from_str(reply.trim()).ok()?;
        let answer = self.answers.iter().position(|a| *a == reply.answer)?;
        let reason: String = reply
            .reason
            .trim()
            .lines()
            .next()?
            .chars()
            .take(REASON_MAX)
            .collect();
        Some(Said { answer, reason })
    }
}

#[derive(Deserialize)]
struct Reply {
    answer: String,
    reason: String,
}

/// What the judge itself said of a case, before the point's switch and bound are applied.
struct Said {
    answer: usize,
    reason: String,
}

/// Why the default stood.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fallback {
    /// The point's switch is off.
    Off,
    /// No judge model is set.
    NoModel,
    Unreachable,
    Late,
    NotAnAnswer,
    /// The judge's answer was less careful than the default, at a point where it may only add care.
    Bound,
}

impl Fallback {
    pub fn name(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::NoModel => "no_model",
            Self::Unreachable => "unreachable",
            Self::Late => "late",
            Self::NotAnAnswer => "not_an_answer",
            Self::Bound => "bound",
        }
    }

    fn reason(self) -> &'static str {
        match self {
            Self::Off => "the judge is off at this point",
            Self::NoModel => "no judge model is set",
            Self::Unreachable => "the judge could not be reached",
            Self::Late => "the judge did not answer within the point's time limit",
            Self::NotAnAnswer => "the judge's reply is none of the point's answers",
            Self::Bound => "the judge's answer is less careful than the default",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum By {
    Judge,
    Default(Fallback),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ruling {
    pub point: Point,
    pub answer: String,
    pub reason: String,
    pub by: By,
    pub time: Duration,
}

impl Ruling {
    /// The decision's one line in the run's activity, the goal's record or the turn.
    pub fn line(&self) -> Value {
        let mut line = json!({
            "point": self.point.name(),
            "answer": self.answer,
            "reason": self.reason,
            "by": "judge",
            "ms": millis(self.time),
        });
        if let By::Default(why) = self.by {
            line["by"] = "default".into();
            line["why"] = why.name().into();
        }
        line
    }
}

fn millis(time: Duration) -> u64 {
    u64::try_from(time.as_millis()).unwrap_or(u64::MAX)
}

/// The judge's row of the models-by-use table.
#[derive(Clone, Debug)]
pub struct Model {
    pub id: String,
    pub effort: String,
}

/// Whose decision it is: the ids the request's row of model calls carries.
#[derive(Clone, Copy, Default)]
pub struct Asker<'a> {
    pub agent: Option<&'a AgentId>,
    pub turn: Option<Uuid>,
}

pub struct Judge {
    gateway: Arc<Magpie>,
    model: Option<Model>,
    table: [Row; POINTS],
    session: String,
}

impl Judge {
    /// With no model, every point uses its default and no request is sent.
    pub fn new(gateway: Arc<Magpie>, model: Option<Model>) -> Self {
        Self {
            gateway,
            model,
            table: TABLE,
            session: Uuid::new_v4().to_string(),
        }
    }

    /// The answer that stands in this case, the judge's or the default's. It sends at most one request and returns
    /// within the point's time limit.
    pub async fn decide(&self, case: &Case, asker: Asker<'_>) -> Ruling {
        let began = Instant::now();
        let row = self.table[case.point as usize];
        let read = match &self.model {
            _ if !row.on => Err(Fallback::Off),
            None => Err(Fallback::NoModel),
            Some(model) => {
                ask(
                    &self.gateway,
                    model,
                    &self.session,
                    case,
                    asker,
                    began + row.limit,
                )
                .await
            }
        };
        let careful = case.point.spec().bound == Bound::Careful;
        let (answer, reason, by) = match read {
            Ok(said) if careful && said.answer < case.default => {
                let why = Fallback::Bound;
                (case.default, why.reason().to_owned(), By::Default(why))
            }
            Ok(said) => (said.answer, said.reason, By::Judge),
            Err(why) => (case.default, why.reason().to_owned(), By::Default(why)),
        };
        Ruling {
            point: case.point,
            answer: case.answers[answer].clone(),
            reason,
            by,
            time: began.elapsed(),
        }
    }
}

async fn ask(
    gateway: &Magpie,
    model: &Model,
    session: &str,
    case: &Case,
    asker: Asker<'_>,
    deadline: Instant,
) -> Result<Said, Fallback> {
    let request = Request {
        purpose: Purpose::Judge {
            agent: asker.agent,
            turn: asker.turn,
        },
        model: &model.id,
        effort: &model.effort,
        conversation: session,
        system: &format!("{FRAME}\n{}", case.point.prompt()),
        input: &json!({
            "point": case.point.name(),
            "answers": case.answers,
            "facts": case.facts,
        })
        .to_string(),
    };
    let result = tokio::time::timeout_at(deadline, gateway.complete(request))
        .await
        .map_err(|_| Fallback::Late)?;
    // A ready response can win the poll even after the deadline.
    if Instant::now() > deadline {
        return Err(Fallback::Late);
    }
    let reply = result.map_err(|_| Fallback::Unreachable)?;
    case.said(&reply.text).ok_or(Fallback::NotAnAnswer)
}
