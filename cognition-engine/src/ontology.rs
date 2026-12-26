// SPDX-License-Identifier: LicenseRef-LINA-Module-1.1
//! Reconcile correction candidates after the adapters finish their scoped reads.
//! This module neither traverses a store nor performs an action.

use std::collections::{BTreeMap, BTreeSet};

/// Opaque identity of the pinned request. It binds the root and revision, reader,
/// access and policy versions, selector, time cutoffs and evidence versions.
/// Only the core can establish that a fresh read still covers this request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ReadId(pub u128);

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum Consumer {
    Task(u128),
    Reminder(u128),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct Binding {
    pub consumer: Consumer,
    pub id: u128,
}

/// A complete set, including an explicitly established empty set. Adapters
/// return `None` for incomplete coverage, including a missing capture.
pub struct Uses {
    pub read: ReadId,
    pub bindings: BTreeSet<Binding>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Projection {
    pub scope: u128,
    pub generation: u64,
    pub checkpoint: u64,
}

pub struct Postgres {
    pub read: ReadId,
    pub projection: Projection,
    /// All unresolved captures, including links removed by earlier revisions.
    pub prior: Option<Uses>,
    pub current: Option<Uses>,
    pub new_matches: Option<Uses>,
}

/// Full inventory of authorized references and edges, including leaf nodes.
/// Each digest covers the complete scoped row, including revision and bounds.
pub type Inventory = BTreeSet<[u8; 32]>;

/// The adapter must invalidate this evidence on a fault, withdrawal or rebuild.
#[derive(Clone, Copy, Debug)]
pub struct Audit(Projection);

impl Audit {
    pub fn verified(
        expected: Projection,
        actual: Projection,
        postgres: Option<&Inventory>,
        graph: Option<&Inventory>,
    ) -> Option<Self> {
        (expected == actual && postgres? == graph?).then_some(Self(expected))
    }
}

pub enum Graph {
    /// Includes quarantine until a new full audit succeeds.
    Offline,
    Traversal {
        audit: Audit,
        start: Projection,
        end: Projection,
        /// Only complete walks with every supporting path checked in PostgreSQL.
        validated: Option<Uses>,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[must_use]
pub enum Comparison {
    Matched,
    PostgresOnly,
    Isolate,
}

#[derive(Debug, Eq, PartialEq)]
pub struct Unavailable {
    /// A failed final read must not erase an earlier reason to isolate the graph.
    pub comparison: Comparison,
}

#[derive(Debug)]
#[must_use = "inspect the comparison and isolate a suspect graph before reuse"]
pub struct Impact {
    read: ReadId,
    consumers: BTreeMap<Consumer, BTreeSet<u128>>,
    comparison: Comparison,
}

/// Compare current uses before adding former and newly matching uses. The
/// final read must recheck pending status, access and erasure for the union.
pub fn impact(
    pg: Postgres,
    graph: Graph,
    revalidate: impl FnOnce(&BTreeMap<Consumer, BTreeSet<u128>>) -> Option<ReadId>,
) -> Result<Impact, Unavailable> {
    let complete = |input: Option<Uses>| {
        input
            .filter(|uses| uses.read == pg.read)
            .map(|uses| uses.bindings)
    };
    let current = complete(pg.current);
    let comparison = match graph {
        Graph::Offline => Comparison::PostgresOnly,
        Graph::Traversal {
            audit: Audit(checked),
            start,
            end,
            validated,
        } => {
            if start == pg.projection
                && end == start
                && checked.scope == start.scope
                && checked.generation == start.generation
                && checked.checkpoint <= start.checkpoint
                && current.is_some()
                && complete(validated) == current
            {
                Comparison::Matched
            } else {
                Comparison::Isolate
            }
        }
    };
    let (Some(current), Some(prior), Some(new_matches)) =
        (current, complete(pg.prior), complete(pg.new_matches))
    else {
        return Err(Unavailable { comparison });
    };
    let mut consumers = BTreeMap::<_, BTreeSet<_>>::new();
    for binding in current.into_iter().chain(prior).chain(new_matches) {
        consumers
            .entry(binding.consumer)
            .or_default()
            .insert(binding.id);
    }
    if revalidate(&consumers) != Some(pg.read) {
        return Err(Unavailable { comparison });
    }
    Ok(Impact {
        read: pg.read,
        consumers,
        comparison,
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Resolution {
    Known,
    Unknown,
    Partial,
    Contested,
}

#[derive(Clone, Copy, Debug)]
pub struct ActionCheck {
    pub read: ReadId,
    pub binding: Binding,
    pub evidence: Resolution,
    /// Permissions decision for this exact action, recipient and content.
    pub permitted: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Decision {
    Current,
    Replan,
    Hold,
}

impl Impact {
    pub fn consumers(&self) -> &BTreeMap<Consumer, BTreeSet<u128>> {
        &self.consumers
    }

    pub fn comparison(&self) -> Comparison {
        self.comparison
    }

    /// The action owner supplies a fresh check inside its execution boundary.
    /// The result is valid only there and is never a reusable permission.
    #[must_use]
    pub fn recheck(
        &self,
        binding: Binding,
        check: impl FnOnce(Binding) -> Option<ActionCheck>,
    ) -> Decision {
        if !self
            .consumers
            .get(&binding.consumer)
            .is_some_and(|ids| ids.contains(&binding.id))
        {
            return Decision::Hold;
        }
        let Some(now) = check(binding) else {
            return Decision::Hold;
        };
        if !now.permitted || now.evidence != Resolution::Known {
            Decision::Hold
        } else if now.read != self.read || now.binding != binding {
            Decision::Replan
        } else {
            Decision::Current
        }
    }
}

#[cfg(test)]
mod tests;
