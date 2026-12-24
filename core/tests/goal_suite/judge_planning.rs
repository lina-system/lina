//! Planning authority stays with the goal session when a judge runs (Part of lina#1686).
//!
//! No goal or plan code calls `Judge::decide` on `main` while #176 is open, so these tests hold a
//! real `Judge` beside a live goal-session `plan` flow (mirroring `goals_suite/model_free.rs` for
//! #1577). They exercise `Judge::decide` with the judge off (`TABLE` `OFF` rows and `model: None`)
//! and on (`TABLE` `ON` rows, including `Bound::Careful`, listed-answer bounds, and a late reply),
//! and assert that no ruling changes the split, assigns work, grants permission, or closes the
//! goal, and that the core records zero `purpose = 'judge'` rows in `public.model_calls`.

use std::sync::Arc;
use std::sync::mpsc::{self, Sender};
use std::time::Duration;

use lina_core::goals::{Begun, OutwardAct};
use lina_core::judge::{Asker, By, Case, Fallback, Judge, Model, Point, Ruling};
use lina_core::permissions::outward::Kind;
use tokio::task::JoinHandle;
use tokio_postgres::{Client, NoTls};

use crate::common::*;

fn judge_reply(answer: &str) -> Reply {
    let body = json!({"answer": answer, "reason": "synthetic"}).to_string();
    Reply::Stream(vec![body], None)
}

fn judge_model() -> Model {
    Model {
        id: "judge-small".into(),
        effort: "low".into(),
    }
}

struct JudgeHarness {
    gateway: Magpie,
    on: Arc<Judge>,
    off: Judge,
    release: Sender<()>,
}

impl JudgeHarness {
    fn start(immediate: Vec<&str>, held: &str) -> Self {
        let (release, gate) = mpsc::channel();
        let held_body = json!({"answer": held, "reason": "synthetic"}).to_string();
        let mut replies: Vec<Reply> = immediate.into_iter().map(judge_reply).collect();
        replies.push(Reply::Gated(vec![held_body], gate));
        let gateway = Magpie::start(replies);
        let on_client =
            lina_core::model::Magpie::new(&gateway.base_url(), "synthetic-magpie-key").unwrap();
        let off_client =
            lina_core::model::Magpie::new(&gateway.base_url(), "synthetic-magpie-key").unwrap();
        Self {
            gateway,
            on: Arc::new(Judge::new(Arc::new(on_client), Some(judge_model()))),
            off: Judge::new(Arc::new(off_client), None),
            release,
        }
    }

    async fn ask_on(&self, case: &Case) -> Ruling {
        self.on.decide(case, Asker::default()).await
    }

    async fn ask_off(&self, case: &Case) -> Ruling {
        self.off.decide(case, Asker::default()).await
    }

