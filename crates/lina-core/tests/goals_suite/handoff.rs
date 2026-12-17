use lina_core::goals::handoff::{self, Handed};
use lina_core::goals::{self, Filter, GoalId, GoalTitle, NewTask, TaskId, TaskKind};
use lina_core::store::{AgentId, Store, StoreError};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{db_init, new_task, open_goal, plan, store};

const DIRECTION: &str = "Do this one item.";

fn title(text: &str) -> GoalTitle<'_> {
    GoalTitle::parse(text).expect("the title names one piece of work")
}

async fn hand(s: &Store, to: &str, named: &str) -> Option<GoalId> {
    let agent = AgentId::new(to);
    let item = Handed {
        title: title(named),
        direction: DIRECTION,
        purpose: None,
        area: None,
    };
    sc! { s, to, |tx| {
        let Some(taker) = handoff::taker(tx, &agent).await? else { return Ok(None) };
        handoff::hand(tx, &taker, item).await.map(Some)
    } }
}

async fn hand_part(s: &Store, to: &str, named: &str, part: TaskId) -> Result<GoalId, StoreError> {
    let agent = AgentId::new(to);
    s.scoped(&agent, async |tx| {
        let taker = handoff::taker(tx, &agent)
            .await?
            .expect("the taker is served");
        handoff::hand_part(tx, &taker, part, title(named), DIRECTION).await
    })
    .await
}

fn to_beta(title: &str) -> NewTask {
    NewTask {
        kind: TaskKind::Other {
            doer: Some(AgentId::new("beta")),
        },
        ..new_task(title, &[])
    }
}

async fn goals_of(s: &Store, agent: &str) -> Vec<Value> {
    let agent = AgentId::new(agent);
    let filter = Filter {
        agent: Some(&agent),
        ..Filter::default()
    };
    let items = sh! { s, |tx| goals::items(tx, &filter).await };
    let items = serde_json::to_value(items).unwrap();
    let goals = items.as_array().unwrap().iter();
    goals
        .filter(|i| i["kind"] == "goal")
        .map(|i| json!({"id": i["id"], "title": i["title"]}))
        .collect()
}

#[tokio::test]
async fn each_item_handed_off_opens_a_goal_of_its_own() {
    let db = db_init("handoff_own_goal", &["alpha", "beta"]);
    let s = store(&db, 2).await;
    let origin = open_goal(&s, "alpha", "Buy chairs", None).await;
    let parts = [to_beta("Look up vendors"), to_beta("Ask for prices")];
    let tasks = plan(&s, origin, &parts).await;

    let vendors = hand_part(&s, "beta", "Look up vendors", tasks[0]).await;
    let prices = hand_part(&s, "beta", "Ask for prices", tasks[1]).await;
    let small = hand(&s, "beta", "Renew the domain").await;
    let opened = [
        vendors.unwrap(),
        prices.unwrap(),
        small.expect("beta is served"),
    ]
    .map(|g| g.0);

    let shown = goals_of(&s, "beta").await;
    let titles = ["Look up vendors", "Ask for prices", "Renew the domain"];
    for (goal, title) in opened.iter().zip(titles) {
        ok! { shown.contains(&json!({"id": goal, "title": title})), "{title}: {shown:?}" };
    }
    eq! { shown.len(), 3, "{shown:?}" };
    let linked: Vec<Option<Uuid>> = sc! { &s, "beta", |tx| Ok(tx.query("SELECT task_id FROM goals.goals WHERE goal_id = ANY($1) ORDER BY array_position($1, goal_id)", &[&opened.to_vec()]).await?.iter().map(|r| r.get(0)).collect()) };
    eq! { linked, [Some(tasks[0].0), Some(tasks[1].0), None] };
    eq! { goals_of(&s, "alpha").await, [json!({"id": origin.0, "title": "Buy chairs"})] };
}

