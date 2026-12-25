//! A message the client made an id for posts once however often the client sends it (lina#32): a retry after no answer
//! reuses the id, so a flaky connection never posts twice.

use super::*;
use crate::input::session;

const ID: &str = "5f0c6a52-1d9b-4c43-8e0a-3a1b2c3d4e5f";
const OTHER_ID: &str = "0b6e8f1a-77c2-4d0e-9a53-b1c2d3e4f5a6";
const HOLD: &str = r#"touch "$TMPDIR/running"; until [ -e "$TMPDIR/release" ]; do sleep 0.05; done; echo released"#;

fn with_id(mut body: Value, id: &str) -> Value {
    body["id"] = json!(id);
    body
}

/// The message id of a message sent with `ID`: the agent and the id as 32 lowercase hex digits, no hyphens.
fn own_id() -> String {
    format!("agent:alpha:{}", ID.replace('-', ""))
}

fn assert_owner_entry(history: &Value) {
    assert!(
        said(history)
            .iter()
            .any(|(id, role, _)| *id == json!(own_id()) && role == "user"),
        "the history entry of a message sent with id {ID} has the id {}",
        own_id()
    );
}

async fn owner_rows(db: &Database) -> i64 {
    db_one(
        db,
        "SELECT count(*) FROM talk.messages WHERE role = 'user' AND speaker = 'owner'",
    )
    .await
}

async fn sent(core: &Core, body: &Value) -> Vec<Frame> {
    frames(&whole(talk(core, "alpha", body.clone()).await).await)
}

fn assert_duplicate(answer: &[Frame], first: &Value) {
    ev_is(answer, "talk.started done");
    assert_eq!(answer[0].data["delivery"], "duplicate");
    assert_eq!(answer[0].data["message_id"], *first);
}

/// A first message that holds its turn in a tool call until the test releases it, so the turn is still running when
/// a repeat arrives. Returns the first answer's stream and the file that lets the tool end.
async fn long_job(core: &Core, body: Value) -> (reqwest::Response, PathBuf) {
    let first = talk(core, "alpha", body).await;
    let running = written(&core.home, "running").await;
    (first, running.with_file_name("release"))
}

#[tokio::test]
async fn a_repeat_after_the_first_finished_posts_nothing() {
    let (db, m, core) = start_alpha("retry_after_done", rs! { says("Noted.") });
    let body = with_id(typed("Buy milk."), ID);
    let first = sent(&core, &body).await;
    done(&first);

    let second = sent(&core, &body).await;
    assert_duplicate(&second, &first[0].data["message_id"]);
    assert_eq!(owner_rows(&db).await, 1);
    assert_eq!(db_cnt(&db, "talk.turns").await, 1);
    assert_eq!(m.requests().len(), 1);
    let history = hist(&core).await;
    assert!(
        said(&history)
            .iter()
            .any(|(id, role, _)| *id == second[0].data["message_id"] && role == "user"),
        "the client finds the outcome of its message in the history"
    );
    // The contract: the id the client made is the message's id in the history, with no help from talk.started.
    assert_eq!(first[0].data["message_id"], json!(own_id()));
    assert_owner_entry(&history);
}

#[tokio::test]
async fn a_repeat_is_answered_before_its_references_are_read_again() {
    let db = alpha_db("retry_grown_file");
    let notes = workdir(&db, "retry_grown_file").join("notes.txt");
    fs::write(&notes, "Buy milk.").unwrap();
    let (m, core) = run(&db, rs! { says("Noted.") });
    let body = with_id(typed("Read @file:notes.txt"), ID);
    let first = sent(&core, &body).await;
    done(&first);

    // The file the accepted message named has grown past what a message may bring in: a new message with it is
    // refused, and the repeat of the accepted one is still that message.
    db_batch(
        &db,
        "UPDATE world.agents SET context_window = 10 WHERE agent_id = 'alpha'",
    )
    .await;
    fs::write(&notes, "x".repeat(4000)).unwrap();
    let (status, _) = post_json(&core, "/agents/alpha/talk", &typed("Read @file:notes.txt")).await;
    assert_eq!(status, 413);
    assert_duplicate(&sent(&core, &body).await, &first[0].data["message_id"]);
    assert_eq!(owner_rows(&db).await, 1);
    assert_eq!(m.requests().len(), 1);
}

