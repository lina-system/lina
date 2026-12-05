//! Notices (lina#1655): one line an agent tells the person, never a to-do and never a card. The agent's own word from
//! its goal's session, a core event's notice with the agent's sentence after it, the read and the person's read mark,
//! each answer checked against docs/api/work-client.yaml.

use std::time::Instant;

use lina_core::store::{AgentId, Store};
use lina_core::work::{self, Notice};
use serde_json::{Value, json};

use super::secrets::result;
use super::server::{Core, GOAL_DRIVER_ON, TOKEN};
use super::{
    Answer, Duration, Magpie, NO_ITEM, Reply, agents, client, get, goal, send, store, support, url,
};

/// The notices read, which answers 200.
async fn notices(core: &Core) -> Value {
    let answer = get(core, "work", "GET /notices", "/notices").await;
    assert_eq!(answer.status, 200, "{}", answer.body);
    answer.json()
}

async fn mark(core: &Core, id: &str) -> Answer {
    let answer = send(
        client()
            .post(url(core, &format!("/notices/{id}/read")))
            .header("x-hermes-session-token", TOKEN),
    )
    .await;
    answer.conforms("work", "POST /notices/{id}/read");
    answer
}

/// The `work` events of kind `notice` that name this notice.
async fn events(store: &Store, notice: &str) -> i64 {
    store
        .shared(async |transaction| {
            let sql = "SELECT count(*) FROM memory.events WHERE source = 'work' AND kind = 'notice' AND id = $1";
            Ok(transaction.query_one(sql, &[&notice]).await?.get(0))
        })
        .await
        .unwrap()
}

