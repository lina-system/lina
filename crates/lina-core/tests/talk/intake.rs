//! Ordinary owner chat (`POST /agents/{agent}/talk`) routes through unified intake (lina#1249).

use super::*;

const ROUTABLE_ID: &str = "4b7c3d1e-2f40-4a91-8b2d-1c3e5f7a9b01";
const PASS_ID: &str = "8d2e1f3a-5c6b-4d7e-9f0a-2b4c6d8e0f12";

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
    assert!(first[0].data.get("delivery").is_none());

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
    assert_eq!(db_cnt(&db, "talk.turns").await, 1);
    assert_eq!(m.requests().len(), 1);
    let history = hist(&core).await;
    assert_eq!(said(&history).len(), 2);
}
