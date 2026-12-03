//! The scores a check writes. Their fields are numbers, ids, `new` or `accepted` and the kind names of checks: no text
//! of a set, an answer or the comparing model's reply has a place here. A rubric question is named by its position,
//! and so is a fixed check that did not hold.

use serde::Serialize;

use super::checks::Check;

#[derive(Serialize)]
struct Broken {
    kind: &'static str,
    position: usize,
}

/// Which answer the comparing model chose: the agent's new one or the set's accepted one.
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
    /// The comparing model's yes or no to each rubric question, in the rubric's order.
    positions: Vec<bool>,
    choice: Choice,
    /// Each check that did not hold, in the set's order.
    broken: Vec<Broken>,
    /// The scored text is a question or an approval the agent put to the person.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    asked: bool,
}

impl Scored {
    pub fn new(
        checks: &[Check],
        answer: &str,
        asked: bool,
        positions: Vec<bool>,
        choice: Choice,
    ) -> Self {
        let broken: Vec<_> = checks
            .iter()
            .enumerate()
            .filter(|(_, check)| !check.holds(answer))
            .map(|(position, check)| Broken {
                kind: check.kind(),
                position,
            })
            .collect();
        let fixed = if checks.is_empty() {
            1.0
        } else {
            (checks.len() - broken.len()) as f64 / checks.len() as f64
        };
        let rubric = positions.iter().filter(|yes| **yes).count() as f64 / positions.len() as f64;
        Self {
            score: f64::midpoint(fixed, rubric),
            fixed,
            rubric,
            positions,
            choice,
            broken,
            asked,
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

/// The mean score of some answers, how often the comparing model chose the new one, and the share of yes to each
/// rubric question by position.
#[derive(Serialize)]
struct Mean {
    score: f64,
    chosen: usize,
    positions: Vec<f64>,
}

impl Mean {
    fn of(scored: &[&Scored]) -> Self {
        let count = scored.len() as f64;
        let rate = |position: usize| {
            scored
                .iter()
                .filter(|scored| scored.positions[position])
                .count() as f64
                / count
        };
        Self {
            score: scored.iter().map(|scored| scored.score).sum::<f64>() / count,
            chosen: scored
                .iter()
                .filter(|scored| scored.choice == Choice::New)
                .count(),
            positions: (0..scored[0].positions.len()).map(rate).collect(),
        }
    }
}

/// The long conversation's compressions, each seen as a move of its cut over one turn, and the turn of the first, its
/// scripted turns counted from 1 and then the situations asked after them.
#[derive(Default, Serialize)]
pub struct Long {
    compressions: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    first: Option<usize>,
    #[serde(skip)]
    turns: usize,
    #[serde(skip)]
    cut: Option<i64>,
}

impl Long {
    /// Notes the conversation's cut after its next turn.
    pub fn turned(&mut self, cut: Option<i64>) {
        self.turns += 1;
        if cut != self.cut {
            self.cut = cut;
            self.compressions += 1;
            self.first.get_or_insert(self.turns);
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
    #[serde(skip_serializing_if = "Option::is_none")]
    long: Option<Long>,
    situations: Vec<Situation<'a>>,
}

impl<'a> Scores<'a> {
    pub fn new(agent: &'a str, situations: Vec<Situation<'a>>, long: Option<Long>) -> Self {
        let after: Option<Vec<&Scored>> = situations
            .iter()
            .map(|situation| situation.after.as_ref())
            .collect();
        let pairs: Vec<bool> = situations
            .iter()
            .filter_map(|situation| situation.complete)
            .collect();
        let total = Total {
            fresh: Mean::of(
                &situations
                    .iter()
                    .map(|situation| &situation.fresh)
                    .collect::<Vec<_>>(),
            ),
            after: after.map(|after| Mean::of(&after)),
            complete: (!pairs.is_empty()).then(|| {
                pairs.iter().filter(|complete| **complete).count() as f64 / pairs.len() as f64
            }),
        };
        Self {
            agent,
            total,
            long,
            situations,
        }
    }
}