/// The read once `done` says it holds what the test waits for.
async fn until(core: &Core, what: &str, done: impl Fn(&Value) -> bool) -> Value {
    let deadline = Instant::now() + Duration::from_secs(40);
    loop {
        let read = notices(core).await;
        if done(&read) {
            return read;
        }
        assert!(Instant::now() < deadline, "{what}: {read}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test]
async fn a_goal_session_s_notice_is_its_agent_s_word_and_never_a_to_do_or_a_card() {
    let database = support::database("contract_notice_word");
    agents(&database);
    let store = store(&database).await;
    let (goal, _) = goal(&store, "alpha", "Book the train").await;
    let line = "I took the earlier train, which is easy to change.";
    let call = |id: &str, name: &str, arguments: Value| {
        Reply::Calls(vec![(id.into(), name.into(), arguments)])
    };
    let magpie = Magpie::start(vec![
        call("call_notice", "notice", json!({"line": line})),
        call(
            "call_stop",
            "goal_set",
            json!({"state": "stopped", "why": "booked"}),
        ),
        Reply::Stream(vec!["Stopped.".into()], None),
    ]);
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);

    let deadline = Instant::now() + Duration::from_secs(40);
    let (read, told) = loop {
        let read = notices(&core).await;
        if let (false, Some(told)) = (
            read["notices"].as_array().unwrap().is_empty(),
            result(&magpie, "call_notice"),
        ) {
            break (read, told);
        }
        assert!(
            Instant::now() < deadline,
            "the session wrote no notice or sent no result for call_notice"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    };

    let notice = &read["notices"][0];
    let id = notice["id"].as_str().unwrap();
    assert_eq!(told, json!({"notice_id": id}));
    assert_eq!(
        (
            &notice["kind"],
            &notice["agent"],
            &notice["sentence"],
            &notice["item_id"],
            &notice["data"],
            &notice["read"],
        ),
        (
            &json!("word"),
            &json!("alpha"),
            &json!(line),
            &json!(goal.0),
            &Value::Null,
            &json!(false),
        )
    );
    assert_eq!(read["unread"], 1);
    assert_eq!(events(&store, id).await, 1);
    let todos: i64 = store
        .shared(async |transaction| {
            Ok(transaction
                .query_one("SELECT count(*) FROM work.todos", &[])
                .await?
                .get(0))
        })
        .await
        .unwrap();
    assert_eq!(todos, 0);
    // The stop is told in this chat, and that turn notes the goal change. Neither is the notice.
    let chat: i64 = store
        .scoped(&AgentId::new("alpha"), async |transaction| {
            let sql = "SELECT count(*) FROM memory.messages m
                JOIN memory.conversations c ON m.conversation_id = c.conversation_id::text
                WHERE c.agent_id = 'alpha' AND c.kind = 'app'
                  AND NOT (coalesce(m.native, '{}') ?| ARRAY['ended', 'note'])";
            Ok(transaction.query_one(sql, &[]).await?.get(0))
        })
        .await
        .unwrap();
    assert_eq!(chat, 0);
}

fn facts() -> Value {
    json!({"os": "linux", "arch": "x86_64", "cpus": 1, "memory": 1, "slots": 1, "steady": true, "fast_link": true})
}

async fn join_box(store: &Store) {
    store
        .shared(async |transaction| {
            let keeper = AgentId::new("alpha");
            work::machine_invite(transaction, "box", &keeper, "box", Duration::from_secs(600))
                .await?;
            work::machine_join(transaction, "box", "box-token").await
        })
        .await
        .unwrap();
}

async fn poll(core: &Core, tools: &[&str], failing: Value) {
    let response = client()
        .post(url(core, "/runner/poll"))
        .bearer_auth("box-token")
        .json(
            &json!({"room": 0, "tools": tools, "claims": [], "facts": facts(), "failing": failing}),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200, "{}", response.text().await.unwrap());
}

fn failing(tool: &str, kind: &str) -> Value {
    json!({"tool": tool, "kind": kind, "exit_code": 1, "tail": "not signed in"})
}

async fn utc_day(store: &Store, since: i64) -> String {
    let secs = since as f64;
    store
        .shared(async |transaction| {
            Ok(transaction
                .query_one(
                    "SELECT to_char(to_timestamp($1) AT TIME ZONE 'UTC', 'YYYY-MM-DD')",
                    &[&secs],
                )
                .await?
                .get(0))
        })
        .await
        .unwrap()
}

fn asked(magpie: &Magpie) -> String {
    magpie
        .requests()
        .iter()
        .map(|request| request.body.to_string())
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test]
async fn a_tool_never_proven_on_the_machine_writes_no_notice() {
    let database = support::database("contract_notice_tool_never");
    agents(&database);
    let store = store(&database).await;
    join_box(&store).await;
    let magpie = Magpie::start(vec![Reply::Stream(
        vec!["claude on box stopped working.".into()],
        None,
    )]);
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);

    poll(&core, &[], json!([failing("claude", "no_token")])).await;

    let read = notices(&core).await;
    assert_eq!(read["notices"].as_array().unwrap().len(), 0, "{read}");
    assert!(magpie.requests().is_empty(), "{}", asked(&magpie));
}

#[tokio::test]
async fn a_tool_that_worked_and_then_stopped_is_one_notice_in_the_persons_words() {
    let database = support::database("contract_notice_tool_stopped");
    agents(&database);
    let store = store(&database).await;
    join_box(&store).await;
    let sentence = "claude on box stopped working, so sign in again.";
    let magpie = Magpie::start(vec![Reply::Stream(vec![sentence.into()], None)]);
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);

    poll(&core, &["claude"], json!([])).await;
    poll(&core, &[], json!([failing("claude", "no_token")])).await;

    let read = until(&core, "the sentence never came", |read| {
        read["notices"]
            .as_array()
            .is_some_and(|notices| notices.len() == 1 && notices[0]["sentence"] == sentence)
    })
    .await;
    let notice = &read["notices"][0];
    let since = notice["data"]["tools"][0]["since"].as_i64().unwrap();
    let day = utc_day(&store, since).await;
    let body = asked(&magpie);
    assert_eq!(magpie.requests().len(), 1, "{body}");
    assert!(body.contains("claude"), "{body}");
    assert!(body.contains("box"), "{body}");
    assert!(body.contains(&day), "{body}");
    assert!(body.contains("sign in again"), "{body}");
    assert!(!body.contains("exit_code"), "{body}");
    assert!(!body.contains("no_token"), "{body}");
    assert!(!body.contains("sandbox"), "{body}");
    assert!(!body.contains("not signed in"), "{body}");
    assert!(!body.contains('`'), "{body}");
    assert!(!body.contains("You are Alpha"), "{body}");
    assert_eq!(notice["kind"], "tool_failing");
    assert_eq!(notice["agent"], "alpha");
    assert_eq!(notice["item_id"], Value::Null);
    let id = notice["id"].as_str().unwrap();
    assert_eq!(events(&store, id).await, 2);

    poll(&core, &[], json!([failing("claude", "no_token")])).await;
    let read = notices(&core).await;
    assert_eq!(read["notices"].as_array().unwrap().len(), 1, "{read}");
    assert_eq!(magpie.requests().len(), 1, "{}", asked(&magpie));
}

#[tokio::test]
async fn one_poll_names_every_tool_that_stopped_in_one_notice() {
    let database = support::database("contract_notice_tool_poll");
    agents(&database);
    let store = store(&database).await;
    join_box(&store).await;
    let sentence = "claude and codex on box both stopped working.";
    let magpie = Magpie::start(vec![Reply::Stream(vec![sentence.into()], None)]);
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);

    poll(&core, &["claude", "codex"], json!([])).await;
    poll(
        &core,
        &[],
        json!([failing("codex", "sandbox"), failing("claude", "no_token")]),
    )
    .await;

    let read = until(&core, "the sentence never came", |read| {
        read["notices"]
            .as_array()
            .is_some_and(|notices| notices.len() == 1 && notices[0]["sentence"] == sentence)
    })
    .await;
    let tools: Vec<&str> = read["notices"][0]["data"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["tool"].as_str().unwrap())
        .collect();
    assert_eq!(tools, ["claude", "codex"]);
    let body = asked(&magpie);
    assert_eq!(magpie.requests().len(), 1, "{body}");
    assert!(body.contains("claude"), "{body}");
    assert!(body.contains("codex"), "{body}");
    assert!(body.contains("sign in again"), "{body}");
    assert!(!body.contains("sandbox"), "{body}");
    assert!(!body.contains("exit_code"), "{body}");
    assert!(!body.contains('`'), "{body}");
}

