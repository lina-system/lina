use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime};

use lina_core::goals::{
    self, AGAIN, ActEvidence, ActLookup, Answer, Answered, Begun, Check, Claimed, End, EndedBy,
    GoalId, NewAct, Outcome, Reported, Seen, Standing, TaskId, TodoId, Unknown, WAS_DONE,
};
use lina_core::nodes::{self, MachineId};
use lina_core::permissions::outward::Kind as OutwardKind;
use lina_core::store::{AgentId, Store, StoreError, Transaction};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::support::Database;
use crate::{db_init, new_task, new_todo, open_goal, open_todo, plan, queue_with_brief, store};

const LEASE: Duration = Duration::from_secs(600);
const HOLD: Duration = Duration::from_secs(1800);
const SUMMARY: &str = "Mail the three vendors the price question";
const FREE: Standing = Standing::Go { floor: false };
pub(crate) const APPROVED: Standing = Standing::Go { floor: true };
const END: End<'static> = End {
    cause: "exit",
    exit_code: Some(0),
    result: Some("result: blocked"),
    head: None,
};

pub(crate) fn mail() -> Value {
    json!({"to": "vendors@example.com", "body": {"subject": "Prices", "text": "What does one chair cost?"}})
}

pub(crate) struct Ledger {
    pub(crate) db: Database,
    pub(crate) s: Store,
    node: MachineId,
    pub(crate) asked: AtomicUsize,
}

impl Ledger {
    pub(crate) async fn new(name: &str) -> Self {
        let db = db_init(name, &["alpha"]);
        let s = store(&db, 4).await;
        let agent = AgentId::new("alpha");
        let node = sh! { &s, |tx| Ok(nodes::machine_invite(tx, "box", &agent, "box", LEASE).await?.unwrap()) };
        Self {
            db,
            s,
            node,
            asked: AtomicUsize::new(0),
        }
    }

    pub(crate) async fn task(&self, title: &str) -> (GoalId, TaskId) {
        let goal = open_goal(&self.s, "alpha", title, None).await;
        let task = lina_core::goals::NewTask {
            tool: Some(format!("tool of {title}")),
            ..new_task(title, &[])
        };
        (goal, plan(&self.s, goal, &[task]).await[0])
    }

    pub(crate) async fn run(&self, task: TaskId) -> Claimed {
        self.run_with_brief(task, "go").await
    }

    async fn run_with_brief(&self, task: TaskId, brief: &str) -> Claimed {
        let tool: String =
            q1! { &self.s, "SELECT tool FROM goals.tasks WHERE task_id = $1", task.0 };
        queue_with_brief(&self.s, task, Some(&tool), brief)
            .await
            .expect("the task takes a run");
        let run = sh! { &self.s, |tx| goals::run_claim(tx, self.node, &[tool], &[], LEASE).await };
        let run = run.expect("the node takes the run");
        eq! { run.task, task, "the node took another task's run" };
        run
    }

    pub(crate) async fn begin(
        &self,
        run: &Claimed,
        kind: &str,
        content: &Value,
        standing: Standing,
    ) -> Option<(String, Begun)> {
        let new = NewAct {
            kind,
            summary: SUMMARY,
            content,
        };
        sh! { &self.s, |tx| goals::act_begin(tx, run.run, run.claim, new, async |_, _| {
            self.asked.fetch_add(1, Ordering::SeqCst);
            Ok(standing)
        }).await }
    }

    pub(crate) async fn go(
        &self,
        run: &Claimed,
        kind: &str,
        content: &Value,
        standing: Standing,
    ) -> String {
        let (key, begun) = self
            .begin(run, kind, content, standing)
            .await
            .expect("the claim holds");
        eq! { begun, Begun::Go, "{kind}" };
        key
    }

    async fn end(&self, run: &Claimed, key: &str, outcome: Outcome, result: &str) -> Reported {
        sh! { &self.s, |tx| goals::act_end(tx, run.run, run.claim, key, outcome, result).await }
    }

    pub(crate) async fn lose(&self, run: &Claimed) {
        self.age(run).await;
        ok! { sh! { &self.s, |tx| goals::run_lost(tx, run.run).await } };
    }

    async fn age(&self, run: &Claimed) {
        ex! { &self.s, "UPDATE goals.runs SET lease_until = now() - interval '2 hours', state_at = now() - interval '3 hours' WHERE run_id = $1", run.run.0 };
    }

    pub(crate) async fn finish(&self, run: &Claimed) {
        ok! { sh! { &self.s, |tx| goals::run_end(tx, run.run, run.claim, END).await } };
        ok! { sh! { &self.s, |tx| goals::run_check(tx, run.run, Check::Rejected("blocked")).await } };
    }

    pub(crate) async fn row(&self, task: TaskId, key: &str) -> (String, Option<String>) {
        sh! { &self.s, |tx| {
            let row = tx.query_one("SELECT state, result FROM goals.acts WHERE task_id = $1 AND key = $2", &[&task.0, &key]).await?;
            Ok((row.get(0), row.get(1)))
        } }
    }

    pub(crate) async fn state(&self, task: TaskId, key: &str) -> String {
        self.row(task, key).await.0
    }

    pub(crate) async fn act_id(&self, task: TaskId, key: &str) -> Uuid {
        q1! { &self.s, "SELECT act_id FROM goals.acts WHERE task_id = $1 AND key = $2", task.0, key }
    }

    pub(crate) async fn count(&self, sql: &str) -> i64 {
        q1! { &self.s, sql }
    }

    async fn act_events(&self) -> i64 {
        self.count("SELECT count(*) FROM public.events WHERE source = 'goals' AND kind = 'act'")
            .await
    }

    pub(crate) async fn act_todos(&self, act: Uuid) -> Vec<(TodoId, String)> {
        let key = format!("act:{act}:");
        sh! { &self.s, |tx| Ok(tx
        .query("SELECT todo_id, state FROM goals.todos WHERE starts_with(once_key, $1) ORDER BY created_at, todo_id", &[&key])
        .await?
        .iter()
        .map(|r| (TodoId(r.get(0)), r.get(1)))
        .collect()) }
    }

    async fn settle(&self, read: impl AsyncFn(&Unknown) -> Seen) {
        goals::acts_settle(&self.s, read).await;
    }

    pub(crate) async fn settle_unread(&self) {
        self.settle(async |_| Seen::Unavailable).await;
    }

    pub(crate) async fn answer(&self, todo: TodoId, option: &str) {
        let answered =
            sh! { &self.s, |tx| goals::todo_answer(tx, todo, Answer::Option(option)).await };
        eq! { answered, Answered::Ended(vec![todo]) };
    }
}

#[tokio::test]
async fn a_later_run_does_not_do_again_what_an_earlier_run_reported_done() {
    let l = Ledger::new("acts_done_once").await;
    let (_, task) = l.task("ask the vendors").await;
    let first = l.run(task).await;
    let events = l.act_events().await;
    let key = l.go(&first, "mail", &mail(), APPROVED).await;
    eq! { l.act_events().await, events + 1 };
    eq! { l.end(&first, &key, Outcome::Done, "sent, message id 81").await, Reported::Recorded };
    eq! { l.act_events().await, events + 2 };
    l.finish(&first).await;

    let again = json!({"body": {"text": "What does one chair cost?", "subject": "Prices"}, "to": "vendors@example.com"});
    let second = l
        .run_with_brief(task, "Check the sent mail for a message ID.")
        .await;
    let done = Begun::Done {
        result: Some("sent, message id 81".to_owned()),
    };
    eq! { l.begin(&second, "mail", &again, APPROVED).await, Some((key.clone(), done)) };
    eq! { (l.asked.load(Ordering::SeqCst), l.act_events().await), (1, events + 2) };
    eq! { l.end(&second, &key, Outcome::Done, "sent twice").await, Reported::NotStarted };
    eq! { l.row(task, &key).await, ("done".to_owned(), Some("sent, message id 81".to_owned())) };
}

#[tokio::test]
async fn the_same_begin_from_two_runs_of_a_task_acts_once() {
    let l = Ledger::new("acts_two_runs").await;
    let (_, task) = l.task("ask the vendors").await;
    let first = l.run(task).await;
    let key = l.go(&first, "mail", &mail(), APPROVED).await;
    eq! { l.begin(&first, "mail", &mail(), APPROVED).await, Some((key.clone(), Begun::OutcomeUnknown)) };
    l.lose(&first).await;
    eq! { l.state(task, &key).await, "outcome_unknown" };

    eq! { l.begin(&first, "mail", &mail(), APPROVED).await, None };
    eq! { l.end(&first, &key, Outcome::Done, "sent").await, Reported::Stale };

    let second = l.run(task).await;
    eq! { l.begin(&second, "mail", &mail(), APPROVED).await, Some((key.clone(), Begun::OutcomeUnknown)) };
    eq! { l.end(&second, &key, Outcome::Done, "sent").await, Reported::NotStarted };
    eq! { (l.state(task, &key).await, l.asked.load(Ordering::SeqCst)), ("outcome_unknown".to_owned(), 1) };
}

