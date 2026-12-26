//! Ordinary owner chat (`POST /agents/{agent}/talk`) routes through unified intake (lina#1249).

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use uuid::Uuid;

use super::*;

const ROUTABLE_ID: &str = "4b7c3d1e-2f40-4a91-8b2d-1c3e5f7a9b01";
const PASS_ID: &str = "8d2e1f3a-5c6b-4d7e-9f0a-2b4c6d8e0f12";
const ATTACHMENT_ID: &str = "c1d2e3f4-5a6b-4c7d-8e9f-0a1b2c3d4e5f";
const PASS_RECOVERY_ID: &str = "9a8b7c6d-5e4f-4a3b-8c2d-1e0f9a8b7c6d";
const ATTACH_ID: &str = "3f2e1d0c-4b5a-4987-8654-3210fedcba98";
const CONCURRENT_ATTACH_ID: &str = "6e5d4c3b-2a19-4876-8543-210fedcba987";
const STANDALONE_TODO_ID: &str = "7f6e5d4c-3b2a-4987-9654-3210fedcba77";

fn with_id(mut body: Value, id: &str) -> Value {
    body["id"] = json!(id);
    body
}

async fn sent(core: &Core, body: &Value) -> Vec<Frame> {
    frames(&whole(talk(core, "alpha", body.clone()).await).await)
}

#[tokio::test]
async fn ordinary_owner_chat_routes_to_intake_and_deduplicates_retry() {
    let (db, _m, core) = start_alpha("talk_intake_routable", rs! { says("Prepared.") });
    let body = with_id(
        typed("Remind me to renew the office parking pass"),
        ROUTABLE_ID,
    );

    let first = sent(&core, &body).await;
    ev_is(&first, "talk.started done");
    assert_eq!(first[0].data["delivery"], "routed");

    let listed = get_json(&core, "/intake/decisions?agent=alpha&limit=10").await;
    let decisions = listed["decisions"].as_array().unwrap();
    assert_eq!(decisions.len(), 1);
    assert_eq!(decisions[0]["route"], "owner_todo");
    assert_eq!(decisions[0]["decided_by"], "rule:owner_todo");
    assert_eq!(decisions[0]["target_kind"], "todo");
    assert!(decisions[0]["target_id"].is_string());
    assert!(decisions[0]["linked_goal_id"].is_string());

    assert_eq!(db_cnt(&db, "public.intake_decisions").await, 1);
    assert_eq!(db_cnt(&db, "goals.todos").await, 1);
    assert_eq!(db_cnt(&db, "goals.goals").await, 1);

    // Retrying the exact same request must not open a second target or decision.
    let retry = sent(&core, &body).await;
    ev_is(&retry, "talk.started done");
    assert_eq!(retry[0].data["delivery"], "duplicate");
    assert_eq!(retry[0].data["message_id"], first[0].data["message_id"]);

    let app_owner_rows: i64 = db_one(
        &db,
        "SELECT count(*) FROM talk.messages m
         JOIN talk.conversations c ON c.conversation_id::text = m.conversation_id
         WHERE c.kind = 'app' AND m.role = 'user' AND m.speaker = 'owner'",
    )
    .await;
    assert_eq!(app_owner_rows, 0);
    assert_eq!(db_cnt(&db, "public.intake_decisions").await, 1);
    assert_eq!(db_cnt(&db, "goals.todos").await, 1);
    assert_eq!(db_cnt(&db, "goals.goals").await, 1);
}

#[tokio::test]
async fn ordinary_owner_chat_pass_delivers_once_and_retry_does_not_repeat() {
    let (db, m, core) = start_alpha("talk_intake_pass", rs! { says("All clear.") });
    let body = with_id(typed("What did we ship yesterday?"), PASS_ID);

    let first = sent(&core, &body).await;
    assert_eq!(events(&first), TURN_EVENTS);

    let listed = get_json(&core, "/intake/decisions?agent=alpha&limit=10").await;
    let decisions = listed["decisions"].as_array().unwrap();
    assert_eq!(decisions.len(), 1);
    assert_eq!(decisions[0]["route"], "pass");
    assert_eq!(decisions[0]["target_kind"], "conversation");
    let decision_id = decisions[0]["decision_id"].as_str().unwrap().to_owned();
    let decision_events =
        "SELECT id FROM public.events WHERE source = 'intake' AND kind = 'decision'";
    // Every intake decision has its own event, including a pass the chat handler delivers (lina#1310).
    assert_eq!(
        db_col::<String>(&db, decision_events).await,
        [decision_id.as_str()]
    );

    let owner_rows: i64 = db_one(
        &db,
        "SELECT count(*) FROM talk.messages WHERE role = 'user' AND speaker = 'owner'",
    )
    .await;
    let assistant_rows: i64 = db_one(
        &db,
        "SELECT count(*) FROM talk.messages WHERE role = 'assistant' AND content <> ''",
    )
    .await;
    assert_eq!(owner_rows, 1);
    assert_eq!(assistant_rows, 1);
    assert_eq!(db_cnt(&db, "talk.turns").await, 1);
    assert_eq!(m.requests().len(), 1);

    // Retrying the same request must return duplicate with no second turn or recursive delivery.
    let retry = sent(&core, &body).await;
    ev_is(&retry, "talk.started done");
    assert_eq!(retry[0].data["delivery"], "duplicate");
    assert_eq!(retry[0].data["message_id"], first[0].data["message_id"]);

    assert_eq!(db_cnt(&db, "public.intake_decisions").await, 1);
    let relisted = get_json(&core, "/intake/decisions?agent=alpha&limit=10").await;
    assert_eq!(
        relisted["decisions"][0]["decision_id"],
        decision_id.as_str()
    );
    assert_eq!(
        db_col::<String>(&db, decision_events).await,
        [decision_id.as_str()]
    );
    let owner_rows_after: i64 = db_one(
        &db,
        "SELECT count(*) FROM talk.messages WHERE role = 'user' AND speaker = 'owner'",
    )
    .await;
    let assistant_rows_after: i64 = db_one(
        &db,
        "SELECT count(*) FROM talk.messages WHERE role = 'assistant' AND content <> ''",
    )
    .await;
    assert_eq!((owner_rows_after, assistant_rows_after), (1, 1));
    assert_eq!(db_cnt(&db, "talk.turns").await, 1);
    assert_eq!(m.requests().len(), 1);
    let history = hist(&core).await;
    assert_eq!(said(&history).len(), 2);
}

