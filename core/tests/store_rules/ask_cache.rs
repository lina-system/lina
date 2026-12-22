//! RLS, grants, `public.model_calls` purpose check, and trigger cascade rules for `memory.ask_cache` (0363, lina#1944).

use tokio_postgres::error::SqlState;
use uuid::Uuid;

use crate::*;

#[tokio::test]
async fn ask_cache_is_isolated_by_agent_and_holder_and_app_cannot_mutate_entries() {
    let (db, o) = open_owner("ask_cache_rls").await;
    exec(
        &o,
        "INSERT INTO world.agents (agent_id, model) VALUES ('alpha', 'm'), ('beta', 'm')",
    )
    .await;
    let other_pid: i64 = one(
        &o,
        "INSERT INTO memory.people (name, owner) VALUES ('Guest', false) RETURNING person_id",
        &[],
    )
    .await;
    let other_holder = format!("roster:{other_pid}");

    let alpha = agent(&db, "alpha").await;
    let beta = agent(&db, "beta").await;
    let page_id: i64 = one(
        &o,
        "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth)
         VALUES ('shared-note', '*', 'concept', 'Shared note', 'Original truth.')
         RETURNING page_id",
        &[],
    )
    .await;

    let cache_a: i64 = one(
        &alpha,
        "INSERT INTO memory.ask_cache (question_key, about_key, holders_key, versions_hash, answer, citations)
         VALUES ('q1', '', 'owner', 'v1', 'Alpha answer', '[]'::jsonb)
         RETURNING cache_id",
        &[],
    )
    .await;
    run(
        &alpha,
        "INSERT INTO memory.ask_cache_deps (cache_id, kind, item_id) VALUES ($1, 'page', $2)",
        &[&cache_a, &page_id],
    )
    .await;

    // Beta cannot see Alpha's cache row or deps, or attach a dep to Alpha's cache_id; direct UPDATE/DELETE by lina_app is refused.
    check! {
        count_of(&alpha, "SELECT count(*) FROM memory.ask_cache", &[]).await => 1;
        count_of(&beta, "SELECT count(*) FROM memory.ask_cache", &[]).await => 0;
        count_of(&beta, "SELECT count(*) FROM memory.ask_cache_deps", &[]).await => 0;
        err_code(
            beta.execute(
                "INSERT INTO memory.ask_cache_deps (cache_id, kind, item_id) VALUES ($1, 'page', $2)",
                &[&cache_a, &(page_id + 1)],
            )
            .await,
        ) => SqlState::FOREIGN_KEY_VIOLATION;
    }
    refused! {
        &alpha, SqlState::INSUFFICIENT_PRIVILEGE =>
        "UPDATE memory.ask_cache SET answer = 'tampered'";
        "DELETE FROM memory.ask_cache";
    }

    // Second person on the same agent cannot see owner's cached row.
    exec(&alpha, "BEGIN").await;
    alpha
        .execute(
            "SELECT set_config('lina.holder', $1, true)",
            &[&other_holder],
        )
        .await
        .unwrap();
    check! { count_of(&alpha, "SELECT count(*) FROM memory.ask_cache", &[]).await => 0; }
    exec(&alpha, "COMMIT").await;

    // Beta updating a shared page invalidates Alpha's dependent cache row via SECURITY DEFINER trigger.
    let cache_b: i64 = one(
        &beta,
        "INSERT INTO memory.ask_cache (question_key, about_key, holders_key, versions_hash, answer, citations)
         VALUES ('q1', '', 'owner', 'v1', 'Beta answer', '[]'::jsonb)
         RETURNING cache_id",
        &[],
    )
    .await;
    run(
        &beta,
        "INSERT INTO memory.ask_cache_deps (cache_id, kind, item_id) VALUES ($1, 'page', $2)",
        &[&cache_b, &page_id],
    )
    .await;
    run(
        &o,
        "UPDATE memory.pages SET compiled_truth = 'Corrected truth.' WHERE page_id = $1",
        &[&page_id],
    )
    .await;
    check! {
        count_of(&o, "SELECT count(*) FROM memory.ask_cache", &[]).await => 0;
        count_of(&o, "SELECT count(*) FROM memory.ask_cache_deps", &[]).await => 0;
    }

    // public.model_calls accepts purpose = 'ask'.
    let conv_id = Uuid::new_v4();
    let turn_id = Uuid::new_v4();
    run(
        &o,
        "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
         VALUES ($1, 'alpha', 'app', 'x')",
        &[&conv_id],
    )
    .await;
    run(
        &o,
        "INSERT INTO talk.turns (turn_id, conversation_id, agent_id, state, model, reasoning_effort)
         VALUES ($1, $2, 'alpha', 'running', 'm', 'medium')",
        &[&turn_id, &conv_id],
    )
    .await;
    run(
        &alpha,
        "INSERT INTO public.model_calls (agent_id, purpose, turn_id, model, started_at, duration_ms, failed)
         VALUES ('alpha', 'ask', $1, 'm', now(), 10, false)",
        &[&turn_id],
    )
    .await;
    check! {
        count_of(&o, "SELECT count(*) FROM public.model_calls WHERE purpose = 'ask'", &[]).await => 1;
    }
}