#[tokio::test]
async fn a_repeat_while_the_first_turn_runs_is_neither_queued_nor_steered() {
    for after_this in [false, true] {
        let name = format!("retry_while_running_{after_this}");
        let (db, m, core) = start_alpha(&name, rs! { bash("call_wait", HOLD), says("Done.") });
        let body = with_id(typed("Start the long job."), ID);
        let (mut first, release) = long_job(&core, body.clone()).await;

        let mut again = body.clone();
        again["after_this"] = json!(after_this);
        let repeat = sent(&core, &again).await;
        fs::write(release, "").unwrap();
        let mut b1 = String::new();
        read(&mut first, &mut b1, None).await;
        let first = frames(&b1);
        done(&first);

        assert_duplicate(&repeat, &first[0].data["message_id"]);
        assert_eq!(owner_rows(&db).await, 1, "after_this {after_this}");
        assert_eq!(turns(&db).await, ["complete"], "after_this {after_this}");
        assert_eq!(m.requests().len(), 2, "the tool round and its answer");
    }
}

#[tokio::test]
async fn a_repeat_of_a_steered_message_that_still_waits_posts_it_once() {
    let (db, m, core) = start_alpha(
        "retry_steered_waiting",
        rs! { bash("call_wait", HOLD), says("Changed course.") },
    );
    let (mut first, release) = long_job(&core, typed("Start the long job.")).await;
    let body = with_id(typed("Do the short one instead."), ID);
    let (mut steer, mut b2) = (talk(&core, "alpha", body.clone()).await, String::new());
    read(&mut steer, &mut b2, Some("event: talk.started")).await;
    let repeat = sent(&core, &body).await;
    fs::write(release, "").unwrap();
    let mut b1 = String::new();
    read(&mut first, &mut b1, None).await;
    read(&mut steer, &mut b2, None).await;
    done(&frames(&b1));

    let steered = frames(&b2);
    assert_eq!(steered[0].data["delivery"], "steered");
    assert_duplicate(&repeat, &steered[0].data["message_id"]);
    assert_eq!(
        owner_rows(&db).await,
        2,
        "the first message and the steered one once"
    );
    assert_eq!(turns(&db).await, ["complete"]);
    assert_eq!(m.requests().len(), 2);

    let again = sent(&core, &body).await;
    assert_duplicate(&again, &steered[0].data["message_id"]);
    assert_eq!(
        owner_rows(&db).await,
        2,
        "a repeat after the turn took it posts nothing either"
    );
    assert_eq!(steered[0].data["message_id"], json!(own_id()));
    let history = hist(&core).await;
    assert_owner_entry(&history);
    let joined: Vec<&Value> = arr(&history["messages"])
        .iter()
        .filter(|entry| entry["role"] == "user")
        .map(|entry| &entry["steered_into"])
        .collect();
    assert_eq!(joined, [&Value::Null, &frames(&b1)[0].data["message_id"]]);
}

#[tokio::test]
async fn a_client_that_dropped_the_connection_repeats_and_posts_once() {
    let (db, m, core) = start_alpha("retry_dropped", rs! { says("Noted.") });
    let body = with_id(typed("Buy milk."), ID);
    drop(talk(&core, "alpha", body.clone()).await);

    let repeat = sent(&core, &body).await;
    assert_eq!(repeat[0].data["delivery"], "duplicate");
    ended_turns(&db, 1).await;
    assert_eq!(owner_rows(&db).await, 1);
    assert_eq!(db_cnt(&db, "talk.turns").await, 1);
    assert_eq!(m.requests().len(), 1);
}