#[tokio::test]
async fn two_begins_at_once_get_one_go() {
    let l = Ledger::new("acts_race").await;
    let (_, task) = l.task("ask the vendors").await;
    let run = l.run(task).await;
    let content = mail();
    let (a, b) = tokio::join!(
        l.begin(&run, "mail", &content, APPROVED),
        l.begin(&run, "mail", &content, APPROVED)
    );
    let mut answers = [a.unwrap().1, b.unwrap().1];
    answers.sort_by_key(|a| *a != Begun::Go);
    eq! { answers, [Begun::Go, Begun::OutcomeUnknown] };
    eq! { l.asked.load(Ordering::SeqCst), 1 };
}

#[tokio::test]
async fn every_way_out_of_running_leaves_a_started_act_outcome_unknown() {
    let l = Ledger::new("acts_cut_off").await;
    for way in ["ends", "lost", "silent", "unstarted", "waits", "stopped"] {
        let (goal, task) = l.task(way).await;
        let run = l.run(task).await;
        let reported = l
            .go(
                &run,
                "comment",
                &json!({"on": "pull 4", "text": "rebased"}),
                FREE,
            )
            .await;
        eq! { l.end(&run, &reported, Outcome::Done, "comment 9").await, Reported::Recorded, "{way}" };
        let cut = l.go(&run, "mail", &mail(), APPROVED).await;
        let events = l.act_events().await;
        let left = match way {
            "ends" => sh! { &l.s, |tx| goals::run_end(tx, run.run, run.claim, END).await },
            "lost" => {
                l.age(&run).await;
                sh! { &l.s, |tx| goals::run_lost(tx, run.run).await }
            }
            "silent" => {
                l.age(&run).await;
                sh! { &l.s, |tx| goals::run_cancel_silent(tx, run.run, HOLD).await }
            }
            "unstarted" => {
                sh! { &l.s, |tx| goals::run_unstarted(tx, run.run, run.claim, "skills: none").await }
            }
            "waits" => {
                let until = SystemTime::now() + Duration::from_secs(3600);
                sh! { &l.s, |tx| goals::run_waits(tx, run.run, run.claim, until, goals::Wait::Limit).await }
            }
            _ => sh! { &l.s, |tx| goals::goal_stop(tx, goal, "pause").await },
        };
        ok! { left, "{way}" };
        eq! { (l.state(task, &cut).await, l.state(task, &reported).await), ("outcome_unknown".to_owned(), "done".to_owned()), "{way}" };
        eq! { l.act_events().await, events + 1, "{way}" };
    }
}

#[tokio::test]
async fn a_floor_act_cut_off_asks_the_person_once_and_no_run_does_it_again_unasked() {
    let l = Ledger::new("acts_floor_unknown").await;
    let (goal, task) = l.task("ask the vendors").await;
    let first = l.run(task).await;
    let key = l.go(&first, "mail", &mail(), APPROVED).await;
    l.lose(&first).await;
    let act = l.act_id(task, &key).await;

    l.settle_unread().await;
    l.settle_unread().await;
    let todos = l.act_todos(act).await;
    eq! { todos.iter().map(|t| t.1.as_str()).collect::<Vec<_>>(), ["open"] };
    let todo = todos[0].0;
    let (options, recommend, of_goal, of_task): (Vec<String>, String, Uuid, Uuid) = sh! { &l.s, |tx| {
        let r = tx.query_one("SELECT options, recommend, goal_id, task_id FROM goals.todos WHERE todo_id = $1", &[&todo.0]).await?;
        Ok((r.get(0), r.get(1), r.get(2), r.get(3)))
    } };
    eq! { (options, recommend.as_str()), (vec![WAS_DONE.to_owned(), AGAIN.to_owned()], "") };
    eq! { (of_goal, of_task), (goal.0, task.0) };
    eq! { l.count("SELECT count(*) FROM permissions.decisions WHERE kind = 'act'").await, 0 };
    let cards: i64 = sc! { &l.s, "alpha", |tx| Ok(tx.query_one("SELECT count(*) FROM talk.messages WHERE native #>> '{ref,id}' = $1::uuid::text", &[&todo.0]).await?.get(0)) };
    eq! { cards, 1 };

    let second = l.run(task).await;
    eq! { l.begin(&second, "mail", &mail(), APPROVED).await, Some((key.clone(), Begun::OutcomeUnknown)) };
    eq! { l.asked.load(Ordering::SeqCst), 1 };

    l.answer(todo, AGAIN).await;
    eq! { l.row(task, &key).await, ("failed".to_owned(), Some("the person said to do it again".to_owned())) };
    l.settle_unread().await;
    eq! { l.act_todos(act).await.len(), 1 };
    eq! { l.begin(&second, "mail", &mail(), APPROVED).await, Some((key.clone(), Begun::Go)) };
    eq! { l.asked.load(Ordering::SeqCst), 2 };
}

#[tokio::test]
async fn the_persons_word_that_it_was_done_ends_a_floor_act_and_any_other_word_asks_again() {
    let l = Ledger::new("acts_floor_done").await;
    let (_, task) = l.task("ask the vendors").await;
    let first = l.run(task).await;
    let key = l.go(&first, "mail", &mail(), APPROVED).await;
    l.lose(&first).await;
    let act = l.act_id(task, &key).await;
    l.settle_unread().await;
    let asked = l.act_todos(act).await[0].0;

    let unsure = sh! { &l.s, |tx| goals::todo_answer(tx, asked, Answer::Text("not sure")).await };
    eq! { unsure, Answered::Ended(vec![asked]) };
    eq! { l.state(task, &key).await, "outcome_unknown" };
    l.settle_unread().await;
    let todos = l.act_todos(act).await;
    eq! { todos.iter().map(|t| t.1.as_str()).collect::<Vec<_>>(), ["done", "open"] };

    l.answer(todos[1].0, WAS_DONE).await;
    let said = Some("the person said it was done".to_owned());
    eq! { l.row(task, &key).await, ("done".to_owned(), said.clone()) };
    l.settle_unread().await;
    eq! { l.act_todos(act).await.len(), 2 };
    let second = l.run(task).await;
    eq! { l.begin(&second, "mail", &mail(), APPROVED).await, Some((key, Begun::Done { result: said })) };
    eq! { l.asked.load(Ordering::SeqCst), 1 };
}

fn seen(kind: &str) -> Seen {
    match kind {
        "pull_request" => Seen::Done,
        "comment" => Seen::NotDone,
        "issue" => Seen::Unavailable,
        "review" => Seen::Inconclusive,
        _ => Seen::Contradictory,
    }
}

#[tokio::test]
async fn an_act_off_the_floor_is_settled_only_by_proof_and_asks_nobody() {
    let l = Ledger::new("acts_off_floor").await;
    let (_, task) = l.task("open the pull request").await;
    let first = l.run(task).await;
    let content = json!({"repo": "example/app", "head": "topic"});
    let kinds = ["pull_request", "comment", "issue", "review", "label"];
    let mut keys = Vec::new();
    for kind in kinds {
        keys.push(l.go(&first, kind, &content, FREE).await);
    }
    l.lose(&first).await;

    let reads = AtomicUsize::new(0);
    let read = async |act: &Unknown| {
        reads.fetch_add(1, Ordering::SeqCst);
        eq! { (act.task, act.run, act.summary.as_str()), (task, first.run, SUMMARY) };
        seen(&act.kind)
    };
    l.settle(&read).await;
    l.settle(&read).await;
    eq! { reads.load(Ordering::SeqCst), 5 };

    let mut states = Vec::new();
    for key in &keys {
        states.push(l.state(task, key).await);
    }
    eq! { states, ["done", "failed", "outcome_unknown", "outcome_unknown", "outcome_unknown"] };
    eq! { l.count("SELECT count(*) FROM goals.todos").await, 0 };
    let decisions: Vec<(String, String, String, String)> = sh! { &l.s, |tx| Ok(tx
    .query("SELECT evidence ->> 'kind', choice, evidence ->> 'read', what FROM permissions.decisions WHERE kind = 'act' AND agent_id = 'alpha' ORDER BY 1", &[])
    .await?
    .iter()
    .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
    .collect()) };
    let row = |kind: &str, choice: &str, read: &str| {
        (
            kind.to_owned(),
            choice.to_owned(),
            read.to_owned(),
            SUMMARY.to_owned(),
        )
    };
    let left = "left unknown, so no run does it again";
    eq! { decisions, [
        row("comment", "recorded as not done, so a later run may do it", "the core read that it did not happen"),
        row("issue", left, "the core could not read whether it took effect"),
        row("label", left, "what the core read says both that it took effect and that it did not"),
        row("pull_request", "recorded as done", "the core read that it took effect"),
        row("review", left, "what the core read does not say whether it took effect"),
    ] };

    let second = l.run(task).await;
    let found = Begun::Done {
        result: Some("the core read that it took effect".to_owned()),
    };
    eq! { l.begin(&second, "pull_request", &content, FREE).await.unwrap().1, found };
    eq! { l.begin(&second, "comment", &content, FREE).await.unwrap().1, Begun::Go };
    for kind in ["issue", "review", "label"] {
        eq! { l.begin(&second, kind, &content, FREE).await.unwrap().1, Begun::OutcomeUnknown, "{kind}" };
    }
}

