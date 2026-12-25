//! A write outside a task's folder the person allowed on its card (lina#403): the next run of that task on that node
//! takes it, and nothing else does.

use std::time::Duration;

use lina_core::goals::{
    self, Answer, Answered, EndedBy, GoalId, NewTodo, OpenedBy, Reopened, RunId, Source, TaskId,
    TodoId,
};
use lina_core::nodes::{self, MachineId, Os};
use lina_core::permissions::floor::RUN_WRITE;
use lina_core::permissions::write_grant::{self, Write};
use lina_core::store::{AgentId, Store};
use reqwest::Method;
use serde_json::json;

use crate::magpie::Magpie;
use crate::server::{OTHER_ADDRESS, OWNER_ADDRESS};
use crate::support::Database;
use crate::{
    api_json, db_init, facts, new_task, new_todo, open_goal, open_todo, plan, queue, start_gated,
    store,
};

const LEASE: Duration = Duration::from_secs(600);
const TARGET: &str = "/srv/site/index.html";

struct Rec {
    db: Database,
    s: Store,
    agent: AgentId,
    goal: GoalId,
}

impl Rec {
    async fn new(name: &str) -> Self {
        let db = db_init(name, &["alpha"]);
        let s = store(&db, 2).await;
        let goal = open_goal(&s, "alpha", "publish the site", None).await;
        Self {
            db,
            s,
            agent: AgentId::new("alpha"),
            goal,
        }
    }

    async fn task(&self, title: &str) -> TaskId {
        plan(&self.s, self.goal, &[new_task(title, &[])]).await[0]
    }

    /// A node that joined and offers `codex`.
    async fn node(&self, name: &str) -> MachineId {
        let f = facts(Os::Linux, vec![], 1, 8, 16_000);
        sh! { &self.s, |tx| {
            let m = nodes::machine_invite(tx, name, &self.agent, name, LEASE).await?.unwrap();
            nodes::machine_join(tx, name, &format!("{name}-token")).await?.unwrap();
            nodes::machine_seen(tx, m, &["codex".to_owned()], &f).await?;
            Ok(m)
        } }
    }

    /// The card the goal session opens for a write, with the checks `todo_open` makes for `write`.
    async fn card(&self, task: TaskId, node: &str, target: &str) -> Result<TodoId, &'static str> {
        let options = ["approve".to_owned(), "reject".to_owned()];
        sc! { &self.s, "alpha", |tx| {
            let Some(target) = write_grant::target(target) else { return Ok(Err("not absolute")) };
            let Some(node) = nodes::joined(tx, node).await? else { return Ok(Err("no node")) };
            if write_grant::pending(tx, task.0).await? {
                return Ok(Err("pending"));
            }
            let write = Write { node: node.0, target: target.clone() };
            let new = NewTodo {
                goal: Some(self.goal), task: Some(task), what: "Publish the page", why: "the site serves it",
                recommend: "", material: "", once_key: None, options: &options, due: None, judgement: true,
                held: false, opened_by: OpenedBy::Agent,
            };
            let todo = goals::todo_open(tx, &self.agent, new).await?.unwrap();
            goals::todo_approval(tx, todo, RUN_WRITE, &json!({"target": format!("Write {target}")})).await?;
            write_grant::ask(tx, &self.agent, todo.0, task.0, &write).await?;
            Ok(Ok(todo))
        } }
    }

    /// The person's answer on the card, in its keeper's scope as the app's answer is.
    async fn answer(&self, todo: TodoId, option: &str) {
        let answered = sc! { &self.s, "alpha", |tx| goals::todo_answer(tx, todo, Answer::Option(option)).await };
        assert!(matches!(answered, Answered::Ended(_)), "{answered:?}");
    }

    async fn reopen(&self, todo: TodoId) -> Reopened {
        sh! { &self.s, |tx| goals::todo_reopen(tx, todo).await }
    }

    async fn state(&self, todo: TodoId) -> String {
        sh! { &self.s, |tx| Ok(tx.query_one("SELECT state FROM goals.todos WHERE todo_id = $1", &[&todo.0]).await?.get::<_, String>(0)) }
    }

    /// Queues the task's next run and claims it on `node`, giving the write it was handed. The claim's lease is over at
    /// once, so the run is lost and the task can run again, as a run queued again after a lost one does.
    async fn next_run(&self, task: TaskId, node: MachineId) -> (RunId, Option<String>) {
        let run = queue(&self.s, task, None)
            .await
            .expect("the task has no run going");
        let claimed = sh! { &self.s, |tx| goals::run_claim(tx, node, &["codex".to_owned()], &[], Duration::ZERO).await }
            .expect("the queued run");
        assert_eq!(claimed.run, run);
        let lost = sh! { &self.s, |tx| goals::run_lost(tx, run).await };
        assert!(lost, "the run whose lease is over is lost");
        (run, claimed.write)
    }
}

