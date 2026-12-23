//! Holder isolation rules (migration 0347, lina#144): every memory table with agent_id carries holder with
//! restrictive RLS, second people and groups are isolated across direct reads and memory.search, unnamed
//! fallback toggles cleanly, writes cannot target another person or a group, and goals/todos/decisions stay
//! owner-only.

use tokio_postgres::Client;
use tokio_postgres::error::SqlState;
use uuid::Uuid;

use crate::*;

const VEC_1024_A: &str = "('[1' || repeat(',0', 1023) || ']')::vector";
const VEC_2048_A: &str =
    "(SELECT array_agg((n = 1)::int::real ORDER BY n)::vector FROM generate_series(1, 2048) AS n)";
const HALF_2048_A: &str = "(SELECT array_agg((n = 1)::int::real ORDER BY n)::halfvec(2048) FROM generate_series(1, 2048) AS n)";

async fn as_holder(c: &Client, holder: Option<&str>, default_owner: Option<&str>) {
    match holder {
        Some(h) => {
            c.execute("SELECT set_config('lina.holder', $1, true)", &[&h])
                .await
                .unwrap();
        }
        None => {
            c.execute("SELECT set_config('lina.holder', '', true)", &[])
                .await
                .unwrap();
        }
    }
    match default_owner {
        Some(d) => {
            c.execute(
                "SELECT set_config('lina.holder_default_owner', $1, true)",
                &[&d],
            )
            .await
            .unwrap();
        }
        None => {
            c.execute(
                "SELECT set_config('lina.holder_default_owner', '', true)",
                &[],
            )
            .await
            .unwrap();
        }
    }
}

struct Seed {
    other_holder: String,
    shared_group: String,
    private_group: String,
    owner_page_slug: String,
    owner_line_id: i64,
    owner_msg_id: i64,
    owner_summary_id: i64,
    other_page_slug: String,
    other_page_id: i64,
    other_line_id: i64,
    other_msg_id: i64,
    other_summary_id: i64,
    shared_group_page_slug: String,
    shared_group_line_id: i64,
    shared_group_summary_id: i64,
    private_group_page_slug: String,
    private_group_line_id: i64,
    private_group_summary_id: i64,
    goal_id: Uuid,
    todo_id: Uuid,
    decision_id: i64,
    channel_msg_id: i64,
}

