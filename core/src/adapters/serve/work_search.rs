use axum::{
    Json,
    body::Bytes,
    extract::{State, rejection::BytesRejection},
    response::IntoResponse,
};
use serde_json::{Value, json};
use tokio_postgres::Row;

use super::{AppState, Refusal, Res, json_field};
use crate::{artifacts, goals::run_result::RunResult, permissions::redact::stored};

/// Goals come from their own table: `goals.items` would work out the standing of each one, which a search does not show.
const CANDIDATES: &str = concat!(
    "WITH work(kind, title, context, target, at, result, goal) AS (
    SELECT CASE WHEN i.kind = 'todo' AND w.opened_by = 'agent' THEN 'card' ELSE i.kind END,
        i.title, concat_ws(E'\\n', i.line, g.direction, g.purpose, t.purpose, t.done_when,
            w.why, w.note, w.answer, parent.title, keeper.name),
        jsonb_build_object('id', i.item_id, 'agent', coalesce(i.doer, i.agent)), i.since, NULL::text,
        CASE WHEN i.kind = 'goal' THEN i.item_id END
    FROM (SELECT goal_id AS item_id, 'goal' AS kind, title, line, agent, NULL::text AS doer, changed_at AS since,
            NULL::uuid AS goal_id FROM goals.goals
        UNION ALL
        SELECT item_id, kind, title, line, agent, doer, since, goal_id FROM goals.items WHERE kind <> 'goal') i
    LEFT JOIN world.agent_list keeper ON keeper.id = coalesce(i.doer, i.agent)
    LEFT JOIN goals.todos w ON i.kind = 'todo' AND i.item_id = w.todo_id
    LEFT JOIN goals.goals g ON i.kind = 'goal' AND i.item_id = g.goal_id
    LEFT JOIN goals.tasks t ON i.kind = 'task' AND i.item_id = t.task_id
    LEFT JOIN goals.goals parent ON i.goal_id = parent.goal_id
    WHERE i.kind <> 'todo' OR w.shown_at IS NOT NULL
    UNION ALL
    SELECT 'run', r.line, concat_ws(E'\\n', r.pull_request, t.title, g.title),
        jsonb_build_object('run', r.run_id, 'task', t.task_id), r.state_at, r.result, g.goal_id
    FROM goals.runs r JOIN goals.tasks t USING (task_id) JOIN goals.goals g USING (goal_id)
    WHERE r.result IS NOT NULL OR r.pull_request IS NOT NULL OR nullif(r.line, '') IS NOT NULL
    UNION ALL
    SELECT 'file', a.name, concat_ws(E'\\n', g.title, t.title, '#' || r.attempt),
        jsonb_build_object('run', r.run_id, 'path', a.name), r.state_at, NULL, g.goal_id
    FROM goals.artifacts a JOIN goals.runs r USING (run_id)
    JOIN goals.tasks t USING (task_id) JOIN goals.goals g USING (goal_id)
    UNION ALL
    SELECT 'report', title, concat_ws(E'\\n', summary, body),
        jsonb_build_object('id', report_id, 'agent', agent), updated_at, NULL, NULL
    FROM goals.report_items WHERE version = newest
    UNION ALL
    SELECT 'idea', title, compiled_truth, jsonb_build_object('path', path), compiled_at, NULL, NULL
    FROM memory.pages WHERE $2 AND agent_id = '*' AND type = 'idea' AND path IS NOT NULL
)
SELECT kind, title, context, target, result FROM work
WHERE strpos(lower(concat_ws(E'\\n', title, context, result)), lower($1)) > 0 AND NOT ",
    crate::goals::carries_check!("work.goal"),
    " ORDER BY at DESC, kind, target"
);

fn hit<'a>(row: &'a Row, query: &str) -> Option<(u8, &'a str, Value)> {
    let kind: &str = row.get("kind");
    let mut target: Value = row.get("target");
    if let Some(path) = target["path"].as_str()
        && (!artifacts::valid(path) || stored(path) != path)
    {
        return None;
    }
    let context: &str = row.get("context");
    let title = if kind == "run" {
        RunResult::line(row.get("title"), row.get("result"))
            .or_else(|| context.lines().next().map(str::to_owned))?
    } else {
        row.get("title")
    };
    let title = stored(&title);
    let folded = title.to_lowercase();
    let rank = if folded == query {
        0
    } else if folded.starts_with(query) {
        1
    } else if folded.contains(query) {
        2
    } else if stored(context).to_lowercase().contains(query) {
        3
    } else {
        return None;
    };
    if kind == "file" {
        target["source"] = stored(context).replace('\n', " · ").into();
    }
    target["kind"] = kind.into();
    target["title"] = title.into();
    let group = if kind == "report" { "run" } else { kind };
    Some((rank, group, target))
}

pub(super) async fn search(State(app): AppState, body: Result<Bytes, BytesRejection>) -> Res {
    let query = json_field(body, "query")
        .filter(|q| !q.trim().is_empty() && !q.contains('\0') && q.chars().count() <= 256)
        .ok_or_else(|| Refusal::bad_request("invalid_search", "Enter 1 to 256 characters."))?;
    let query = query.trim().to_lowercase();
    let brain = app.services.forge.is_some();
    let rows = app
        .shared(async |tx| Ok(tx.query(CANDIDATES, &[&query, &brain]).await?))
        .await?;
    let mut ranked: Vec<_> = rows.iter().filter_map(|row| hit(row, &query)).collect();
    ranked.sort_by_key(|(rank, _, _)| *rank);
    let mut counts = std::collections::HashMap::new();
    let mut matches = Vec::new();
    for (_, group, hit) in ranked {
        let count = counts.entry(group).or_insert(0);
        if *count < 20 {
            *count += 1;
            matches.push(hit);
        }
    }
    Ok((
        [("cache-control", "no-store")],
        Json(json!({"matches": matches})),
    )
        .into_response())
}
