//! The decision rows of Permissions (`permissions.decisions`, lina#607): what was decided without asking the person,
//! what it rested on, and the handle that undoes it. Nothing here tells the person: the rows are there to read.
//!
//! The first kind is a snapshot kept before a command that may write runs (crate::permissions::keep). An undo puts
//! its scopes back once each still looks as the command left it, and is a row of its own; so is the removal of a
//! snapshot past its retention period or above the store limit. A call the rules refuse because it would change the
//! engine's state, or a command refused for writing outside its confined folder (lina#566), is a `refused` row
//! (lina#692).
//!
//! Each call's verdict is a row that names its rule and the call (lina#586): `allowed` or `kept` when it ran, `blocked`
//! or `refused` when it did not. A call runs only on an [`Allowed`], which nothing but the writer of such a row makes.

use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio_postgres::types::Json;
use uuid::Uuid;

use crate::nodes::{self, MachineId};
use crate::permissions::keep::{self, Handle, Unrestored};
use crate::permissions::policy::{AllowRule, BlockRule};
use crate::permissions::{redact, words};
use crate::scheduler::{self, RoutineId};
use crate::store::{AgentId, Store, StoreError, Transaction};

/// Proof that a call was let through: the decision row that names its rule. The rows' writers here make it and nothing
/// else can, so a path that lets a call run cannot leave its rule out (lina#586).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Allowed(i64);

impl Allowed {
    pub fn id(self) -> i64 {
        self.0
    }

    /// For a test that calls a tool without a stored verdict.
    #[cfg(any(test, feature = "test-tools"))]
    pub(crate) fn unrecorded() -> Self {
        Self(0)
    }
}

/// The call a verdict is about. The model picks call ids, so only the turn and the id together name one.
#[derive(Clone, Copy, Debug)]
pub struct CallRef<'a> {
    pub turn: Uuid,
    pub call: &'a str,
    pub tool: &'a str,
    pub server: Option<&'a str>,
    /// Made by a subagent, whose call ids may repeat the turn's own.
    pub subagent: bool,
    /// About the files a running search found, under the id of the search itself.
    pub search: bool,
}

impl CallRef<'_> {
    /// Puts the call into a row's evidence as it is, since a reader looks the row up by it.
    fn name_in(&self, evidence: &mut Value) {
        evidence["turn"] = json!(self.turn);
        evidence["call"] = json!(self.call);
        evidence["tool"] = json!(self.tool);
        if let Some(server) = self.server {
            evidence["server"] = json!(server);
        }
        for (flag, set) in [("subagent", self.subagent), ("search", self.search)] {
            if set {
                evidence[flag] = json!(true);
            }
        }
    }
}

const ROUTINE: &str = "INSERT INTO permissions.decisions (agent_id, conversation_id, kind, what, choice, evidence, undo)
    VALUES ($1, $2, 'routine', $3, 'created a routine', $4, $5)";

pub(crate) async fn routine(
    tx: &Transaction<'_>,
    agent: &AgentId,
    conversation: Uuid,
    name: &str,
    id: Uuid,
    evidence: Value,
) -> Result<(), StoreError> {
    let undo = json!({"routine": id});
    tx.execute(
        ROUTINE,
        &[
            &agent.as_str(),
            &conversation,
            &name,
            &Json(evidence),
            &Json(undo),
        ],
    )
    .await?;
    Ok(())
}

const KEPT: &str = "INSERT INTO permissions.decisions (agent_id, conversation_id, kind, what, choice, evidence, undo)
    VALUES ($1, $2, 'kept', $3, 'ran it after keeping a snapshot of what it may change', $4, $5) RETURNING decision_id";
pub const SCRATCH_ONLY: &str = "scratch_only";
pub const SCRATCH_ONLY_REASON: &str = "This terminal writes only in its scratch folder ($TMPDIR): this needs a run, hand it to a goal.";

const REFUSED: &str =
    "INSERT INTO permissions.decisions (agent_id, conversation_id, kind, what, choice)
    VALUES ($1, $2, 'refused', $3, $4)";
const LOCK_REFUSED_OUTSIDE: &str = "SELECT pg_advisory_xact_lock(hashtextextended($1, 0))";
const REFUSED_OUTSIDE: &str =
    "INSERT INTO permissions.decisions (agent_id, conversation_id, kind, what, choice, evidence)
    SELECT $1, $2, 'refused', $3, $4, $5
    WHERE NOT EXISTS (
        SELECT FROM permissions.standing_decisions
        WHERE agent_id = $1
          AND conversation_id IS NOT DISTINCT FROM $2
          AND kind = 'refused'
          AND what = $3
          AND evidence ->> 'rule' = $6
          AND evidence ->> 'folder' = $7
    )
    RETURNING decision_id";