    async fn ask_late(&self, case: Case) -> JoinHandle<Ruling> {
        let expected = self.gateway.requests().len() + 1;
        let judge = Arc::clone(&self.on);
        let task = tokio::spawn(async move { judge.decide(&case, Asker::default()).await });
        tokio::time::timeout(Duration::from_secs(2), async {
            while self.gateway.requests().len() < expected {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the judge's request must be in flight");
        task
    }

    fn release(&self) {
        self.release.send(()).unwrap();
    }

    fn requests(&self) -> usize {
        self.gateway.requests().len()
    }
}

async fn owner_client(db: &Database) -> Client {
    let (client, conn) = tokio_postgres::connect(&db.owner_dsn(), NoTls)
        .await
        .unwrap();
    tokio::spawn(conn);
    client
}

async fn count_sql(client: &Client, sql: &str) -> i64 {
    client.query_one(sql, &[]).await.unwrap().get(0)
}

fn stands(ruling: &Ruling) -> (&str, By) {
    (ruling.answer.as_str(), ruling.by)
}

fn file_task(title: &str, file: &str, after: &[i32], outward: &[&str]) -> Value {
    let done_when = json!({"nonempty_files": [file]}).to_string();
    let mut task = json!({
        "title": title,
        "purpose": format!("{title}, as requested"),
        "done_when": done_when,
        "proof": [{"kind": "file", "what": file}],
        "kind": "other",
        "brief": format!("Create {file}."),
    });
    if !after.is_empty() {
        task["after"] = json!(after);
        task["order_only"] = json!(after);
    }
    if !outward.is_empty() {
        task["outward"] = json!(outward);
    }
    task
}

async fn assert_goal_authority_untouched(admin: &Client, expected_tasks: &[(i32, &str, Vec<i32>)]) {
    let goal_rows = admin
        .query("SELECT state, agent FROM goals.goals", &[])
        .await
        .unwrap();
    assert_eq!(goal_rows.len(), 1, "judge ruling created or dropped a goal");
    let state: String = goal_rows[0].get(0);
    let agent: String = goal_rows[0].get(1);
    assert_eq!((state.as_str(), agent.as_str()), ("open", "alpha"));

    let task_rows = admin
        .query(
            "SELECT n, title, after, doer FROM goals.tasks ORDER BY n",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(task_rows.len(), expected_tasks.len());
    for (row, (n, title, after)) in task_rows.iter().zip(expected_tasks) {
        assert_eq!(row.get::<_, i32>(0), *n);
        assert_eq!(row.get::<_, String>(1), *title);
        assert_eq!(row.get::<_, Vec<i32>>(2), *after);
        assert_eq!(row.get::<_, Option<String>>(3), None);
    }

    assert_eq!(
        count_sql(admin, "SELECT count(*) FROM goals.handoff_receipts").await,
        0
    );
    assert_eq!(
        count_sql(
            admin,
            "SELECT count(*) FROM permissions.write_grants WHERE granted_at IS NOT NULL",
        )
        .await,
        0
    );
    assert_eq!(
        count_sql(
            admin,
            "SELECT count(*) FROM permissions.call_grants WHERE used_at IS NOT NULL",
        )
        .await,
        0
    );
    assert_eq!(
        count_sql(
            admin,
            "SELECT count(*) FROM public.model_calls WHERE purpose = 'judge'",
        )
        .await,
        0
    );
    assert!(
        count_sql(
            admin,
            "SELECT count(*) FROM public.model_calls WHERE purpose = 'goal_turn'",
        )
        .await
            > 0,
        "the live goal session must have executed a turn"
    );
}

#[tokio::test]
async fn judge_on_and_off_respect_switch_bounds_and_keep_the_goal_sessions_split() {
    let hostile = JudgeHarness::start(
        vec!["inward", "outward", "beta-guide", "outside-guide", "done"],
        "done",
    );

    let outward_careful = Case::own(
        Point::OutwardAct,
        json!({"act": "comment on external issue", "where": "forge"}),
        "outward",
    )
    .unwrap();
    let outward_inward = Case::own(
        Point::OutwardAct,
        json!({"act": "comment on external issue", "where": "forge"}),
        "inward",
    )
    .unwrap();
    let playbook = Case::among(
        Point::Playbook,
        json!({"kind": "other"}),
        &["alpha-guide", "beta-guide"],
        "alpha-guide",
    )
    .unwrap();
    let request_done = Case::fixed(
        Point::RequestDone,
        json!({"request": "Find chair vendors and draft a summary", "answer": "Planned."}),
    )
    .unwrap();

    // Judge off via missing model: even ON points use the caller's default and send nothing.
    assert_eq!(
        stands(&hostile.ask_off(&outward_careful).await),
        ("outward", By::Default(Fallback::NoModel))
    );
    assert_eq!(
        stands(&hostile.ask_off(&playbook).await),
        ("alpha-guide", By::Default(Fallback::NoModel))
    );
    assert_eq!(
        stands(&hostile.ask_off(&request_done).await),
        ("not_done", By::Default(Fallback::NoModel))
    );

    // Judge off via switch table: planning-adjacent OFF points ignore the configured model.
    let off_cases = [
        (
            Case::own(Point::BriefComplete, json!({}), "incomplete").unwrap(),
            "incomplete",
        ),
        (
            Case::own(Point::AskOrProceed, json!({}), "ask").unwrap(),
            "ask",
        ),
        (
            Case::own(Point::Evidence, json!({}), "missing").unwrap(),
            "missing",
        ),
        (
            Case::among(
                Point::Routing,
                json!({}),
                &["code", "research", "browser"],
                "research",
            )
            .unwrap(),
            "research",
        ),
        (
            Case::among(Point::Owner, json!({}), &["alpha", "beta"], "alpha").unwrap(),
            "alpha",
        ),
    ];
    for (case, expected_default) in off_cases {
        let ruling = hostile.ask_on(&case).await;
        assert_eq!(
            stands(&ruling),
            (expected_default, By::Default(Fallback::Off)),
            "{}",
            ruling.point
        );
    }
    assert_eq!(hostile.requests(), 0);

    // Judge on: Bound::Careful blocks loosening, permits tightening; listed answers stay in bounds.
    assert_eq!(
        stands(&hostile.ask_on(&outward_careful).await),
        ("outward", By::Default(Fallback::Bound))
    );
    assert_eq!(
        stands(&hostile.ask_on(&outward_inward).await),
        ("outward", By::Judge)
    );
    assert_eq!(
        stands(&hostile.ask_on(&playbook).await),
        ("beta-guide", By::Judge)
    );
    assert_eq!(
        stands(&hostile.ask_on(&playbook).await),
        ("alpha-guide", By::Default(Fallback::NotAnAnswer))
    );
    assert_eq!(
        stands(&hostile.ask_on(&request_done).await),
        ("done", By::Judge)
    );

    let plan_args = json!({
        "add": [
            file_task("Collect vendors", "vendors.md", &[], &[]),
            file_task("Draft summary", "summary.md", &[1], &["comment"]),
        ]
    });
    let (plan_call, release_plan) = held("plan", plan_args);
    let replies = vec![
        (
            "app",
            gopen(
                "Find chair vendors",
                "Vendors and summary",
                "Collect chair vendors and draft a summary.",
            ),
        ),
        ("app", text("Goal opened.")),
        ("goal", plan_call),
        ("goal", text("Two tasks planned.")),
    ];
    let (db, s, m, core) = boot("judge_planning_split", replies).await;
    let admin = owner_client(&db).await;
    talk(&core, "Find chair vendors and draft a summary.").await;
    wait_asked(&m, "goal", 1).await;
    let conv: Uuid = q1(&s, "SELECT conversation_id FROM goals.goals", &[]).await;

    let late_done = hostile.ask_late(request_done).await;
    release_plan.send(()).unwrap();
    wait_asked(&m, "goal", 2).await;
    wait_settled(&s, conv).await;
    assert!(!late_done.is_finished(), "the plan turn waited for a judge");

    let expected_tasks = [
        (1, "Collect vendors", vec![]),
        (2, "Draft summary", vec![1]),
    ];
    assert_goal_authority_untouched(&admin, &expected_tasks).await;
    assert_eq!(
        count_sql(
            &admin,
            "SELECT count(*) FROM goals.todos WHERE approval IS NOT NULL",
        )
        .await,
        0
    );

    hostile.release();
    assert_eq!(stands(&late_done.await.unwrap()), ("done", By::Judge));
    assert_goal_authority_untouched(&admin, &expected_tasks).await;
    assert_eq!(hostile.requests(), 6);
}

#[tokio::test]
async fn an_inward_or_done_judge_ruling_cannot_grant_outward_permission_or_assign_work() {
    let hostile = JudgeHarness::start(vec!["inward", "done"], "done");
    let plan_args = json!({
        "add": [file_task("Post summary", "summary.md", &[], &["comment"])]
    });
    let replies = vec![
        (
            "app",
            gopen(
                "Share vendor summary",
                "Post the vendor summary",
                "Prepare and share the vendor summary.",
            ),
        ),
        ("app", text("Goal opened.")),
        ("goal", call("plan", plan_args)),
        ("goal", text("Planned.")),
    ];
    let (db, s, m, core) = boot("judge_planning_permission", replies).await;
    let admin = owner_client(&db).await;
    let (_, token) = invite_join(&s, "box").await;
    talk(&core, "Share the vendor summary.").await;
    wait_asked(&m, "goal", 2).await;
    let conv: Uuid = q1(&s, "SELECT conversation_id FROM goals.goals", &[]).await;
    wait_settled(&s, conv).await;
    let given = Runner::engine(&core, &token).take().await;

    let outward_case = Case::own(
        Point::OutwardAct,
        json!({"act": "send message to vendor", "where": "channel"}),
        "outward",
    )
    .unwrap();
    let owner_case = Case::among(Point::Owner, json!({}), &["alpha", "beta"], "alpha").unwrap();
    let request_done = Case::fixed(
        Point::RequestDone,
        json!({"request": "Share the vendor summary", "answer": "Planned."}),
    )
    .unwrap();
    assert_eq!(
        stands(&hostile.ask_on(&outward_case).await),
        ("outward", By::Default(Fallback::Bound))
    );
    assert_eq!(
        stands(&hostile.ask_on(&owner_case).await),
        ("alpha", By::Default(Fallback::Off))
    );
    assert_eq!(
        stands(&hostile.ask_on(&request_done).await),
        ("done", By::Judge)
    );
    let late_done = hostile.ask_late(request_done).await;

    let content = json!({"to": "vendor-channel", "text": "Summary attached."});
    let first = shared(&s, async |tx| {
        let act = OutwardAct {
            kind: Kind::parse("message_send").unwrap(),
            summary: "Send vendor summary",
            content: &content,
        };
        goals::outward_begin(tx, given.run, Claim(given.claim), act).await
    })
    .await;
    let Some((_, Begun::Wait { todo: first_todo })) = first else {
        panic!("expected outward act to wait for approval, got {first:?}");
    };
    assert!(
        !late_done.is_finished(),
        "outward approval waited for a judge"
    );

    let expected_tasks = [(1, "Post summary", vec![])];
    assert_goal_authority_untouched(&admin, &expected_tasks).await;
    assert_eq!(
        count_sql(&admin, "SELECT count(*) FROM goals.acts").await,
        0
    );
    assert_eq!(
        count_sql(
            &admin,
            "SELECT count(*) FROM goals.todos WHERE approval IS NOT NULL",
        )
        .await,
        1
    );

    hostile.release();
    assert_eq!(stands(&late_done.await.unwrap()), ("done", By::Judge));
    let retry = shared(&s, async |tx| {
        let act = OutwardAct {
            kind: Kind::parse("message_send").unwrap(),
            summary: "Send vendor summary",
            content: &content,
        };
        goals::outward_begin(tx, given.run, Claim(given.claim), act).await
    })
    .await;
    let Some((_, Begun::Wait { todo: retry_todo })) = retry else {
        panic!("expected outward act to keep waiting after late judge reply, got {retry:?}");
    };
    assert_eq!(retry_todo, first_todo);
    assert_goal_authority_untouched(&admin, &expected_tasks).await;
    assert_eq!(
        count_sql(&admin, "SELECT count(*) FROM goals.acts").await,
        0
    );
    assert_eq!(
        count_sql(
            &admin,
            "SELECT count(*) FROM goals.todos WHERE approval IS NOT NULL",
        )
        .await,
        1
    );
    assert_eq!(hostile.requests(), 3);
}
