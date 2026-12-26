// SPDX-License-Identifier: LicenseRef-LINA-Module-1.1
//! Which tasks and reminders used a value that changed. PostgreSQL holds the answer (docs/store.md).

use std::collections::BTreeSet;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::milestones::MilestoneId;
use super::ontology::{
    self, Binding, Consumer, Graph, Impact, Postgres, Projection, ReadId, Unavailable, Uses,
};
use crate::store::{StoreError, Transaction};

/// A walk past either limit cannot prove that it found every use.
const MAX_DEPTH: i32 = 32;
const MAX_ROWS: i32 = 10_000;

/// One statement, so the scope's sequence, the walk and the captures come from one snapshot.
const USES: &str = "SELECT s.epoch, s.generation, s.last_seq,
        EXISTS (SELECT FROM memory.impact_runs r WHERE r.agent_id = s.agent_id AND r.holder = s.holder AND r.seq = $2
            AND ($3 = 'task' OR r.milestone_id IS NULL
                OR r.milestone_id = CASE $3 WHEN 'claim' THEN memory.claim_milestone($4) ELSE $4 END)),
        u.part, u.depth, u.dep_id, u.consumer_kind, u.consumer_id
    FROM memory.graph_scopes s
    LEFT JOIN LATERAL (
        SELECT 'current' AS part, w.depth, w.dep_id, w.consumer_kind, w.consumer_id
        FROM memory.dependents(s.agent_id, s.holder, $3, $4, $5, $6) w
        UNION ALL
        SELECT 'new', w.depth, w.dep_id, w.consumer_kind, w.consumer_id
        FROM memory.described_dependents(s.agent_id, s.holder, $3, $4, $5, $6) w
        UNION ALL
        SELECT CASE WHEN c.seq = $2 AND d.selector IS NOT NULL THEN 'new' ELSE 'prior' END,
            0, c.dep_id, c.consumer_kind, c.consumer_id
        FROM memory.impact_captures c JOIN memory.dependencies d USING (dep_id)
        WHERE c.agent_id = s.agent_id AND c.holder = s.holder AND c.seq <= $2 AND c.settled_at IS NULL
    ) u ON true
    WHERE s.agent_id = $1 AND s.holder = $7";

/// One ordered sequence of changes: an agent's own records or the shared `*`, for one holder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Scope<'a> {
    pub agent_id: &'a str,
    pub holder: &'a str,
}

/// What a task or reminder takes its value from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Input {
    Milestone(MilestoneId),
    /// A milestone named by description, kept even while none matches.
    Described {
        page_id: i64,
        deliverable: String,
        kind: String,
    },
    Task(Uuid),
}

/// The record whose current uses a read starts from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Root {
    Claim(Uuid),
    Milestone(Uuid),
    Task(Uuid),
}

impl Root {
    fn key(self) -> (&'static str, Uuid) {
        match self {
            Root::Claim(id) => ("claim", id),
            Root::Milestone(id) => ("milestone", id),
            Root::Task(id) => ("task", id),
        }
    }
}

impl Input {
    fn key(&self) -> (&'static str, Option<Uuid>, Option<Value>) {
        match self {
            Input::Milestone(m) => ("milestone", Some(m.0), None),
            Input::Task(task) => ("task", Some(*task), None),
            Input::Described {
                page_id,
                deliverable,
                kind,
            } => (
                "milestone",
                None,
                Some(json!({"page_id": page_id, "deliverable": deliverable, "kind": kind})),
            ),
        }
    }
}

fn consumer_key(consumer: Consumer) -> (&'static str, Uuid) {
    match consumer {
        Consumer::Task(id) => ("task", Uuid::from_u128(id)),
        Consumer::Reminder(id) => ("reminder", Uuid::from_u128(id)),
    }
}

/// A milestone passes a change on. It is not work to recheck, so it is no consumer here.
fn consumer(kind: &str, id: Uuid) -> Option<Consumer> {
    match kind {
        "task" => Some(Consumer::Task(id.as_u128())),
        "reminder" => Some(Consumer::Reminder(id.as_u128())),
        _ => None,
    }
}

/// Keep corrections and bindings out until the transaction ends. A transaction that deletes pages, lines or what lines cite
/// takes this before the first delete.
pub(crate) const LOCK_GRAPH: &str = "SELECT memory.lock_graph()";

/// Hold the scopes of these tasks' bindings, so no correction replaces a claim between reading it and
/// registering its use. Scopes come before claims: a transaction that will read or bind several of
/// them calls this once for all, before it reads the first claim.
pub async fn lock_bindings(
    tx: &Transaction<'_>,
    tasks: &[Uuid],
    milestones: &[MilestoneId],
) -> Result<(), StoreError> {
    let milestones: Vec<Uuid> = milestones.iter().map(|m| m.0).collect();
    tx.execute("SELECT memory.lock_bindings($1,$2)", &[&tasks, &milestones])
        .await?;
    Ok(())
}

/// Register a use and return its binding. `None` when the input is absent or hidden from the caller. The caller holds
/// `events::LOCK`, or two bindings at once could put one task in two scopes.
pub async fn depend(
    tx: &Transaction<'_>,
    consumer: Consumer,
    input: &Input,
) -> Result<Option<Uuid>, StoreError> {
    let (kind, id) = consumer_key(consumer);
    let (input_kind, input_id, selector) = input.key();
    Ok(tx
        .query_one(
            "SELECT memory.depend($1,$2,$3,$4,$5)",
            &[&kind, &id, &input_kind, &input_id, &selector],
        )
        .await?
        .get(0))
}

