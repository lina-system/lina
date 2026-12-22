//! A stored prompt names the other agents the core serves, by name, id and domain (lina#139).

use super::*;

const WHO: &str = "You are Alpha, a LINA agent.\nYour domain: Keeps the calendar.";
const PERSONA: &str = "Alpha answers warmly.";
const LISTED: &str = "The other LINA agents, with the id the tools take for each:\n- Beta, id b: Handles deliveries.";
const DELTA: &str = "- Delta, id d: Books the rooms.";

fn agent(db: &Database, id: &str, model: bool, name: &str, domain: &str) {
    let mut args = vec![
        "agent",
        "set",
        id,
        "--display-name",
        name,
        "--specialty",
        domain,
    ];
    if model {
        args.extend(["--model", "test-model"]);
    }
    if id == "a" {
        args.extend(["--persona", PERSONA]);
    }
    db.lina_core(&args);
}

fn served(name: &str) -> Database {
    let db = database(name);
    agent(&db, "a", true, "Alpha", "Keeps the calendar.");
    agent(&db, "b", true, "Beta", "Handles deliveries.");
    agent(&db, "c", false, "Gamma", "Paints the walls.");
    db
}

fn session(r: &Request) -> &'static str {
    let goal = r.body["tools"]
        .as_array()
        .is_some_and(|t| t.iter().any(|x| x["function"]["name"] == "plan"));
    match (goal, sys(r).contains("You are Alpha,")) {
        (false, _) => "app",
        (true, true) => "a",
        (true, false) => "b",
    }
}

async fn stored(db: &Database, kind: &str) -> String {
    q1(
        db,
        "SELECT system_prompt FROM talk.conversations WHERE agent_id = 'a' AND kind = $1",
        &[&kind],
    )
    .await
}

#[tokio::test]
async fn a_new_conversation_names_each_other_served_agent_and_a_plan_hands_work_by_that_id() {
    let db = served("talk_others");
    let open = call1(
        "open",
        "goal_open",
        json!({"title": "Move the office", "purpose": "A new office", "direction": "Have the boxes delivered.", "expected": "Boxes delivered to the new office.", "how": "proceed"}),
    );
    let hand = call1(
        "hand",
        "plan",
        json!({"add": [{"title": "Deliver the boxes", "purpose": "Boxes at the new office", "done_when": "The boxes are there", "proof": [{"kind": "file", "what": "the delivery receipt"}], "kind": "other", "brief": "Deliver the boxes.", "agent": "b"}]}),
    );
    let r = rs! { ("app", open), ("app", says("Opened.")), ("a", hand), ("a", says("Handed to Beta.")) };
    let m = Magpie::keyed(session, r);
    let core = Core::start(&db, &m);
    done(&post(&core, "a", "Move the office, and have the boxes delivered.").await);

    let chat = sys(&m.requests()[0]).to_owned();
    assert!(
        chat.ends_with(&format!("{WHO}\n\n{LISTED}\n\n{PERSONA}")),
        "{chat}"
    );
    lacks! { &chat; "id a", "id c", "Gamma" };
    assert!(stored(&db, "app").await == chat);

    // The goal driver is off in these tests, so the goal session's turn is asked for by hand.
    let goal: String = db_one(
        &db,
        "SELECT goal_id::text FROM goals.goals WHERE agent = 'a'",
    )
    .await;
    done(&reply_to(&core, &goal, "Have the boxes delivered.").await);
    let doer: String = db_one(
        &db,
        "SELECT doer FROM goals.tasks WHERE title = 'Deliver the boxes'",
    )
    .await;
    assert!(doer == "b");
    let goal = include_str!("../../src/goals/session.md").trim();
    let goal_chat = chat
        .lines()
        .filter(|line| !line.starts_with("- report-16:") && !line.starts_with("- know-6:"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(stored(&db, "goal").await == format!("{goal_chat}\n\n{goal}"));
}

#[tokio::test]
async fn an_agent_added_mid_conversation_is_named_only_after_the_next_render() {
    let db = served("talk_others_added");
    let (m, core) = run(&db, rs! { says("Noted."), says("Noted."), says("Noted.") });
    done(&post(&core, "a", "hi").await);
    let first = stored(&db, "app").await;
    has! { &first; LISTED };
    lacks! { &first; DELTA };
    agent(&db, "d", true, "Delta", "Books the rooms.");

    done(&post(&core, "a", "still there?").await);
    assert!(sys(&m.requests()[1]) == first && stored(&db, "app").await == first);

    db_exec(
        &db,
        "UPDATE talk.turns SET ended_at = ended_at - interval '1 day' WHERE agent_id = 'a'",
        &[],
    )
    .await;
    done(&post(&core, "a", "back again").await);
    let again = sys(&m.requests()[2]).to_owned();
    assert!(
        again == first.replace(LISTED, &format!("{LISTED}\n{DELTA}")),
        "{again}"
    );
    assert!(stored(&db, "app").await == again);
}

#[tokio::test]
async fn with_no_other_agent_served_the_prompt_ends_with_who_the_agent_is_and_its_persona() {
    let db = database("talk_others_alone");
    agent(&db, "a", true, "Alpha", "Keeps the calendar.");
    agent(&db, "c", false, "Gamma", "Paints the walls.");
    let (m, core) = run(&db, rs! { says("Noted.") });
    done(&post(&core, "a", "hi").await);
    assert!(sys(&m.requests()[0]) == format!("{}\n\n{WHO}\n\n{PERSONA}", base()));
}
