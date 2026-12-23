//! A goal as a multi-step run (lina#675): what holds, skips and starts a step, at the store.

use std::time::Duration;

use lina_core::goals::{
    self, Begun, Check, Claimed, End, GoalId, NewAct, NewRun, NewTask, Outcome, Output, OutputType,
    PlannedKind, Reading, Reported, RunId, RunWhen, Standing, StartedBy, TaskId, TaskNeeds,
    Verdict,
};
use lina_core::nodes::{self, MachineId};
use lina_core::store::{AgentId, Store};
use serde_json::{Value, json};

use crate::support::Database;
use crate::{db_init, new_task, open_goal, plan, store};

const LEASE: Duration = Duration::from_secs(600);
const KINDS: [PlannedKind; 4] = [
    PlannedKind::Code,
    PlannedKind::Research,
    PlannedKind::Operations,
    PlannedKind::Other,
];

struct Steps {
    /// Keeps the database until the test ends.
    _db: Database,
    s: Store,
    node: MachineId,
    goal: GoalId,
}

impl Steps {
    async fn new(name: &str) -> Self {
        let db = db_init(name, &["alpha"]);
        let s = store(&db, 4).await;
        let agent = AgentId::new("alpha");
        let node = sh! { &s, |tx| Ok(nodes::machine_invite(tx, "box", &agent, "box", LEASE).await?.unwrap()) };
        let goal = open_goal(&s, "alpha", "Tell the vendors", None).await;
        Self {
            _db: db,
            s,
            node,
            goal,
        }
    }

    async fn add(&self, task: NewTask) -> TaskId {
        plan(&self.s, self.goal, &[task]).await[0]
    }

    async fn drop(&self, task: TaskId, why: &str) {
        sh! { &self.s, |tx| goals::plan_change(tx, self.goal, &[], &[(task, why)]).await.map(drop) };
    }

    async fn queue(&self, task: TaskId, started_by: StartedBy) -> Option<RunId> {
        let new = NewRun {
            brief: "go",
            started_by,
            tool: Some("codex"),
        };
        sh! { &self.s, |tx| goals::run_queue(tx, task, new).await }
    }

    async fn claim(&self, run: RunId) -> Claimed {
        let claimed = sh! { &self.s, |tx| goals::run_claim(tx, self.node, &["codex".into()], &[], LEASE).await };
        let claimed = claimed.expect("the node takes the run");
        eq! { claimed.run, run };
        claimed
    }

    /// Ends a claimed run as proven, with the file `notes.md` of the given digest and the outputs it recorded.
    async fn prove(&self, run: &Claimed, sha: u8, outputs: Option<Value>) {
        let end = End {
            cause: "exit",
            exit_code: Some(0),
            result: Some("done"),
            head: None,
        };
        sh! { &self.s, |tx| {
            ok! { goals::artifact_add(tx, run.run, Some(run.claim), "notes.md", &[sha; 32], 5, false).await? };
            ok! { goals::run_end(tx, run.run, run.claim, end).await? };
            tx.execute("UPDATE goals.runs SET outputs = $2 WHERE run_id = $1", &[&run.run.0, &outputs]).await?;
            ok! { goals::run_check(tx, run.run, Check::Proven).await? };
            Ok(())
        } };
    }

    async fn finish(&self, task: TaskId, sha: u8, outputs: Option<Value>) -> RunId {
        let run = self
            .queue(task, StartedBy::Plan)
            .await
            .expect("the step starts");
        self.prove(&self.claim(run).await, sha, outputs).await;
        run
    }

    async fn ready(&self, task: TaskId) -> bool {
        q1! { &self.s, "SELECT goals.step_ready($1)", task.0 }
    }

    /// The wait of a kind on the goal's card, as `(task, why)`.
    async fn waits(&self, kind: &str) -> Vec<(String, String)> {
        let waits: Value =
            q1! { &self.s, "SELECT waits FROM goals.goal_stand WHERE goal_id = $1", self.goal.0 };
        let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
        let of_kind = |w: &&Value| w["kind"] == kind;
        waits
            .as_array()
            .unwrap()
            .iter()
            .filter(of_kind)
            .map(|w| (text(&w["task"]), text(&w["why"])))
            .collect()
    }