const PRIOR_REFUSED_OUTSIDE: &str = "SELECT decision_id, choice FROM permissions.standing_decisions
    WHERE agent_id = $1
      AND conversation_id IS NOT DISTINCT FROM $2
      AND kind = 'refused'
      AND what = $3
      AND evidence ->> 'rule' = $4
      AND evidence ->> 'folder' = $5
    ORDER BY decision_id
    LIMIT 1";
const ACT: &str =
    "INSERT INTO permissions.decisions (agent_id, conversation_id, kind, what, choice, evidence)
    VALUES ($1, NULL, 'act', $2, $3, $4)";
const ALLOWED: &str =
    "INSERT INTO permissions.decisions (agent_id, conversation_id, kind, what, choice, evidence)
    VALUES ($1, $2, 'allowed', $3, $4, $5) RETURNING decision_id";
const BLOCKED: &str =
    "INSERT INTO permissions.decisions (agent_id, conversation_id, kind, what, choice, evidence)
    VALUES ($1, $2, $3, $4, $5, $6)";
/// The verdict of each call the turns of one conversation made themselves, in the order they were given. The
/// conversation's column is what finds the rows: row-level security keeps a condition on the JSON out of an index search.
pub const OF_TURNS: &str = "SELECT (evidence ->> 'turn')::uuid, evidence ->> 'call', decision_id,
        (evidence ->> 'replaces')::bigint
    FROM permissions.decisions
    WHERE agent_id = $1 AND conversation_id = $2 AND evidence ? 'call' AND evidence ->> 'turn' = ANY($3)
        AND kind IN ('allowed', 'kept', 'blocked', 'refused')
        AND NOT evidence ?| ARRAY['subagent', 'search']
    ORDER BY decision_id";
const APPLICABLE: &str = "SELECT decision_id, kind, choice FROM permissions.standing_decisions
    WHERE agent_id = $1
      AND (conversation_id IS NULL OR conversation_id IS NOT DISTINCT FROM $2)
      AND what = $3
    ORDER BY decision_id DESC
    LIMIT 1";
const STANDING_BY_ID: &str = "SELECT 1 FROM permissions.standing_decisions WHERE decision_id = $1";
const LIST: &str = "SELECT jsonb_build_object(
        'id', d.decision_id,
        'agent', d.agent_id,
        'conversation_id', d.conversation_id,
        'kind', d.kind,
        'what', d.what,
        'choice', d.choice,
        'evidence', d.evidence,
        'standing', (d.kind NOT IN ('withdrawn', 'approval_answer', 'allowed', 'blocked', 'guarded')
            AND NOT EXISTS (
                SELECT FROM permissions.decisions AS w
                WHERE w.kind = 'withdrawn' AND w.evidence -> 'decision' = to_jsonb(d.decision_id)
            )),
        'at', floor(extract(epoch FROM d.at))::bigint,
        'spent_by', d.spent_by
    )
    FROM permissions.decisions AS d
    WHERE ($1::text IS NULL OR d.agent_id = $1)
      AND ($2::uuid IS NULL OR d.conversation_id = $2)
      AND ($3::text IS NULL OR d.kind = $3)
    ORDER BY d.decision_id DESC
    LIMIT $4";
const GET: &str = "SELECT jsonb_build_object(
        'id', d.decision_id,
        'agent', d.agent_id,
        'conversation_id', d.conversation_id,
        'kind', d.kind,
        'what', d.what,
        'choice', d.choice,
        'evidence', d.evidence,
        'standing', (d.kind NOT IN ('withdrawn', 'approval_answer', 'allowed', 'blocked', 'guarded')
            AND NOT EXISTS (
                SELECT FROM permissions.decisions AS w
                WHERE w.kind = 'withdrawn' AND w.evidence -> 'decision' = to_jsonb(d.decision_id)
            )),
        'at', floor(extract(epoch FROM d.at))::bigint,
        'spent_by', d.spent_by
    ), (
        SELECT g.evidence ->> 'guard' FROM permissions.decisions AS g
        WHERE g.kind = 'guarded' AND g.evidence -> 'allowed' = to_jsonb(d.decision_id)
        ORDER BY g.decision_id LIMIT 1
    )
    FROM permissions.decisions AS d
    WHERE d.decision_id = $1";
pub const KINDS: &[&str] = &[
    "kept",
    "undone",
    "removed",
    "refused",
    "act",
    "routine",
    "withdrawn",
    "approval_answer",
    "allowed",
    "blocked",
    "guarded",
];
const SETTLE: &str = "UPDATE permissions.decisions SET undo = jsonb_set(undo, '{after}', $2)
    WHERE decision_id = $1 AND NOT undo ? 'after'";
const ROW: &str = "SELECT agent_id, what, undo, spent_by, CASE WHEN kind = 'routine' THEN (undo->>'routine')::uuid END, extract(epoch FROM clock_timestamp() - at)::float8 FROM permissions.decisions WHERE decision_id = $1 FOR UPDATE";
const SPENT: &str = "INSERT INTO permissions.decisions (agent_id, conversation_id, kind, what, choice, evidence)
    SELECT agent_id, NULL, $2, $3, $4, $5 FROM permissions.decisions WHERE decision_id = $1 RETURNING decision_id";
