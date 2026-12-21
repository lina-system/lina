//! The judge (lina#176): a small fast model that answers one decision point with one of the point's answers and one
//! line of reason. Where its switch is off, or the judge is not set, cannot be reached, answers late or answers
//! something else, the point's default stands and the ruling says why.

mod check;
mod point;
mod set;
mod table;
#[cfg(test)]
mod tests;

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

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
    /// The work stopped before the judgment could run or finish.
    Stopped,
    /// No price is configured for this metered judgment.
    UnknownPrice,
    /// No approved allowance covers this judgment's purpose.
    Unapproved,
    /// The judgment exceeds the remaining allowance or spending caps.
    OverCap,
    /// The spending allowance could not be checked.
    CoverageUnknown,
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
            Self::Stopped => "stopped",
            Self::UnknownPrice => "unknown_price",
            Self::Unapproved => "unapproved",
            Self::OverCap => "over_cap",
            Self::CoverageUnknown => "coverage_unknown",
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
            Self::Stopped => "the work stopped before the judgment finished",
            Self::UnknownPrice => "the judgment price is unknown",
            Self::Unapproved => "no approved allowance covers this judgment",
            Self::OverCap => "the judgment exceeds the remaining allowance or spending cap",
            Self::CoverageUnknown => "the spending allowance could not be checked",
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

/// Whose decision it is: the ids the request's row of model calls carries, and the optional goal scope.
#[derive(Clone, Copy, Default)]
pub struct Asker<'a> {
    pub agent: Option<&'a AgentId>,
    pub turn: Option<Uuid>,
    pub goal: Option<Uuid>,
}

/// Owned copy of [`Asker`] fields passed into a spawned spend-gate reservation task.
#[derive(Clone, Debug, Default)]
pub struct CallScope {
    pub agent: Option<AgentId>,
    pub turn: Option<Uuid>,
    pub goal: Option<Uuid>,
}

impl Asker<'_> {
    fn scope(self) -> CallScope {
        CallScope {
            agent: self.agent.cloned(),
            turn: self.turn,
            goal: self.goal,
        }
    }
}

/// How a reserved metered judgment settles once the call finishes, stops, or drops.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Settlement {
    /// Confirmed charge reported by the gateway in millionths of a currency unit.
    Confirmed(i64),
    /// The call stopped before any request left the core, so nothing could be billed.
    NotSent,
    /// The call was interrupted or timed out after reservation; keep it reserved until reconciled.
    Interrupted,
    /// The call returned without a confirmed cost; keep it reserved until reconciled.
    Unconfirmed,
}

pub type GateFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Spending check run before an optional metered core judgment leaves the core.
pub trait SpendGate: Send + Sync {
    fn reserve<'a>(
        &'a self,
        call_id: Uuid,
        point: Point,
        scope: CallScope,
        deadline: SystemTime,
    ) -> GateFuture<'a, Result<(), Fallback>>;

    fn reconcile<'a>(&'a self, call_id: Uuid, settlement: Settlement) -> GateFuture<'a, ()>;
}

struct Reservation {
    gate: Option<Arc<dyn SpendGate>>,
    call_id: Uuid,
    sent: bool,
}

impl Reservation {
    /// Spawns reconciliation so it finishes even if the caller times out or stops while waiting.
    /// Returns `false` if `stop` fired before waiting finished.
    async fn settle_until(
        mut self,
        settlement: Settlement,
        deadline: Instant,
        stop: &mut std::pin::Pin<&mut impl Future<Output = ()>>,
    ) -> bool {
        let Some(gate) = self.gate.take() else {
            return true;
        };
        let Some(handle) = spawn_reconcile(gate, self.call_id, settlement) else {
            return true;
        };
        tokio::select! {
            biased;
            () = stop.as_mut() => false,
            _ = tokio::time::timeout_at(deadline, handle) => true,
        }
    }