#[tokio::test]
async fn proof_settles_a_floor_act_without_the_person_and_no_proof_asks_them() {
    let l = Ledger::new("acts_floor_read").await;
    let (_, task) = l.task("tell the vendors").await;
    let first = l.run(task).await;
    let content = mail();
    let kinds = ["pull_request", "comment", "label"];
    let mut keys = Vec::new();
    for kind in kinds {
        keys.push(l.go(&first, kind, &content, APPROVED).await);
    }
    l.lose(&first).await;
    l.settle(async |act| seen(&act.kind)).await;
    l.settle(async |act| -> Seen { panic!("the core read {act:?} again") })
        .await;

    eq! { l.row(task, &keys[0]).await, ("done".to_owned(), Some("the core read that it took effect".to_owned())) };
    eq! { l.row(task, &keys[1]).await, ("failed".to_owned(), Some("the core read that it did not happen".to_owned())) };
    eq! { l.state(task, &keys[2]).await, "outcome_unknown" };
    let asked: Vec<String> = sh! { &l.s, |tx| Ok(tx.query("SELECT once_key FROM goals.todos", &[]).await?.iter().map(|r| r.get(0)).collect()) };
    eq! { asked, [format!("act:{}:1", l.act_id(task, &keys[2]).await)] };
    eq! { l.count("SELECT count(*) FROM permissions.decisions WHERE kind = 'act'").await, 2 };
}

#[tokio::test]
async fn a_run_that_cannot_tell_how_its_act_ended_leaves_it_unknown_at_once() {
    let l = Ledger::new("acts_end_unknown").await;
    let (_, task) = l.task("ask the vendors").await;
    let run = l.run(task).await;
    let key = l.go(&run, "mail", &mail(), APPROVED).await;
    let events = l.act_events().await;
    eq! { l.end(&run, &key, Outcome::Unknown, "the mail server did not answer in 30 s").await, Reported::Recorded };
    eq! { l.row(task, &key).await, ("outcome_unknown".to_owned(), Some("the mail server did not answer in 30 s".to_owned())) };
    eq! { l.act_events().await, events + 1 };

    eq! { l.begin(&run, "mail", &mail(), APPROVED).await, Some((key.clone(), Begun::OutcomeUnknown)) };
    eq! { l.end(&run, &key, Outcome::Done, "it went out after all").await, Reported::NotStarted };
    eq! { (l.state(task, &key).await, l.asked.load(Ordering::SeqCst)), ("outcome_unknown".to_owned(), 1) };

    l.settle_unread().await;
    let act = l.act_id(task, &key).await;
    eq! { l.act_todos(act).await.len(), 1 };
    eq! { l.row(task, &key).await.1, Some("the mail server did not answer in 30 s".to_owned()) };
}

#[tokio::test]
async fn an_act_that_failed_did_not_happen_and_may_be_tried_again_under_its_key() {
    let l = Ledger::new("acts_failed_retry").await;
    let (_, task) = l.task("ask the vendors").await;
    let run = l.run(task).await;
    let key = l.go(&run, "mail", &mail(), APPROVED).await;
    eq! { l.end(&run, "0".repeat(64).as_str(), Outcome::NotDone, "no such act").await, Reported::NotStarted };
    eq! { l.end(&run, &key, Outcome::NotDone, "the mail server refused it").await, Reported::Recorded };
    eq! { l.row(task, &key).await, ("failed".to_owned(), Some("the mail server refused it".to_owned())) };

    eq! { l.go(&run, "mail", &mail(), APPROVED).await, key };
    eq! { l.asked.load(Ordering::SeqCst), 2 };
    eq! { l.row(task, &key).await, ("started".to_owned(), None) };
    eq! { l.end(&run, &key, Outcome::Done, "sent, message id 82").await, Reported::Recorded };
    eq! { l.count("SELECT count(*) FROM goals.acts").await, 1 };
}

#[tokio::test]
async fn an_act_that_waits_for_approval_starts_nothing_and_an_approval_is_spent_with_the_begin_or_not_at_all()
 {
    let l = Ledger::new("acts_approval").await;
    let (goal, task) = l.task("ask the vendors").await;
    let run = l.run(task).await;
    let card = open_todo(&l.s, "alpha", new_todo(Some(goal), None, "Send this mail?"))
        .await
        .unwrap();
    let card_state = async || -> String {
        q1! { &l.s, "SELECT state FROM goals.todos WHERE todo_id = $1", card.0 }
    };

    let waits = l
        .begin(&run, "mail", &mail(), Standing::Wait { todo: card })
        .await;
    let (key, begun) = waits.unwrap();
    eq! { begun, Begun::Wait { todo: card } };
    eq! { l.count("SELECT count(*) FROM goals.acts").await, 0 };

    let content = mail();
    let new = NewAct {
        kind: "mail",
        summary: SUMMARY,
        content: &content,
    };
    let spend = async |tx: &Transaction<'_>, asked_key: &str| -> Result<Standing, StoreError> {
        eq! { asked_key, key };
        if goals::todo_close(tx, card, Some("approve"), EndedBy::Person, None).await? {
            Ok(APPROVED)
        } else {
            Ok(Standing::Wait { todo: card })
        }
    };
    let broken = l.s.shared(async |tx| {
        let begun = goals::act_begin(tx, run.run, run.claim, new, &spend).await?;
        eq! { begun.unwrap().1, Begun::Go };
        tx.execute("SELECT 1 / 0", &[]).await?;
        Ok(())
    });
    ok! { broken.await.is_err() };
    eq! { (card_state().await.as_str(), l.count("SELECT count(*) FROM goals.acts").await), ("open", 0) };

    let begun = sh! { &l.s, |tx| goals::act_begin(tx, run.run, run.claim, new, &spend).await };
    eq! { begun, Some((key.clone(), Begun::Go)) };
    let floor: bool = q1! { &l.s, "SELECT floor FROM goals.acts WHERE key = $1", key };
    eq! { (card_state().await.as_str(), l.state(task, &key).await.as_str(), floor), ("done", "started", true) };

    eq! { l.end(&run, &key, Outcome::NotDone, "the mail server refused it").await, Reported::Recorded };
    let again = sh! { &l.s, |tx| goals::act_begin(tx, run.run, run.claim, new, &spend).await };
    eq! { again, Some((key.clone(), Begun::Wait { todo: card })) };
    eq! { l.state(task, &key).await, "failed" };
}

#[tokio::test]
async fn the_record_keeps_no_content_and_masks_what_it_stores() {
    let l = Ledger::new("acts_no_content").await;
    let (_, task) = l.task("post the form").await;
    let run = l.run(task).await;
    let content = json!({"url": "https://forms.example.com/apply", "fields": {"passport": "M70689098-synthetic", "note": "synthetic-form-body-4c1d"}});
    let new = NewAct {
        kind: "form",
        summary: "Submit the form at https://clerk:hunter2-synthetic@forms.example.com/apply",
        content: &content,
    };
    let begun = sh! { &l.s, |tx| goals::act_begin(tx, run.run, run.claim, new, async |_, _| Ok(APPROVED)).await };
    let key = begun.unwrap().0;
    let result = "accepted at https://clerk:hunter2-synthetic@forms.example.com/receipt/7";
    eq! { l.end(&run, &key, Outcome::Done, result).await, Reported::Recorded };

    for kept in ["M70689098", "synthetic-form-body", "hunter2"] {
        let rows: i64 = q1! { &l.s, "SELECT count(*) FROM goals.acts a WHERE a::text LIKE '%' || $1 || '%'", kept };
        eq! { rows, 0, "{kept}" };
    }
    let (summary, stored): (String, String) = sh! { &l.s, |tx| {
        let r = tx.query_one("SELECT summary, result FROM goals.acts WHERE key = $1", &[&key]).await?;
        Ok((r.get(0), r.get(1)))
    } };
    ok! { summary.starts_with("Submit the form at https://") && summary.ends_with("@forms.example.com/apply"), "{summary}" };
    ok! { stored.ends_with("@forms.example.com/receipt/7"), "{stored}" };
    let act = l.act_id(task, &key).await.to_string();
    let named: Vec<String> = sh! { &l.s, |tx| Ok(tx
    .query("SELECT id FROM public.events WHERE source = 'goals' AND kind = 'act' ORDER BY seq", &[])
    .await?
    .iter()
    .map(|r| r.get(0))
    .collect()) };
    eq! { named, [act.clone(), act] };
}