/// End this consumer's current use of `input`. Its unsettled captures stay open.
pub async fn undepend(
    tx: &Transaction<'_>,
    consumer: Consumer,
    input: &Input,
) -> Result<(), StoreError> {
    let (kind, id) = consumer_key(consumer);
    let (input_kind, input_id, selector) = input.key();
    tx.execute(
        "SELECT memory.undepend($1,$2,$3,$4,$5)",
        &[&kind, &id, &input_kind, &input_id, &selector],
    )
    .await?;
    Ok(())
}

/// The consumers that a committed change still waits to be applied to. Holds off a correction in
/// flight for the rest of the caller's transaction, so a caller names every consumer it will check
/// in one call. A shared transaction gets every answer, an agent's only for consumers it can read. A
/// caller that also needs `events::LOCK` takes it first.
pub async fn fenced(
    tx: &Transaction<'_>,
    consumers: &[Consumer],
) -> Result<BTreeSet<Consumer>, StoreError> {
    let (kinds, ids): (Vec<_>, Vec<_>) = consumers.iter().copied().map(consumer_key).unzip();
    let rows = tx
        .query(
            "SELECT consumer_kind, consumer_id FROM memory.fenced_consumers($1,$2)",
            &[&kinds, &ids],
        )
        .await?;
    Ok(rows
        .iter()
        .filter_map(|row| consumer(row.get(0), row.get(1)))
        .collect())
}

/// Mark this consumer's captures as applied, in every scope that holds one. Only the worker that applied
/// or kept its value calls this, after [`lock_bindings`] for the task.
pub async fn settle(tx: &Transaction<'_>, consumer: Consumer) -> Result<i64, StoreError> {
    let (kind, id) = consumer_key(consumer);
    Ok(tx
        .query_one("SELECT memory.settle_captures($1,$2)", &[&kind, &id])
        .await?
        .get(0))
}

/// Everything that used, uses or newly matches the value changed at `seq`: the current uses of `root`
/// and every capture up to `seq` that is not settled. Unavailable when any part may be incomplete, or when `seq`
/// changed another milestone than `root`.
pub async fn impact(
    tx: &Transaction<'_>,
    scope: Scope<'_>,
    seq: i64,
    root: Root,
) -> Result<Result<Impact, Unavailable>, StoreError> {
    let (kind, id) = root.key();
    let rows = tx
        .query(
            USES,
            &[
                &scope.agent_id,
                &seq,
                &kind,
                &id,
                &MAX_DEPTH,
                &MAX_ROWS,
                &scope.holder,
            ],
        )
        .await?;
    let Some(first) = rows.first() else {
        return Ok(Err(Unavailable {
            comparison: ontology::Comparison::PostgresOnly,
        }));
    };
    let (epoch, generation, last_seq): (Uuid, i64, i64) =
        (first.get(0), first.get(1), first.get(2));
    let captured: bool = first.get(3);
    let read = read_id(scope, epoch, last_seq, seq, root);
    let uses = || Uses {
        read,
        bindings: Default::default(),
    };
    let (mut current, mut prior, mut new_matches) = (uses(), uses(), uses());
    let (mut walked, mut deepest) = (0, 0);
    for row in &rows {
        let Some(part) = row.get::<_, Option<&str>>(4) else {
            continue;
        };
        // A capture has no depth.
        let depth: i32 = row.get(5);
        walked += i32::from(depth > 0);
        deepest = deepest.max(depth);
        let into = match part {
            "current" => &mut current,
            "new" => &mut new_matches,
            _ => &mut prior,
        };
        if let Some(consumer) = consumer(row.get(7), row.get(8)) {
            into.bindings.insert(Binding {
                consumer,
                id: row.get::<_, Uuid>(6).as_u128(),
            });
        }
    }
    let complete = walked <= MAX_ROWS && deepest <= MAX_DEPTH;
    Ok(ontology::impact(
        Postgres {
            read,
            projection: Projection {
                scope: epoch.as_u128(),
                generation: generation.unsigned_abs(),
                checkpoint: last_seq.unsigned_abs(),
            },
            prior: captured.then_some(prior),
            current: complete.then_some(current),
            new_matches: (captured && complete).then_some(new_matches),
        },
        Graph::Offline,
        // The rows above are one snapshot, so nothing moved between reading them and here.
        |_| Some(read),
    ))
}

fn read_id(scope: Scope<'_>, epoch: Uuid, last_seq: i64, seq: i64, root: Root) -> ReadId {
    let (kind, id) = root.key();
    let mut hash = Sha256::new();
    hash.update(epoch.as_bytes());
    hash.update(id.as_bytes());
    hash.update(last_seq.to_be_bytes());
    hash.update(seq.to_be_bytes());
    hash.update(kind.as_bytes());
    hash.update([0]);
    hash.update(scope.agent_id.as_bytes());
    hash.update([0]);
    hash.update(scope.holder.as_bytes());
    let digest = hash.finalize();
    ReadId(
        digest
            .iter()
            .take(16)
            .fold(0, |id, byte| (id << 8) | u128::from(*byte)),
    )
}
