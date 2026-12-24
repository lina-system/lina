use lina_core::goals::{self as cg, EndedBy, GoalId, NewTodo, OpenedBy, Prepared, Source, TodoId};
use lina_core::store::{AgentId, Store};
use reqwest::Method;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::magpie::Magpie;
use crate::server::{Core, NO_OWNER, OTHER_ADDRESS, OWNER_ADDRESS, TOKEN};
use crate::{
    api_get, api_json, api_req, close_todo, db_init, events_after, new_task, new_todo, open_goal,
    open_todo, plan, start_gated, store,
};

async fn detail(s: &Store, id: Uuid) -> Vec<String> {
    q1! { s, "SELECT detail FROM goals.items WHERE item_id = $1", id }
}

#[tokio::test]
async fn numbered_reply_to_an_older_message() {
    let db = db_init("numbered_reply", &["alpha"]);
    let s = store(&db, 1).await;
    let morning = open_todo(&s, "alpha", new_todo(None, None, "Call the plumber"))
        .await
        .unwrap();
    let evening = open_todo(&s, "alpha", new_todo(None, None, "Water the plants"))
        .await
        .unwrap();
    let port = std::env::var("LINA_TEST_REPLY_PORT")
        .ok()
        .map(|port| port.parse::<u16>().unwrap());
    let mut args = crate::server::owner_args(&crate::tmp_dir("numbered_reply"));
    if port.is_some() {
        args.extend([
            "--app".into(),
            concat!(env!("CARGO_MANIFEST_DIR"), "/../apps/dist").into(),
        ]);
    }
    let magpie = Magpie::start(vec![]);
    let core = Core::start_with_args(
        &db,
        &magpie,
        &args.iter().map(String::as_str).collect::<Vec<_>>(),
    );
    let path = "/agents/alpha/talk";
    let send = async |body: Value| {
        crate::api_req(
            Method::POST,
            &core,
            path,
            Some(crate::server::TOKEN),
            Some(OWNER_ADDRESS),
        )
        .json(&body)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .bytes()
        .await
        .unwrap();
    };
    // Feed the stand-in two separate turns so the core records the lists and their message ids.
    for (id, text) in [
        ("am", "Morning:\n1. Call the plumber"),
        ("pm", "Evening:\n1. Water the plants"),
    ] {
        let line = json!({"type":"message","id":id,"message":{"role":"assistant","content":[{"type":"text","text":text}]}});
        let frames = json!([{"type":"piece","answer":"1","text":text},{"type":"line","line":line.to_string()}]);
        send(json!({"parts":[{"type":"text","text":format!("await:{frames}")}]})).await;
    }
    assert_eq!(todo_row(&s, morning).await.0, "open");
    assert_eq!(todo_row(&s, evening).await.0, "open");
    if let Some(port) = port {
        let origin = core.agents.strip_suffix("/api/lina/agents").unwrap();
        let response = lina_core::http_client::builder()
            .no_proxy()
            .timeout(std::time::Duration::from_secs(90))
            .build()
            .unwrap()
            .post(format!("http://127.0.0.1:{port}/"))
            .json(&json!({"origin":origin,"owner":OWNER_ADDRESS,"token":crate::server::TOKEN}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 204);
    } else {
        let (_, history) = api_json(&core, Method::GET, path, Some(OWNER_ADDRESS), None).await;
        let older = history["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| {
                m["role"] == "assistant" && m["content"].as_str().unwrap().starts_with("Morning")
            })
            .unwrap();
        send(json!({"parts":[{"type":"text","text":"1 done"}],"reply_to":older["id"]})).await;
    }
    assert_eq!(todo_row(&s, morning).await.0, "done");
    assert_eq!(todo_row(&s, evening).await.0, "open");
}

#[tokio::test]
async fn an_open_to_do_s_detail_carries_no_awaited_value() {
    let db = db_init("todo_detail", &["alpha"]);
    let s = store(&db, 1).await;
    let alone = open_todo(&s, "alpha", new_todo(None, None, "Sign the lease"))
        .await
        .unwrap()
        .0;
    eq! { detail(&s, alone).await, Vec::<String>::new() };
    let goal = open_goal(&s, "alpha", "Plan the trip", None).await;
    let task = plan(&s, goal, &[new_task("Book the train", &[])]).await[0];
    let asked = open_todo(
        &s,
        "alpha",
        new_todo(Some(goal), Some(task), "Which class?"),
    )
    .await
    .unwrap()
    .0;
    let waiting = vec!["Which class?".to_owned()];
    eq! { (detail(&s, asked).await, detail(&s, task.0).await, detail(&s, goal.0).await), (vec![], waiting.clone(), waiting) };
}

