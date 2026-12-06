//! The scores a check writes. Their fields are numbers, ids, `new` or `accepted` and the kind names of checks: no text
//! of a set, an answer or the comparing model's reply has a place here. A rubric question is named by its position,
//! and so is a fixed check that did not hold.

use serde::Serialize;

use super::checks::{Check, ConversationCheck};
use super::turns::{Opened, Said};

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
    /// Each check that did not hold, in the order of the set's checks and then the situation's.
    broken: Vec<Broken>,
    /// The scored text is a question or an approval the agent put to the person.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    asked: bool,
    /// The turn opened a to-do or a goal, and the scored text includes that card.
    #[serde(skip_serializing_if = "Option::is_none")]
    opened: Option<Opened>,
}

impl Scored {
    /// `checks` are the set's, then the situation's own: a broken one is named by its place in that list.
    pub fn new(checks: &[&Check], said: &Said, positions: Vec<bool>, choice: Choice) -> Self {
        let broken: Vec<_> = checks
            .iter()
            .enumerate()
            .filter(|(_, check)| !check.holds(&said.text, said.looked_up_first))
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
            asked: said.asked,
            opened: said.opened,
        }
    }
}

/// A turn that ended in an error of the core or of a model: the situation has no score.
#[derive(Serialize)]
pub struct Failed {
    failed: bool,
}

impl Failed {
    pub fn mark() -> Self {
        Self { failed: true }
    }
}

/// The answer asked after the long conversation, or the mark that its turn failed.
#[derive(Serialize)]
#[serde(untagged)]
pub enum After {
    Scored(Scored),
    Failed(Failed),
}

/// A situation's scores: its fresh answer's, flattened, the one asked after the long conversation, and whether the
/// answer with the taste was as complete as the one without. A failed first turn has no score.
#[derive(Serialize)]
pub struct Situation<'a> {
    pub id: &'a str,
    #[serde(flatten, skip_serializing_if = "Option::is_none")]
    pub fresh: Option<Scored>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub failed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after: Option<After>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub complete: Option<bool>,
}

impl<'a> Situation<'a> {
    pub fn scored(id: &'a str, fresh: Scored) -> Self {
        Self {
            id,
            fresh: Some(fresh),
            failed: false,
            after: None,
            complete: None,
        }
    }

    pub fn failed(id: &'a str) -> Self {
        Self {
            id,
            fresh: None,
            failed: true,
            after: None,
            complete: None,
        }
    }

    /// The first answer or the one after the long conversation has a score.
    pub fn was_scored(&self) -> bool {
        self.fresh.is_some() || matches!(self.after, Some(After::Scored(_)))
    }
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
    /// Each check of the conversation that did not hold, in the set's order; absent when the set names none.
    #[serde(skip_serializing_if = "Option::is_none")]
    broken: Option<Vec<Broken>>,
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

    /// Judges the conversation's replies, once it has ended, by the set's checks of it.
    pub fn judged(&mut self, checks: &[ConversationCheck], replies: &[String]) {
        let replies: Vec<&str> = replies.iter().map(String::as_str).collect();
        self.broken = (!checks.is_empty()).then(|| {
            checks
                .iter()
                .enumerate()
                .filter(|(_, check)| !check.holds(&replies))
                .map(|(position, check)| Broken {
                    kind: check.kind(),
                    position,
                })
                .collect()
        });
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
    /// Absent when no situation's first answer was scored. A failed situation is left out of the mean.
    #[serde(skip_serializing_if = "Option::is_none")]
    total: Option<Total>,
    #[serde(skip_serializing_if = "Option::is_none")]
    long: Option<Long>,
    situations: Vec<Situation<'a>>,
}

impl<'a> Scores<'a> {
    pub fn new(agent: &'a str, situations: Vec<Situation<'a>>, long: Option<Long>) -> Self {
        let fresh: Vec<&Scored> = situations
            .iter()
            .filter_map(|situation| situation.fresh.as_ref())
            .collect();
        let after: Vec<&Scored> = situations
            .iter()
            .filter_map(|situation| match &situation.after {
                Some(After::Scored(scored)) => Some(scored),
                _ => None,
            })
            .collect();
        let pairs: Vec<bool> = situations
            .iter()
            .filter_map(|situation| situation.complete)
            .collect();
        let total = (!fresh.is_empty()).then(|| Total {
            fresh: Mean::of(&fresh),
            after: (!after.is_empty()).then(|| Mean::of(&after)),
            complete: (!pairs.is_empty()).then(|| {
                pairs.iter().filter(|complete| **complete).count() as f64 / pairs.len() as f64
            }),
        });
        Self {
            agent,
            total,
            long,
            situations,
        }
    }
}