    /// `(name, digest's first byte, source run)` of the files recorded for the run.
    async fn inputs(&self, run: RunId) -> Vec<(String, u8, RunId)> {
        sh! { &self.s, |tx| Ok(tx
        .query("SELECT name, sha256, source_run FROM goals.run_inputs WHERE run_id = $1 ORDER BY after_n, name", &[&run.0])
        .await?
        .iter()
        .map(|r| (r.get(0), r.get::<_, Vec<u8>>(1)[0], RunId(r.get(2))))
        .collect()) }
    }
}

fn replacing(title: &str, n: i32, after: &[i32], kind: Option<PlannedKind>) -> NewTask {
    let needs = TaskNeeds {
        replaces: Some(n),
        planned_kind: kind,
        ..Default::default()
    };
    NewTask {
        needs,
        ..new_task(title, after)
    }
}

fn approval(title: &str) -> NewTask {
    let outputs = vec![Output {
        name: "approved".into(),
        kind: OutputType::Boolean,
        values: Vec::new(),
    }];
    NewTask {
        needs: TaskNeeds {
            outputs,
            ..Default::default()
        },
        ..new_task(title, &[])
    }
}

fn when_approved(title: &str, task: i32) -> NewTask {
    let run_when = Some(RunWhen {
        task,
        field: "approved".into(),
        equals: json!(true),
    });
    NewTask {
        needs: TaskNeeds {
            run_when,
            ..Default::default()
        },
        ..new_task(title, &[task])
    }
}

fn one(task: &str, why: &str) -> Vec<(String, String)> {
    vec![(task.to_owned(), why.to_owned())]
}

#[tokio::test]
async fn a_run_keeps_the_plan_version_it_started_from_whatever_the_plan_becomes() {
    let g = Steps::new("steps_versions").await;
    let secret = json!([{"item": "mail", "field": "password", "env": "MAIL_PASSWORD"}]);
    let code = NewTask {
        kind: goals::TaskKind::Code {
            repo: "https://bot:synthetic-token@git.example.com/shop.git?key=synthetic#top".into(),
            base: None,
        },
        secrets: serde_json::from_value(secret).unwrap(),
        ..new_task("Fix the form", &[1])
    };
    let steps = plan(&g.s, g.goal, &[new_task("Write report", &[]), code]).await;
    let run = g.queue(steps[0], StartedBy::Plan).await.unwrap();
    let graph = async |version: i32| -> Value {
        q1! { &g.s, "SELECT graph FROM goals.plan_versions WHERE goal_id = $1 AND version = $2", g.goal.0, version }
    };
    let first = graph(1).await;
    eq! { first.as_array().unwrap().len(), 2 };
    eq! { (&first[1]["after"], &first[1]["kind"], &first[1]["secrets"]), (&json!([1]), &json!("code"), &json!(["mail"])) };
    eq! { first[1]["repo"], "https://git.example.com/shop.git" };
    ok! { !first.to_string().contains("synthetic") && !first.to_string().contains("MAIL_PASSWORD"), "{first}" };

    g.drop(steps[1], "the form is fine").await;
    g.add(new_task("Send mail", &[1])).await;
    eq! { graph(1).await, first };
    eq! { graph(3).await.as_array().unwrap().iter().map(|s| s["title"].clone()).collect::<Vec<_>>(), [json!("Write report"), json!("Send mail")] };
    let started = async |run: RunId| -> i32 {
        q1! { &g.s, "SELECT plan_version FROM goals.runs WHERE run_id = $1", run.0 }
    };
    eq! { started(run).await, 1 };
    eq! { g.claim(run).await.brief, "go" };

    // The core's role cannot rewrite a version.
    let refused =
        g.s.shared(async |tx| {
            Ok(tx
                .execute("UPDATE goals.plan_versions SET graph = '[]'", &[])
                .await?)
        })
        .await;
    ok! { refused.is_err() };
}