#[tokio::test]
async fn the_next_run_on_the_allowed_node_alone_writes_the_target_and_no_later_run_does() {
    let r = Rec::new("write_grant_next_run").await;
    let (task, node) = (r.task("publish").await, r.node("web").await);
    let card = r.card(task, "web", TARGET).await.unwrap();

    let (_, unanswered) = r.next_run(task, node).await;
    assert_eq!(unanswered, None, "an open card allows nothing");

    r.answer(card, "approve").await;
    // What the person said is not read again: the grant stands without the answer's text (#95).
    ex! { &r.s, "UPDATE goals.todos SET answer = NULL WHERE todo_id = $1", card.0 };

    let (taken_by, write) = r.next_run(task, node).await;
    assert_eq!(write.as_deref(), Some(TARGET));
    // The run that took it was lost; the run queued again after it, like every later run, is held to its folders.
    let (_, again) = r.next_run(task, node).await;
    assert_eq!(again, None);
    let taken: Vec<Option<uuid::Uuid>> = sh! { &r.s, |tx| {
        let rows = tx.query("SELECT run_id FROM permissions.write_grants WHERE task_id = $1", &[&task.0]).await?;
        Ok(rows.iter().map(|row| row.get(0)).collect())
    } };
    assert_eq!(taken, [Some(taken_by.0)]);
}

#[tokio::test]
async fn only_an_owner_device_answers_a_write_card() {
    let r = Rec::new("write_grant_owner_device").await;
    let (task, node) = (r.task("publish").await, r.node("web").await);
    let card = r.card(task, "web", TARGET).await.unwrap();
    let magpie = Magpie::start(Vec::new());
    let (core, _) = start_gated(&r.db, &magpie, "write-grant-owner-device");
    let path = format!("/goals/items/{}/answer", card.0);
    for from in [None, Some(OTHER_ADDRESS)] {
        for option in ["approve", "reject"] {
            let body = json!({"option": option});
            let (status, said) = api_json(&core, Method::POST, &path, from, Some(&body)).await;
            assert_eq!(status, 403, "{said}");
            assert_eq!(said["error"]["code"], "not_owner_device", "{said}");
        }
    }
    assert_eq!(r.state(card).await, "open");
    let (_, write) = r.next_run(task, node).await;
    assert_eq!(write, None, "a refused answer allows nothing");

    let body = json!({"option": "approve"});
    let (status, said) =
        api_json(&core, Method::POST, &path, Some(OWNER_ADDRESS), Some(&body)).await;
    assert_eq!(status, 200, "{said}");
    let (_, write) = r.next_run(task, node).await;
    assert_eq!(write.as_deref(), Some(TARGET));

    // A to-do of the same goal that asks for no approval is still answered from any device.
    let todo = open_todo(&r.s, "alpha", new_todo(Some(r.goal), None, "Buy stamps"))
        .await
        .unwrap();
    let path = format!("/goals/items/{}/answer", todo.0);
    let done = json!({"text": "done"});
    let (status, body) =
        api_json(&core, Method::POST, &path, Some(OTHER_ADDRESS), Some(&done)).await;
    assert_eq!(
        (status, r.state(todo).await.as_str()),
        (200, "done"),
        "{body}"
    );
}