const SPEND: &str = "UPDATE permissions.decisions SET spent_by = $2 WHERE decision_id = $1";
const CLAIM: &str =
    "SELECT 1 FROM permissions.decisions WHERE decision_id = $1 AND spent_by IS NULL
     AND NOT undo ? 'undo_pending' FOR UPDATE";
const SWEEP: &str =
    "SELECT k.decision_id, k.undo, extract(epoch FROM k.at)::bigint, k.spent_by IS NOT NULL
    FROM permissions.decisions k LEFT JOIN permissions.decisions r ON r.decision_id=k.spent_by
    WHERE k.kind='kept' AND k.undo IS NOT NULL AND (k.spent_by IS NULL OR
        (r.kind='removed' AND k.undo ? 'node' AND NOT k.undo ? 'pruned'))
    ORDER BY k.spent_by IS NULL, k.at, k.decision_id";

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct Remote {
    pub ssh_node: Uuid,
    pub snapshot: Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<Vec<Option<String>>>,
}

#[expect(
    clippy::too_many_arguments,
    reason = "maps the kept row, its remote handle and the call it is the verdict of"
)]
pub(crate) async fn kept_on_node(
    tx: &Transaction<'_>,
    agent: &AgentId,
    conversation: Uuid,
    command: &str,
    rules: &[&str],
    remote: &Remote,
    paths: &[std::path::PathBuf],
    call: &CallRef<'_>,
) -> Result<Allowed, StoreError> {
    nodes::lock_snapshot_registration(tx, MachineId(remote.ssh_node)).await?;
    let mut evidence = json!({"rules":rules,"kept":paths,"node":remote.ssh_node,"rule":AllowRule::KeptOnNode.id()});
    call.name_in(&mut evidence);
    let id = tx
        .query_one(
            KEPT,
            &[
                &agent.as_str(),
                &conversation,
                &command,
                &Json(evidence),
                &Json(remote),
            ],
        )
        .await?
        .get(0);
    Ok(Allowed(id))
}

/// Writes the row of a call the core let through after keeping a copy of what it changes; its handle has no `after`
/// prints until [`settle`] records them.
pub async fn kept(
    tx: &Transaction<'_>,
    agent: &AgentId,
    conversation: Uuid,
    command: &str,
    rules: &[&str],
    handle: &Handle,
    call: &CallRef<'_>,
) -> Result<Allowed, StoreError> {
    let mut evidence = json!({"rule": AllowRule::KeptCopy.id()});
    call.name_in(&mut evidence);
    keep_row(tx, agent, conversation, command, rules, handle, evidence)
        .await
        .map(Allowed)
}

/// Writes the row of the copy kept for a command the person approved. The row of that approval is the call's verdict, so
/// this one names no rule and no call, and lets nothing run.
pub async fn kept_approved(
    tx: &Transaction<'_>,
    agent: &AgentId,
    conversation: Uuid,
    command: &str,
    rules: &[&str],
    handle: &Handle,
) -> Result<i64, StoreError> {
    keep_row(tx, agent, conversation, command, rules, handle, json!({})).await
}

async fn keep_row(
    tx: &Transaction<'_>,
    agent: &AgentId,
    conversation: Uuid,
    command: &str,
    rules: &[&str],
    handle: &Handle,
    mut evidence: Value,
) -> Result<i64, StoreError> {
    let paths: Vec<String> = handle
        .roots
        .iter()
        .map(|r| r.path.display().to_string())
        .collect();
    evidence["rules"] = json!(rules);
    evidence["kept"] = json!(paths);
    let undo = serde_json::to_value(handle).expect("a handle serializes");
    let row = tx
        .query_one(
            KEPT,
            &[
                &agent.as_str(),
                &conversation,
                &command,
                &Json(evidence),
                &Json(undo),
            ],
        )
        .await?;
    Ok(row.get(0))
}

/// Why a call did not run, in the words the model read.
#[derive(Clone, Copy, Debug)]
pub struct Refusal<'a> {
    pub rule: BlockRule,
    pub what: &'a str,
    pub reason: &'a str,
    /// Whether later judgments may rest on it (`refused`). Any other block is the verdict of that call alone (`blocked`).
    pub stands: bool,
    /// The verdict that let the call run, when it was judged again before the engine was told.
    pub replaces: Option<Allowed>,
}

/// Writes the verdict of a call the rules did not let run (lina#586).
pub async fn blocked(
    tx: &Transaction<'_>,
    agent: &AgentId,
    conversation: Uuid,
    refusal: Refusal<'_>,
    call: &CallRef<'_>,
) -> Result<(), StoreError> {
    let kind = if refusal.stands { "refused" } else { "blocked" };
    let mut evidence = json!({"rule": refusal.rule.id()});
    if let Some(Allowed(id)) = refusal.replaces {
        evidence["replaces"] = json!(id);
    }
    call.name_in(&mut evidence);
    tx.execute(
        BLOCKED,
        &[
            &agent.as_str(),
            &conversation,
            &kind,
            &redact::stored(refusal.what),
            &redact::stored(refusal.reason),
            &Json(evidence),
        ],
    )
    .await?;
    Ok(())
}