#[tokio::test]
async fn requests_with_one_id_that_arrive_together_post_once() {
    let (db, m, core) = start_alpha("retry_together", rs! { says("Noted.") });
    let body = with_id(typed("Buy milk."), ID);
    let core = std::sync::Arc::new(core);
    let tasks: Vec<_> = (0..6)
        .map(|_| {
            let (core, body) = (core.clone(), body.clone());
            tokio::spawn(async move { sent(&core, &body).await })
        })
        .collect();
    let mut answers = Vec::new();
    for task in tasks {
        answers.push(task.await.unwrap());
    }
    let repeats = answers
        .iter()
        .filter(|a| a[0].data["delivery"] == "duplicate")
        .count();
    assert_eq!(repeats, 5, "one request posted, the others repeated it");
    ended_turns(&db, 1).await;
    assert_eq!(owner_rows(&db).await, 1);
    assert_eq!(m.requests().len(), 1);
}

#[tokio::test]
async fn another_id_or_none_is_another_message() {
    let (db, m, core) = start_alpha(
        "retry_on_purpose",
        rs! { says("One."), says("Two."), says("Three."), says("Four.") },
    );
    for body in [
        with_id(typed("Same words."), ID),
        with_id(typed("Same words."), OTHER_ID),
        typed("Same words."),
        typed("Same words."),
    ] {
        let answer = sent(&core, &body).await;
        done(&answer);
        assert!(
            answer[0].data.get("delivery").is_none(),
            "{:?}",
            answer[0].data
        );
    }
    assert_eq!(owner_rows(&db).await, 4);
    assert_eq!(m.requests().len(), 4);
}

#[tokio::test]
async fn an_id_that_is_not_a_uuid_is_refused() {
    let (db, m, core) = start_alpha("retry_bad_id", rs! { says("Noted.") });
    for id in [json!("not-a-uuid"), json!(""), json!(7), json!(["a"])] {
        let mut body = typed("Buy milk.");
        body["id"] = id.clone();
        let (status, refused) = post_json(&core, "/agents/alpha/talk", &body).await;
        assert!(
            status == 400 && refused["error"]["code"] == "invalid_talk_body",
            "{id}: {status} {refused}"
        );
    }
    assert_eq!(owner_rows(&db).await, 0);
    assert!(m.requests().is_empty());
}

#[tokio::test]
async fn an_id_another_agent_used_is_refused_and_stores_nothing() {
    let (db, m, core) = start_agents(
        "retry_other_agent",
        &["alpha", "beta"],
        rs! { says("For alpha.") },
    );
    let body = with_id(typed("Buy milk."), ID);
    done(&sent(&core, &body).await);

    let (status, refused) = post_json(&core, "/agents/beta/talk", &body).await;
    assert!(
        status == 409 && refused["error"]["code"] == "id_in_use",
        "{status} {refused}"
    );
    let beta: i64 = db_one(
        &db,
        "SELECT count(*) FROM talk.turns WHERE agent_id = 'beta'",
    )
    .await;
    assert_eq!(beta, 0);
    assert_eq!(owner_rows(&db).await, 1);
    assert_eq!(m.requests().len(), 1);
    assert_eq!(
        sent(&core, &body).await[0].data["delivery"],
        "duplicate",
        "alpha's own repeat still answers"
    );
}

#[tokio::test]
async fn an_id_that_names_a_turn_that_is_not_an_owner_message_is_refused() {
    let (db, m, core) = start_alpha("retry_not_a_message", rs! { says("Noted.") });
    done(&say(&core, "Hello.").await);
    let turn = uuid::Uuid::new_v4();
    db_exec(
        &db,
        "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
         SELECT $1, agent_id, conversation_id, 'complete', model, reasoning_effort FROM talk.turns LIMIT 1",
        &[&turn],
    )
    .await;
    let (status, refused) = post_json(
        &core,
        "/agents/alpha/talk",
        &with_id(typed("Buy milk."), &turn.to_string()),
    )
    .await;
    assert!(
        status == 409 && refused["error"]["code"] == "id_in_use",
        "{status} {refused}"
    );
    assert_eq!(owner_rows(&db).await, 1, "only the first message");
    assert_eq!(m.requests().len(), 1);
}

