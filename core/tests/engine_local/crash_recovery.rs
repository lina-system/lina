//! Crash recovery for unfinished mutating tool calls (lina#653).

use std::fs;
use std::os::unix::process::ExitStatusExt as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use lina_core::goals::{
    self, NewAct, NewRun, NewTask, Outcome, Reported, Standing, StartedBy, TaskKind, act_begin,
    act_end,
};
use lina_core::nodes;
use lina_core::store::{AgentId, CoreLock, Store};
use lina_core::wire::frame::{Ask, Call, Tier};
use lina_core::{CallDispatch, Host, Tools};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use super::magpie::Magpie;
use super::server::{GOAL_DRIVER_ON, TOKEN};
use super::{StandIn, alpha, client, owner_client, scalar, support, wait_until};

pub(super) fn new_host<'a>(
    store: &'a Store,
    agent: &'a AgentId,
    conversation: Uuid,
    turn: Uuid,
    tools: Tools,
    workdir: std::path::PathBuf,
    home: std::path::PathBuf,
) -> Host<'a> {
    Host {
        store,
        agent,
        conversation,
        turn,
        tools,
        workdir,
        home,
        servers: Default::default(),
        scratch: None,
        role: "planner".into(),
        settling: Default::default(),
        staged_asks: Default::default(),
        hosted: Default::default(),
        mutations_blocked: Default::default(),
        saves: Default::default(),
    }
}

pub(super) fn counting_tools(home: &std::path::Path, counter: Arc<AtomicUsize>) -> Tools {
    let mut tools = Tools::new(home.to_path_buf(), std::time::Duration::from_secs(10));
    tools.test_register(
        "mutate_target",
        true,
        Box::new(move |_, _| {
            let counter = Arc::clone(&counter);
            Box::pin(async move {
                counter.fetch_add(1, Ordering::SeqCst);
                json!({"ok": true})
            })
        }),
    );
    tools.test_register(
        "read_target",
        false,
        Box::new(|_, _| Box::pin(async { json!({"ok": true, "kind": "read"}) })),
    );
    tools
}

pub(super) async fn seed_turn(
    owner: &tokio_postgres::Client,
    agent: &str,
    conv: Uuid,
    turn: Uuid,
    kind: &str,
    state: &str,
) {
    owner
        .execute(
            "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt, prompt_rules)
             VALUES ($1, $2, $3, 'sys', '[]'::jsonb)
             ON CONFLICT (conversation_id) DO NOTHING",
            &[&conv, &agent, &kind],
        )
        .await
        .unwrap();
    owner
        .execute(
            "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort, created_at)
             VALUES ($1, $2, $3, $4, 'test-model', 'medium', clock_timestamp())",
            &[&turn, &agent, &conv, &state],
        )
        .await
        .unwrap();
}

fn call_frame(call_id: &str, tool: &str) -> Call {
    Call {
        id: format!("req-{call_id}"),
        call: call_id.to_owned(),
        tool: tool.to_owned(),
        arguments: Map::new(),
        subagent: false,
    }
}