/// Writes the row of an outward act Permissions refused without asking, with the reason as `choice`.
pub async fn refused(
    tx: &Transaction<'_>,
    agent: &AgentId,
    conversation: Uuid,
    what: &str,
    reason: &str,
) -> Result<(), StoreError> {
    tx.execute(REFUSED, &[&agent.as_str(), &conversation, &what, &reason])
        .await?;
    Ok(())
}

/// Records a command refused for writing outside `folder` once per `(agent, conversation, folder, command)` scope.
/// Both the chat path (`Some(conversation)`) and task path (`None`) write the same `refused` row shape with no card.
pub async fn refused_outside(
    tx: &Transaction<'_>,
    agent: &AgentId,
    conversation: Option<Uuid>,
    what: &str,
    folder: &str,
    reason: &str,
) -> Result<Option<i64>, StoreError> {
    let lock_key = json!([agent.as_str(), conversation, folder, what]).to_string();
    tx.execute(LOCK_REFUSED_OUTSIDE, &[&lock_key]).await?;
    let evidence = json!({"rule": SCRATCH_ONLY, "folder": folder});
    let row = tx
        .query_opt(
            REFUSED_OUTSIDE,
            &[
                &agent.as_str(),
                &conversation,
                &what,
                &reason,
                &Json(evidence),
                &SCRATCH_ONLY,
                &folder,
            ],
        )
        .await?;
    Ok(row.map(|r| r.get(0)))
}

/// Returns the first standing refusal for writing outside `folder` with the same command in the same scope.
pub async fn prior_outside_refusal(
    tx: &Transaction<'_>,
    agent: &AgentId,
    conversation: Option<Uuid>,
    what: &str,
    folder: &str,
) -> Result<Option<(i64, String)>, StoreError> {
    let row = tx
        .query_opt(
            PRIOR_REFUSED_OUTSIDE,
            &[
                &agent.as_str(),
                &conversation,
                &what,
                &SCRATCH_ONLY,
                &folder,
            ],
        )
        .await?;
    Ok(row.map(|r| (r.get(0), r.get(1))))
}

/// Writes the row of an outward act whose outcome nobody reported and the core settled without asking (lina#165).
pub async fn act(
    tx: &Transaction<'_>,
    agent: &AgentId,
    what: &str,
    choice: &str,
    evidence: &Value,
) -> Result<(), StoreError> {
    tx.execute(ACT, &[&agent.as_str(), &what, &choice, &Json(evidence)])
        .await?;
    Ok(())
}

fn clean_evidence(value: Value) -> Value {
    match value {
        Value::String(text) => Value::String(redact::stored(&text)),
        Value::Array(items) => Value::Array(items.into_iter().map(clean_evidence).collect()),
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(k, v)| (redact::stored(&k), clean_evidence(v)))
                .collect(),
        ),
        other => other,
    }
}

/// Records the rule or recorded decision that allowed a call (lina#586, lina#2213). An outward act of a run and an
/// approval spent through the API are no call of a turn, and name none.
pub async fn allowed(
    tx: &Transaction<'_>,
    agent: &AgentId,
    conversation: Option<Uuid>,
    what: &str,
    rule: AllowRule,
    evidence: Value,
    call: Option<&CallRef<'_>>,
) -> Result<Allowed, StoreError> {
    let what = redact::stored(what);
    let mut evidence = clean_evidence(evidence);
    if !evidence.is_object() {
        evidence = json!({});
    }
    evidence["rule"] = json!(rule.id());
    if let Some(call) = call {
        call.name_in(&mut evidence);
    }
    let id = tx
        .query_one(
            ALLOWED,
            &[
                &agent.as_str(),
                &conversation,
                &what,
                &rule.reason(),
                &Json(evidence),
            ],
        )
        .await?
        .get(0);
    Ok(Allowed(id))
}

/// The verdict rows of the calls these turns of the conversation made themselves, by turn and call id. A turn may use a
/// call id again, so each id has its rows in the order of its calls. A row that replaces another stands for the same call.
pub async fn of_turns(
    tx: &Transaction<'_>,
    agent: &AgentId,
    conversation: Uuid,
    turns: &[Uuid],
) -> Result<HashMap<(Uuid, String), VecDeque<i64>>, StoreError> {
    let turns: Vec<String> = turns.iter().map(Uuid::to_string).collect();
    let mut verdicts: HashMap<_, VecDeque<i64>> = HashMap::new();
    for row in tx
        .query(OF_TURNS, &[&agent.as_str(), &conversation, &turns])
        .await?
    {
        let of_call = verdicts.entry((row.get(0), row.get(1))).or_default();
        let replaced = row.get::<_, Option<i64>>(3);
        match of_call.iter_mut().find(|id| Some(**id) == replaced) {
            Some(earlier) => *earlier = row.get(2),
            None => of_call.push_back(row.get(2)),
        }
    }
    Ok(verdicts)
}