async fn seed_world(o: &Client) -> Seed {
    exec(
        o,
        "INSERT INTO world.agents (agent_id, model) VALUES ('alpha', 'test-model'), ('beta', 'test-model')",
    )
    .await;
    let owner_pid: i64 = one(o, "SELECT person_id FROM memory.people WHERE owner", &[]).await;
    let other_pid: i64 = one(
        o,
        "INSERT INTO memory.people (name, owner) VALUES ('Second Person', false) RETURNING person_id",
        &[],
    )
    .await;
    let shared_gid: i64 = one(
        o,
        "INSERT INTO memory.groups (name) VALUES ('Shared Group') RETURNING group_id",
        &[],
    )
    .await;
    let private_gid: i64 = one(
        o,
        "INSERT INTO memory.groups (name) VALUES ('Owner Only Group') RETURNING group_id",
        &[],
    )
    .await;
    run(
        o,
        "INSERT INTO memory.group_members (group_id, person_id) VALUES ($1, $2), ($1, $3), ($4, $2)",
        &[&shared_gid, &owner_pid, &other_pid, &private_gid],
    )
    .await;

    let other_holder = format!("roster:{other_pid}");
    let shared_group = format!("group:{shared_gid}");
    let private_group = format!("group:{private_gid}");

    let seed_cell = async |holder: &str,
                           tag: &str,
                           word: &str,
                           person: Option<&str>,
                           ptype: &str| {
        let conv_id: Uuid = one(
            o,
            "INSERT INTO talk.conversations (conversation_id, agent_id, holder, kind, system_prompt)
             VALUES (gen_random_uuid(), 'alpha', $1, 'app', 'x') RETURNING conversation_id",
            &[&holder],
        )
        .await;
        let msg_id: i64 = one(
            o,
            "INSERT INTO talk.messages (uid, source, agent_id, holder, scope, role, speaker, grade, content, content_sha256, ts)
             VALUES ($1, 'agent', 'alpha', $2, 'agent', 'user', 'owner', 'owner', $3, 'x', now())
             RETURNING message_id",
            &[&format!("alpha:{tag}-msg"), &holder, &format!("{word} message")],
        )
        .await;
        let slug = format!("holder-{tag}");
        let page_id: i64 = one(
            o,
            "INSERT INTO memory.pages (slug, agent_id, holder, person, type, title, compiled_truth)
             VALUES ($1, '*', $2, $3, $4, $5, $6) RETURNING page_id",
            &[
                &slug,
                &holder,
                &person,
                &ptype,
                &format!("{word} page"),
                &format!("{word} compiled"),
            ],
        )
        .await;
        let line_id: i64 = one(
            o,
            "INSERT INTO memory.lines (agent_id, holder, page_slug, at, grade, text)
             VALUES ('*', $1, $2, current_date, 'owner', $3) RETURNING line_id",
            &[&holder, &slug, &format!("{word} line")],
        )
        .await;
        run(
            o,
            "INSERT INTO memory.line_sources (line_id, message_id, agent_id, holder)
             VALUES ($1, $2, '*', $3)",
            &[&line_id, &msg_id, &holder],
        )
        .await;
        let summary_id: i64 = one(
            o,
            "INSERT INTO memory.summaries (agent_id, holder, conversation_id, depth, from_turn, to_turn, text)
             VALUES ('alpha', $1, $2, 0, 1, 1, $3) RETURNING summary_id",
            &[&holder, &conv_id, &format!("{word} summary")],
        )
        .await;
        run(
            o,
            "INSERT INTO memory.summary_inputs (summary_id, ordinal, agent_id, holder, source_kind, source_id, revision)
             VALUES ($1, 0, 'alpha', $2, 'message', $3, $3 || ':1')",
            &[&summary_id, &holder, &msg_id.to_string()],
        )
        .await;
        let q1024 = format!(
            "INSERT INTO memory.embeddings (kind, item_id, agent_id, holder, model, dim, embedding)
             VALUES ('page', $1, '*', $2, 'm', 1024, {VEC_1024_A}),
                    ('line', $3, '*', $2, 'm', 1024, {VEC_1024_A}),
                    ('msg', $4, 'alpha', $2, 'm', 1024, {VEC_1024_A}),
                    ('sum', $5, 'alpha', $2, 'm', 1024, {VEC_1024_A})"
        );
        run(
            o,
            &q1024,
            &[&page_id, &holder, &line_id, &msg_id, &summary_id],
        )
        .await;
        let q2048 = format!(
            "INSERT INTO memory.embeddings_2048 (kind, item_id, agent_id, holder, model, embedding)
             VALUES ('page', $1, '*', $2, 'm', {HALF_2048_A}),
                    ('line', $3, '*', $2, 'm', {HALF_2048_A}),
                    ('msg', $4, 'alpha', $2, 'm', {HALF_2048_A}),
                    ('sum', $5, 'alpha', $2, 'm', {HALF_2048_A})"
        );
        run(
            o,
            &q2048,
            &[&page_id, &holder, &line_id, &msg_id, &summary_id],
        )
        .await;
        (slug, page_id, line_id, msg_id, summary_id)
    };

    let (owner_page_slug, _owner_page_id, owner_line_id, owner_msg_id, owner_summary_id) =
        seed_cell("owner", "own", "zephyrown", Some("owner"), "person").await;
    let (other_page_slug, other_page_id, other_line_id, other_msg_id, other_summary_id) =
        seed_cell(
            &other_holder,
            "other",
            "cobaltother",
            Some(other_holder.as_str()),
            "person",
        )
        .await;
    let (shared_group_page_slug, _, shared_group_line_id, _, shared_group_summary_id) =
        seed_cell(&shared_group, "sgrp", "jadegrp", None, "concept").await;
    let (private_group_page_slug, _, private_group_line_id, _, private_group_summary_id) =
        seed_cell(&private_group, "pgrp", "onyxpriv", None, "concept").await;

    let goal_conv: Uuid = one(
        o,
        "INSERT INTO talk.conversations (conversation_id, agent_id, holder, kind, system_prompt)
         VALUES (gen_random_uuid(), 'alpha', 'owner', 'goal', 'x') RETURNING conversation_id",
        &[],
    )
    .await;
    let goal_id: Uuid = one(
        o,
        "INSERT INTO goals.goals (goal_id, agent, conversation_id, title, direction, state)
         VALUES (gen_random_uuid(), 'alpha', $1, 'quasarwork goal', 'ship', 'open') RETURNING goal_id",
        &[&goal_conv],
    )
    .await;
    let todo_id: Uuid = one(
        o,
        "INSERT INTO goals.todos (todo_id, keeper, what, opened_by, state)
         VALUES (gen_random_uuid(), 'alpha', 'quasarwork todo', 'person', 'open') RETURNING todo_id",
        &[],
    )
    .await;
    let decision_id: i64 = one(
        o,
        "INSERT INTO goals.decisions (goal_id, agent, sentence, origin)
         VALUES ($1, 'alpha', 'quasarwork decision', 'person') RETURNING decision_id",
        &[&goal_id],
    )
    .await;

    let channel_msg_id: i64 = one(
        o,
        "WITH own AS (
             INSERT INTO memory.channel_accounts (channel, key, read_since)
             VALUES ('sms', 'me', now()) RETURNING account_id
         ), room AS (
             INSERT INTO memory.channel_rooms (account_id, key, name)
             SELECT account_id, 'r1', 'Inbox' FROM own RETURNING room_id, account_id
         )
         INSERT INTO memory.channel_messages (room_id, key, sender, ts, text, live)
         SELECT room_id, 'k1', account_id, now(), 'ownerchan secret', true FROM room
         RETURNING message_id",
        &[],
    )
    .await;

    Seed {
        other_holder,
        shared_group,
        private_group,
        owner_page_slug,
        owner_line_id,
        owner_msg_id,
        owner_summary_id,
        other_page_slug,
        other_page_id,
        other_line_id,
        other_msg_id,
        other_summary_id,
        shared_group_page_slug,
        shared_group_line_id,
        shared_group_summary_id,
        private_group_page_slug,
        private_group_line_id,
        private_group_summary_id,
        goal_id,
        todo_id,
        decision_id,
        channel_msg_id,
    }
}