    fn detach(mut self, settlement: Settlement) {
        if let Some(gate) = self.gate.take() {
            let _ = spawn_reconcile(gate, self.call_id, settlement);
        }
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        if let Some(gate) = self.gate.take() {
            let settlement = if self.sent {
                Settlement::Interrupted
            } else {
                Settlement::NotSent
            };
            let _ = spawn_reconcile(gate, self.call_id, settlement);
        }
    }
}

fn spawn_reconcile(
    gate: Arc<dyn SpendGate>,
    call_id: Uuid,
    settlement: Settlement,
) -> Option<tokio::task::JoinHandle<()>> {
    tokio::runtime::Handle::try_current()
        .ok()
        .map(|handle| handle.spawn(async move { gate.reconcile(call_id, settlement).await }))
}

pub struct Judge {
    gateway: Arc<Magpie>,
    model: Option<Model>,
    table: [Row; POINTS],
    session: String,
    spend: Option<Arc<dyn SpendGate>>,
}

impl Judge {
    /// With no model, every point uses its default and no request is sent.
    pub fn new(gateway: Arc<Magpie>, model: Option<Model>) -> Self {
        Self {
            gateway,
            model,
            table: TABLE,
            session: Uuid::new_v4().to_string(),
            spend: None,
        }
    }

    /// Requires `gate` to approve and reserve each metered judgment call before sending it.
    pub fn with_spend(mut self, gate: Arc<dyn SpendGate>) -> Self {
        self.spend = Some(gate);
        self
    }

    /// The answer that stands in this case, the judge's or the default's. It sends at most one request and returns
    /// within the point's time limit.
    pub async fn decide(&self, case: &Case, asker: Asker<'_>) -> Ruling {
        self.decide_or_stop(case, asker, std::future::pending())
            .await
    }