fn goal_session_turns() -> Vec<(&'static str, Reply)> {
    let open = call1(
        "open",
        "goal_open",
        json!({"title": "Plan the harvest", "purpose": "Honey to sell", "direction": "A date for the honey.", "expected": "A harvest date is picked.", "how": "proceed"}),
    );
    vec![
        ("app", open),
        ("app", says("Opened.")),
        ("goal", says("Planning.")),
        ("goal", says("Planning.")),
        ("goal", says("Planning.")),
    ]
}

#[tokio::test]
async fn a_repeat_on_an_item_posts_nothing_either() {
    let db = alpha_db("retry_item");
    let m = Magpie::keyed(session, goal_session_turns());
    let core = Core::start(&db, &m);
    done(&say(&core, "Plan the harvest.").await);
    let goal: String = db_one(&db, "SELECT goal_id::text FROM goals.goals").await;
    let path = format!("/goals/items/{goal}/talk");
    let body = with_id(typed("Where does it stand?"), ID);
    let post = async |body: &Value| {
        let r = client()
            .post(format!("{}{path}", api(&core)))
            .header("x-lina-token", TOKEN)
            .json(body)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        frames(&whole(r).await)
    };
    let first = post(&body).await;
    done(&first);
    let before = m.requests().len();
    let second = post(&body).await;
    assert_duplicate(&second, &first[0].data["message_id"]);
    let in_goal: i64 = db_one(
        &db,
        "SELECT count(*) FROM talk.messages AS m JOIN talk.conversations AS c ON c.conversation_id::text = m.conversation_id
         WHERE c.kind = 'goal' AND m.speaker = 'owner'",
    )
    .await;
    assert_eq!(in_goal, 1);
    assert_eq!(m.requests().len(), before, "the repeat asked no model");

    let history = get_json(&core, &path).await;
    let own = arr(&history["messages"])
        .iter()
        .find(|entry| entry["id"] == first[0].data["message_id"])
        .unwrap();
    assert!(
        own["steered_into"].is_null(),
        "the message opened its turn, though the goal's state is stored before it: {own}"
    );
}

#[tokio::test]
async fn one_message_written_on_an_item_is_in_the_agents_history_and_the_items() {
    let (db, _m, core) = start_alpha("retry_item_views", rs! { says("Noted.") });
    let item = open_todo_why(
        &db,
        "alpha",
        "Call the plumber",
        "The pipes wait.",
        None,
        &[],
    )
    .await;
    let path = format!("/goals/items/{item}/talk");
    let told = client()
        .post(format!("{}{path}", api(&core)))
        .header("x-lina-token", TOKEN)
        .json(&with_id(typed("Tomorrow morning is fine."), ID))
        .send()
        .await
        .unwrap();
    assert_eq!(told.status(), 200);
    ended_turns(&db, 1).await;

    let uid: String = db_one(&db, "SELECT uid FROM talk.messages WHERE speaker = 'owner'").await;
    let agents = hist(&core).await;
    let items = get_json(&core, &path).await;
    for (view, history) in [("the agent's", &agents), ("the item's", &items)] {
        let own: Vec<&Value> = arr(&history["messages"])
            .iter()
            .filter(|m| m["id"] == uid.as_str())
            .collect();
        assert_eq!(own.len(), 1, "{view} history lists the message once");
        assert_eq!(
            own[0]["ref"],
            json!({"kind": "item", "id": item.to_string()}),
            "{view} history points the message at the item"
        );
    }
    assert_eq!(owner_rows(&db).await, 1);
}

