//! The scores a check writes. Their fields are numbers, ids, `new` or `accepted` and the kind names of checks: no text
//! of a set, an answer or a judge's reply has a place here.

use serde::Serialize;

use super::checks::Check;

/// Which answer the judge chose: the agent's new one or the set's accepted one.
#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Choice {
    New,
    Accepted,
}

/// One scored answer: the mean of the share of fixed checks that hold and the share of yes to the rubric. The choice
/// is recorded beside the score and not folded into it: a blind pick between two equally good answers is a coin.
#[derive(Serialize)]
pub struct Scored {
    score: f64,
    fixed: f64,
    rubric: f64,
    choice: Choice,
    /// The kind of each check that did not hold, in the set's order.
    broken: Vec<&'static str>,
}

impl Scored {
    pub fn new(checks: &[Check], answer: &str, rubric: f64, choice: Choice) -> Self {
        let broken: Vec<_> = checks
            .iter()
            .filter(|check| !check.holds(answer))
            .map(Check::kind)
            .collect();
        let fixed = if checks.is_empty() {
            1.0
        } else {
            (checks.len() - broken.len()) as f64 / checks.len() as f64
        };
        Self {
            score: f64::midpoint(fixed, rubric),
            fixed,
            rubric,
            choice,
            broken,
        }
    }
}

/// A situation's scores: its fresh answer's, flattened, the one asked after the long conversation, and whether the
/// answer with the taste was as complete as the one without.
#[derive(Serialize)]
pub struct Situation<'a> {
    pub id: &'a str,
    #[serde(flatten)]
    pub fresh: Scored,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after: Option<Scored>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub complete: Option<bool>,
}

/// The mean score of some answers, and how often the judge chose the new one.
#[derive(Serialize)]
struct Mean {
    score: f64,
    chosen: usize,
}

impl Mean {
    fn of<'a>(scored: impl ExactSizeIterator<Item = &'a Scored>) -> Self {
        let count = scored.len() as f64;
        let (sum, chosen) = scored.fold((0.0, 0), |(sum, chosen), scored| {
            (
                sum + scored.score,
                chosen + usize::from(scored.choice == Choice::New),
            )
        });
        Self {
            score: sum / count,
            chosen,
        }
    }
}

#[derive(Serialize)]
struct Total {
    #[serde(flatten)]
    fresh: Mean,
    #[serde(skip_serializing_if = "Option::is_none")]
    after: Option<Mean>,
    /// The share of taste pairs whose answer with the taste was as complete.
    #[serde(skip_serializing_if = "Option::is_none")]
    complete: Option<f64>,
}

/// What `<output folder>/<agent id>.json` holds.
#[derive(Serialize)]
pub struct Scores<'a> {
    agent: &'a str,
    total: Total,
    situations: Vec<Situation<'a>>,
}

impl<'a> Scores<'a> {
    pub fn new(agent: &'a str, situations: Vec<Situation<'a>>) -> Self {
        let after: Option<Vec<&Scored>> = situations
            .iter()
            .map(|situation| situation.after.as_ref())
            .collect();
        let pairs: Vec<bool> = situations
            .iter()
            .filter_map(|situation| situation.complete)
            .collect();
        let total = Total {
            fresh: Mean::of(situations.iter().map(|situation| &situation.fresh)),
            after: after.map(|after| Mean::of(after.into_iter())),
            complete: (!pairs.is_empty()).then(|| {
                pairs.iter().filter(|complete| **complete).count() as f64 / pairs.len() as f64
            }),
        };
        Self {
            agent,
            total,
            situations,
        }
    }
}
