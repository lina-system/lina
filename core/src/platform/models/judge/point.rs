//! The decision points: a closed list, each with its answers, its default and its bound (lina#176).

use std::fmt;

macro_rules! points {
    ($($variant:ident $name:literal),* $(,)?) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum Point { $($variant),* }

        impl Point {
            pub const ALL: &[Point] = &[$(Point::$variant),*];

            pub fn name(self) -> &'static str {
                match self { $(Point::$variant => $name),* }
            }

            /// What the judge is told at this point: the question, and what each answer means.
            pub(crate) fn prompt(self) -> &'static str {
                match self { $(Point::$variant => include_str!(concat!("prompts/", $name, ".md"))),* }
            }
        }
    };
}

points! {
    Playbook "playbook",
    OutwardAct "outward_act",
    Stall "stall",
    StandingRule "standing_rule",
    Correction "correction",
    ExtractionGate "extraction_gate",
    Retry "retry",
    Injection "injection",
    Refusal "refusal",
    ConflictPick "conflict_pick",
    SourceTrust "source_trust",
    NotifyOrWait "notify_or_wait",
    Routing "routing",
    Escalation "escalation",
    AskOrProceed "ask_or_proceed",
    MidRunMessage "mid_run_message",
    Owner "owner",
    NumberMatch "number_match",
    OutwardContent "outward_content",
    BriefComplete "brief_complete",
    Evidence "evidence",
    MayDelay "may_delay",
    RequestDone "request_done",
    BondReply "bond_reply",
    QuarrelLeak "quarrel_leak",
    MoreOwed "more_owed",
}

impl fmt::Display for Point {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

pub enum Answers {
    /// The same words in every case. Under `Bound::Careful` they run from the least careful to the most.
    Fixed(&'static [&'static str]),
    /// These words, of which a case lists the ones open to it: the kinds of worker a node can start.
    Open(&'static [&'static str]),
    /// The names a case lists: the playbooks of a kit, the agents and goals a message can be for.
    Listed,
}

pub enum DefaultOf {
    /// The same answer in every case, so that no caller can pass another.
    Fixed(&'static str),
    /// The caller's own decision for the case, made before it asks; the words say whose it is.
    Caller(&'static str),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Bound {
    /// The judge's answer stands.
    Free,
    /// The more careful of the judge's answer and the default stands: the judge never loosens what the default held.
    Careful,
}

pub struct Spec {
    pub answers: Answers,
    pub default: DefaultOf,
    pub bound: Bound,
}

impl Point {
    pub fn spec(self) -> Spec {
        use Answers::{Fixed, Listed, Open};
        use Bound::{Careful, Free};
        use DefaultOf::Caller;
        let (answers, default, bound) = match self {
            Self::Playbook => (Listed, Caller("the run's own pick"), Free),
            Self::OutwardAct => (
                Fixed(&["inward", "outward"]),
                Caller("the Permissions reading of the act"),
                Careful,
            ),
            Self::Stall => (
                Fixed(&["moving", "stalled"]),
                Caller("the driver's count of wakes that changed nothing"),
                Free,
            ),
            Self::StandingRule => (
                Fixed(&["one_off", "standing"]),
                Caller("the standing-rule reading"),
                Free,
            ),
            Self::Correction => (
                Fixed(&["no_correction", "correction"]),
                Caller("the learning review's reading"),
                Free,
            ),
            Self::ExtractionGate => (
                Fixed(&["noise", "page"]),
                Caller("the extraction rule"),
                Free,
            ),
            Self::Retry => (
                Fixed(&["lasting", "passing"]),
                Caller("the failure's class"),
                Free,
            ),
            Self::Injection => (
                Fixed(&["clean", "flagged"]),
                Caller("the result bound's own flag"),
                Careful,
            ),
            Self::Refusal => (
                Fixed(&["no_refusal", "refusal"]),
                Caller("the failure's class"),
                Careful,
            ),
            Self::ConflictPick => (
                Fixed(&["first", "second", "neither"]),
                Caller("the conflict rule"),
                Free,
            ),
            Self::SourceTrust => (
                Fixed(&["untrusted", "trusted"]),
                Caller("the source rule"),
                Free,
            ),
            Self::NotifyOrWait => (
                Fixed(&["wait", "notify"]),
                Caller("the quiet-hours rule"),
                Free,
            ),
            Self::Routing => (
                Open(&["code", "research", "browser"]),
                Caller("the lead's pick in the part's brief"),
                Free,
            ),
            Self::Escalation => (
                Fixed(&["use", "again"]),
                Caller("the lead's check of the result"),
                Free,
            ),
            Self::AskOrProceed => (
                Fixed(&["proceed", "ask"]),
                Caller("the session's own reading"),
                Careful,
            ),
            Self::MidRunMessage => (
                Fixed(&["steer", "stop", "other"]),
                Caller("the lead's own reading"),
                Free,
            ),
            Self::Owner => (Listed, Caller("the conversation the message came in"), Free),
            Self::NumberMatch => (
                Fixed(&["differs", "matches"]),
                Caller("the number check"),
                Free,
            ),
            Self::OutwardContent => (
                Fixed(&["pass", "hold"]),
                Caller("the check of the text before it leaves"),
                Careful,
            ),
            Self::BriefComplete => (
                Fixed(&["complete", "incomplete"]),
                Caller("the plan's own check of the handoff"),
                Careful,
            ),
            Self::Evidence => (
                Fixed(&["enough", "missing"]),
                Caller("the check of the result against the proof the task named"),
                Careful,
            ),
            Self::MayDelay => (Fixed(&["now", "wait"]), DefaultOf::Fixed("now"), Free),
            Self::RequestDone => (
                Fixed(&["not_done", "done"]),
                DefaultOf::Fixed("not_done"),
                Free,
            ),
            Self::BondReply => (
                Fixed(&["ok", "cruel", "unheld"]),
                DefaultOf::Fixed("ok"),
                Free,
            ),
            Self::QuarrelLeak => (Fixed(&["ok", "leak"]), DefaultOf::Fixed("ok"), Free),
            Self::MoreOwed => (
                Fixed(&["settled", "owes"]),
                DefaultOf::Fixed("settled"),
                Free,
            ),
        };
        Spec {
            answers,
            default,
            bound,
        }
    }
}
