use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime};

use lina_core::goals::{
    self, AGAIN, Answer, Answered, Begun, Check, Claimed, End, EndedBy, GoalId, NewAct, Outcome,
    Reported, Seen, Standing, TaskId, TodoId, Unknown, WAS_DONE,
};
use lina_core::nodes::{self, MachineId};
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
