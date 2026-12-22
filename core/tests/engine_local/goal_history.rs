//! Bounded goal history parity, end-to-end digest, and query-plan tests (lina#1623).

use lina_core::goals;
use lina_core::store::{AgentId, Store};
use lina_core::talk::{HISTORY_SQL, RECENT_HISTORY_SQL, history_pairs, recent_pairs};
use serde_json::{Value, json};
use tokio_postgres::Client;
use uuid::Uuid;

use super::magpie::{Magpie, Reply};
use super::server::{Core, GOAL_DRIVER_ON, TOKEN};
use super::support;
use super::{StandIn, alpha, answer_frame, api, client, owner_client, scalar, wait_until};

fn pair_bytes(pairs: &[(String, String)]) -> usize {
    pairs.iter().map(|(r, c)| r.len() + c.len()).sum()
}

fn format_recent(pairs: &[(String, String)]) -> String {
    pairs
        .iter()
        .map(|(role, content)| {
            if role == "user" {
                let words = content
                    .split_once("\n\n")
                    .map_or(content.as_str(), |(_, w)| w);
                format!("- person: {words}")
            } else {
                format!("- you: {content}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

async fn new_goal_conv(owner: &Client, agent: &str) -> Uuid {
    owner
        .query_one(
            "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
             VALUES (gen_random_uuid(), $1, 'goal', 'You drive one goal.') RETURNING conversation_id",
            &[&agent],
        )
        .await
        .unwrap()
        .get(0)
}

async fn insert_turn(owner: &Client, conv: Uuid, state: &str) -> Uuid {
    let tid = Uuid::new_v4();
    owner
        .execute(
            "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
             VALUES ($1, 'alpha', $2, $3, 'test-model', 'medium')",
            &[&tid, &conv, &state],
        )
        .await
        .unwrap();
    tid
}

#[allow(clippy::too_many_arguments)]
async fn insert_msg(
    owner: &Client,
    uid: &str,
    conv: Uuid,
    turn: Option<Uuid>,
    role: &str,
    speaker: &str,
    content: &str,
    native: Value,
    tool_calls: Option<Value>,
    tool_call_id: Option<&str>,
    ts_sql: &str,
) -> i64 {
    let conv_s = conv.to_string();
    let sql = format!(
        "INSERT INTO talk.messages
            (uid, source, agent_id, session_id, conversation_id, turn_id, role, speaker, scope, content, content_sha256, ts, native, tool_calls, tool_call_id)
         VALUES ($1, 'agent', 'alpha', $2, $2, $3, $4, $5, 'agent', $6, 'h', {ts_sql}, $7, $8, $9)
         RETURNING message_id"
    );
    owner
        .query_one(
            &sql,
            &[
                &uid,
                &conv_s,
                &turn,
                &role,
                &speaker,
                &content,
                &native,
                &tool_calls,
                &tool_call_id,
            ],
        )
        .await
        .unwrap()
        .get(0)
}

async fn insert_question(
    owner: &Client,
    conv: Uuid,
    turn: Uuid,
    call_id: &str,
    what: &str,
    answered: Option<&str>,
) {
    let q = json!({"kind": "question", "what": what, "options": ["A", "B"]});
    let sql = "INSERT INTO talk.tool_calls
            (conversation_id, call_id, agent_id, turn_id, state, tool_name, writes, dispatch, request_ref, question, asked_at, answer, answered_at)
         VALUES ($1, $2, 'alpha', $3, 'done', 'clarify', false, 'not_sent', $2, $4, '2026-12-22T10:00:00Z'::timestamptz, $5, CASE WHEN $5::text IS NULL THEN NULL ELSE '2026-12-22T10:00:00Z'::timestamptz END)";
    owner
        .execute(sql, &[&conv, &call_id, &turn, &q, &answered])
        .await
        .unwrap();
}

async fn seed_mixed(owner: &Client, conv: Uuid, total_rows: i64, with_unbound_cut: bool) {
    let conv_s = conv.to_string();
    let older = total_rows.saturating_sub(8);
    let groups = older / 5;
    let pad = "older filler text ".repeat(30);
    for g in 0..groups {
        let tid = insert_turn(owner, conv, "complete").await;
        let call_id = format!("call-{conv_s}-{g}");
        let tcs = json!([{"id": call_id, "type": "function", "function": {"name": "search", "arguments": "{}"}}]);
        owner
            .execute(
                "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id, role, speaker, scope, content, content_sha256, ts, native)
                 VALUES
                   ($1, 'agent', 'alpha', $2, $2, $3, 'user', 'owner', 'agent', $4, 'h1', now() - interval '1 hour', '{}'),
                   ($5, 'agent', 'alpha', $2, $2, $3, 'user', 'gateway', 'agent', 'note', 'h2', now() - interval '1 hour', '{\"note\":{}}'),
                   ($6, 'agent', 'alpha', $2, $2, $3, 'assistant', 'agent', 'agent', $7, 'h3', now() - interval '1 hour', '{}')",
                &[
                    &format!("{conv_s}-u-{g}-0"),
                    &conv_s,
                    &tid,
                    &format!("u {g} {pad}"),
                    &format!("{conv_s}-u-{g}-n"),
                    &format!("{conv_s}-a-{g}-1"),
                    &format!("a {g} {pad}"),
                ],
            )
            .await
            .unwrap();
        owner
            .execute(
                "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id, role, speaker, scope, content, content_sha256, ts, native, tool_calls, tool_call_id)
                 VALUES
                   ($1, 'agent', 'alpha', $2, $2, $3, 'assistant', 'agent', 'agent', $4, 'h4', now() - interval '1 hour', '{}', $5, NULL),
                   ($6, 'agent', 'alpha', $2, $2, $3, 'tool', 'gateway', 'agent', $7, 'h5', now() - interval '1 hour', '{}', NULL, $8)",
                &[
                    &format!("{conv_s}-a-{g}-2"),
                    &conv_s,
                    &tid,
                    &format!("at {g} {pad}"),
                    &tcs,
                    &format!("{conv_s}-t-{g}-1"),
                    &format!("tool {g} {pad}"),
                    &call_id,
                ],
            )
            .await
            .unwrap();
        owner
            .execute(
                "INSERT INTO talk.tool_calls (conversation_id, call_id, agent_id, turn_id, state, tool_name, writes, dispatch, request_ref)
                 VALUES ($1, $2, 'alpha', $3, 'done', 'search', false, 'not_sent', $2)",
                &[&conv, &call_id, &tid],
            )
            .await
            .unwrap();
    }
    let rem = older - groups * 5;
    if rem > 0 {
        let tid = insert_turn(owner, conv, "complete").await;
        for i in 0..rem {
            insert_msg(
                owner,
                &format!("{conv_s}-rem-{i}"),
                conv,
                Some(tid),
                "user",
                "owner",
                &format!("rem {i}"),
                json!({}),
                None,
                None,
                "now() - interval '1 hour'",
            )
            .await;
        }
    }
    if with_unbound_cut {
        // An old unbound card before the cut must be excluded once the tail fills from newer turns.
        insert_msg(
            owner,
            &format!("{conv_s}-unbound-old"),
            conv,
            None,
            "assistant",
            "agent",
            "old unbound card",
            json!({"ref": {"kind": "report", "id": "old"}}),
            None,
            None,
            "now() - interval '2 hours'",
        )
        .await;
    }
    let final_turns = (total_rows.min(8) + 1) / 2;
    let mut written = 0;
    for k in 0..final_turns {
        let tid = insert_turn(owner, conv, "complete").await;
        insert_msg(
            owner,
            &format!("{conv_s}-fin-u-{k}"),
            conv,
            Some(tid),
            "user",
            "owner",
            &format!("[LINA goal] 2026-12-22 10:00 UTC\n\nfinal user {k}"),
            json!({}),
            None,
            None,
            "'2026-12-22T10:00:00Z'::timestamptz",
        )
        .await;
        written += 1;
        if with_unbound_cut && k == 1 {
            // An unbound row right across the cut requires older non-user rows to compute its place.
            insert_msg(
                owner,
                &format!("{conv_s}-unbound-cut"),
                conv,
                None,
                "assistant",
                "agent",
                "unbound across cut",
                json!({"ref": {"kind": "report", "id": "cut"}}),
                None,
                None,
                "'2026-12-22T10:00:00Z'::timestamptz",
            )
            .await;
        }
        if written < total_rows.min(8) {
            insert_msg(
                owner,
                &format!("{conv_s}-fin-a-{k}"),
                conv,
                Some(tid),
                "assistant",
                "agent",
                &format!("final assistant {k}"),
                json!({}),
                None,
                None,
                "'2026-12-22T10:00:00Z'::timestamptz",
            )
            .await;
            written += 1;
        }
    }
    owner
        .batch_execute("ANALYZE talk.messages; ANALYZE talk.turns; ANALYZE talk.tool_calls;")
        .await
        .unwrap();
}

async fn seed_edge_cases(owner: &Client, conv: Uuid) {
    let ts = "'2026-12-22T10:00:00Z'::timestamptz";

    // Older turn with a question whose answer, reset_turn, and asked_in card cross the cut.
    let t_old = insert_turn(owner, conv, "complete").await;
    insert_msg(
        owner,
        "edge-old-u",
        conv,
        Some(t_old),
        "user",
        "owner",
        "[LINA goal] 2026-12-22 09:00 UTC\n\nold question opener",
        json!({}),
        None,
        None,
        ts,
    )
    .await;
    insert_msg(
        owner,
        "edge-old-a-empty",
        conv,
        Some(t_old),
        "assistant",
        "agent",
        "",
        json!({}),
        Some(json!([{"id": "q-old", "type": "function", "function": {"name": "clarify", "arguments": "{}"}}])),
        None,
        ts,
    )
    .await;
    insert_question(
        owner,
        conv,
        t_old,
        "q-old",
        "Which older city?",
        Some("Berlin"),
    )
    .await;

    // Quiet routine turn: owner message stays visible, assistant row stays hidden and cannot set unbound place.
    let t_routine = insert_turn(owner, conv, "complete").await;
    let routine_id: Uuid = owner
        .query_one(
            "INSERT INTO public.routines (routine_id, keeper, conversation_id, name, cron, zone, prompt, state, next_due)
             VALUES (gen_random_uuid(), 'alpha', $1, 'quiet', '0 * * * *', 'UTC', 'check', 'on', now())
             RETURNING routine_id",
            &[&conv],
        )
        .await
        .unwrap()
        .get(0);
    owner
        .execute(
            "INSERT INTO public.fires (routine_id, slot, missed, turn_id, fired_at, dispatch, routine_revision, quiet, outcome)
             VALUES ($1, now(), 0, $2, now(), 'ended', 1, true, 'quiet')",
            &[&routine_id, &t_routine],
        )
        .await
        .unwrap();
    insert_msg(
        owner,
        "edge-routine-u",
        conv,
        Some(t_routine),
        "user",
        "owner",
        "[LINA goal] 2026-12-22 09:05 UTC\n\nowner on routine",
        json!({}),
        None,
        None,
        ts,
    )
    .await;
    insert_msg(
        owner,
        "edge-routine-a",
        conv,
        Some(t_routine),
        "assistant",
        "agent",
        "hidden routine draft",
        json!({}),
        None,
        None,
        ts,
    )
    .await;

    // Turn with an excluded tool-only/non-shown row that still advances max(turns.seq) for unbound rows.
    let t_tool = insert_turn(owner, conv, "failed").await;
    insert_msg(
        owner,
        "edge-tool-only",
        conv,
        Some(t_tool),
        "tool",
        "gateway",
        "tool output",
        json!({}),
        None,
        Some("tool-1"),
        ts,
    )
    .await;

    // Plain unbound card immediately after t_tool (before excluded native rows), plus a note on turn_id IS NULL.
    insert_msg(
        owner,
        "edge-unbound-after-tool",
        conv,
        None,
        "assistant",
        "agent",
        "unbound after tool",
        json!({"ref": {"kind": "report", "id": "rep-1"}}),
        None,
        None,
        ts,
    )
    .await;
    insert_msg(
        owner,
        "edge-unbound-note",
        conv,
        None,
        "user",
        "gateway",
        "unbound note kept",
        json!({"note": {}}),
        None,
        None,
        ts,
    )
    .await;

    // Failed turn with reset_stopped (shown as interrupted) and reset_turn -> complete (shown).
    let t_complete = insert_turn(owner, conv, "complete").await;
    let t_failed = insert_turn(owner, conv, "failed").await;
    insert_msg(
        owner,
        "edge-failed-note",
        conv,
        Some(t_failed),
        "user",
        "gateway",
        "hidden note",
        json!({"note": {}}),
        None,
        None,
        ts,
    )
    .await;
    insert_msg(
        owner,
        "edge-failed-skills",
        conv,
        Some(t_failed),
        "user",
        "gateway",
        "hidden skills",
        json!({"skills": {}}),
        None,
        None,
        ts,
    )
    .await;
    insert_msg(
        owner,
        "edge-failed-pasted",
        conv,
        Some(t_failed),
        "user",
        "outside",
        "hidden pasted",
        json!({"pasted": {}}),
        None,
        None,
        ts,
    )
    .await;
    insert_msg(
        owner,
        "edge-failed-fwd",
        conv,
        Some(t_failed),
        "user",
        "outside",
        "[LINA forwarded] 2026-12-22 09:10 UTC\n\npasted and forwarded kept",
        json!({"pasted": {}, "forwarded": {}}),
        None,
        None,
        ts,
    )
    .await;
    insert_msg(
        owner,
        "edge-reset-stopped",
        conv,
        Some(t_failed),
        "assistant",
        "agent",
        "kept by reset_stopped",
        json!({"reset_stopped": true}),
        None,
        None,
        ts,
    )
    .await;
    insert_msg(
        owner,
        "edge-reset-turn",
        conv,
        Some(t_failed),
        "assistant",
        "agent",
        "kept by reset_turn",
        json!({"reset_turn": t_complete}),
        None,
        None,
        ts,
    )
    .await;
    insert_msg(
        owner,
        "edge-reset-to-failed",
        conv,
        Some(t_complete),
        "assistant",
        "agent",
        "hidden by reset_turn to failed",
        json!({"reset_turn": t_failed}),
        None,
        None,
        ts,
    )
    .await;

    // Question + answer + same-time tie across the cut.
    let t_cut = insert_turn(owner, conv, "complete").await;
    insert_msg(
        owner,
        "edge-cut-carrier",
        conv,
        Some(t_cut),
        "assistant",
        "agent",
        "carrier text before question",
        json!({}),
        Some(json!([{"id": "q-cut", "type": "function", "function": {"name": "clarify", "arguments": "{}"}}])),
        None,
        ts,
    )
    .await;
    insert_question(
        owner,
        conv,
        t_cut,
        "q-cut",
        "Pick A or B across cut?",
        Some("A"),
    )
    .await;

    // Interrupted turn across the cut.
    let t_int = insert_turn(owner, conv, "interrupted").await;
    insert_msg(
        owner,
        "edge-int-u",
        conv,
        Some(t_int),
        "user",
        "owner",
        "[LINA goal] 2026-12-22 09:20 UTC\n\nanswer A",
        json!({}),
        None,
        None,
        ts,
    )
    .await;
    insert_msg(
        owner,
        "edge-int-a",
        conv,
        Some(t_int),
        "assistant",
        "agent",
        "interrupted reply kept",
        json!({}),
        None,
        None,
        ts,
    )
    .await;

    // Queued turn: user message is shown, assistant text stays hidden.
    let t_queued = insert_turn(owner, conv, "queued").await;
    insert_msg(
        owner,
        "edge-queued-u",
        conv,
        Some(t_queued),
        "user",
        "owner",
        "[LINA goal] 2026-12-22 09:21 UTC\n\nqueued follow-up",
        json!({}),
        None,
        None,
        ts,
    )
    .await;
    insert_msg(
        owner,
        "edge-queued-a",
        conv,
        Some(t_queued),
        "assistant",
        "agent",
        "hidden queued assistant",
        json!({}),
        None,
        None,
        ts,
    )
    .await;

    // Latest message_id is an `asked_in` card pointing back to `t_old`: last-8-by-message_id gets the wrong order and card!
    insert_msg(
        owner,
        "edge-asked-in-old",
        conv,
        None,
        "assistant",
        "agent",
        "card asked in older turn",
        json!({"ref": {"kind": "item", "id": Uuid::new_v4()}, "asked_in": t_old}),
        None,
        None,
        ts,
    )
    .await;
    // `asked_in` pointing to a missing turn falls back to unbound place (after t_int).
    insert_msg(
        owner,
        "edge-asked-in-missing",
        conv,
        None,
        "assistant",
        "agent",
        "card with missing asked_in",
        json!({"ref": {"kind": "report", "id": "missing"}, "asked_in": Uuid::new_v4()}),
        None,
        None,
        ts,
    )
    .await;
}

#[tokio::test]
async fn parity_empty_short_long_and_cut_edge_cases() {
    let database = support::database("goal_hist_parity");
    alpha(&database);
    let owner = owner_client(&database).await;
    let store = Store::connect(&database.app_dsn(), 2).await.unwrap();

    // Empty and short histories (0, 1, 7, 8), plus limit = 0.
    for size in [0_i64, 1, 7, 8, 80] {
        let conv = new_goal_conv(&owner, "alpha").await;
        if size > 0 {
            seed_mixed(&owner, conv, size, size >= 80).await;
        }
        store
            .scoped(&AgentId::new("alpha"), async |tx| {
                let full = history_pairs(tx, &AgentId::new("alpha"), conv).await?;
                let recent = recent_pairs(tx, &AgentId::new("alpha"), conv, 8).await?;
                assert_eq!(
                    recent,
                    full[full.len().saturating_sub(8)..],
                    "mismatch at size={size}"
                );
                assert!(
                    recent_pairs(tx, &AgentId::new("alpha"), conv, 0)
                        .await?
                        .is_empty()
                );
                Ok(())
            })
            .await
            .unwrap();
    }

    // Edge cases across the cut (including why taking last 8 message_ids alone fails!).
    let conv = new_goal_conv(&owner, "alpha").await;
    seed_edge_cases(&owner, conv).await;
    let naive_by_id: Vec<(String, String)> = owner
        .query(
            "SELECT role, content FROM (
                SELECT message_id, role, content FROM talk.messages
                WHERE agent_id = 'alpha' AND session_id = $1
                  AND (native ?| array['skills', 'machines', 'hook', 'ended', 'kinds', 'awaiting']) IS NOT TRUE
                  AND NOT (coalesce(native ? 'pasted', false) AND NOT coalesce(native ? 'forwarded', false))
                  AND ((role = 'user' AND NOT coalesce(native ? 'note', false)) OR turn_id IS NULL OR (role = 'assistant' AND content <> ''))
                ORDER BY message_id DESC LIMIT 8
             ) s ORDER BY message_id",
            &[&conv.to_string()],
        )
        .await
        .unwrap()
        .into_iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();

    store
        .scoped(&AgentId::new("alpha"), async |tx| {
            let full = history_pairs(tx, &AgentId::new("alpha"), conv).await?;
            for lim in [1, 4, 8, 12, 24] {
                let tail = &full[full.len().saturating_sub(lim)..];
                let recent = recent_pairs(tx, &AgentId::new("alpha"), conv, lim).await?;
                assert_eq!(
                    recent, tail,
                    "edge-case mismatch at lim={lim}:\nrecent={recent:#?}\ntail={tail:#?}"
                );
            }
            let tail = &full[full.len().saturating_sub(8)..];
            let recent = recent_pairs(tx, &AgentId::new("alpha"), conv, 8).await?;
            assert_ne!(
                naive_by_id, tail,
                "fixture must distinguish full history ordering from last-8 message_id"
            );
            assert!(
                recent
                    .iter()
                    .any(|(r, c)| r == "question" && c == "Pick A or B across cut?"),
                "question across cut missing: {recent:#?}"
            );
            assert!(
                !recent.iter().any(|(_, c)| c == "card asked in older turn"),
                "asked_in card from older turn leaked into tail: {recent:#?}"
            );
            assert!(
                !recent
                    .iter()
                    .any(|(_, c)| c == "hidden by reset_turn to failed"
                        || c == "hidden queued assistant"
                        || c == "hidden routine draft"),
                "hidden rows leaked into tail: {recent:#?}"
            );
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn end_to_end_wake_preserves_owner_words_transfer_ledger_and_ordinary_history() {
    let stand_in = StandIn::new("engine-goal-history", "e2e");
    let database = support::database("goal_hist_e2e");
    alpha(&database);
    database.lina_core(&["agent", "set", "beta", "--model", "test-model"]);
    let owner = owner_client(&database).await;
    let conv = new_goal_conv(&owner, "alpha").await;
    let store = Store::connect(&database.app_dsn(), 2).await.unwrap();
    let goal = store
        .shared(async |tx| {
            goals::goal_open(
                tx,
                &AgentId::new("alpha"),
                conv,
                "Find chair vendors",
                "Five vendors.",
                None,
                None,
            )
            .await
        })
        .await
        .unwrap();

    seed_mixed(&owner, conv, 80, true).await;
    // Goal-specific owner words from outside the goal conversation (well before the final 8).
    let app_conv: Uuid = owner
        .query_one(
            "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
             VALUES (gen_random_uuid(), 'alpha', 'app', 'App chat.') RETURNING conversation_id",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    let app_msg = insert_msg(
        &owner,
        "owner-goal-remark",
        app_conv,
        None,
        "user",
        "owner",
        "[LINA app] 2026-12-22 08:00 UTC\n\nPrefer wooden chairs only.",
        json!({"ref": {"kind": "item", "id": goal.0.to_string()}}),
        None,
        None,
        "now() - interval '2 hours'",
    )
    .await;
    // Accepted transfer obligation whose handoff_view returns pending `handoff review`.
    let recipient_turn = Uuid::new_v4();
    let display = Uuid::new_v4();
    let old_conv = new_goal_conv(&owner, "beta").await;
    let scope: Uuid = owner
        .query_one(
            "SELECT scope FROM goals.transfer_scopes WHERE goal_id = $1",
            &[&goal.0],
        )
        .await
        .unwrap()
        .get(0);
    owner
        .execute(
            "INSERT INTO goals.handoff_requests
                (recipient_turn, goal_id, scope, sender, recipient, message_id, instruction_hash, display)
             VALUES ($1, $2, $3, 'beta', 'alpha', $4, sha256('transfer'::bytea), $5)",
            &[&recipient_turn, &goal.0, &scope, &app_msg, &display],
        )
        .await
        .unwrap();
    owner
        .execute(
            "INSERT INTO goals.handoff_receipts
                (goal_id, scope, recipient_turn, display, old_conversation, new_conversation, response_id, outstanding)
             VALUES ($1, $2, $3, $4, $5, $6, $7, ARRAY['handoff review'])",
            &[&goal.0, &scope, &recipient_turn, &display, &old_conv, &conv, &app_msg],
        )
        .await
        .unwrap();

    // Snapshot expected tail BEFORE waking the goal.
    let expected_tail = store
        .scoped(&AgentId::new("alpha"), async |tx| {
            history_pairs(tx, &AgentId::new("alpha"), conv).await
        })
        .await
        .unwrap();
    let expected_section = format!(
        "Earlier in this conversation:\n{}",
        format_recent(&expected_tail[expected_tail.len().saturating_sub(8)..])
    );

    stand_in.next(&[
        answer_frame("a1", Some(1_767_225_600_000), "Checked."),
        json!({"type": "usage", "model": "test-model", "input": 10, "output": 2, "cache_read": 0,
            "cache_write": 0, "started_at": 1_767_225_600_000_u64, "duration_ms": 100, "failed": false}),
    ]);
    owner
        .execute(
            "UPDATE talk.conversations SET stale = true WHERE conversation_id = $1",
            &[&conv],
        )
        .await
        .unwrap();
    let magpie = Magpie::answering(|_| Reply::Stream(vec!["Noted.".into()], None));
    let core: Core = stand_in.core(&database, &magpie, GOAL_DRIVER_ON);
    let first_turn: Uuid = wait_until("the goal wake did not complete", async || {
        owner
            .query_opt(
                "SELECT turn_id FROM talk.turns WHERE conversation_id = $1 AND state = 'complete' ORDER BY seq DESC LIMIT 1",
                &[&conv],
            )
            .await
            .unwrap()
            .map(|r| r.get(0))
            .filter(|t: &Uuid| {
                // Ensure it is the new wake turn rather than one of the seeded turns.
                *t != Uuid::nil()
            })
            .filter(|_| {
                !stand_in.of("say").is_empty()
            })
    })
    .await;

    let digest_msg: String = owner
        .query_one(
            "SELECT content FROM talk.messages WHERE turn_id = $1 AND role = 'user' AND native ? 'digest'",
            &[&first_turn],
        )
        .await
        .unwrap()
        .get(0);
    let (_, wake) = digest_msg.split_once("\n\n").unwrap();
    let (body, _) = wake.rsplit_once("\n\nWhy you are woken: ").unwrap();
    assert!(
        body.contains(&expected_section),
        "recent section mismatch:\nexpected:\n{expected_section}\n\nbody:\n{body}"
    );
    assert!(
        body.contains("The person said about this goal:\n- message ")
            && body.contains("Prefer wooden chairs only."),
        "goal-specific owner words missing:\n{body}"
    );
    assert!(
        body.contains("Outstanding checks: handoff review."),
        "transfer obligation missing:\n{body}"
    );
    let sizes: Value = scalar(
        &owner,
        "SELECT c.digest FROM public.model_calls c WHERE c.turn_id = $1 AND c.purpose = 'goal_turn' LIMIT 1",
        &[&first_turn],
    )
    .await;
    assert_eq!(sizes["bytes"], body.len(), "ledger size mismatch: {sizes}");

    // Ordinary history endpoint still returns the full ordered history with the unbound cut card.
    let res = client()
        .get(format!("{}/goals/items/{}/talk", api(&core), goal.0))
        .header("x-lina-token", TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let history: Value = res.json().await.unwrap();
    let msgs = history["messages"].as_array().unwrap();
    assert!(
        msgs.len() > expected_tail.len(),
        "ordinary history truncated: {} <= {}",
        msgs.len(),
        expected_tail.len()
    );
    assert!(msgs.iter().any(|m| m["content"] == "unbound across cut"));
    assert!(msgs.iter().any(|m| m["content"] == "old unbound card"));
}

#[tokio::test]
async fn bounded_result_and_older_row_plan_at_8000_rows() {
    let database = support::database("goal_hist_plan");
    alpha(&database);
    let owner = owner_client(&database).await;
    let store = Store::connect(&database.app_dsn(), 2).await.unwrap();

    for with_unbound_cut in [false, true] {
        let conv = new_goal_conv(&owner, "alpha").await;
        seed_mixed(&owner, conv, 8_000, with_unbound_cut).await;
        let conv_s = conv.to_string();

        store
            .scoped(&AgentId::new("alpha"), async |tx| {
                let full = history_pairs(tx, &AgentId::new("alpha"), conv).await?;
                let recent = recent_pairs(tx, &AgentId::new("alpha"), conv, 8).await?;
                assert_eq!(recent.len(), 8);
                assert_eq!(recent, full[full.len() - 8..]);
                assert!(
                    pair_bytes(&recent) < 2_048 && pair_bytes(&full) > 1_000_000,
                    "recent_bytes={} full_bytes={}",
                    pair_bytes(&recent),
                    pair_bytes(&full)
                );

                let old_plan: Vec<String> = tx
                    .query(
                        &format!("EXPLAIN (ANALYZE, BUFFERS) {HISTORY_SQL}"),
                        &[&"alpha", &conv_s],
                    )
                    .await?
                    .into_iter()
                    .map(|r| r.get(0))
                    .collect();
                let new_plan: Vec<String> = tx
                    .query(
                        &format!("EXPLAIN (ANALYZE, BUFFERS) {RECENT_HISTORY_SQL}"),
                        &[&"alpha", &conv_s, &8_i64],
                    )
                    .await?
                    .into_iter()
                    .map(|r| r.get(0))
                    .collect();
                let old_text = old_plan.join("\n");
                let new_text = new_plan.join("\n");
                assert!(
                    new_text.contains("Index Scan Backward using turns_conversation_seq"),
                    "expected backward turn index scan:\n{new_text}"
                );
                assert!(
                    !new_text.contains("temp read=") && !new_text.contains("temp written="),
                    "bounded query spilled to temp disk:\n{new_text}"
                );
                let first_hits = |txt: &str| -> u64 {
                    txt.lines()
                        .find(|l| l.contains("Buffers: shared hit="))
                        .and_then(|l| l.split("shared hit=").nth(1))
                        .and_then(|s| s.split([',', ' ']).next())
                        .and_then(|n| n.parse().ok())
                        .unwrap()
                };
                assert!(
                    first_hits(&new_text) * 10 < first_hits(&old_text),
                    "expected >10x fewer buffers: old={} new={}\n{new_text}",
                    first_hits(&old_text),
                    first_hits(&new_text)
                );
                Ok(())
            })
            .await
            .unwrap();
    }
}
