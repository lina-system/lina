//! On the core's own loop only: a secret question left unanswered. skill_view asks for a variable its skill needs, the
//! wait runs out and the question becomes the person's to-do. Their answer on the item reaches the conversation's
//! terminal and is stored nowhere: not on the to-do, not on the call, not in the history and not in the message of the
//! turn it starts.

use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use crate::magpie::{Magpie, Reply};
use crate::server::{Core, TOKEN};
use crate::support;
use lina_core::store::{AgentId, Store};
use lina_core::work::{self, NewTodo, OpenedBy};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{alpha, client, history, owner, post, results, stored};

/// The value the person gives; nothing but the conversation's terminal may hold it.
const SECRET: &str = "synthetic-secret-5530";

fn calls(id: &str, name: &str, arguments: Value) -> Reply {
    Reply::Calls(vec![(id.to_owned(), name.to_owned(), arguments)])
}

/// Sends a request with the session token: the response's status and JSON body.
async fn exchange(request: reqwest::RequestBuilder) -> (u16, Value) {
    let response = request
        .header("x-hermes-session-token", TOKEN)
        .send()
        .await
        .unwrap();
    (response.status().as_u16(), response.json().await.unwrap())
}

/// Until the conversation holds `count` complete turns.
async fn completed(database: &support::Database, count: usize) {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let (turns, _) = stored(database).await;
        if turns.iter().filter(|state| *state == "complete").count() >= count {
            return;
        }
        assert!(Instant::now() < deadline, "turns: {turns:?}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn skill(folder: &Path) {
    fs::create_dir_all(folder).unwrap();
    fs::write(
        folder.join("SKILL.md"),
        "---\nname: deploy\ndescription: Deploys the site.\nrequired_environment_variables:\n  - name: SKILL_TEST_TOKEN\n    prompt: The deploy token\n---\n# Deploy\n\nRun the deploy script.\n",
    )
    .unwrap();
}

/// The model views `deploy`, then, in the turn the answer starts, prints the length of the variable and is done.
fn deploys() -> Magpie {
    Magpie::start(vec![
        calls("call_view", "skill_view", json!({"name": "deploy"})),
        calls(
            "call_len",
            "terminal",
            json!({"command": r#"printf %s "${#SKILL_TEST_TOKEN}""#}),
        ),
        Reply::Stream(vec!["Deployed.".into()], None),
    ])
}

/// A core whose question waits a second, so nobody answers it inline and it becomes the person's to-do; the turn that
/// asked, read whole.
async fn asked(database: &support::Database, magpie: &Magpie) -> (Core, Vec<crate::Frame>) {
    let core = Core::launch(database, magpie, &[], &["--question-limit", "1"]);
    skill(&core.home.join("skills/deploy"));
    let first = post(&core, "alpha", "Deploy the site.").await;
    (core, first)
}

/// The output of the command of the last request, which the turn the answer started made.
fn length(magpie: &Magpie) -> Value {
    let sent = magpie.requests();
    assert_eq!(sent.len(), 3);
    let (call, output) = results(&sent[2].body).pop().unwrap();
    assert_eq!(call, "call_len");
    let output: Value = serde_json::from_str(&output).unwrap();
    output["output"].clone()
}

/// lina#106: on the engine the question is a card at once, with no inline wait; the engine's case is engine_talk's
/// engine_skill_view::skill_view_asks_for_a_missing_variable_as_a_card_and_its_value_is_shown_nowhere.
#[tokio::test]
async fn a_secret_question_that_became_a_todo_keeps_its_answer_out_of_the_store() {
    let database = support::database("talk_secret_todo");
    alpha(&database);
    let magpie = deploys();
    let (core, first) = asked(&database, &magpie).await;
    let api = core.agents.strip_suffix("/agents").unwrap().to_owned();
    let (status, listed) = exchange(client().get(format!("{api}/work/items?on_person=true"))).await;
    assert_eq!(status, 200);
    let todos = listed["items"].as_array().unwrap().clone();
    assert_eq!(todos.len(), 1, "{listed}");
    assert!(
        todos[0]["title"]
            .as_str()
            .unwrap()
            .contains("SKILL_TEST_TOKEN"),
        "{listed}"
    );

    let id = todos[0]["id"].as_str().unwrap();
    let (status, _) = exchange(
        client()
            .post(format!("{api}/work/items/{id}/answer"))
            .json(&json!({"text": SECRET})),
    )
    .await;
    assert_eq!(status, 200);
    completed(&database, 2).await;

    let sent = magpie.requests();
    assert_eq!(sent.len(), 3);
    let owner = owner(&database).await;
    let todo = owner
        .query_one(
            "SELECT answer, ended_by, state FROM work.todos WHERE todo_id = $1::text::uuid",
            &[&id],
        )
        .await
        .unwrap();
    // A fixed message, so a failure does not print the value it found.
    assert!(
        todo.get::<_, Option<String>>(0).is_none(),
        "the to-do holds an answer"
    );
    assert_eq!(todo.get::<_, Option<String>>(1).as_deref(), Some("person"));
    assert_eq!(todo.get::<_, String>(2), "done");
    let requests: Vec<String> = sent
        .iter()
        .map(|request| request.body.to_string())
        .collect();
    let history = history(&core, "alpha").await.to_string();
    let logged = core.stderr().join("\n");
    let streamed = format!("{first:?}");
    for (place, text) in [
        ("a request to magpie", requests.join("\n")),
        ("the history", history),
        ("the core's stderr", logged),
        ("the first turn's stream", streamed),
    ] {
        // A fixed message, so a failure does not print the value it found.
        assert!(!text.contains(SECRET), "{place} shows the value");
    }
    for table in [
        "work.todos",
        "memory.messages",
        "memory.tool_calls",
        "memory.turns",
    ] {
        let found: i64 = owner
            .query_one(
                format!(
                    "SELECT count(*) FROM {table} AS kept WHERE strpos(to_jsonb(kept)::text, $1) > 0"
                )
                .as_str(),
                &[&SECRET],
            )
            .await
            .unwrap()
            .get(0);
        assert_eq!(found, 0, "{table} holds the value");
    }
    // The answer turn's command saw the value: its length, and nothing of it.
    assert_eq!(length(&magpie), "21");
}

/// lina#106: on the engine the question is a card at once, with no inline wait; the engine's case is engine_talk's
/// engine_skill_view::words_typed_to_the_conversation_answer_other_questions_and_leave_a_secret_one_open.
#[tokio::test]
async fn words_typed_to_the_conversation_answer_other_questions_and_leave_a_secret_one_open() {
    let database = support::database("talk_secret_typed");
    alpha(&database);
    let magpie = deploys();
    let (core, _) = asked(&database, &magpie).await;
    let owner = owner(&database).await;
    let conversation: Uuid = owner
        .query_one("SELECT conversation_id FROM memory.turns LIMIT 1", &[])
        .await
        .unwrap()
        .get(0);
    // Another question of the conversation that became the person's to-do.
    let once_key = format!("question:{conversation}:clarify:0a1b2c");
    let options = ["Monday".to_owned(), "Friday".to_owned()];
    let store = Store::connect(&database.app_dsn(), 1).await.unwrap();
    let keeper = AgentId::new("alpha");
    let other = store
        .scoped(&keeper, async |transaction| {
            let new = NewTodo {
                goal: None,
                task: None,
                what: "Which day?",
                why: "",
                recommend: "",
                material: "",
                once_key: Some(&once_key),
                options: &options,
                due: None,
                judgement: false,
                held: false,
                opened_by: OpenedBy::Agent,
            };
            work::todo_open(transaction, &keeper, new).await
        })
        .await
        .unwrap()
        .unwrap();

    post(&core, "alpha", "Friday works for me.").await;

    let rows = owner
        .query(
            "SELECT todo_id, state, answer FROM work.todos WHERE once_key LIKE 'question:%'",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(rows.len(), 2);
    for row in rows {
        let (id, state, answer): (Uuid, String, Option<String>) =
            (row.get(0), row.get(1), row.get(2));
        if id == other.0 {
            assert_eq!(
                (state.as_str(), answer.as_deref()),
                ("done", Some("Friday works for me."))
            );
        } else {
            assert_eq!((state.as_str(), answer), ("open", None), "the secret to-do");
        }
    }
    assert_eq!(length(&magpie), "0", "typed words set the variable");
}

/// lina#106: on the engine the question is a card at once, with no inline wait; the engine's case is engine_talk's
/// engine_skill_view::a_secret_answer_too_short_to_mask_is_refused_and_the_card_stays_open.
#[tokio::test]
async fn a_secret_answer_too_short_to_mask_is_refused_and_the_card_stays_open() {
    let database = support::database("talk_secret_short");
    alpha(&database);
    let magpie = deploys();
    let (core, _) = asked(&database, &magpie).await;
    let api = core.agents.strip_suffix("/agents").unwrap();
    let open = move || async move {
        let (status, listed) =
            exchange(client().get(format!("{api}/work/items?on_person=true"))).await;
        assert_eq!(status, 200);
        listed["items"].as_array().unwrap().clone()
    };
    let todos = open().await;
    assert_eq!(todos.len(), 1);
    let id = todos[0]["id"].as_str().unwrap();

    let (status, refused) = exchange(
        client()
            .post(format!("{api}/work/items/{id}/answer"))
            .json(&json!({"text": "short"})),
    )
    .await;

    assert_eq!(status, 400, "{refused}");
    assert_eq!(refused["error"]["code"], "secret_too_short", "{refused}");
    assert_eq!(open().await.len(), 1, "the card closed");
    let kept: i64 = owner(&database)
        .await
        .query_one(
            "SELECT count(*) FROM work.todos WHERE answer IS NOT NULL OR state <> 'open'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(kept, 0);
    assert_eq!(
        magpie.requests().len(),
        1,
        "a refused answer started a turn"
    );
}