/// Returns the latest non-withdrawn standing decision matching `(agent, conversation, what)`.
pub async fn applicable(
    tx: &Transaction<'_>,
    agent: &AgentId,
    conversation: Option<Uuid>,
    what: &str,
) -> Result<Option<Value>, StoreError> {
    Ok(tx
        .query_opt(APPLICABLE, &[&agent.as_str(), &conversation, &what])
        .await?
        .map(|row| {
            json!({
                "id": row.get::<_, i64>(0),
                "kind": row.get::<_, String>(1),
                "choice": row.get::<_, String>(2),
            })
        }))
}

/// True when `decision_id` still stands in `permissions.standing_decisions` (visible under current RLS).
pub async fn standing_exists(tx: &Transaction<'_>, decision_id: i64) -> Result<bool, StoreError> {
    Ok(tx
        .query_opt(STANDING_BY_ID, &[&decision_id])
        .await?
        .is_some())
}

/// Reads recent decision rows matching the optional filters.
pub async fn list(
    tx: &Transaction<'_>,
    agent: Option<&AgentId>,
    conversation: Option<Uuid>,
    kind: Option<&str>,
    limit: i64,
) -> Result<Vec<Value>, StoreError> {
    Ok(tx
        .query(
            LIST,
            &[&agent.map(AgentId::as_str), &conversation, &kind, &limit],
        )
        .await?
        .into_iter()
        .map(|row| row.get(0))
        .collect())
}

/// Reads one decision row by id, with the label of the rule it names and the guard that refused the call after it was
/// allowed, where there is one (lina#586).
pub async fn get(tx: &Transaction<'_>, decision_id: i64) -> Result<Option<Value>, StoreError> {
    let Some(row) = tx.query_opt(GET, &[&decision_id]).await? else {
        return Ok(None);
    };
    let mut found: Value = row.get(0);
    if let Some(label) = found["evidence"]["rule"].as_str().and_then(words::verdict) {
        found["label"] = json!(label);
    }
    if let Some(guard) = row.get::<_, Option<String>>(1) {
        found["guard"] = json!(guard);
    }
    Ok(Some(found))
}