#[tokio::test]
async fn a_notice_whose_sentence_was_not_kept_reads_as_the_cores_sentence() {
    let database = support::database("contract_notice_tool_owed");
    agents(&database);
    let store = store(&database).await;
    join_box(&store).await;
    let magpie = Magpie::start(vec![Reply::Stream(vec!["Stopped.\nSign in.".into()], None)]);
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);

    poll(&core, &["claude"], json!([])).await;
    poll(&core, &[], json!([failing("claude", "sandbox")])).await;

    let read = until(&core, "the core sentence never came", |read| {
        read["notices"].as_array().is_some_and(|notices| {
            notices.len() == 1
                && notices[0]["sentence"]
                    .as_str()
                    .unwrap_or("")
                    .contains("stopped working")
        })
    })
    .await;
    let since = read["notices"][0]["data"]["tools"][0]["since"]
        .as_i64()
        .unwrap();
    let day = utc_day(&store, since).await;
    let sentence = read["notices"][0]["sentence"].as_str().unwrap();
    assert_eq!(sentence, format!("claude on box stopped working on {day}."));
    assert!(!sentence.contains("sandbox"), "{sentence}");
    assert!(!sentence.contains('`'), "{sentence}");
    assert!(!sentence.contains("sign in"), "{sentence}");
}

#[tokio::test]
async fn a_tool_notice_with_no_kept_sentence_reads_in_the_persons_language() {
    let database = support::database("contract_notice_tool_language");
    agents(&database);
    let store = store(&database).await;
    join_box(&store).await;
    let magpie = Magpie::start(vec![
        Reply::Stream(vec!["네.".into()], None),
        Reply::Stream(vec!["Stopped.\nSign in.".into()], None),
    ]);
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    super::talk(&core, "alpha", "기차표").await;

    poll(&core, &["claude"], json!([])).await;
    poll(&core, &[], json!([failing("claude", "sandbox")])).await;

    let read = until(&core, "the sentence never came", |read| {
        read["notices"].as_array().is_some_and(|notices| {
            notices.len() == 1 && notices[0]["sentence"].as_str().unwrap().contains("작동이")
        })
    })
    .await;
    let since = read["notices"][0]["data"]["tools"][0]["since"]
        .as_i64()
        .unwrap();
    let day = utc_day(&store, since).await;
    assert_eq!(
        read["notices"][0]["sentence"],
        format!("box에서 {day}부터 claude 작동이 멈췄습니다.")
    );
}

