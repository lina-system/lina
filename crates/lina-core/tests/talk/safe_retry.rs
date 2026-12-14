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
    assert_owner_entry(&hist(&core).await);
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
        json!({"title": "Plan the harvest", "purpose": "Honey to sell", "direction": "A date for the honey."}),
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
        json!({"question": "Which day?", "choices": ["Monday", "Friday"], "recommend": "Monday"});
    let room = json!({"question": "Which room?", "choices": ["Oak", "Elm"], "recommend": "Oak"});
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