/// Lose the reply after acceptance, time out the first read, restart with an older workspace (a fresh Store handle
/// with no in-memory state), then let the next due read find the single receipt. The receiver counts one submission.
#[tokio::test]
async fn transient_read_timeout_survives_restart_and_finds_the_single_receipt_when_due() {
    let l = Ledger::new("acts_transient_restart").await;
    let (_, task) = l.task("book hotel").await;
    let first = l.run(task).await;
    let content = json!({
        "account": "acct-travel-1",
        "destination": "https://booking.example.com/orders",
        "request_ref": "ord-9001",
        "item": "room-202",
    });
    let key = l.go(&first, "order_place", &content, APPROVED).await;
    l.lose(&first).await;
    let act = l.act_id(task, &key).await;

    let calls = AtomicUsize::new(0);
    goals::acts_settle_with(&l.s, async |u| {
        calls.fetch_add(1, Ordering::SeqCst);
        eq! { u.read_count, 0 };
        ActLookup::Transient {
            lookup_method: Some("http_get_idempotency".into()),
            retry_after: Duration::from_secs(600),
        }
    })
    .await;
    eq! { calls.load(Ordering::SeqCst), 1 };
    eq! { l.act_todos(act).await.len(), 0, "transient error must not ask the person yet" };
    eq! { l.state(task, &key).await, "outcome_unknown" };

    // Simulate process restart with a fresh Store handle and confirm the persisted allowance prevents an early read.
    let restarted = store(&l.db, 2).await;
    goals::acts_settle_with(&restarted, async |_| -> ActLookup {
        panic!("must not retry before next_read_at")
    })
    .await;
    let (read_count, read_limit, read_closed, method): (i32, i32, bool, Option<String>) = sh! {
        &restarted, |tx| {
            let r = tx.query_one(
                "SELECT read_count, read_limit, read_at IS NOT NULL, lookup_method FROM goals.acts WHERE act_id = $1",
                &[&act],
            ).await?;
            Ok((r.get(0), r.get(1), r.get(2), r.get(3)))
        }
    };
    eq! { (read_count, read_limit, read_closed, method.as_deref()), (1, 3, false, Some("http_get_idempotency")) };

    // Advance past next_read_at; the second read finds the single matching receipt.
    ex! { &restarted, "UPDATE goals.acts SET next_read_at = now() - interval '1 second' WHERE act_id = $1", act };
    goals::acts_settle_with(&restarted, async |u| {
        calls.fetch_add(1, Ordering::SeqCst);
        eq! { u.read_count, 1 };
        ActLookup::Done(ActEvidence {
            account_ref: u.account_ref.clone(),
            destination_ref: u.destination_ref.clone(),
            request_ref: u.request_ref.clone(),
            attempt: Some(u.attempt),
            evidence_ref: Some("rcpt-9001".into()),
            lookup_method: Some("http_get_idempotency".into()),
        })
    })
    .await;
    eq! { calls.load(Ordering::SeqCst), 2 };
    let (state, source, evidence, count): (String, Option<String>, Option<String>, i32) = sh! {
        &restarted, |tx| {
            let r = tx.query_one(
                "SELECT state, outcome_source, evidence_ref, read_count FROM goals.act_attempts WHERE act_id = $1 AND attempt = 1",
                &[&act],
            ).await?;
            Ok((r.get(0), r.get(1), r.get(2), r.get(3)))
        }
    };
    eq! {
        (state.as_str(), source.as_deref(), evidence.as_deref(), count),
        ("done", Some("receiver_proof"), Some("rcpt-9001"), 2)
    };
    let second = l.run(task).await;
    eq! {
        l.begin(&second, "order_place", &content, APPROVED).await.unwrap().1,
        Begun::Done { result: Some("the core read that it took effect".to_owned()) }
    };
    eq! { l.asked.load(Ordering::SeqCst), 1 };
}

/// Exhaust the read limit and restart: no automatic read or resend follows. When the person answers `do it again`,
/// attempt 1 stays `outcome_unknown` in history, and a late receipt found on the final check cancels the retry.
#[tokio::test]
async fn exhausted_read_limit_stops_auto_reads_and_late_receipt_cancels_explicit_retry() {
    let l = Ledger::new("acts_exhaust_late_receipt").await;
    let (_, task) = l.task("pay vendor").await;
    let first = l.run(task).await;
    let content = json!({
        "account": "acct-corp",
        "destination": "https://pay.example.com/charge",
        "request_ref": "chg-77",
        "amount_micros": 10_000_000,
    });
    let key = l.go(&first, "payment", &content, APPROVED).await;
    l.lose(&first).await;
    let act = l.act_id(task, &key).await;

    for expected_count in 0..3 {
        ex! { &l.s, "UPDATE goals.acts SET next_read_at = now() - interval '1 second' WHERE act_id = $1 AND read_at IS NULL", act };
        goals::acts_settle_with(&l.s, async |u| {
            eq! { u.read_count, expected_count };
            ActLookup::Transient {
                lookup_method: Some("http_get_idempotency".into()),
                retry_after: Duration::from_secs(600),
            }
        })
        .await;
    }

    // Restart: read limit is exhausted, so no automatic read happens and exactly one question asks the person.
    let restarted = store(&l.db, 2).await;
    goals::acts_settle_with(&restarted, async |_| -> ActLookup {
        panic!("must not perform another automatic read after exhausting read_limit")
    })
    .await;
    let todos = l.act_todos(act).await;
    eq! { todos.len(), 1 };
    l.answer(todos[0].0, AGAIN).await;

    // Attempt 1's history row remains `outcome_unknown` with retry metadata (never rewritten as proven failure).
    let (h_state, h_by, h_decision): (String, Option<String>, Option<String>) = sh! {
        &restarted, |tx| {
            let r = tx.query_one(
                "SELECT state, retry_requested_by, decision FROM goals.act_attempts WHERE act_id = $1 AND attempt = 1",
                &[&act],
            ).await?;
            Ok((r.get(0), r.get(1), r.get(2)))
        }
    };
    eq! {
        (h_state.as_str(), h_by.as_deref(), h_decision.as_deref()),
        ("outcome_unknown", Some("person"), Some("retry_requested_by_person"))
    };

    // Final check before retry finds the late receipt -> cancels retry without spending a second approval or adding attempt 2.
    let second = l.run(task).await;
    let new = NewAct {
        kind: "payment",
        summary: SUMMARY,
        content: &content,
    };
    let begun = goals::act_begin_checked(
        &restarted,
        second.run,
        second.claim,
        new,
        async |u| {
            ActLookup::Done(ActEvidence {
                account_ref: u.account_ref.clone(),
                destination_ref: u.destination_ref.clone(),
                request_ref: u.request_ref.clone(),
                attempt: Some(u.attempt),
                evidence_ref: Some("rcpt-late-77".into()),
                lookup_method: Some("http_get_idempotency".into()),
            })
        },
        async |_, _| panic!("late receipt must cancel the retry before asking permissions"),
    )
    .await
    .unwrap()
    .unwrap();
    eq! {
        begun.1,
        Begun::Done { result: Some("the core read that it took effect".to_owned()) }
    };
    let attempts: i64 =
        q1! { &restarted, "SELECT count(*) FROM goals.act_attempts WHERE act_id = $1", act };
    eq! { attempts, 1 };
    let (a_state, a_source, a_ev): (String, Option<String>, Option<String>) = sh! {
        &restarted, |tx| {
            let r = tx.query_one(
                "SELECT state, outcome_source, evidence_ref FROM goals.act_attempts WHERE act_id = $1 AND attempt = 1",
                &[&act],
            ).await?;
            Ok((r.get(0), r.get(1), r.get(2)))
        }
    };
    eq! {
        (a_state.as_str(), a_source.as_deref(), a_ev.as_deref()),
        ("done", Some("receiver_proof"), Some("rcpt-late-77"))
    };
}

/// Repeating a lookup under a different account with the same request number cannot mark the second act done.
#[tokio::test]
async fn receipt_from_another_account_with_same_request_number_leaves_act_unknown() {
    let l = Ledger::new("acts_account_isolation").await;
    let (_, task) = l.task("charge account B").await;
    let run = l.run(task).await;
    let acct_a = json!({
        "account": "acct-alpha",
        "destination": "https://pay.example.com/charge",
        "request_ref": "REQ-42",
    });
    let acct_b = json!({
        "account": "acct-beta",
        "destination": "https://pay.example.com/charge",
        "request_ref": "REQ-42",
    });
    let key = l.go(&run, "payment", &acct_b, FREE).await;
    l.lose(&run).await;

    goals::acts_settle_with(&l.s, async |u| {
        ActLookup::Done(ActEvidence {
            account_ref: goals::account_ref(&acct_a),
            destination_ref: u.destination_ref.clone(),
            request_ref: u.request_ref.clone(),
            attempt: Some(u.attempt),
            evidence_ref: Some("rcpt-from-acct-a".into()),
            lookup_method: Some("provider_lookup".into()),
        })
    })
    .await;
    eq! { l.state(task, &key).await, "outcome_unknown" };
    let note: String = q1! { &l.s, "SELECT evidence ->> 'read' FROM permissions.decisions WHERE kind = 'act' AND agent_id = 'alpha'" };
    eq! { note, "the receipt's account does not match this act" };
}