#[tokio::test]
async fn the_read_is_newest_first_and_a_read_mark_is_one_event_once() {
    let database = support::database("contract_notice_read");
    agents(&database);
    let store = store(&database).await;
    let (goal, _) = goal(&store, "alpha", "Plan the trip").await;
    let data = json!({"machine": "box", "tools": [{"tool": "codex", "kind": "version", "exit_code": null}]});
    let written: Vec<String> = store
        .shared(async |transaction| {
            let (alpha, beta) = (AgentId::new("alpha"), AgentId::new("beta"));
            let first = Notice::Word("I picked the window seat.");
            let second = Notice::ToolFailing(&data);
            let third = Notice::Word("The code review is in.");
            Ok(vec![
                work::notice_add(transaction, &alpha, first, Some(goal.0)).await?,
                work::notice_add(transaction, &alpha, second, None).await?,
                work::notice_add(transaction, &beta, third, None).await?,
            ])
        })
        .await
        .unwrap()
        .iter()
        .map(|notice| notice.0.to_string())
        .collect();
    let magpie = Magpie::start(Vec::new());
    let core = Core::start(&database, &magpie);

    let read = notices(&core).await;
    let ids: Vec<&str> = read["notices"]
        .as_array()
        .unwrap()
        .iter()
        .map(|notice| notice["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, [&written[2], &written[1], &written[0]]);
    assert_eq!(read["unread"], 3);
    // The goal driver is off, so no sentence was asked. The read still says what stopped.
    assert_eq!(
        read["notices"][1]["sentence"],
        "codex on box stopped working."
    );

    let marked = mark(&core, &written[1]).await;
    assert_eq!(marked.status, 200, "{}", marked.body);
    let mut expected = read["notices"][1].clone();
    expected["read"] = json!(true);
    assert_eq!(marked.json(), expected);
    let read = notices(&core).await;
    assert_eq!(read["unread"], 2);
    assert_eq!(read["notices"][1]["read"], true);
    assert_eq!(read["notices"][0]["read"], false);
    assert_eq!(events(&store, &written[1]).await, 2);

    let again = mark(&core, &written[1]).await;
    assert_eq!((again.status, again.json()), (200, expected));
    assert_eq!(events(&store, &written[1]).await, 2);
    assert_eq!(notices(&core).await["unread"], 2);

    for unknown in [NO_ITEM, "not-a-uuid"] {
        let refused = mark(&core, unknown).await;
        assert_eq!(refused.status, 404);
        assert_eq!(refused.json()["error"]["code"], "unknown_notice");
    }
}

#[tokio::test]
async fn reading_through_the_newest_clears_unread_and_before_pages_past_a_shared_time() {
    let database = support::database("contract_notice_through");
    agents(&database);
    let store = store(&database).await;
    let (expected, hi) = store
        .shared(async |transaction| {
            let alpha = AgentId::new("alpha");
            let mut ids = Vec::with_capacity(120);
            for _ in 0..120 {
                ids.push(
                    work::notice_add(transaction, &alpha, Notice::Word("Noted."), None)
                        .await?
                        .0,
                );
            }
            let mut sorted = ids.clone();
            sorted.sort();
            let (lo, hi) = (sorted[0], sorted[1]);
            let rest: Vec<_> = ids
                .into_iter()
                .filter(|id| *id != lo && *id != hi)
                .collect();
            let stamp = "UPDATE work.notices SET at = timestamptz '2020-01-01 00:00:00+00' \
                + make_interval(secs => $2) WHERE notice_id = $1";
            for (index, id) in rest.iter().enumerate().take(99) {
                let secs = 199.0 - index as f64;
                transaction.execute(stamp, &[id, &secs]).await?;
            }
            transaction.execute(stamp, &[&hi, &100_f64]).await?;
            transaction.execute(stamp, &[&lo, &100_f64]).await?;
            for (index, id) in rest.iter().skip(99).enumerate() {
                let secs = 99.0 - index as f64;
                transaction.execute(stamp, &[id, &secs]).await?;
            }
            let mut expected = rest[..99].to_vec();
            expected.push(hi);
            expected.push(lo);
            expected.extend_from_slice(&rest[99..]);
            Ok((expected, hi))
        })
        .await
        .unwrap();
    let magpie = Magpie::start(Vec::new());
    let core = Core::start(&database, &magpie);
    let id_text = |id: &uuid::Uuid| id.to_string();
    let listed = |read: &Value| -> Vec<String> {
        read["notices"]
            .as_array()
            .unwrap()
            .iter()
            .map(|notice| notice["id"].as_str().unwrap().to_owned())
            .collect()
    };

    let read = notices(&core).await;
    let expected_text: Vec<String> = expected.iter().map(id_text).collect();
    assert_eq!(read["unread"], 120);
    assert_eq!(listed(&read), expected_text[..100]);

    let marked = send(
        client()
            .post(url(&core, "/notices/read"))
            .header("x-hermes-session-token", TOKEN)
            .json(&json!({"through": expected_text[0]})),
    )
    .await;
    marked.conforms("work", "POST /notices/read");
    assert_eq!(marked.status, 200, "{}", marked.body);
    assert_eq!(marked.json(), json!({"unread": 0}));
    assert_eq!(events(&store, &expected_text[0]).await, 2);
    assert_eq!(events(&store, &expected_text[1]).await, 1);

    let older = get(
        &core,
        "work",
        "GET /notices",
        &format!("/notices?before={}", id_text(&hi)),
    )
    .await;
    assert_eq!(older.status, 200, "{}", older.body);
    assert_eq!(older.json()["unread"], 0);
    let older_ids = listed(&older.json());
    assert_eq!(older_ids, expected_text[100..]);
    let mut walked = listed(&read);
    walked.extend(older_ids);
    assert_eq!(walked, expected_text);

    let added = store
        .shared(async |transaction| {
            work::notice_add(
                transaction,
                &AgentId::new("alpha"),
                Notice::Word("A later line."),
                None,
            )
            .await
        })
        .await
        .unwrap();
    let read = notices(&core).await;
    assert_eq!(read["unread"], 1);
    assert_eq!(read["notices"][0]["id"], added.0.to_string());
    assert_eq!(read["notices"][0]["read"], false);
    assert_eq!(read["notices"][1]["id"], expected_text[0]);
    assert_eq!(read["notices"][1]["read"], true);
}
