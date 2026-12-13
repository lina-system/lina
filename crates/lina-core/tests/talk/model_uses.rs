use super::*;
use crate::server::{OWNER_ADDRESS, owner_args};

async fn choose(core: &Core, goal: Value) {
    let url = format!("{}/settings/models/uses", api(core));
    let client = client();
    let current = client
        .get(&url)
        .header("x-lina-token", TOKEN)
        .header("x-forwarded-for", OWNER_ADDRESS)
        .send()
        .await
        .unwrap();
    assert_eq!(current.status(), 200);
    let written = client
        .patch(&url)
        .header("x-lina-token", TOKEN)
        .header("x-forwarded-for", OWNER_ADDRESS)
        .header("if-match", current.headers()["etag"].clone())
        .json(&json!({"goal": goal}))
        .send()
        .await
        .unwrap();
    assert_eq!(written.status(), 200, "{}", written.text().await.unwrap());
}

#[tokio::test]
async fn a_goal_reads_its_model_and_effort_on_each_wake_and_survives_a_restart() {
    let db = database("talk_model_uses");
    db.lina_core(&[
        "agent",
        "set",
        "alpha",
        "--model",
        "model-a",
        "--reasoning-effort",
        "medium",
    ]);
    let gateway = Magpie::start(vec![
        call1(
            "open",
            "goal_open",
            json!({"title": "Plan the harvest", "purpose": "Honey to sell", "direction": "Pick a date."}),
        ),
        says("Opened."),
        says("Planning."),
        says("Ready."),
        says("Back in the conversation."),
    ]);
    gateway.models_with_levels(&[("model-a", &["medium"]), ("model-b", &["high"])]);
    let owned = owner_args(&scratch("talk-model-uses-owner"));
    let args: Vec<_> = owned.iter().map(String::as_str).collect();
    let start = || Core::start_with_args(&db, &gateway, &args);
    let core = start();
    choose(
        &core,
        json!({"model": "model-b", "reasoning_effort": "high"}),
    )
    .await;
    say_ok(&core, "Plan the harvest.").await;
    let goal: String = q1(
        &db,
        "SELECT goal_id::text FROM goals.goals WHERE agent = 'alpha'",
        &[],
    )
    .await;
    drop(core);
    let core = start();
    done(&reply_to(&core, &goal, "What is the plan?").await);
    choose(&core, Value::Null).await;
    done(&reply_to(&core, &goal, "Is it ready?").await);
    say_ok(&core, "Thank you.").await;
    let requests = gateway.requests();
    let sent: Vec<_> = requests
        .iter()
        .map(|r| (vs(&r.body, "model"), vs(&r.body, "reasoning_effort")))
        .collect();
    assert_eq!(
        sent,
        [
            ("model-a", "medium"),
            ("model-a", "medium"),
            ("model-b", "high"),
            ("model-a", "medium"),
            ("model-a", "medium"),
        ]
    );
}