#[tokio::test]
async fn staging_conflict_and_failure_dispatch_zero_and_result_failure_halts_only_its_turn() {
    let db = support::database("crash_stage_and_halt");
    alpha(&db);
    let owner = owner_client(&db).await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let agent = AgentId::new("alpha");
    let conv_a = Uuid::new_v4();
    let turn_a = Uuid::new_v4();
    let conv_b = Uuid::new_v4();
    let turn_b = Uuid::new_v4();
    seed_turn(&owner, "alpha", conv_a, turn_a, "app", "running").await;
    seed_turn(&owner, "alpha", conv_b, turn_b, "goal", "running").await;

    let tmp = std::env::temp_dir().join(format!("lina-crash-halt-{}", Uuid::new_v4()));
    fs::create_dir_all(&tmp).unwrap();
    let count_a = Arc::new(AtomicUsize::new(0));
    let count_b = Arc::new(AtomicUsize::new(0));
    let host_a = new_host(
        &store,
        &agent,
        conv_a,
        turn_a,
        counting_tools(&tmp, Arc::clone(&count_a)),
        tmp.clone(),
        tmp.clone(),
    );
    let host_b = new_host(
        &store,
        &agent,
        conv_b,
        turn_b,
        counting_tools(&tmp, Arc::clone(&count_b)),
        tmp.clone(),
        tmp.clone(),
    );

    // 1. Insert conflict grants zero execution right.
    owner
        .execute(
            "INSERT INTO talk.tool_calls (conversation_id, call_id, agent_id, turn_id, state, tool_name, writes, dispatch)
             VALUES ($1, 'c_conflict', 'alpha', $2, 'done', 'mutate_target', true, 'sent')",
            &[&conv_a, &turn_a],
        )
        .await
        .unwrap();
    let (res, is_err) = host_a
        .tool_call(&call_frame("c_conflict", "mutate_target"))
        .await;
    assert!(is_err, "{res}");
    assert_eq!(count_a.load(Ordering::SeqCst), 0);

    // 2. Staging failure dispatches zero times.
    owner
        .batch_execute(
            "ALTER TABLE talk.tool_calls ADD CONSTRAINT fail_stage_653 CHECK (call_id <> 'c_stage_fail')",
        )
        .await
        .unwrap();
    let (res, is_err) = host_a
        .tool_call(&call_frame("c_stage_fail", "mutate_target"))
        .await;
    assert!(is_err, "{res}");
    assert_eq!(count_a.load(Ordering::SeqCst), 0);
    owner
        .batch_execute("ALTER TABLE talk.tool_calls DROP CONSTRAINT fail_stage_653")
        .await
        .unwrap();

    // 3. Result-update failure blocks the next mutation in turn_a, while read-only and turn_b continue.
    owner
        .batch_execute(
            "CREATE FUNCTION talk.fail_done_653() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN
                 IF NEW.call_id = 'c_res_fail' AND NEW.state = 'done' THEN
                     RAISE EXCEPTION 'simulated result update failure';
                 END IF;
                 RETURN NEW;
             END $$;
             CREATE TRIGGER fail_done_653 BEFORE UPDATE ON talk.tool_calls
                 FOR EACH ROW EXECUTE FUNCTION talk.fail_done_653();",
        )
        .await
        .unwrap();
    let (_, is_err) = host_a
        .tool_call(&call_frame("c_res_fail", "mutate_target"))
        .await;
    assert!(!is_err);
    assert_eq!(count_a.load(Ordering::SeqCst), 1);
    assert_eq!(
        scalar::<String>(
            &owner,
            "SELECT state FROM talk.tool_calls WHERE call_id = 'c_res_fail'",
            &[]
        )
        .await,
        "staged",
        "mutating host call must stay staged until its toolResult line is persisted"
    );
    let res_line = json!({
        "type": "message",
        "id": "tr_res_fail",
        "message": {
            "role": "toolResult",
            "toolCallId": "c_res_fail",
            "toolName": "mutate_target",
            "content": [{"type": "text", "text": "ok"}],
            "isError": false,
            "timestamp": 1000
        }
    })
    .to_string();
    host_a.ended(&res_line).await;
    assert!(host_a.mutations_blocked.load(Ordering::SeqCst));

    let (blocked_res, blocked_err) = host_a
        .tool_call(&call_frame("c_res_second", "mutate_target"))
        .await;
    assert!(blocked_err, "{blocked_res}");
    assert_eq!(
        count_a.load(Ordering::SeqCst),
        1,
        "second mutation in blocked turn must not dispatch"
    );
    assert_eq!(
        scalar::<i64>(
            &owner,
            "SELECT count(*) FROM talk.tool_calls WHERE call_id = 'c_res_second'",
            &[]
        )
        .await,
        0
    );

    let (_, read_err) = host_a
        .tool_call(&call_frame("c_read_after", "read_target"))
        .await;
    assert!(
        !read_err,
        "read-only calls continue after a turn mutation halt"
    );

    let (_, other_err) = host_b
        .tool_call(&call_frame("c_other_turn", "mutate_target"))
        .await;
    assert!(!other_err, "unrelated turn must continue unaffected");
    assert_eq!(count_b.load(Ordering::SeqCst), 1);

    host_a.close().await;
    assert_eq!(
        scalar::<String>(
            &owner,
            "SELECT state FROM talk.tool_calls WHERE call_id = 'c_res_fail'",
            &[]
        )
        .await,
        "unknown"
    );
    assert_eq!(
        scalar::<i64>(
            &owner,
            "SELECT count(*) FROM talk.messages WHERE turn_id = $1 AND role = 'tool' AND tool_call_id = 'c_res_fail' AND native->>'outcome_unknown' = 'true'",
            &[&turn_a]
        )
        .await,
        1
    );
    let _ = fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn recover_turns_preserves_unknown_and_sent_through_cutoff_and_double_recovery() {
    let db = support::database("crash_recover_dispatch");
    alpha(&db);
    let owner = owner_client(&db).await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let agent = AgentId::new("alpha");
    let conv = Uuid::new_v4();
    let turn = Uuid::new_v4();
    let act_u = Uuid::new_v4();
    let act_s = Uuid::new_v4();
    seed_turn(&owner, "alpha", conv, turn, "app", "running").await;

    let tmp = std::env::temp_dir().join(format!("lina-crash-recover-{}", Uuid::new_v4()));
    fs::create_dir_all(&tmp).unwrap();
    let host = new_host(
        &store,
        &agent,
        conv,
        turn,
        Tools::new(tmp.clone(), std::time::Duration::from_secs(10)),
        tmp.clone(),
        tmp.clone(),
    );

    let assistant_line = json!({
        "type": "message",
        "id": "a1",
        "message": {
            "role": "assistant",
            "content": [
                {"type": "toolCall", "id": "c_unknown", "name": "edit", "arguments": {}},
                {"type": "toolCall", "id": "c_sent", "name": "mutate_target", "arguments": {}},
                {"type": "toolCall", "id": "c_readonly", "name": "search", "arguments": {}},
                {"type": "toolCall", "id": "c_not_sent", "name": "edit", "arguments": {}}
            ],
            "stopReason": "toolUse",
            "timestamp": 1000
        }
    })
    .to_string();
    let cutoff_line = json!({
        "type": "message",
        "id": "cut1",
        "parentId": "a1",
        "message": {
            "role": "toolResult",
            "toolCallId": "c_unknown",
            "toolName": "edit",
            "content": [{"type": "text", "text": "aborted"}],
            "details": {"__synthetic": true, "source": "assistant_stop_error", "executed": false},
            "isError": true,
            "timestamp": 1001
        }
    })
    .to_string();
    owner
        .execute(
            "INSERT INTO talk.session_lines (agent_id, conversation_id, seq, line) VALUES ('alpha', $1, 0, $2), ('alpha', $1, 1, $3)",
            &[&conv, &assistant_line, &cutoff_line],
        )
        .await
        .unwrap();
    owner
        .execute(
            "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id, role, scope, content, content_sha256, ts, tool_call_id, tool_name, native)
             VALUES ('agent:alpha:cutoff1', 'agent', 'alpha', $1, $1, $2, 'tool', 'agent', 'cutoff', encode(sha256('cutoff'::bytea), 'hex'), now(), 'c_unknown', 'edit', '{\"source\":\"cutoff\"}'::jsonb)",
            &[&conv.to_string(), &turn],
        )
        .await
        .unwrap();
    owner
        .execute(
            "INSERT INTO talk.tool_calls (conversation_id, call_id, agent_id, turn_id, state, tool_name, writes, dispatch, request_ref, act_id) VALUES
             ($1, 'c_unknown', 'alpha', $2, 'staged', 'edit', true, 'unknown', 'req-u', $3),
             ($1, 'c_sent', 'alpha', $2, 'staged', 'mutate_target', true, 'sent', 'req-s', $4),
             ($1, 'c_readonly', 'alpha', $2, 'staged', 'search', false, 'unknown', 'req-r', NULL),
             ($1, 'c_not_sent', 'alpha', $2, 'staged', 'edit', true, 'not_sent', 'req-n', NULL)",
            &[&conv, &turn, &act_u, &act_s],
        )
        .await
        .unwrap();

    // `Sent` must never regress to `NotSent` or `Unknown`, and a cutoff line cannot settle a call.
    host.record_dispatch("c_sent", CallDispatch::NotSent)
        .await
        .unwrap();
    host.record_dispatch("c_sent", CallDispatch::Unknown)
        .await
        .unwrap();
    host.ended(&cutoff_line).await;
    assert_eq!(
        scalar::<String>(
            &owner,
            "SELECT dispatch FROM talk.tool_calls WHERE call_id = 'c_sent'",
            &[]
        )
        .await,
        "sent"
    );
    assert_eq!(
        scalar::<String>(
            &owner,
            "SELECT state FROM talk.tool_calls WHERE call_id = 'c_unknown'",
            &[]
        )
        .await,
        "staged"
    );

    // Recover twice under the startup core lock.
    drop(CoreLock::take(&db.app_dsn()).await.unwrap());
    drop(CoreLock::take(&db.app_dsn()).await.unwrap());

    assert_eq!(
        scalar::<String>(
            &owner,
            "SELECT state FROM talk.turns WHERE turn_id = $1",
            &[&turn]
        )
        .await
        .as_str(),
        "interrupted"
    );
    for (call_id, expected_dispatch, expected_ref, expected_act) in [
        ("c_unknown", "unknown", "req-u", act_u),
        ("c_sent", "sent", "req-s", act_s),
    ] {
        let row = owner
            .query_one(
                "SELECT state, dispatch, request_ref, act_id FROM talk.tool_calls WHERE call_id = $1",
                &[&call_id],
            )
            .await
            .unwrap();
        assert_eq!(row.get::<_, String>(0), "unknown");
        assert_eq!(row.get::<_, String>(1), expected_dispatch);
        assert_eq!(row.get::<_, String>(2), expected_ref);
        assert_eq!(row.get::<_, Uuid>(3), expected_act);

        let msgs = owner
            .query(
                "SELECT content, native FROM talk.messages WHERE turn_id = $1 AND role = 'tool' AND tool_call_id = $2 AND coalesce(native->>'source','') <> 'cutoff'",
                &[&turn, &call_id],
            )
            .await
            .unwrap();
        assert_eq!(
            msgs.len(),
            1,
            "{call_id} must have exactly one outcome_unknown message"
        );
        let parsed: Value = serde_json::from_str(&msgs[0].get::<_, String>(0)).unwrap();
        assert_eq!(parsed["code"], "outcome_unknown");
        let native: Value = msgs[0].get(1);
        assert_eq!(native["outcome_unknown"], true);
        assert_eq!(native["failed"], true);
        assert_eq!(native["dispatch"], expected_dispatch);
        assert_eq!(native["request_ref"], expected_ref);
        assert_eq!(native["act_id"], expected_act.to_string());

        let lines: i64 = scalar(
            &owner,
            "SELECT count(*) FROM talk.session_lines WHERE conversation_id = $1 AND line::jsonb->'message'->>'role' = 'toolResult' AND line::jsonb->'message'->>'toolCallId' = $2 AND line::jsonb->'message'->'details'->>'source' = 'core_outcome_unknown'",
            &[&conv, &call_id],
        )
        .await;
        assert_eq!(
            lines, 1,
            "{call_id} must have exactly one core_outcome_unknown session line"
        );
        assert_eq!(
            scalar::<i64>(
                &owner,
                "SELECT count(*) FROM talk.session_lines WHERE conversation_id = $1 AND line::jsonb->'message'->>'role' = 'toolResult' AND line::jsonb->'message'->>'toolCallId' = $2",
                &[&conv, &call_id],
            )
            .await,
            1,
            "{call_id} must not leave a cutoff toolResult ahead of core_outcome_unknown"
        );
        if call_id == "c_unknown" {
            let replaced = owner
                .query_one(
                    "SELECT seq, line::jsonb->>'id', line::jsonb->>'parentId', line::jsonb->'message'->'content'->0->>'text'
                     FROM talk.session_lines
                     WHERE conversation_id = $1 AND line::jsonb->'message'->>'toolCallId' = 'c_unknown'",
                    &[&conv],
                )
                .await
                .unwrap();
            assert_eq!(replaced.get::<_, i64>(0), 1);
            assert_eq!(replaced.get::<_, String>(1), "cut1");
            assert_eq!(replaced.get::<_, String>(2), "a1");
            assert!(replaced.get::<_, String>(3).contains("outcome_unknown"));
        }
    }

    for skipped in ["c_readonly", "c_not_sent"] {
        assert_eq!(
            scalar::<i64>(
                &owner,
                "SELECT count(*) FROM talk.messages WHERE turn_id = $1 AND role = 'tool' AND tool_call_id = $2",
                &[&turn, &skipped],
            )
            .await,
            0,
            "{skipped} must not produce an outcome_unknown message"
        );
        assert_eq!(
            scalar::<i64>(
                &owner,
                "SELECT count(*) FROM talk.session_lines WHERE conversation_id = $1 AND line::jsonb->'message'->>'toolCallId' = $2 AND line::jsonb->'message'->'details'->>'source' = 'core_outcome_unknown'",
                &[&conv, &skipped],
            )
            .await,
            0,
            "{skipped} must not produce a core_outcome_unknown session line"
        );
    }
    let _ = fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn local_edit_interrupt_records_outcome_unknown_without_goal_and_preserves_single_edit() {
    let db = support::database("crash_local_edit");
    alpha(&db);
    let owner = owner_client(&db).await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let agent = AgentId::new("alpha");
    let conv = Uuid::new_v4();
    let turn = Uuid::new_v4();
    seed_turn(&owner, "alpha", conv, turn, "app", "running").await;

    let tmp = std::env::temp_dir().join(format!("lina-crash-edit-{}", Uuid::new_v4()));
    let work = tmp.join("work").join(conv.to_string());
    fs::create_dir_all(&work).unwrap();
    let target = work.join("note.txt");
    fs::write(&target, "before\n").unwrap();

    let host = new_host(
        &store,
        &agent,
        conv,
        turn,
        Tools::new(tmp.clone(), std::time::Duration::from_secs(10)),
        work,
        tmp.clone(),
    );
    let ask = Ask {
        id: "a_edit".into(),
        call: "call_edit_1".into(),
        tool: "edit".into(),
        arguments: serde_json::from_value(json!({"path": target.to_str().unwrap()})).unwrap(),
        tier: Tier::Write,
        targets: Some(vec![target.to_str().unwrap().to_owned()]),
        server: None,
        subagent: false,
        search: false,
    };
    let mut edit_count = 0usize;
    assert!(host.ask(&ask).await.is_ok());
    fs::write(&target, "after\n").unwrap();
    edit_count += 1;

    // Crash before toolResult arrives; recover under the core lock.
    drop(CoreLock::take(&db.app_dsn()).await.unwrap());

    assert_eq!(
        scalar::<String>(
            &owner,
            "SELECT state FROM talk.tool_calls WHERE call_id = 'call_edit_1'",
            &[]
        )
        .await,
        "unknown"
    );
    assert!(
        scalar::<bool>(
            &owner,
            "SELECT writes FROM talk.tool_calls WHERE call_id = 'call_edit_1'",
            &[]
        )
        .await
    );
    assert_eq!(
        scalar::<i64>(&owner, "SELECT count(*) FROM talk.messages WHERE turn_id = $1 AND role = 'tool' AND tool_call_id = 'call_edit_1' AND native->>'outcome_unknown' = 'true'", &[&turn]).await,
        1
    );
    // Fresh read sees the single applied edit; no goal is opened.
    assert_eq!(fs::read_to_string(&target).unwrap(), "after\n");
    assert_eq!(edit_count, 1);
    assert_eq!(
        scalar::<i64>(&owner, "SELECT count(*) FROM goals.goals", &[]).await,
        0
    );
    let _ = fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn recovered_reused_approval_call_matches_original_wire_id() {
    let db = support::database("crash_reused_approval");
    alpha(&db);
    let owner = owner_client(&db).await;
    let conv = Uuid::new_v4();
    let turn = Uuid::new_v4();
    seed_turn(&owner, "alpha", conv, turn, "app", "running").await;
    let wire_id = "call_approve";
    let record_id = format!("{wire_id}:{turn}");
    let prior_assistant = json!({
        "type": "message",
        "id": "a_app_1",
        "message": {
            "role": "assistant",
            "content": [{"type": "toolCall", "id": wire_id, "name": "bash", "arguments": {}}],
            "stopReason": "toolUse",
            "timestamp": 1400
        }
    })
    .to_string();
    let prior_result = json!({
        "type": "message",
        "id": "r_app_1",
        "parentId": "a_app_1",
        "message": {
            "role": "toolResult",
            "toolCallId": wire_id,
            "toolName": "bash",
            "content": [{"type": "text", "text": "needs approval"}],
            "isError": true,
            "timestamp": 1410
        }
    })
    .to_string();
    let assistant_line = json!({
        "type": "message",
        "id": "a_app_2",
        "parentId": "r_app_1",
        "message": {
            "role": "assistant",
            "content": [{"type": "toolCall", "id": wire_id, "name": "bash", "arguments": {}}],
            "stopReason": "toolUse",
            "timestamp": 1500
        }
    })
    .to_string();
    for (seq, line) in [
        (0_i64, prior_assistant),
        (1, prior_result),
        (2, assistant_line),
    ] {
        owner
            .execute(
                "INSERT INTO talk.session_lines (agent_id, conversation_id, seq, line) VALUES ('alpha', $1, $2, $3)",
                &[&conv, &seq, &line],
            )
            .await
            .unwrap();
    }
    owner
        .execute(
            "INSERT INTO talk.tool_calls (conversation_id, call_id, agent_id, turn_id, state, tool_name, writes, dispatch, request_ref)
             VALUES ($1, $2, 'alpha', $3, 'staged', 'bash', true, 'sent', $4)",
            &[&conv, &record_id, &turn, &wire_id],
        )
        .await
        .unwrap();

    drop(CoreLock::take(&db.app_dsn()).await.unwrap());
    drop(CoreLock::take(&db.app_dsn()).await.unwrap());

    assert_eq!(
        scalar::<String>(
            &owner,
            "SELECT state FROM talk.tool_calls WHERE call_id = $1",
            &[&record_id]
        )
        .await,
        "unknown"
    );
    assert_eq!(
        scalar::<i64>(
            &owner,
            "SELECT count(*) FROM talk.messages WHERE turn_id = $1 AND role = 'tool' AND tool_call_id = $2 AND native->>'outcome_unknown' = 'true' AND native->>'request_ref' = $2",
            &[&turn, &wire_id]
        )
        .await,
        1
    );
    assert_eq!(
        scalar::<i64>(
            &owner,
            "SELECT count(*) FROM talk.messages WHERE turn_id = $1 AND role = 'tool' AND tool_call_id = $2",
            &[&turn, &record_id]
        )
        .await,
        0
    );
    assert_eq!(
        scalar::<i64>(
            &owner,
            "SELECT count(*) FROM talk.session_lines WHERE conversation_id = $1 AND line::jsonb->'message'->>'role' = 'toolResult' AND line::jsonb->'message'->>'toolCallId' = $2 AND line::jsonb->'message'->'details'->>'source' = 'core_outcome_unknown'",
            &[&conv, &wire_id]
        )
        .await,
        1
    );
}

#[tokio::test]
async fn discarded_reused_approval_call_emits_replay_visible_orphan_warning() {
    let db = support::database("crash_reused_discarded");
    alpha(&db);
    let owner = owner_client(&db).await;
    let conv = Uuid::new_v4();
    let turn = Uuid::new_v4();
    seed_turn(&owner, "alpha", conv, turn, "app", "running").await;
    let wire_id = "call_approve";
    let record_id = format!("{wire_id}:{turn}");
    let prior_assistant = json!({
        "type": "message",
        "id": "a_app_1",
        "message": {
            "role": "assistant",
            "content": [{"type": "toolCall", "id": wire_id, "name": "bash", "arguments": {}}],
            "stopReason": "toolUse",
            "timestamp": 1400
        }
    })
    .to_string();
    let prior_result = json!({
        "type": "message",
        "id": "r_app_1",
        "parentId": "a_app_1",
        "message": {
            "role": "toolResult",
            "toolCallId": wire_id,
            "toolName": "bash",
            "content": [{"type": "text", "text": "needs approval"}],
            "isError": true,
            "timestamp": 1410
        }
    })
    .to_string();
    for (seq, line) in [(0_i64, prior_assistant), (1, prior_result)] {
        owner
            .execute(
                "INSERT INTO talk.session_lines (agent_id, conversation_id, seq, line) VALUES ('alpha', $1, $2, $3)",
                &[&conv, &seq, &line],
            )
            .await
            .unwrap();
    }
    owner
        .execute(
            "INSERT INTO talk.tool_calls (conversation_id, call_id, agent_id, turn_id, state, tool_name, writes, dispatch, request_ref)
             VALUES ($1, $2, 'alpha', $3, 'staged', 'bash', true, 'sent', $4)",
            &[&conv, &record_id, &turn, &wire_id],
        )
        .await
        .unwrap();

    drop(CoreLock::take(&db.app_dsn()).await.unwrap());
    drop(CoreLock::take(&db.app_dsn()).await.unwrap());

    assert_eq!(
        scalar::<i64>(
            &owner,
            "SELECT count(*) FROM talk.messages WHERE turn_id = $1 AND role = 'tool' AND tool_call_id = $2 AND native->>'outcome_unknown' = 'true'",
            &[&turn, &wire_id]
        )
        .await,
        1
    );
    assert_eq!(
        scalar::<i64>(
            &owner,
            "SELECT count(*) FROM talk.session_lines WHERE conversation_id = $1 AND line::jsonb->'message'->>'role' = 'toolResult' AND line::jsonb->'message'->>'toolCallId' = $2 AND line::jsonb->'message'->'details'->>'source' = 'core_outcome_unknown' AND line::jsonb->'message'->'details'->>'turn_id' = $3",
            &[&conv, &record_id, &turn.to_string()]
        )
        .await,
        1
    );
}

#[tokio::test]
async fn cutoff_provenance_from_lines_derive_keeps_outcome_unknown_without_session_lines() {
    let db = support::database("crash_cutoff_provenance");
    alpha(&db);
    let owner = owner_client(&db).await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let agent = AgentId::new("alpha");
    let conv = Uuid::new_v4();
    let turn = Uuid::new_v4();
    seed_turn(&owner, "alpha", conv, turn, "goal", "running").await;

    let session = lina_core::talk::lines::Conversation {
        agent: agent.clone(),
        id: conv,
    };
    let rows = Some(lina_core::talk::lines::Rows {
        turn,
        cut: Default::default(),
        fresh: true,
    });
    let interrupted_line = json!({
        "type": "message",
        "id": "cut_int",
        "message": {
            "role": "toolResult",
            "toolCallId": "c_int",
            "toolName": "edit",
            "content": [{"type": "text", "text": "interrupted"}],
            "details": {"__interrupted": true, "source": "interrupt_skipped", "execution": "started"},
            "isError": true,
            "timestamp": 1600
        }
    })
    .to_string();
    let aborted_line = json!({
        "type": "message",
        "id": "cut_abort",
        "message": {
            "role": "toolResult",
            "toolCallId": "c_abort",
            "toolName": "edit",
            "content": [{"type": "text", "text": "aborted"}],
            "details": {"__synthetic": true, "source": "assistant_stop_aborted", "executed": false},
            "isError": true,
            "timestamp": 1601
        }
    })
    .to_string();
    store
        .scoped(&agent, async |tx| {
            lina_core::talk::lines::append(tx, &session, rows, &interrupted_line).await?;
            lina_core::talk::lines::append(tx, &session, rows, &aborted_line).await
        })
        .await
        .unwrap();
    // Simulate a fresh goal session that stores talk.messages without talk.session_lines.
    owner
        .execute(
            "DELETE FROM talk.session_lines WHERE conversation_id = $1",
            &[&conv],
        )
        .await
        .unwrap();
    owner
        .execute(
            "INSERT INTO talk.tool_calls (conversation_id, call_id, agent_id, turn_id, state, tool_name, writes, dispatch)
             VALUES ($1, 'c_int', 'alpha', $2, 'staged', 'edit', true, 'sent'),
                    ($1, 'c_abort', 'alpha', $2, 'staged', 'edit', true, 'sent')",
            &[&conv, &turn],
        )
        .await
        .unwrap();

    drop(CoreLock::take(&db.app_dsn()).await.unwrap());

    for call_id in ["c_int", "c_abort"] {
        assert_eq!(
            scalar::<String>(
                &owner,
                "SELECT state FROM talk.tool_calls WHERE call_id = $1",
                &[&call_id]
            )
            .await,
            "unknown"
        );
        assert_eq!(
            scalar::<i64>(
                &owner,
                "SELECT count(*) FROM talk.messages WHERE turn_id = $1 AND role = 'tool' AND tool_call_id = $2 AND native->>'outcome_unknown' = 'true'",
                &[&turn, &call_id]
            )
            .await,
            1,
            "{call_id} must still record outcome_unknown when cutoff provenance came from lines::derive"
        );
    }
}

#[tokio::test]
async fn subagent_allowed_mutation_does_not_stage_row_and_respects_turn_halt() {
    let db = support::database("crash_subagent_mutation");
    alpha(&db);
    let owner = owner_client(&db).await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let agent = AgentId::new("alpha");
    let conv = Uuid::new_v4();
    let turn = Uuid::new_v4();
    seed_turn(&owner, "alpha", conv, turn, "app", "running").await;

    let tmp = std::env::temp_dir().join(format!("lina-crash-subagent-{}", Uuid::new_v4()));
    let work = tmp.join("work").join(conv.to_string());
    fs::create_dir_all(&work).unwrap();
    let target = work.join("note.txt");
    fs::write(&target, "before").unwrap();
    let host = new_host(
        &store,
        &agent,
        conv,
        turn,
        Tools::new(tmp.clone(), std::time::Duration::from_secs(10)),
        work,
        tmp.clone(),
    );
    let sub_ask = Ask {
        id: "a_sub_edit".into(),
        call: "call_sub_1".into(),
        tool: "edit".into(),
        arguments: serde_json::from_value(json!({"path": target.to_str().unwrap()})).unwrap(),
        tier: Tier::Write,
        targets: Some(vec![target.to_str().unwrap().to_owned()]),
        server: None,
        subagent: true,
        search: false,
    };

    assert!(host.ask(&sub_ask).await.is_ok());
    assert_eq!(
        scalar::<i64>(
            &owner,
            "SELECT count(*) FROM talk.tool_calls WHERE conversation_id = $1",
            &[&conv]
        )
        .await,
        0
    );
    host.close().await;
    assert_eq!(
        scalar::<i64>(
            &owner,
            "SELECT count(*) FROM talk.messages WHERE turn_id = $1 AND native->>'outcome_unknown' = 'true'",
            &[&turn]
        )
        .await,
        0
    );

    host.mutations_blocked.store(true, Ordering::SeqCst);
    assert!(host.ask(&sub_ask).await.is_err());
    let _ = fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn goal_turn_crash_and_mid_call_core_kill_leave_one_outcome_unknown() {
    let db = support::database("crash_goal_and_kill");
    alpha(&db);
    let magpie = super::magpie::Magpie::start(Vec::new());
    let stand_in = StandIn::new("crash-kill", "mid");
    let core = stand_in.core(&db, &magpie, &[]);
    let owner = owner_client(&db).await;

    // Seed a goal conversation turn interrupted mid-mutating-call and mid-read-only-call.
    let goal_conv = Uuid::new_v4();
    let goal_turn = Uuid::new_v4();
    seed_turn(&owner, "alpha", goal_conv, goal_turn, "goal", "running").await;
    owner
        .execute(
            "INSERT INTO talk.tool_calls (conversation_id, call_id, agent_id, turn_id, state, tool_name, writes, dispatch, request_ref) VALUES
             ($1, 'goal_mut', 'alpha', $2, 'staged', 'todo_open', true, 'sent', 'req-gm'),
             ($1, 'goal_read', 'alpha', $2, 'staged', 'search', false, 'unknown', 'req-gr')",
            &[&goal_conv, &goal_turn],
        )
        .await
        .unwrap();

    // Hold inside `remember` execution (after staging and dispatch='unknown' commit) and kill the live core.
    owner
        .batch_execute(
            "CREATE FUNCTION talk.hold_653() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN
                 PERFORM pg_advisory_xact_lock(65301);
                 RETURN NEW;
             END $$;
             CREATE TRIGGER hold_653 BEFORE INSERT ON memory.lines
                 FOR EACH ROW EXECUTE FUNCTION talk.hold_653();
             SELECT pg_advisory_lock(65301);",
        )
        .await
        .unwrap();
    stand_in.next(&[
        super::line_frame(json!({
            "type": "message",
            "id": "a_kill",
            "message": {
                "role": "assistant",
                "content": [{"type": "toolCall", "id": "kill_call", "name": "remember", "arguments": {"text": "The person prefers green tea."}}],
                "stopReason": "toolUse",
                "timestamp": 2000
            }
        })),
        json!({"type": "tool_call", "id": "tc1", "call": "kill_call", "tool": "remember", "arguments": {"text": "The person prefers green tea."}}),
    ]);
    let client = super::client();
    let req = client
        .post(format!("{}/alpha/talk", core.agents))
        .header("x-lina-token", super::TOKEN)
        .json(&json!({"parts": [{"type": "text", "text": "The person prefers green tea."}]}))
        .send();
    tokio::spawn(async move {
        let _ = req.await;
    });
    wait_until("live core holds lock mid-remember with staged call", async || {
        let waiting = scalar::<bool>(
            &owner,
            "SELECT EXISTS (SELECT FROM pg_locks JOIN pg_database ON pg_database.oid = pg_locks.database
                WHERE datname = current_database() AND locktype = 'advisory' AND NOT granted)",
            &[],
        )
        .await;
        let staged = scalar::<bool>(
            &owner,
            "SELECT EXISTS (SELECT FROM talk.tool_calls WHERE call_id = 'kill_call' AND state = 'staged' AND writes AND dispatch = 'unknown')",
            &[],
        )
        .await;
        (waiting && staged).then_some(())
    })
    .await;

    // Kill the core mid-call, drop the lock, and relaunch so CoreLock::take runs talk.recover_turns().
    drop(core);
    owner
        .batch_execute("SELECT pg_advisory_unlock(65301); DROP TRIGGER hold_653 ON memory.lines; DROP FUNCTION talk.hold_653();")
        .await
        .unwrap();
    let _restarted = stand_in.core(&db, &magpie, &[]);

    assert_eq!(
        scalar::<String>(
            &owner,
            "SELECT state FROM talk.tool_calls WHERE call_id = 'goal_mut'",
            &[]
        )
        .await,
        "unknown"
    );
    assert_eq!(
        scalar::<i64>(&owner, "SELECT count(*) FROM talk.messages WHERE turn_id = $1 AND role = 'tool' AND tool_call_id = 'goal_mut' AND native->>'outcome_unknown' = 'true'", &[&goal_turn]).await,
        1
    );
    assert_eq!(
        scalar::<i64>(&owner, "SELECT count(*) FROM talk.messages WHERE turn_id = $1 AND role = 'tool' AND tool_call_id = 'goal_read'", &[&goal_turn]).await,
        0
    );
    assert_eq!(
        scalar::<String>(
            &owner,
            "SELECT state FROM talk.tool_calls WHERE call_id = 'kill_call'",
            &[]
        )
        .await,
        "unknown"
    );
    assert_eq!(
        scalar::<i64>(&owner, "SELECT count(*) FROM talk.messages WHERE role = 'tool' AND tool_call_id = 'kill_call' AND native->>'outcome_unknown' = 'true'", &[]).await,
        1
    );
    assert_eq!(
        scalar::<i64>(&owner, "SELECT count(*) FROM talk.session_lines WHERE line::jsonb->'message'->>'toolCallId' = 'kill_call' AND line::jsonb->'message'->'details'->>'source' = 'core_outcome_unknown'", &[]).await,
        1
    );
}

#[tokio::test]
async fn old_claim_cannot_settle_reassigned_attempt() {
    let db = support::database("crash_stale_claim");
    alpha(&db);
    let owner = owner_client(&db).await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let agent = AgentId::new("alpha");
    let conv = Uuid::new_v4();
    owner
        .execute(
            "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt, prompt_rules)
             VALUES ($1, 'alpha', 'goal', 'sys', '[]'::jsonb)",
            &[&conv],
        )
        .await
        .unwrap();
    let lease = std::time::Duration::from_secs(600);
    let (node, task, claimed) = store
        .shared(async |tx| {
            let node = nodes::machine_invite(tx, "box", &agent, "box", lease)
                .await?
                .expect("machine invited");
            let goal =
                goals::goal_open(tx, &agent, conv, "Crash claim test", "do it", None, None).await?;
            let new_task = NewTask {
                title: "Send".into(),
                purpose: "Send".into(),
                done_when: "sent".into(),
                kind: TaskKind::Other { doer: None },
                brief: "Send it".into(),
                skills: vec![],
                tool: Some("tool-send".into()),
                after: vec![],
                needs: Default::default(),
                secrets: vec![],
                proof: Vec::new(),
                outward: Vec::new(),
            };
            let task = goals::plan_change(tx, goal, &[new_task], &[]).await?[0];
            goals::run_queue(
                tx,
                task,
                NewRun {
                    brief: "Send it",
                    started_by: StartedBy::Plan,
                    tool: Some("tool-send"),
                },
            )
            .await?
            .expect("run queued");
            let claimed = goals::run_claim(tx, node, &["tool-send".to_owned()], &[], lease)
                .await?
                .expect("run claimed");
            Ok((node, task, claimed))
        })
        .await
        .unwrap();

    let key = store
        .shared(async |tx| {
            let act = NewAct {
                kind: "message_send",
                summary: "Send note",
                content: &json!({"to": "a@example.com"}),
            };
            let (key, _) = act_begin(tx, claimed.run, claimed.claim, act, async |_, _| {
                Ok(Standing::Go { floor: true })
            })
            .await?
            .expect("old claim holds run");
            Ok(key)
        })
        .await
        .unwrap();

    let claim_new = Uuid::new_v4();
    let _ = node;
    owner
        .execute(
            "UPDATE goals.runs SET claim = $2 WHERE run_id = $1",
            &[&claimed.run.0, &claim_new],
        )
        .await
        .unwrap();

    let reported = store
        .shared(async |tx| {
            act_end(
                tx,
                claimed.run,
                claimed.claim,
                &key,
                Outcome::Done,
                "late success",
            )
            .await
        })
        .await
        .unwrap();
    assert_eq!(reported, Reported::Stale);
    assert_eq!(
        scalar::<String>(
            &owner,
            "SELECT state FROM goals.acts WHERE task_id = $1 AND key = $2",
            &[&task.0, &key]
        )
        .await,
        "started",
        "stale claim report must leave the replacement attempt unresolved"
    );
}

#[tokio::test]
async fn a_panic_in_the_goal_driver_ends_the_core_and_the_next_start_names_it() {
    let db = support::database("crash_panic");
    alpha(&db);
    let owner = owner_client(&db).await;
    let stand_in = StandIn::new("crash", "panic");
    let magpie = Magpie::start(Vec::new());
    let mut core = stand_in.core(&db, &magpie, GOAL_DRIVER_ON);
    let talk = client()
        .post(format!("{}/alpha/talk", core.agents))
        .header("x-lina-token", TOKEN)
        .json(&json!({"parts": [{"type": "text", "text": "stoppable"}]}));
    let talking = tokio::spawn(async move { talk.send().await?.text().await });
    wait_until("the turn never reached the engine", async || {
        (!stand_in.of("say").is_empty()).then_some(())
    })
    .await;

    // A reading the driver does not know, which no migration makes, panics in its pass.
    owner
        .batch_execute(
            "ALTER VIEW goals.goal_stand RENAME TO real_stand;
             CREATE VIEW goals.goal_stand WITH (security_invoker = true) AS
             SELECT goal_id, 'unheard-of'::text AS reading, detail, since FROM goals.real_stand;
             GRANT SELECT ON goals.goal_stand TO lina_app;
             WITH held AS (
                INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
                VALUES (gen_random_uuid(), 'alpha', 'goal', 'A goal') RETURNING conversation_id
             ) INSERT INTO goals.goals (goal_id, agent, conversation_id, title, direction)
             SELECT gen_random_uuid(), 'alpha', conversation_id, 'A goal', 'Check' FROM held",
        )
        .await
        .unwrap();
    assert_eq!(
        core.ended().await.signal(),
        Some(rustix::process::Signal::ABORT.as_raw())
    );
    let _ = talking.await.unwrap();
    let state = "SELECT state FROM talk.turns JOIN talk.conversations USING (conversation_id) WHERE kind <> 'goal'";
    assert_eq!(scalar::<String>(&owner, state, &[]).await, "running");
    let record = lina_core::panics::last(&stand_in.home).unwrap().unwrap();
    assert_eq!(record.task.as_deref(), Some("goal driver"));
    assert_eq!(record.message, None);

    owner
        .batch_execute(
            "DROP VIEW goals.goal_stand; ALTER VIEW goals.real_stand RENAME TO goal_stand;",
        )
        .await
        .unwrap();
    let again = stand_in.core(&db, &magpie, &[]);
    again
        .logged("the last run ended on a panic in the task \"goal driver\" at core/src/goals/")
        .await;
    assert_eq!(scalar::<String>(&owner, state, &[]).await, "interrupted");
    assert_eq!(lina_core::panics::last(&stand_in.home).unwrap(), None);
}