#[tokio::test]
async fn a_numbered_notice_reply_is_taken_once_even_after_the_card_closes() {
    let ask =
        json!({"question": "Which day?", "choices": ["Monday", "Friday"], "recommend": "Monday", "reason": "Everyone is free on Monday."});
    let room = json!({"question": "Which room?", "choices": ["Oak", "Elm"], "recommend": "Oak", "reason": "Oak seats everyone."});
    let (db, _m, core) = start_alpha(
        "retry_notice_reply",
        rs! { call1("ask_day", "clarify", ask), call1("ask_room", "clarify", room), says("I asked."), says("Friday it is.") },
    );
    say_ok(&core, "Book the meeting.").await;
    let card = on_person(&core).await.remove(0);
    assert_eq!(card["todo"]["clarification"], true);
    assert_eq!(card["title"], "Which day?");
    let show =
        "UPDATE goals.todos SET shown_at = now() WHERE what = 'Which room?' AND shown_at IS NULL";
    assert_eq!(db_exec(&db, show, &[]).await, 1);
    let id = vs(&card, "id");
    let body = with_id(typed("2"), ID);
    let send = || {
        client()
            .post(format!("{}/goals/items/{id}/talk", api(&core)))
            .header("x-lina-token", TOKEN)
            .json(&body)
            .send()
    };
    let (left, right) = tokio::try_join!(send(), send()).unwrap();
    let mut first = frames(&whole(left).await);
    let mut concurrent = frames(&whole(right).await);
    if first[0].data["delivery"] == "duplicate" {
        std::mem::swap(&mut first, &mut concurrent);
    }
    ev_end(&first, "run.completed done");
    assert_duplicate(&concurrent, &first[0].data["message_id"]);
    let again = frames(&whole(send().await.unwrap()).await);
    assert_duplicate(&again, &first[0].data["message_id"]);
    assert_eq!(item_json(&core, id).await["todo"]["answer"], "Friday");
    let room: String = db_one(
        &db,
        "SELECT state FROM goals.todos WHERE what = 'Which room?'",
    )
    .await;
    assert_eq!(room, "open");
    assert_eq!(db_cnt(&db, "talk.turns").await, 2);
    assert_eq!(owner_rows(&db).await, 2);
}

pub(crate) fn engine_wrapper(name: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("steer-gate-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let real = crate::server::engine();
    let script = dir.join("engine.sh");
    fs::write(
        &script,
        format!("#!/bin/sh\nexec '{}' \"$@\"\n", real.display()),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    script
}

async fn assert_no_ack_yet(resp: &mut reqwest::Response, body: &mut String) {
    let deadline = Instant::now() + Duration::from_millis(250);
    while Instant::now() < deadline {
        match tokio::time::timeout_at(deadline.into(), resp.chunk()).await {
            Ok(Ok(Some(chunk))) => {
                body.push_str(&String::from_utf8_lossy(&chunk));
                assert!(
                    !body.contains("event: talk.started") && !body.contains("event: done"),
                    "stream reported completion while storage was pending: {body:?}"
                );
            }
            Ok(Ok(None)) => panic!("stream ended while storage was pending: {body:?}"),
            Ok(Err(error)) => panic!("stream error while storage was pending: {error}"),
            Err(_) => break,
        }
    }
}

fn parse_events(body: &str) -> Vec<Frame> {
    fn field<'a>(block: &'a str, name: &str) -> &'a str {
        block
            .lines()
            .find_map(|line| line.strip_prefix(name))
            .unwrap_or_else(|| panic!("no {name:?} in {block:?}"))
    }
    body.split("\n\n")
        .filter(|block| !block.trim().is_empty() && !block.starts_with(':'))
        .map(|block| Frame {
            event: field(block, "event: ").to_owned(),
            data: serde_json::from_str(field(block, "data: ")).unwrap(),
        })
        .collect()
}

