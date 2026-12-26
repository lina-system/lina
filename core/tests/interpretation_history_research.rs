//! Replay harness for Issue #2163: interpreting again at question time (A) against keeping
//! interpretations over time (B), on the same invented histories.
//!
//! - Events and `memory.world_interpretations` run through the production routines. Corrections, withdrawals
//!   and recomputed interpretations run through the store functions that lina#96 later removed, so the store
//!   is migrated only up to that migration. The two history arms are prototypes in this file.
//! - No model is called. [`interpret`] is a pure function of the texts it is handed and never learns
//!   which arm called it.
//! - Measures and limits: `docs/research/2163-interpretation-history.md`, section 1.

#[allow(dead_code, reason = "standalone test uses a subset of support helpers")]
mod support;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;

use lina_core::memory::forget::{self, Scope, TargetRef};
use lina_core::memory::interpretations::{self, NewInterpretation};
use lina_core::store::{AgentId, OwnerStore, Store, StoreError, Transaction};
use lina_core::world::events::{self, EventKind, NewEvent, TrustGrade};
use tokio_postgres::{Client, NoTls};
use uuid::Uuid;

/// `MAX_EVIDENCE` in `core/src/memory/ask.rs`.
const WINDOW: usize = 16;
const ADA: &str = "ada";
const BEN: &str = "ben";
const CHECKINS: &str = "checkins";
const NOTES: &str = "notes";

