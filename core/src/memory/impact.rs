//! Who depends on a dated claim, and who used it before a correction or a forget moved the link (lina#1543).

use std::collections::BTreeSet;

use super::milestones::{ClaimId, MilestoneId};
use super::ontology::{
    self, Binding, Consumer, Graph, Impact, Postgres, Projection, ReadId, Unavailable, Uses,
};
use crate::store::{StoreError, Transaction};
use serde_json::{Value, json};
use tokio_postgres::Row;
use uuid::Uuid;

/// A walk past either limit has no provable end, so its result is unavailable.
const MAX_DEPTH: i32 = 32;
const MAX_ROWS: i32 = 10_000;

/// The visibility set that numbers its events together: one agent, or `*`, and one holder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scope {
    pub agent: String,
    pub holder: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Input {
    Claim(ClaimId),
    Milestone(MilestoneId),
    Task(Uuid),
    /// Every milestone of this description, including one that does not exist yet.
    Matching {
        project_page_id: i64,
        deliverable: String,
        kind: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DependencyId(pub Uuid);

/// One revision of a scope and the milestone it changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub scope: Scope,
    pub milestone: MilestoneId,
    pub seq: i64,
}

fn consumer_key(consumer: Consumer) -> (&'static str, Uuid, &'static str) {
    match consumer {
        Consumer::Task(id) => ("task", Uuid::from_u128(id), "due"),
        Consumer::Reminder(id) => ("reminder", Uuid::from_u128(id), "deliver_at"),
    }
}

/// A milestone passes a change on and waits for nothing itself.
fn consumer_from(kind: &str, id: Uuid) -> Option<Consumer> {
    match kind {
        "task" => Some(Consumer::Task(id.as_u128())),
        "reminder" => Some(Consumer::Reminder(id.as_u128())),
        "milestone" => None,
        other => unreachable!("memory.dependencies.consumer_kind checked: {other}"),
    }
}

fn input_key(input: &Input) -> (&'static str, Option<Uuid>, Option<Value>) {
    match input {
        Input::Claim(id) => ("claim", Some(id.0), None),
        Input::Milestone(id) => ("milestone", Some(id.0), None),
        Input::Task(id) => ("task", Some(*id), None),
        Input::Matching {
            project_page_id,
            deliverable,
            kind,
        } => (
            "milestone",
            None,
            Some(json!({"page_id": project_page_id, "deliverable": deliverable, "kind": kind})),
        ),
    }
}

/// The scope of a milestone the caller can read.
pub async fn scope(
    tx: &Transaction<'_>,
    milestone: MilestoneId,
) -> Result<Option<Scope>, StoreError> {
    Ok(tx
        .query_opt(
            "SELECT agent_id, holder FROM memory.milestone_scope($1)",
            &[&milestone.0],
        )
        .await?
        .map(|row| Scope {
            agent: row.get(0),
            holder: row.get(1),
        }))
}

/// Register that `consumer` uses `input`, once in each scope that holds the input: none when the caller cannot see it.
/// Call this before reading the input. The scope stays locked, so no correction can fall between the two.
pub async fn depend(
    tx: &Transaction<'_>,
    consumer: Consumer,
    input: &Input,
) -> Result<Vec<DependencyId>, StoreError> {
    let (kind, id, field) = consumer_key(consumer);
    let (input_kind, input_id, selector) = input_key(input);
    let rows = tx
        .query(
            "SELECT memory.depend($1,$2,$3,$4,$5,$6)",
            &[&kind, &id, &field, &input_kind, &input_id, &selector],
        )
        .await?;
    Ok(rows.iter().map(|row| DependencyId(row.get(0))).collect())
}

/// End the consumer's current dependency on `input`. Captures already made for the consumer stay unsettled.
pub async fn undepend(
    tx: &Transaction<'_>,
    consumer: Consumer,
    input: &Input,
) -> Result<Vec<DependencyId>, StoreError> {
    let (kind, id, field) = consumer_key(consumer);
    let (input_kind, input_id, selector) = input_key(input);
    let rows = tx
        .query(
            "SELECT memory.undepend($1,$2,$3,$4,$5,$6)",
            &[&kind, &id, &field, &input_kind, &input_id, &selector],
        )
        .await?;
    Ok(rows.iter().map(|row| DependencyId(row.get(0))).collect())
}

/// Whether a correction still waits to be applied to this consumer. Waits for one that is being recorded, and
/// keeps later ones out until the caller's transaction ends.
pub async fn fenced(tx: &Transaction<'_>, consumer: Consumer) -> Result<bool, StoreError> {
    let (kind, id, _) = consumer_key(consumer);
    Ok(tx
        .query_one("SELECT memory.consumer_fenced($1,$2)", &[&kind, &id])
        .await?
        .get(0))
}

/// Every consumer that still waits, with each scope that holds it back and the newest revision there. A consumer
/// bound to a milestone in another scope since then is listed under the old scope too.
pub async fn unsettled(tx: &Transaction<'_>) -> Result<Vec<(Consumer, Scope, i64)>, StoreError> {
    let rows = tx
        .query(
            "SELECT consumer_kind, consumer_id, agent_id, holder, max(seq) FROM memory.impact_captures
             WHERE settled_at IS NULL GROUP BY 1, 2, 3, 4 ORDER BY 1, 2, 3, 4",
            &[],
        )
        .await?;
    Ok(rows
        .iter()
        .filter_map(|row| {
            let scope = Scope {
                agent: row.get(2),
                holder: row.get(3),
            };
            Some((consumer_from(row.get(0), row.get(1))?, scope, row.get(4)))
        })
        .collect())
}

/// Settle the consumer's captures up to the revision the caller applied. A later one keeps its fence.
pub async fn settle(
    tx: &Transaction<'_>,
    scope: &Scope,
    consumer: Consumer,
    through: i64,
) -> Result<i64, StoreError> {
    let (kind, id, _) = consumer_key(consumer);
    Ok(tx
        .query_one(
            "SELECT memory.settle_captures($1,$2,$3,$4,$5)",
            &[&scope.agent, &scope.holder, &kind, &id, &through],
        )
        .await?
        .get(0))
}

struct Pin {
    read: ReadId,
    projection: Projection,
    covered: bool,
}

fn pin_from(row: &Row) -> Pin {
    Pin {
        read: ReadId(row.get::<_, Uuid>(0).as_u128()),
        projection: Projection {
            scope: row.get::<_, Uuid>(1).as_u128(),
            generation: row.get::<_, i64>(2).cast_unsigned(),
            checkpoint: row.get::<_, i64>(3).cast_unsigned(),
        },
        covered: row.get(4),
    }
}

async fn pin(tx: &Transaction<'_>, request: &Request) -> Result<Option<Pin>, StoreError> {
    Ok(tx
        .query_opt(
            "SELECT read, epoch, generation, last_seq, covered FROM memory.impact_pin($1,$2,$3,'milestone',$4)",
            &[
                &request.scope.agent,
                &request.scope.holder,
                &request.seq,
                &request.milestone.0,
            ],
        )
        .await?
        .as_ref()
        .map(pin_from))
}

fn uses(read: ReadId, rows: &[Row]) -> Uses {
    let bindings = rows
        .iter()
        .filter_map(|row| {
            let id = row.get::<_, Option<Uuid>>(5)?.as_u128();
            let consumer = consumer_from(row.get(6), row.get(7))?;
            Some(Binding { consumer, id })
        })
        .collect::<BTreeSet<_>>();
    Uses { read, bindings }
}

async fn captured(
    tx: &Transaction<'_>,
    request: &Request,
    new_matches: bool,
) -> Result<Option<Uses>, StoreError> {
    // One statement, so the pin and the rows come from the same snapshot.
    let rows = tx
        .query(
            "SELECT p.read, p.epoch, p.generation, p.last_seq, p.covered, u.dep_id, u.consumer_kind, u.consumer_id
             FROM memory.impact_pin($1,$2,$3,'milestone',$4) AS p
             LEFT JOIN memory.impact_captured($1,$2,$3,$5) AS u ON true",
            &[
                &request.scope.agent,
                &request.scope.holder,
                &request.seq,
                &request.milestone.0,
                &new_matches,
            ],
        )
        .await?;
    Ok(rows
        .first()
        .map(pin_from)
        .filter(|pin| pin.covered)
        .map(|pin| uses(pin.read, &rows)))
}

/// Unsettled uses captured up to this revision, including links that are gone by now.
pub async fn prior(tx: &Transaction<'_>, request: &Request) -> Result<Option<Uses>, StoreError> {
    captured(tx, request, false).await
}

/// Consumers this revision reached only because its milestone fits their description.
pub async fn new_matches(
    tx: &Transaction<'_>,
    request: &Request,
) -> Result<Option<Uses>, StoreError> {
    captured(tx, request, true).await
}

/// Consumers linked to the milestone now, directly or through another consumer.
pub async fn current(tx: &Transaction<'_>, request: &Request) -> Result<Option<Uses>, StoreError> {
    let rows = tx
        .query(
            "SELECT p.read, p.epoch, p.generation, p.last_seq, p.covered, u.dep_id, u.consumer_kind, u.consumer_id,
                    u.depth
             FROM memory.impact_pin($1,$2,$3,'milestone',$4) AS p
             LEFT JOIN memory.impact_current($1,$2,'milestone',$4,$5,$6) AS u ON true",
            &[
                &request.scope.agent,
                &request.scope.holder,
                &request.seq,
                &request.milestone.0,
                &MAX_DEPTH,
                &MAX_ROWS,
            ],
        )
        .await?;
    let complete = rows.len() <= MAX_ROWS as usize
        && rows
            .iter()
            .all(|row| row.get::<_, Option<i32>>(8) <= Some(MAX_DEPTH));
    Ok(rows
        .first()
        .filter(|_| complete)
        .map(|row| uses(pin_from(row).read, &rows)))
}

/// Everyone the revision can affect, from PostgreSQL alone. A read that the scope moved under is discarded and
/// repeated, twice at most.
pub async fn impact(
    tx: &Transaction<'_>,
    request: &Request,
) -> Result<Result<Impact, Unavailable>, StoreError> {
    let mut retries = 2;
    loop {
        let Some(start) = pin(tx, request).await? else {
            return Ok(Err(Unavailable {
                comparison: ontology::Comparison::PostgresOnly,
            }));
        };
        let postgres = Postgres {
            read: start.read,
            projection: start.projection,
            prior: prior(tx, request).await?,
            current: current(tx, request).await?,
            new_matches: new_matches(tx, request).await?,
        };
        let end = pin(tx, request).await?.map(|pin| pin.read);
        let result = ontology::impact(postgres, Graph::Offline, |_| end);
        if result.is_ok() || end == Some(start.read) || retries == 0 {
            return Ok(result);
        }
        retries -= 1;
    }
}
