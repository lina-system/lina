//! The model a chat keeps from its first turn until the owner switches it (lina#2291).

use std::sync::mpsc;
use std::time::SystemTime;

use lina_core::scheduler::RoutineChange;
use lina_core::scheduler::cron;

use super::*;
use crate::server::{OTHER_ADDRESS, OWNER_ADDRESS, owner_args};

const CHANGE: &str = "UPDATE world.agents SET model = 'model-b', reasoning_effort = 'high', context_window = 4000
    WHERE agent_id = 'alpha'";

fn models(m: &Magpie) {
    m.models_with_levels(&[
        ("test-model", &["medium", "high"]),
        ("model-b", &["medium", "high"]),
    ]);
}

fn asked(m: &Magpie) -> Vec<(String, String)> {
    m.requests()
        .iter()
        .map(|r| {
            (
                vs(&r.body, "model").to_owned(),
                vs(&r.body, "reasoning_effort").to_owned(),
            )
        })
        .collect()
}

fn pair(model: &str, effort: &str) -> (String, String) {
    (model.to_owned(), effort.to_owned())
}

async fn set_default(core: &Core, model: &str, effort: &str) {
    let changed = client()
        .patch(format!("{}/alpha", core.agents))
        .header("x-lina-token", TOKEN)
        .header("x-forwarded-for", OWNER_ADDRESS)
        .json(&json!({"model": model, "reasoning_effort": effort}))
        .send()
        .await
        .unwrap();
    assert_eq!(changed.status(), 200);
}

#[tokio::test]
async fn a_chat_keeps_its_model_until_the_owner_switches_it() {
    let db = alpha_db("talk_model_pin");
    let m = scripted_turns(rs! {
        says("One."), says("Two."), says("Three."), says("Four."), says("Five."), says("Six."), says("Seven."),
    });
    models(&m);
    let args = owner_args(&scratch("talk_model_pin"));
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let start = || Core::start_with_args(&db, &m, &args);
    let core = start();
    say_ok(&core, "First.").await;

    set_default(&core, "model-b", "high").await;
    say_ok(&core, "After the settings changed.").await;
    db_batch(&db, "UPDATE talk.conversations SET stale = true").await;
    say_ok(&core, "After a compaction.").await;
    drop(core);
    let core = start();
    say_ok(&core, "After a restart.").await;
    let store = store(&db).await;
    let change = RoutineChange {
        cron: Some("0 0 1 1 *"),
        zone: Some("UTC"),
        prompt: Some("Say hello."),
        check_script: None,
        condition: None,
        on: None,
        ..Default::default()
    };
    let routine = cron::set(
        &store,
        &AgentId::new("alpha"),
        "yearly",
        change,
        SystemTime::now().into(),
    )
    .await
    .unwrap()
    .unwrap();
    let ran = client()
        .post(format!(
            "{}/alpha/automations/{}/run",
            core.agents, routine.0
        ))
        .header("x-lina-token", TOKEN)
        .header("x-forwarded-for", OWNER_ADDRESS)
        .send()
        .await
        .unwrap();
    assert_eq!(ran.status(), 200);
    settled(&db, &m, 5).await;
    assert_eq!(asked(&m), vec![pair("test-model", "medium"); 5]);

    // Only an owner device switches, and only to what the gateway lists. A refusal records nothing.
    for (address, model, effort, status) in [
        (OTHER_ADDRESS, "model-b", "high", 403),
        (OWNER_ADDRESS, "model-c", "high", 400),
        (OWNER_ADDRESS, "model-b", "low", 400),
        (OWNER_ADDRESS, "model-b", "loud", 400),
        (OWNER_ADDRESS, " ", "high", 400),
    ] {
        let refused = switch_model_from(&core, address, model, effort).await;
        assert_eq!(refused.status(), status, "{model} {effort}");
    }
    let before = hist(&core).await;
    let kept = "SELECT persona FROM world.agents WHERE agent_id = 'alpha'";
    let persona: String = db_one(&db, kept).await;

    let switched = switch_model(&core, "model-b", "high").await;
    assert_eq!(switched.status(), 200);
    assert_eq!(
        switched.json::<Value>().await.unwrap(),
        json!({"model": "model-b", "reasoning_effort": "high", "switched": true, "rewrites_cache": true})
    );
    let again = switch_model(&core, "model-b", "high").await;
    assert_eq!(
        again.json::<Value>().await.unwrap(),
        json!({"model": "model-b", "reasoning_effort": "high", "switched": false, "rewrites_cache": false})
    );
    let after = hist(&core).await;
    assert_eq!(after["session_id"], before["session_id"]);
    let count = arr(&before["messages"]).len();
    assert_eq!(arr(&after["messages"]).len(), count + 1);
    assert_eq!(
        after["messages"][count]["content"],
        "This conversation switched from test-model (medium) to model-b (high)."
    );
    let audit: Value = db_one(
        &db,
        "SELECT native -> 'model_switch' FROM talk.messages WHERE native ? 'model_switch'",
    )
    .await;
    assert_eq!(audit["from"]["model"], "test-model");
    assert_eq!(audit["to"]["model"], "model-b");
    assert_eq!(audit["by"]["device"], "phone");
    assert_eq!(db_one::<String>(&db, kept).await, persona);

    say_ok(&core, "After the switch.").await;
    set_default(&core, "test-model", "medium").await;
    say_ok(&core, "After the settings changed back.").await;
    assert_eq!(asked(&m)[5..], vec![pair("model-b", "high"); 2]);
    lacks! { &last_body(&m)["messages"].to_string(); "This conversation switched" };
}