#[tokio::test]
async fn every_memory_table_with_agent_id_carries_holder_and_restrictive_rls() {
    let (_db, o) = open_owner("holder_schema_guard").await;
    let missing_col = q1::<String>(
        &o,
        "SELECT c.relname::text
         FROM pg_class AS c
         JOIN pg_namespace AS n ON n.oid = c.relnamespace
         WHERE n.nspname = 'memory'
             AND c.relkind IN ('r', 'p')
             AND EXISTS (
                 SELECT 1 FROM pg_attribute AS a
                 WHERE a.attrelid = c.oid AND a.attname = 'agent_id' AND NOT a.attisdropped
             )
             AND NOT EXISTS (
                 SELECT 1 FROM pg_attribute AS a
                 WHERE a.attrelid = c.oid AND a.attname = 'holder' AND NOT a.attisdropped
             )
         ORDER BY c.relname",
        &[],
    )
    .await;
    assert!(
        missing_col.is_empty(),
        "memory tables with agent_id missing holder column: {missing_col:?}"
    );

    let missing_rls = q1::<String>(
        &o,
        "SELECT n.nspname || '.' || c.relname
         FROM pg_class AS c
         JOIN pg_namespace AS n ON n.oid = c.relnamespace
         WHERE (
             (n.nspname = 'memory' AND c.relkind IN ('r', 'p') AND EXISTS (
                 SELECT 1 FROM pg_attribute AS a
                 WHERE a.attrelid = c.oid AND a.attname = 'agent_id' AND NOT a.attisdropped
             ))
             OR (n.nspname = 'talk' AND c.relname IN ('conversations', 'messages'))
         )
         AND (
             NOT c.relrowsecurity
             OR NOT c.relforcerowsecurity
             OR (
                 SELECT count(*) FROM pg_policy AS p
                 WHERE p.polrelid = c.oid
                     AND NOT p.polpermissive
                     AND p.polname IN (
                         'lina_holder_select', 'lina_holder_insert',
                         'lina_holder_update', 'lina_holder_delete'
                     )
             ) <> 4
         )
         ORDER BY 1",
        &[],
    )
    .await;
    assert!(
        missing_rls.is_empty(),
        "tables missing forced restrictive holder RLS: {missing_rls:?}"
    );

    let missing_goals_rls = q1::<String>(
        &o,
        "SELECT n.nspname || '.' || c.relname
         FROM pg_class AS c
         JOIN pg_namespace AS n ON n.oid = c.relnamespace
         WHERE n.nspname = 'goals'
             AND c.relname IN ('goals', 'todos', 'decisions')
             AND (
                 NOT c.relrowsecurity
                 OR NOT c.relforcerowsecurity
                 OR (
                     SELECT count(*) FROM pg_policy AS p
                     WHERE p.polrelid = c.oid
                         AND NOT p.polpermissive
                         AND p.polname IN (
                             'lina_owner_holder_select', 'lina_owner_holder_insert',
                             'lina_owner_holder_update', 'lina_owner_holder_delete'
                         )
                 ) <> 4
             )
         ORDER BY 1",
        &[],
    )
    .await;
    assert!(
        missing_goals_rls.is_empty(),
        "goals tables missing owner-only restrictive RLS: {missing_goals_rls:?}"
    );
}

