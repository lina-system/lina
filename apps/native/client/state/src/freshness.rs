// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Whether one part of the state still matches the core, and which read may update it.

/// Names one read. Only the read a part of the state waits for can change that part.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ReadId(pub(crate) u64);

/// Why a read brought nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadFailure {
    /// The core does not have it. It is read again only when a change names it.
    Missing,
    /// It could not be read this time.
    Unavailable,
}

/// How a part of the state stands. Data from an earlier read stays visible in every case.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoadStatus {
    /// Nothing has been read yet.
    Loading,
    /// The last read succeeded.
    Ready,
    /// A resync said that what is held may be wrong, and it has not been read again yet. A conversation that was read
    /// before the resync and is opened again holds nothing, but the app may still draw what it kept.
    Outdated,
    /// The last read failed.
    Failed(ReadFailure),
}

#[derive(Clone, Copy, Debug)]
enum Phase {
    Fresh,
    Due,
    /// `again`: it changed after this read began, so one more read must follow.
    Reading {
        read: ReadId,
        again: bool,
    },
    Failed(ReadFailure),
}

/// One part has at most one read under way, so answers cannot arrive out of order.
#[derive(Debug)]
pub(crate) struct Freshness {
    phase: Phase,
    /// Nothing was read since a resync.
    outdated: bool,
}

impl Freshness {
    pub(crate) fn fresh() -> Self {
        Self {
            phase: Phase::Fresh,
            outdated: false,
        }
    }

    pub(crate) fn due() -> Self {
        Self {
            phase: Phase::Due,
            outdated: false,
        }
    }

    pub(crate) fn mark_due(&mut self) {
        self.phase = match self.phase {
            Phase::Fresh | Phase::Due | Phase::Failed(_) => Phase::Due,
            Phase::Reading { read, .. } => Phase::Reading { read, again: true },
        };
    }

    /// After a resync: asks for a read and gives up on the one under way.
    pub(crate) fn restart(&mut self) {
        *self = Self {
            phase: Phase::Due,
            outdated: true,
        };
    }

    pub(crate) fn retry(&mut self) {
        if matches!(self.phase, Phase::Failed(ReadFailure::Unavailable)) {
            self.phase = Phase::Due;
        }
    }

    /// Whether a read was due and is now under way as `read`.
    pub(crate) fn begin(&mut self, read: ReadId) -> bool {
        let due = matches!(self.phase, Phase::Due);
        if due {
            self.phase = Phase::Reading { read, again: false };
        }
        due
    }

    /// Ends the read. False means this part does not wait for `read`, and its answer must not be used.
    pub(crate) fn settle(&mut self, read: ReadId, outcome: Result<(), ReadFailure>) -> bool {
        let Phase::Reading { read: awaited, again } = self.phase else {
            return false;
        };
        if awaited != read {
            return false;
        }
        self.outdated &= outcome.is_err();
        self.phase = match outcome {
            _ if again => Phase::Due,
            Ok(()) => Phase::Fresh,
            Err(failure) => Phase::Failed(failure),
        };
        true
    }

    pub(crate) fn is_fresh(&self) -> bool {
        matches!(self.phase, Phase::Fresh)
    }

    pub(crate) fn is_reading(&self) -> bool {
        matches!(self.phase, Phase::Reading { .. })
    }

    /// Whether a read is due or under way.
    pub(crate) fn is_wanted(&self) -> bool {
        matches!(self.phase, Phase::Due | Phase::Reading { .. })
    }

    pub(crate) fn status(&self, has_data: bool) -> LoadStatus {
        match self.phase {
            Phase::Failed(failure) => LoadStatus::Failed(failure),
            Phase::Fresh | Phase::Due | Phase::Reading { .. } if !has_data => LoadStatus::Loading,
            Phase::Fresh | Phase::Due | Phase::Reading { .. } if self.outdated => LoadStatus::Outdated,
            Phase::Fresh | Phase::Due | Phase::Reading { .. } => LoadStatus::Ready,
        }
    }
}