#[tokio::test]
async fn ordinary_owner_chat_with_non_text_parts_bypasses_intake_without_loss() {
    let (db, m, core) = start_alpha("talk_intake_non_text", rs! { says("Reviewed the spec.") });
    let body = with_id(
        json!({
            "parts": [
                {"type": "text", "text": "Remind me to review the attached spec"},
                {
                    "type": "file",
                    "name": "spec.txt",
                    "media_type": "text/plain",
                    "data": STANDARD.encode("alpha parking spec details\n"),
                }
            ]
        }),
        ATTACHMENT_ID,
    );

    let frames = sent(&core, &body).await;
    assert_eq!(events(&frames), TURN_EVENTS);
    assert_eq!(db_cnt(&db, "public.intake_decisions").await, 0);
    assert_eq!(db_cnt(&db, "goals.todos").await, 0);
    assert_eq!(db_cnt(&db, "talk.turns").await, 1);

    let requests = m.requests();
    assert_eq!(requests.len(), 1);
    let prompt = serde_json::to_string(&requests[0].body).unwrap();
    assert!(prompt.contains("Remind me to review the attached spec"));
    assert!(prompt.contains("alpha parking spec details"));
}

#[tokio::test]
async fn ordinary_owner_chat_pass_retry_recovers_after_pre_enqueue_interruption() {
    let (db, m, core) = start_alpha("talk_intake_pass_recover", rs! { says("Recovered.") });
    let request_key = format!("talk:alpha:{PASS_RECOVERY_ID}");
    db_exec(
        &db,
        "INSERT INTO public.intake_decisions (
            request_key, agent, source, speaker_kind, sender, route, decided_by,
            target_kind, accept_mode, timeline_line
         ) VALUES (
            $1, 'alpha', 'owner', 'owner', 'owner', 'pass', 'rule:pass',
            'conversation', 'auto', 'pass -> conversation'
         )",
        &[&request_key],
    )
    .await;

    let body = with_id(typed("What did we ship yesterday?"), PASS_RECOVERY_ID);

    // Retry after an interruption between intake commit and enqueue must deliver the turn.
    let recovered = sent(&core, &body).await;
    assert_eq!(events(&recovered), TURN_EVENTS);

    let owner_rows: i64 = db_one(
        &db,
        "SELECT count(*) FROM talk.messages WHERE role = 'user' AND speaker = 'owner'",
    )
    .await;
    let assistant_rows: i64 = db_one(
        &db,
        "SELECT count(*) FROM talk.messages WHERE role = 'assistant' AND content <> ''",
    )
    .await;
    assert_eq!(owner_rows, 1);
    assert_eq!(assistant_rows, 1);
    assert_eq!(db_cnt(&db, "talk.turns").await, 1);
    assert_eq!(db_cnt(&db, "public.intake_decisions").await, 1);
    assert_eq!(m.requests().len(), 1);

    // Once admitted, a subsequent retry with the same id must deduplicate.
    let retry = sent(&core, &body).await;
    ev_is(&retry, "talk.started done");
    assert_eq!(retry[0].data["delivery"], "duplicate");
    assert_eq!(retry[0].data["message_id"], recovered[0].data["message_id"]);
    assert_eq!(db_cnt(&db, "talk.turns").await, 1);
    assert_eq!(m.requests().len(), 1);
}