#[tokio::test]
async fn only_an_owner_device_reopens_an_answered_write_card() {
    let r = Rec::new("write_grant_reopen_device").await;
    r.node("web").await;
    let magpie = Magpie::start(Vec::new());
    let (core, _folder) = start_gated(&r.db, &magpie, "write-grant-reopen-device");
    let owner = Some(OWNER_ADDRESS);
    for (option, allowed) in [("approve", true), ("reject", false)] {
        let task = r.task(option).await;
        let card = r.card(task, "web", TARGET).await.unwrap();
        let path = format!("/goals/items/{}", card.0);
        let (answer, reopen) = (format!("{path}/answer"), format!("{path}/reopen"));
        let body = json!({"option": option});
        let (status, said) = api_json(&core, Method::POST, &answer, owner, Some(&body)).await;
        assert_eq!(status, 200, "{said}");
        let stands = async || {
            let granted: bool = q1! { &r.s, "SELECT granted_at IS NOT NULL FROM permissions.write_grants WHERE todo_id = $1", card.0 };
            (r.state(card).await, granted)
        };
        assert_eq!(stands().await, ("done".to_owned(), allowed), "{option}");
        for (from, reason) in [
            (Some(OTHER_ADDRESS), "not_owner_device"),
            (None, "device_unknown"),
        ] {
            let (_, item) = api_json(&core, Method::GET, &path, from, None).await;
            let no = json!({"allowed": false, "reason": reason});
            assert_eq!(item["todo"]["reopen"], no, "{option}, {from:?}");
            let (status, said) = api_json(&core, Method::POST, &reopen, from, None).await;
            assert_eq!(
                (status, &said["error"]["code"], stands().await),
                (
                    403,
                    &json!("not_owner_device"),
                    ("done".to_owned(), allowed)
                ),
                "{option}, reopened from {from:?}: {said}"
            );
        }
        let (status, said) = api_json(&core, Method::POST, &reopen, owner, None).await;
        assert_eq!(status, 200, "{said}");
        assert_eq!(stands().await, ("open".to_owned(), false), "{option}");
    }
}

#[tokio::test]
async fn a_write_card_reads_the_answers_the_route_takes_from_the_device_that_asks() {
    let r = Rec::new("write_grant_accepts").await;
    let task = r.task("publish").await;
    r.node("web").await;
    let card = r.card(task, "web", TARGET).await.unwrap();
    let magpie = Magpie::start(Vec::new());
    let (core, _folder) = start_gated(&r.db, &magpie, "write-grant-accepts");
    let path = format!("/goals/items/{}", card.0);
    let answer = format!("{path}/answer");
    for (from, reason) in [
        (None, "device_unknown"),
        (Some(OTHER_ADDRESS), "not_owner_device"),
    ] {
        let (_, item) = api_json(&core, Method::GET, &path, from, None).await;
        let none = json!({"options": [], "reason": reason});
        assert_eq!(item["todo"]["accepts"], none, "{from:?}");
        for option in ["approve", "reject"] {
            let body = json!({"option": option});
            let (status, said) = api_json(&core, Method::POST, &answer, from, Some(&body)).await;
            assert_eq!(
                (status, &said["error"]["code"]),
                (403, &json!("not_owner_device")),
                "{from:?}"
            );
        }
    }

    let owner = Some(OWNER_ADDRESS);
    let (_, item) = api_json(&core, Method::GET, &path, owner, None).await;
    let every = json!({"options": ["approve", "reject"], "reason": null});
    assert_eq!(item["todo"]["accepts"], every);
    // The answer names the request that the device read.
    let target = &item["todo"]["approval"]["target"];
    let other = json!({"option": "approve", "target": "Write /srv/other"});
    let (status, said) = api_json(&core, Method::POST, &answer, owner, Some(&other)).await;
    assert_eq!(
        (status, &said["error"]["code"]),
        (409, &json!("approval_mismatch"))
    );
    let body = json!({"option": "approve", "target": target});
    let (status, said) = api_json(&core, Method::POST, &answer, owner, Some(&body)).await;
    assert_eq!(status, 200, "{said}");
}