#[tokio::test]
async fn a_steered_message_and_its_retry_wait_until_storage_commits() {
    let (db, m, core) = start_alpha(
        "retry_steer_pending",
        rs! { bash("call_wait", HOLD), says("Handled with steer.") },
    );
    let (mut first, release) = long_job(&core, typed("Start the long job.")).await;

    // Hold talk.messages writes so steer::take blocks before committing the owner row.
    let mut blocker = owner(&db).await;
    let tx = blocker.transaction().await.unwrap();
    tx.batch_execute("LOCK TABLE talk.messages IN SHARE ROW EXCLUSIVE MODE")
        .await
        .unwrap();

    let body = with_id(typed("Steer me."), ID);
    let (mut steered, mut b_steer) = (talk(&core, "alpha", body.clone()).await, String::new());
    let (mut retry, mut b_retry) = (talk(&core, "alpha", body).await, String::new());

    assert_no_ack_yet(&mut steered, &mut b_steer).await;
    assert_no_ack_yet(&mut retry, &mut b_retry).await;
    assert_eq!(
        owner_rows(&db).await,
        1,
        "steer is not persisted while held"
    );

    tx.commit().await.unwrap();
    read(&mut steered, &mut b_steer, None).await;
    read(&mut retry, &mut b_retry, None).await;
    fs::write(release, "").unwrap();
    let mut b_first = String::new();
    read(&mut first, &mut b_first, None).await;
    done(&frames(&b_first));

    let steered = frames(&b_steer);
    let retry = frames(&b_retry);
    ev_is(&steered, "talk.started done");
    assert_eq!(steered[0].data["delivery"], "steered");
    assert_eq!(steered[0].data["message_id"], json!(own_id()));
    assert_duplicate(&retry, &steered[0].data["message_id"]);
    assert_eq!(owner_rows(&db).await, 2, "opening row plus one steered row");
    assert_eq!(turns(&db).await, ["complete"]);
    assert_eq!(m.requests().len(), 2);
    assert_owner_entry(&hist(&core).await);
}

#[tokio::test]
async fn killing_core_after_steered_ack_preserves_message_and_dedupes_retry() {
    let (db, m, core) = start_alpha(
        "retry_steer_kill",
        rs! { bash("call_wait", HOLD), says("Changed course.") },
    );
    let (_first, _release) = long_job(&core, typed("Start the long job.")).await;
    let body = with_id(typed("Persist before ack."), ID);
    let (mut steer, mut b_steer) = (talk(&core, "alpha", body.clone()).await, String::new());
    read(&mut steer, &mut b_steer, Some("event: talk.started")).await;
    let ack = parse_events(&b_steer);
    assert_eq!(ack[0].event, "talk.started");
    assert_eq!(ack[0].data["delivery"], "steered");
    assert_eq!(ack[0].data["message_id"], json!(own_id()));

    drop(core);

    let core = Core::start(&db, &m);
    let before_requests = m.requests().len();
    let before_turns = db_cnt(&db, "talk.turns").await;

    let retry = sent(&core, &body).await;
    assert_duplicate(&retry, &json!(own_id()));
    assert_eq!(db_cnt(&db, "talk.turns").await, before_turns);
    assert_eq!(m.requests().len(), before_requests);
    assert_eq!(owner_rows(&db).await, 2);

    let history = hist(&core).await;
    let matching: Vec<_> = said(&history)
        .into_iter()
        .filter(|(id, role, _)| *id == json!(own_id()) && role == "user")
        .collect();
    assert_eq!(matching.len(), 1);
    assert!(
        matching[0]
            .2
            .as_str()
            .unwrap()
            .ends_with("Persist before ack.")
    );
}

