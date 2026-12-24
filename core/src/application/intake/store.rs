//! PostgreSQL persistence for intake decisions, outside goal grounds, thread links, ideas, and slot placement (lina#58).

use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use tokio_postgres::Row;
use tokio_postgres::types::Json;
use uuid::Uuid;

use super::eval::{CountScore, MIN_LABELLED_ITEMS};
use super::exchange::Exchange;
use super::model::OpenGoalCandidate;
use super::rules::{
    AcceptMode, ExplicitTarget, GroundStrength, Route, Source, SpeakerKind, WorkSize,
};
use super::{GoalGrounds, IntakeDecision};
use crate::events;
use crate::store::{AgentId, StoreError, Transaction};

const DECISION_COLS: &str =
    "decision_id, request_key, agent, source, speaker_kind, sender, source_id,
    thread_key, route, decided_by, target_kind, target_id, linked_goal_id, assigned_agent,
    work_kind, work_size, work_kit, placement, accept_mode, would_route, reason, timeline_line,
    floor(extract(epoch FROM created_at))::bigint, pending_cross_agent, source_conversation, answer_to";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct PendingOutsideGrounds {
    pub source: String,
    pub sender: String,
    pub matched_rule: String,
    pub strength: GroundStrength,
    pub rule_version: String,
    pub thread_key: Option<String>,
}