#[tokio::test]
async fn second_person_reads_own_and_member_group_only_and_nothing_of_owner_or_other_groups() {
    let (db, o) = open_owner("holder_second_person_reads").await;
    let s = seed_world(&o).await;
    let app = agent(&db, "alpha").await;

    exec(&app, "BEGIN").await;
    as_holder(&app, Some(&s.other_holder), None).await;

    // Direct reads see zero owner rows and zero non-member group rows, and see own + member group rows.
    check! {
        q1::<String>(&app, "SELECT slug FROM memory.pages ORDER BY slug", &[]).await
            => [s.other_page_slug.clone(), s.shared_group_page_slug.clone()];
        q1::<i64>(&app, "SELECT line_id FROM memory.lines ORDER BY line_id", &[]).await
            => [s.other_line_id, s.shared_group_line_id];
        q1::<i64>(&app, "SELECT summary_id FROM memory.summaries ORDER BY summary_id", &[]).await
            => [s.other_summary_id, s.shared_group_summary_id];
        count_of(&app, "SELECT count(*) FROM memory.embeddings WHERE holder IN ('owner', $1)", &[&s.private_group]).await => 0;
        count_of(&app, "SELECT count(*) FROM memory.embeddings_2048 WHERE holder IN ('owner', $1)", &[&s.private_group]).await => 0;
        count_of(&app, "SELECT count(*) FROM memory.embeddings WHERE holder IN ($1, $2)", &[&s.other_holder, &s.shared_group]).await => 8;
        count_of(&app, "SELECT count(*) FROM memory.embeddings_2048 WHERE holder IN ($1, $2)", &[&s.other_holder, &s.shared_group]).await => 8;
        count_of(&app, "SELECT count(*) FROM talk.messages WHERE holder IN ('owner', $1)", &[&s.private_group]).await => 0;
        count_of(&app, "SELECT count(*) FROM goals.goals", &[]).await => 0;
        count_of(&app, "SELECT count(*) FROM goals.todos", &[]).await => 0;
        count_of(&app, "SELECT count(*) FROM goals.decisions", &[]).await => 0;
        count_of(&app, "SELECT count(*) FROM memory.search_channels(ARRAY['ownerchan'], 'sms', NULL, 10)", &[]).await => 0;
        count_of(&app, "SELECT count(*) FROM memory.open_channel_message($1, 0, 100)", &[&s.channel_msg_id]).await => 0;
    }

    // memory.search (lexical + 1024 + 2048 vector legs) returns zero owner or non-member group hits, and returns member group hits.
    for term in ["zephyrown", "onyxpriv", "quasarwork"] {
        check! {
            q1::<String>(&app, "SELECT ref FROM memory.search(ARRAY[$1]::text[], NULL, NULL, 50)", &[&term]).await
                => Vec::<String>::new();
        }
    }
    let grp_hits = q1::<String>(
        &app,
        "SELECT ref FROM memory.search(ARRAY['jadegrp']::text[], NULL, NULL, 50)",
        &[],
    )
    .await;
    assert!(grp_hits.contains(&format!("page:{}", s.shared_group_page_slug)));
    assert!(grp_hits.contains(&format!("line:{}", s.shared_group_line_id)));
    assert!(grp_hits.contains(&format!("sum:{}", s.shared_group_summary_id)));

    for vec_expr in [VEC_1024_A, VEC_2048_A] {
        let holders_seen = q1::<String>(
            &app,
            &format!(
                "SELECT ref FROM memory.search(ARRAY['nothing']::text[], {vec_expr}, 'm', 50)"
            ),
            &[],
        )
        .await;
        assert!(
            holders_seen.iter().all(|r| !r.contains("own")
                && !r.contains("pgrp")
                && r != &format!("line:{}", s.owner_line_id)
                && r != &format!("line:{}", s.private_group_line_id)
                && r != &format!("sum:{}", s.owner_summary_id)
                && r != &format!("sum:{}", s.private_group_summary_id)),
            "leaked owner/non-member vector hit for {vec_expr}: {holders_seen:?}"
        );
        assert!(holders_seen.contains(&format!("page:{}", s.shared_group_page_slug)));
        assert!(holders_seen.contains(&format!("page:{}", s.other_page_slug)));
    }
    exec(&app, "COMMIT").await;
}