#[tokio::test]
async fn a_stopped_or_failed_steer_reports_no_success_and_never_runs_later() {
    // 1. Stop before the step takes the steer.
    {
        let (db, m, core) = start_alpha("retry_steer_stop", rs! { says("Fresh turn.") });

        // Block start() at lines::count so the first turn is active before converse() takes steers.
        let mut blocker = owner(&db).await;
        let tx = blocker.transaction().await.unwrap();
        tx.batch_execute("LOCK TABLE talk.session_lines IN ACCESS EXCLUSIVE MODE")
            .await
            .unwrap();

        let (mut first, mut b_first) = (send(&core, "alpha", "First.").await, String::new());
        read(&mut first, &mut b_first, Some("event: run.started")).await;

        let body = with_id(typed("DISCARDED_STOP"), ID);
        let (mut steered, mut b_steer) = (talk(&core, "alpha", body.clone()).await, String::new());
        let (mut retry, mut b_retry) = (talk(&core, "alpha", body).await, String::new());
        assert_no_ack_yet(&mut steered, &mut b_steer).await;
        assert_no_ack_yet(&mut retry, &mut b_retry).await;

        let status = client()
            .post(format!("{}/alpha/talk/stop", core.agents))
            .header("x-lina-token", TOKEN)
            .send()
            .await
            .unwrap()
            .status();
        assert_eq!(status, 204);
        tx.commit().await.unwrap();

        read(&mut steered, &mut b_steer, None).await;
        read(&mut retry, &mut b_retry, None).await;
        read(&mut first, &mut b_first, None).await;

        for (label, raw) in [("steer", &b_steer), ("retry", &b_retry)] {
            let evs = parse_events(raw);
            assert!(
                !evs.iter().any(|f| f.event == "talk.started"),
                "{label} must not report talk.started: {evs:?}"
            );
            ev_is(&evs, "run.cancelled done");
        }
        assert_eq!(owner_rows(&db).await, 1);

        let later = say(&core, "After stop.").await;
        done(&later);
        assert_eq!(reply_text(&later), "Fresh turn.");
        assert!(
            !requests(&m)
                .iter()
                .any(|req| json!(req).to_string().contains("DISCARDED_STOP"))
        );
        let discarded: i64 = db_one(
            &db,
            "SELECT count(*) FROM talk.messages WHERE content LIKE '%DISCARDED_STOP%'",
        )
        .await;
        assert_eq!(discarded, 0);
    }

    // 2. Fail the steer insert in the store.
    {
        let (db, m, core) = start_alpha("retry_steer_fail_insert", rs! { says("After failure.") });

        db_batch(
            &db,
            "CREATE FUNCTION talk.fail_steer_insert() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN
                 IF NEW.content LIKE '%DISCARDED_FAIL%' THEN
                     RAISE EXCEPTION 'simulated steer insert failure';
                 END IF;
                 RETURN NEW;
             END;
             $$;
             CREATE TRIGGER fail_steer_insert
                 BEFORE INSERT ON talk.messages
                 FOR EACH ROW EXECUTE FUNCTION talk.fail_steer_insert();",
        )
        .await;

        let mut blocker = owner(&db).await;
        let tx = blocker.transaction().await.unwrap();
        tx.batch_execute("LOCK TABLE talk.session_lines IN ACCESS EXCLUSIVE MODE")
            .await
            .unwrap();

        let (mut first, mut b_first) = (send(&core, "alpha", "First.").await, String::new());
        read(&mut first, &mut b_first, Some("event: run.started")).await;

        let body = with_id(typed("DISCARDED_FAIL"), ID);
        let (mut steered, mut b_steer) = (talk(&core, "alpha", body.clone()).await, String::new());
        let (mut retry, mut b_retry) = (talk(&core, "alpha", body).await, String::new());
        assert_no_ack_yet(&mut steered, &mut b_steer).await;
        assert_no_ack_yet(&mut retry, &mut b_retry).await;

        tx.commit().await.unwrap();
        read(&mut steered, &mut b_steer, None).await;
        read(&mut retry, &mut b_retry, None).await;
        read(&mut first, &mut b_first, None).await;

        for (label, raw) in [("steer", &b_steer), ("retry", &b_retry)] {
            let evs = parse_events(raw);
            assert!(
                !evs.iter().any(|f| f.event == "talk.started"),
                "{label} must not report talk.started: {evs:?}"
            );
            ev_is(&evs, "error done");
            assert_eq!(evs[0].data["cause"], "store");
        }
        assert_eq!(owner_rows(&db).await, 1);

        db_batch(
            &db,
            "DROP TRIGGER fail_steer_insert ON talk.messages;
             DROP FUNCTION talk.fail_steer_insert();",
        )
        .await;

        let later = say(&core, "After failure.").await;
        done(&later);
        assert_eq!(reply_text(&later), "After failure.");
        assert!(
            !requests(&m)
                .iter()
                .any(|req| json!(req).to_string().contains("DISCARDED_FAIL"))
        );
        let discarded: i64 = db_one(
            &db,
            "SELECT count(*) FROM talk.messages WHERE content LIKE '%DISCARDED_FAIL%'",
        )
        .await;
        assert_eq!(discarded, 0);
    }
}