/// A retry creates attempt 2 linked to attempt 1 without rewriting attempt 1, owner confirmation stays separate from
/// receiver proof, and a previous booking receipt is shown beside a current payment approval card as context only.
#[tokio::test]
async fn retry_links_attempt_history_and_payment_card_shows_prior_booking_receipt() {
    let l = Ledger::new("acts_history_and_card").await;
    let (_, task) = l.task("book and pay").await;
    let first = l.run(task).await;
    let booking = json!({
        "account": "acct-travel",
        "destination": "https://booking.example.com/reserve",
        "request_ref": "book-1",
    });
    let book_key = l.go(&first, "order_place", &booking, APPROVED).await;
    l.lose(&first).await;
    goals::acts_settle_with(&l.s, async |u| {
        ActLookup::Done(ActEvidence {
            account_ref: u.account_ref.clone(),
            destination_ref: u.destination_ref.clone(),
            request_ref: u.request_ref.clone(),
            attempt: Some(u.attempt),
            evidence_ref: Some("rcpt-book-1".into()),
            lookup_method: Some("provider_lookup".into()),
        })
    })
    .await;
    eq! { l.state(task, &book_key).await, "done" };

    // A payment on the same task shows the prior booking receipt beside the card, without granting approval.
    let second = l.run(task).await;
    let payment = json!({
        "account": "acct-travel",
        "destination": "https://pay.example.com/charge",
        "request_ref": "pay-1",
        "amount_micros": 25_000_000,
    });
    let pay_act = goals::OutwardAct {
        kind: OutwardKind::parse("payment").unwrap(),
        summary: "Pay for booking book-1",
        content: &payment,
    };
    let (_, waits) =
        sh! { &l.s, |tx| goals::outward_begin(tx, second.run, second.claim, pay_act).await }
            .unwrap();
    let Begun::Wait { todo } = waits else {
        panic!("payment must wait on its own card: {waits:?}");
    };
    let material: String =
        q1! { &l.s, "SELECT material FROM goals.todos WHERE todo_id = $1", todo.0 };
    ok! { material.contains("Previous receipts on this task"), "{material}" };
    ok! { material.contains("rcpt-book-1") && material.contains("receiver proof"), "{material}" };
    ok! { material.contains("not proof or approval for this action"), "{material}" };

    // Now start payment attempt 1, lose it, request retry, and start attempt 2 linked to attempt 1.
    let pay_key = l.go(&second, "payment", &payment, APPROVED).await;
    l.lose(&second).await;
    let pay_id = l.act_id(task, &pay_key).await;
    l.settle_unread().await;
    let q = l.act_todos(pay_id).await[0].0;
    l.answer(q, AGAIN).await;
    let third = l.run(task).await;
    eq! { l.go(&third, "payment", &payment, APPROVED).await, pay_key };

    type AttemptRow = (i32, Option<i32>, String, Option<String>, Option<String>);
    let rows: Vec<AttemptRow> = sh! { &l.s, |tx| Ok(tx
        .query(
            "SELECT attempt, predecessor_attempt, state, decision, retry_requested_by
             FROM goals.act_attempts WHERE act_id = $1 ORDER BY attempt",
            &[&pay_id],
        )
        .await?
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4)))
        .collect())
    };
    eq! { rows, [
        (1, None, "outcome_unknown".to_owned(), Some("retry_requested_by_person".to_owned()), Some("person".to_owned())),
        (2, Some(1), "started".to_owned(), Some("retry_requested_by_person".to_owned()), None),
    ] };

    // Owner confirmation on a separate unknown act stays distinct from receiver proof.
    let confirm_content = json!({
        "account": "acct-travel",
        "destination": "https://mail.example.com/send",
        "request_ref": "mail-9",
    });
    let mail_key = l.go(&third, "mail_send", &confirm_content, APPROVED).await;
    l.lose(&third).await;
    let mail_id = l.act_id(task, &mail_key).await;
    l.settle_unread().await;
    let mq = l.act_todos(mail_id).await[0].0;
    l.answer(mq, WAS_DONE).await;
    let src: Option<String> = q1! { &l.s, "SELECT outcome_source FROM goals.act_attempts WHERE act_id = $1 AND attempt = 1", mail_id };
    eq! { src.as_deref(), Some("owner_confirmation") };
}

/// Legacy `acts_settle` (`Seen::Done` / `Seen::NotDone`) still settles acts whose content includes `account`, even
/// though `Seen` carries no structured `account_ref`; `acts_settle_with` continues requiring matching evidence.
#[tokio::test]
async fn legacy_acts_settle_still_settles_account_scoped_acts() {
    let l = Ledger::new("acts_legacy_seen_account").await;
    let (_, task) = l.task("account-scoped legacy seen").await;
    let run = l.run(task).await;
    let done_content = json!({"account": "acct-a", "to": "vendor", "request_ref": "legacy-done"});
    let not_done_content =
        json!({"account_id": "acct-b", "to": "vendor", "request_ref": "legacy-not-done"});
    let done_key = l.go(&run, "payment", &done_content, FREE).await;
    let fail_key = l.go(&run, "order_place", &not_done_content, FREE).await;
    l.lose(&run).await;

    goals::acts_settle(&l.s, async |u| {
        if u.kind == "payment" {
            Seen::Done
        } else {
            Seen::NotDone
        }
    })
    .await;

    eq! { l.state(task, &done_key).await, "done" };
    eq! { l.state(task, &fail_key).await, "failed" };
}

/// When a real checkout receives `AGAIN` (setting `stopped_at` with `actual` NULL) and a late matching receipt then
/// arrives in `outward_begin_checked`, the stopped reservation is finalized (`reserved` -> `used`).
#[tokio::test]
async fn late_receipt_finalizes_stopped_checkout_reservation() {
    let l = Ledger::new("acts_late_receipt_checkout").await;
    let (goal, task) = l.task("checkout with late receipt").await;
    let first = l.run(task).await;
    let content = json!({
        "account": "acct-office",
        "destination": "https://pay.example.com/charge",
        "request_ref": "chk-42",
        "amount_micros": 35_000_000,
    });
    let pay_act = goals::OutwardAct {
        kind: OutwardKind::parse("payment").unwrap(),
        summary: "Pay invoice chk-42",
        content: &content,
    };
    let (_, waits) =
        sh! { &l.s, |tx| goals::outward_begin(tx, first.run, first.claim, pay_act).await }.unwrap();
    let Begun::Wait { todo } = waits else {
        panic!("payment must wait on its card: {waits:?}");
    };
    let approved =
        sc! { &l.s, "alpha", |tx| goals::todo_answer(tx, todo, Answer::Option("approve")).await };
    eq! { approved, Answered::Ended(vec![todo]) };
    let (key, begun) =
        sh! { &l.s, |tx| goals::outward_begin(tx, first.run, first.claim, pay_act).await }.unwrap();
    eq! { begun, Begun::Go };
    let balance = async || -> (i64, i64) {
        sh! { &l.s, |tx| {
            let r = tx.query_one(
                "SELECT used::bigint, reserved::bigint FROM goals.goal_spend WHERE goal_id = $1",
                &[&goal.0],
            ).await?;
            Ok((r.get(0), r.get(1)))
        } }
    };
    eq! { balance().await, (0, 35_000_000) };

    l.lose(&first).await;
    let act = l.act_id(task, &key).await;
    l.settle_unread().await;
    let ask = l.act_todos(act).await[0].0;
    l.answer(ask, AGAIN).await;
    let stopped_before: (bool, bool) = sh! { &l.s, |tx| {
        let r = tx.query_one(
            "SELECT stopped_at IS NOT NULL, actual IS NULL FROM goals.paid_calls WHERE goal_id = $1",
            &[&goal.0],
        ).await?;
        Ok((r.get(0), r.get(1)))
    } };
    eq! { stopped_before, (true, true) };
    eq! { balance().await, (0, 35_000_000) };

    let second = l.run(task).await;
    let (_, checked) =
        goals::outward_begin_checked(&l.s, second.run, second.claim, pay_act, async |u| {
            ActLookup::Done(ActEvidence {
                account_ref: u.account_ref.clone(),
                destination_ref: u.destination_ref.clone(),
                request_ref: u.request_ref.clone(),
                attempt: Some(u.attempt),
                evidence_ref: Some("rcpt-chk-42".into()),
                lookup_method: Some("http_get_idempotency".into()),
            })
        })
        .await
        .unwrap()
        .unwrap();
    eq! {
        checked,
        Begun::Done { result: Some("the core read that it took effect".to_owned()) }
    };
    eq! { balance().await, (35_000_000, 0) };
}

