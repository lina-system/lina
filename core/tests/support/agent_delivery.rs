use std::time::Duration;

use lina_core::goals::{self, GoalId, GoalTitle, NewTodo, OpenedBy, handoff};
use lina_core::intake::{self, DeliveryState, IntakeConfig, IntakeRequest, Route, Source};
use lina_core::model::Magpie;
use lina_core::permissions::floor::{Code, POST_PUBLISH};
use lina_core::store::{AgentId, Store};
use lina_mock_magpie::{Magpie as MockMagpie, Part, Reply};
use serde_json::json;
use uuid::Uuid;

use super::*;

fn agent_req(key: &str, target: &str, sender: &str, text: &str) -> IntakeRequest {
    IntakeRequest {
        request_key: key.into(),
        agent: target.into(),
        source: Source::Agent,
        sender: sender.into(),
        text: text.into(),
        outside: None,
        reply_to: None,
        thread_key: None,
        is_bot: false,
        kind: None,
        size: None,
    }
}

async fn seed_app_conv(store: &Store, agent: &str) -> Uuid {
    let config = IntakeConfig::default();
    let conv = intake::receive(
        store,
        &owner_req(&format!("seed-{agent}"), agent, "Hello"),
        &config,
    )
    .await
    .unwrap()
    .target_id
    .unwrap();
    let id = AgentId::new(agent);
    store
        .scoped(&id, async |tx| {
            tx.execute(
                "UPDATE talk.turns SET state = 'complete', ended_at = now()
                 WHERE conversation_id = $1 AND state IN ('queued', 'running')",
                &[&conv],
            )
            .await?;
            Ok(())
        })
        .await
        .unwrap();
    conv
}

async fn seed_goal(store: &Store, owner: &str, title: &str) -> (GoalId, Uuid) {
    let agent = AgentId::new(owner);
    store
        .scoped(&agent, async |tx| {
            let taker = handoff::taker(tx, &agent).await?.unwrap();
            let goal = handoff::hand(
                tx,
                &taker,
                handoff::Handed {
                    title: GoalTitle::parse(title).unwrap(),
                    direction: "Complete the synthetic goal",
                    purpose: Some("ops"),
                    area: None,
                },
            )
            .await?;
            let conv: Uuid = tx
                .query_one(
                    "SELECT conversation_id FROM goals.goals WHERE goal_id = $1",
                    &[&goal.0],
                )
                .await?
                .get(0);
            Ok((goal, conv))
        })
        .await
        .unwrap()
}

async fn delivery_for(store: &Store, id: Uuid) -> intake::AgentDelivery {
    store
        .shared(async |tx| intake::delivery_status(tx, id).await)
        .await
        .unwrap()
        .expect("delivery row must exist")
}

async fn turn_count(store: &Store, agent: &str, conv: Uuid) -> i64 {
    let id = AgentId::new(agent);
    store
        .scoped(&id, async |tx| {
            Ok(tx
                .query_one(
                    "SELECT count(*) FROM talk.turns WHERE agent_id = $1 AND conversation_id = $2",
                    &[&agent, &conv],
                )
                .await?
                .get(0))
        })
        .await
        .unwrap()
}

