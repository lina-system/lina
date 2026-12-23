//! See docs/core/goals.md for the evidence required to change a switch.

use std::time::Duration;

use super::Point;

#[derive(Clone, Copy)]
pub struct Row {
    pub point: Point,
    pub on: bool,
    /// How long the judge has to answer. A later answer decides nothing.
    pub limit: Duration,
}

const fn row(point: Point, on: bool, seconds: u64) -> Row {
    Row {
        point,
        on,
        limit: Duration::from_secs(seconds),
    }
}

const ON: bool = true;
const OFF: bool = false;

pub const POINTS: usize = Point::ALL.len();

#[rustfmt::skip]
pub const TABLE: [Row; POINTS] = [
    row(Point::Playbook, ON, 5),
    row(Point::OutwardAct, ON, 5),
    row(Point::Stall, ON, 5),
    row(Point::StandingRule, ON, 5),
    row(Point::Correction, ON, 5),
    row(Point::ExtractionGate, ON, 5),
    row(Point::Retry, ON, 5),
    row(Point::Injection, ON, 5),
    row(Point::Refusal, ON, 5),
    row(Point::ConflictPick, ON, 5),
    row(Point::SourceTrust, ON, 5),
    row(Point::NotifyOrWait, ON, 5),
    row(Point::Routing, OFF, 5),
    row(Point::Escalation, OFF, 5),
    row(Point::AskOrProceed, OFF, 5),
    row(Point::MidRunMessage, OFF, 5),
    row(Point::Owner, OFF, 5),
    row(Point::NumberMatch, OFF, 5),
    row(Point::OutwardContent, OFF, 5),
    row(Point::BriefComplete, OFF, 5),
    row(Point::Evidence, OFF, 5),
    row(Point::MayDelay, ON, 5),
    row(Point::RequestDone, ON, 5),
    // These checks hold a reply while the person waits.
    row(Point::BondReply, ON, 3),
    row(Point::QuarrelLeak, ON, 3),
    // Asked after the reply went out.
    row(Point::MoreOwed, ON, 5),
];

const _: () = {
    let mut at = 0;
    while at < POINTS {
        assert!(TABLE[at].point as usize == at);
        at += 1;
    }
};