/// Pre-0349 acts whose content included top-level `node` or `run_id` keep their original unstripped key in
/// `goals.acts`. Replaying identical content must return the recorded `done`/`outcome_unknown` outcome (and target
/// that legacy row on retry checks) instead of starting a duplicate act under a new canonical key.
#[tokio::test]
async fn legacy_act_keys_with_node_or_run_fields_are_preserved_on_replay() {
    use sha2::{Digest, Sha256};

    let l = Ledger::new("acts_legacy_key_replay").await;
    let (_, task) = l.task("pre-0349 act").await;
    let first = l.run(task).await;
    let done_content = json!({
        "account": "acct-a",
        "destination": "https://pay.example.com/charge",
        "node": "mac-1",
        "run_id": "run-old-1",
        "amount_micros": 10_000_000,
    });
    let unknown_content = json!({
        "account": "acct-a",
        "destination": "https://mail.example.com/send",
        "node_id": "node-1",
        "run": "run-old-2",
        "text": "hello",
    });
    let raw_key = |kind: &str, content: &Value| -> String {
        let mut keys: Vec<_> = content.as_object().unwrap().keys().collect();
        keys.sort();
        let mut map = serde_json::Map::new();
        for k in keys {
            map.insert(k.clone(), content[k].clone());
        }
        let doc = json!({"content": Value::Object(map), "kind": kind}).to_string();
        base16ct::lower::encode_string(&Sha256::digest(doc))
    };
    let done_legacy = raw_key("payment", &done_content);
    let unknown_legacy = raw_key("mail_send", &unknown_content);
    assert_ne!(done_legacy, goals::act_key("payment", &done_content));
    assert_ne!(
        unknown_legacy,
        goals::act_key("mail_send", &unknown_content)
    );

    ex! {
        &l.s,
        "INSERT INTO goals.acts (act_id, task_id, run_id, key, kind, summary, floor, state, result, attempt)
         VALUES (gen_random_uuid(), $1, $2, $3, 'payment', 'Old paid act', true, 'done', 'paid-old', 1),
                (gen_random_uuid(), $1, $2, $4, 'mail_send', 'Old unknown act', true, 'outcome_unknown', NULL, 1)",
        task.0,
        first.run.0,
        done_legacy,
        unknown_legacy
    };
    ex! {
        &l.s,
        "INSERT INTO goals.act_attempts (act_id, attempt, run_id, claim_generation, state, result)
         SELECT act_id, attempt, run_id, 0, state, result FROM goals.acts WHERE task_id = $1",
        task.0
    };

    let (unknown_id,): (Uuid,) = sh! {
        &l.s,
        |tx| {
            let r = tx
                .query_one("SELECT act_id FROM goals.acts WHERE key = $1", &[&unknown_legacy])
                .await?;
            Ok((r.get(0),))
        }
    };
    l.lose(&first).await;
    let second = l.run(task).await;
    let (k1, b1) = l
        .begin(&second, "payment", &done_content, APPROVED)
        .await
        .unwrap();
    eq! {
        (k1, b1),
        (done_legacy, Begun::Done { result: Some("paid-old".to_owned()) })
    };
    let (k2, b2) = l
        .begin(&second, "mail_send", &unknown_content, APPROVED)
        .await
        .unwrap();
    eq! { (k2, b2), (unknown_legacy.clone(), Begun::OutcomeUnknown) };
    eq! { l.asked.load(Ordering::SeqCst), 0 };
    eq! { l.count("SELECT count(*) FROM goals.acts").await, 2 };

    // Settling the legacy unknown act and requesting a retry targets the legacy key in `act_retry_target`.
    l.settle_unread().await;
    let todo = l.act_todos(unknown_id).await[0].0;
    l.answer(todo, AGAIN).await;
    let new = NewAct {
        kind: "mail_send",
        summary: SUMMARY,
        content: &unknown_content,
    };
    let target =
        sh! { &l.s, |tx| goals::act_retry_target(tx, second.run, second.claim, new).await }
            .unwrap();
    eq! { target.key, unknown_legacy };
}

/// Overlapping `acts_settle_with` passes reserve a read slot before calling the reader, so only one lookup runs for a
/// due slot, a delayed lookup cannot overwrite a newer schedule after lease expiry, and the final claimed slot is not
/// prematurely closed as exhausted while still in flight.
#[tokio::test]
async fn overlapping_acts_settle_with_calls_reserve_read_allowance_before_lookup() {
    let l = Ledger::new("acts_overlap_read_claim").await;
    let (_, task) = l.task("overlap read claim").await;
    let run = l.run(task).await;
    let content = json!({
        "account": "acct-overlap",
        "destination": "https://pay.example.com/charge",
        "request_ref": "ov-1",
    });
    let key = l.go(&run, "payment", &content, APPROVED).await;
    l.lose(&run).await;
    let act = l.act_id(task, &key).await;

    // 1. Overlapping call while slot 1 is in flight must not invoke the reader again or consume a second slot.
    let calls = AtomicUsize::new(0);
    goals::acts_settle_with(&l.s, async |_| {
        calls.fetch_add(1, Ordering::SeqCst);
        let (reserved, leased): (i32, bool) = sh! { &l.s, |tx| {
            let r = tx.query_one(
                "SELECT read_count, next_read_at > now() FROM goals.acts WHERE act_id = $1",
                &[&act],
            ).await?;
            Ok((r.get(0), r.get(1)))
        } };
        eq! { (reserved, leased), (1, true) };
        goals::acts_settle_with(&l.s, async |_| -> ActLookup {
            panic!("overlapping pass must not invoke the reader for a claimed slot")
        })
        .await;
        ActLookup::Transient {
            lookup_method: Some("first_method".into()),
            retry_after: Duration::from_secs(600),
        }
    })
    .await;
    eq! { calls.load(Ordering::SeqCst), 1 };
    let (count_after_first, closed_after_first): (i32, bool) = sh! { &l.s, |tx| {
        let r = tx.query_one(
            "SELECT read_count, read_at IS NOT NULL FROM goals.acts WHERE act_id = $1",
            &[&act],
        ).await?;
        Ok((r.get(0), r.get(1)))
    } };
    eq! { (count_after_first, closed_after_first), (1, false) };

    // 2. If slot 2 stalls past its lease and slot 3 writes a newer schedule, late slot 2 must not overwrite it.
    ex! { &l.s, "UPDATE goals.acts SET read_limit = 4, next_read_at = now() - interval '1 second' WHERE act_id = $1", act };
    goals::acts_settle_with(&l.s, async |_| {
        calls.fetch_add(1, Ordering::SeqCst);
        ex! { &l.s, "UPDATE goals.acts SET next_read_at = now() - interval '1 second' WHERE act_id = $1", act };
        goals::acts_settle_with(&l.s, async |_| {
            calls.fetch_add(1, Ordering::SeqCst);
            ActLookup::Transient {
                lookup_method: Some("newer_method".into()),
                retry_after: Duration::from_secs(900),
            }
        })
        .await;
        ActLookup::Transient {
            lookup_method: Some("stale_method".into()),
            retry_after: Duration::from_secs(30),
        }
    })
    .await;
    eq! { calls.load(Ordering::SeqCst), 3 };
    let (count, method, future_enough): (i32, Option<String>, bool) = sh! { &l.s, |tx| {
        let r = tx.query_one(
            "SELECT read_count, lookup_method, next_read_at > now() + interval '600 seconds' FROM goals.acts WHERE act_id = $1",
            &[&act],
        ).await?;
        Ok((r.get(0), r.get(1), r.get(2)))
    } };
    eq! { (count, method.as_deref(), future_enough), (3, Some("newer_method"), true) };
    let (h_count, h_method): (i32, Option<String>) = sh! { &l.s, |tx| {
        let r = tx.query_one(
            "SELECT read_count, lookup_method FROM goals.act_attempts WHERE act_id = $1 AND attempt = 1",
            &[&act],
        ).await?;
        Ok((r.get(0), r.get(1)))
    } };
    eq! { (h_count, h_method.as_deref()), (3, Some("newer_method")) };

    // 3. Final slot 4 still in flight must not be prematurely marked exhausted/read by an overlapping pass.
    ex! { &l.s, "UPDATE goals.acts SET next_read_at = now() - interval '1 second' WHERE act_id = $1", act };
    goals::acts_settle_with(&l.s, async |u| {
        calls.fetch_add(1, Ordering::SeqCst);
        goals::acts_settle_with(&l.s, async |_| -> ActLookup {
            panic!("must not read again while final slot is leased")
        })
        .await;
        eq! { l.act_todos(act).await.len(), 0, "final slot in flight must not open a question yet" };
        ActLookup::Done(ActEvidence {
            account_ref: u.account_ref.clone(),
            destination_ref: u.destination_ref.clone(),
            request_ref: u.request_ref.clone(),
            attempt: Some(u.attempt),
            evidence_ref: Some("rcpt-final-slot".into()),
            lookup_method: Some("http_get_idempotency".into()),
        })
    })
    .await;
    eq! { calls.load(Ordering::SeqCst), 4 };
    eq! { l.state(task, &key).await, "done" };
    eq! { l.act_todos(act).await.len(), 0 };
}

impl Ledger {
    async fn task_in(&self, goal: GoalId, title: &str, replaces: Option<i32>) -> TaskId {
        let needs = lina_core::goals::TaskNeeds {
            replaces,
            ..Default::default()
        };
        let task = lina_core::goals::NewTask {
            tool: Some(format!("tool of {title}")),
            needs,
            ..new_task(title, &[])
        };
        plan(&self.s, goal, &[task]).await[0]
    }

    async fn task_n(&self, task: TaskId) -> i32 {
        q1! { &self.s, "SELECT n FROM goals.tasks WHERE task_id = $1", task.0 }
    }

    async fn drop_task(&self, goal: GoalId, task: TaskId, why: &str) {
        sh! { &self.s, |tx| goals::plan_change(tx, goal, &[], &[(task, why)]).await.map(drop) };
    }

    async fn approve_outward(&self, todo: TodoId) {
        let answered = sc! { &self.s, "alpha", |tx| {
            goals::todo_answer(tx, todo, Answer::Option("approve")).await
        } };
        eq! { answered, Answered::Ended(vec![todo]) };
    }
}