async fn owner_client(db: &support::Database) -> tokio_postgres::Client {
    let (owner, conn) = tokio_postgres::connect(&db.owner_dsn(), tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(async move {
        let _ = conn.await;
    });
    owner
}

#[tokio::test]
async fn any_session_sends_stored_once_on_agent_chat_and_acked_immediately() {
    let db = support::database(&support::store_name());
    let store = setup_agents(&db, &["alpha", "beta"]).await;
    let owner = owner_client(&db).await;
    let config = IntakeConfig::default();

    let alpha_app = seed_app_conv(&store, "alpha").await;
    let (_, alpha_goal_conv) = seed_goal(&store, "alpha", "Alpha project goal").await;
    let beta_app = seed_app_conv(&store, "beta").await;
    let beta_turns_before = turn_count(&store, "beta", beta_app).await;

    let d1 = intake::send_from(
        &store,
        &agent_req("from-main-1", "beta", "alpha", "Question from main"),
        &config,
        alpha_app,
    )
    .await
    .unwrap();
    let d2 = intake::send_from(
        &store,
        &agent_req("from-goal-1", "beta", "alpha", "Question from goal"),
        &config,
        alpha_goal_conv,
    )
    .await
    .unwrap();

    let r1 = delivery_for(&store, d1.decision_id).await;
    let r2 = delivery_for(&store, d2.decision_id).await;
    assert_eq!(r1.state, DeliveryState::WokeSession);
    assert_eq!(r2.state, DeliveryState::QueuedNextTurn);
    assert!(r1.delivered_at.is_some() && r2.delivered_at.is_some());
    assert_eq!(r1.sender_conversation, Some(alpha_app));
    assert_eq!(r2.sender_conversation, Some(alpha_goal_conv));
    assert_eq!(r1.agent_chat_conversation, r2.agent_chat_conversation);

    let agent_chat_kind: String = owner
        .query_one(
            "SELECT kind FROM talk.conversations WHERE conversation_id = $1 AND agent_id = 'beta'",
            &[&r1.agent_chat_conversation],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(agent_chat_kind, "agent");

    let agent_chat_turns: i64 = owner
        .query_one(
            "SELECT count(*) FROM talk.turns WHERE conversation_id = $1",
            &[&r1.agent_chat_conversation],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(agent_chat_turns, 0, "agent chat itself runs no turns");

    let agent_chat_msgs: Vec<(String, String)> = owner
        .query(
            "SELECT speaker, content FROM talk.messages WHERE conversation_id = $1 ORDER BY message_id",
            &[&r1.agent_chat_conversation.to_string()],
        )
        .await
        .unwrap()
        .into_iter()
        .map(|row| (row.get(0), row.get(1)))
        .collect();
    assert_eq!(agent_chat_msgs.len(), 2);
    assert_eq!(agent_chat_msgs[0].0, "agent");
    assert!(agent_chat_msgs[0].1.contains("<external-data>"));
    assert!(agent_chat_msgs[0].1.contains("> Question from main"));
    assert!(agent_chat_msgs[1].1.contains("> Question from goal"));

    assert_eq!(
        turn_count(&store, "beta", beta_app).await,
        beta_turns_before + 2
    );
}

#[tokio::test]
async fn every_receiving_place_decision_is_recorded_with_provenance_and_routing_rules() {
    let db = support::database(&support::store_name());
    let store = setup_agents(&db, &["alpha", "beta", "operations"]).await;
    let owner = owner_client(&db).await;
    let alpha_app = seed_app_conv(&store, "alpha").await;
    let beta_app = seed_app_conv(&store, "beta").await;
    let (beta_goal, beta_goal_conv) = seed_goal(&store, "beta", "Beta owned goal").await;
    let (alpha_goal, alpha_goal_conv) = seed_goal(&store, "alpha", "Alpha owned goal").await;
    let beta_app_before = turn_count(&store, "beta", beta_app).await;
    let alpha_goal_before = turn_count(&store, "alpha", alpha_goal_conv).await;

    let beta_goal_id = beta_goal.0;
    let mock = MockMagpie::answering(move |req| {
        let body = req.body.to_string();
        let content = body.split("content:").last().unwrap_or(body.as_str());
        let reply = if content.contains("MOCK_NEW_GOAL") {
            json!({"route": "new_goal", "target_id": null, "kind": "ops", "size": "S", "reason": "new work"})
        } else if content.contains("MOCK_ATTACH_OWNED") {
            json!({"route": "attach_goal", "target_id": beta_goal_id, "kind": "ops", "size": "S", "reason": "owned goal"})
        } else if content.contains("MOCK_OWNER_TODO") {
            json!({"route": "owner_todo", "target_id": null, "kind": "ops", "size": "S", "reason": "owner task"})
        } else if content.contains("MOCK_IDEA") {
            json!({"route": "idea", "target_id": null, "kind": "other", "size": "S", "reason": "future idea"})
        } else if content.contains("MOCK_ASIDE") {
            json!({"route": "aside", "target_id": null, "kind": "other", "size": "S", "reason": "fyi only"})
        } else if content.contains("MOCK_INVALID") {
            return Reply::Named(
                "mock-intake".into(),
                vec![Part::Text("not valid json".into())],
                None,
            );
        } else {
            json!({"route": "pass", "target_id": null, "kind": "other", "size": "S", "reason": "needs main"})
        };
        Reply::Named(
            "mock-intake".into(),
            vec![Part::Text(reply.to_string())],
            None,
        )
    });
    let gateway = Magpie::new(&mock.base_url(), "synthetic-key").unwrap();
    let model_cfg = IntakeConfig {
        model_enabled: true,
        model: Some("mock-intake".into()),
        ..IntakeConfig::default()
    };
    measure(&db, Source::Agent, "mock-intake", Against::Win).await;

    // 1. new_goal -> filed, no beta main turn
    let new_goal = intake::receive_with_model(
        &store,
        &agent_req(
            "dec-new-goal",
            "beta",
            "alpha",
            "MOCK_NEW_GOAL Ship audit checklist",
        ),
        &model_cfg,
        Some(&gateway),
    )
    .await
    .unwrap();
    let rec = delivery_for(&store, new_goal.decision_id).await;
    assert_eq!(rec.decision, "new_goal");
    assert_eq!(rec.decided_by, "model:mock-intake");
    assert_eq!(rec.state, DeliveryState::Filed);
    assert_eq!(rec.filed_target_kind.as_deref(), Some("goal"));
    assert_eq!(rec.filed_target_id, new_goal.target_id);
    assert!(
        rec.status_line("UTC")
            .contains(&format!("filed -> goal:{}", new_goal.target_id.unwrap()))
    );

    // 2. attach:<owned goal> -> delivered as quoted data to beta's goal session, not main
    let attach_owned = intake::receive_with_model(
        &store,
        &agent_req(
            "dec-attach-owned",
            "beta",
            "alpha",
            "MOCK_ATTACH_OWNED update",
        ),
        &model_cfg,
        Some(&gateway),
    )
    .await
    .unwrap();
    let rec = delivery_for(&store, attach_owned.decision_id).await;
    assert_eq!(rec.decision, format!("attach:{}", beta_goal.0));
    assert_eq!(rec.decided_by, "model:mock-intake");
    assert_eq!(rec.target_conversation, Some(beta_goal_conv));
    assert_eq!(rec.state, DeliveryState::WokeSession);
    assert_eq!(turn_count(&store, "beta", beta_goal_conv).await, 1);

    // 3. attach:<other agent's goal> (by rule) -> filed only, never wakes alpha's goal or beta's main
    let attach_foreign = intake::receive(
        &store,
        &agent_req(
            "dec-attach-foreign",
            "beta",
            "alpha",
            &format!("Note on goal:{}: foreign", alpha_goal.0),
        ),
        &IntakeConfig::default(),
    )
    .await
    .unwrap();
    let rec = delivery_for(&store, attach_foreign.decision_id).await;
    assert_eq!(rec.decision, format!("attach:{}", alpha_goal.0));
    assert_eq!(rec.decided_by, "rule:explicit_goal_id");
    assert_eq!(rec.state, DeliveryState::Filed);
    assert_eq!(rec.target_conversation, None);
    assert_eq!(
        turn_count(&store, "alpha", alpha_goal_conv).await,
        alpha_goal_before
    );

    // 4. owner_todo -> filed, names todo id, no beta main turn
    let todo = intake::receive_with_model(
        &store,
        &agent_req(
            "dec-todo",
            "beta",
            "alpha",
            "MOCK_OWNER_TODO Renew parking pass",
        ),
        &model_cfg,
        Some(&gateway),
    )
    .await
    .unwrap();
    let rec = delivery_for(&store, todo.decision_id).await;
    assert_eq!(rec.decision, "owner_todo");
    assert_eq!(rec.decided_by, "model:mock-intake");
    assert_eq!(rec.state, DeliveryState::Filed);
    assert_eq!(rec.filed_target_kind.as_deref(), Some("todo"));
    assert_eq!(rec.filed_target_id, todo.target_id);
    assert!(
        rec.status_line("UTC")
            .contains(&format!("filed -> todo:{}", todo.target_id.unwrap()))
    );

    // 5. idea -> filed, no beta main turn
    let idea = intake::receive_with_model(
        &store,
        &agent_req(
            "dec-idea",
            "beta",
            "alpha",
            "MOCK_IDEA Build offline log viewer",
        ),
        &model_cfg,
        Some(&gateway),
    )
    .await
    .unwrap();
    let rec = delivery_for(&store, idea.decision_id).await;
    assert_eq!(rec.decision, "idea");
    assert_eq!(rec.decided_by, "model:mock-intake");
    assert_eq!(rec.state, DeliveryState::Filed);
    assert_eq!(rec.filed_target_kind.as_deref(), Some("idea"));

    // 6. aside -> filed with timeline line only, nothing in beta main
    let aside = intake::receive_with_model(
        &store,
        &agent_req(
            "dec-aside",
            "beta",
            "alpha",
            "MOCK_ASIDE background heartbeat",
        ),
        &model_cfg,
        Some(&gateway),
    )
    .await
    .unwrap();
    let rec = delivery_for(&store, aside.decision_id).await;
    assert_eq!(rec.decision, "aside");
    assert_eq!(rec.decided_by, "model:mock-intake");
    assert_eq!(rec.state, DeliveryState::Filed);
    assert!(rec.target_timeline_line.contains("route=aside"));
    assert_eq!(turn_count(&store, "beta", beta_app).await, beta_app_before);

    // 7. pass (and invalid model fallback -> pass) -> delivers to beta main as quoted <external-data>
    let pass_ok = intake::receive_with_model(
        &store,
        &agent_req("dec-pass", "beta", "alpha", "MOCK_PASS Need beta judgement"),
        &model_cfg,
        Some(&gateway),
    )
    .await
    .unwrap();
    let rec = delivery_for(&store, pass_ok.decision_id).await;
    assert_eq!(rec.decision, "pass");
    assert_eq!(rec.decided_by, "model:mock-intake");
    assert_eq!(rec.state, DeliveryState::WokeSession);
    assert_eq!(rec.target_conversation, Some(beta_app));

    let fallback = intake::receive_with_model(
        &store,
        &agent_req(
            "dec-fallback",
            "beta",
            "alpha",
            "MOCK_INVALID malformed output",
        ),
        &model_cfg,
        Some(&gateway),
    )
    .await
    .unwrap();
    let rec = delivery_for(&store, fallback.decision_id).await;
    assert_eq!(rec.decision, "pass");
    assert_eq!(rec.decided_by, "rule:model_fallback_pass");
    assert_eq!(rec.state, DeliveryState::QueuedNextTurn);

    let main_msgs: Vec<String> = owner
        .query(
            "SELECT content FROM talk.messages WHERE conversation_id = $1 AND role = 'user' AND speaker = 'gateway' ORDER BY message_id",
            &[&beta_app.to_string()],
        )
        .await
        .unwrap()
        .into_iter()
        .map(|row| row.get(0))
        .collect();
    assert_eq!(main_msgs.len(), 2, "only pass and fallback-pass enter main");
    for msg in &main_msgs {
        assert!(msg.contains("<external-data>"));
        assert!(!msg.contains("MOCK_NEW_GOAL"));
        assert!(!msg.contains("MOCK_OWNER_TODO"));
        assert!(!msg.contains("MOCK_IDEA"));
        assert!(!msg.contains("MOCK_ASIDE"));
    }
    let _ = alpha_app;
}

#[tokio::test]
async fn busy_target_queues_next_turn_and_only_reply_to_target_question_joins_running_turn() {
    let db = support::database(&support::store_name());
    let store = setup_agents(&db, &["alpha", "beta"]).await;
    let owner = owner_client(&db).await;
    let config = IntakeConfig::default();

    let alpha_app = seed_app_conv(&store, "alpha").await;
    let beta_app = seed_app_conv(&store, "beta").await;

    // Seed a question from beta -> alpha so alpha can reply_to a question beta asked.
    let beta_question = intake::send_from(
        &store,
        &agent_req("beta-q-1", "alpha", "beta", "Which date works?"),
        &config,
        beta_app,
    )
    .await
    .unwrap();

    // Mark beta's app turn as actively running for the whole test step.
    let running_turn_id = Uuid::new_v4();
    owner
        .execute(
            "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
             VALUES ($1, 'beta', $2, 'running', 'test-model', 'low')",
            &[&running_turn_id, &beta_app],
        )
        .await
        .unwrap();

    // 1. Non-reply message while beta is busy -> never refused, queued_next_turn, does NOT join running turn.
    let unrelated = intake::send_from(
        &store,
        &agent_req(
            "unrelated-while-busy",
            "beta",
            "alpha",
            "New unrelated question",
        ),
        &config,
        alpha_app,
    )
    .await
    .unwrap();
    let rec_unrelated = delivery_for(&store, unrelated.decision_id).await;
    assert_eq!(rec_unrelated.state, DeliveryState::QueuedNextTurn);
    assert!(rec_unrelated.delivered_at.is_some());
    assert!(rec_unrelated.read_at.is_none());
    assert_ne!(rec_unrelated.target_turn_id, Some(running_turn_id));
    let running_msgs: i64 = owner
        .query_one(
            "SELECT count(*) FROM talk.messages WHERE turn_id = $1",
            &[&running_turn_id],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(running_msgs, 0);

    // 2. Store-only send_from has no way to steer the running turn, so even reply_to durably queues the next
    //    turn instead of inserting an unread row into running_turn_id as delivered_mid_run.
    let mut reply = agent_req("reply-store-only", "beta", "alpha", "Friday works");
    reply.reply_to = Some(beta_question.decision_id);
    let reply_dec = intake::send_from(&store, &reply, &config, alpha_app)
        .await
        .unwrap();
    let rec_reply = delivery_for(&store, reply_dec.decision_id).await;
    assert_eq!(rec_reply.state, DeliveryState::QueuedNextTurn);
    assert!(rec_reply.delivered_at.is_some());
    assert!(rec_reply.read_at.is_none());
    assert_ne!(rec_reply.target_turn_id, Some(running_turn_id));
    let running_msgs_after_reply: i64 = owner
        .query_one(
            "SELECT count(*) FROM talk.messages WHERE turn_id = $1",
            &[&running_turn_id],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(running_msgs_after_reply, 0);
    let reply_turn_id = rec_reply.target_turn_id.unwrap();
    let queued_msg: String = owner
        .query_one(
            "SELECT content FROM talk.messages WHERE turn_id = $1 AND speaker = 'gateway'",
            &[&reply_turn_id],
        )
        .await
        .unwrap()
        .get(0);
    assert!(queued_msg.contains("<external-data>"));
    assert!(queued_msg.contains("> Friday works"));

    // 3. Starting the queued unrelated turn stamps its read_at.
    owner
        .execute(
            "UPDATE talk.turns SET state = 'complete', ended_at = now() WHERE turn_id = $1",
            &[&running_turn_id],
        )
        .await
        .unwrap();
    let beta = AgentId::new("beta");
    let turn_id = rec_unrelated.target_turn_id.unwrap();
    store
        .scoped(&beta, async |tx| {
            tx.execute(
                "UPDATE talk.turns SET state = 'running' WHERE turn_id = $1",
                &[&turn_id],
            )
            .await?;
            intake::mark_delivery_read(tx, turn_id).await
        })
        .await
        .unwrap();
    let rec_after = delivery_for(&store, unrelated.decision_id).await;
    assert!(rec_after.read_at.is_some());
}

#[tokio::test]
async fn idempotent_retry_same_message_id_creates_one_delivery_id() {
    let db = support::database(&support::store_name());
    let store = setup_agents(&db, &["alpha", "beta"]).await;
    let owner = owner_client(&db).await;
    let config = IntakeConfig::default();
    let alpha_app = seed_app_conv(&store, "alpha").await;
    let req = agent_req("retry-msg-1", "beta", "alpha", "Timeout retry check");

    let (a, b) = tokio::join!(
        intake::send_from(&store, &req, &config, alpha_app),
        intake::send_from(&store, &req, &config, alpha_app),
    );
    let (a, b) = (a.unwrap(), b.unwrap());
    assert_eq!(a.decision_id, b.decision_id);
    assert_ne!(a.deduplicated, b.deduplicated);

    let c = intake::send_from(&store, &req, &config, alpha_app)
        .await
        .unwrap();
    assert!(c.deduplicated);
    assert_eq!(c.decision_id, a.decision_id);

    let deliv_rows: i64 = owner
        .query_one(
            "SELECT count(*) FROM public.agent_deliveries WHERE target_agent = 'beta' AND message_id = 'retry-msg-1'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(deliv_rows, 1);

    let chat_rows: i64 = owner
        .query_one(
            "SELECT count(*) FROM talk.messages WHERE uid = 'a2a:beta:retry-msg-1'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(chat_rows, 1);
}

#[tokio::test]
async fn sender_reads_delivered_read_answered_times_and_one_line_status_from_record() {
    let db = support::database(&support::store_name());
    let store = setup_agents(&db, &["alpha", "beta"]).await;
    let config = IntakeConfig::default();
    let alpha_app = seed_app_conv(&store, "alpha").await;
    let beta_app = seed_app_conv(&store, "beta").await;

    let q = intake::send_from(
        &store,
        &agent_req("status-q-1", "beta", "alpha", "When is the review?"),
        &config,
        alpha_app,
    )
    .await
    .unwrap();
    let before_read = delivery_for(&store, q.decision_id).await;
    assert!(before_read.delivered_at.is_some());
    assert!(before_read.read_at.is_none());
    assert!(before_read.answered_at.is_none());
    assert!(before_read.status_line("UTC").starts_with("delivered at "));
    assert!(before_read.status_line("UTC").contains("(woke_session)"));

    let beta = AgentId::new("beta");
    let q_turn_id = before_read.target_turn_id.unwrap();
    store
        .scoped(&beta, async |tx| {
            tx.execute(
                "UPDATE talk.turns SET state = 'running' WHERE turn_id = $1",
                &[&q_turn_id],
            )
            .await?;
            intake::mark_delivery_read(tx, q_turn_id).await
        })
        .await
        .unwrap();

    let mut ans1 = agent_req("status-a-1", "alpha", "beta", "Thursday at 10:00");
    ans1.reply_to = Some(q.decision_id);
    let mut ans2 = agent_req("status-a-2", "alpha", "beta", "Friday at 15:00");
    ans2.reply_to = Some(q.decision_id);
    let _ = intake::send_from(&store, &ans1, &config, beta_app)
        .await
        .unwrap();
    let _ = intake::send_from(&store, &ans2, &config, beta_app)
        .await
        .unwrap();

    let cli_out = db.lina_core(&[
        "intake",
        "status",
        "beta",
        "--key",
        "status-q-1",
        "--timezone",
        "UTC",
    ]);
    let parsed: serde_json::Value = serde_json::from_str(&cli_out).unwrap();
    assert_eq!(parsed["delivery_id"], before_read.delivery_id.to_string());
    assert!(parsed["delivered_at"].is_i64());
    assert!(parsed["read_at"].is_i64());
    assert!(parsed["answered_at"].is_i64());
    assert_eq!(parsed["answer_text"], "Thursday at 10:00");
    let status_line = parsed["status_line"].as_str().unwrap();
    assert!(status_line.contains("delivered at "));
    assert!(status_line.contains("read at "));
    assert!(status_line.contains("answered at "));
    assert!(status_line.contains("Thursday at 10:00"));
    assert!(!status_line.contains("Friday at 15:00"));
}

#[tokio::test]
async fn fourth_agent_message_without_owner_is_held_logged_on_both_paths_and_owner_resets() {
    let db = support::database(&support::store_name());
    let store = setup_agents(&db, &["alpha", "beta"]).await;
    let owner = owner_client(&db).await;
    let config = IntakeConfig::default();
    let alpha_app = seed_app_conv(&store, "alpha").await;
    let beta_app = seed_app_conv(&store, "beta").await;
    let outgoing_before: i64 = owner
        .query_one("SELECT count(*) FROM public.outgoing", &[])
        .await
        .unwrap()
        .get(0);

    // Reply chain without owner message: 1, 2, 3 deliver; 4 is held.
    let m1 = intake::send_from(
        &store,
        &agent_req("loop-1", "beta", "alpha", "Round 1"),
        &config,
        alpha_app,
    )
    .await
    .unwrap();
    let mut r2 = agent_req("loop-2", "alpha", "beta", "Round 2");
    r2.reply_to = Some(m1.decision_id);
    let m2 = intake::send_from(&store, &r2, &config, beta_app)
        .await
        .unwrap();
    let mut r3 = agent_req("loop-3", "beta", "alpha", "Round 3");
    r3.reply_to = Some(m2.decision_id);
    let m3 = intake::send_from(&store, &r3, &config, alpha_app)
        .await
        .unwrap();
    let mut r4 = agent_req("loop-4", "alpha", "beta", "Round 4 must be held");
    r4.reply_to = Some(m3.decision_id);
    let alpha_turns_before_4 = turn_count(&store, "alpha", alpha_app).await;
    let m4 = intake::send_from(&store, &r4, &config, beta_app)
        .await
        .unwrap();

    assert_eq!(m4.route, Route::Aside);
    assert_eq!(m4.decided_by, "rule:loop_limit");
    assert!(m4.session_payload.is_none());
    assert_eq!(
        turn_count(&store, "alpha", alpha_app).await,
        alpha_turns_before_4
    );

    let d4 = delivery_for(&store, m4.decision_id).await;
    assert_eq!(d4.state, DeliveryState::Held);
    assert_eq!(d4.round_trip_count, 4);
    assert!(d4.delivered_at.is_none());
    assert!(d4.hold_reason.as_deref().unwrap().contains("3 round trips"));
    assert!(d4.hold_reason.as_deref().unwrap().contains("linked goal"));
    assert!(d4.target_timeline_line.contains("rule:loop_limit"));
    assert!(
        d4.sender_timeline_line
            .as_deref()
            .unwrap()
            .contains("state=held")
    );
    let held_events: Vec<String> = owner
        .query(
            "SELECT id FROM public.events WHERE source = 'intake' AND kind = 'delivery_held' ORDER BY id",
            &[],
        )
        .await
        .unwrap()
        .into_iter()
        .map(|row| row.get(0))
        .collect();
    assert_eq!(
        held_events,
        vec![
            format!("alpha:{}", d4.delivery_id),
            format!("beta:{}", d4.delivery_id),
        ]
    );
    let outgoing_after: i64 = owner
        .query_one("SELECT count(*) FROM public.outgoing", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(
        outgoing_after, outgoing_before,
        "held message asks owner nothing"
    );

    // Thread reset when owner sends a message on the thread_key.
    for i in 1..=3 {
        let mut req = agent_req(
            &format!("thr-a-{i}"),
            if i % 2 == 1 { "beta" } else { "alpha" },
            if i % 2 == 1 { "alpha" } else { "beta" },
            &format!("Thread turn {i}"),
        );
        req.thread_key = Some("shared-thread-1".into());
        let dec = intake::send_from(
            &store,
            &req,
            &config,
            if i % 2 == 1 { alpha_app } else { beta_app },
        )
        .await
        .unwrap();
        assert_eq!(
            delivery_for(&store, dec.decision_id).await.round_trip_count,
            i
        );
    }
    tokio::time::sleep(Duration::from_millis(20)).await;
    let mut owner_msg = owner_req("thr-owner-reset", "alpha", "Go ahead for another round");
    owner_msg.thread_key = Some("shared-thread-1".into());
    intake::receive(&store, &owner_msg, &config).await.unwrap();
    tokio::time::sleep(Duration::from_millis(20)).await;
    let mut after_owner = agent_req("thr-a-4", "beta", "alpha", "Fresh round 1");
    after_owner.thread_key = Some("shared-thread-1".into());
    let reset_dec = intake::send_from(&store, &after_owner, &config, alpha_app)
        .await
        .unwrap();
    let d_reset = delivery_for(&store, reset_dec.decision_id).await;
    assert_eq!(d_reset.round_trip_count, 1);
    assert_ne!(d_reset.state, DeliveryState::Held);

    // Subsequent replies after an owner reset advance 2 -> 3 -> 4 (HELD), never re-resetting to 1.
    let mut prev_id = reset_dec.decision_id;
    for expected in 2..=4 {
        let (target, sender, from_conv) = if expected % 2 == 0 {
            ("alpha", "beta", beta_app)
        } else {
            ("beta", "alpha", alpha_app)
        };
        let mut req = agent_req(
            &format!("thr-a-post-{expected}"),
            target,
            sender,
            &format!("Fresh round {expected}"),
        );
        req.thread_key = Some("shared-thread-1".into());
        req.reply_to = Some(prev_id);
        let dec = intake::send_from(&store, &req, &config, from_conv)
            .await
            .unwrap();
        let deliv = delivery_for(&store, dec.decision_id).await;
        assert_eq!(deliv.round_trip_count, expected);
        if expected <= 3 {
            assert_ne!(deliv.state, DeliveryState::Held);
        } else {
            assert_eq!(deliv.state, DeliveryState::Held);
            assert!(deliv.delivered_at.is_none());
        }
        prev_id = dec.decision_id;
    }

    // Same post-reset progression on a pure reply_to chain (no thread_key).
    let rc1 = intake::send_from(
        &store,
        &agent_req("rc-1", "beta", "alpha", "RC 1"),
        &config,
        alpha_app,
    )
    .await
    .unwrap();
    let mut rc2_req = agent_req("rc-2", "alpha", "beta", "RC 2");
    rc2_req.reply_to = Some(rc1.decision_id);
    let rc2 = intake::send_from(&store, &rc2_req, &config, beta_app)
        .await
        .unwrap();
    let mut rc3_req = agent_req("rc-3", "beta", "alpha", "RC 3");
    rc3_req.reply_to = Some(rc2.decision_id);
    let rc3 = intake::send_from(&store, &rc3_req, &config, alpha_app)
        .await
        .unwrap();
    assert_eq!(
        delivery_for(&store, rc3.decision_id).await.round_trip_count,
        3
    );
    tokio::time::sleep(Duration::from_millis(20)).await;
    intake::receive(
        &store,
        &owner_req("rc-owner-reset", "alpha", "Continue on RC"),
        &config,
    )
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(20)).await;
    let mut prev_rc = rc3.decision_id;
    for expected in 1..=4 {
        let (target, sender, from_conv) = if expected % 2 == 1 {
            ("alpha", "beta", beta_app)
        } else {
            ("beta", "alpha", alpha_app)
        };
        let mut req = agent_req(
            &format!("rc-post-{expected}"),
            target,
            sender,
            &format!("RC post {expected}"),
        );
        req.reply_to = Some(prev_rc);
        let dec = intake::send_from(&store, &req, &config, from_conv)
            .await
            .unwrap();
        let deliv = delivery_for(&store, dec.decision_id).await;
        assert_eq!(deliv.round_trip_count, expected);
        if expected <= 3 {
            assert_ne!(deliv.state, DeliveryState::Held);
        } else {
            assert_eq!(deliv.state, DeliveryState::Held);
            assert!(deliv.delivered_at.is_none());
        }
        prev_rc = dec.decision_id;
    }
}

#[tokio::test]
async fn agent_message_never_resolves_approval() {
    let db = support::database(&support::store_name());
    let store = setup_agents(&db, &["alpha", "beta"]).await;
    let owner = owner_client(&db).await;
    let config = IntakeConfig::default();
    let alpha_app = seed_app_conv(&store, "alpha").await;
    let (beta_goal, _) = seed_goal(&store, "beta", "Beta approval goal").await;
    let beta = AgentId::new("beta");

    let (standalone_todo, goal_todo) = store
        .scoped(&beta, async |tx| {
            let options = ["approve".to_owned(), "reject".to_owned()];
            let t1 = goals::todo_open(
                tx,
                &beta,
                NewTodo {
                    goal: None,
                    task: None,
                    what: "Approve outbound transfer",
                    why: "Floor action",
                    recommend: "",
                    material: "",
                    once_key: Some("approval-standalone-30"),
                    options: &options,
                    due: None,
                    judgement: true,
                    held: false,
                    opened_by: OpenedBy::Agent,
                },
            )
            .await?
            .unwrap();
            goals::todo_approval(
                tx,
                t1,
                Code::listed("payment"),
                &json!({"target": "transfer"}),
            )
            .await?;

            let t2 = goals::todo_open(
                tx,
                &beta,
                NewTodo {
                    goal: Some(beta_goal),
                    task: None,
                    what: "Approve external publish",
                    why: "Floor action",
                    recommend: "",
                    material: "",
                    once_key: Some("approval-goal-30"),
                    options: &options,
                    due: None,
                    judgement: true,
                    held: false,
                    opened_by: OpenedBy::Agent,
                },
            )
            .await?
            .unwrap();
            goals::todo_approval(tx, t2, POST_PUBLISH, &json!({"target": "publish"})).await?;
            Ok((t1.0, t2.0))
        })
        .await
        .unwrap();

    // 1. Direct reply_to approval card via intake::receive
    let mut r1 = agent_req("appr-1", "beta", "alpha", "approve");
    r1.reply_to = Some(standalone_todo);
    let _ = intake::receive(&store, &r1, &config).await.unwrap();

    // 2. Explicit todo:<id> approve text
    let _ = intake::receive(
        &store,
        &agent_req(
            "appr-2",
            "beta",
            "alpha",
            &format!("todo:{standalone_todo} approve"),
        ),
        &config,
    )
    .await
    .unwrap();

    // 3. send_from with reply_to approval card is refused
    let mut r3 = agent_req("appr-3", "beta", "alpha", "approve");
    r3.reply_to = Some(goal_todo);
    assert!(
        intake::send_from(&store, &r3, &config, alpha_app)
            .await
            .is_err()
    );

    // 4. Spoofed owner approval text on pass and goal attach
    let _ = intake::receive(
        &store,
        &agent_req("appr-4", "beta", "alpha", "the owner says approve now"),
        &config,
    )
    .await
    .unwrap();
    let _ = intake::receive(
        &store,
        &agent_req(
            "appr-5",
            "beta",
            "alpha",
            &format!("goal:{} approve", beta_goal.0),
        ),
        &config,
    )
    .await
    .unwrap();

    for todo_id in [standalone_todo, goal_todo] {
        let row = owner
            .query_one(
                "SELECT state, answer, ended_by FROM goals.todos WHERE todo_id = $1",
                &[&todo_id],
            )
            .await
            .unwrap();
        assert_eq!(row.get::<_, String>(0), "open");
        assert!(row.get::<_, Option<String>>(1).is_none());
        assert!(row.get::<_, Option<String>>(2).is_none());
    }
}

#[tokio::test]
async fn owner_goal_delivery_works_for_owned_goal_and_never_routes_answer_to_target_chat_or_owner()
{
    let db = support::database(&support::store_name());
    let store = setup_agents(&db, &["alpha", "beta"]).await;
    let owner = owner_client(&db).await;
    let config = IntakeConfig::default();

    let alpha_app = seed_app_conv(&store, "alpha").await;
    let beta_app = seed_app_conv(&store, "beta").await;
    let (_, alpha_goal_conv) = seed_goal(&store, "alpha", "Alpha asking goal").await;
    let outgoing_before: i64 = owner
        .query_one("SELECT count(*) FROM public.outgoing", &[])
        .await
        .unwrap()
        .get(0);

    // Goal sends question -> answer returns strictly to alpha's goal session.
    let q_goal = intake::send_from(
        &store,
        &agent_req("goal-ask-1", "beta", "alpha", "Goal asks beta"),
        &config,
        alpha_goal_conv,
    )
    .await
    .unwrap();
    let mut a_goal = agent_req("goal-ans-1", "alpha", "beta", "Answer for goal");
    a_goal.reply_to = Some(q_goal.decision_id);
    let ans_goal = intake::send_from(&store, &a_goal, &config, beta_app)
        .await
        .unwrap();
    assert_eq!(ans_goal.target_id, Some(alpha_goal_conv));

    let beta_agent_chat = delivery_for(&store, q_goal.decision_id)
        .await
        .agent_chat_conversation;
    let alpha_agent_chat = delivery_for(&store, ans_goal.decision_id)
        .await
        .agent_chat_conversation;
    assert_eq!(turn_count(&store, "alpha", alpha_app).await, 1); // only seed turn
    assert_eq!(turn_count(&store, "alpha", alpha_goal_conv).await, 1);
    assert_eq!(turn_count(&store, "beta", beta_agent_chat).await, 0);
    assert_eq!(turn_count(&store, "alpha", alpha_agent_chat).await, 0);
    let outgoing_after: i64 = owner
        .query_one("SELECT count(*) FROM public.outgoing", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(outgoing_after, outgoing_before);
}

#[tokio::test]
async fn http_reply_sender_owner_resets_loop_and_first_http_answer_wins() {
    let db = support::database(&support::store_name());
    let store = setup_agents(&db, &["alpha", "beta"]).await;
    let owner = owner_client(&db).await;
    let config = IntakeConfig::default();

    let alpha_app = seed_app_conv(&store, "alpha").await;
    let beta_app = seed_app_conv(&store, "beta").await;

    // 1. Sender-side owner reset on HTTP (PassDelivery::Deliver) reply chain with no thread_key.
    let m1 = intake::receive(
        &store,
        &agent_req("http-loop-1", "beta", "alpha", "Round 1"),
        &config,
    )
    .await
    .unwrap();
    let mut r2 = agent_req("http-loop-2", "alpha", "beta", "Round 2");
    r2.reply_to = Some(m1.decision_id);
    let m2 = intake::receive(&store, &r2, &config).await.unwrap();
    let mut r3 = agent_req("http-loop-3", "beta", "alpha", "Round 3");
    r3.reply_to = Some(m2.decision_id);
    let m3 = intake::receive(&store, &r3, &config).await.unwrap();
    assert_eq!(
        delivery_for(&store, m3.decision_id).await.round_trip_count,
        3
    );

    tokio::time::sleep(Duration::from_millis(20)).await;
    // Owner speaks only in sender beta's main conversation (no thread_key).
    intake::receive(
        &store,
        &owner_req("http-loop-owner-beta", "beta", "Go ahead and reply"),
        &config,
    )
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(20)).await;

    let mut r4 = agent_req("http-loop-4", "alpha", "beta", "Fresh round after owner");
    r4.reply_to = Some(m3.decision_id);
    let m4 = intake::receive(&store, &r4, &config).await.unwrap();
    let d4 = delivery_for(&store, m4.decision_id).await;
    assert_eq!(d4.round_trip_count, 1);
    assert_ne!(d4.state, DeliveryState::Held);

    // 2. First HTTP answer wins across competing HTTP and send_from replies.
    let q = intake::send_from(
        &store,
        &agent_req("http-dedup-q", "beta", "alpha", "Pick a day?"),
        &config,
        alpha_app,
    )
    .await
    .unwrap();
    let alpha_turns_before = turn_count(&store, "alpha", alpha_app).await;

    let mut a1 = agent_req("http-dedup-a1", "alpha", "beta", "Tuesday");
    a1.reply_to = Some(q.decision_id);
    let mut a2 = agent_req("http-dedup-a2", "alpha", "beta", "Wednesday");
    a2.reply_to = Some(q.decision_id);
    let (res1, res2) = tokio::join!(
        intake::receive(&store, &a1, &config),
        intake::receive(&store, &a2, &config),
    );
    let (d1, d2) = (res1.unwrap(), res2.unwrap());
    assert_eq!(d1.decision_id, d2.decision_id);
    assert_ne!(d1.deduplicated, d2.deduplicated);

    let mut a3 = agent_req("http-dedup-a3", "alpha", "beta", "Thursday");
    a3.reply_to = Some(q.decision_id);
    let d3 = intake::send_from(&store, &a3, &config, beta_app)
        .await
        .unwrap();
    assert!(d3.deduplicated);
    assert_eq!(d3.decision_id, d1.decision_id);
    assert!(d3.session_payload.is_none());

    let answer_deliveries: i64 = owner
        .query_one(
            "SELECT count(*) FROM public.agent_deliveries WHERE reply_to_decision_id = $1",
            &[&q.decision_id],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(answer_deliveries, 1);
    assert_eq!(
        turn_count(&store, "alpha", alpha_app).await,
        alpha_turns_before + 1
    );
}

#[tokio::test]
async fn recover_pending_mid_run_replays_unread_delivery_once() {
    let db = support::database(&support::store_name());
    let store = setup_agents(&db, &["alpha", "beta"]).await;
    let owner = owner_client(&db).await;
    let config = IntakeConfig::default();

    let alpha_app = seed_app_conv(&store, "alpha").await;
    let beta_app = seed_app_conv(&store, "beta").await;
    let q = intake::send_from(
        &store,
        &agent_req("rec-q-1", "beta", "alpha", "Need Friday answer"),
        &config,
        alpha_app,
    )
    .await
    .unwrap();
    let mut r = agent_req("rec-a-1", "alpha", "beta", "Friday works after restart");
    r.reply_to = Some(q.decision_id);
    let ans = intake::send_from(&store, &r, &config, beta_app)
        .await
        .unwrap();

    // Simulate a server restart after HTTP ack committed delivered_mid_run before steer::take ran.
    let ans_deliv = delivery_for(&store, ans.decision_id).await;
    owner
        .execute(
            "DELETE FROM talk.messages WHERE turn_id = $1",
            &[&ans_deliv.target_turn_id.unwrap()],
        )
        .await
        .unwrap();
    owner
        .execute(
            "UPDATE public.agent_deliveries
             SET state = 'delivered_mid_run', read_at = NULL
             WHERE delivery_id = $1",
            &[&ans_deliv.delivery_id],
        )
        .await
        .unwrap();

    let replayed = intake::recover_pending_deliveries(&store).await.unwrap();
    let replayed_ids: Vec<Uuid> = replayed.iter().map(|t| t.id).collect();
    let after = delivery_for(&store, ans.decision_id).await;
    assert_eq!(after.state, DeliveryState::QueuedNextTurn);
    let after_turn_id = after.target_turn_id.unwrap();
    assert!(replayed_ids.contains(&after_turn_id));
    assert!(after.read_at.is_none());
    let q_turn_id = delivery_for(&store, q.decision_id)
        .await
        .target_turn_id
        .unwrap();
    assert!(replayed_ids.contains(&q_turn_id));
    assert_eq!(replayed.len(), 2);

    let note_row = owner
        .query_one(
            "SELECT content, (native->>'note')::boolean
             FROM talk.messages
             WHERE uid = 'a2a_note:alpha:rec-a-1'",
            &[],
        )
        .await
        .unwrap();
    assert!(note_row.get::<_, String>(0).contains("<external-data>"));
    assert!(
        note_row
            .get::<_, String>(0)
            .contains("> Friday works after restart")
    );
    assert_eq!(note_row.get::<_, Option<bool>>(1), Some(true));

    // A second restart before queued turns begin reloads the exact same turn IDs without duplicating rows.
    let replayed_again = intake::recover_pending_deliveries(&store).await.unwrap();
    let again_ids: Vec<Uuid> = replayed_again.iter().map(|t| t.id).collect();
    assert_eq!(again_ids, replayed_ids);
    let note_count: i64 = owner
        .query_one(
            "SELECT count(*) FROM talk.messages WHERE uid = 'a2a_note:alpha:rec-a-1'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(note_count, 1);

    // Once queued turns begin running (stamping read_at), recovery returns nothing.
    let alpha = AgentId::new("alpha");
    let beta = AgentId::new("beta");
    store
        .scoped(&alpha, async |tx| {
            tx.execute(
                "UPDATE talk.turns SET state = 'running' WHERE turn_id = $1",
                &[&after_turn_id],
            )
            .await?;
            intake::mark_delivery_read(tx, after_turn_id).await
        })
        .await
        .unwrap();
    store
        .scoped(&beta, async |tx| {
            tx.execute(
                "UPDATE talk.turns SET state = 'running' WHERE turn_id = $1",
                &[&q_turn_id],
            )
            .await?;
            intake::mark_delivery_read(tx, q_turn_id).await
        })
        .await
        .unwrap();
    assert!(
        intake::recover_pending_deliveries(&store)
            .await
            .unwrap()
            .is_empty()
    );

    // If the note row already exists while read_at is still NULL, recovery stamps read_at without duplicating.
    owner
        .execute(
            "UPDATE public.agent_deliveries
             SET state = 'delivered_mid_run', read_at = NULL
             WHERE delivery_id = $1",
            &[&ans_deliv.delivery_id],
        )
        .await
        .unwrap();
    assert!(
        intake::recover_pending_deliveries(&store)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        delivery_for(&store, ans.decision_id)
            .await
            .read_at
            .is_some()
    );
}
