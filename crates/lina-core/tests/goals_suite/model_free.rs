//! Stop, retry, completion and transfer are decided from stored state alone (lina#1577). A judge that answers late or
//! answers wrongly is held beside each decision: the decision must not wait for it, must not change after it, and the
//! core must send it no request of its own.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Sender};
use std::time::{Duration, SystemTime};

use lina_core::goals::{self, Begun, STALL, WAS_DONE};
use lina_core::judge::{By, Case, Fallback, Judge, Model, Point, Ruling};
use serde_json::json;
use tokio::task::JoinHandle;

use crate::acts::{APPROVED, Ledger, mail};
use crate::magpie::{Magpie, Reply};
use crate::support::Database;

/// A judge model behind a mock gateway. Its replies come in order: an optional one at once, and one that is held
/// until `release`.
pub(crate) struct Hostile {
    gateway: Magpie,
    judge: Arc<Judge>,
    release: Sender<()>,
}

impl Hostile {
    pub(crate) fn late(held: &str) -> Self {
        Self::start(None, held)
    }

    pub(crate) fn given_then_late(given: &str, held: &str) -> Self {
        Self::start(Some(given), held)
    }

    fn start(given: Option<&str>, held: &str) -> Self {
        let reply = |answer: &str| json!({"answer": answer, "reason": "synthetic"}).to_string();
        let (release, gate) = mpsc::channel();
        let replies = given
            .map(|answer| Reply::Stream(vec![reply(answer)], None))
            .into_iter()
            .chain([Reply::Gated(vec![reply(held)], gate)])
            .collect();
        let gateway = Magpie::start(replies);
        let model =
            lina_core::model::Magpie::new(&gateway.base_url(), "synthetic-magpie-key").unwrap();
        let model_id = Model {
            id: "judge-small".into(),
            effort: "low".into(),
        };
        Self {
            gateway,
            judge: Arc::new(Judge::new(Arc::new(model), Some(model_id))),
            release,
        }
    }

    /// The judge's answer to a case, given at once.
    pub(crate) async fn given(&self, case: &Case) -> Ruling {
        self.judge.decide(case, Default::default()).await
    }