#[tokio::test]
async fn a_retry_racing_fallback_admission_commits_one_message_and_one_turn() {
    use std::os::unix::fs::PermissionsExt as _;
    let db = alpha_db("retry_steer_fallback");
    let m = Magpie::start(rs! { says("Fallback turn answer.") });
    let script = engine_wrapper("fallback");
    let core = Core::start_with_args(&db, &m, &["--engine", script.to_str().unwrap()]);

    // Pause turn 1 in start() before launch(), then make launch() fail so turn 1 ends without taking the steer.
    let mut start_blocker = owner(&db).await;
    let start_tx = start_blocker.transaction().await.unwrap();
    start_tx
        .batch_execute("LOCK TABLE talk.session_lines IN ACCESS EXCLUSIVE MODE")
        .await
        .unwrap();

    let (mut first, mut b_first) = (send(&core, "alpha", "First.").await, String::new());
    read(&mut first, &mut b_first, Some("event: run.started")).await;

    let body = with_id(typed("Fallback opening."), ID);
    let (mut steer, mut b_steer) = (talk(&core, "alpha", body.clone()).await, String::new());
    assert_no_ack_yet(&mut steer, &mut b_steer).await;

    // Hold talk.messages writes so fallback admission blocks mid-commit after turn 1 ends.
    let mut admit_blocker = owner(&db).await;
    let admit_tx = admit_blocker.transaction().await.unwrap();
    admit_tx
        .batch_execute("LOCK TABLE talk.messages IN SHARE ROW EXCLUSIVE MODE")
        .await
        .unwrap();

    fs::set_permissions(&script, fs::Permissions::from_mode(0o644)).unwrap();
    start_tx.commit().await.unwrap();
    read(&mut first, &mut b_first, Some("event: done")).await;
    ended_turns(&db, 1).await;
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

    // Race a retry while fallback admission is in flight.
    let (mut retry, mut b_retry) = (talk(&core, "alpha", body).await, String::new());
    assert_no_ack_yet(&mut steer, &mut b_steer).await;
    assert_no_ack_yet(&mut retry, &mut b_retry).await;

    admit_tx.commit().await.unwrap();

    read(&mut first, &mut b_first, None).await;
    read(&mut steer, &mut b_steer, None).await;
    read(&mut retry, &mut b_retry, None).await;

    let opened = frames(&b_steer);
    let retry = frames(&b_retry);
    done(&opened);
    assert!(
        opened[0].data.get("delivery").is_none(),
        "fallback admission opens a new turn: {:?}",
        opened[0].data
    );
    assert_eq!(opened[0].data["message_id"], json!(own_id()));
    assert_eq!(reply_text(&opened), "Fallback turn answer.");
    assert_duplicate(&retry, &opened[0].data["message_id"]);
    assert_eq!(
        owner_rows(&db).await,
        2,
        "first turn plus one fallback opening"
    );
    assert_eq!(turns(&db).await, ["failed", "complete"]);
    assert_eq!(m.requests().len(), 1);
    assert_owner_entry(&hist(&core).await);
}
