use lina_core::goals::{self, GoalId};
use lina_core::store::{AgentId, Store};
use reqwest::Method;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::magpie::Magpie;
use crate::server::{Core, OWNER_ADDRESS};
use crate::{
    api_get, api_json, db_init, events_after, new_task, open_goal, plan, queue, start_gated, store,
};

async fn done_goal(s: &Store, agent: &str, title: &str) -> GoalId {
    let goal = open_goal(s, agent, title, None).await;
    ok! { sh! { s, |tx| goals::goal_done(tx, goal, None, &[], &[]).await } };
    goal
}
async fn follow(s: &Store, agent: &str, goal: GoalId, old: GoalId) -> bool {
    sh! { s, |tx| {
        let Some(closed) = goals::goal_closed(tx, &AgentId::new(agent), old).await? else { return Ok(false) };
        goals::goal_follow(tx, goal, closed).await?;
        Ok(true)
    } }
}
async fn goal_rows(s: &Store) -> Vec<String> {
    sh! { s, |tx| Ok(tx.query("SELECT row_to_json(g)::text FROM goals.goals g ORDER BY goal_id", &[]).await?.iter().map(|r| r.get(0)).collect()) }
}
async fn cursor(s: &Store) -> i64 {
    q1! { s, "SELECT coalesce(max(seq), 0) FROM public.events" }
}
async fn item(core: &Core, id: Uuid) -> Value {
    api_get(core, &format!("/goals/items/{id}"))
        .await
        .json()
        .await
        .unwrap()
}
async fn listed(core: &Core, query: &str, id: Uuid) -> Value {
    let list: Value = api_get(core, &format!("/goals/items{query}"))
        .await
        .json()
        .await
        .unwrap();
    list["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["id"] == json!(id))
        .unwrap_or_else(|| panic!("{id} is not in {list}"))
        .clone()
}

#[tokio::test]
async fn a_goal_is_never_opened_again_and_the_refusal_names_the_follow_up() {
    let db = db_init("goal_not_reopened", &["alpha"]);
    let (s, magpie) = (store(&db, 1).await, Magpie::start(Vec::new()));
    let closed = done_goal(&s, "alpha", "Plan the trip").await;
    let open = open_goal(&s, "alpha", "Sort the photos", None).await;
    let task = plan(&s, open, &[new_task("Pick the album", &[])]).await[0];
    let (core, _) = start_gated(&db, &magpie, "goal-not-reopened");
    let (before, seq) = (goal_rows(&s).await, cursor(&s).await);
    for goal in [closed, open] {
        let path = format!("/goals/items/{}/reopen", goal.0);
        let (st, body) = api_json(&core, Method::POST, &path, Some(OWNER_ADDRESS), None).await;
        eq! { (st, &body["error"]["code"]), (409, &json!("goal_not_reopenable")), "{body}" };
        ok! { body["error"]["message"].as_str().unwrap().contains("a new goal that follows it is opened"), "{body}" };
    }
    let path = format!("/goals/items/{}/reopen", task.0);
    let (st, body) = api_json(&core, Method::POST, &path, Some(OWNER_ADDRESS), None).await;
    eq! { (st, &body["error"]["code"]), (404, &json!("unknown_item")), "{body}" };
    eq! { (goal_rows(&s).await, events_after(&s, seq).await), (before, vec![]) };
}

#[tokio::test]
async fn a_new_goal_names_the_done_goal_it_follows_and_both_items_show_the_link() {
    let db = db_init("goal_follows", &["alpha"]);
    let (s, magpie) = (store(&db, 1).await, Magpie::start(Vec::new()));
    let old = done_goal(&s, "alpha", "Plan the trip").await;
    let first = open_goal(&s, "alpha", "Plan the trip by train", None).await;
    let second = open_goal(&s, "alpha", "Plan the trip by car", None).await;
    let seq = cursor(&s).await;
    ok! { follow(&s, "alpha", first, old).await };
    let goal_event = |id: Uuid| ("goals".to_owned(), "goal".to_owned(), id.to_string());
    eq! { events_after(&s, seq).await, vec![goal_event(first.0), goal_event(old.0)] };
    ok! { follow(&s, "alpha", second, old).await };

    let (core, _) = start_gated(&db, &magpie, "goal-follows");
    let none = json!([]);
    let (new, was) = (item(&core, first.0).await, item(&core, old.0).await);
    eq! { (&new["goal"]["follows"], &new["goal"]["followed_by"]), (&json!(old.0), &none), "{new}" };
    eq! { (&was["goal"]["follows"], &was["goal"]["followed_by"]), (&Value::Null, &json!([first.0, second.0])), "{was}" };
    eq! { listed(&core, "", first.0).await["goal"]["follows"], json!(old.0) };
    eq! { listed(&core, "?final=true", old.0).await["goal"]["followed_by"], json!([first.0, second.0]) };
}

#[tokio::test]
async fn only_a_done_goal_of_the_same_agent_is_followed() {
    let db = db_init("goal_follows_refused", &["alpha", "beta"]);
    let s = store(&db, 1).await;
    let others = done_goal(&s, "beta", "File the taxes").await;
    let open = open_goal(&s, "alpha", "Sort the photos", None).await;
    let stopped = open_goal(&s, "alpha", "Paint the fence", None).await;
    ok! { sh! { &s, |tx| goals::goal_stop(tx, stopped, "waiting").await } };
    let new = open_goal(&s, "alpha", "Plan the trip again", None).await;
    let (before, seq) = (goal_rows(&s).await, cursor(&s).await);
    for old in [others, open, stopped, new, GoalId(Uuid::nil())] {
        ok! { !follow(&s, "alpha", new, old).await, "{old:?}" };
    }
    eq! { (goal_rows(&s).await, events_after(&s, seq).await), (before, vec![]) };
}

#[tokio::test]
async fn the_owner_undoes_a_done_mark_at_minute_9_and_not_at_minute_11() {
    let db = db_init("goal_done_undo", &["alpha"]);
    let (s, magpie) = (store(&db, 1).await, Magpie::start(Vec::new()));
    let goal = open_goal(&s, "alpha", "Plan the trip", None).await;
    let task = plan(&s, goal, &[new_task("Pick the train", &[])]).await[0];
    let run = queue(&s, task, None).await.unwrap();
    ex! { &s, "UPDATE goals.runs SET state = 'accepted', verified_by = 'alpha' WHERE run_id = $1", run.0 };
    ex! { &s, "UPDATE goals.tasks SET state = 'done' WHERE task_id = $1", task.0 };
    ex! { &s, "INSERT INTO goals.artifacts (run_id, name, sha256, bytes) VALUES ($1, 'notes.md', '\\x00', 1)", run.0 };
    let by_agent = done_goal(&s, "alpha", "Sort the photos").await;
    let (core, _) = start_gated(&db, &magpie, "goal-done-undo");
    let post = async |goal: GoalId, action: &str| {
        let path = format!("/goals/items/{}/{action}", goal.0);
        api_json(&core, Method::POST, &path, Some(OWNER_ADDRESS), None).await
    };
    let accepted = async || -> i64 {
        q1! { &s, "SELECT count(*) FROM goals.artifacts WHERE accepted_at IS NOT NULL" }
    };
    let age = async |minutes: i32| {
        ex! { &s, "UPDATE goals.goals SET state_at = state_at - make_interval(mins => $2) WHERE goal_id = $1", goal.0, minutes };
        ex! { &s, "UPDATE goals.artifacts SET accepted_at = accepted_at - make_interval(mins => $1)", minutes };
    };

    let (st, body) = post(by_agent, "undo").await;
    eq! { (st, &body["error"]["code"]), (409, &json!("not_undoable")), "{body}" };

    let followed = open_goal(&s, "alpha", "Paint the fence", None).await;
    eq! { post(followed, "done").await.0, 200 };
    let next = open_goal(&s, "alpha", "Paint the fence again", None).await;
    ok! { follow(&s, "alpha", next, followed).await };
    let (st, body) = post(followed, "undo").await;
    eq! { (st, &body["error"]["code"]), (409, &json!("not_undoable")), "{body}" };
    ex! { &s, "UPDATE goals.artifacts SET accepted_at = NULL" };

    eq! { post(goal, "done").await.0, 200 };
    age(9).await;
    let (st, body) = post(goal, "undo").await;
    eq! { (st, &body["state"]), (200, &json!("running")), "{body}" };
    eq! { accepted().await, 0 };

    eq! { post(goal, "done").await.0, 200 };
    age(11).await;
    let before = goal_rows(&s).await;
    let (st, body) = post(goal, "undo").await;
    eq! { (st, &body["error"]["code"]), (409, &json!("undo_expired")), "{body}" };
    eq! { (goal_rows(&s).await, accepted().await), (before, 1) };
}