#[tokio::test]
async fn a_part_opens_one_goal_and_only_for_the_agent_it_was_handed_to() {
    let db = db_init("handoff_part_link", &["alpha", "beta", "gamma"]);
    let s = store(&db, 2).await;
    let origin = open_goal(&s, "alpha", "Buy chairs", None).await;
    let planned = [to_beta("Look up vendors"), new_task("Read the sites", &[])];
    let tasks = plan(&s, origin, &planned).await;
    let (part, own) = (tasks[0], tasks[1]);

    ok! { hand_part(&s, "gamma", "Look up vendors", part).await.is_err() };
    ok! { hand_part(&s, "beta", "Read the sites", own).await.is_err() };
    let first = hand_part(&s, "beta", "Look up vendors", part).await;
    let first = first.unwrap().0;
    ok! { hand_part(&s, "beta", "Look up vendors", part).await.is_err() };

    let shown = [json!({"id": first, "title": "Look up vendors"})];
    eq! { goals_of(&s, "beta").await, shown };
    eq! { goals_of(&s, "gamma").await, Vec::<Value>::new() };

    // A plan and its link are one transaction: a link that cannot be made takes the planned task and its events back.
    let written =
        "SELECT (SELECT count(*) FROM goals.tasks) + (SELECT count(*) FROM public.events)";
    let before: i64 = q1! { &s, written };
    let gamma = AgentId::new("gamma");
    let both = s
        .scoped(&gamma, async |tx| {
            let taker = handoff::taker(tx, &gamma).await?.expect("gamma is served");
            let added = goals::plan_change(tx, origin, &[to_beta("Ask for prices")], &[]).await?;
            let named = title("Ask for prices");
            handoff::hand_part(tx, &taker, added[0], named, DIRECTION).await
        })
        .await;
    ok! { both.is_err() };
    let after: i64 = q1! { &s, written };
    eq! { after, before };
}

#[tokio::test]
async fn an_agent_the_core_does_not_serve_takes_no_work() {
    let db = db_init("handoff_unserved", &["alpha"]);
    let s = store(&db, 2).await;

    eq! { hand(&s, "gamma", "Renew the domain").await, None };
    let goals: i64 = q1! { &s, "SELECT count(*) FROM goals.goals" };
    eq! { goals, 0 };
}

#[tokio::test]
async fn only_the_current_keeper_reports_a_replaced_stop() {
    let db = db_init("replaced_stop", &["alpha", "beta"]);
    let s = store(&db, 4).await;
    let goal = open_goal(&s, "alpha", "Check delivery", None).await;
    assert!(sh!(&s, |tx| goals::goal_stop(tx, goal, "First stop").await));
    let session: Uuid = sc!(&s, "beta", |tx| {
        Ok(tx.query_one("INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt) VALUES (gen_random_uuid(), 'beta', 'goal', 'Test') RETURNING conversation_id", &[]).await?.get(0))
    });
    let (ready, wait) = tokio::sync::oneshot::channel();
    let change = s.shared(async move |tx| {
        assert!(goals::goal_resume(tx, goal).await?);
        // Simulate the assignment in the writer's transaction while the reader sees the previous stop.
        tx.execute("UPDATE goals.goals SET agent='beta', conversation_id=$2 WHERE goal_id=$1", &[&goal.0,&session]).await?;
        assert!(goals::goal_stop(tx, goal, "Await confirmation").await?);
        ready.send(()).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5),async {
            while !tx.query_one("SELECT EXISTS(SELECT FROM pg_locks WHERE NOT granted AND pg_backend_pid()=ANY(pg_blocking_pids(pid)))",&[]).await.unwrap().get::<_,bool>(0) {
                tokio::task::yield_now().await;
            }
        }).await.expect("reporter reached the writer lock");
        Ok(())
    });
    let (changed, reports) = tokio::join!(change, async {
        wait.await.unwrap();
        goals::ends(&s, false).await
    });
    changed.unwrap();
    assert!(reports.is_empty());
    let current = goals::ends(&s, false).await;
    assert_eq!(current.len(), 1);
    assert_eq!(current[0].agent.as_str(), "beta");
    assert!(current[0].content.contains("Await confirmation"));
    assert!(goals::ends(&s, false).await.is_empty());
}