#[tokio::test]
async fn unnamed_person_default_off_reads_zero_rows_and_default_on_reads_owner_rows() {
    let (db, o) = open_owner("holder_unnamed_default").await;
    let s = seed_world(&o).await;
    let app = agent(&db, "alpha").await;

    // Default switched off for one transaction (agent named, no person named).
    exec(&app, "BEGIN").await;
    as_holder(&app, None, Some("off")).await;
    check! {
        count_of(&app, "SELECT count(*) FROM memory.pages", &[]).await => 0;
        count_of(&app, "SELECT count(*) FROM memory.lines", &[]).await => 0;
        count_of(&app, "SELECT count(*) FROM memory.summaries", &[]).await => 0;
        count_of(&app, "SELECT count(*) FROM memory.embeddings", &[]).await => 0;
        count_of(&app, "SELECT count(*) FROM memory.embeddings_2048", &[]).await => 0;
        count_of(&app, "SELECT count(*) FROM talk.messages", &[]).await => 0;
        count_of(&app, "SELECT count(*) FROM goals.goals", &[]).await => 0;
        count_of(&app, "SELECT count(*) FROM goals.todos", &[]).await => 0;
        count_of(&app, "SELECT count(*) FROM goals.decisions", &[]).await => 0;
        count_of(&app, "SELECT count(*) FROM memory.search(ARRAY['zephyrown']::text[], NULL, NULL, 50)", &[]).await => 0;
        count_of(&app, "SELECT count(*) FROM memory.search(ARRAY['quasarwork']::text[], NULL, NULL, 50)", &[]).await => 0;
        count_of(&app, &format!("SELECT count(*) FROM memory.search(ARRAY['nothing']::text[], {VEC_2048_A}, 'm', 50)"), &[]).await => 0;
    }
    exec(&app, "COMMIT").await;

    // Default back on in the next transaction (agent named, no person named).
    exec(&app, "BEGIN").await;
    as_holder(&app, None, Some("on")).await;
    let pages = q1::<String>(&app, "SELECT slug FROM memory.pages ORDER BY slug", &[]).await;
    assert!(pages.contains(&s.owner_page_slug));
    assert!(pages.contains(&s.shared_group_page_slug));
    assert!(pages.contains(&s.private_group_page_slug));
    assert!(!pages.contains(&s.other_page_slug));
    let found = q1::<String>(
        &app,
        "SELECT ref FROM memory.search(ARRAY['zephyrown']::text[], NULL, NULL, 50)",
        &[],
    )
    .await;
    assert!(found.contains(&format!("page:{}", s.owner_page_slug)));
    assert!(found.contains(&format!("line:{}", s.owner_line_id)));
    assert!(found.contains(&format!("sum:{}", s.owner_summary_id)));
    check! {
        count_of(&app, "SELECT count(*) FROM goals.goals WHERE goal_id = $1", &[&s.goal_id]).await => 1;
        count_of(&app, "SELECT count(*) FROM goals.todos WHERE todo_id = $1", &[&s.todo_id]).await => 1;
        count_of(&app, "SELECT count(*) FROM goals.decisions WHERE decision_id = $1", &[&s.decision_id]).await => 1;
    }
    exec(&app, "COMMIT").await;
}