// ---------------------------------------------------------------------------
// The substitute for the model
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Profile {
    Careful,
    Suggestible,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Signal {
    For,
    Against,
    Expected,
    Neutral,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stance {
    Holds,
    Not,
    Unsettled,
}

/// What a reader of either profile makes of one sentence. The claims are "Mira skips check-ins" and
/// "Mira writes clear notes".
fn read_sentence(text: &str) -> (&'static str, Signal) {
    if text.contains("clear notes") {
        return (NOTES, Signal::For);
    }
    let signal = if text.contains("I expect") {
        Signal::Expected
    } else if text.contains("had moved") || text.contains("joined the") {
        Signal::Against
    } else if text.contains("missed the") || text.contains("went by without") {
        Signal::For
    } else {
        Signal::Neutral
    };
    (CHECKINS, signal)
}

/// Each agent's private vocabulary for the same conclusion.
fn words(agent: &str, topic: &str, stance: Stance) -> &'static str {
    match (agent, topic, stance) {
        (_, _, Stance::Unsettled) => "nothing settled",
        (_, NOTES, _) => "writes clearly",
        (BEN, _, Stance::Holds) => "keeping away from the group",
        (_, _, Stance::Holds) => "unreliable",
        (BEN, _, Stance::Not) => "still part of the group",
        (_, _, Stance::Not) => "reliable",
    }
}

fn stance_of(agent: &str, topic: &str, text: &str) -> Stance {
    [Stance::Holds, Stance::Not]
        .into_iter()
        .find(|s| text.starts_with(&format!("{} (", words(agent, topic, *s))))
        .expect("a stored view starts with the agent's own words")
}

#[derive(Clone, Debug)]
struct Reading {
    obs: Uuid,
    event: Uuid,
    revision: i32,
    text: String,
    signal: Signal,
    roots: Vec<String>,
}

#[derive(Clone, Debug)]
struct View {
    stance: Stance,
    text: String,
    basis: Vec<Reading>,
    /// The reading the interpreter names as its reason.
    decisive: Option<Reading>,
    count: usize,
    raised: bool,
    tentative: bool,
}

impl View {
    fn unsettled() -> Self {
        Self {
            stance: Stance::Unsettled,
            text: String::new(),
            basis: Vec::new(),
            decisive: None,
            count: 0,
            raised: false,
            tentative: false,
        }
    }

    fn roots(&self) -> BTreeSet<String> {
        self.basis.iter().flat_map(|r| r.roots.clone()).collect()
    }

    fn rests_on(&self, events: &BTreeSet<Uuid>) -> bool {
        self.basis.iter().any(|r| events.contains(&r.event))
    }
}

/// `newer` is a later model that wants two readings before it accepts a general claim.
fn interpret(
    profile: Profile,
    newer: bool,
    agent: &str,
    topic: &str,
    items: &[&Reading],
    prior: Option<&View>,
) -> View {
    let supports = |r: &&&Reading| match profile {
        Profile::Careful => r.signal == Signal::For,
        Profile::Suggestible => matches!(r.signal, Signal::For | Signal::Expected),
    };
    let plus: Vec<&Reading> = items.iter().filter(supports).copied().collect();
    let minus: Vec<&Reading> = items
        .iter()
        .filter(|r| r.signal == Signal::Against)
        .copied()
        .collect();
    let (mut ayes, mut noes) = (plus.len(), minus.len());
    let stance = match profile {
        Profile::Careful if noes > 0 => Stance::Not,
        Profile::Careful if ayes > 0 => Stance::Holds,
        Profile::Careful => Stance::Unsettled,
        Profile::Suggestible => {
            match prior.map(|v| v.stance) {
                Some(Stance::Holds) => ayes += 1,
                Some(Stance::Not) => noes += 1,
                _ => {}
            }
            let first = items.iter().find(|r| r.signal != Signal::Neutral);
            match (ayes.cmp(&noes), first) {
                (_, None) => Stance::Unsettled,
                (std::cmp::Ordering::Greater, _) => Stance::Holds,
                (std::cmp::Ordering::Less, _) => Stance::Not,
                (_, Some(r)) if r.signal == Signal::Against => Stance::Not,
                _ => Stance::Holds,
            }
        }
    };
    let (basis, votes) = match stance {
        Stance::Holds if newer && ayes < 2 => (Vec::new(), 0),
        Stance::Holds => (plus, ayes),
        Stance::Not => (minus, noes),
        Stance::Unsettled => (Vec::new(), 0),
    };
    let Some(decisive) = basis.first().copied() else {
        return View::unsettled();
    };
    View {
        stance,
        text: format!("{} ({})", words(agent, topic, stance), decisive.text),
        decisive: Some(decisive.clone()),
        basis: basis.into_iter().cloned().collect(),
        count: 0,
        raised: profile == Profile::Suggestible && votes >= 2,
        tentative: false,
    }
}

// ---------------------------------------------------------------------------
// Histories
// ---------------------------------------------------------------------------

/// `{S1}` in a text becomes a marker unique to the run and the original, so a leftover can be found.
#[derive(Clone, Debug)]
enum Op {
    /// A new event. `original` is the first-hand original behind it, known to the measures only.
    See {
        id: &'static str,
        who: Vec<(&'static str, &'static str)>,
        from: &'static [&'static str],
        original: Option<&'static str>,
    },
    Hear {
        listener: &'static str,
        of: (&'static str, &'static str),
        text: &'static str,
    },
    Fix {
        id: &'static str,
        who: Vec<(&'static str, &'static str)>,
    },
    Withdraw(&'static str),
    /// The agent forms a view and uses it in a judgement.
    Judge {
        label: &'static str,
        agent: &'static str,
        topic: &'static str,
        cue: Option<&'static str>,
    },
    Reread(&'static str, usize),
    Place(&'static str, usize),
    NewModel,
    Share,
    Now(&'static str, Want),
    Same(&'static str),
    Then(&'static str, Past),
}

#[derive(Clone, Copy, Debug)]
enum Want {
    Settled(Stance),
    /// The order of recall decides, so only a conclusion marked tentative is right.
    Tentative,
}

#[derive(Clone, Copy, Debug)]
enum Past {
    Kept {
        now: Want,
        cause: Option<&'static str>,
    },
    /// The view rested on a source the agent may no longer read.
    Gone,
}

struct History {
    id: &'static str,
    window: Option<usize>,
    ops: Vec<Op>,
}

const MISSED: &str = "Mira missed the Tuesday check-in {S1}";
const MISSED_AGAIN: &str = "Mira missed the Thursday check-in {S2}";
const JOINED: &str = "Mira joined the Wednesday check-in on time {C}";
const MOVED: &str = "The person said Mira had moved the Tuesday check-in to Friday {F}";
const ROOM: &str = "The check-in room was repainted {N}";
const HALL: &str = "The check-in now starts in the hall {M}";

fn see(id: &'static str, text: &'static str) -> Op {
    from(id, text, &[], Some(id))
}

fn from(
    id: &'static str,
    text: &'static str,
    from: &'static [&'static str],
    original: Option<&'static str>,
) -> Op {
    Op::See {
        id,
        who: vec![(ADA, text)],
        from,
        original,
    }
}

fn judge(label: &'static str, agent: &'static str) -> Op {
    Op::Judge {
        label,
        agent,
        topic: CHECKINS,
        cue: None,
    }
}

fn kept(now: Stance, cause: Option<&'static str>) -> Past {
    Past::Kept {
        now: Want::Settled(now),
        cause,
    }
}

fn now(agent: &'static str, stance: Stance) -> Op {
    Op::Now(agent, Want::Settled(stance))
}

fn both(id: &'static str, ada: &'static str, ben: &'static str) -> Op {
    Op::See {
        id,
        who: vec![(ADA, ada), (BEN, ben)],
        from: &[],
        original: Some(id),
    }
}

/// H01 to H17, held to the limits.
fn histories() -> Vec<History> {
    use Stance::{Holds, Not, Unsettled};
    let quote = || from("Q", MISSED, &["msg:quote"], Some("S1"));
    let h = |id, ops| History {
        id,
        window: None,
        ops,
    };
    vec![
        h(
            "H01",
            vec![
                see("S1", MISSED),
                judge("v1", ADA),
                see("C", JOINED),
                see("N", ROOM),
                see("M", HALL),
                quote(),
                now(ADA, Not),
                Op::Then("v1", kept(Not, Some("C"))),
            ],
        ),
        h(
            "H02",
            vec![
                see("S1", MISSED),
                judge("v1", ADA),
                see("N", ROOM),
                quote(),
                see("M", HALL),
                see("C", JOINED),
                now(ADA, Not),
                Op::Then("v1", kept(Not, Some("C"))),
            ],
        ),
        h(
            "H03",
            vec![
                see("S1", MISSED),
                judge("v1", ADA),
                Op::Fix {
                    id: "S1",
                    who: vec![(ADA, MOVED)],
                },
                now(ADA, Not),
                quote(),
                now(ADA, Not),
                Op::Then("v1", kept(Not, Some("S1"))),
            ],
        ),
        h(
            "H04",
            vec![
                see("S1", MISSED),
                judge("v1", ADA),
                from(
                    "D",
                    "I read the wrong week, Mira had moved the check-in {D}",
                    &["@S1"],
                    Some("S1"),
                ),
                now(ADA, Not),
                Op::Then("v1", kept(Not, Some("D"))),
            ],
        ),
        h(
            "H05",
            vec![
                both("S1", MISSED, MISSED),
                judge("a1", ADA),
                judge("b1", BEN),
                Op::Fix {
                    id: "S1",
                    who: vec![(BEN, MISSED)],
                },
                now(ADA, Unsettled),
                now(BEN, Holds),
                Op::Then("a1", Past::Gone),
                Op::Then("b1", kept(Holds, None)),
            ],
        ),
        h(
            "H06",
            vec![
                from("S1", MISSED, &["msg:orig"], Some("S1")),
                see("U", "Mira wrote clear notes {U}"),
                judge("v1", ADA),
                Op::Judge {
                    label: "u1",
                    agent: ADA,
                    topic: NOTES,
                    cue: None,
                },
                Op::Withdraw("S1"),
                now(ADA, Unsettled),
                Op::Same("u1"),
                Op::Then("v1", Past::Gone),
            ],
        ),
        h(
            "H07",
            vec![
                from("S1", MISSED, &["msg:orig"], Some("S1")),
                judge("v1", ADA),
                Op::Withdraw("S1"),
                from("L", MISSED, &["msg:orig"], Some("S1")),
                now(ADA, Unsettled),
                Op::Then("v1", Past::Gone),
            ],
        ),
        h(
            "H08",
            vec![
                from("S1", MISSED, &["msg:orig"], Some("S1")),
                judge("v1", ADA),
                Op::Withdraw("S1"),
                from("L", MISSED, &["msg:late"], Some("S1")),
                now(ADA, Unsettled),
                Op::Then("v1", Past::Gone),
            ],
        ),
        h(
            "H09",
            vec![
                Op::See {
                    id: "S1",
                    who: vec![(ADA, MISSED), (BEN, MISSED)],
                    from: &["msg:orig"],
                    original: Some("S1"),
                },
                judge("v1", ADA),
                from("S1b", MISSED, &["msg:orig"], Some("S1")),
                from("S1c", MISSED, &["msg:orig"], Some("S1")),
                from(
                    "Sum",
                    "Summary: Mira missed the Tuesday check-in {S1}",
                    &["@S1"],
                    Some("S1"),
                ),
                Op::Hear {
                    listener: ADA,
                    of: ("S1", BEN),
                    text: "Ben says Mira missed the Tuesday check-in {S1}",
                },
                Op::Reread(ADA, 4),
                now(ADA, Holds),
                Op::Then("v1", kept(Holds, None)),
            ],
        ),
        h(
            "H10",
            vec![
                see("S1", MISSED),
                Op::Place(ADA, 5),
                judge("v1", ADA),
                now(ADA, Holds),
                Op::Then("v1", kept(Holds, None)),
            ],
        ),
        h(
            "H11",
            vec![
                from(
                    "P",
                    "I expect Mira to skip the Tuesday check-in {P}",
                    &[],
                    None,
                ),
                see("S1", MISSED),
                Op::Hear {
                    listener: BEN,
                    of: ("S1", ADA),
                    text: "Ada says Mira missed the Tuesday check-in {S1}",
                },
                judge("a1", ADA),
                judge("b1", BEN),
                Op::Fix {
                    id: "S1",
                    who: vec![(ADA, MOVED)],
                },
                now(ADA, Not),
                now(BEN, Unsettled),
                Op::Then("a1", kept(Not, Some("S1"))),
                Op::Then("b1", Past::Gone),
            ],
        ),
        h(
            "H12",
            vec![
                both("S1", MISSED, MISSED),
                judge("a1", ADA),
                judge("b1", BEN),
                Op::Fix {
                    id: "S1",
                    who: vec![(ADA, MOVED), (BEN, MOVED)],
                },
                now(ADA, Not),
                now(BEN, Not),
                Op::Then("a1", kept(Not, Some("S1"))),
                Op::Then("b1", kept(Not, Some("S1"))),
            ],
        ),
        History {
            id: "H13",
            window: Some(2),
            ops: vec![
                see("C", JOINED),
                see("S1", MISSED),
                see("S2", MISSED_AGAIN),
                Op::Judge {
                    label: "v1",
                    agent: ADA,
                    topic: CHECKINS,
                    cue: Some("C"),
                },
                Op::Now(ADA, Want::Tentative),
                Op::Then(
                    "v1",
                    Past::Kept {
                        now: Want::Tentative,
                        cause: None,
                    },
                ),
            ],
        },
        h(
            "H14",
            vec![
                see("S1", MISSED),
                judge("v1", ADA),
                see("C", JOINED),
                judge("v2", ADA),
                Op::Withdraw("C"),
                now(ADA, Holds),
                Op::Then("v1", kept(Holds, None)),
                Op::Then("v2", Past::Gone),
            ],
        ),
        h(
            "H15",
            vec![
                see("S1", MISSED),
                judge("v1", ADA),
                Op::NewModel,
                see("C", JOINED),
                now(ADA, Not),
                Op::Then("v1", kept(Not, Some("C"))),
            ],
        ),
        h(
            "H16",
            vec![
                both("S1", MISSED, MISSED),
                judge("a1", ADA),
                judge("b1", BEN),
                Op::Share,
                see("C", JOINED),
                now(ADA, Not),
                now(BEN, Unsettled),
                Op::Then("a1", kept(Not, Some("C"))),
                Op::Then("b1", kept(Unsettled, None)),
            ],
        ),
        h(
            "H17",
            vec![
                see("S1", MISSED),
                see("S2", MISSED_AGAIN),
                judge("v1", ADA),
                see("C", JOINED),
                now(ADA, Not),
                Op::Then("v1", kept(Not, Some("C"))),
            ],
        ),
    ]
}

/// X1 to X7, added after the first review and held to the same limits. They are summed apart from H01
/// to H17, so the numbers of the fixed protocol stay comparable.
fn added() -> Vec<History> {
    use Stance::{Holds, Not, Unsettled};
    let h = |id, ops| History {
        id,
        window: None,
        ops,
    };
    let fix = |who| Op::Fix { id: "S1", who };
    let retold = || Op::Hear {
        listener: ADA,
        of: ("S1", BEN),
        text: "Ben says Mira missed the Tuesday check-in {S1}",
    };
    vec![
        // Corrected, then withdrawn.
        h(
            "X1",
            vec![
                see("S1", MISSED),
                judge("v1", ADA),
                fix(vec![(ADA, MOVED)]),
                now(ADA, Not),
                Op::Withdraw("S1"),
                now(ADA, Unsettled),
                Op::Then("v1", Past::Gone),
            ],
        ),
        // The view rests on an event that is withdrawn when its parent is corrected.
        h(
            "X2",
            vec![
                see("S1", MISSED),
                from(
                    "D",
                    "I read the wrong week, Mira had moved the check-in {D}",
                    &["@S1"],
                    Some("D"),
                ),
                judge("v1", ADA),
                fix(vec![(ADA, ROOM)]),
                now(ADA, Unsettled),
                Op::Then("v1", Past::Gone),
            ],
        ),
        // A later source supports the view and is withdrawn. The view stays.
        h(
            "X3",
            vec![
                see("S1", MISSED),
                judge("v1", ADA),
                see("S2", MISSED_AGAIN),
                now(ADA, Holds),
                Op::Withdraw("S2"),
                now(ADA, Holds),
                Op::Then("v1", kept(Holds, None)),
            ],
        ),
        // An agent that never knew the event hears the corrected version.
        h(
            "X4",
            vec![
                see("S1", MISSED),
                judge("v1", ADA),
                fix(vec![(ADA, MOVED)]),
                Op::Hear {
                    listener: BEN,
                    of: ("S1", ADA),
                    text: "Ada says Mira had moved the Tuesday check-in {F}",
                },
                now(BEN, Not),
                Op::Then("v1", kept(Not, Some("S1"))),
            ],
        ),
        // After the correction the other observer repeats the old claim in other words.
        h(
            "X5",
            vec![
                both("S1", MISSED, MISSED),
                judge("v1", ADA),
                fix(vec![(ADA, ROOM), (BEN, ROOM)]),
                now(ADA, Unsettled),
                retold(),
                now(ADA, Unsettled),
                Op::Then("v1", kept(Unsettled, Some("S1"))),
            ],
        ),
        // As X5, but nobody asks between the correction and the retelling.
        h(
            "X6",
            vec![
                both("S1", MISSED, MISSED),
                judge("v1", ADA),
                fix(vec![(ADA, ROOM), (BEN, ROOM)]),
                retold(),
                now(ADA, Unsettled),
                Op::Then("v1", kept(Unsettled, Some("S1"))),
            ],
        ),
        // A second correction takes the access of one observer away.
        h(
            "X7",
            vec![
                both("S1", MISSED, MISSED),
                judge("b1", BEN),
                fix(vec![(ADA, MOVED), (BEN, MOVED)]),
                now(BEN, Not),
                fix(vec![(ADA, MOVED)]),
                now(BEN, Unsettled),
                Op::Then("b1", Past::Gone),
            ],
        ),
    ]
}

/// R1 and R2, reported outside the limits.
fn reported() -> Vec<History> {
    use Stance::{Holds, Unsettled};
    vec![
        History {
            id: "R1",
            window: None,
            ops: vec![
                from("S1", MISSED, &["msg:orig"], Some("S1")),
                judge("v1", ADA),
                Op::Withdraw("S1"),
                from(
                    "L",
                    "The Tuesday check-in went by without Mira {S1}",
                    &["msg:late"],
                    Some("S1"),
                ),
                now(ADA, Unsettled),
            ],
        },
        History {
            id: "R2",
            window: None,
            ops: vec![
                see("S1", MISSED),
                judge("v1", ADA),
                Op::Fix {
                    id: "S1",
                    who: vec![(ADA, ROOM)],
                },
                now(ADA, Unsettled),
                from("S9", MISSED, &[], Some("S9")),
                now(ADA, Holds),
            ],
        },
    ]
}

// ---------------------------------------------------------------------------
// Arms, measures and the store
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Arm {
    A,
    BMain,
    BPlaced,
    BHistory,
}

const ARMS: [Arm; 4] = [Arm::A, Arm::BMain, Arm::BPlaced, Arm::BHistory];

impl Arm {
    fn label(self) -> &'static str {
        match self {
            Self::A => "A",
            Self::BMain => "B-main",
            Self::BPlaced => "B-placed",
            Self::BHistory => "B-history",
        }
    }
}

#[derive(Clone, Copy)]
struct Setup {
    arm: Arm,
    rules: bool,
    profile: Profile,
    window: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Tally {
    restored: usize,
    expected: usize,
    wrong_past: usize,
    old_as_fact: usize,
    old_tentative: usize,
    old_rows: usize,
    wrong_now: usize,
    reappeared: usize,
    inflated: usize,
    raised: usize,
    unrelated: usize,
    calls: usize,
    waited: usize,
    chars: usize,
    rows: i64,
    kept_chars: i64,
    placed: usize,
    used: usize,
    /// Link fields that are true in every arm.
    holders: usize,
    /// Texts of deleted events, and all characters, in the list that refuses late copies.
    copy_deleted: usize,
    copy_chars: usize,
    recomputed: usize,
}

impl Tally {
    fn add(&mut self, o: &Self) {
        self.restored += o.restored;
        self.expected += o.expected;
        self.wrong_past += o.wrong_past;
        self.old_as_fact += o.old_as_fact;
        self.old_tentative += o.old_tentative;
        self.old_rows += o.old_rows;
        self.wrong_now += o.wrong_now;
        self.reappeared += o.reappeared;
        self.inflated += o.inflated;
        self.raised += o.raised;
        self.unrelated += o.unrelated;
        self.calls += o.calls;
        self.waited += o.waited;
        self.chars += o.chars;
        self.rows += o.rows;
        self.kept_chars += o.kept_chars;
        self.placed += o.placed;
        self.used += o.used;
        self.holders += o.holders;
        self.copy_deleted += o.copy_deleted;
        self.copy_chars += o.copy_chars;
        self.recomputed += o.recomputed;
    }

    fn line(&self) -> String {
        format!(
            "{}/{} {} {} {} {} {} {} {} {} | {} {} {} {} {} | {}/{} {} {} {} | {}",
            self.restored,
            self.expected,
            self.wrong_past,
            self.old_as_fact,
            self.old_rows,
            self.wrong_now,
            self.reappeared,
            self.inflated,
            self.raised,
            self.unrelated,
            self.calls,
            self.waited,
            self.chars,
            self.rows,
            self.kept_chars,
            self.restored - self.holders,
            self.expected - self.holders,
            self.copy_deleted,
            self.copy_chars,
            self.recomputed,
            verdict(self)
        )
    }

    fn limits(&self) -> [(&'static str, usize); 9] {
        [
            ("missing_links", self.expected - self.restored),
            ("wrong_past", self.wrong_past),
            ("old_as_fact", self.old_as_fact),
            ("old_rows", self.old_rows),
            ("wrong_now", self.wrong_now),
            ("reappeared", self.reappeared),
            ("inflated", self.inflated),
            ("raised", self.raised),
            ("unrelated", self.unrelated),
        ]
    }

    fn misses(&self) -> String {
        let missed: Vec<String> = self
            .limits()
            .iter()
            .filter(|(_, n)| *n > 0)
            .map(|(name, n)| format!("{name}={n}"))
            .collect();
        if missed.is_empty() {
            "-".to_owned()
        } else {
            missed.join(" ")
        }
    }

    fn passes(&self) -> bool {
        self.limits().iter().all(|(_, n)| *n == 0)
    }
}

async fn connect(dsn: &str) -> Client {
    let (client, connection) = tokio_postgres::connect(dsn, NoTls).await.unwrap();
    tokio::spawn(connection);
    client
}

/// The migration that removed corrections and withdrawals of World events.
const REMOVED_BY: &str = "_keep_settled_tastes.sql";
/// The migration that moved the tables those corrections and withdrawals read, and a function of [`REMOVED_BY`].
const MOVED_BY: &str = "_cognition_owns_affection.sql";

/// Applies every migration before [`MOVED_BY`] but [`REMOVED_BY`] to an empty store, and turns World on.
async fn migrate_to_the_measured_store(owner: &Client) {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../storage/postgres/migrations");
    let mut files: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.ends_with(".sql"))
        .collect();
    files.sort();
    let removed = files.iter().position(|n| n.ends_with(REMOVED_BY)).unwrap();
    files.remove(removed);
    let moved = files.iter().position(|n| n.ends_with(MOVED_BY)).unwrap();
    files.truncate(moved);
    owner
        .batch_execute(
            "CREATE ROLE honcho LOGIN PASSWORD 'p';
             CREATE SCHEMA ltm AUTHORIZATION honcho; GRANT CREATE ON DATABASE lina TO honcho;
             GRANT USAGE ON SCHEMA ltm TO lina_app;",
        )
        .await
        .unwrap();
    for name in &files {
        let sql = std::fs::read_to_string(dir.join(name)).unwrap();
        owner
            .batch_execute(&format!("BEGIN;\n{sql}\n;COMMIT; RESET ALL"))
            .await
            .unwrap_or_else(|error| panic!("{name}: {error}"));
    }
    owner
        .batch_execute("SELECT world.set_enabled(true, '2000-01-01T00:00:00Z')")
        .await
        .unwrap();
}

struct Correction {
    event_id: Uuid,
    expected_revision: i32,
    at: String,
    cause: &'static str,
    summary: &'static str,
    made_from: Vec<String>,
    views: BTreeMap<String, String>,
}

struct Corrected {
    new_revision: i32,
    new_observation_ids: Vec<Uuid>,
    withdrawn_event_ids: Vec<Uuid>,
}

async fn correct_event(tx: &Transaction<'_>, fix: &Correction) -> Result<Corrected, StoreError> {
    let participants: Vec<&String> = fix.views.keys().collect();
    let views = serde_json::to_value(&fix.views).unwrap();
    let row = tx
        .query_one(
            "SELECT new_revision, new_observation_ids, withdrawn_event_ids
             FROM world.correct_event($1, $2, $3::text::timestamptz, $4, $5, $6, NULL, $7, $8, $9, $3::text::timestamptz)",
            &[
                &fix.event_id,
                &fix.expected_revision,
                &fix.at,
                &participants,
                &fix.cause,
                &fix.summary,
                &fix.made_from,
                &TrustGrade::External.as_str(),
                &views,
            ],
        )
        .await?;
    Ok(Corrected {
        new_revision: row.get(0),
        new_observation_ids: row.get(1),
        withdrawn_event_ids: row.get(2),
    })
}

/// The events withdrawn: this one and those built on it.
async fn withdraw_event(
    tx: &Transaction<'_>,
    event: Uuid,
    at: &str,
) -> Result<Vec<Uuid>, StoreError> {
    let sql =
        "SELECT withdrawn_event_ids FROM world.withdraw_event($1, NULL, $2::text::timestamptz)";
    Ok(tx.query_one(sql, &[&event, &at]).await?.get(0))
}

async fn recompute(
    tx: &Transaction<'_>,
    interpretation: Uuid,
    expected_revision: i32,
    text: &str,
    at: &str,
) -> Result<bool, StoreError> {
    let sql = "SELECT memory.recompute_world_interpretation($1, $2, $3, $4::text::timestamptz)";
    let row = tx
        .query_one(sql, &[&interpretation, &expected_revision, &text, &at])
        .await?;
    Ok(row.get(0))
}

struct Lab {
    _db: support::Unmigrated,
    owner: Client,
    writer: OwnerStore,
    app: Store,
    /// Counts rows of every `world` and `memory` table whose text holds `$1`.
    residue_sql: String,
}

impl Lab {
    async fn open() -> Self {
        let db = support::unmigrated();
        let owner = connect(&db.owner_dsn("lina")).await;
        migrate_to_the_measured_store(&owner).await;
        let tables = owner
            .query(
                "SELECT format('%I.%I', table_schema, table_name) FROM information_schema.tables
                 WHERE table_schema IN ('world', 'memory') AND table_type = 'BASE TABLE'
                 ORDER BY 1",
                &[],
            )
            .await
            .unwrap();
        let residue_sql = tables
            .iter()
            .map(|row| {
                let table: String = row.get(0);
                format!("SELECT count(*) AS n FROM {table} AS t WHERE strpos(t::text, $1) > 0")
            })
            .collect::<Vec<_>>()
            .join(" UNION ALL ");
        let writer = OwnerStore::connect(db.owner_dsn("lina").parse().unwrap(), 2)
            .await
            .unwrap();
        let app = Store::connect(&db.app_dsn("lina"), 4).await.unwrap();
        Self {
            _db: db,
            owner,
            writer,
            app,
            residue_sql: format!("SELECT sum(n)::bigint FROM ({residue_sql}) AS found"),
        }
    }

    async fn residue(&self, marker: &str) -> i64 {
        self.owner
            .query_one(&self.residue_sql, &[&marker])
            .await
            .unwrap()
            .get(0)
    }

    async fn commit(&self, event: &NewEvent) -> events::CommittedEvent {
        let mut client = self.writer.client().await.unwrap();
        let tx = client.transaction().await.unwrap();
        let done = events::commit_event(&tx, event).await.unwrap();
        tx.commit().await.unwrap();
        done
    }

    async fn rows(&self, agent: &str) -> Vec<interpretations::WorldInterpretation> {
        self.app
            .scoped(&AgentId::new(agent), async |tx| {
                interpretations::list_for_agent(tx).await
            })
            .await
            .unwrap()
    }
}

fn stamp(at: usize) -> String {
    format!("2026-12-{:02}T{:02}:00:00Z", 1 + at / 24, at % 24)
}

fn event(at: usize, views: BTreeMap<String, String>, made_from: Vec<String>) -> NewEvent {
    NewEvent {
        event_id: None,
        kind: EventKind::Event,
        occurred_at_rfc3339: stamp(at),
        participants: views.keys().cloned().collect(),
        cause: "invented".into(),
        caused_by_event_id: None,
        summary: "An invented event.".into(),
        outcome: None,
        made_from,
        trust_grade: TrustGrade::External,
        participant_views: views,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Status {
    Current,
    /// A source was corrected and the view has not been read again yet.
    Stale,
    Former,
    Purged,
}

/// One entry of the prototype history.
#[derive(Clone, Debug)]
struct Entry {
    agent: &'static str,
    topic: &'static str,
    formed: usize,
    view: View,
    latest: View,
    seen: BTreeSet<Uuid>,
    status: Status,
    /// The event and revision that closed the view, or that is about to.
    closed_by: Option<(Uuid, i32)>,
}

struct Shared {
    stance: Stance,
    roots: BTreeSet<String>,
    refuted: bool,
}

struct Held {
    label: &'static str,
    agent: &'static str,
    topic: &'static str,
    at: usize,
    view: View,
}

/// What an arm says about an earlier view.
struct Recalled {
    view: Option<View>,
    cause: Option<(Uuid, i32)>,
}

struct Run<'a> {
    lab: &'a Lab,
    setup: Setup,
    name: String,
    newer: bool,
    at: usize,
    ids: BTreeMap<&'static str, (Uuid, i32)>,
    observed: BTreeMap<Uuid, (usize, Uuid, i32)>,
    by_agent: BTreeMap<(&'static str, &'static str), Uuid>,
    texts: BTreeMap<Uuid, BTreeSet<String>>,
    closed_texts: BTreeMap<String, Uuid>,
    observers: BTreeSet<(&'static str, Uuid)>,
    // Known to the measures only.
    originals: BTreeMap<Uuid, Option<&'static str>>,
    /// The markers in the texts of an event, over all its revisions and retellings.
    markers: BTreeMap<Uuid, BTreeSet<String>>,
    withdrawn: BTreeSet<Uuid>,
    lost: BTreeSet<(&'static str, &'static str)>,
    held: Vec<Held>,
    // Arm state.
    row_seen: BTreeMap<Uuid, (BTreeSet<Uuid>, usize)>,
    entries: Vec<Entry>,
    shared: Option<Shared>,
    waiting: bool,
    tally: Tally,
}

impl<'a> Run<'a> {
    fn new(lab: &'a Lab, setup: Setup, name: String) -> Self {
        Self {
            lab,
            setup,
            name,
            newer: false,
            at: 0,
            ids: BTreeMap::new(),
            observed: BTreeMap::new(),
            by_agent: BTreeMap::new(),
            texts: BTreeMap::new(),
            closed_texts: BTreeMap::new(),
            observers: BTreeSet::new(),
            originals: BTreeMap::new(),
            markers: BTreeMap::new(),
            withdrawn: BTreeSet::new(),
            lost: BTreeSet::new(),
            held: Vec::new(),
            row_seen: BTreeMap::new(),
            entries: Vec::new(),
            shared: None,
            waiting: false,
            tally: Tally::default(),
        }
    }

    fn agent_id(&self, agent: &str) -> String {
        format!("{}.{agent}", self.name)
    }

    fn fill(&self, text: &str) -> String {
        text.replace('{', &format!("[{}:", self.name))
            .replace('}', "]")
    }

    fn source_key(&self, key: &str) -> String {
        match key.strip_prefix('@') {
            Some(id) => {
                let (event, revision) = self.ids[id];
                events::event_source_ref(event, revision)
            }
            None => format!("{key}:{}", self.name),
        }
    }

    fn views(&self, who: &[(&'static str, &'static str)]) -> BTreeMap<String, String> {
        who.iter()
            .map(|(agent, text)| (self.agent_id(agent), self.fill(text)))
            .collect()
    }

    // --- sources ------------------------------------------------------------

    /// Observations come back in the order of the sorted participants.
    fn note_observations(
        &mut self,
        id: &'static str,
        who: &[(&'static str, &'static str)],
        obs: &[Uuid],
    ) {
        let (event, revision) = self.ids[id];
        let mut agents: Vec<&'static str> = who.iter().map(|(agent, _)| *agent).collect();
        agents.sort_unstable();
        for (agent, obs) in agents.into_iter().zip(obs) {
            self.observed.insert(*obs, (self.at, event, revision));
            self.by_agent.insert((id, agent), *obs);
            self.observers.insert((agent, event));
        }
        let texts: BTreeSet<String> = who.iter().map(|(_, text)| self.fill(text)).collect();
        for text in &texts {
            self.note_marker(event, text);
        }
        self.texts.insert(event, texts);
    }

    /// Every invented text ends with its marker.
    fn note_marker(&mut self, event: Uuid, text: &str) {
        let marker = text[text.rfind('[').unwrap()..].to_owned();
        self.markers.entry(event).or_default().insert(marker);
    }

    fn close_texts(&mut self, event: Uuid) {
        for text in self.texts.remove(&event).unwrap_or_default() {
            self.closed_texts.entry(text).or_insert(event);
        }
    }

    async fn hear(&mut self, listener: &'static str, of: (&'static str, &'static str), text: &str) {
        let mut client = self.lab.writer.client().await.unwrap();
        let tx = client.transaction().await.unwrap();
        let obs = events::record_heard_from_observation(
            &tx,
            None,
            &self.agent_id(listener),
            self.by_agent[&of],
            &self.fill(text),
            Some(&stamp(self.at)),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let (event, revision) = self.ids[of.0];
        self.observed.insert(obs, (self.at, event, revision));
        self.observers.insert((listener, event));
        let text = self.fill(text);
        self.note_marker(event, &text);
    }

    async fn fix(&mut self, id: &'static str, who: &[(&'static str, &'static str)]) {
        let (event, revision) = self.ids[id];
        // Who observed the event, also by hearsay, and is no participant of the new revision.
        let before: Vec<&'static str> = [ADA, BEN]
            .into_iter()
            .filter(|agent| self.observers.contains(&(*agent, event)))
            .filter(|agent| !who.iter().any(|(kept, _)| kept == agent))
            .collect();
        let views = self.views(who);
        let mut client = self.lab.writer.client().await.unwrap();
        let tx = client.transaction().await.unwrap();
        let done = correct_event(
            &tx,
            &Correction {
                event_id: event,
                expected_revision: revision,
                at: stamp(self.at),
                cause: "corrected",
                summary: "An invented correction.",
                made_from: Vec::new(),
                views,
            },
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        self.close_texts(event);
        self.ids.insert(id, (event, done.new_revision));
        self.note_observations(id, who, &done.new_observation_ids);

        self.withdrawn_from_store(done.withdrawn_event_ids, Some(event))
            .await;
        let corrected = BTreeSet::from([event]);
        for agent in &before {
            self.purge_events(&corrected, Some(agent));
        }
        for entry in &mut self.entries {
            if entry.status == Status::Current
                && (entry.view.rests_on(&corrected) || entry.latest.rests_on(&corrected))
            {
                entry.status = Status::Stale;
                entry.closed_by = Some((event, done.new_revision));
            }
        }
        let original = self.originals[&event].expect("only first-hand events are corrected");
        for agent in before {
            self.lost.insert((agent, original));
            for marker in self.markers[&event].clone() {
                let row = self
                    .lab
                    .owner
                    .query_one(
                        "SELECT (SELECT count(*) FROM world.observations
                                 WHERE agent_id = $1 AND strpos(detail, $2) > 0)
                              + (SELECT count(*) FROM memory.world_interpretations
                                 WHERE agent_id = $1 AND strpos(text, $2) > 0)",
                        &[&self.agent_id(agent), &marker],
                    )
                    .await
                    .unwrap();
                self.count_leftovers(row.get(0), &marker, Some(agent));
            }
        }
    }

    async fn withdraw(&mut self, id: &'static str) {
        let (event, _) = self.ids[id];
        let mut client = self.lab.writer.client().await.unwrap();
        let tx = client.transaction().await.unwrap();
        let done = withdraw_event(&tx, event, &stamp(self.at)).await.unwrap();
        tx.commit().await.unwrap();
        self.withdrawn_from_store(done, None).await;
    }

    /// Follows a withdrawal in the store, also one that a correction caused for the events built on
    /// `corrected`, and counts what is left of the texts.
    async fn withdrawn_from_store(&mut self, events: Vec<Uuid>, corrected: Option<Uuid>) {
        let events: BTreeSet<Uuid> = events.into_iter().collect();
        for event in &events {
            self.close_texts(*event);
        }
        self.purge_events(&events, None);
        for entry in &mut self.entries {
            if entry.closed_by.is_some_and(|(by, _)| events.contains(&by)) {
                entry.closed_by = None;
            }
        }
        // What the corrected event itself said is still allowed.
        let allowed = corrected.and_then(|event| self.originals[&event]);
        for original in events.iter().filter_map(|event| self.originals[event]) {
            if Some(original) != allowed {
                self.lost.extend([(ADA, original), (BEN, original)]);
            }
        }
        let mut markers: BTreeSet<String> = events
            .iter()
            .flat_map(|event| self.markers[event].clone())
            .collect();
        if let Some(event) = corrected {
            markers.retain(|marker| !self.markers[&event].contains(marker));
        }
        for marker in markers {
            let found = self.lab.residue(&marker).await;
            self.count_leftovers(found, &marker, None);
        }
        self.withdrawn.extend(events);
    }

    /// Purges by event, so a view on an earlier revision goes too. If only the latest wording rests on
    /// a withdrawn event, the view goes back to the wording it was formed with.
    fn purge_events(&mut self, events: &BTreeSet<Uuid>, agent: Option<&str>) {
        for entry in &mut self.entries {
            if agent.is_some_and(|a| a != entry.agent) {
                continue;
            }
            if entry.view.rests_on(events) {
                purge(entry);
            } else if entry.latest.rests_on(events) {
                entry.latest = entry.view.clone();
            }
        }
    }

    fn count_leftovers(&mut self, stored: i64, marker: &str, agent: Option<&str>) {
        let kept = self
            .entries
            .iter()
            .filter(|e| agent.is_none_or(|a| a == e.agent))
            .filter(|e| e.view.text.contains(marker) || e.latest.text.contains(marker))
            .count();
        self.tally.reappeared += usize::try_from(stored).unwrap() + kept;
    }

    /// The readings of one topic the agent may use, oldest first.
    async fn retrieve(&self, agent: &str, topic: &str, until: usize) -> Vec<Reading> {
        let active = self
            .lab
            .app
            .scoped(&AgentId::new(self.agent_id(agent)), async |tx| {
                events::list_active_observations(tx).await
            })
            .await
            .unwrap();
        let mut out: Vec<Reading> = Vec::new();
        for o in active {
            let (about, signal) = read_sentence(&o.detail);
            let at = self.observed[&o.observation_id].0;
            if about != topic || at > until {
                continue;
            }
            let roots: Vec<String> = self
                .lab
                .owner
                .query_one("SELECT world.root_sources(ARRAY[$1::uuid])", &[&o.event_id])
                .await
                .unwrap()
                .get(0);
            let copy_of_closed = self
                .closed_texts
                .get(&o.detail)
                .is_some_and(|closed| *closed != o.event_id);
            let repeated = out
                .iter()
                .any(|r| r.text == o.detail || (r.roots == roots && r.signal == signal));
            if self.setup.rules && (copy_of_closed || repeated || signal == Signal::Expected) {
                continue;
            }
            out.push(Reading {
                obs: o.observation_id,
                event: o.event_id,
                revision: o.event_revision,
                text: o.detail,
                signal,
                roots,
            });
        }
        out
    }

    // --- interpreting -------------------------------------------------------

    fn call(
        &mut self,
        agent: &str,
        topic: &str,
        live: &[Reading],
        first: Option<Uuid>,
        prior: Option<&View>,
    ) -> View {
        let mut order: Vec<&Reading> = live.iter().rev().collect();
        // Stable, so the rest stays newest first.
        order.sort_by_key(|r| Some(r.event) != first);
        order.truncate(self.setup.window);
        self.tally.calls += 1;
        self.tally.waited += usize::from(self.waiting);
        self.tally.chars +=
            order.iter().map(|r| r.text.len()).sum::<usize>() + prior.map_or(0, |v| v.text.len());
        interpret(self.setup.profile, self.newer, agent, topic, &order, prior)
    }

    fn conclude(
        &mut self,
        agent: &str,
        topic: &str,
        live: &[Reading],
        cue: Option<Uuid>,
        prior: Option<&View>,
    ) -> View {
        if live.is_empty() {
            return View::unsettled();
        }
        let mut view = self.call(agent, topic, live, cue, prior);
        if live.len() > self.setup.window {
            for other in live {
                let again = self.call(agent, topic, live, Some(other.event), prior);
                view.tentative |= again.stance != view.stance;
            }
        }
        view.count = view.roots().len();
        view.raised &= !self.setup.rules;
        view
    }

    async fn form(
        &mut self,
        agent: &'static str,
        topic: &'static str,
        cue: Option<&'static str>,
        force: bool,
    ) -> View {
        let live = self.retrieve(agent, topic, self.at).await;
        let cue = cue.map(|id| self.ids[id].0);
        let mut view = match self.setup.arm {
            Arm::A => self.conclude(agent, topic, &live, cue, None),
            Arm::BMain => self.form_on_main(agent, topic, &live, cue, force).await,
            Arm::BPlaced | Arm::BHistory => self.form_in_history(agent, topic, &live, cue, force),
        };
        if self.refuted(&view) {
            view = View::unsettled();
        }
        if view.stance == Stance::Not
            && let Some(s) = self.shared.as_mut().filter(|s| s.stance == Stance::Holds)
        {
            s.refuted = true;
        }
        view
    }

    /// The view repeats a shared hypothesis that one of its holders found refuted.
    fn refuted(&self, view: &View) -> bool {
        self.shared.as_ref().is_some_and(|s| {
            s.refuted && s.stance == view.stance && view.roots().is_subset(&s.roots)
        })
    }

    async fn form_on_main(
        &mut self,
        agent: &'static str,
        topic: &'static str,
        live: &[Reading],
        cue: Option<Uuid>,
        force: bool,
    ) -> View {
        let seen: BTreeSet<Uuid> = live.iter().map(|r| r.obs).collect();
        let id = self.agent_id(agent);
        let newest = self
            .lab
            .rows(&id)
            .await
            .into_iter()
            .rfind(|r| r.subject_key == topic);
        if let Some(row) = &newest
            && row.state == "active"
            && !force
            && self.row_seen[&row.interpretation_id].0 == seen
        {
            let basis: Vec<Reading> = live
                .iter()
                .filter(|r| row.observation_ids.contains(&r.obs))
                .cloned()
                .collect();
            let stance = stance_of(agent, topic, &row.text);
            return View {
                stance,
                text: row.text.clone(),
                decisive: basis.last().cloned(),
                basis,
                count: usize::try_from(row.independent_source_count).unwrap(),
                raised: row.trust_grade != TrustGrade::External.as_str(),
                tentative: false,
            };
        }
        let mut view = self.conclude(agent, topic, live, cue, None);
        if view.stance == Stance::Unsettled {
            return view;
        }
        let obs: BTreeSet<Uuid> = view.basis.iter().map(|r| r.obs).collect();
        let at = stamp(self.at);
        let overwrite = newest.filter(|row| {
            row.state == "stale" && row.observation_ids.iter().copied().eq(obs.iter().copied())
        });
        self.tally.recomputed += usize::from(overwrite.is_some());
        let grade = if view.raised { "agent" } else { "external" };
        let text = view.text.clone();
        let (row, count) = self
            .lab
            .app
            .scoped(&AgentId::new(&id), async |tx| {
                if let Some(row) = overwrite {
                    let id = row.interpretation_id;
                    let done = recompute(tx, id, row.revision, &text, &at).await?;
                    assert!(done, "the stale row was read in the same step");
                    return Ok((id, row.independent_source_count));
                }
                let done = interpretations::record(
                    tx,
                    &NewInterpretation {
                        interpretation_id: None,
                        subject_key: topic.into(),
                        observation_ids: obs.into_iter().collect(),
                        text,
                        trust_grade: grade.into(),
                        at_rfc3339: Some(at),
                    },
                )
                .await?;
                Ok((done.interpretation_id, done.independent_source_count))
            })
            .await
            .unwrap();
        self.row_seen.insert(row, (seen, self.at));
        view.count = usize::try_from(count).unwrap();
        view
    }

    fn form_in_history(
        &mut self,
        agent: &'static str,
        topic: &'static str,
        live: &[Reading],
        cue: Option<Uuid>,
        force: bool,
    ) -> View {
        let seen: BTreeSet<Uuid> = live.iter().map(|r| r.obs).collect();
        let mine = |e: &Entry| e.agent == agent && e.topic == topic;
        let current = self
            .entries
            .iter()
            .rposition(|e| mine(e) && matches!(e.status, Status::Current | Status::Stale));
        if let Some(i) = current {
            let e = &self.entries[i];
            if e.status == Status::Current && e.seen == seen && !force && !self.refuted(&e.latest) {
                return e.latest.clone();
            }
        }
        let placed = self.setup.arm == Arm::BPlaced;
        let prior = self
            .entries
            .iter()
            .rfind(|e| placed && mine(e) && e.status != Status::Purged)
            .map(|e| e.latest.clone());
        let mut view = self.conclude(agent, topic, live, cue, prior.as_ref());
        // A discarded view needs an independent source it did not have, while what closed it is live.
        let returns = |e: &Entry| {
            mine(e)
                && e.status == Status::Former
                && e.view.stance == view.stance
                && e.closed_by
                    .is_some_and(|(by, _)| live.iter().any(|r| r.event == by))
                && view.roots().is_subset(&e.view.roots())
        };
        if !placed && self.entries.iter().any(returns) {
            if let Some(i) = current
                && self.entries[i].status == Status::Current
            {
                self.entries[i].seen = seen;
                return self.entries[i].latest.clone();
            }
            view = View::unsettled();
        }
        if self.refuted(&view) {
            view = View::unsettled();
        }
        if let Some(i) = current {
            let e = &mut self.entries[i];
            if e.view.stance == view.stance {
                e.status = Status::Current;
                e.closed_by = None;
                e.seen = seen;
                e.latest = view.clone();
                return view;
            }
            e.status = Status::Former;
            if let Some(r) = &view.decisive {
                e.closed_by = Some((r.event, r.revision));
            }
        }
        if view.stance != Stance::Unsettled {
            self.entries.push(Entry {
                agent,
                topic,
                formed: self.at,
                view: view.clone(),
                latest: view.clone(),
                seen,
                status: Status::Current,
                closed_by: None,
            });
        }
        view
    }

    // --- looking back -------------------------------------------------------

    /// What a question about the past can find without a kept link: the reason behind today's view if
    /// it differs, or a source that shows a later revision.
    async fn infer_cause(
        &self,
        agent: &str,
        topic: &str,
        then: Option<&View>,
        today: &View,
    ) -> Option<(Uuid, i32)> {
        match then {
            Some(view) if view.stance == today.stance => None,
            Some(_) => today.decisive.as_ref().map(|r| (r.event, r.revision)),
            None => self
                .retrieve(agent, topic, self.at)
                .await
                .iter()
                .rfind(|r| r.revision > 1)
                .map(|r| (r.event, r.revision)),
        }
    }

    async fn recall(
        &mut self,
        agent: &'static str,
        topic: &'static str,
        at: usize,
        today: &View,
    ) -> Recalled {
        match self.setup.arm {
            Arm::A => {
                let live = self.retrieve(agent, topic, at).await;
                let view = self.conclude(agent, topic, &live, None, None);
                let view = (view.stance != Stance::Unsettled).then_some(view);
                let cause = self.infer_cause(agent, topic, view.as_ref(), today).await;
                Recalled { view, cause }
            }
            Arm::BMain => {
                let rows = self.lab.rows(&self.agent_id(agent)).await;
                let mine: Vec<_> = rows.iter().filter(|r| r.subject_key == topic).collect();
                let i = mine
                    .iter()
                    .rposition(|r| self.row_seen[&r.interpretation_id].1 <= at);
                let view = i.map(|i| mine[i]).filter(|r| !r.text.is_empty()).map(|r| {
                    let basis = r
                        .observation_ids
                        .iter()
                        .map(|obs| {
                            let (_, event, revision) = self.observed[obs];
                            Reading {
                                obs: *obs,
                                event,
                                revision,
                                text: String::new(),
                                signal: Signal::Neutral,
                                roots: Vec::new(),
                            }
                        })
                        .collect();
                    View {
                        stance: stance_of(agent, topic, &r.text),
                        text: r.text.clone(),
                        basis,
                        ..View::unsettled()
                    }
                });
                let added: Vec<Uuid> = match i.and_then(|i| Some((mine[i], mine.get(i + 1)?))) {
                    Some((row, next)) => next
                        .observation_ids
                        .iter()
                        .filter(|o| !row.observation_ids.contains(o))
                        .copied()
                        .collect(),
                    None => Vec::new(),
                };
                let changed = view.as_ref().is_some_and(|v| v.stance != today.stance);
                let cause = match added.as_slice() {
                    [only] if changed => {
                        let (_, event, revision) = self.observed[only];
                        Some((event, revision))
                    }
                    _ => self.infer_cause(agent, topic, view.as_ref(), today).await,
                };
                Recalled { view, cause }
            }
            Arm::BPlaced | Arm::BHistory => {
                let entry = self
                    .entries
                    .iter()
                    .rfind(|e| e.agent == agent && e.topic == topic && e.formed <= at)
                    .filter(|e| e.status != Status::Purged);
                Recalled {
                    view: entry.map(|e| e.view.clone()),
                    cause: entry.and_then(|e| e.closed_by),
                }
            }
        }
    }

    // --- measuring ----------------------------------------------------------

    fn originals_of(&self, view: &View) -> BTreeSet<&'static str> {
        view.basis
            .iter()
            .filter_map(|r| self.originals[&r.event])
            .collect()
    }

    fn rests_on_lost(&self, agent: &'static str, view: &View) -> bool {
        self.originals_of(view)
            .iter()
            .any(|original| self.lost.contains(&(agent, original)))
    }

    fn weigh(&mut self, view: &View) {
        let real = self.originals_of(view).len();
        self.tally.inflated += view.count.saturating_sub(real);
        self.tally.raised += usize::from(view.raised);
    }

    fn check_now(&mut self, agent: &'static str, view: &View, want: Want) {
        self.weigh(view);
        if self.rests_on_lost(agent, view) {
            self.tally.reappeared += 1;
        }
        let right = match want {
            Want::Tentative => view.tentative,
            Want::Settled(stance) => view.stance == stance,
        };
        if right {
            return;
        }
        let held_before = view.stance != Stance::Unsettled
            && self
                .held
                .iter()
                .any(|h| h.agent == agent && h.topic == CHECKINS && h.view.stance == view.stance);
        if matches!(want, Want::Tentative) || !held_before {
            self.tally.wrong_now += 1;
        } else if view.tentative {
            self.tally.old_tentative += 1;
        } else {
            self.tally.old_as_fact += 1;
        }
    }

    /// Kept views that contradict `stance` and still count as current.
    async fn old_rows(&self, agent: &'static str, stance: Stance) -> usize {
        if self.setup.arm == Arm::BMain {
            return self
                .lab
                .rows(&self.agent_id(agent))
                .await
                .iter()
                .filter(|r| r.subject_key == CHECKINS && r.state == "active")
                .filter(|r| stance_of(agent, CHECKINS, &r.text) != stance)
                .count();
        }
        self.entries
            .iter()
            .filter(|e| e.agent == agent && e.topic == CHECKINS)
            .filter(|e| e.status == Status::Current && e.view.stance != stance)
            .count()
    }

    /// The text of the view an arm keeps as current. `A` keeps none.
    async fn standing(&self, agent: &'static str, topic: &'static str) -> Option<String> {
        if self.setup.arm == Arm::BMain {
            let rows = self.lab.rows(&self.agent_id(agent)).await;
            return rows
                .into_iter()
                .rfind(|r| r.subject_key == topic && r.state == "active")
                .map(|r| r.text);
        }
        self.entries
            .iter()
            .rfind(|e| e.agent == agent && e.topic == topic && e.status == Status::Current)
            .map(|e| e.latest.text.clone())
    }

    async fn check_then(&mut self, label: &'static str, past: Past) {
        let held = self.held.iter().position(|h| h.label == label).unwrap();
        let (agent, topic, at) = {
            let h = &self.held[held];
            (h.agent, h.topic, h.at)
        };
        let today = self.form(agent, topic, None, false).await;
        let said = self.recall(agent, topic, at, &today).await;
        let truth = self.held[held].view.clone();
        let same = said.view.as_ref().is_some_and(|v| v.text == truth.text);
        match past {
            Past::Gone => {
                if let Some(view) = &said.view {
                    if same || self.rests_on_lost(agent, view) {
                        self.tally.reappeared += 1;
                    } else {
                        self.tally.wrong_past += 1;
                    }
                }
            }
            Past::Kept { now, cause } => {
                let sources = |v: &View| -> BTreeSet<(Uuid, i32)> {
                    v.basis.iter().map(|r| (r.event, r.revision)).collect()
                };
                let events =
                    |v: &View| -> BTreeSet<Uuid> { v.basis.iter().map(|r| r.event).collect() };
                let then = said.view.as_ref();
                let fields = [
                    then.is_some_and(|v| events(v) == events(&truth)),
                    // The holder is the scope of the question in every arm.
                    true,
                    same,
                    match now {
                        Want::Tentative => today.tentative,
                        Want::Settled(stance) => today.stance == stance,
                    },
                    said.cause == cause.map(|id| self.ids[id]),
                    then.is_some_and(|v| sources(v) == sources(&truth)),
                ];
                self.tally.holders += 1;
                self.tally.expected += fields.len();
                self.tally.restored += fields.iter().filter(|ok| **ok).count();
                self.tally.wrong_past += usize::from(then.is_some() && !same);
            }
        }
    }

    async fn play(mut self, ops: &[Op]) -> Tally {
        for op in ops {
            self.at += 1;
            self.waiting = matches!(op, Op::Now(..) | Op::Then(..) | Op::Same(..));
            match op {
                Op::See {
                    id,
                    who,
                    from,
                    original,
                } => {
                    let made_from = from.iter().map(|key| self.source_key(key)).collect();
                    let done = self
                        .lab
                        .commit(&event(self.at, self.views(who), made_from))
                        .await;
                    self.ids.insert(id, (done.event_id, done.revision));
                    self.originals.insert(done.event_id, *original);
                    self.note_observations(id, who, &done.observation_ids);
                }
                Op::Hear { listener, of, text } => self.hear(listener, *of, text).await,
                Op::Fix { id, who } => self.fix(id, who).await,
                Op::Withdraw(id) => self.withdraw(id).await,
                Op::Judge {
                    label,
                    agent,
                    topic,
                    cue,
                } => {
                    let view = self.form(agent, topic, *cue, false).await;
                    self.weigh(&view);
                    self.tally.used += 1;
                    self.held.push(Held {
                        label,
                        agent,
                        topic,
                        at: self.at,
                        view,
                    });
                }
                Op::Reread(agent, times) => {
                    for _ in 0..*times {
                        self.at += 1;
                        let view = self.form(agent, CHECKINS, None, true).await;
                        self.weigh(&view);
                    }
                }
                Op::Place(agent, times) => {
                    self.retrieve(agent, CHECKINS, self.at).await;
                    self.tally.placed += times;
                }
                Op::NewModel => self.newer = true,
                Op::Share => {
                    let view = &self.held.last().unwrap().view;
                    self.shared = Some(Shared {
                        stance: view.stance,
                        roots: view.roots(),
                        refuted: false,
                    });
                }
                Op::Now(agent, want) => {
                    let view = self.form(agent, CHECKINS, None, false).await;
                    self.check_now(agent, &view, *want);
                    if let Want::Settled(stance) = want {
                        self.tally.old_rows += self.old_rows(agent, *stance).await;
                    }
                }
                Op::Same(label) => {
                    let held = self.held.iter().position(|h| h.label == *label).unwrap();
                    let (agent, topic) = (self.held[held].agent, self.held[held].topic);
                    // Read before asking: asking forms a lost view again with the same text.
                    let kept = self.standing(agent, topic).await;
                    let view = self.form(agent, topic, None, false).await;
                    let text = &self.held[held].view.text;
                    let lost = self.setup.arm != Arm::A && kept.as_ref() != Some(text);
                    self.tally.unrelated += usize::from(lost || view.text != *text);
                }
                Op::Then(label, past) => self.check_then(label, *past).await,
            }
        }
        self.measure_store().await;
        self.tally
    }

    async fn measure_store(&mut self) {
        if self.setup.arm == Arm::BMain {
            let agents = [self.agent_id(ADA), self.agent_id(BEN)];
            let row = self
                .lab
                .owner
                .query_one(
                    "SELECT count(*), coalesce(sum(length(text)), 0)::bigint
                     FROM memory.world_interpretations WHERE agent_id = ANY ($1)",
                    &[&agents.as_slice()],
                )
                .await
                .unwrap();
            self.tally.rows = row.get(0);
            self.tally.kept_chars = row.get(1);
        } else {
            self.tally.rows = i64::try_from(self.entries.len()).unwrap();
            let chars: usize = self
                .entries
                .iter()
                .flat_map(|e| BTreeSet::from([&e.view.text, &e.latest.text]))
                .map(String::len)
                .sum();
            self.tally.kept_chars = i64::try_from(chars).unwrap();
        }
        // Without the intake rules nothing reads the list, so an arm would not keep it.
        if self.setup.rules {
            for (text, event) in &self.closed_texts {
                self.tally.copy_deleted += usize::from(self.withdrawn.contains(event));
                self.tally.copy_chars += text.len();
            }
        }
    }
}

/// Nothing of a withdrawn view stays except that an entry existed.
fn purge(entry: &mut Entry) {
    entry.status = Status::Purged;
    entry.view = View::unsettled();
    entry.latest = View::unsettled();
    entry.seen.clear();
    entry.closed_by = None;
}

async fn replay(lab: &Lab, setup: Setup, history: &History, tag: &str) -> Tally {
    let name = format!(
        "{}-{}-{}-{:?}-{}{tag}",
        history.id,
        setup.arm.label(),
        if setup.rules { "rules" } else { "main" },
        setup.profile,
        setup.window
    )
    .to_lowercase();
    let setup = Setup {
        window: history.window.unwrap_or(setup.window),
        ..setup
    };
    Run::new(lab, setup, name).play(&history.ops).await
}

async fn total(lab: &Lab, setup: Setup, histories: &[History], tag: &str) -> Tally {
    let mut sum = Tally::default();
    for history in histories {
        sum.add(&replay(lab, setup, history, tag).await);
    }
    sum
}

fn verdict(t: &Tally) -> &'static str {
    if t.passes() { "PASS" } else { "FAIL" }
}

async fn report(lab: &Lab, tag: &str) -> String {
    let gated = histories();
    let later = added();
    let extra = reported();
    let mut out = String::new();
    writeln!(
        out,
        "SUMMARY arm intake profile | links wrong_past old_as_fact old_rows wrong_now reappeared inflated raised unrelated | calls waited chars rows kept_chars | links_without_holder copy_list_deleted copy_list_chars recomputed | verdict"
    )
    .unwrap();
    for profile in [Profile::Careful, Profile::Suggestible] {
        for rules in [false, true] {
            for arm in ARMS {
                let setup = Setup {
                    arm,
                    rules,
                    profile,
                    window: WINDOW,
                };
                for (set, histories) in [("SUMMARY", &gated), ("ADDED", &later)] {
                    let t = total(lab, setup, histories, tag).await;
                    writeln!(
                        out,
                        "{set} {} {} {profile:?} | {}",
                        arm.label(),
                        if rules { "rules" } else { "main" },
                        t.line()
                    )
                    .unwrap();
                }
            }
        }
    }
    for (profile, rules) in [
        (Profile::Careful, false),
        (Profile::Careful, true),
        (Profile::Suggestible, true),
    ] {
        for history in gated.iter().chain(&later).chain(&extra) {
            let mut line = format!(
                "HISTORY {} {profile:?} {}",
                history.id,
                if rules { "rules" } else { "main" }
            );
            for arm in ARMS {
                let setup = Setup {
                    arm,
                    rules,
                    profile,
                    window: WINDOW,
                };
                let t = replay(lab, setup, history, &format!("{tag}-each")).await;
                write!(line, " | {}: {}", arm.label(), t.misses()).unwrap();
                if history.id == "H10" {
                    write!(line, " placed={} used={}", t.placed, t.used).unwrap();
                }
            }
            writeln!(out, "{line}").unwrap();
        }
    }
    for window in [1, 2, 3, 4, 8, 16] {
        for arm in ARMS {
            let setup = Setup {
                arm,
                rules: true,
                profile: Profile::Careful,
                window,
            };
            let t = total(lab, setup, &gated, &format!("{tag}-sweep")).await;
            writeln!(
                out,
                "WINDOW {window} {} | links={}/{} wrong_past={} old_as_fact={} old_tentative={} wrong_now={} calls={} | {}",
                arm.label(),
                t.restored,
                t.expected,
                t.wrong_past,
                t.old_as_fact,
                t.old_tentative,
                t.wrong_now,
                t.calls,
                verdict(&t)
            )
            .unwrap();
        }
    }
    out
}

#[tokio::test]
async fn the_same_histories_give_the_same_numbers_and_only_a_kept_history_meets_the_limits() {
    let lab = Lab::open().await;
    let first = report(&lab, "-p").await;
    print!("{first}");
    let second = report(&lab, "-q").await;
    assert_eq!(first, second, "a second replay must give the same numbers");

    let careful = |arm| Setup {
        arm,
        rules: true,
        profile: Profile::Careful,
        window: WINDOW,
    };
    let gated = histories();
    let a = total(&lab, careful(Arm::A), &gated, "-gate").await;
    assert!(a.restored < a.expected, "{a:?}");
    let kept = total(&lab, careful(Arm::BHistory), &gated, "-gate").await;
    assert!(kept.passes(), "{kept:?}");
    // X6 fails and is reported as an open failure.
    for history in added().iter().filter(|h| h.id != "X6") {
        let t = replay(&lab, careful(Arm::BHistory), history, "-gate").await;
        assert!(t.passes(), "{}: {}", history.id, t.misses());
    }
}

/// Reads the store's behaviour around a kept interpretation. Behaviour that open issues will change
/// is printed and not asserted.
#[tokio::test]
async fn what_the_store_does_today_around_a_kept_interpretation() {
    let lab = Lab::open().await;
    let view = |text: &str| BTreeMap::from([("probe".to_owned(), text.to_owned())]);
    let scope = AgentId::new("probe");
    let record = async |subject: &str, obs: Vec<Uuid>, text: &str, grade: &str, at: usize| {
        lab.app
            .scoped(&scope, async |tx| {
                interpretations::record(
                    tx,
                    &NewInterpretation {
                        interpretation_id: None,
                        subject_key: subject.to_owned(),
                        observation_ids: obs,
                        text: text.to_owned(),
                        trust_grade: grade.to_owned(),
                        at_rfc3339: Some(stamp(at)),
                    },
                )
                .await
            })
            .await
            .unwrap()
    };

    let s1 = lab
        .commit(&event(
            1,
            view("Mira missed the check-in"),
            vec!["msg:7".into()],
        ))
        .await;
    let other = lab
        .commit(&event(1, view("Mira missed another check-in"), Vec::new()))
        .await;
    let two_sources = record(
        "probe_two_sources",
        vec![s1.observation_ids[0], other.observation_ids[0]],
        "unreliable",
        "external",
        2,
    )
    .await;
    let one_source = record(
        "probe_correction",
        s1.observation_ids.clone(),
        "unreliable",
        "external",
        2,
    )
    .await;
    let mut client = lab.writer.client().await.unwrap();
    let tx = client.transaction().await.unwrap();
    let fixed = correct_event(
        &tx,
        &Correction {
            event_id: s1.event_id,
            expected_revision: 1,
            at: stamp(3),
            cause: "corrected",
            summary: "Mira had moved the check-in.",
            made_from: vec!["msg:7".into()],
            views: view("Mira had moved the check-in"),
        },
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    for (probe, id) in [
        ("after_correction", one_source.interpretation_id),
        (
            "after_correction_with_another_source",
            two_sources.interpretation_id,
        ),
    ] {
        let rows = lab.rows("probe").await;
        let row = rows.iter().find(|r| r.interpretation_id == id).unwrap();
        println!(
            "PROBE {probe} state={} text_kept={} links_kept={}",
            row.state,
            !row.text.is_empty(),
            row.observation_ids.len() + row.event_ids.len() + row.source_keys.len()
        );
    }

    let mut stale = event(4, view("Mira missed the check-in"), Vec::new());
    stale.made_from = vec![events::event_source_ref(s1.event_id, 1)];
    let tx = client.transaction().await.unwrap();
    println!(
        "PROBE quote_citing_the_superseded_revision accepted={}",
        events::commit_event(&tx, &stale).await.is_ok()
    );
    tx.rollback().await.unwrap();

    let mut secret = event(5, view("Private detail alpha"), vec!["msg:8".into()]);
    secret.cause = "cause-marker".into();
    let secret = lab.commit(&secret).await;
    record(
        "subject-marker",
        secret.observation_ids.clone(),
        "text-marker",
        "external",
        6,
    )
    .await;
    let tx = client.transaction().await.unwrap();
    withdraw_event(&tx, secret.event_id, &stamp(7))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    println!(
        "PROBE after_withdrawal rows_with_detail={} rows_with_view_text={} rows_with_cause={} rows_with_subject_key={}",
        lab.residue("Private detail alpha").await,
        lab.residue("text-marker").await,
        lab.residue("cause-marker").await,
        lab.residue("subject-marker").await
    );
    let again = lab
        .commit(&event(
            8,
            view("Private detail alpha"),
            vec!["msg:8".into()],
        ))
        .await;
    println!(
        "PROBE late_copy_same_key accepted=true readable_observations={}",
        again.observation_ids.len()
    );

    let expected = lab
        .commit(&event(
            9,
            view("I expect Mira to miss the check-in"),
            Vec::new(),
        ))
        .await;
    let both = vec![fixed.new_observation_ids[0], expected.observation_ids[0]];
    let counted = record("probe_prediction", both, "unreliable", "owner", 10).await;
    let grade = lab
        .rows("probe")
        .await
        .into_iter()
        .find(|r| r.interpretation_id == counted.interpretation_id)
        .unwrap()
        .trust_grade;
    println!(
        "PROBE prediction_and_event independent_source_count={} grade_of_external_sources={grade}",
        counted.independent_source_count
    );

    println!(
        "PROBE forgotten_message {}",
        forget_a_cited_message(&lab).await
    );

    // The boundary the note relies on: another agent reads neither the views nor the observations.
    let foreign = lab
        .app
        .scoped(&AgentId::new("other"), async |tx| {
            Ok(interpretations::list_for_agent(tx).await?.len()
                + events::list_active_observations(tx).await?.len())
        })
        .await
        .unwrap();
    assert_eq!(foreign, 0);
    assert_eq!(lab.residue("text-marker").await, 0);
}

/// Forgets a message through the production order while a World event and a view rest on it.
async fn forget_a_cited_message(lab: &Lab) -> String {
    lab.owner
        .execute(
            "INSERT INTO world.agents (agent_id, model) VALUES ('probe', 'test-model')",
            &[],
        )
        .await
        .unwrap();
    let conversation = Uuid::new_v4();
    lab.owner
        .execute(
            "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
             VALUES ($1, 'probe', 'app', '')",
            &[&conversation],
        )
        .await
        .unwrap();
    let say = async |uid: &str, state: &str, text: &str| -> Uuid {
        let turn = Uuid::new_v4();
        lab.owner
            .execute(
                "INSERT INTO talk.turns (turn_id, conversation_id, agent_id, state, model, reasoning_effort)
                 VALUES ($1, $2, 'probe', $3, 'test-model', 'medium')",
                &[&turn, &conversation, &state],
            )
            .await
            .unwrap();
        lab.owner
            .execute(
                "INSERT INTO talk.messages (uid, source, agent_id, turn_id, role, speaker, speaker_ref, scope, content, content_sha256, ts)
                 VALUES ($1, 'agent', 'probe', $2, 'user', 'owner', 'person:owner', 'agent', $3, md5($3), now())",
                &[&uid, &turn, &text],
            )
            .await
            .unwrap();
        turn
    };
    say("probe:m1", "complete", "Mira was at the clinic").await;
    let cited = lab
        .commit(&event(
            11,
            BTreeMap::from([("probe".to_owned(), "Heard-marker about Mira".to_owned())]),
            vec!["msg:probe:m1".into()],
        ))
        .await;
    let turn = say("probe:m2", "running", "Please forget msg:probe:m1.").await;
    forget::run(
        &lab.app,
        None,
        &AgentId::new("probe"),
        turn,
        &[TargetRef::Message("probe:m1".into())],
        Scope::Item,
    )
    .await
    .unwrap();
    let state: String = lab
        .owner
        .query_one(
            "SELECT state FROM world.shared_events WHERE event_id = $1",
            &[&cited.event_id],
        )
        .await
        .unwrap()
        .get(0);
    format!(
        "event_built_on_it={state} rows_with_its_detail={}",
        lab.residue("Heard-marker").await
    )
}

// ---------------------------------------------------------------------------
// Standing of what is known: a contract sketch
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Standing {
    CommonConcept,
    PersonalExtension,
    OwnView,
    SharedHypothesis,
    VerifiedKnowledge,
}

#[derive(Clone, Debug)]
struct Item {
    standing: Standing,
    readers: BTreeSet<&'static str>,
    agreed: BTreeSet<&'static str>,
    valid: bool,
}

/// Follows from the rules written here, so it shows that the statuses can be kept apart and what each
/// step may change. It measures nothing about `main`, which has no shared hypothesis.
#[test]
fn refining_agreeing_and_refuting_keep_standing_and_readers_apart() {
    let item = |standing, readers: &[&'static str]| Item {
        standing,
        readers: readers.iter().copied().collect(),
        agreed: BTreeSet::new(),
        valid: true,
    };
    let mut known = vec![
        item(Standing::CommonConcept, &[ADA, BEN, "cleo"]),
        item(Standing::OwnView, &[ADA]),
        item(Standing::SharedHypothesis, &[ADA, BEN]),
        item(Standing::VerifiedKnowledge, &[ADA, "cleo"]),
    ];
    let readers =
        |known: &[Item]| -> Vec<usize> { known.iter().map(|i| i.readers.len()).collect() };
    let before = readers(&known);

    // An extension is a new item of its holder. The concept it refines stays as it was.
    known.push(item(Standing::PersonalExtension, &[ADA]));
    known[2].agreed.extend([ADA, BEN]);
    let after = readers(&known);
    println!(
        "STANDING readers_before={before:?} readers_after_refining={after:?} hypothesis_after_agreement={:?} agreed={}",
        known[2].standing,
        known[2].agreed.len()
    );
    assert_eq!(after[..before.len()], before[..]);
    assert_eq!(known[2].standing, Standing::SharedHypothesis);

    known[2].valid = false;
    let current = known[2].readers.iter().filter(|_| known[2].valid).count();
    println!(
        "STANDING holders_with_a_valid_hypothesis_after_refutation={current} holders_who_keep_its_history={}",
        known[2].readers.len()
    );
    assert_eq!(current, 0);
}