#[tokio::test]
async fn a_chat_compacts_by_the_window_of_the_model_it_keeps() {
    // 3,500 tokens are past three quarters of the new default's window and far under the kept one's.
    let (db, m, core, _) = ask_ok(
        "talk_model_pin_window",
        rs! { Reply::Stream(vec!["One.".into()], Some(usage(3_500, 3))), says("Two.") },
        "First.",
    )
    .await;
    db_batch(&db, CHANGE).await;
    say_ok(&core, "Second.").await;
    assert_eq!(asked(&m), vec![pair("test-model", "medium"); 2]);
    let placed = "SELECT cardinality(compacted_at) FROM talk.conversations WHERE kind = 'app'";
    assert_eq!(db_one::<i32>(&db, placed).await, 0);
}

#[tokio::test]
async fn a_switch_takes_effect_after_the_turns_already_taken() {
    let (release, gate) = mpsc::channel();
    let db = alpha_db("talk_model_pin_running");
    let m = scripted_turns(rs! {
        Reply::Gated(vec!["One.".into()], gate), says("Two."), says("Three."),
    });
    models(&m);
    let args = owner_args(&scratch("talk_model_pin_running"));
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let core = Core::start_with_args(&db, &m, &args);
    let running = send(&core, "alpha", "First.").await;
    until_requests(&m, 1).await;
    let mut body = typed("Second.");
    body["after_this"] = json!(true);
    let queued = talk(&core, "alpha", body).await;
    until("the second turn to queue", || async {
        turns(&db).await.contains(&"queued".to_owned()).then_some(())
    })
    .await;
    assert_eq!(switch_model(&core, "model-b", "high").await.status(), 200);
    release.send(()).unwrap();
    done(&frames(&whole(running).await));
    done(&frames(&whole(queued).await));
    say_ok(&core, "Third.").await;
    assert_eq!(
        asked(&m),
        [
            pair("test-model", "medium"),
            pair("test-model", "medium"),
            pair("model-b", "high"),
        ]
    );
}

#[tokio::test]
async fn a_reset_wake_answers_on_the_chats_model() {
    for (name, switch, want) in [
        ("talk_model_pin_reset", false, pair("test-model", "medium")),
        ("talk_model_pin_reset_switch", true, pair("model-b", "high")),
    ] {
        let db = alpha_db(name);
        let m = scripted_turns(rs! { Reply::Limited(3600), says("The express.") });
        models(&m);
        let args = owner_args(&scratch(name));
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let core = Core::start_with_args(&db, &m, &args);
        say(&core, "Which train?").await;
        if switch {
            assert_eq!(switch_model(&core, "model-b", "high").await.status(), 200);
        } else {
            set_default(&core, "model-b", "high").await;
        }
        drop(core);
        db_batch(
            &db,
            "UPDATE talk.turns SET resets_at = to_timestamp(1) WHERE cause = 'limit'",
        )
        .await;
        let core = Core::start_with_args(&db, &m, &args);
        settled(&db, &m, 2).await;
        assert_eq!(asked(&m), [pair("test-model", "medium"), want]);
        let shown = hist(&core).await;
        assert_eq!(shown["messages"][0]["state"], "complete");
        let said: Vec<&str> = arr(&shown["messages"])[1..]
            .iter()
            .map(|m| vs(m, "content"))
            .collect();
        let notice = "This conversation switched from test-model (medium) to model-b (high).";
        let order = if switch {
            vec![notice, "The express."]
        } else {
            vec!["The express."]
        };
        assert_eq!(said, order);
    }
}