#[tokio::test]
async fn lina_app_cannot_write_another_person_or_group_and_writers_take_no_holder() {
    let (db, o) = open_owner("holder_write_refusal").await;
    let s = seed_world(&o).await;
    let app = agent(&db, "alpha").await;

    // Page and line writer functions take no holder parameter.
    let holder_params = q1::<String>(
        &o,
        "SELECT p.oid::regprocedure::text
         FROM pg_proc AS p
         JOIN pg_namespace AS n ON n.oid = p.pronamespace
         WHERE n.nspname = 'memory'
             AND p.proname IN (
                 'page_for', 'page_of', 'write_line', 'add_line',
                 'add_channel_line', 'add_channel_line_sources', 'remember_line'
             )
             AND 'holder' = ANY (coalesce(p.proargnames, '{}'::text[]))",
        &[],
    )
    .await;
    assert!(
        holder_params.is_empty(),
        "writer takes holder: {holder_params:?}"
    );

    // Direct writes by lina_app into another person or into a group (even a member group) are refused.
    for target in [&s.other_holder, &s.shared_group, &s.private_group] {
        errs! {
            app.execute(
                "INSERT INTO memory.chunks (source, agent_id, holder, message_ids, text)
                 VALUES ('agent', 'alpha', $1, '{}', 'forged')",
                &[target],
            ).await => SqlState::INSUFFICIENT_PRIVILEGE;
            app.execute(
                "INSERT INTO talk.messages (uid, source, agent_id, holder, scope, role, content, content_sha256)
                 VALUES ($1, 'agent', 'alpha', $2, 'agent', 'user', 'forged', 'x')",
                &[&format!("alpha:forged-{target}"), target],
            ).await => SqlState::INSUFFICIENT_PRIVILEGE;
            app.execute(
                "INSERT INTO memory.embeddings_2048 (kind, item_id, agent_id, holder, model, embedding)
                 VALUES ('msg', 99999, 'alpha', $1, 'm', (SELECT array_agg((n = 1)::int::real ORDER BY n)::halfvec(2048) FROM generate_series(1, 2048) AS n))",
                &[target],
            ).await => SqlState::INSUFFICIENT_PRIVILEGE;
        }
    }
    // Direct writes to memory.pages and memory.lines are refused by privileges too.
    refused! { &app, SqlState::INSUFFICIENT_PRIVILEGE =>
        "INSERT INTO memory.pages (slug, agent_id, holder, type, title, compiled_truth) VALUES ('bad', '*', 'roster:2', 'concept', 'bad', '')";
        "INSERT INTO memory.lines (agent_id, holder, page_slug, at, grade, text) VALUES ('*', 'group:1', 'holder-own', current_date, 'agent', 'bad')";
    }

    // SECURITY DEFINER writers refuse targeting another person's or group's rows.
    errs! {
        app.execute(
            "SELECT memory.add_line($1, NULL, current_date, 'injected', ARRAY[$2::bigint])",
            &[&s.other_page_slug, &s.owner_msg_id],
        ).await => SqlState::INSUFFICIENT_PRIVILEGE;
        app.execute(
            "SELECT memory.add_line($1, NULL, current_date, 'injected', ARRAY[$2::bigint])",
            &[&s.shared_group_page_slug, &s.owner_msg_id],
        ).await => SqlState::INSUFFICIENT_PRIVILEGE;
        app.execute(
            "SELECT memory.add_line($1, NULL, current_date, 'stolen source', ARRAY[$2::bigint])",
            &[&s.owner_page_slug, &s.other_msg_id],
        ).await => SqlState::INSUFFICIENT_PRIVILEGE;
        app.execute(
            "SELECT memory.set_compiled($1, 'tampered')",
            &[&s.shared_group_page_slug],
        ).await => SqlState::INSUFFICIENT_PRIVILEGE;
        app.execute(
            "SELECT memory.use_line($1)",
            &[&s.shared_group_line_id],
        ).await => SqlState::INSUFFICIENT_PRIVILEGE;
        app.execute(
            "SELECT memory.put_vector('page', $1, 'm', (SELECT array_agg((n = 1)::int::real ORDER BY n)::vector FROM generate_series(1, 1024) AS n), md5('cobaltother page cobaltother compiled'))",
            &[&s.other_page_id],
        ).await => SqlState::INSUFFICIENT_PRIVILEGE;
    }

    // Non-owner cannot write standing rules, Brain index, or channel lines.
    for stmt in [
        "SELECT memory.index('deadbeef', '[]'::jsonb)".to_owned(),
        "SELECT memory.record_standing_rule(gen_random_uuid(), 'alpha:other-msg', 'conduct', 'agent', 'agent:alpha', NULL, 'no', 'active')".to_owned(),
        format!(
            "SELECT memory.add_channel_line('{}', NULL, current_date, 'bad', {})",
            s.other_page_slug, s.channel_msg_id
        ),
        format!(
            "SELECT memory.put_vector('msg', {}, 'm', (SELECT array_agg((n = 1)::int::real ORDER BY n)::vector FROM generate_series(1, 1024) AS n), md5('zephyrown message'))",
            s.owner_msg_id
        ),
    ] {
        exec(&app, "BEGIN").await;
        as_holder(&app, Some(&s.other_holder), None).await;
        errs! {
            app.execute(&stmt, &[]).await => SqlState::INSUFFICIENT_PRIVILEGE;
        }
        exec(&app, "ROLLBACK").await;
    }
    exec(&app, "BEGIN").await;
    as_holder(&app, Some(&s.other_holder), None).await;
    assert_eq!(
        app.execute(
            "UPDATE goals.goals SET title = 'hijacked' WHERE goal_id = $1",
            &[&s.goal_id],
        )
        .await
        .unwrap(),
        0
    );
    exec(&app, "COMMIT").await;
}

