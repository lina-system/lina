//! PostgreSQL persistence for intake decisions, outside goal grounds, thread links, ideas, and slot placement (lina#58).

use tokio_postgres::Row;
use uuid::Uuid;

use super::rules::{
    AcceptMode, ExplicitTarget, GroundStrength, Route, Source, SpeakerKind, WorkSize,
};
use super::{GoalGrounds, IntakeDecision};
use crate::events;
use crate::store::{AgentId, StoreError, Transaction};

const DECISION_COLS: &str =
    "decision_id, request_key, agent_id, source, speaker_kind, sender, source_id,
    thread_key, route, decided_by, target_kind, target_id, linked_goal_id, assigned_agent,
    work_kind, work_size, work_kit, placement, accept_mode, would_route, reason, timeline_line,
    floor(extract(epoch FROM created_at))::bigint";

pub(crate) struct NewDecision<'a> {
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

pub(crate) async fn find_by_request_key(
    tx: &Transaction<'_>,
    request_key: &str,
) -> Result<Option<IntakeDecision>, StoreError> {
    let sql = format!("SELECT {DECISION_COLS} FROM public.intake_decisions WHERE request_key = $1");
    Ok(tx
        .query_opt(&sql, &[&request_key])
        .await?
        .as_ref()
        .map(decision_from_row))
}

pub(crate) async fn insert_decision(
    tx: &Transaction<'_>,
    new: &NewDecision<'_>,
) -> Result<(IntakeDecision, bool), StoreError> {
    let sql = format!(
        "INSERT INTO public.intake_decisions (
            request_key, agent_id, source, speaker_kind, sender, source_id, thread_key,
            route, decided_by, target_kind, target_id, linked_goal_id, assigned_agent,
            work_kind, work_size, work_kit, placement, accept_mode, would_route, reason, timeline_line
         ) VALUES (
            $1, $2, $3, $4, $5, $6, $7,
            $8, $9, $10, $11, $12, $13,
            $14, $15, $16, $17, $18, $19, $20, $21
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
            ],
        )
        .await?
    {
        let decision = decision_from_row(&row);
        append_event(tx, decision.decision_id).await?;
        return Ok((decision, false));
    }
    let mut existing = find_by_request_key(tx, new.request_key)
        .await?
        .expect("conflict on request_key must leave an existing row");
    existing.deduplicated = true;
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
        "INSERT INTO public.intake_thread_links (thread_key, goal_id, agent_id)
         VALUES ($1, $2, $3)
         ON CONFLICT (thread_key) DO UPDATE
           SET goal_id = EXCLUDED.goal_id, agent_id = EXCLUDED.agent_id",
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
            "INSERT INTO public.intake_ideas (agent_id, kind, title, body, source, request_key)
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

pub(crate) async fn resolve_reply_target(
    tx: &Transaction<'_>,
    reply_to: Uuid,
) -> Result<Option<(Uuid, &'static str)>, StoreError> {
    if let Some(row) = tx
        .query_opt(
            "SELECT coalesce(goal_id, todo_id) FROM goals.todos WHERE todo_id = $1",
            &[&reply_to],
        )
        .await?
    {
        return Ok(Some((row.get(0), "todo")));
    }
    if let Some(row) = tx
        .query_opt(
            "SELECT coalesce(item_id, notice_id) FROM talk.notices WHERE notice_id = $1",
            &[&reply_to],
        )
        .await?
    {
        return Ok(Some((row.get(0), "notice")));
    }
    if let Some(row) = tx
        .query_opt(
            "SELECT item_id FROM public.outgoing WHERE id = $1",
            &[&reply_to],
        )
        .await?
    {
        let item_id: Option<String> = row.get(0);
        let target = item_id
            .as_deref()
            .and_then(|s| Uuid::parse_str(s).ok())
            .unwrap_or(reply_to);
        return Ok(Some((target, "notice")));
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
            let on_accounts: bool = tx
                .query_one(
                    "SELECT EXISTS (
                        SELECT 1 FROM memory.channel_accounts
                        WHERE account_id = $1 OR display_name = $1
                    )",
                    &[&sender],
                )
                .await?
                .get(0);
            Ok(on_accounts)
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

/// Choose the smallest free container slot matching `size`, or fall back to the all-device node queue.
pub(crate) async fn choose_placement(
    tx: &Transaction<'_>,
    size: WorkSize,
) -> Result<String, StoreError> {
    let need = i64::from(size.min_slots());
    let row = tx
        .query_opt(
            "SELECT m.name,
                    greatest(coalesce((m.facts->>'slots')::bigint, 1) - (
                        SELECT count(*) FROM goals.runs r
                        WHERE r.node_id = m.node_id AND r.state IN ('queued', 'running')
                    ), 0) AS free_slots
             FROM public.nodes m
             WHERE m.removed_at IS NULL
               AND m.token_sha256 IS NOT NULL
               AND m.seen_at IS NOT NULL
               AND m.seen_at > now() - interval '5 minutes'
             ORDER BY free_slots ASC, m.name ASC",
            &[],
        )
        .await?;
    if let Some(row) = row {
        let name: String = row.get(0);
        let free: i64 = row.get(1);
        if free >= need {
            return Ok(format!("slot:{name}"));
        }
    }
    // Check if any online node has enough free slots (querying smallest free >= need).
    let fit = tx
        .query_opt(
            "SELECT m.name
             FROM public.nodes m
             WHERE m.removed_at IS NULL
               AND m.token_sha256 IS NOT NULL
               AND m.seen_at IS NOT NULL
               AND m.seen_at > now() - interval '5 minutes'
               AND greatest(coalesce((m.facts->>'slots')::bigint, 1) - (
                   SELECT count(*) FROM goals.runs r
                   WHERE r.node_id = m.node_id AND r.state IN ('queued', 'running')
               ), 0) >= $1
             ORDER BY greatest(coalesce((m.facts->>'slots')::bigint, 1) - (
                   SELECT count(*) FROM goals.runs r
                   WHERE r.node_id = m.node_id AND r.state IN ('queued', 'running')
               ), 0) ASC, m.name ASC
             LIMIT 1",
            &[&need],
        )
        .await?;
    if let Some(row) = fit {
        let name: String = row.get(0);
        return Ok(format!("slot:{name}"));
    }
    Ok("queue:all_devices".to_owned())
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
                 WHERE agent_id = $1 ORDER BY created_at DESC, decision_id DESC LIMIT $2"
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