#[tokio::test]
async fn a_step_waits_for_the_newest_task_that_stands_for_the_one_it_comes_after() {
    let g = Steps::new("steps_lineage").await;
    let steps = plan(
        &g.s,
        g.goal,
        &[new_task("Write report", &[]), new_task("Send mail", &[1])],
    )
    .await;
    g.queue(steps[0], StartedBy::Plan).await.unwrap();
    g.drop(steps[0], "wrong year").await;
    let why = "it comes after \"Write report\", which was removed from the plan: wrong year";
    eq! { g.waits("held").await, [one("Write report", "it was removed from the plan: wrong year"), one("Send mail", why)].concat() };

    let newer = g.add(replacing("Write report again", 1, &[], None)).await;
    eq! { g.waits("held").await, [] };
    ok! { !g.ready(steps[1]).await };
    g.finish(newer, 1, None).await;
    ok! { g.ready(steps[1]).await };
}

#[tokio::test]
async fn a_step_whose_kind_changed_after_the_start_never_runs_and_independent_steps_do() {
    let g = Steps::new("steps_kinds").await;
    let mut start = Vec::new();
    for from in KINDS {
        for to in KINDS {
            start.push((from, to));
        }
    }
    let kinded = |title: &str, kind| NewTask {
        needs: TaskNeeds {
            planned_kind: Some(kind),
            ..Default::default()
        },
        ..new_task(title, &[])
    };
    let titles: Vec<String> = start
        .iter()
        .map(|(from, to)| format!("{from:?} to {to:?}"))
        .collect();
    let mut tasks: Vec<NewTask> = start
        .iter()
        .zip(&titles)
        .map(|((from, _), title)| kinded(title, *from))
        .collect();
    tasks.push(new_task("Independent", &[]));
    let steps = plan(&g.s, g.goal, &tasks).await;
    // One run starts from the plan that names every first kind.
    g.queue(steps[0], StartedBy::Plan).await.unwrap();
    for (i, ((_, to), title)) in start.iter().zip(&titles).enumerate() {
        g.drop(steps[i], "planned anew").await;
        let newer = g.add(replacing(title, i as i32 + 1, &[], Some(*to))).await;
        let same = start[i].0 == *to;
        eq! { g.ready(newer).await, same, "{title}" };
        for by in [StartedBy::Agent, StartedBy::Person, StartedBy::Plan] {
            if !same {
                eq! { g.queue(newer, by).await, None, "{title}" };
            }
        }
    }
    let held = g.waits("held").await;
    eq! { held.len(), 12 };
    ok! { held.iter().any(|(t, why)| t == "Research to Operations"
    && why == "its kind changed from research to operations after the work had started"), "{held:?}" };
    ok! { g.ready(*steps.last().unwrap()).await };
}