#[tokio::test]
async fn two_people_create_and_remember_same_subject_independently() {
    let (db, o) = open_owner("holder_same_subject_pages").await;
    let s = seed_world(&o).await;
    let app = agent(&db, "alpha").await;

    let remember_pair = async |holder: &str, msg_id: i64, fact: &str| {
        exec(&app, "BEGIN").await;
        as_holder(&app, Some(holder), None).await;
        let person_shared: String =
            one(&app, "SELECT memory.page_of('person:pat', false)", &[]).await;
        let person_private: String =
            one(&app, "SELECT memory.page_of('person:pat', true)", &[]).await;
        let agent_shared: String =
            one(&app, "SELECT memory.page_of('agent:beta', false)", &[]).await;
        let org_shared: String = one(
            &app,
            "SELECT memory.page_for('organization', 'Acme', ARRAY['krx:005930'], false, true)",
            &[],
        )
        .await;
        for slug in [&person_shared, &person_private, &agent_shared, &org_shared] {
            let outcome: String = one(
                &app,
                "SELECT outcome FROM memory.remember_line($1, current_date, $2, $3, NULL, NULL)",
                &[slug, &format!("{fact} on {slug}"), &msg_id],
            )
            .await;
            assert_eq!(outcome, "added", "{holder} {slug}");
        }
        exec(&app, "COMMIT").await;
        (person_shared, person_private, agent_shared, org_shared)
    };

    let own = remember_pair("owner", s.owner_msg_id, "owner fact").await;
    let other = remember_pair(&s.other_holder, s.other_msg_id, "other fact").await;

    assert_eq!(own.0, "person:pat");
    assert_eq!(own.1, "person:pat@alpha");
    assert_eq!(own.2, "agent:beta");
    assert_eq!(own.3, "organization:Acme (krx:005930)");
    assert_eq!(other.0, format!("person:pat~{}", s.other_holder));
    assert_eq!(other.1, format!("person:pat@alpha~{}", s.other_holder));
    assert_eq!(other.2, format!("agent:beta~{}", s.other_holder));
    assert_eq!(
        other.3,
        format!("organization:Acme (krx:005930)~{}", s.other_holder)
    );

    exec(&app, "BEGIN").await;
    as_holder(&app, Some(&s.other_holder), None).await;
    let seen_by_other = q1::<String>(
        &app,
        "SELECT text FROM memory.lines WHERE page_slug = ANY($1) ORDER BY text",
        &[&vec![
            own.0.clone(),
            own.1.clone(),
            own.2.clone(),
            own.3.clone(),
            other.0.clone(),
            other.1.clone(),
            other.2.clone(),
            other.3.clone(),
        ]],
    )
    .await;
    assert_eq!(seen_by_other.len(), 4);
    assert!(seen_by_other.iter().all(|t| t.starts_with("other fact")));
    exec(&app, "COMMIT").await;

    exec(&app, "BEGIN").await;
    as_holder(&app, Some("owner"), None).await;
    let seen_by_owner = q1::<String>(
        &app,
        "SELECT text FROM memory.lines WHERE page_slug = ANY($1) ORDER BY text",
        &[&vec![
            own.0, own.1, own.2, own.3, other.0, other.1, other.2, other.3,
        ]],
    )
    .await;
    assert_eq!(seen_by_owner.len(), 4);
    assert!(seen_by_owner.iter().all(|t| t.starts_with("owner fact")));
    exec(&app, "COMMIT").await;
}

#[tokio::test]
async fn roster_briefing_and_consolidation_use_active_person_and_skip_group_pages() {
    use lina_core::memory::{Consolidate, Person, Promote, Refiner, Summary, briefing};
    use lina_core::store::{AgentId, Store};

    let (db, o) = open_owner("holder_briefing_consolidate").await;
    let s = seed_world(&o).await;

    // Give other_holder a personal shared page created via memory.page_of('person:owner', false)
    // and ensure a member group's stale/live/marked pages never break or suppress consolidation.
    let app = agent(&db, "alpha").await;
    exec(&app, "BEGIN").await;
    as_holder(&app, Some(&s.other_holder), None).await;
    let roster_shared_slug: String =
        one(&app, "SELECT memory.page_of('person:owner', false)", &[]).await;
    assert_eq!(
        roster_shared_slug,
        format!("person:owner~{}", s.other_holder)
    );
    let outcome: String = one(
        &app,
        "SELECT outcome FROM memory.remember_line($1, current_date, 'other roster shared fact', $2, NULL, NULL)",
        &[&roster_shared_slug, &s.other_msg_id],
    )
    .await;
    assert_eq!(outcome, "added");
    exec(&app, "COMMIT").await;

    run(
        &o,
        "INSERT INTO memory.pages (slug, agent_id, holder, type, title, compiled_truth)
         VALUES ('group-stale', '*', $1, 'concept', 'Group Stale', 'group stale compiled')",
        &[&s.shared_group],
    )
    .await;
    run(
        &o,
        "INSERT INTO memory.pages (slug, agent_id, holder, path, person, marked_person, type, title, compiled_truth, content_sha256, compiled_at)
         VALUES ('people/group-marked', '*', $1, 'people/group-marked.md', NULL, 'owner', 'person', 'groupmarked', 'group marked compiled', 'x', now())",
        &[&s.shared_group],
    )
    .await;
    run(
        &o,
        "INSERT INTO memory.lines (agent_id, holder, page_slug, at, grade, text)
         VALUES ('*', $1, 'group-stale', current_date, 'external', 'group unconfirmed external one'),
                ('*', $1, 'group-stale', current_date, 'external', 'group unconfirmed external two')",
        &[&s.shared_group],
    )
    .await;
    // Give shared_group a completed conversation with an owner message and 4 contiguous summaries
    // so Summary::NIGHT and Person must skip read-only group conversations instead of looping.
    let group_conv: Uuid = one(
        &o,
        "SELECT conversation_id FROM talk.conversations WHERE agent_id = 'alpha' AND holder = $1 AND kind = 'app'",
        &[&s.shared_group],
    )
    .await;
    for i in 1..=5_i64 {
        let row = o
            .query_one(
                "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort, ended_at)
                 VALUES (gen_random_uuid(), 'alpha', $1, 'complete', 'test-model', 'medium', now() - interval '2 hours')
                 RETURNING turn_id, seq",
                &[&group_conv],
            )
            .await
            .unwrap();
        let tid: Uuid = row.get(0);
        let seq: i64 = row.get(1);
        run(
            &o,
            "INSERT INTO talk.messages (uid, source, agent_id, holder, conversation_id, session_id, turn_id, scope, role, speaker, grade, content, content_sha256, ts)
             VALUES ($1, 'agent', 'alpha', $2, $3::text, $3::text, $4, 'agent', 'user', 'owner', 'owner', $5, 'x', now() - interval '2 hours')",
            &[
                &format!("alpha:grp-turn-{i}"),
                &s.shared_group,
                &group_conv.to_string(),
                &tid,
                &format!("group conversation message {i} with enough text for person refinement"),
            ],
        )
        .await;
        if (2..=4).contains(&i) {
            run(
                &o,
                "INSERT INTO memory.summaries (agent_id, holder, conversation_id, depth, from_turn, to_turn, text)
                 VALUES ('alpha', $1, $2, 0, $3, $3, $4)",
                &[&s.shared_group, &group_conv, &seq, &format!("group summary {i}")],
            )
            .await;
        }
    }

    let store = Store::connect(&db.app_dsn(), 1).await.unwrap();
    let alpha = AgentId::new("alpha");
    let (joined, next_ok, promote_none, summary_none, person_none) = store
        .scoped(&alpha, async |tx| {
            tx.execute(
                "SELECT set_config('lina.holder', $1, true)",
                &[&s.other_holder],
            )
            .await?;
            let timezone = lina_core::world::read::timezone(tx, &alpha).await?;
            let rendered = briefing::render(tx, &alpha, timezone.as_deref()).await?;
            let joined = rendered.sections().join("\n\n");
            let next = Consolidate::default().next(tx).await?;
            let promote = Promote::default().next(tx).await?;
            let summary = Summary::NIGHT.next(tx).await?;
            let person = Person::nightly(lina_core::world::read::served)
                .next(tx)
                .await?;
            Ok((
                joined,
                next.is_some(),
                promote.is_none(),
                summary.is_none(),
                person.is_none(),
            ))
        })
        .await
        .unwrap();

    assert!(
        joined.contains("other roster shared fact"),
        "roster briefing missed active holder shared page: {joined}"
    );
    assert!(
        !joined.contains("group marked compiled"),
        "roster briefing leaked member group marked page: {joined}"
    );
    assert!(
        next_ok,
        "consolidation skipped or was suppressed for active holder's own page"
    );
    assert!(
        promote_none,
        "promote selected read-only group external line"
    );
    assert!(
        summary_none,
        "summary selected read-only group conversation"
    );
    assert!(
        person_none,
        "person refiner selected read-only group conversation"
    );
    let group_compiled: String = one(
        &o,
        "SELECT compiled_truth FROM memory.pages WHERE slug = 'group-stale'",
        &[],
    )
    .await;
    assert_eq!(group_compiled, "group stale compiled");
}