#[tokio::test]
async fn only_an_owner_device_takes_an_approval_back() {
    let r = Rec::new("write_grant_taken_back").await;
    let (task, node) = (r.task("publish").await, r.node("web").await);
    let card = r.card(task, "web", TARGET).await.unwrap();
    r.answer(card, "approve").await;
    let magpie = Magpie::start(Vec::new());
    let (core, _) = start_gated(&r.db, &magpie, "write-grant-taken-back");
    let path = format!("/goals/items/{}/reopen", card.0);
    for from in [None, Some(OTHER_ADDRESS)] {
        let (status, said) = api_json(&core, Method::POST, &path, from, None).await;
        assert_eq!(status, 403, "{said}");
        assert_eq!(said["error"]["code"], "not_owner_device", "{said}");
    }
    assert_eq!(r.state(card).await, "done");

    let (status, said) = api_json(&core, Method::POST, &path, Some(OWNER_ADDRESS), None).await;
    assert_eq!(status, 200, "{said}");
    assert_eq!(r.state(card).await, "open");
    let (_, write) = r.next_run(task, node).await;
    assert_eq!(write, None, "the approval was taken back");
}

#[tokio::test]
async fn a_rejected_write_card_is_not_reopened_beside_another_pending_write_of_its_task() {
    let r = Rec::new("write_grant_reopen_held").await;
    let (task, node) = (r.task("publish").await, r.node("web").await);
    let rejected = r.card(task, "web", TARGET).await.unwrap();
    r.answer(rejected, "reject").await;
    let magpie = Magpie::start(Vec::new());
    let (core, _folder) = start_gated(&r.db, &magpie, "write-grant-reopen-held");
    let path = format!("/goals/items/{}", rejected.0);
    let reads = async || {
        let (_, item) = api_json(&core, Method::GET, &path, Some(OWNER_ADDRESS), None).await;
        item["todo"]["reopen"].clone()
    };
    let may = json!({"allowed": true, "reason": null});
    assert_eq!(reads().await, may, "nothing else is pending yet");
    let other = r.card(task, "web", "/srv/site/other.html").await.unwrap();

    let held = json!({"allowed": false, "reason": "not_reopenable"});
    assert_eq!(reads().await, held);
    assert_eq!(r.reopen(rejected).await, Reopened::Refused);
    assert_eq!(r.state(rejected).await, "done");
    r.answer(other, "approve").await;
    assert_eq!(reads().await, held, "granted and not taken is pending too");
    assert_eq!(
        r.next_run(task, node).await.1.as_deref(),
        Some("/srv/site/other.html"),
        "the run gets the one write still pending"
    );

    // Once that write is taken, nothing else is pending, and the rejected card reopens and can be approved.
    assert_eq!(reads().await, may);
    assert_eq!(r.reopen(rejected).await, Reopened::Open);
    r.answer(rejected, "approve").await;
    assert_eq!(r.next_run(task, node).await.1.as_deref(), Some(TARGET));

    // A card whose own write is taken asks for none again, so another pending write does not hold it.
    r.card(task, "web", "/srv/site/third.html").await.unwrap();
    assert_eq!(reads().await, may);
    assert_eq!(r.reopen(rejected).await, Reopened::Open);
}

