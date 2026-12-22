use super::*;
use crate::server::{OWNER_ADDRESS, owner_args};

async fn choose(core: &Core, goal: Value) {
    patch_uses(core, json!({"goal": goal})).await;
}

async fn patch_uses(core: &Core, patch: Value) {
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
        .json(&patch)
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
            json!({"title": "Plan the harvest", "purpose": "Honey to sell", "direction": "Pick a date.", "expected": "A harvest date is picked.", "how": "proceed"}),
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

fn assignment(req: &Request) -> &'static str {
    if !subagent(req) {
        return "parent";
    }
    let messages = req.body["messages"].to_string();
    ["Amber", "Blue", "Coral", "Denim"]
        .into_iter()
        .find(|name| messages.contains(&format!("Inspect {name}.")))
        .expect("the subagent received its assignment")
}

fn delegate() -> Reply {
    let tasks = json!([
        {"name": "Amber", "task": "Inspect Amber.", "solutionSpace": "one look", "size": "S"},
        {"name": "Blue", "task": "Inspect Blue.", "solutionSpace": "one look", "size": "L"},
        {"name": "Coral", "task": "Inspect Coral.", "solutionSpace": "one look"},
        {"name": "Denim", "task": "Inspect Denim.", "solutionSpace": "one look", "size": "M"}
    ]);
    Reply::Asked(
        vec![call(
            "batch",
            "task",
            json!({"context": "Inspect the samples.", "tasks": tasks}),
        )],
        usage(100, 2),
    )
}