async fn open_key(s: &Store, what: &str, key: Option<&str>, by: Option<EndedBy>) -> TodoId {
    let todo = open_todo(
        s,
        "alpha",
        NewTodo {
            once_key: key,
            ..new_todo(None, None, what)
        },
    )
    .await
    .expect("opens");
    if let Some(by) = by {
        ok! { close_todo(s, todo, Some("done"), by).await };
    }
    todo
}

#[tokio::test]
async fn finished_goals_survive_fifty_newer_todos_for_the_same_agent() {
    let db = db_init("finished_kind", &["alpha"]);
    let s = store(&db, 1).await;
    let goal = open_goal(&s, "alpha", "Plan the trip", None).await;
    ex! { &s, "UPDATE goals.goals SET state = 'done' WHERE goal_id = $1", goal.0 };
    for i in 0..50 {
        let title = format!("Check ticket {i}");
        open_key(&s, &title, None, Some(EndedBy::Person)).await;
    }
    let magpie = Magpie::start(Vec::new());
    let (core, _) = start_gated(&db, &magpie, "finished-kind");
    let path = "/goals/items?agent=alpha&final=true";
    let (status, all) = api_json(&core, Method::GET, path, None, None).await;
    assert_eq!(status, 200);
    let recent = all["items"].as_array().unwrap();
    assert_eq!(recent.len(), 50);
    assert!(recent.iter().all(|item| item["kind"] == "todo"));

    let goals = format!("{path}&kind=goal");
    let (status, body) = api_json(&core, Method::GET, &goals, None, None).await;
    assert_eq!(status, 200);
    let items = body["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["id"], json!(goal.0));
    assert_eq!(items[0]["state"], "done");

    let todos = format!("{path}&kind=todo&limit=1");
    let (status, body) = api_json(&core, Method::GET, &todos, None, None).await;
    assert_eq!(status, 200);
    let items = body["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["id"], recent[0]["id"]);

    let invalid = "/goals/items?kind=unknown";
    let (status, error) = api_json(&core, Method::GET, invalid, None, None).await;
    assert_eq!(status, 400);
    assert_eq!(error["error"]["code"], "invalid_filter");
}

async fn todo_row(s: &Store, todo: TodoId) -> (String, Option<String>, Option<String>) {
    sh! { s, |tx| { let r = tx.query_one("SELECT state, answer, ended_by FROM goals.todos WHERE todo_id = $1", &[&todo.0]).await?; Ok((r.get(0), r.get(1), r.get(2))) } }
}
async fn cursor(s: &Store) -> i64 {
    q1! { s, "SELECT coalesce(max(seq), 0) FROM public.events" }
}
async fn post_reopen(core: &Core, id: Uuid, from: Option<&str>) -> (u16, Value) {
    api_json(
        core,
        Method::POST,
        &format!("/goals/items/{id}/reopen"),
        from,
        None,
    )
    .await
}
/// What an item read says of opening the to-do again. The route has to do the same.
async fn reads_reopen(core: &Core, id: Uuid, from: Option<&str>, reason: Option<&str>) {
    let path = format!("/goals/items/{id}");
    let (st, item) = api_json(core, Method::GET, &path, from, None).await;
    let want = json!({"allowed": reason.is_none(), "reason": reason});
    eq! { (st, &item["todo"]["reopen"]), (200, &want), "{item}" };
}
async fn assert_refused(s: &Store, core: &Core, todo: TodoId, want: u16, code: &str) {
    reads_reopen(core, todo.0, Some(OWNER_ADDRESS), Some(code)).await;
    let (before, seq) = (todo_row(s, todo).await, cursor(s).await);
    let (st, body) = post_reopen(core, todo.0, Some(OWNER_ADDRESS)).await;
    eq! { (st, &body["error"]["code"], todo_row(s, todo).await), (want, &json!(code), before), "{body}" };
    ok! { events_after(s, seq).await.is_empty() };
}
async fn ends_and_opens_again(s: &Store, core: &Core, from: Option<&str>) {
    let todo = open_key(s, "Buy stamps", None, None).await;
    let (st, body) = api_json(
        core,
        Method::POST,
        &format!("/goals/items/{}/answer", todo.0),
        from,
        Some(&json!({"text": "done"})),
    )
    .await;
    eq! { (st, todo_row(s, todo).await.0.as_str()), (200, "done"), "{from:?} {body}" };
    reads_reopen(core, todo.0, from, None).await;
    let (st, body) = post_reopen(core, todo.0, from).await;
    eq! { (st, todo_row(s, todo).await), (200, ("open".into(), None, None)), "{from:?} {body}" };
}

#[tokio::test]
async fn the_person_opens_again_a_to_do_they_ended() {
    let db = db_init("reopen_person", &["alpha"]);
    let (s, magpie) = (store(&db, 1).await, Magpie::start(Vec::new()));
    let todo = open_key(&s, "Buy stamps", None, Some(EndedBy::Person)).await;
    let (core, _) = start_gated(&db, &magpie, "reopen-person");
    let before = cursor(&s).await;
    let (st, item) = post_reopen(&core, todo.0, Some(OWNER_ADDRESS)).await;
    eq! { (st, &item["state"], &item["on_person"], &item["todo"]["answer"], &item["todo"]["answered_by"]), (200, &json!("waiting"), &json!(true), &Value::Null, &Value::Null), "{item}" };
    eq! { (todo_row(&s, todo).await, events_after(&s, before).await), (("open".into(), None, None), vec![("goals".into(), "todo".into(), todo.0.to_string())]) };
    let open: Value = api_get(&core, "/goals/items?on_person=true")
        .await
        .json()
        .await
        .unwrap();
    let ids: Vec<String> = open["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["id"].as_str().unwrap().into())
        .collect();
    let finished: Value = api_get(&core, "/goals/items?final=true")
        .await
        .json()
        .await
        .unwrap();
    eq! { (ids, &finished["items"]), (vec![todo.0.to_string()], &json!([])) };
}

#[tokio::test]
async fn an_answer_the_core_and_an_open_to_do_are_refused_and_an_unknown_id_is_missing() {
    let db = db_init("reopen_refused", &["alpha"]);
    let (s, magpie) = (store(&db, 1).await, Magpie::start(Vec::new()));
    let days = ["Monday".to_owned(), "Tuesday".to_owned()];
    let asked = NewTodo {
        options: &days,
        recommend: "Monday",
        opened_by: OpenedBy::Agent,
        ..new_todo(None, None, "Which day")
    };
    let answer = open_todo(&s, "alpha", asked).await.expect("opens");
    ok! { close_todo(&s, answer, Some("done"), EndedBy::Agent(Source::Evidence)).await };
    let core_ended = open_key(&s, "The tool passed", None, Some(EndedBy::Core)).await;
    let open = open_key(&s, "Still open", None, None).await;
    let (core, _) = start_gated(&db, &magpie, "reopen-refused");
    for todo in [answer, core_ended, open] {
        assert_refused(&s, &core, todo, 409, "not_reopenable").await;
    }
    let seq = cursor(&s).await;
    let (st, body) = post_reopen(&core, Uuid::nil(), Some(OWNER_ADDRESS)).await;
    eq! { (st, &body["error"]["code"]), (404, &json!("unknown_item")), "{body}" };
    ok! { events_after(&s, seq).await.is_empty() };
}

#[tokio::test]
async fn ending_and_opening_again_follow_one_rule_whether_or_not_owner_devices_are_set() {
    let db = db_init("reopen_one_rule", &["alpha"]);
    let s = store(&db, 1).await;
    {
        let m = Magpie::start(Vec::new());
        let plain = Core::start_with_args(&db, &m, NO_OWNER);
        ends_and_opens_again(&s, &plain, None).await;
    }
    let m = Magpie::start(Vec::new());
    let (with_devices, _) = start_gated(&db, &m, "reopen-devices");
    for from in [Some(OWNER_ADDRESS), Some(OTHER_ADDRESS), None] {
        ends_and_opens_again(&s, &with_devices, from).await;
    }
}

#[tokio::test]
async fn reopening_a_closed_once_key_to_do_is_refused_while_another_open_to_do_holds_that_key() {
    let db = db_init("reopen_once_key_conflict", &["alpha"]);
    let (s, magpie) = (store(&db, 1).await, Magpie::start(Vec::new()));
    let first = open_key(
        &s,
        "First stuck notice",
        Some("stuck:goal-1"),
        Some(EndedBy::Person),
    )
    .await;
    let second = open_key(&s, "Second stuck notice", Some("stuck:goal-1"), None).await;
    let (core, _) = start_gated(&db, &magpie, "reopen-once-key");
    assert_refused(&s, &core, first, 409, "not_reopenable").await;
    ok! { close_todo(&s, second, Some("done"), EndedBy::Person).await };
    reads_reopen(&core, first.0, Some(OWNER_ADDRESS), None).await;
    let (st, item) = post_reopen(&core, first.0, Some(OWNER_ADDRESS)).await;
    eq! { (st, todo_row(&s, first).await), (200, ("open".into(), None, None)), "{item}" };
}

async fn assign(s: &Store, todo: TodoId, agent: &str) -> bool {
    sh! { s, |tx| cg::todo_assign(tx, todo, &AgentId::new(agent)).await }
}
async fn prepare(s: &Store, todo: TodoId, by: &str, line: &str, needs: Option<&str>) -> bool {
    let prepared = Prepared {
        line,
        file: None,
        needs,
    };
    sh! { s, |tx| cg::todo_prepare(tx, todo, &AgentId::new(by), prepared).await }
}
async fn item_of(core: &Core, todo: TodoId) -> Value {
    let path = format!("/goals/items/{}", todo.0);
    let (st, item) = api_json(core, Method::GET, &path, Some(OWNER_ADDRESS), None).await;
    eq! { st, 200, "{item}" };
    item
}
async fn stand(s: &Store, todo: TodoId, goal: cg::GoalId) -> (bool, std::time::SystemTime, i64) {
    let sql = "SELECT w.shown_at IS NULL, g.changed_at, (SELECT count(*) FROM public.pushes)
        FROM goals.todos w JOIN goals.goals g ON g.goal_id = $2 WHERE w.todo_id = $1";
    sh! { s, |tx| { let r = tx.query_one(sql, &[&todo.0, &goal.0]).await?; Ok((r.get(0), r.get(1), r.get(2))) } }
}
fn record(item: &Value) -> Value {
    let mut record = item["todo"]["prepared"].clone();
    ok! { record["at"].is_i64(), "{item}" };
    record.as_object_mut().unwrap().remove("at");
    record
}

#[tokio::test]
async fn an_item_reads_its_assigned_agent_and_prepared_record_and_keeps_the_agent_that_asked() {
    let db = db_init("todo_prepared", &["alpha", "beta", "gamma"]);
    let (s, magpie) = (store(&db, 1).await, Magpie::start(Vec::new()));
    let todo = open_todo(&s, "alpha", new_todo(None, None, "Review the draft"))
        .await
        .unwrap();
    let (core, _) = start_gated(&db, &magpie, "todo-prepared");
    let plain = item_of(&core, todo).await;
    eq! { (plain["todo"].get("assignedAgent"), plain["todo"].get("prepared")), (Some(&Value::Null), Some(&Value::Null)), "{plain}" };

    let seq = cursor(&s).await;
    ok! { assign(&s, todo, "beta").await };
    ok! { !assign(&s, todo, "beta").await };
    eq! { events_after(&s, seq).await, vec![("goals".to_owned(), "todo".to_owned(), todo.0.to_string())] };
    ok! { prepare(&s, todo, "beta", "The draft is read.", Some("Your sign-off.")).await };
    let read = item_of(&core, todo).await;
    eq! { (&read["agent"], &read["todo"]["assignedAgent"]), (&json!("alpha"), &json!("beta")), "{read}" };
    eq! { record(&read), json!({"line": "The draft is read.", "results": null, "needs": "Your sign-off.", "by": "beta"}), "{read}" };

    ok! { prepare(&s, todo, "beta", "The draft is read twice.", None).await };
    let replaced = item_of(&core, todo).await;
    eq! { record(&replaced), json!({"line": "The draft is read twice.", "results": null, "needs": null, "by": "beta"}), "{replaced}" };

    let seq = cursor(&s).await;
    ok! { !prepare(&s, todo, "gamma", "Not mine.", None).await };
    eq! { (item_of(&core, todo).await, events_after(&s, seq).await), (replaced.clone(), vec![]) };

    ok! { assign(&s, todo, "gamma").await };
    ok! { !prepare(&s, todo, "beta", "Too late.", None).await };
    let handed = item_of(&core, todo).await;
    eq! { (&handed["todo"]["assignedAgent"], &handed["agent"], record(&handed)), (&json!("gamma"), &json!("alpha"), record(&replaced)), "{handed}" };

    let listed: Value = api_get(&core, "/goals/items?on_person=true")
        .await
        .json()
        .await
        .unwrap();
    let entry = listed["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["id"] == json!(todo.0.to_string()))
        .unwrap();
    eq! { &entry["todo"], &handed["todo"] };

    ok! { sh! { &s, |tx| cg::todo_close(tx, todo, Some("Signed."), EndedBy::Person, None).await } };
    ok! { !prepare(&s, todo, "gamma", "After the end.", None).await };
    eq! { record(&item_of(&core, todo).await), record(&handed) };
}

/// Covers an older record: a judgement that went ahead on its recommendation, as one could before lina#114.
#[tokio::test]
async fn a_prepare_leaves_a_held_to_do_that_went_ahead_held_and_wakes_nobody() {
    let db = db_init("todo_prepared_held", &["alpha", "beta"]);
    let (s, magpie) = (store(&db, 1).await, Magpie::start(Vec::new()));
    let goal = open_goal(&s, "alpha", "Build the table", None).await;
    let task = plan(&s, goal, &[new_task("Cut the wood", &[])]).await[0];
    let options = ["Oak".to_owned(), "Pine".to_owned()];
    let asked = NewTodo {
        why: "The cut waits on it.",
        recommend: "Oak",
        options: &options,
        judgement: true,
        held: true,
        opened_by: OpenedBy::Agent,
        ..new_todo(Some(goal), Some(task), "Which wood?")
    };
    let todo = open_todo(&s, "alpha", asked).await.unwrap();
    sh! { &s, |tx| cg::went_ahead(tx, goal, todo, "Which wood?", "Oak").await };
    let (core, _) = start_gated(&db, &magpie, "todo-prepared-held");
    let before = item_of(&core, todo).await;
    eq! { (&before["state"], &before["on_person"], &before["todo"]["went_ahead"]), (&json!("waiting"), &json!(false), &json!(true)), "{before}" };
    let held = stand(&s, todo, goal).await;
    eq! { held.0, true };

    ok! { assign(&s, todo, "beta").await };
    ok! { prepare(&s, todo, "beta", "The oak is priced.", None).await };
    let after = item_of(&core, todo).await;
    eq! { (&after["state"], &after["on_person"], &after["todo"]["went_ahead"], &after["todo"]["assignedAgent"]), (&json!("waiting"), &json!(false), &json!(true), &json!("beta")), "{after}" };
    eq! { record(&after)["line"], json!("The oak is priced."), "{after}" };
    eq! { stand(&s, todo, goal).await, held, "the to-do stays held, its goal unchanged and nothing pushed" };
}

#[tokio::test]
async fn a_core_without_owner_flags_takes_no_answer_to_an_approval() {
    let db = db_init("approval_no_owner", &["alpha"]);
    let (s, m) = (store(&db, 1).await, Magpie::start(Vec::new()));
    let core = Core::start_with_args(&db, &m, NO_OWNER);
    let todo = open_todo(
        &s,
        "alpha",
        NewTodo {
            judgement: true,
            opened_by: OpenedBy::Agent,
            options: &["approve".into(), "reject".into()],
            ..new_todo(None, None, "Review the request")
        },
    )
    .await
    .unwrap();
    sc!(&s, "alpha", |tx| cg::todo_approval(
        tx,
        todo,
        &json!({"target": "two pages"})
    )
    .await);
    let path = format!("/goals/items/{}/answer", todo.0);
    for option in ["approve", "reject"] {
        let answer = json!({"option": option});
        let (status, body) = api_json(&core, Method::POST, &path, None, Some(&answer)).await;
        assert_eq!(
            (status, &body["error"]["code"]),
            (403, &json!("not_owner_device")),
            "{option}: {body}"
        );
        let message = body["error"]["message"].as_str().unwrap();
        assert!(
            message.contains("--owner-login") && message.contains("--owner-devices"),
            "{message}"
        );
        assert_eq!(todo_row(&s, todo).await.1, None);
    }
}

#[tokio::test]
async fn expired_approval_from_an_open_view_cannot_authorize_work() {
    let db = db_init("expired_approval", &["alpha"]);
    let (s, m) = (store(&db, 1).await, Magpie::start(Vec::new()));
    let (core, _) = start_gated(&db, &m, "expired-approval");
    let todo = open_todo(
        &s,
        "alpha",
        NewTodo {
            judgement: true,
            opened_by: OpenedBy::Agent,
            options: &["approve".into(), "reject".into()],
            ..new_todo(None, None, "Review the request")
        },
    )
    .await
    .unwrap();
    let approval = json!({"target":"two pages", "code":"delete_for_good", "data":{
        "valid_until": 1, "scope":"page_and_history", "refs":["page:a", "page:b"]
    }});
    sc!(&s, "alpha", |tx| cg::todo_approval(tx, todo, &approval)
        .await);
    let path = format!("/goals/items/{}/answer", todo.0);
    let (status, _) = api_json(
        &core,
        Method::POST,
        &path,
        Some(OWNER_ADDRESS),
        Some(&json!({"option":"approve"})),
    )
    .await;
    assert_eq!(status, 409);
    assert_eq!(todo_row(&s, todo).await.1, None);
}

#[tokio::test]
async fn a_late_answer_from_the_glasses_replaces_nothing_and_takes_no_right_the_device_lacks() {
    let db = db_init("glasses_late_answer", &["alpha"]);
    let (s, m) = (store(&db, 1).await, Magpie::start(Vec::new()));
    let (core, _) = start_gated(&db, &m, "glasses-late-answer");
    let answer = async |todo: TodoId, client: &str, from: &str, option: &str| {
        let path = format!("/goals/items/{}/answer", todo.0);
        let sent = api_req(Method::POST, &core, &path, Some(TOKEN), Some(from))
            .header("x-lina-client", client)
            .json(&json!({"option": option}))
            .send()
            .await
            .unwrap();
        let status = sent.status().as_u16();
        let body: Value = sent.json().await.unwrap();
        (status, body["error"]["code"].as_str().map(str::to_owned))
    };
    let not_open = (409, Some("not_open".to_owned()));
    for (glasses, may_approve) in [(OWNER_ADDRESS, true), (OTHER_ADDRESS, false)] {
        let goal = open_goal(&s, "alpha", "Build a shelf", None).await;
        let ask = async |goal: Option<GoalId>, what: &str, options: &[String], judgement: bool| {
            let new = NewTodo {
                recommend: if judgement { "" } else { "Oak" },
                opened_by: OpenedBy::Agent,
                options,
                judgement,
                ..new_todo(goal, None, what)
            };
            open_todo(&s, "alpha", new).await.unwrap()
        };
        let woods = ["Oak", "Pine", "Ash"].map(String::from);

        // The core kept the first answer and its reply was lost: the same answer sent again is not a second one.
        let kept = ask(Some(goal), "Which shelf?", &woods, false).await;
        assert_eq!(answer(kept, "glasses", glasses, "Pine").await, (200, None));
        assert_eq!(answer(kept, "glasses", glasses, "Pine").await, not_open);
        assert_eq!(todo_row(&s, kept).await.1.as_deref(), Some("Pine"));

        // The phone corrected the default first: the glasses' late answer does not replace the correction.
        let corrected = ask(Some(goal), "Which wood?", &woods, false).await;
        sh! { &s, |tx| cg::went_ahead(tx, goal, corrected, "Which wood?", "Oak").await };
        assert_eq!(
            answer(corrected, "mobile", OWNER_ADDRESS, "Ash").await,
            (200, None)
        );
        assert_eq!(
            answer(corrected, "glasses", glasses, "Pine").await,
            not_open
        );
        assert_eq!(todo_row(&s, corrected).await.1.as_deref(), Some("Ash"));

        let choices = ["approve", "reject"].map(String::from);
        let approval = async |what: &str| {
            let todo = ask(None, what, &choices, true).await;
            let asked = json!({"code": "publish", "target": what});
            sc!(&s, "alpha", |tx| cg::todo_approval(tx, todo, &asked).await);
            todo
        };
        let refused = (403, Some("not_owner_device".to_owned()));
        let waiting = approval(&format!("the plan for {glasses}")).await;
        let expected = if may_approve {
            (200, None)
        } else {
            refused.clone()
        };
        assert_eq!(
            answer(waiting, "glasses", glasses, "approve").await,
            expected
        );
        let kept = may_approve.then_some("approve");
        assert_eq!(todo_row(&s, waiting).await.1.as_deref(), kept);

        // The phone rejected first: a late approval changes nothing on either device.
        let rejected = approval(&format!("the notes for {glasses}")).await;
        assert_eq!(
            answer(rejected, "mobile", OWNER_ADDRESS, "reject").await,
            (200, None)
        );
        let late = if may_approve {
            not_open.clone()
        } else {
            refused
        };
        assert_eq!(answer(rejected, "glasses", glasses, "approve").await, late);
        assert_eq!(todo_row(&s, rejected).await.1.as_deref(), Some("reject"));
    }
}