#[tokio::test]
async fn only_the_persons_own_approve_on_the_open_card_grants_it() {
    let r = Rec::new("write_grant_only_approve").await;
    let web = r.node("web").await;

    // Refused before any card: a path that is not absolute, that climbs, and a node that never joined.
    let t = r.task("checks").await;
    for (node, target, why) in [
        ("web", "site/index.html", "not absolute"),
        ("web", "/srv/../etc/passwd", "not absolute"),
        ("nowhere", TARGET, "no node"),
    ] {
        assert_eq!(r.card(t, node, target).await, Err(why), "{node} {target}");
    }
    // One write at a time per task: a second card waits until the first is answered and taken.
    r.card(t, "web", TARGET).await.unwrap();
    assert_eq!(r.card(t, "web", "/srv/other").await, Err("pending"));

    let rejected = r.task("rejected").await;
    let card = r.card(rejected, "web", TARGET).await.unwrap();
    r.answer(card, "reject").await;
    assert_eq!(r.next_run(rejected, web).await.1, None);

    let by_agent = r.task("closed by the agent").await;
    let card = r.card(by_agent, "web", TARGET).await.unwrap();
    let closed = sc! { &r.s, "alpha", |tx| goals::todo_close(tx, card, Some("approve"), EndedBy::Agent(Source::Earlier), None).await };
    assert!(closed);
    assert_eq!(r.next_run(by_agent, web).await.1, None);

    let reopened = r.task("reopened").await;
    let card = r.card(reopened, "web", TARGET).await.unwrap();
    r.answer(card, "approve").await;
    sh! { &r.s, |tx| { goals::todo_reopen(tx, card).await?; Ok(()) } };
    assert_eq!(r.next_run(reopened, web).await.1, None);
}

#[tokio::test]
async fn only_a_committed_claim_on_the_named_node_spends_the_write() {
    let r = Rec::new("write_grant_placement").await;
    let (web, other) = (r.node("web").await, r.node("other").await);
    let task = r.task("publish").await;
    let card = r.card(task, "web", TARGET).await.unwrap();
    r.answer(card, "approve").await;
    let run = queue(&r.s, task, None).await.unwrap();
    let tools = ["codex".to_owned()];
    let elsewhere = sh! { &r.s, |tx| goals::run_claim(tx, other, &tools, &[], LEASE).await };
    assert!(
        elsewhere.is_none(),
        "another node claimed the approved task"
    );
    sh! { &r.s, |tx| {
        tx.batch_execute("SAVEPOINT placement").await?;
        let tentative = goals::run_claim(tx, web, &tools, &[], LEASE).await?.unwrap();
        assert_eq!(tentative.write.as_deref(), Some(TARGET));
        tx.batch_execute("ROLLBACK TO placement").await?;
        Ok(())
    } };
    let claimed = sh! { &r.s, |tx| goals::run_claim(tx, web, &tools, &[], LEASE).await }.unwrap();
    assert_eq!(claimed.run, run);
    assert_eq!(claimed.write.as_deref(), Some(TARGET));
    assert!(!sh! { &r.s, |tx| write_grant::pending(tx, task.0).await });
}

#[tokio::test]
async fn a_replacement_with_the_same_name_cannot_take_the_write() {
    let r = Rec::new("write_grant_replacement").await;
    let web = r.node("web").await;
    let task = r.task("publish").await;
    let card = r.card(task, "web", TARGET).await.unwrap();
    r.answer(card, "approve").await;
    queue(&r.s, task, None).await.unwrap();
    sh! { &r.s, |tx| { nodes::machine_remove(tx, "web", false).await?.unwrap(); Ok(()) } };
    let replacement = r.node("web").await;
    assert_ne!(web, replacement);
    let item = sh! { &r.s, |tx| goals::item(tx, task.0, LEASE).await };
    assert_eq!(json!(item)["task"]["runs"][0]["no_node"], true);
    let claimed = sh! { &r.s, |tx| goals::run_claim(tx, replacement, &["codex".to_owned()], &[], LEASE).await };
    assert!(claimed.is_none(), "a replacement claimed the approved task");
    assert!(sh! { &r.s, |tx| write_grant::pending(tx, task.0).await });
}