impl PendingOutsideGrounds {
    pub(crate) fn for_goal(&self, goal_id: Uuid) -> GoalGrounds {
        GoalGrounds {
            goal_id,
            source: self.source.clone(),
            sender: self.sender.clone(),
            matched_rule: self.matched_rule.clone(),
            strength: self.strength,
            rule_version: self.rule_version.clone(),
            thread_key: self.thread_key.clone(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum PendingCrossAgent {
    PrepGoal {
        assignee: String,
        title: String,
        direction: String,
        #[serde(default)]
        work_kit: Option<String>,
        #[serde(default)]
        work_size: Option<String>,
        #[serde(default)]
        placement: Option<String>,
        #[serde(default)]
        pinned_node_id: Option<Uuid>,
        #[serde(default)]
        outside_grounds: Option<PendingOutsideGrounds>,
    },
    GoalDelivery {
        goal_agent: String,
        conversation_id: Uuid,
        speaker_kind: SpeakerKind,
        owner_text: String,
        quoted_payload: String,
        #[serde(default)]
        target_item: Option<Uuid>,
        /// False in a delivery stored before this field, whose words then count as from no owner device.
        #[serde(default)]
        owner_device: bool,
    },
}

pub(crate) struct StoredDecision {
    pub decision: IntakeDecision,
    pub pending: Option<PendingCrossAgent>,
    pub exchange: Option<Exchange>,
}

pub(crate) struct NewDecision<'a> {
    pub exchange: Option<Exchange>,
    pub request_key: &'a str,
    pub agent: &'a AgentId,
    pub source: Source,
    pub speaker_kind: SpeakerKind,
    pub sender: &'a str,
    pub source_id: Option<&'a str>,
    pub thread_key: Option<&'a str>,
    pub route: Route,
    pub decided_by: &'a str,
    pub target_kind: Option<&'a str>,
    pub target_id: Option<Uuid>,
    pub linked_goal_id: Option<Uuid>,
    pub assigned_agent: Option<&'a str>,
    pub work_kind: Option<&'a str>,
    pub work_size: Option<WorkSize>,
    pub work_kit: Option<&'a str>,
    pub placement: Option<&'a str>,
    pub accept_mode: AcceptMode,
    pub would_route: Option<Route>,
    pub reason: &'a str,
    pub timeline_line: &'a str,
    pub pending_cross_agent: Option<&'a PendingCrossAgent>,
}

fn decision_from_row(row: &Row) -> IntakeDecision {
    let source_str: &str = row.get(3);
    let speaker_str: &str = row.get(4);
    let route_str: &str = row.get(8);
    let size_str: Option<&str> = row.get(15);
    let mode_str: &str = row.get(18);
    let would_str: Option<&str> = row.get(19);
    IntakeDecision {
        decision_id: row.get(0),
        request_key: row.get(1),
        agent: row.get(2),
        source: Source::parse(source_str).unwrap_or(Source::Outside),
        speaker_kind: match speaker_str {
            "owner" => SpeakerKind::Owner,
            "agent" => SpeakerKind::Agent,
            _ => SpeakerKind::Outside,
        },
        sender: row.get(5),
        source_id: row.get(6),
        thread_key: row.get(7),
        route: Route::parse(route_str).unwrap_or(Route::Pass),
        decided_by: row.get(9),
        target_kind: row.get(10),
        target_id: row.get(11),
        linked_goal_id: row.get(12),
        assigned_agent: row.get(13),
        work_kind: row.get(14),
        work_size: size_str.and_then(WorkSize::parse),
        work_kit: row.get(16),
        placement: row.get(17),
        accept_mode: AcceptMode::parse(mode_str).unwrap_or(AcceptMode::Observe),
        would_route: would_str.and_then(Route::parse),
        reason: row.get(20),
        timeline_line: row.get(21),
        created_at: row.get(22),
        deduplicated: false,
        session_payload: None,
    }
}

fn stored_from_row(row: &Row) -> StoredDecision {
    let pending = row
        .get::<_, Option<Json<PendingCrossAgent>>>(23)
        .map(|Json(p)| p);
    StoredDecision {
        decision: decision_from_row(row),
        pending,
        exchange: row
            .get::<_, Option<Uuid>>("source_conversation")
            .map(|from| Exchange {
                from,
                answer_to: row.get("answer_to"),
            }),
    }
}

pub(crate) async fn lock_request_key(
    tx: &Transaction<'_>,
    request_key: &str,
) -> Result<(), StoreError> {
    tx.execute(
        "SELECT pg_advisory_xact_lock(hashtextextended($1, 0))",
        &[&request_key],
    )
    .await?;
    Ok(())
}

pub(crate) async fn lock_cross_agent(
    tx: &Transaction<'_>,
    decision_id: Uuid,
) -> Result<(), StoreError> {
    let key = format!("intake_cross_agent:{decision_id}");
    tx.execute(
        "SELECT pg_advisory_xact_lock(hashtextextended($1, 0))",
        &[&key],
    )
    .await?;
    Ok(())
}

pub(super) async fn lock_decision(
    tx: &Transaction<'_>,
    decision_id: Uuid,
) -> Result<(), StoreError> {
    tx.query_opt(
        "SELECT 1 FROM public.intake_decisions WHERE decision_id = $1 FOR UPDATE",
        &[&decision_id],
    )
    .await?;
    Ok(())
}

pub(super) async fn find_answer(
    tx: &Transaction<'_>,
    question: Uuid,
) -> Result<Option<StoredDecision>, StoreError> {
    let sql = format!(
        "SELECT {DECISION_COLS} FROM public.intake_decisions
         WHERE (answer_to = $1 AND route = 'pass')
            OR decision_id = (
                SELECT q.answered_by_decision_id
                FROM public.agent_deliveries q
                WHERE q.decision_id = $1 AND q.answered_by_decision_id IS NOT NULL
            )
         ORDER BY created_at ASC
         LIMIT 1"
    );
    Ok(tx
        .query_opt(&sql, &[&question])
        .await?
        .as_ref()
        .map(stored_from_row))
}

pub(crate) async fn find_by_request_key(
    tx: &Transaction<'_>,
    request_key: &str,
) -> Result<Option<StoredDecision>, StoreError> {
    let sql = format!("SELECT {DECISION_COLS} FROM public.intake_decisions WHERE request_key = $1");
    Ok(tx
        .query_opt(&sql, &[&request_key])
        .await?
        .as_ref()
        .map(stored_from_row))
}

pub(crate) async fn find_agent_decision_context(
    tx: &Transaction<'_>,
    decision_id: Uuid,
) -> Result<Option<(String, String, Option<Uuid>, Option<String>)>, StoreError> {
    let row = tx
        .query_opt(
            "SELECT agent, sender, source_conversation, thread_key
             FROM public.intake_decisions
             WHERE decision_id = $1 AND source = 'agent'",
            &[&decision_id],
        )
        .await?;
    Ok(row.map(|r| (r.get(0), r.get(1), r.get(2), r.get(3))))
}

pub(crate) async fn complete_cross_agent(
    tx: &Transaction<'_>,
    decision_id: Uuid,
    linked_goal_id: Option<Uuid>,
) -> Result<(), StoreError> {
    tx.execute(
        "UPDATE public.intake_decisions
         SET linked_goal_id = coalesce($2, linked_goal_id),
             pending_cross_agent = NULL
         WHERE decision_id = $1",
        &[&decision_id, &linked_goal_id],
    )
    .await?;
    Ok(())
}

pub(crate) async fn find_prep_goal(
    tx: &Transaction<'_>,
    agent: &AgentId,
    title: &str,
    direction: &str,
) -> Result<Option<Uuid>, StoreError> {
    let agent_str = agent.as_str();
    let row = tx
        .query_opt(
            "SELECT goal_id FROM goals.goals
             WHERE agent = $1 AND title = $2 AND direction = $3
             ORDER BY goal_id DESC LIMIT 1",
            &[&agent_str, &title, &direction],
        )
        .await?;
    Ok(row.map(|r| r.get(0)))
}

pub(crate) async fn turn_exists(tx: &Transaction<'_>, turn_id: Uuid) -> Result<bool, StoreError> {
    crate::talk::queries::turn_exists(tx, turn_id).await
}

pub(crate) async fn goal_conversation(
    tx: &Transaction<'_>,
    goal_id: Uuid,
) -> Result<Option<(Uuid, String)>, StoreError> {
    let row = tx
        .query_opt(
            "SELECT conversation_id, agent FROM goals.goals WHERE goal_id = $1",
            &[&goal_id],
        )
        .await?;
    Ok(row.map(|r| (r.get(0), r.get(1))))
}

pub(crate) async fn list_open_goals(
    tx: &Transaction<'_>,
    agent: &AgentId,
    limit: i64,
) -> Result<Vec<OpenGoalCandidate>, StoreError> {
    let agent_str = agent.as_str();
    let limit = limit.clamp(1, 100);
    let rows = tx
        .query(
            "SELECT goal_id, title
             FROM goals.goals
             WHERE agent = $1 AND state = 'open'
             ORDER BY changed_at DESC, goal_id DESC
             LIMIT $2",
            &[&agent_str, &limit],
        )
        .await?;
    Ok(rows
        .iter()
        .map(|row| OpenGoalCandidate {
            goal_id: row.get(0),
            title: row.get(1),
        })
        .collect())
}

pub(crate) async fn insert_decision(
    tx: &Transaction<'_>,
    new: &NewDecision<'_>,
) -> Result<(StoredDecision, bool), StoreError> {
    let sql = format!(
        "INSERT INTO public.intake_decisions (
            request_key, agent, source, speaker_kind, sender, source_id, thread_key,
            route, decided_by, target_kind, target_id, linked_goal_id, assigned_agent,
            work_kind, work_size, work_kit, placement, accept_mode, would_route, reason,
            timeline_line, pending_cross_agent, source_conversation, answer_to
         ) VALUES (
            $1, $2, $3, $4, $5, $6, $7,
            $8, $9, $10, $11, $12, $13,
            $14, $15, $16, $17, $18, $19, $20, $21, $22, $23, $24
         )
         ON CONFLICT (request_key) DO NOTHING
         RETURNING {DECISION_COLS}"
    );
    let source = new.source.as_str();
    let speaker = new.speaker_kind.as_str();
    let route = new.route.as_str();
    let size = new.work_size.map(WorkSize::as_str);
    let mode = new.accept_mode.as_str();
    let would = new.would_route.map(Route::as_str);
    let agent = new.agent.as_str();
    let pending = new.pending_cross_agent.map(Json);
    if let Some(row) = tx
        .query_opt(
            &sql,
            &[
                &new.request_key,
                &agent,
                &source,
                &speaker,
                &new.sender,
                &new.source_id,
                &new.thread_key,
                &route,
                &new.decided_by,
                &new.target_kind,
                &new.target_id,
                &new.linked_goal_id,
                &new.assigned_agent,
                &new.work_kind,
                &size,
                &new.work_kit,
                &new.placement,
                &mode,
                &would,
                &new.reason,
                &new.timeline_line,
                &pending,
                &new.exchange.map(|e| e.from),
                &new.exchange.and_then(|e| e.answer_to),
            ],
        )
        .await?
    {
        let stored = stored_from_row(&row);
        append_event(tx, stored.decision.decision_id).await?;
        return Ok((stored, false));
    }
    let mut existing = find_by_request_key(tx, new.request_key)
        .await?
        .expect("conflict on request_key must leave an existing row");
    existing.decision.deduplicated = true;
    Ok((existing, true))
}

pub(crate) async fn append_event(
    tx: &Transaction<'_>,
    decision_id: Uuid,
) -> Result<(), StoreError> {
    tx.execute(events::LOCK, &[]).await?;
    tx.execute(
        "INSERT INTO public.events (source, kind, id) VALUES ('intake', 'decision', $1)",
        &[&decision_id.to_string()],
    )
    .await?;
    Ok(())
}

/// The goal a thread is linked to, ended or not: a correction after its end still belongs to the agent that kept it.
pub(crate) async fn find_thread_goal(
    tx: &Transaction<'_>,
    thread_key: &str,
) -> Result<Option<Uuid>, StoreError> {
    let sql = "SELECT goal_id FROM public.intake_thread_links WHERE thread_key = $1";
    Ok(tx.query_opt(sql, &[&thread_key]).await?.map(|r| r.get(0)))
}

pub(crate) async fn find_open_thread_goal(
    tx: &Transaction<'_>,
    thread_key: &str,
) -> Result<Option<Uuid>, StoreError> {
    let row = tx
        .query_opt(
            "SELECT l.goal_id FROM public.intake_thread_links l
             JOIN goals.goals g ON g.goal_id = l.goal_id
             WHERE l.thread_key = $1 AND g.state = 'open'",
            &[&thread_key],
        )
        .await?;
    Ok(row.map(|r| r.get(0)))
}

pub(crate) async fn link_thread_goal(
    tx: &Transaction<'_>,
    thread_key: &str,
    goal_id: Uuid,
    agent: &AgentId,
) -> Result<(), StoreError> {
    let agent_str = agent.as_str();
    tx.execute(
        "INSERT INTO public.intake_thread_links (thread_key, goal_id, agent)
         VALUES ($1, $2, $3)
         ON CONFLICT (thread_key) DO UPDATE
           SET goal_id = EXCLUDED.goal_id, agent = EXCLUDED.agent",
        &[&thread_key, &goal_id, &agent_str],
    )
    .await?;
    Ok(())
}

pub(crate) async fn record_goal_grounds(
    tx: &Transaction<'_>,
    grounds: &GoalGrounds,
) -> Result<(), StoreError> {
    let strength = grounds.strength.as_str();
    tx.execute(
        "INSERT INTO public.intake_goal_grounds
            (goal_id, source, sender, matched_rule, strength, rule_version, thread_key)
         VALUES ($1, $2, $3, $4, $5, $6, $7)
         ON CONFLICT (goal_id) DO NOTHING",
        &[
            &grounds.goal_id,
            &grounds.source,
            &grounds.sender,
            &grounds.matched_rule,
            &strength,
            &grounds.rule_version,
            &grounds.thread_key,
        ],
    )
    .await?;
    Ok(())
}

pub(crate) async fn load_goal_grounds(
    tx: &Transaction<'_>,
    goal_id: Uuid,
) -> Result<Option<GoalGrounds>, StoreError> {
    let row = tx
        .query_opt(
            "SELECT goal_id, source, sender, matched_rule, strength, rule_version, thread_key
             FROM public.intake_goal_grounds WHERE goal_id = $1",
            &[&goal_id],
        )
        .await?;
    Ok(row.map(|r| {
        let strength_str: &str = r.get(4);
        GoalGrounds {
            goal_id: r.get(0),
            source: r.get(1),
            sender: r.get(2),
            matched_rule: r.get(3),
            strength: GroundStrength::parse(strength_str).unwrap_or(GroundStrength::Inferred),
            rule_version: r.get(5),
            thread_key: r.get(6),
        }
    }))
}

pub(crate) async fn insert_idea(
    tx: &Transaction<'_>,
    agent: &AgentId,
    kind: &str,
    title: &str,
    body: &str,
    source: Source,
    request_key: &str,
) -> Result<Uuid, StoreError> {
    let agent_str = agent.as_str();
    let source_str = source.as_str();
    if let Some(row) = tx
        .query_opt(
            "INSERT INTO public.intake_ideas (agent, kind, title, body, source, request_key)
             VALUES ($1, $2, $3, $4, $5, $6)
             ON CONFLICT (request_key) DO NOTHING
             RETURNING idea_id",
            &[&agent_str, &kind, &title, &body, &source_str, &request_key],
        )
        .await?
    {
        return Ok(row.get(0));
    }
    let row = tx
        .query_one(
            "SELECT idea_id FROM public.intake_ideas WHERE request_key = $1",
            &[&request_key],
        )
        .await?;
    Ok(row.get(0))
}

pub(crate) struct StoredRoutineProposal {
    pub agent: AgentId,
    pub body: String,
    pub state: String,
    pub approval: Option<serde_json::Value>,
}

pub(crate) async fn find_open_todo_by_once_key(
    tx: &Transaction<'_>,
    once_key: &str,
) -> Result<Option<Uuid>, StoreError> {
    let row = tx
        .query_opt(
            "SELECT todo_id FROM goals.todos WHERE once_key = $1 AND state = 'open'",
            &[&once_key],
        )
        .await?;
    Ok(row.map(|r| r.get(0)))
}

pub(crate) async fn load_routine_proposal_for_answer(
    tx: &Transaction<'_>,
    idea_id: Uuid,
    todo_id: Uuid,
) -> Result<Option<StoredRoutineProposal>, StoreError> {
    let Some(idea) = tx
        .query_opt(
            "SELECT agent, body, state FROM public.intake_ideas
             WHERE idea_id = $1 AND kind = 'routine_proposal' FOR UPDATE",
            &[&idea_id],
        )
        .await?
    else {
        return Ok(None);
    };
    let approval = tx
        .query_opt(
            "SELECT approval FROM goals.todos WHERE todo_id = $1",
            &[&todo_id],
        )
        .await?
        .and_then(|r| r.get::<_, Option<serde_json::Value>>(0));
    Ok(Some(StoredRoutineProposal {
        agent: AgentId::new(idea.get::<_, String>(0)),
        body: idea.get(1),
        state: idea.get(2),
        approval,
    }))
}

pub(crate) async fn set_routine_proposal_state(
    tx: &Transaction<'_>,
    idea_id: Uuid,
    state: &str,
) -> Result<bool, StoreError> {
    let updated = tx
        .execute(
            "UPDATE public.intake_ideas SET state = $2
             WHERE idea_id = $1 AND kind = 'routine_proposal' AND state = 'open'",
            &[&idea_id, &state],
        )
        .await?;
    Ok(updated > 0)
}

pub(crate) async fn todo_goal(
    tx: &Transaction<'_>,
    todo_id: Uuid,
) -> Result<Option<Uuid>, StoreError> {
    let row = tx
        .query_opt(
            "SELECT goal_id FROM goals.todos WHERE todo_id = $1",
            &[&todo_id],
        )
        .await?;
    Ok(row.and_then(|r| r.get(0)))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ResolvedReplyTarget {
    pub(crate) target_id: Uuid,
    pub(crate) target_kind: &'static str,
    pub(crate) question_item: Option<Uuid>,
}

async fn resolve_todo_target(
    tx: &Transaction<'_>,
    todo_id: Uuid,
) -> Result<Option<ResolvedReplyTarget>, StoreError> {
    let Some(row) = tx
        .query_opt(
            "SELECT goal_id, todo_id FROM goals.todos WHERE todo_id = $1",
            &[&todo_id],
        )
        .await?
    else {
        return Ok(None);
    };
    let goal_id: Option<Uuid> = row.get(0);
    let todo_id: Uuid = row.get(1);
    Ok(Some(match goal_id {
        Some(gid) => ResolvedReplyTarget {
            target_id: gid,
            target_kind: "goal",
            question_item: Some(todo_id),
        },
        None => ResolvedReplyTarget {
            target_id: todo_id,
            target_kind: "todo",
            question_item: Some(todo_id),
        },
    }))
}

async fn resolve_notice_target(
    tx: &Transaction<'_>,
    notice_id: Uuid,
) -> Result<Option<ResolvedReplyTarget>, StoreError> {
    let Some(item_id) = crate::talk::notice::notice_item_id(tx, notice_id).await? else {
        return Ok(None);
    };
    let Some(linked) = item_id else {
        return Ok(Some(ResolvedReplyTarget {
            target_id: notice_id,
            target_kind: "todo",
            question_item: None,
        }));
    };
    if let Some(resolved) = resolve_todo_target(tx, linked).await? {
        return Ok(Some(resolved));
    }
    let target_kind = if entity_exists(tx, ExplicitTarget::Goal(linked)).await? {
        "goal"
    } else {
        "todo"
    };
    Ok(Some(ResolvedReplyTarget {
        target_id: linked,
        target_kind,
        question_item: None,
    }))
}

pub(crate) async fn resolve_reply_target(
    tx: &Transaction<'_>,
    reply_to: Uuid,
) -> Result<Option<ResolvedReplyTarget>, StoreError> {
    if let Some(resolved) = resolve_todo_target(tx, reply_to).await? {
        return Ok(Some(resolved));
    }
    if let Some(resolved) = resolve_notice_target(tx, reply_to).await? {
        return Ok(Some(resolved));
    }
    if let Some(row) = tx
        .query_opt(
            "SELECT item_id FROM public.outgoing WHERE id = $1",
            &[&reply_to],
        )
        .await?
    {
        let item_id: Option<String> = row.get(0);
        if let Some(parsed) = item_id.as_deref().and_then(|s| Uuid::parse_str(s).ok()) {
            if let Some(resolved) = resolve_todo_target(tx, parsed).await? {
                return Ok(Some(resolved));
            }
            if let Some(resolved) = resolve_notice_target(tx, parsed).await? {
                return Ok(Some(resolved));
            }
            let target_kind = if entity_exists(tx, ExplicitTarget::Goal(parsed)).await? {
                "goal"
            } else {
                "todo"
            };
            return Ok(Some(ResolvedReplyTarget {
                target_id: parsed,
                target_kind,
                question_item: None,
            }));
        }
        return Ok(Some(ResolvedReplyTarget {
            target_id: reply_to,
            target_kind: "todo",
            question_item: None,
        }));
    }
    Ok(None)
}

pub(crate) async fn entity_exists(
    tx: &Transaction<'_>,
    target: ExplicitTarget,
) -> Result<bool, StoreError> {
    let sql = match target {
        ExplicitTarget::Goal(_) => "SELECT EXISTS (SELECT 1 FROM goals.goals WHERE goal_id = $1)",
        ExplicitTarget::Todo(_) => "SELECT EXISTS (SELECT 1 FROM goals.todos WHERE todo_id = $1)",
    };
    let id = match target {
        ExplicitTarget::Goal(id) | ExplicitTarget::Todo(id) => id,
    };
    Ok(tx.query_one(sql, &[&id]).await?.get(0))
}

pub(crate) async fn sender_on_roster(
    tx: &Transaction<'_>,
    source: Source,
    sender: &str,
) -> Result<bool, StoreError> {
    match source {
        Source::Owner => Ok(true),
        Source::Agent => agent_on_roster(tx, sender).await,
        Source::Outside => {
            if sender.trim().is_empty() {
                return Ok(false);
            }
            let on_roster: bool = tx
                .query_one("SELECT public.intake_sender_on_roster($1)", &[&sender])
                .await?
                .get(0);
            Ok(on_roster)
        }
    }
}

pub(crate) async fn agent_on_roster(
    tx: &Transaction<'_>,
    agent_id: &str,
) -> Result<bool, StoreError> {
    Ok(tx
        .query_one(
            "SELECT EXISTS (SELECT 1 FROM world.agent_list WHERE id = $1)",
            &[&agent_id],
        )
        .await?
        .get(0))
}

fn choose_placement_sql() -> &'static str {
    static SQL: LazyLock<String> = LazyLock::new(|| {
        let fit = crate::goals::machine_can_take(
            "m.tools",
            "m.facts",
            "m.os_only",
            "NULL::text",
            "'{}'::jsonb",
        );
        let takes = crate::nodes::takes_new_work_sql("m.facts");
        format!(
            "SELECT m.node_id, m.name
             FROM public.nodes m
             WHERE m.removed_at IS NULL
               AND m.token_sha256 IS NOT NULL
               AND m.seen_at IS NOT NULL
               AND m.seen_at > now() - interval '5 minutes'
               AND {takes}
               AND {takes_runs}
               AND {fit}
               AND greatest(coalesce((m.facts->>'slots')::bigint, 1) - (
                   SELECT count(*) FROM goals.runs r
                   WHERE r.node_id = m.node_id AND r.state IN ('queued', 'running')
               ), 0) >= $1
             ORDER BY greatest(coalesce((m.facts->>'slots')::bigint, 1) - (
                   SELECT count(*) FROM goals.runs r
                   WHERE r.node_id = m.node_id AND r.state IN ('queued', 'running')
               ), 0) ASC, m.name ASC
             LIMIT 1",
            takes_runs = crate::nodes::M_TAKES_RUNS
        )
    });
    SQL.as_str()
}

/// Choose the smallest free eligible container slot matching `size`, or fall back to the all-device node queue.
pub(crate) async fn choose_placement(
    tx: &Transaction<'_>,
    size: WorkSize,
) -> Result<(String, Option<Uuid>), StoreError> {
    let need = i64::from(size.min_slots());
    let fit = tx.query_opt(choose_placement_sql(), &[&need]).await?;
    if let Some(row) = fit {
        let node_id: Uuid = row.get(0);
        let name: String = row.get(1);
        return Ok((format!("slot:{name}"), Some(node_id)));
    }
    Ok(("queue:all_devices".to_owned(), None))
}

/// Replaces the recorded result of one source and candidate with the owner's connection.
pub(super) async fn record_model_result(
    tx: &tokio_postgres::Transaction<'_>,
    source: &str,
    model: &str,
    effort: &str,
    model_score: &CountScore,
    rules_score: &CountScore,
) -> Result<(), tokio_postgres::Error> {
    tx.execute(
        "INSERT INTO public.intake_model_results
             (source, model, reasoning_effort, model_correct, rules_correct, total)
         VALUES ($1, $2, $3, $4, $5, $6)
         ON CONFLICT (source, model, reasoning_effort) DO UPDATE
         SET model_correct = EXCLUDED.model_correct, rules_correct = EXCLUDED.rules_correct,
             total = EXCLUDED.total, recorded_at = now()",
        &[
            &source,
            &model,
            &effort,
            &(model_score.correct as i64),
            &(rules_score.correct as i64),
            &(model_score.total as i64),
        ],
    )
    .await?;
    Ok(())
}

pub(super) async fn model_beat_rules(
    tx: &Transaction<'_>,
    source: Source,
    model: &str,
    effort: &str,
) -> Result<bool, StoreError> {
    Ok(tx
        .query_one(
            "SELECT EXISTS (SELECT FROM public.intake_model_results
             WHERE source = $1 AND model = $2 AND reasoning_effort = $3
               AND model_correct > rules_correct AND total >= $4)",
            &[
                &source.as_str(),
                &model,
                &effort,
                &(MIN_LABELLED_ITEMS as i64),
            ],
        )
        .await?
        .get(0))
}

pub(crate) async fn list_decisions(
    tx: &Transaction<'_>,
    agent: Option<&AgentId>,
    limit: i64,
) -> Result<Vec<IntakeDecision>, StoreError> {
    let limit = limit.clamp(1, 200);
    let rows = match agent {
        Some(agent) => {
            let agent_str = agent.as_str();
            let sql = format!(
                "SELECT {DECISION_COLS} FROM public.intake_decisions
                 WHERE agent = $1 ORDER BY created_at DESC, decision_id DESC LIMIT $2"
            );
            tx.query(&sql, &[&agent_str, &limit]).await?
        }
        None => {
            let sql = format!(
                "SELECT {DECISION_COLS} FROM public.intake_decisions
                 ORDER BY created_at DESC, decision_id DESC LIMIT $1"
            );
            tx.query(&sql, &[&limit]).await?
        }
    };
    Ok(rows.iter().map(decision_from_row).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_delivery_stored_before_the_owner_device_field_counts_as_from_no_owner_device() {
        let stored = serde_json::json!({
            "kind": "goal_delivery", "goal_agent": "beta", "conversation_id": Uuid::nil(), "speaker_kind": "owner",
            "owner_text": "Yes, run it", "quoted_payload": "",
        });
        let read: PendingCrossAgent = serde_json::from_value(stored).unwrap();
        let PendingCrossAgent::GoalDelivery { owner_device, .. } = read else {
            panic!("{read:?}");
        };
        assert!(!owner_device);
    }
}