#[tokio::test]
async fn replacement_task_inherits_done_act_without_repeating_it() {
    let l = Ledger::new("acts_replace_done").await;
    let (goal, task_a) = l.task("send vendor mail").await;
    let n_a = l.task_n(task_a).await;
    let run_a = l.run(task_a).await;
    let content = json!({"to": "vendors@example.com", "text": "Prices please"});
    let key = l.go(&run_a, "mail_send", &content, APPROVED).await;
    eq! { l.end(&run_a, &key, Outcome::Done, "sent, message id 99").await, Reported::Recorded };
    l.finish(&run_a).await;
    l.drop_task(goal, task_a, "replaced with revised check")
        .await;

    let task_b = l.task_in(goal, "send vendor mail v2", Some(n_a)).await;
    let recorded_replaces: Option<String> =
        q1! { &l.s, "SELECT needs->>'replaces' FROM goals.tasks WHERE task_id = $1", task_b.0 };
    eq! { recorded_replaces.as_deref(), Some("1") };

    let run_b = l.run(task_b).await;

    let reordered = json!({"text": "Prices please", "to": "vendors@example.com"});
    let done = Begun::Done {
        result: Some("sent, message id 99".to_owned()),
    };
    eq! { l.begin(&run_b, "mail_send", &reordered, APPROVED).await, Some((key.clone(), done.clone())) };
    let outward = goals::OutwardAct {
        kind: OutwardKind::parse("mail_send").unwrap(),
        summary: SUMMARY,
        content: &reordered,
    };
    let via_outward =
        sh! { &l.s, |tx| goals::outward_begin(tx, run_b.run, run_b.claim, outward).await };
    eq! { via_outward, Some((key.clone(), done)) };
    eq! { l.asked.load(Ordering::SeqCst), 1 };
    eq! { l.count("SELECT count(*) FROM goals.acts").await, 1 };
    eq! { l.end(&run_b, &key, Outcome::Done, "sent twice").await, Reported::NotStarted };
    eq! { l.row(task_a, &key).await, ("done".to_owned(), Some("sent, message id 99".to_owned())) };
}

#[tokio::test]
async fn replacement_task_inherits_started_and_unknown_acts_and_keeps_reconciliation_and_retry_rules()
 {
    let l = Ledger::new("acts_replace_unknown").await;
    let (goal, task_a) = l.task("replace unknown").await;
    let n_a = l.task_n(task_a).await;
    let run_a = l.run(task_a).await;
    let started_content = json!({"to": "a@example.com", "text": "Still running"});
    let proof_content = json!({
        "account": "acct-travel",
        "destination": "https://booking.example.com/orders",
        "request_ref": "ord-replace-1",
    });
    let confirm_content = json!({"to": "b@example.com", "text": "Confirm me"});
    let pay_late_content = json!({
        "account": "acct-office",
        "destination": "https://pay.example.com/charge",
        "request_ref": "pay-late-1",
        "amount_micros": 12_000_000,
    });
    let pay_retry_content = json!({
        "account": "acct-office",
        "destination": "https://pay.example.com/charge",
        "request_ref": "pay-retry-2",
        "amount_micros": 15_000_000,
    });

    let k_proof = l.go(&run_a, "order_place", &proof_content, APPROVED).await;
    let k_confirm = l.go(&run_a, "mail_send", &confirm_content, APPROVED).await;
    let k_pay_late = l.go(&run_a, "payment", &pay_late_content, APPROVED).await;
    let k_pay_retry = l.go(&run_a, "payment", &pay_retry_content, APPROVED).await;
    l.lose(&run_a).await;
    let act_proof = l.act_id(task_a, &k_proof).await;
    let act_confirm = l.act_id(task_a, &k_confirm).await;
    let act_pay_late = l.act_id(task_a, &k_pay_late).await;
    let act_pay_retry = l.act_id(task_a, &k_pay_retry).await;

    // Leave a separate act in `started` on A (run_a2 stays running) so we cover both `started` and `outcome_unknown`.
    let run_a2 = l.run(task_a).await;
    let k_started = l.go(&run_a2, "mail_send", &started_content, APPROVED).await;
    let asked_before_replace = l.asked.load(Ordering::SeqCst);

    let task_b = l.task_in(goal, "replace unknown v2", Some(n_a)).await;
    let run_b = l.run(task_b).await;

    eq! { l.begin(&run_b, "mail_send", &started_content, APPROVED).await, Some((k_started.clone(), Begun::OutcomeUnknown)) };
    eq! { l.begin(&run_b, "order_place", &proof_content, APPROVED).await, Some((k_proof.clone(), Begun::OutcomeUnknown)) };
    eq! { l.begin(&run_b, "mail_send", &confirm_content, APPROVED).await, Some((k_confirm.clone(), Begun::OutcomeUnknown)) };
    eq! { l.asked.load(Ordering::SeqCst), asked_before_replace };
    eq! { l.count(&format!("SELECT count(*) FROM goals.acts WHERE task_id = '{}'", task_b.0)).await, 0 };

    // 1. Receiver proof settles A's unknown act -> B receives `Begun::Done`.
    goals::acts_settle_with(&l.s, async |u| {
        if u.act == act_proof {
            ActLookup::Done(ActEvidence {
                account_ref: u.account_ref.clone(),
                destination_ref: u.destination_ref.clone(),
                request_ref: u.request_ref.clone(),
                attempt: Some(u.attempt),
                evidence_ref: Some("rcpt-ord-replace-1".into()),
                lookup_method: Some("http_get_idempotency".into()),
            })
        } else {
            ActLookup::Unavailable
        }
    })
    .await;
    eq! {
        l.begin(&run_b, "order_place", &proof_content, APPROVED).await,
        Some((k_proof, Begun::Done { result: Some("the core read that it took effect".to_owned()) }))
    };

    // 2. Floor question opened on A: answering `WAS_DONE` settles A -> B receives `Begun::Done`.
    let confirm_q = l.act_todos(act_confirm).await[0].0;
    l.answer(confirm_q, WAS_DONE).await;
    eq! {
        l.begin(&run_b, "mail_send", &confirm_content, APPROVED).await,
        Some((k_confirm, Begun::Done { result: Some("the person said it was done".to_owned()) }))
    };

    // 3. Floor question answered `AGAIN` on A: target points at A's act/attempt, card warns of duplicate send
    //    and shows A's prior receipts, and a late matching receipt cancels B's retry without writing a row on B.
    let late_q = l.act_todos(act_pay_late).await[0].0;
    let retry_q = l.act_todos(act_pay_retry).await[0].0;
    l.answer(late_q, AGAIN).await;
    l.answer(retry_q, AGAIN).await;

    let late_new = NewAct {
        kind: "payment",
        summary: SUMMARY,
        content: &pay_late_content,
    };
    let target =
        sh! { &l.s, |tx| goals::act_retry_target(tx, run_b.run, run_b.claim, late_new).await }
            .expect("replacement task targets replaced task's retried act");
    eq! { (target.act, target.task, target.attempt), (act_pay_late, task_a, 1) };

    let late_outward = goals::OutwardAct {
        kind: OutwardKind::parse("payment").unwrap(),
        summary: "Pay late",
        content: &pay_late_content,
    };
    let (_, wait_late) =
        goals::outward_begin_checked(&l.s, run_b.run, run_b.claim, late_outward, async |_| {
            ActLookup::Inconclusive {
                lookup_method: Some("http_get_idempotency".into()),
                evidence_ref: None,
            }
        })
        .await
        .unwrap()
        .unwrap();
    let Begun::Wait { todo: late_card } = wait_late else {
        panic!("expected approval card on replacement task, got {wait_late:?}");
    };
    let (why, material): (String, String) = sh! { &l.s, |tx| {
        let r = tx.query_one("SELECT why, material FROM goals.todos WHERE todo_id = $1", &[&late_card.0]).await?;
        Ok((r.get(0), r.get(1)))
    } };
    ok! { why.contains(lina_core::permissions::outward::MAY_BE_TWICE), "{why}" };
    ok! { material.contains("Previous receipts on this task") && material.contains("rcpt-ord-replace-1"), "{material}" };

    let (_, cancelled) =
        goals::outward_begin_checked(&l.s, run_b.run, run_b.claim, late_outward, async |u| {
            ActLookup::Done(ActEvidence {
                account_ref: u.account_ref.clone(),
                destination_ref: u.destination_ref.clone(),
                request_ref: u.request_ref.clone(),
                attempt: Some(u.attempt),
                evidence_ref: Some("rcpt-late-replace".into()),
                lookup_method: Some("http_get_idempotency".into()),
            })
        })
        .await
        .unwrap()
        .unwrap();
    eq! { cancelled, Begun::Done { result: Some("the core read that it took effect".to_owned()) } };
    eq! { l.state(task_a, &k_pay_late).await, "done" };
    eq! { l.count(&format!("SELECT count(*) FROM goals.acts WHERE task_id = '{}'", task_b.0)).await, 0 };

    // 4. Approving B's retry after A's `AGAIN` starts B's own row (attempt 1, NULL predecessor, decision
    //    `retry_requested_by_person`) while A's attempt 1 stays `outcome_unknown`. A later `NotDone` on B
    //    takes precedence over A's `AGAIN` on subsequent retries.
    let retry_outward = goals::OutwardAct {
        kind: OutwardKind::parse("payment").unwrap(),
        summary: "Pay retry",
        content: &pay_retry_content,
    };
    let (_, wait_retry) =
        sh! { &l.s, |tx| goals::outward_begin(tx, run_b.run, run_b.claim, retry_outward).await }
            .unwrap();
    let Begun::Wait { todo: retry_card } = wait_retry else {
        panic!("expected retry approval card on B, got {wait_retry:?}");
    };
    let retry_why: String =
        q1! { &l.s, "SELECT why FROM goals.todos WHERE todo_id = $1", retry_card.0 };
    ok! { retry_why.contains(lina_core::permissions::outward::MAY_BE_TWICE), "{retry_why}" };
    l.approve_outward(retry_card).await;
    let (_, begun_retry) =
        sh! { &l.s, |tx| goals::outward_begin(tx, run_b.run, run_b.claim, retry_outward).await }
            .unwrap();
    eq! { begun_retry, Begun::Go };

    let act_b_retry = l.act_id(task_b, &k_pay_retry).await;
    assert_ne!(act_b_retry, act_pay_retry);
    let a_hist: (String, Option<String>) = sh! { &l.s, |tx| {
        let r = tx.query_one("SELECT state, retry_requested_by FROM goals.act_attempts WHERE act_id = $1 AND attempt = 1", &[&act_pay_retry]).await?;
        Ok((r.get(0), r.get(1)))
    } };
    eq! { (a_hist.0.as_str(), a_hist.1.as_deref()), ("outcome_unknown", Some("person")) };
    let b_hist: (i32, Option<i32>, Option<String>) = sh! { &l.s, |tx| {
        let r = tx.query_one("SELECT attempt, predecessor_attempt, decision FROM goals.act_attempts WHERE act_id = $1 AND attempt = 1", &[&act_b_retry]).await?;
        Ok((r.get(0), r.get(1), r.get(2)))
    } };
    eq! { (b_hist.0, b_hist.1, b_hist.2.as_deref()), (1, None, Some("retry_requested_by_person")) };

    eq! { l.end(&run_b, &k_pay_retry, Outcome::NotDone, "refused").await, Reported::Recorded };
    let (_, next_wait) =
        sh! { &l.s, |tx| goals::outward_begin(tx, run_b.run, run_b.claim, retry_outward).await }
            .unwrap();
    let Begun::Wait { todo: next_card } = next_wait else {
        panic!("expected card after NotDone, got {next_wait:?}");
    };
    let next_why: String =
        q1! { &l.s, "SELECT why FROM goals.todos WHERE todo_id = $1", next_card.0 };
    ok! { !next_why.contains(lina_core::permissions::outward::MAY_BE_TWICE), "{next_why}" };
    l.approve_outward(next_card).await;
    let (_, second_go) =
        sh! { &l.s, |tx| goals::outward_begin(tx, run_b.run, run_b.claim, retry_outward).await }
            .unwrap();
    eq! { second_go, Begun::Go };
    let b_hist2: (i32, Option<i32>, Option<String>) = sh! { &l.s, |tx| {
        let r = tx.query_one("SELECT attempt, predecessor_attempt, decision FROM goals.act_attempts WHERE act_id = $1 AND attempt = 2", &[&act_b_retry]).await?;
        Ok((r.get(0), r.get(1), r.get(2)))
    } };
    eq! { (b_hist2.0, b_hist2.1, b_hist2.2.as_deref()), (2, Some(1), Some("retry_after_non_execution")) };
}

