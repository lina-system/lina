// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! In-memory decisions for capture metadata. Times are Unix seconds. The host
//! supplies trusted receipt/switch times and applies the returned storage actions.

use std::collections::{HashMap, HashSet, hash_map::Entry};
use std::ops::Range;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SourceId {
    pub holder: String,
    pub instance: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct EventId {
    pub source: SourceId,
    pub native_event_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct OriginalId {
    pub event: EventId,
    pub revision: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Import {
    Text,
    Link,
    Photo,
    File,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Background {
    Speech,
    Screen,
    TypedText,
    ComputerSound,
    ExternalSummary,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceKind {
    Submission(Import),
    Periodic(Background),
    Stream(Background),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureError {
    DuplicateSource,
    UnknownSource,
    UnknownOriginal,
    InvalidObservation,
    OutOfOrder,
    Off,
    Forgotten,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Intake {
    Kept,
    Repeated,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WithdrawalTarget {
    OriginalsAndExtractions,
    /// Remove this event's support, preserving independently supported records.
    DerivedEvidence,
    DependentDecisions,
}

/// Applies to every revision of the event.
#[must_use]
#[derive(Debug, PartialEq, Eq)]
pub struct WithdrawalPlan {
    pub event: EventId,
    pub targets: [WithdrawalTarget; 3],
}

pub struct Source {
    pub kind: SourceKind,
    switches: Vec<(u64, bool)>,
}

impl Source {
    /// Registration followed by every (time, enabled) change, in core clock order.
    pub fn switches(&self) -> &[(u64, bool)] {
        &self.switches
    }

    fn accepts(&self, observed: Range<u64>, received_at: u64) -> Result<(), CaptureError> {
        if observed.start > observed.end || observed.end > received_at {
            return Err(CaptureError::InvalidObservation);
        }
        let &(last_switch, enabled) = self.switches.last().unwrap();
        if received_at < last_switch {
            return Err(CaptureError::OutOfOrder);
        }
        if !enabled {
            return Err(CaptureError::Off);
        }
        if matches!(self.kind, SourceKind::Submission(_)) {
            return Ok(());
        }

        // Registration sets the initial state even for delayed observations
        // before registration. A switch at the exclusive end does not overlap.
        let index = self
            .switches
            .partition_point(|&(at, _)| at <= observed.start);
        let on_at_start = self.switches[index.saturating_sub(1)].1;
        // Keep every change in the log, but only the final state at a given
        // second lasts long enough to overlap an observation.
        let mut changes = self.switches[index..]
            .chunk_by(|a, b| a.0 == b.0)
            .map(|group| group.last().unwrap())
            .take_while(|&&(at, _)| at < observed.end);
        if !on_at_start || changes.any(|&(_, on)| !on) {
            return Err(CaptureError::Off);
        }
        Ok(())
    }
}

#[derive(Default)]
pub struct SourceRegistry {
    sources: HashMap<SourceId, Source>,
    originals: HashSet<OriginalId>,
    forgotten: HashSet<EventId>,
}

impl SourceRegistry {
    pub fn source(&self, id: &SourceId) -> Option<&Source> {
        self.sources.get(id)
    }

    pub fn register(
        &mut self,
        id: SourceId,
        kind: SourceKind,
        at: u64,
        enabled: bool,
    ) -> Result<(), CaptureError> {
        let Entry::Vacant(entry) = self.sources.entry(id) else {
            return Err(CaptureError::DuplicateSource);
        };
        entry.insert(Source {
            kind,
            switches: vec![(at, enabled)],
        });
        Ok(())
    }

    pub fn switch(
        &mut self,
        source: &SourceId,
        at: u64,
        enabled: bool,
    ) -> Result<(), CaptureError> {
        let source = self
            .sources
            .get_mut(source)
            .ok_or(CaptureError::UnknownSource)?;
        if at < source.switches.last().unwrap().0 {
            return Err(CaptureError::OutOfOrder);
        }
        source.switches.push((at, enabled));
        Ok(())
    }

    /// A point is represented by t..t. Longer observations use [start, end).
    /// An original stays until its event is forgotten, however old it is.
    pub fn receive(
        &mut self,
        id: &OriginalId,
        observed: Range<u64>,
        received_at: u64,
    ) -> Result<Intake, CaptureError> {
        if self.forgotten.contains(&id.event) {
            return Err(CaptureError::Forgotten);
        }
        if self.is_kept(id) {
            return Ok(Intake::Repeated);
        }
        let source = self
            .source(&id.event.source)
            .ok_or(CaptureError::UnknownSource)?;
        source.accepts(observed, received_at)?;
        self.originals.insert(id.clone());
        Ok(Intake::Kept)
    }

    pub fn is_kept(&self, id: &OriginalId) -> bool {
        self.originals.contains(id)
    }

    /// Mark even an event still in transit. A retry of the withdrawal yields
    /// the same instructions without retaining its content or revision history.
    pub fn forget(&mut self, event: &EventId) -> Result<WithdrawalPlan, CaptureError> {
        if !self.sources.contains_key(&event.source) {
            return Err(CaptureError::UnknownSource);
        }
        self.forgotten.insert(event.clone());
        self.originals.retain(|id| &id.event != event);
        Ok(WithdrawalPlan {
            event: event.clone(),
            targets: [
                WithdrawalTarget::OriginalsAndExtractions,
                WithdrawalTarget::DerivedEvidence,
                WithdrawalTarget::DependentDecisions,
            ],
        })
    }
}