/// Records how each kept path looked once the command ended, which an undo compares with.
pub async fn settle(
    tx: &Transaction<'_>,
    decision: i64,
    after: &[Option<String>],
) -> Result<(), StoreError> {
    tx.execute(SETTLE, &[&decision, &Json(json!(after))])
        .await?;
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
pub enum Unundone {
    Unknown,
    NoHandle,
    Spent(i64),
    Unrestored(Unrestored),
}

impl Unundone {
    pub fn why(&self) -> String {
        match self {
            Self::Unknown => "there is no such decision".into(),
            Self::NoHandle => "this decision has nothing to undo it with".into(),
            Self::Spent(by) => format!("its copy is already used up, by decision {by}"),
            Self::Unrestored(Unrestored::Unsettled) => {
                "the command it kept a copy for has not ended yet".into()
            }
            Self::Unrestored(Unrestored::Changed(paths)) => format!(
                "nothing was put back: {} changed after the command, and an undo would land on that newer change",
                paths
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Self::Unrestored(Unrestored::Failed(e)) => format!("putting the copy back failed: {e}"),
        }
    }
}

/// Undoes a decision from its row: puts the kept copy back and writes the undo as a row, whose id it gives.
pub async fn undo(
    store: &Store,
    kept: &Path,
    decision: i64,
) -> Result<Result<i64, Unundone>, StoreError> {
    let kept = kept.to_owned();
    // Offline expiry must not spend a decision while only the node knows the result.
    // Commit the intent separately so a failed undo commit leaves it in place.
    store
        .shared(async |tx| {
            tx.execute(
                "UPDATE permissions.decisions SET undo = jsonb_set(undo,'{undo_pending}',to_jsonb($3::uuid))
                 WHERE decision_id=$1 AND kind='kept' AND spent_by IS NULL
                 AND undo ? 'ssh_node'
                 AND extract(epoch FROM clock_timestamp() - at)::float8 <= $2",
                &[&decision, &keep::retention().0.as_secs_f64(), &Uuid::new_v4()],
            )
            .await?;
            Ok(())
        })
        .await?;
    store
        .shared(async |tx| {
            let Some(row) = tx.query_opt(ROW, &[&decision]).await? else {
                return Ok(Err(Unundone::Unknown));
            };
            let (what, undo, spent): (String, Option<Value>, Option<i64>) =
                (row.get(1), row.get(2), row.get(3));
            if let Some(by) = spent {
                return Ok(Err(Unundone::Spent(by)));
            }
            if let Some(id) = row.get::<_, Option<Uuid>>(4) {
                let keeper = AgentId::new(row.get::<_, String>(0));
                let Some(choice) = scheduler::routine_undo(tx, &keeper, RoutineId(id)).await?
                else {
                    return Ok(Err(Unundone::NoHandle));
                };
                let by = spend(
                    tx,
                    decision,
                    "undone",
                    &what,
                    choice,
                    json!({"decision": decision}),
                )
                .await?;
                return Ok(Ok(by));
            }
            let Some(undo) = undo else {
                return Ok(Err(Unundone::NoHandle));
            };
            let restored = if undo.get("ssh_node").is_some() {
                use keep::remote::{Operation, Outcome};
                if row.get::<_, f64>(5) > keep::retention().0.as_secs_f64()
                    || undo.get("undo_pending").is_none()
                {
                    return Ok(Err(Unundone::NoHandle));
                }
                let Ok(remote) = serde_json::from_value::<Remote>(undo) else {
                    return Ok(Err(Unundone::NoHandle));
                };
                let node = MachineId(remote.ssh_node);
                let id = remote.snapshot;
                let after = match remote.after {
                    Some(after) => after,
                    None => {
                        let after = match store
                            .copies
                            .call(node, Operation::ReadFinish { id })
                            .await
                        {
                            Some(Outcome::Finished { after }) => after,
                            Some(_) => {
                                return Ok(Err(Unundone::Unrestored(Unrestored::Unsettled)));
                            }
                            // An absent node says nothing about whether the command ended.
                            None => {
                                return Ok(Err(Unundone::Unrestored(Unrestored::Failed(
                                    "the node did not answer".into(),
                                ))));
                            }
                        };
                        settle(tx, decision, &after).await?;
                        after
                    }
                };
                if after.is_empty() || after.iter().any(Option::is_none) {
                    return Ok(Err(Unundone::Unrestored(Unrestored::Unsettled)));
                }
                match store.copies.call(node, Operation::Undo { id }).await {
                    Some(Outcome::Restored) => Ok(()),
                    Some(Outcome::Changed { paths }) => {
                        tx.execute(
                            "UPDATE permissions.decisions SET undo=undo-'undo_pending' WHERE decision_id=$1",
                            &[&decision],
                        )
                        .await?;
                        Err(Unrestored::Changed(paths))
                    }
                    _ => Err(Unrestored::Failed(
                        "the node or its snapshot is unavailable".into(),
                    )),
                }
            } else {
                let Ok(handle) = serde_json::from_value::<Handle>(undo) else {
                    return Ok(Err(Unundone::NoHandle));
                };
                tokio::task::spawn_blocking(move || keep::restore(&kept, &handle))
                    .await
                    .unwrap_or_else(|e| Err(Unrestored::Failed(e.to_string())))
            };
            if let Err(why) = restored {
                return Ok(Err(Unundone::Unrestored(why)));
            }
            Ok(Ok(record_undo(tx, decision, &what).await?))
        })
        .await
}

async fn record_undo(tx: &Transaction<'_>, decision: i64, what: &str) -> Result<i64, StoreError> {
    spend(
        tx,
        decision,
        "undone",
        &format!("undo of decision {decision}: {what}"),
        "put the kept copy back",
        json!({"decision": decision}),
    )
    .await
}

async fn spend(
    tx: &Transaction<'_>,
    decision: i64,
    kind: &str,
    what: &str,
    choice: &str,
    evidence: Value,
) -> Result<i64, StoreError> {
    let by: i64 = tx
        .query_one(SPENT, &[&decision, &kind, &what, &choice, &Json(evidence)])
        .await?
        .get(0);
    tx.execute(SPEND, &[&decision, &by]).await?;
    Ok(by)
}

pub(crate) async fn retain_on_node(
    tx: &Transaction<'_>,
    node: Uuid,
    inventory: &keep::remote::Inventory,
) -> Result<keep::remote::Retention, StoreError> {
    use keep::remote::Retention;
    for id in &inventory.restored {
        let Some(row) = tx
            .query_opt(
                "SELECT decision_id, what, spent_by, undo ? 'undo_pending'
                 FROM permissions.decisions WHERE kind='kept' AND undo->>'ssh_node'=$1
                 AND undo->>'snapshot'=$2 FOR UPDATE SKIP LOCKED",
                &[&node.to_string(), &id.to_string()],
            )
            .await?
        else {
            return Ok(Retention::Retry);
        };
        if row.get::<_, Option<i64>>(2).is_none() {
            if !row.get::<_, bool>(3) {
                return Ok(Retention::Retry);
            }
            record_undo(tx, row.get(0), row.get(1)).await?;
        }
    }
    let (age, limit) = keep::retention();
    let limit = limit.min(inventory.limit);
    let past_core_limit = inventory
        .age_seconds
        .iter()
        .filter_map(|(id, &seconds)| (seconds >= age.as_secs()).then_some(id));
    let mut candidates = inventory.expired.clone();
    candidates.extend(past_core_limit);
    let keeper = if candidates.is_empty() {
        None
    } else {
        let Some(keeper) = nodes::try_lock_snapshot_cleanup(tx, MachineId(node)).await? else {
            return Ok(Retention::Retry);
        };
        Some(keeper)
    };
    let rows = tx
        .query(
            "SELECT k.decision_id, (k.undo->>'snapshot')::uuid, r.kind,
        extract(epoch FROM clock_timestamp() - k.at)::float8, k.undo ? 'after'
        FROM permissions.decisions k LEFT JOIN permissions.decisions r ON r.decision_id=k.spent_by
        WHERE k.kind='kept' AND k.undo->>'ssh_node'=$1 AND (k.undo->>'snapshot')::uuid = ANY($2)
        ORDER BY k.at, k.decision_id",
            &[&node.to_string(), &inventory.snapshots],
        )
        .await?;
    if let Some(keeper) = keeper {
        let registered: std::collections::HashSet<Uuid> =
            rows.iter().map(|row| row.get(1)).collect();
        if let Some(id) = candidates
            .into_iter()
            .find(|id| !registered.contains(id) && inventory.snapshots.contains(id))
        {
            let evidence = json!({"node":node,"snapshot":id,"abandoned":true});
            tx.execute("INSERT INTO permissions.decisions (agent_id,kind,what,choice,evidence)
                SELECT $1,'removed','an SSH snapshot without a kept decision','removed it after expiry',$2
                WHERE NOT EXISTS (SELECT FROM permissions.decisions WHERE kind='removed' AND evidence=$2)", &[&keeper, &evidence]).await?;
            return Ok(Retention::Remove(id));
        }
    }
    let mut unspent = Vec::new();
    let mut oldest = None;
    for row in rows {
        let id: Uuid = row.get(1);
        if let Some(kind) = row.get::<_, Option<String>>(2) {
            if kind == "removed" {
                return Ok(Retention::Remove(id));
            }
            // The measurement predates an undo and may include bytes it freed.
            return Ok(Retention::Retry);
        }
        let decision: i64 = row.get(0);
        if row.get::<_, f64>(3) > age.as_secs_f64() || inventory.expired.contains(&id) {
            unspent.clear();
            unspent.push(decision);
            oldest = Some((decision, id, "removed an expired SSH snapshot".to_owned()));
            break;
        }
        unspent.push(decision);
        if oldest.is_none() && inventory.bytes > limit && row.get::<_, bool>(4) {
            oldest = Some((
                decision,
                id,
                format!("removed the oldest SSH snapshot to stay within {limit} bytes"),
            ));
        }
    }
    let Some((decision, id, choice)) = oldest else {
        return Ok(if inventory.bytes > limit {
            Retention::Retry
        } else {
            Retention::Fit
        });
    };
    // Undo holds the row while waiting for this node to answer its next poll.
    // A size decision also depends on the other copies still occupying their bytes.
    let locked = tx
        .query(
            "SELECT (undo->>'undo_pending')::uuid FROM permissions.decisions WHERE decision_id = ANY($1)
        AND spent_by IS NULL FOR UPDATE SKIP LOCKED",
            &[&unspent],
        )
        .await?;
    if locked.len() != unspent.len() {
        return Ok(Retention::Retry);
    }
    // A delayed inventory can still list a copy that an undo has already consumed.
    // Require a fresh read after the node learns the pending attempts.
    let pending: Vec<_> = locked
        .iter()
        .filter_map(|row| row.get::<_, Option<Uuid>>(0))
        .collect();
    if pending.iter().any(|id| !inventory.rechecked.contains(id)) {
        return Ok(Retention::Recheck(pending));
    }
    spend(
        tx,
        decision,
        "removed",
        &format!("the kept snapshot of decision {decision}"),
        &choice,
        json!({"decision":decision,"node":node,"snapshot":id}),
    )
    .await?;
    Ok(Retention::Remove(id))
}

pub async fn sweep(store: &Store, kept: &Path, now: i64) {
    let (age, room) = keep::retention();
    sweep_within(store, kept, now, age, room).await;
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct NodeCopy {
    pub node: Uuid,
    pub snapshot: Uuid,
    pub digest: String,
    pub bytes: u64,
}

impl NodeCopy {
    pub fn path(&self, kept: &Path) -> std::path::PathBuf {
        kept.join("nodes")
            .join(self.node.to_string())
            .join(self.snapshot.to_string())
    }

    fn prune(&self, kept: &Path, decision: i64) -> bool {
        match std::fs::remove_file(self.path(kept)) {
            Ok(()) => true,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => true,
            Err(error) => {
                eprintln!("lina-core: removing node copy of decision {decision}: {error}");
                false
            }
        }
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum CopyLocation {
    Local(Handle),
    Node(NodeCopy),
    Ssh(Remote),
}

pub async fn sweep_within(
    store: &Store,
    kept: &Path,
    now: i64,
    most_age: Duration,
    most_room: u64,
) {
    let folder = kept.to_owned();
    let _kept_dir_lock = match tokio::task::spawn_blocking(move || {
        let dir = std::fs::File::open(folder)?;
        dir.lock()?;
        Ok::<_, std::io::Error>(dir)
    })
    .await
    {
        Ok(Ok(dir)) => Some(dir),
        Ok(Err(error)) if error.kind() == std::io::ErrorKind::NotFound => None,
        Ok(Err(error)) => return eprintln!("lina-core: locking kept copies for removal: {error}"),
        Err(error) => return eprintln!("lina-core: starting removal of kept copies: {error}"),
    };
    let rows = match store
        .shared(async |tx| Ok(tx.query(SWEEP, &[]).await?))
        .await
    {
        Ok(rows) => rows,
        Err(error) => return crate::store::report(&error),
    };
    let found: Vec<(i64, CopyLocation, i64, bool)> = rows
        .iter()
        .filter_map(|r| {
            let handle = serde_json::from_value(r.get::<_, Value>(1)).ok()?;
            Some((r.get(0), handle, r.get(2), r.get(3)))
        })
        .collect();
    // Snapshots share stored files, so the room is the store's, read again after each removal.
    let mut remote: u64 = found
        .iter()
        .map(|(_, copy, _, _)| match copy {
            CopyLocation::Local(_) | CopyLocation::Ssh(_) => 0,
            CopyLocation::Node(copy) => copy.bytes,
        })
        .sum();
    let mut total = keep::store_size(kept) + remote;
    let oldest = now - i64::try_from(most_age.as_secs()).unwrap_or(i64::MAX);
    let mut pruned = Vec::new();
    let mut blocked = false;
    for (decision, handle, at, spent) in found {
        // Finish committed deletions first. Do not evict a newer copy to compensate
        // for bytes already scheduled for removal.
        if spent {
            if let CopyLocation::Node(copy) = handle {
                if copy.prune(kept, decision) {
                    pruned.push(decision);
                    remote -= copy.bytes;
                    total -= copy.bytes;
                } else {
                    blocked = true;
                }
            }
            continue;
        }
        let choice = if at < oldest {
            format!("removed it after {} days", most_age.as_secs() / 86_400)
        } else if !blocked && total > most_room && !matches!(handle, CopyLocation::Ssh(_)) {
            format!("removed the oldest snapshot to stay within {most_room} bytes")
        } else {
            continue;
        };
        let what = format!("the kept snapshot of decision {decision}");
        let mut measuring = None;
        let written = store
            .shared(async |tx| {
                if tx.query_opt(CLAIM, &[&decision]).await?.is_none() {
                    return Ok(None);
                }
                // An undo of a different decision can free space while the claim waits.
                if at >= oldest {
                    let dir = kept.to_owned();
                    let measured = tokio::task::spawn_blocking(move || {
                        let lock = keep::hold(&dir, false)?;
                        Ok::<_, std::io::Error>((lock, keep::store_size(&dir)))
                    })
                    .await;
                    match measured {
                        Ok(Ok((lock, bytes))) if bytes + remote > most_room => {
                            measuring = Some(lock)
                        }
                        Ok(Ok(_)) => return Ok(None),
                        error => {
                            eprintln!("lina-core: measuring kept copies for removal: {error:?}");
                            return Ok(None);
                        }
                    }
                }
                let room = match &handle {
                    CopyLocation::Local(local) => keep::room(kept, local),
                    CopyLocation::Node(copy) => copy.bytes,
                    CopyLocation::Ssh(_) => 0,
                };
                spend(
                    tx,
                    decision,
                    "removed",
                    &what,
                    &choice,
                    match &handle {
                        CopyLocation::Ssh(remote) => json!({"decision":decision,"node":remote.ssh_node,"snapshot":remote.snapshot}),
                        _ => json!({"decision": decision, "bytes": room}),
                    },
                )
                .await
                .map(Some)
            })
            .await;
        drop(measuring);
        match written {
            Ok(by) => {
                if by.is_some() {
                    match handle {
                        CopyLocation::Local(local) => keep::discard(kept, &local),
                        CopyLocation::Ssh(_) => continue,
                        CopyLocation::Node(copy) => {
                            if copy.prune(kept, decision) {
                                pruned.push(decision);
                                remote -= copy.bytes;
                            } else {
                                blocked = true;
                            }
                        }
                    }
                }
                total = keep::store_size(kept) + remote;
            }
            Err(error) => crate::store::report(&error),
        }
    }
    if !pruned.is_empty()
        && let Err(error) = store
            .shared(async |tx| {
                tx.execute(
                    "UPDATE permissions.decisions SET undo=undo || '{\"pruned\":true}'::jsonb
                     WHERE decision_id=ANY($1)",
                    &[&pruned],
                )
                .await?;
                Ok(())
            })
            .await
    {
        crate::store::report(&error);
    }
}