async fn check_batch(name: &str, goal: bool, turn_effort: &str, large_effort: &str) {
    let db = database(name);
    db.lina_core(&[
        "agent",
        "set",
        "alpha",
        "--model",
        "model-a",
        "--reasoning-effort",
        turn_effort,
    ]);
    let mut replies = Vec::new();
    if goal {
        let open = call1(
            "open",
            "goal_open",
            json!({"title": "Samples", "purpose": "Check colors", "direction": "Inspect them.", "expected": "Colors checked.", "how": "review"}),
        );
        replies.extend([("parent", open), ("parent", says("Opened."))]);
    }
    let (release_s, wait_s) = std::sync::mpsc::channel();
    let (release_l, wait_l) = std::sync::mpsc::channel();
    let nested = call(
        "nested",
        "task",
        json!({"context": "Inspect again.", "tasks": [{"task": "Repeat.", "solutionSpace": "one look"}]}),
    );
    let answer = |tokens| Reply::Stream(vec!["Checked.".into()], Some(usage(tokens, 3)));
    replies.extend([
        ("parent", delegate()),
        ("Amber", Reply::GatedCalls(vec![nested.clone()], wait_s)),
        ("Blue", Reply::GatedCalls(vec![nested], wait_l)),
        ("Amber", answer(11)),
        ("Blue", answer(22)),
        ("Coral", answer(33)),
        ("Denim", answer(44)),
        ("parent", answer(200)),
    ]);
    let gateway = Magpie::keyed(assignment, replies);
    gateway.models_with_levels(&[
        ("model-a", &["medium", "low", "none"]),
        ("model-b", &["high", "medium", "none"]),
    ]);
    let owned = owner_args(&scratch(name));
    let args: Vec<_> = owned.iter().map(String::as_str).collect();
    let core = Core::start_with_args(&db, &gateway, &args);
    patch_uses(
        &core,
        json!({
            "goal": {"model": "model-b", "reasoning_effort": "high"},
            "subagent": {
                "S": {"model": "model-a", "reasoning_effort": "low"},
                "L": {"model": "model-b", "reasoning_effort": large_effort}
            }
        }),
    )
    .await;
    let target = if goal {
        say_ok(&core, "Open a goal.").await;
        Some(db_one::<String>(&db, "SELECT goal_id::text FROM goals.goals").await)
    } else {
        None
    };
    let before = gateway.requests().len();
    let run = async {
        match target {
            Some(id) => done(&reply_to(&core, &id, "Check the samples.").await),
            None => done(&say(&core, "Check the samples.").await),
        }
    };
    let release = async {
        until("both mapped requests", || async {
            let sent = gateway.requests();
            ["Amber", "Blue"]
                .iter()
                .all(|name| sent.iter().any(|r| assignment(r) == *name))
                .then_some(())
        })
        .await;
        release_l.send(()).unwrap();
        release_s.send(()).unwrap();
    };
    tokio::join!(run, release);
    let (parent, effort, purpose) = if goal {
        ("model-b", "high", "goal_turn")
    } else {
        ("model-a", turn_effort, "turn")
    };
    let sent = gateway.requests();
    let batch = &sent[before..];
    assert_eq!(batch.len(), 8);
    let turn = db_row(
        &db,
        "SELECT turn_id, model, reasoning_effort, usage FROM talk.turns ORDER BY seq DESC LIMIT 1",
    )
    .await;
    let id: uuid::Uuid = turn.get(0);
    assert_eq!(turn.get::<_, String>(1), parent);
    assert_eq!(turn.get::<_, String>(2), effort);
    assert_eq!(turn.get::<_, Value>(3), counted(200, 3));
    let rows = db_rows(
        &db,
        &format!(
            "SELECT purpose, model, reasoning_effort, selection, usage, agent_id, failed
             FROM public.model_calls WHERE turn_id = '{id}'"
        ),
    )
    .await;
    assert_eq!(rows.len(), batch.len());
    assert_eq!(
        db_cnt(&db, "public.model_calls WHERE turn_id IS NOT NULL").await,
        i64::try_from(sent.len()).unwrap()
    );
    for (i, req) in batch.iter().enumerate() {
        let (model, depth, rule, tokens) = match assignment(req) {
            "Amber" => ("model-a", "low", Some("subagent.S"), 11),
            "Blue" => ("model-b", large_effort, Some("subagent.L"), 22),
            "Coral" => (parent, effort, Some("inherit:omitted"), 33),
            "Denim" => (parent, effort, Some("inherit:unmapped:M"), 44),
            "parent" if i == 0 => (parent, effort, None, 100),
            "parent" if i == 7 => (parent, effort, None, 200),
            _ => panic!("unexpected extra model request"),
        };
        assert_eq!(req.body["model"], model);
        assert_eq!(req.body["reasoning_effort"], depth);
        let expected = if matches!(tokens, 11 | 22) && results(&req.body).is_empty() {
            None
        } else {
            if matches!(tokens, 11 | 22) {
                has! { &results(&req.body)[0].1; "a subagent does not start subagents" };
            }
            Some(counted(tokens, if i == 0 { 2 } else { 3 }))
        };
        let kind = if rule.is_some() { "subagent" } else { purpose };
        let matching = rows.iter().filter(|r| {
            r.get::<_, String>(0) == kind
                && r.get::<_, String>(1) == model
                && r.get::<_, Option<String>>(2).as_deref() == rule.map(|_| depth)
                && r.get::<_, Option<String>>(3).as_deref() == rule
                && r.get::<_, Option<Value>>(4) == expected
                && r.get::<_, String>(5) == "alpha"
                && !r.get::<_, bool>(6)
        });
        assert_eq!(matching.count(), 1, "request {i} for {model}");
    }
}

#[tokio::test]
async fn conversation_subagents_use_their_own_size_and_record_each_request_once() {
    check_batch("talk_sizes_conversation", false, "medium", "medium").await;
}

#[tokio::test]
async fn goal_subagents_inherit_the_active_goal_choice_unless_mapped() {
    check_batch("talk_sizes_goal", true, "medium", "medium").await;
}

#[tokio::test]
async fn subagents_record_none_when_selected_or_inherited() {
    check_batch("talk_sizes_selected_none", false, "medium", "none").await;
    check_batch("talk_sizes_inherited_none", false, "none", "medium").await;
}