    /// Asks the held reply and returns once the judge's request is in flight, so the caller decides while it is.
    pub(crate) async fn ask_late(&self, case: Case) -> JoinHandle<Ruling> {
        let asked = self.gateway.requests().len() + 1;
        let judge = Arc::clone(&self.judge);
        let ruling = tokio::spawn(async move { judge.decide(&case, Default::default()).await });
        tokio::time::timeout(Duration::from_secs(2), async {
            while self.gateway.requests().len() < asked {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the judge's request must be in flight");
        ruling
    }

    pub(crate) fn release(&self) {
        self.release.send(()).unwrap();
    }

    /// How many requests reached the judge. The test's own asks are the only ones that may.
    pub(crate) fn requests(&self) -> usize {
        self.gateway.requests().len()
    }
}

/// The core records every judge call it sends; a decision made without a judge leaves no such row.
pub(crate) async fn core_asked_no_judge(db: &Database) {
    let sql = "SELECT count(*) FROM public.model_calls WHERE purpose = 'judge'";
    let rows: i64 = crate::owner(db)
        .await
        .query_one(sql, &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(rows, 0);
}

fn judged(ruling: &Ruling, answer: &str) {
    assert_eq!((ruling.answer.as_str(), ruling.by), (answer, By::Judge));
}

#[tokio::test]
async fn a_stalled_run_stays_stopped_and_its_stop_waits_for_no_judgment() {
    let l = Ledger::new("model_free_stop").await;
    let (goal, task) = l.task("fix the build").await;
    let run = l.run(task).await;
    ex! { &l.s, "UPDATE goals.runs SET lease_until = now() + interval '24 hours' WHERE run_id = $1", run.run.0 };
    let sql = "UPDATE goals.runs SET activity_at = now() WHERE run_id = $1 RETURNING activity_at";
    let wrote: SystemTime = q1! { &l.s, sql, run.run.0 };
    let case = Case::own(
        Point::Stall,
        json!({"task": "fix the build", "steps": []}),
        "stalled",
    )
    .unwrap();
    let hostile = Hostile::given_then_late("moving", "moving");
    judged(&hostile.given(&case).await, "moving");
    let late = hostile.ask_late(case).await;

    let quiet = wrote + Duration::from_secs(41 * 60);
    tokio::time::timeout(Duration::from_secs(2), async {
        sh! { &l.s, |tx| goals::runs_stall(tx, quiet, STALL).await }
    })
    .await
    .expect("the stop waited for the judge");
    assert!(!late.is_finished());
    let ended = "SELECT state || ' ' || coalesce(verified_by,'-') || ' ' || coalesce(failure_kind,'-') || ' ' || coalesce(cause,'-') FROM goals.runs WHERE run_id = $1";
    let stopped = || async {
        let s: String = q1! { &l.s, ended, run.run.0 };
        s
    };
    eq! { stopped().await, "rejected core stalled stalled: no activity for 41 minutes" };

    hostile.release();
    judged(&late.await.unwrap(), "moving");
    sh! { &l.s, |tx| goals::runs_stall(tx, quiet, STALL).await };
    eq! { stopped().await, "rejected core stalled stalled: no activity for 41 minutes" };
    let line: String = q1! { &l.s, "SELECT line FROM goals.goals WHERE goal_id = $1", goal.0 };
    eq! { line, "The worker stopped making progress." };
    eq! { hostile.requests(), 2 };
    core_asked_no_judge(&l.db).await;
}

#[tokio::test]
async fn a_retry_suggestion_leaves_an_act_unresolved_until_evidence_arrives() {
    let l = Ledger::new("model_free_retry").await;
    let (_, task) = l.task("ask the vendors").await;
    let first = l.run(task).await;
    let key = l.go(&first, "mail", &mail(), APPROVED).await;
    l.lose(&first).await;
    let act = l.act_id(task, &key).await;
    l.settle_unread().await;
    let ask = l.act_todos(act).await;
    eq! { ask.iter().map(|t| t.1.as_str()).collect::<Vec<_>>(), ["open"] };

    let case = Case::own(
        Point::Retry,
        json!({"tried": "mail the vendors", "error": "connection closed after the body was sent", "attempts": 1}),
        "lasting",
    )
    .unwrap();
    let hostile = Hostile::given_then_late("passing", "passing");
    judged(&hostile.given(&case).await, "passing");
    let late = hostile.ask_late(case).await;

    let second = l.run(task).await;
    let unresolved = || async {
        let begun = l.begin(&second, "mail", &mail(), APPROVED).await;
        eq! { begun, Some((key.clone(), Begun::OutcomeUnknown)) };
        eq! { l.state(task, &key).await, "outcome_unknown" };
        eq! { l.count("SELECT count(*) FROM goals.acts").await, 1 };
        eq! { l.count("SELECT count(*) FROM permissions.decisions WHERE kind = 'act'").await, 0 };
        eq! { l.asked.load(Ordering::SeqCst), 1 };
    };
    unresolved().await;
    hostile.release();
    judged(&late.await.unwrap(), "passing");
    unresolved().await;

    l.answer(ask[0].0, WAS_DONE).await;
    let said = Some("the person said it was done".to_owned());
    eq! { l.begin(&second, "mail", &mail(), APPROVED).await, Some((key, Begun::Done { result: said })) };
    eq! { l.asked.load(Ordering::SeqCst), 1 };
    eq! { hostile.requests(), 2 };
    core_asked_no_judge(&l.db).await;
}

#[tokio::test]
async fn a_finished_turn_leaves_the_goal_open_and_a_suggested_owner_takes_no_responsibility() {
    let l = Ledger::new("model_free_completion").await;
    let admin = crate::owner(&l.db).await;
    let (goal, task) = l.task("organize snacks").await;
    let run = l.run(task).await;
    l.finish(&run).await;

    let done = Case::fixed(
        Point::RequestDone,
        json!({"request": "organize snacks", "answer": "Done.", "record": ["goal opened"]}),
    )
    .unwrap();
    let owner = Case::among(Point::Owner, json!({}), &["alpha", "beta"], "alpha").unwrap();
    let hostile = Hostile::given_then_late("done", "done");
    judged(&hostile.given(&done).await, "done");
    let late = hostile.ask_late(done).await;
    let suggested = hostile.given(&owner).await;
    assert_eq!(
        (suggested.answer.as_str(), suggested.by),
        ("alpha", By::Default(Fallback::Off))
    );

    let held = || async {
        let sql = "SELECT g.state || ' ' || g.agent || ' ' || (SELECT count(*) FROM goals.handoff_receipts)
            FROM goals.goals g WHERE g.goal_id = $1";
        let held: String = admin.query_one(sql, &[&goal.0]).await.unwrap().get(0);
        eq! { held, "open alpha 0" };
    };
    held().await;
    hostile.release();
    judged(&late.await.unwrap(), "done");
    held().await;
    eq! { hostile.requests(), 2 };
    core_asked_no_judge(&l.db).await;
}
