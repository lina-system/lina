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
pub(crate) struct Freshness(Phase);

impl Freshness {
    pub(crate) fn fresh() -> Self {
        Self(Phase::Fresh)
    }

    pub(crate) fn due() -> Self {
        Self(Phase::Due)
    }

    pub(crate) fn mark_due(&mut self) {
        self.0 = match self.0 {
            Phase::Fresh | Phase::Due | Phase::Failed(_) => Phase::Due,
            Phase::Reading { read, .. } => Phase::Reading { read, again: true },
        };
    }

    /// Asks for a read and gives up on the one under way.
    pub(crate) fn restart(&mut self) {
        self.0 = Phase::Due;
    }

    pub(crate) fn retry(&mut self) {
        if matches!(self.0, Phase::Failed(ReadFailure::Unavailable)) {
            self.0 = Phase::Due;
        }
    }

    /// Whether a read was due and is now under way as `read`.
    pub(crate) fn begin(&mut self, read: ReadId) -> bool {
        let due = matches!(self.0, Phase::Due);
        if due {
            self.0 = Phase::Reading { read, again: false };
        }
        due
    }

    /// Ends the read. False means this part does not wait for `read`, and its answer must not be used.
    pub(crate) fn settle(&mut self, read: ReadId, outcome: Result<(), ReadFailure>) -> bool {
        let Phase::Reading { read: awaited, again } = self.0 else {
            return false;
        };
        if awaited != read {
            return false;
        }
        self.0 = match outcome {
            _ if again => Phase::Due,
            Ok(()) => Phase::Fresh,
            Err(failure) => Phase::Failed(failure),
        };
        true
    }

    pub(crate) fn is_fresh(&self) -> bool {
        matches!(self.0, Phase::Fresh)
    }

    pub(crate) fn is_reading(&self) -> bool {
        matches!(self.0, Phase::Reading { .. })
    }

    pub(crate) fn status(&self, has_data: bool) -> LoadStatus {
        match self.0 {
            Phase::Failed(failure) => LoadStatus::Failed(failure),
            Phase::Fresh | Phase::Due | Phase::Reading { .. } if has_data => LoadStatus::Ready,
            Phase::Fresh | Phase::Due | Phase::Reading { .. } => LoadStatus::Loading,
        }
    }
}