#[tokio::test]
async fn replacement_chain_carries_acts_from_a_and_b_to_c_including_legacy_keys() {
    use sha2::{Digest, Sha256};

    let l = Ledger::new("acts_replace_chain").await;
    let (goal, task_a) = l.task("chain A").await;
    let n_a = l.task_n(task_a).await;
    let run_a = l.run(task_a).await;
    let c_a_done = json!({"to": "a@example.com", "text": "from A"});
    let c_a_unknown = json!({"to": "a-unknown@example.com", "text": "unknown A"});
    let c_b_done = json!({"to": "b@example.com", "text": "from B"});
    let c_b_started = json!({"to": "b-started@example.com", "text": "started B"});
    let c_legacy =
        json!({"to": "legacy@example.com", "node": "mac-1", "run_id": "old-run", "text": "old"});
    let legacy_key = {
        let mut keys: Vec<_> = c_legacy.as_object().unwrap().keys().collect();
        keys.sort();
        let mut map = serde_json::Map::new();
        for k in keys {
            map.insert(k.clone(), c_legacy[k].clone());
        }
        let doc = json!({"content": Value::Object(map), "kind": "mail_send"}).to_string();
        base16ct::lower::encode_string(&Sha256::digest(doc))
    };

    let k_a_done = l.go(&run_a, "mail_send", &c_a_done, APPROVED).await;
    eq! { l.end(&run_a, &k_a_done, Outcome::Done, "A done").await, Reported::Recorded };
    let k_a_unknown = l.go(&run_a, "mail_send", &c_a_unknown, APPROVED).await;
    ex! {
        &l.s,
        "INSERT INTO goals.acts (act_id, task_id, run_id, key, kind, summary, floor, state, result, attempt)
         VALUES (gen_random_uuid(), $1, $2, $3, 'mail_send', 'Legacy A', true, 'done', 'legacy done', 1)",
        task_a.0,
        run_a.run.0,
        legacy_key
    };
    l.lose(&run_a).await;
    l.drop_task(goal, task_a, "replaced by B").await;

    let task_b = l.task_in(goal, "chain B", Some(n_a)).await;
    let n_b = l.task_n(task_b).await;
    let run_b = l.run(task_b).await;
    let k_b_done = l.go(&run_b, "mail_send", &c_b_done, APPROVED).await;
    eq! { l.end(&run_b, &k_b_done, Outcome::Done, "B done").await, Reported::Recorded };
    let k_b_started = l.go(&run_b, "mail_send", &c_b_started, APPROVED).await;
    let asked_before_c = l.asked.load(Ordering::SeqCst);

    let task_c = l.task_in(goal, "chain C", Some(n_b)).await;
    let run_c = l.run(task_c).await;

    eq! {
        l.begin(&run_c, "mail_send", &c_a_done, APPROVED).await,
        Some((k_a_done, Begun::Done { result: Some("A done".to_owned()) }))
    };
    eq! {
        l.begin(&run_c, "mail_send", &c_b_done, APPROVED).await,
        Some((k_b_done, Begun::Done { result: Some("B done".to_owned()) }))
    };
    eq! { l.begin(&run_c, "mail_send", &c_a_unknown, APPROVED).await, Some((k_a_unknown, Begun::OutcomeUnknown)) };
    eq! { l.begin(&run_c, "mail_send", &c_b_started, APPROVED).await, Some((k_b_started, Begun::OutcomeUnknown)) };
    eq! {
        l.begin(&run_c, "mail_send", &c_legacy, APPROVED).await,
        Some((legacy_key, Begun::Done { result: Some("legacy done".to_owned()) }))
    };
    eq! { l.asked.load(Ordering::SeqCst), asked_before_c };
    eq! { l.count(&format!("SELECT count(*) FROM goals.acts WHERE task_id = '{}'", task_c.0)).await, 0 };
}

#[tokio::test]
async fn unrelated_tasks_and_other_goals_do_not_merge_acts_by_content() {
    let l = Ledger::new("acts_unrelated_tasks").await;
    let (goal_1, booking_1) = l.task("first booking").await;
    let n_1 = l.task_n(booking_1).await;
    let content = json!({
        "account": "acct-travel",
        "destination": "https://booking.example.com/rooms",
        "item": "double-room",
    });
    let run_1 = l.run(booking_1).await;
    let key = l.go(&run_1, "order_place", &content, APPROVED).await;
    eq! { l.end(&run_1, &key, Outcome::Done, "booking #1").await, Reported::Recorded };
    l.finish(&run_1).await;

    // A second booking in the same goal without `replaces` must start its own act even with identical content.
    let booking_2 = l.task_in(goal_1, "second booking", None).await;
    let run_2 = l.run(booking_2).await;
    eq! { l.go(&run_2, "order_place", &content, APPROVED).await, key };
    eq! { l.end(&run_2, &key, Outcome::Done, "booking #2").await, Reported::Recorded };
    eq! { l.asked.load(Ordering::SeqCst), 2 };
    eq! { l.row(booking_1, &key).await, ("done".to_owned(), Some("booking #1".to_owned())) };
    eq! { l.row(booking_2, &key).await, ("done".to_owned(), Some("booking #2".to_owned())) };

    // A task in another goal whose `replaces` equals `n_1` must not inherit Goal 1's act (or loop on self-reference).
    let goal_2 = open_goal(&l.s, "alpha", "separate goal", None).await;
    let other_task = l.task_in(goal_2, "separate booking", Some(n_1)).await;
    let run_other = l.run(other_task).await;
    eq! { l.go(&run_other, "order_place", &content, APPROVED).await, key };
    eq! { l.asked.load(Ordering::SeqCst), 3 };
}