#[tokio::test]
async fn a_false_condition_skips_the_step_and_what_depends_on_it_and_lets_the_goal_end() {
    let g = Steps::new("steps_condition").await;
    let steps = plan(
        &g.s,
        g.goal,
        &[
            approval("Review"),
            when_approved("Publish", 1),
            new_task("Announce", &[2]),
            new_task("Archive", &[1]),
        ],
    )
    .await;
    for step in &steps[1..] {
        ok! { !g.ready(*step).await };
        eq! { g.queue(*step, StartedBy::Agent).await, None };
    }
    g.finish(steps[0], 1, Some(json!({"approved": false})))
        .await;

    ok! { !g.ready(steps[1]).await && !g.ready(steps[2]).await && g.ready(steps[3]).await };
    let unmet = "its condition does not hold: approved of \"Review\" must be true and is false";
    let skipped = [
        one("Publish", unmet),
        one(
            "Announce",
            &format!("it depends on \"Publish\", which is skipped: {unmet}"),
        ),
    ]
    .concat();
    eq! { g.waits("skipped").await, skipped };
    eq! { g.waits("held").await, [] };
    for step in &steps[1..3] {
        for by in [
            StartedBy::Plan,
            StartedBy::Rule,
            StartedBy::Agent,
            StartedBy::Person,
        ] {
            eq! { g.queue(*step, by).await, None };
        }
    }

    let end =
        async || sh! { &g.s, |tx| goals::goal_done(tx, g.goal, Some("Reviewed."), &[], &[]).await };
    ok! { !end().await, "an unfinished step that is not skipped keeps the goal open" };
    g.finish(steps[3], 2, None).await;
    ok! { end().await };
    let stand = sh! { &g.s, |tx| goals::stand(tx, g.goal).await }.unwrap();
    eq! { stand.reading, Reading::Done };
    eq! { g.waits("skipped").await, skipped };
    let ran: i64 = q1! { &g.s, "SELECT count(*) FROM goals.runs WHERE task_id = ANY($1)", vec![steps[1].0, steps[2].0] };
    eq! { ran, 0 };
}

#[tokio::test]
async fn a_true_condition_starts_the_step_and_a_field_nobody_recorded_holds_it() {
    let g = Steps::new("steps_condition_true").await;
    let steps = plan(
        &g.s,
        g.goal,
        &[
            approval("Review"),
            when_approved("Publish", 1),
            approval("Count"),
            when_approved("Order", 3),
        ],
    )
    .await;
    g.finish(steps[0], 1, Some(json!({"approved": true}))).await;
    ok! { g.ready(steps[1]).await };
    g.finish(steps[2], 1, None).await;
    ok! { !g.ready(steps[3]).await };
    eq! { g.waits("held").await, one("Order", "its condition cannot be read: \"Count\" recorded no approved") };
    ok! { !sh! { &g.s, |tx| goals::goal_done(tx, g.goal, Some("Done."), &[], &[]).await } };
}

#[tokio::test]
async fn a_waiting_step_keeps_its_recorded_input_and_a_retry_takes_the_newer_one_beside_it() {
    let g = Steps::new("steps_inputs").await;
    let steps = plan(
        &g.s,
        g.goal,
        &[approval("Collect"), when_approved("Send", 1)],
    )
    .await;
    let first = g.finish(steps[0], 1, Some(json!({"approved": true}))).await;
    let newer = g.add(replacing("Collect again", 1, &[], None)).await;
    let second = g.finish(newer, 2, Some(json!({"approved": false}))).await;

    // The condition and the file both come from the recorded run.
    ok! { g.ready(steps[1]).await };
    let run = g.queue(steps[1], StartedBy::Plan).await.unwrap();
    eq! { g.inputs(run).await, [("notes.md".to_owned(), 1, first)] };
    let claimed = g.claim(run).await;
    ok! { sh! { &g.s, |tx| {
        tx.execute("UPDATE goals.runs SET lease_until = now() - interval '2 hours' WHERE run_id = $1", &[&run.0]).await?;
        goals::run_lost(tx, claimed.run).await
    } } };
    let again = g.queue(steps[1], StartedBy::Rule).await.unwrap();
    eq! { g.inputs(again).await, [("notes.md".to_owned(), 1, first)], "the core's own attempt keeps the recorded input" };
    let claimed = g.claim(again).await;
    let end = End {
        cause: "exit",
        exit_code: Some(0),
        result: Some("done"),
        head: None,
    };
    sh! { &g.s, |tx| {
        goals::run_end(tx, again, claimed.claim, end).await?;
        goals::run_check(tx, again, Check::Unverified("look")).await?;
        goals::run_verdict(tx, again, &AgentId::new("alpha"), Verdict::Rejected, "wrong list").await
    } };
    eq! { g.queue(steps[1], StartedBy::Agent).await, None, "the current input says no" };

    // A third version says yes: the retry someone asks for takes it, and the earlier attempts keep their evidence.
    let latest = g.add(replacing("Collect once more", 3, &[], None)).await;
    let third = g.finish(latest, 3, Some(json!({"approved": true}))).await;
    let retried = g.queue(steps[1], StartedBy::Agent).await.unwrap();
    eq! { g.inputs(retried).await, [("notes.md".to_owned(), 3, third)] };
    eq! { g.inputs(run).await, [("notes.md".to_owned(), 1, first)] };
    eq! { g.inputs(again).await, [("notes.md".to_owned(), 1, first)] };
    ne! { second, third };
}