#[tokio::test]
async fn two_people_and_a_group_open_same_notebook_idea_independently() {
    let (db, o) = open_owner("holder_notebook_idea").await;
    let s = seed_world(&o).await;
    let app = agent(&db, "alpha").await;

    let open = async |holder: &str| {
        exec(&app, "BEGIN").await;
        as_holder(&app, Some(holder), None).await;
        let id: Uuid = one(
            &app,
            "INSERT INTO memory.notebook (agent_id, idea, expected)
             VALUES (public.lina_current_agent(), 'Same Idea', 'expected')
             ON CONFLICT DO NOTHING RETURNING id",
            &[],
        )
        .await;
        exec(&app, "COMMIT").await;
        id
    };
    let group_id: Uuid = one(
        &o,
        "INSERT INTO memory.notebook (agent_id, holder, idea, expected)
         VALUES ('alpha', $1, 'Same Idea', 'group expected') RETURNING id",
        &[&s.shared_group],
    )
    .await;
    let owner_id = open("owner").await;
    let other_id = open(&s.other_holder).await;
    assert_ne!(owner_id, other_id);
    assert_ne!(other_id, group_id);

    exec(&app, "BEGIN").await;
    as_holder(&app, Some(&s.other_holder), None).await;
    let dup = app
        .query_opt(
            "INSERT INTO memory.notebook (agent_id, idea, expected)
             VALUES (public.lina_current_agent(), 'same idea', 'other')
             ON CONFLICT DO NOTHING RETURNING id",
            &[],
        )
        .await
        .unwrap();
    assert!(dup.is_none());
    let existing: Uuid = one(
        &app,
        "SELECT id FROM memory.notebook WHERE memory.fold(idea) = memory.fold('same idea') AND holder = public.lina_current_person()",
        &[],
    )
    .await;
    assert_eq!(existing, other_id);
    exec(&app, "COMMIT").await;
}