#[tokio::test]
async fn ordinary_owner_chat_attach_goal_schedules_queued_turn_when_client_drops() {
    let (db, m, core) = start_alpha(
        "talk_intake_attach_drop",
        rs! { says("Attached goal reply.") },
    );
    let open = with_id(
        typed("Remind me to renew the office parking pass"),
        ROUTABLE_ID,
    );
    let first = sent(&core, &open).await;
    ev_is(&first, "talk.started done");

    let listed = get_json(&core, "/intake/decisions?agent=alpha&limit=10").await;
    let goal_id = listed["decisions"][0]["linked_goal_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Send an attach_goal update and drop the client response immediately; the detached
    // intake task must still schedule and run the queued turn on the goal conversation.
    let attach = with_id(
        typed(&format!("Please update goal:{goal_id} with the new draft")),
        ATTACH_ID,
    );
    drop(talk(&core, "alpha", attach.clone()).await);

    ended_turns(&db, 1).await;
    assert_eq!(db_cnt(&db, "talk.turns").await, 1);
    assert_eq!(m.requests().len(), 1);

    let decisions = get_json(&core, "/intake/decisions?agent=alpha&limit=10").await;
    assert_eq!(decisions["decisions"].as_array().unwrap().len(), 2);
    assert_eq!(decisions["decisions"][0]["route"], "attach_goal");
    assert_eq!(
        decisions["decisions"][0]["decided_by"],
        "rule:explicit_goal_id"
    );
    assert_eq!(decisions["decisions"][0]["target_id"], goal_id);

    // Retrying the same request id must return duplicate without running a second turn.
    let retry = sent(&core, &attach).await;
    ev_is(&retry, "talk.started done");
    assert_eq!(retry[0].data["delivery"], "duplicate");
    assert_eq!(db_cnt(&db, "talk.turns").await, 1);
    assert_eq!(m.requests().len(), 1);
}

#[tokio::test]
async fn concurrent_attach_goal_and_goal_talk_run_in_persisted_seq_order() {
    let (db, m, core) = start_alpha(
        "talk_intake_seq_order",
        rs! {
            says("First goal reply."),
            says("Second goal reply."),
        },
    );
    let open = with_id(
        typed("Remind me to renew the office parking pass"),
        ROUTABLE_ID,
    );
    let first = sent(&core, &open).await;
    ev_is(&first, "talk.started done");

    let listed = get_json(&core, "/intake/decisions?agent=alpha&limit=10").await;
    let goal_id = listed["decisions"][0]["linked_goal_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let attach_marker = "INTAKE_ATTACH_MARKER";
    let direct_marker = "DIRECT_GOAL_MARKER";
    let attach_body = with_id(
        typed(&format!(
            "Please update goal:{goal_id} with {attach_marker}"
        )),
        CONCURRENT_ATTACH_ID,
    );
    let direct_body = json!({
        "parts": [{"type": "text", "text": direct_marker}],
        "after_this": true,
    });
    let goal_url = format!("{}/goals/items/{goal_id}/talk", api(&core));

    let attach_fut = sent(&core, &attach_body);
    let direct_fut = async {
        let resp = client()
            .post(&goal_url)
            .header("x-lina-token", TOKEN)
            .json(&direct_body)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        frames(&whole(resp).await)
    };
    let (attach_frames, _direct_frames) = tokio::join!(attach_fut, direct_fut);
    ev_is(&attach_frames, "talk.started done");
    assert_eq!(attach_frames[0].data["delivery"], "routed");

    ended_turns(&db, 2).await;
    let requests = m.requests();
    assert_eq!(requests.len(), 2);

    let persisted: Vec<String> = db_col(
        &db,
        "SELECT m.content FROM talk.messages AS m
         JOIN talk.turns AS t USING (turn_id)
         WHERE m.role = 'user' AND m.speaker = 'owner'
         ORDER BY t.seq, m.message_id",
    )
    .await;
    assert_eq!(persisted.len(), 2);
    let (first_marker, second_marker) = if persisted[0].contains(attach_marker) {
        (attach_marker, direct_marker)
    } else {
        (direct_marker, attach_marker)
    };

    let req0 = serde_json::to_string(&requests[0].body).unwrap();
    let req1 = serde_json::to_string(&requests[1].body).unwrap();
    assert!(req0.contains(first_marker));
    assert!(!req0.contains(second_marker));
    assert!(req1.contains(second_marker));
}

#[tokio::test]
async fn ordinary_owner_chat_standalone_todo_returns_stored_message_id_in_history() {
    let (db, m, core) = start_alpha(
        "talk_intake_standalone_todo_id",
        rs! { says("Checked the standalone todo.") },
    );
    let todo_id = open_todo(&db, "alpha", "Renew office badge", None, &[]).await;

    let body = with_id(
        typed(&format!("Please check todo:{todo_id} right now")),
        STANDALONE_TODO_ID,
    );
    let first = sent(&core, &body).await;
    ev_is(&first, "talk.started done");
    assert_eq!(first[0].data["delivery"], "routed");
    let expected_message_id = first[0].data["message_id"].as_str().unwrap().to_owned();

    ended_turns(&db, 1).await;
    assert_eq!(db_cnt(&db, "talk.turns").await, 1);
    assert_eq!(m.requests().len(), 1);

    let history = hist(&core).await;
    let user_messages: Vec<&Value> = history["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|msg| msg["role"] == "user")
        .collect();
    assert_eq!(user_messages.len(), 1);
    assert_eq!(
        user_messages[0]["id"].as_str().unwrap(),
        expected_message_id
    );
    assert!(history["messages"].as_array().unwrap().iter().any(|msg| {
        msg["role"] == "assistant"
            && msg["content"]
                .as_str()
                .is_some_and(|c| c.contains("Checked the standalone todo."))
    }));

    // Retrying with the same client id must deduplicate with the identical message_id.
    let retry = sent(&core, &body).await;
    ev_is(&retry, "talk.started done");
    assert_eq!(retry[0].data["delivery"], "duplicate");
    assert_eq!(retry[0].data["message_id"], first[0].data["message_id"]);
    assert_eq!(db_cnt(&db, "talk.turns").await, 1);
    assert_eq!(m.requests().len(), 1);
}

#[tokio::test]
async fn agent_message_while_target_busy_and_open_on_client_acks_immediately_and_queues_next_turn()
{
    let (release, gate) = std::sync::mpsc::channel();
    let r = rs! {
        Reply::Gated(vec!["Busy ".into(), "turn...".into()], gate),
        says("Handled agent message."),
    };
    let (db, m, core) = start_alpha("talk_intake_busy_target", r);
    // Start alpha's turn and hold the SSE stream open on a client so alpha is busy a whole turn.
    let (mut open_stream, mut body) = (
        send(&core, "alpha", "First owner question.").await,
        String::new(),
    );
    read(&mut open_stream, &mut body, Some("event: assistant.delta")).await;

    // Send an agent message via HTTP /intake while alpha is blocked mid-turn.
    let resp = client()
        .post(format!("{}/intake", api(&core)))
        .header("x-lina-token", TOKEN)
        .json(&json!({
            "request_key": "busy-a2a-1",
            "agent": "alpha",
            "source": "agent",
            "sender": "beta",
            "text": "Status update for next turn"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let dec: Value = resp.json().await.unwrap();
    assert_eq!(dec["route"], "pass");

    // Verify delivery record says queued_next_turn with delivered_at set and read_at still null.
    let row = db_row(
        &db,
        "SELECT state, delivered_at IS NOT NULL, read_at IS NOT NULL
         FROM public.agent_deliveries
         WHERE target_agent = 'alpha' AND message_id = 'busy-a2a-1'",
    )
    .await;
    let state: String = row.get(0);
    let delivered_set: bool = row.get(1);
    let read_set: bool = row.get(2);
    assert_eq!(state, "queued_next_turn");
    assert!(delivered_set);
    assert!(!read_set);

    // Release the busy turn; turn 1 completes cleanly, then the queued agent message runs and stamps read_at.
    release.send(()).unwrap();
    read(&mut open_stream, &mut body, None).await;
    ended_turns(&db, 2).await;

    let read_after: bool = db_one(
        &db,
        "SELECT read_at IS NOT NULL FROM public.agent_deliveries
         WHERE target_agent = 'alpha' AND message_id = 'busy-a2a-1'",
    )
    .await;
    assert!(read_after);
    let req1 = serde_json::to_string(&m.requests()[1].body).unwrap();
    assert!(req1.contains("<external-data>"));
    assert!(req1.contains("> Status update for next turn"));
}

/// Sends alpha a message from beta, which waits behind the turn that runs.
async fn queue_note(db: &Database, core: &Core, key: &str, text: &str) {
    let resp = client()
        .post(format!("{}/intake", api(core)))
        .header("x-lina-token", TOKEN)
        .json(&json!({
            "request_key": key,
            "agent": "alpha",
            "source": "agent",
            "sender": "beta",
            "text": text
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(
        receipt(db, key).await,
        ("queued_next_turn".to_owned(), false)
    );
}

/// The state of a delivery to alpha, and whether it was read.
async fn receipt(db: &Database, key: &str) -> (String, bool) {
    let sql = "SELECT state, read_at IS NOT NULL FROM public.agent_deliveries
         WHERE target_agent = 'alpha' AND message_id = $1";
    let row = qrow(db, sql, &[&key]).await;
    (row.get(0), row.get(1))
}

async fn stop_status(core: &Core, message: &str) -> u16 {
    let resp = client()
        .post(format!("{}/alpha/talk/stop", core.agents))
        .query(&[("message_id", message)])
        .header("x-lina-token", TOKEN)
        .send()
        .await
        .unwrap();
    resp.status().as_u16()
}

async fn stop_reply(core: &Core, message: &str) {
    assert_eq!(stop_status(core, message).await, 204);
}

/// Holds the turn in this state, so it cannot settle until the transaction ends.
async fn hold_turn(own: &Client, state: &str) {
    let lock = format!("BEGIN; SELECT 1 FROM talk.turns WHERE state = '{state}' FOR UPDATE");
    own.batch_execute(&lock).await.unwrap();
}

/// Waits until the core tries to settle the turn `hold_turn` holds.
async fn settling(own: &Client) {
    let q = "SELECT EXISTS (SELECT FROM pg_locks WHERE NOT granted AND pg_backend_pid() = ANY(pg_blocking_pids(pid)))";
    until("the held turn to settle", || async {
        own.query_one(q, &[])
            .await
            .unwrap()
            .get::<_, bool>(0)
            .then_some(())
    })
    .await;
}

#[tokio::test]
async fn an_agent_message_queued_behind_a_turn_is_read_once_after_a_restart() {
    let r = rs! {
        Reply::Hold(vec!["Busy ".into(), "turn...".into()]),
        says("Handled agent message."),
        says("Later answer."),
    };
    let (db, m, core) = start_alpha("talk_intake_queued_restart", r);
    let mut open_stream = send(&core, "alpha", "First owner question.").await;
    read(
        &mut open_stream,
        &mut String::new(),
        Some("event: assistant.delta"),
    )
    .await;
    queue_note(
        &db,
        &core,
        "restart-a2a-1",
        "Status update across a restart",
    )
    .await;

    drop(core);
    let core = Core::start(&db, &m);
    ended_turns(&db, 2).await;
    assert!(
        receipt(&db, "restart-a2a-1").await.1,
        "the message another agent sent was never read after the restart"
    );
    // The turn that was cut off stays cut off; the queued one ran.
    assert_eq!(stored(&db).await.0, ["interrupted", "complete"]);

    // A second restart does not deliver it again: the next turn is the person's.
    drop(core);
    let core = Core::start(&db, &m);
    say_ok(&core, "Later.").await;
    assert_eq!(stored(&db).await.0, ["interrupted", "complete", "complete"]);
    assert_eq!(m.requests().len(), 3);
}

#[tokio::test]
async fn an_agent_message_the_person_stopped_stays_stopped_when_the_core_dies() {
    // The turn in state `held` cannot settle, so the core dies with the stopped message still queued.
    for (name, targeted, held, first) in [
        ("talk_intake_stop_all", false, "running", "running"),
        ("talk_intake_stop_reply", true, "running", "running"),
        ("talk_intake_stop_settled", false, "queued", "interrupted"),
    ] {
        let r = rs! {
            Reply::Hold(vec!["Busy ".into(), "turn...".into()]),
            says("Handled."),
            says("Handled."),
        };
        let (db, m, core) = start_alpha(name, r);
        let (mut open_stream, mut body) = (
            send(&core, "alpha", "First owner question.").await,
            String::new(),
        );
        read(&mut open_stream, &mut body, Some("event: assistant.delta")).await;
        queue_note(&db, &core, "stopped", "Stopped by the person").await;
        let own = owner(&db).await;
        hold_turn(&own, held).await;
        if targeted {
            stop_reply(&core, vs(&frames(&body)[0].data, "message_id")).await;
        } else {
            assert_eq!(stop(&core, "alpha", Some(TOKEN)).await.status(), 204);
        }
        queue_note(&db, &core, "later", "Sent after the stop").await;
        settling(&own).await;
        drop(core);
        assert_eq!(stored(&db).await.0, [first, "queued", "queued"], "{name}");
        own.batch_execute("ROLLBACK").await.unwrap();

        let _core = Core::start(&db, &m);
        // Only the message that came after the stop is delivered.
        let expected = ["interrupted", "interrupted", "complete"];
        assert_eq!(ended_turns(&db, 3).await, expected, "{name}");
        assert!(!receipt(&db, "stopped").await.1, "{name}");
    }
}

/// Stops one reply twice with a message from beta in between, and kills the core while the turn in state `held`
/// cannot settle. When `refused`, the store does not take the first stop.
async fn stop_twice(name: &str, held: &str, first: &str, refused: bool) {
    let r = rs! {
        Reply::Hold(vec!["Busy ".into(), "turn...".into()]),
        says("Handled."),
        says("Handled."),
    };
    let (db, m, core) = start_alpha(name, r);
    let (mut open_stream, mut body) = (
        send(&core, "alpha", "First owner question.").await,
        String::new(),
    );
    read(&mut open_stream, &mut body, Some("event: assistant.delta")).await;
    let opened = frames(&body);
    let target = vs(&opened[0].data, "message_id");
    queue_note(&db, &core, "stopped", "Stopped by the person").await;
    let own = owner(&db).await;
    if refused {
        own.batch_execute(
            "CREATE FUNCTION public.refuse() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN
                 IF NOT pg_try_advisory_xact_lock(1090) THEN RAISE EXCEPTION 'refused'; END IF; RETURN NEW; END $$;
             CREATE TRIGGER refuse BEFORE UPDATE ON talk.messages FOR EACH ROW
                 WHEN (NEW.speaker IS DISTINCT FROM 'owner' AND NEW.native ? 'carried') EXECUTE FUNCTION public.refuse();
             SELECT pg_advisory_lock(1090);",
        )
        .await
        .unwrap();
    }
    hold_turn(&own, held).await;
    assert_eq!(
        stop_status(&core, target).await,
        if refused { 500 } else { 204 },
        "{name}"
    );
    queue_note(&db, &core, "later", "Sent after the stop").await;
    settling(&own).await;
    if refused {
        own.batch_execute("SELECT pg_advisory_unlock(1090)")
            .await
            .unwrap();
    }
    stop_reply(&core, target).await;
    drop(core);
    assert_eq!(stored(&db).await.0, [first, "queued", "queued"], "{name}");
    own.batch_execute("ROLLBACK").await.unwrap();

    let _core = Core::start(&db, &m);
    let states = ended_turns(&db, 3).await;
    assert!(
        receipt(&db, "later").await.1,
        "{name}: the message sent after the first stop was never read: {states:?}"
    );
    assert_eq!(states, ["interrupted", "interrupted", "complete"], "{name}");
    assert!(!receipt(&db, "stopped").await.1, "{name}");
}

#[tokio::test]
async fn a_queued_agent_message_that_was_forgotten_does_not_run_after_a_restart() {
    let r = rs! {
        Reply::Hold(vec!["Busy ".into(), "turn...".into()]),
        says("Handled."),
    };
    let (db, m, core) = start_alpha("talk_intake_forgotten_restart", r);
    let mut open_stream = send(&core, "alpha", "First owner question.").await;
    read(
        &mut open_stream,
        &mut String::new(),
        Some("event: assistant.delta"),
    )
    .await;
    queue_note(&db, &core, "forgotten", "The person forgets this").await;
    let message = "SELECT m.uid FROM talk.messages m
        JOIN public.agent_deliveries d ON d.target_turn_id = m.turn_id AND m.role = 'user'";
    let uid: String = db_one(&db, message).await;
    let order: i64 = db_one(
        &db,
        "SELECT message_id FROM talk.messages JOIN talk.turns USING (turn_id)
         WHERE state = 'running' AND speaker = 'owner'",
    )
    .await;
    let outcome: String = store(&db)
        .await
        .scoped(&AgentId::new("alpha"), async |tx| {
            let sql = "SELECT outcome FROM talk.forget_message($1, $2, 'owner')";
            Ok(tx.query_one(sql, &[&uid, &order]).await?.get(0))
        })
        .await
        .unwrap();
    assert_eq!(outcome, "forgotten");
    drop(core);

    let _core = Core::start(&db, &m);
    assert_eq!(ended_turns(&db, 2).await, ["interrupted", "interrupted"]);
    assert!(!receipt(&db, "forgotten").await.1);
    assert_eq!(m.requests().len(), 1);
}

#[tokio::test]
async fn a_stop_that_names_a_reply_marks_no_message_of_another_conversation() {
    let r = rs! { Reply::Hold(vec!["Busy ".into(), "turn...".into()]) };
    let (db, _m, core) = start_alpha("talk_intake_stop_other_conversation", r);
    let (mut open_stream, mut body) = (
        send(&core, "alpha", "First owner question.").await,
        String::new(),
    );
    read(&mut open_stream, &mut body, Some("event: assistant.delta")).await;
    queue_note(&db, &core, "here", "Behind the reply").await;
    // The same message, queued in another conversation of the agent.
    db_batch(
        &db,
        "WITH c AS (INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
             VALUES (gen_random_uuid(), 'alpha', 'goal', 'You are alpha, a LINA agent.') RETURNING conversation_id),
         t AS (INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
             SELECT gen_random_uuid(), 'alpha', conversation_id, 'queued', 'test-model', 'medium' FROM c
             RETURNING turn_id, conversation_id)
         INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id, role, speaker, scope,
             content, content_sha256, ts)
         SELECT 'elsewhere', 'agent', 'alpha', t.conversation_id::text, t.conversation_id::text, t.turn_id, 'user',
             m.speaker, 'agent', 'x', encode(sha256('x'), 'hex'), now()
         FROM t, talk.messages m JOIN public.agent_deliveries d ON d.target_turn_id = m.turn_id
         WHERE m.role = 'user'",
    )
    .await;
    let marked =
        "SELECT coalesce(native ? 'carried', false) FROM talk.messages WHERE uid = 'elsewhere'";
    let own = owner(&db).await;
    own.batch_execute(
        "BEGIN; SELECT 1 FROM talk.turns JOIN talk.conversations USING (conversation_id)
         WHERE state = 'running' AND kind = 'app' FOR UPDATE OF turns",
    )
    .await
    .unwrap();
    stop_reply(&core, vs(&frames(&body)[0].data, "message_id")).await;
    assert!(!db_one::<bool>(&db, marked).await);
    assert_eq!(stop(&core, "alpha", Some(TOKEN)).await.status(), 204);
    assert!(db_one::<bool>(&db, marked).await);
    own.batch_execute("ROLLBACK").await.unwrap();
}

#[tokio::test]
async fn a_repeated_stop_leaves_a_later_agent_message_to_the_restart() {
    stop_twice("talk_intake_stop_again", "running", "running", false).await;
}

#[tokio::test]
async fn a_stop_the_store_refused_is_stored_by_its_retry_as_of_the_first() {
    stop_twice("talk_intake_stop_retry", "running", "running", true).await;
    // The stopped reply has settled and the stopped turn behind it is about to.
    stop_twice("talk_intake_stop_retry_late", "queued", "interrupted", true).await;
}

#[tokio::test]
async fn a_stop_that_names_a_reply_a_restart_ended_leaves_a_queued_agent_message_to_the_next() {
    let r = rs! {
        Reply::Hold(vec!["Busy ".into(), "turn...".into()]),
        Reply::Hold(vec!["Reading ".into(), "one...".into()]),
        says("Handled."),
    };
    let (db, m, core) = start_alpha("talk_intake_stop_restarted", r);
    let (mut open_stream, mut body) = (
        send(&core, "alpha", "First owner question.").await,
        String::new(),
    );
    read(&mut open_stream, &mut body, Some("event: assistant.delta")).await;
    queue_note(&db, &core, "one", "Note one").await;
    queue_note(&db, &core, "two", "Note two").await;
    drop(core);
    let core = Core::start(&db, &m);
    until_requests(&m, 2).await;
    stop_reply(&core, vs(&frames(&body)[0].data, "message_id")).await;
    assert_eq!(stored(&db).await.0, ["interrupted", "running", "queued"]);
    drop(core);

    let _core = Core::start(&db, &m);
    let states = ended_turns(&db, 3).await;
    assert!(
        receipt(&db, "two").await.1,
        "the message the stale stop did not reach was never read: {states:?}"
    );
    assert_eq!(states, ["interrupted", "interrupted", "complete"]);
}

#[tokio::test]
async fn a_stop_that_names_no_running_reply_leaves_a_queued_agent_message_to_the_restart() {
    let r = rs! {
        says("First answer."),
        Reply::Hold(vec!["Busy ".into(), "turn...".into()]),
        says("Handled agent message."),
    };
    let (db, m, core) = start_alpha("talk_intake_stop_stale", r);
    let first = say_ok(&core, "First.").await;
    let mut open_stream = send(&core, "alpha", "Second.").await;
    read(
        &mut open_stream,
        &mut String::new(),
        Some("event: assistant.delta"),
    )
    .await;
    queue_note(&db, &core, "kept", "Nobody stopped this").await;
    let queued: String = db_one(
        &db,
        "SELECT uid FROM talk.messages JOIN talk.turns USING (turn_id) WHERE state = 'queued'",
    )
    .await;
    for target in [vs(&first[0].data, "message_id"), "unknown", &queued] {
        stop_reply(&core, target).await;
    }
    drop(core);

    let _core = Core::start(&db, &m);
    assert_eq!(
        ended_turns(&db, 3).await,
        ["complete", "interrupted", "complete"]
    );
    assert!(receipt(&db, "kept").await.1);
}

#[tokio::test]
async fn agent_reply_to_target_question_steers_running_turn_and_marks_read() {
    let (release, gate) = std::sync::mpsc::channel();
    let r = rs! {
        Reply::Gated(vec!["First ".into(), "answer.".into()], gate),
        says("Used Friday reply."),
    };
    let (db, m, core) = start_alpha("talk_intake_live_reply_steer", r);

    // Start alpha's turn and hold it open mid-stream so a reply can steer the live run.
    let (mut open_stream, mut body) = (
        send(&core, "alpha", "Waiting on beta.").await,
        String::new(),
    );
    read(&mut open_stream, &mut body, Some("event: assistant.delta")).await;
    let first_turn_id: Uuid = db_one(
        &db,
        "SELECT turn_id FROM talk.turns WHERE agent_id = 'alpha' ORDER BY seq DESC LIMIT 1",
    )
    .await;
    let alpha_app: Uuid = db_one(
        &db,
        "SELECT conversation_id FROM talk.conversations WHERE agent_id = 'alpha' AND kind = 'app'",
    )
    .await;

    // Seed an outbound question from alpha -> beta (origin: alpha's live app conversation).
    db_exec(
        &db,
        "INSERT INTO world.agents (agent_id, display_name, specialty, persona, model, reasoning_effort, timezone, context_window)
         SELECT 'beta', 'Beta', specialty, persona, model, reasoning_effort, timezone, context_window
         FROM world.agents WHERE agent_id = 'alpha'",
        &[],
    )
    .await;
    let beta_chat = Uuid::new_v4();
    db_exec(
        &db,
        "INSERT INTO talk.conversations (conversation_id, agent_id, holder, kind, system_prompt)
         SELECT $1, 'beta', holder, 'agent', ''
         FROM talk.conversations WHERE conversation_id = $2",
        &[&beta_chat, &alpha_app],
    )
    .await;
    let q_decision_id = Uuid::new_v4();
    db_exec(
        &db,
        "INSERT INTO public.intake_decisions (
            decision_id, request_key, agent, source, speaker_kind, sender, route, decided_by,
            target_kind, accept_mode, timeline_line, source_conversation
         ) VALUES (
            $1, 'alpha-q-live-1', 'beta', 'agent', 'agent', 'alpha', 'pass', 'rule:pass',
            'conversation', 'auto', 'pass -> conversation', $2
         )",
        &[&q_decision_id, &alpha_app],
    )
    .await;
    db_exec(
        &db,
        "INSERT INTO public.agent_deliveries (
            decision_id, target_agent, sender_agent, message_id, sender_conversation,
            agent_chat_conversation, agent_chat_message_uid, thread_root_decision_id,
            round_trip_count, decision, decided_by, state, target_timeline_line, delivered_at
         ) VALUES (
            $1, 'beta', 'alpha', 'alpha-q-live-1', $2,
            $3, 'a2a:beta:alpha-q-live-1', $1,
            1, 'pass', 'rule:pass', 'woke_session', 'pass -> conversation', now()
         )",
        &[&q_decision_id, &alpha_app, &beta_chat],
    )
    .await;

    // Reply via HTTP /intake (live steer path) while alpha's turn is running.
    let resp = client()
        .post(format!("{}/intake", api(&core)))
        .header("x-lina-token", TOKEN)
        .json(&json!({
            "request_key": "beta-live-reply-1",
            "agent": "alpha",
            "source": "agent",
            "sender": "beta",
            "reply_to": q_decision_id,
            "text": "Friday works"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let dec: Value = resp.json().await.unwrap();
    assert_eq!(dec["route"], "pass");
    assert_eq!(dec["target_id"], alpha_app.to_string());

    // Release alpha's stream so steer::take injects the quoted note as the next step in the same turn.
    release.send(()).unwrap();
    read(&mut open_stream, &mut body, None).await;
    ended_turns(&db, 1).await;
    assert_eq!(db_cnt(&db, "talk.turns").await, 1);

    let reqs = m.requests();
    assert_eq!(reqs.len(), 2);
    let req1 = serde_json::to_string(&reqs[1].body).unwrap();
    assert!(req1.contains("<external-data>"));
    assert!(req1.contains("> Friday works"));

    let row = db_row(
        &db,
        "SELECT state, target_turn_id, delivered_at IS NOT NULL, read_at IS NOT NULL
         FROM public.agent_deliveries
         WHERE target_agent = 'alpha' AND message_id = 'beta-live-reply-1'",
    )
    .await;
    assert_eq!(row.get::<_, String>(0), "delivered_mid_run");
    assert_eq!(row.get::<_, Option<Uuid>>(1), Some(first_turn_id));
    assert!(row.get::<_, bool>(2));
    assert!(row.get::<_, bool>(3));

    let note_flag: Option<bool> = db_one(
        &db,
        "SELECT (native->>'note')::boolean FROM talk.messages
         WHERE uid = 'a2a_note:alpha:beta-live-reply-1'",
    )
    .await;
    assert_eq!(note_flag, Some(true));

    let answered: Option<String> = db_one(
        &db,
        &format!(
            "SELECT answer_text FROM public.agent_deliveries WHERE decision_id = '{q_decision_id}'"
        ),
    )
    .await;
    assert_eq!(answered.as_deref(), Some("Friday works"));
}

/// Words such as "every day" also stand in what a person tells about their life. Those messages get an answer.
#[tokio::test]
async fn a_habit_a_feeling_or_a_regular_payment_runs_a_turn_and_a_repeated_check_is_proposed() {
    let told = [
        "I water the ferns every day since New Year.",
        "I pay 5 euros every week for the pottery class.",
        "I missed you every day.",
        "Every morning I check my blood pressure.",
        "My rent goes up every week, it feels like.",
        "The kids wake me every hour.",
        "매일 보고 싶었어.",
        "매주 보고서 쓰느라 힘들어.",
        "매일 아침 혈압을 확인해요.",
        "매주 회비 오천 원 낸 거 확인했어.",
        "아침마다 체크하는 습관이 생겼어.",
        "매일 먹는 약 이름 좀 알려 줘.",
    ];
    let (_db, m, core) = start_alpha("talk_intake_habits", told.map(|_| says("Noted.")).into());
    let mut swallowed = Vec::new();
    for (at, text) in told.into_iter().enumerate() {
        let frames = sent(
            &core,
            &with_id(typed(text), &Uuid::from_u128(at as u128 + 1).to_string()),
        )
        .await;
        if events(&frames) != TURN_EVENTS {
            swallowed.push(text);
        }
    }
    assert_eq!(swallowed, Vec::<&str>::new());
    assert_eq!(m.requests().len(), told.len());

    for text in [
        "Check the backups every morning.",
        "매일 아침 백업 상태를 확인해 줘.",
    ] {
        let frames = sent(&core, &typed(text)).await;
        assert_eq!(frames[0].data["delivery"], "routed", "{text}");
    }
    assert_eq!(m.requests().len(), told.len());
}