    /// Same as [`Self::decide`], returning the default immediately when `stop` resolves.
    pub async fn decide_or_stop(
        &self,
        case: &Case,
        asker: Asker<'_>,
        stop: impl Future<Output = ()>,
    ) -> Ruling {
        let began = Instant::now();
        let row = self.table[case.point as usize];
        tokio::pin!(stop);
        let read = async {
            tokio::select! {
                biased;
                () = &mut stop => return Err(Fallback::Stopped),
                () = std::future::ready(()) => {}
            }
            if !row.on {
                return Err(Fallback::Off);
            }
            let Some(model) = &self.model else {
                return Err(Fallback::NoModel);
            };
            let deadline = began + row.limit;
            let mut reservation = None;
            if let Some(gate) = &self.spend {
                let call_id = Uuid::new_v4();
                let deadline_sys = SystemTime::now() + row.limit;
                let (tx, rx) = tokio::sync::oneshot::channel::<Result<Reservation, Fallback>>();
                let gate_task = Arc::clone(gate);
                let point = case.point;
                let scope = asker.scope();
                // Run reserve to completion in its own task so a cancelled or timed-out wait still
                // cleans up any reservation whose COMMIT landed on the server.
                tokio::spawn(async move {
                    let res = gate_task
                        .reserve(call_id, point, scope, deadline_sys)
                        .await
                        .map(|()| Reservation {
                            gate: Some(Arc::clone(&gate_task)),
                            call_id,
                            sent: false,
                        });
                    if let Err(Ok(guard)) = tx.send(res) {
                        guard.detach(Settlement::NotSent);
                    }
                });
                let reserved = tokio::select! {
                    biased;
                    () = &mut stop => return Err(Fallback::Stopped),
                    res = tokio::time::timeout_at(deadline, rx) => res,
                };
                let Ok(Ok(reserved)) = reserved else {
                    return Err(Fallback::CoverageUnknown);
                };
                let mut guard = reserved?;
                if Instant::now() > deadline {
                    guard.detach(Settlement::NotSent);
                    return Err(Fallback::Late);
                }
                tokio::select! {
                    biased;
                    () = &mut stop => {
                        guard.detach(Settlement::NotSent);
                        return Err(Fallback::Stopped);
                    }
                    () = std::future::ready(()) => {}
                }
                guard.sent = true;
                reservation = Some(guard);
            }
            let asked = tokio::select! {
                biased;
                () = &mut stop => {
                    if let Some(guard) = reservation.take() {
                        guard.detach(Settlement::Interrupted);
                    }
                    return Err(Fallback::Stopped);
                }
                asked = ask(
                    &self.gateway,
                    model,
                    &self.session,
                    case,
                    asker,
                    deadline,
                ) => asked,
            };
            if let Some(guard) = reservation.take() {
                let settlement = match asked.usage.as_ref().and_then(cost_micros) {
                    Some(cost) => Settlement::Confirmed(cost),
                    None if matches!(asked.result, Err(Fallback::Late)) => Settlement::Interrupted,
                    None => Settlement::Unconfirmed,
                };
                if !guard.settle_until(settlement, deadline, &mut stop).await {
                    return Err(Fallback::Stopped);
                }
            }
            asked.result
        }
        .await;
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

struct Asked {
    result: Result<Said, Fallback>,
    usage: Option<Value>,
}

async fn ask(
    gateway: &Magpie,
    model: &Model,
    session: &str,
    case: &Case,
    asker: Asker<'_>,
    deadline: Instant,
) -> Asked {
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
    let Ok(result) = tokio::time::timeout_at(deadline, gateway.complete(request)).await else {
        return Asked {
            result: Err(Fallback::Late),
            usage: None,
        };
    };
    // A ready response can win the poll even after the deadline.
    if Instant::now() > deadline {
        let usage = result.ok().and_then(|reply| reply.usage);
        return Asked {
            result: Err(Fallback::Late),
            usage,
        };
    }
    match result {
        Ok(reply) => Asked {
            result: case.said(&reply.text).ok_or(Fallback::NotAnAnswer),
            usage: reply.usage,
        },
        Err(_) => Asked {
            result: Err(Fallback::Unreachable),
            usage: None,
        },
    }
}

/// Converts a gateway `usage.cost` number (currency units) to millionths, rounding fractions up
/// so a nonzero charge is never understated. Rejects negative, non-numeric, or overflowing values.
pub(crate) fn cost_micros(usage: &Value) -> Option<i64> {
    let raw = usage.get("cost")?.as_number()?.to_string();
    let (mantissa, exp_str) = match raw.split_once(['e', 'E']) {
        Some((m, e)) => (m, Some(e)),
        None => (raw.as_str(), None),
    };
    if mantissa.starts_with('-') {
        return None;
    }
    let exp: i32 = match exp_str {
        Some(e) => e.parse().ok()?,
        None => 0,
    };
    let (int_part, frac_part) = match mantissa.split_once('.') {
        Some((i, f)) => (i, f),
        None => (mantissa, ""),
    };
    if int_part.is_empty()
        || !int_part.bytes().all(|b| b.is_ascii_digit())
        || !frac_part.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let mut digits = format!("{int_part}{frac_part}");
    let trimmed = digits.trim_start_matches('0');
    if trimmed.is_empty() {
        return Some(0);
    }
    digits = trimmed.to_owned();
    let frac_len = i32::try_from(frac_part.len()).ok()?;
    let shift = exp.checked_add(6)?.checked_sub(frac_len)?;
    if shift >= 0 {
        let mut val: i128 = digits.parse().ok()?;
        for _ in 0..shift {
            val = val.checked_mul(10)?;
            if val > i128::from(i64::MAX) {
                return None;
            }
        }
        i64::try_from(val).ok()
    } else {
        let drop_len = usize::try_from(shift.checked_neg()?).ok()?;
        if drop_len >= digits.len() {
            return Some(1);
        }
        let split = digits.len() - drop_len;
        let (head, tail) = digits.split_at(split);
        let mut val: i128 = head.parse().ok()?;
        if tail.bytes().any(|b| b != b'0') {
            val = val.checked_add(1)?;
        }
        i64::try_from(val).ok()
    }
}