#[tokio::test]
async fn an_input_whose_proof_no_longer_counts_holds_the_step_until_someone_retries_it() {
    let g = Steps::new("steps_outdated").await;
    let steps = plan(
        &g.s,
        g.goal,
        &[new_task("Collect", &[]), new_task("Send", &[1])],
    )
    .await;
    g.finish(steps[0], 1, None).await;
    ex! { &g.s, "UPDATE goals.tasks SET recheck = true WHERE task_id = $1", steps[0].0 };
    let newer = g.add(replacing("Collect again", 1, &[], None)).await;
    let second = g.finish(newer, 2, None).await;
    let why = "its recorded input from step 1 no longer counts, since the target or method was corrected; a retry takes the one from step 3";
    eq! { g.waits("held").await, one("Send", why) };
    eq! { g.queue(steps[1], StartedBy::Plan).await, None };
    let retried = g.queue(steps[1], StartedBy::Agent).await.unwrap();
    eq! { g.inputs(retried).await, [("notes.md".to_owned(), 2, second)] };
}

#[tokio::test]
async fn an_act_nobody_confirmed_holds_the_steps_after_it_at_the_queue_and_at_the_claim() {
    let g = Steps::new("steps_unknown").await;
    let steps = plan(
        &g.s,
        g.goal,
        &[
            new_task("Send mail", &[]),
            new_task("Report", &[1]),
            new_task("Count", &[]),
        ],
    )
    .await;
    let run = g.queue(steps[0], StartedBy::Plan).await.unwrap();
    let claimed = g.claim(run).await;
    let content = json!({"to": "vendors@example.com"});
    let act = NewAct {
        kind: "mail",
        summary: "Mail the vendors",
        content: &content,
    };
    let begun = sh! { &g.s, |tx| goals::act_begin(tx, run, claimed.claim, act, async |_, _| Ok(Standing::Go { floor: false })).await };
    let (key, begun) = begun.expect("the claim holds");
    eq! { begun, Begun::Go };
    let sent = sh! { &g.s, |tx| goals::act_end(tx, run, claimed.claim, &key, Outcome::Done, "sent").await };
    eq! { sent, Reported::Recorded };
    let set = async |state: &str| ex! { &g.s, "UPDATE goals.acts SET state = $2 WHERE task_id = $1", steps[0].0, state };
    g.prove(&claimed, 1, None).await;
    let queued = g
        .queue(steps[1], StartedBy::Plan)
        .await
        .expect("no act stands against it");
    for state in ["started", "outcome_unknown"] {
        set(state).await;
        eq! { g.waits("held").await, [], "a queued run is a run" };
        let none =
            sh! { &g.s, |tx| goals::run_claim(tx, g.node, &["codex".into()], &[], LEASE).await };
        ok! { none.is_none(), "{state}" };
    }
    ex! { &g.s, "UPDATE goals.runs SET state = 'cancelled' WHERE run_id = $1", queued.0 };
    eq! { g.waits("held").await, one("Report", "nobody has confirmed whether this step of \"Send mail\" took effect: Mail the vendors") };
    for by in [
        StartedBy::Plan,
        StartedBy::Rule,
        StartedBy::Agent,
        StartedBy::Person,
    ] {
        eq! { g.queue(steps[1], by).await, None };
    }
    ok! { g.ready(steps[2]).await, "an independent step goes on" };
    set("done").await;
    ok! { g.queue(steps[1], StartedBy::Agent).await.is_some() };
}
