//! A goal as a multi-step run (lina#675): what holds, skips and starts a step, at the store.

use std::collections::BTreeMap;
use std::time::Duration;

use lina_core::goals::{
    self, Begun, BlockerKind, Check, Claimed, End, GoalId, NewAct, NewOwnerRequest, NewRun,
    NewTask, Outcome, Output, OutputType, PlannedKind, Reading, Reported, RunId, RunWhen, Standing,
    StartedBy, TaskId, TaskNeeds, Verdict, ledger,
};
use lina_core::nodes::{self, MachineId};
use lina_core::store::{AgentId, Store};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::support::Database;
use crate::{db_init, new_task, open_goal, plan, store};

const LEASE: Duration = Duration::from_secs(600);
const KINDS: [PlannedKind; 5] = [
    PlannedKind::Code,
    PlannedKind::Research,
    PlannedKind::Operations,
    PlannedKind::Timetable,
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
        self.queue_on("codex", task, started_by).await
    }

    async fn queue_on(&self, tool: &str, task: TaskId, started_by: StartedBy) -> Option<RunId> {
        let new = NewRun {
            brief: "go",
            started_by,
            tool: Some(tool),
        };
        sh! { &self.s, |tx| goals::run_queue(tx, task, new).await }
    }

    /// Ends a claimed run on a cause the core knows as lost access.
    async fn lose_access(&self, run: &Claimed, cause: &str) {
        let end = End {
            cause,
            exit_code: Some(1),
            result: None,
            head: None,
        };
        sh! { &self.s, |tx| {
            ok! { goals::run_end(tx, run.run, run.claim, end).await? };
            ok! { goals::run_check(tx, run.run, Check::Unverified(cause)).await? };
            Ok(())
        } };
    }

    async fn card(&self) -> Value {
        let card = sh! { &self.s, |tx| goals::item(tx, self.goal.0, LEASE).await }.unwrap();
        serde_json::to_value(card).unwrap()
    }

    /// The steps the goal's card names as held, with the reason, by title.
    async fn card_held(&self) -> BTreeMap<String, String> {
        let card = self.card().await;
        let waits = card["goal"]["waits"].as_array().unwrap().iter();
        let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
        waits
            .filter(|w| w["kind"] == "held")
            .map(|w| (text(&w["task"]), text(&w["why"])))
            .collect()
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

    /// Ends a claimed run, which the goal's agent then rejects.
    async fn reject(&self, run: &Claimed) {
        let end = End {
            cause: "exit",
            exit_code: Some(0),
            result: Some("done"),
            head: None,
        };
        sh! { &self.s, |tx| {
            goals::run_end(tx, run.run, run.claim, end).await?;
            goals::run_check(tx, run.run, Check::Unverified("look")).await?;
            goals::run_verdict(tx, run.run, &AgentId::new("alpha"), Verdict::Rejected, "wrong list").await
        } };
    }

    /// Declares the act of the claimed run and returns its key.
    async fn begin(&self, run: &Claimed) -> String {
        let content = json!({"to": "vendors@example.com"});
        let act = NewAct {
            kind: "mail",
            summary: "Mail the vendors",
            content: &content,
        };
        let begun = sh! { &self.s, |tx| goals::act_begin(tx, run.run, run.claim, act, async |_, _| Ok(Standing::Go { floor: false })).await };
        let (key, begun) = begun.expect("the claim holds");
        eq! { begun, Begun::Go };
        key
    }

    /// Whether the node is given nothing now.
    async fn nothing_to_claim(&self) -> bool {
        sh! { &self.s, |tx| goals::run_claim(tx, self.node, &["codex".into()], &[], LEASE).await }
            .is_none()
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

fn kinded(title: &str, after: &[i32], kind: PlannedKind) -> NewTask {
    NewTask {
        needs: TaskNeeds {
            planned_kind: Some(kind),
            ..Default::default()
        },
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
    let titles: Vec<String> = start
        .iter()
        .map(|(from, to)| format!("{from:?} to {to:?}"))
        .collect();
    let mut tasks: Vec<NewTask> = start
        .iter()
        .zip(&titles)
        .map(|((from, _), title)| kinded(title, &[], *from))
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
    eq! { held.len(), 20 };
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
async fn a_connection_only_a_skipped_step_waits_for_ends_with_the_goal_and_is_back_when_that_is_undone()
 {
    let g = Steps::new("steps_skipped_connection").await;
    let steps = plan(
        &g.s,
        g.goal,
        &[approval("Review"), when_approved("Publish", 1)],
    )
    .await;
    let agent = AgentId::new("alpha");
    let todo = sh! { &g.s, |tx| {
        let todo = goals::connection::wait(tx, g.goal, &agent, "mail", None, None).await?.unwrap();
        goals::tasks_hold(tx, &steps[1..], &[todo]).await?;
        Ok(todo)
    } };
    // One that ended before the goal does stays ended.
    let earlier =
        sh! { &g.s, |tx| goals::connection::wait(tx, g.goal, &agent, "files", None, None).await }
            .unwrap();
    ok! { sh! { &g.s, |tx| goals::todo_close(tx, earlier, None, goals::EndedBy::Core, None).await } };
    g.finish(steps[0], 1, Some(json!({"approved": false})))
        .await;
    let state = async |todo: goals::TodoId| -> String {
        q1! { &g.s, "SELECT state || coalesce(' by ' || ended_by, '') FROM goals.todos WHERE todo_id = $1", todo.0 }
    };
    eq! { state(todo).await, "open" };

    let marked = sh! { &g.s, |tx| goals::goal_done_by_person(tx, g.goal).await };
    eq! { marked, goals::Marked::Done };
    eq! { state(todo).await, "done by core" };
    let undone = sh! { &g.s, |tx| goals::goal_undo_done(tx, g.goal).await };
    eq! { undone, goals::Undone::Open };
    eq! { state(todo).await, "open" };
    eq! { state(earlier).await, "done by core" };
    ok! { sh! { &g.s, |tx| goals::goal_done(tx, g.goal, Some("Reviewed."), &[], &[]).await } };
    eq! { state(todo).await, "done by core" };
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
    g.reject(&claimed).await;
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
    let key = g.begin(&claimed).await;
    let sent = sh! { &g.s, |tx| goals::act_end(tx, run, claimed.claim, &key, Outcome::Done, "sent").await };
    eq! { sent, Reported::Recorded };
    let set = async |state: &str| ex! { &g.s, "UPDATE goals.acts SET state = $2 WHERE task_id = $1", steps[0].0, state };
    g.prove(&claimed, 1, None).await;
    let queued = g
        .queue(steps[1], StartedBy::Plan)
        .await
        .expect("no act stands against it");
    let why =
        "nobody has confirmed whether this step of \"Send mail\" took effect: Mail the vendors";
    for state in ["started", "outcome_unknown"] {
        set(state).await;
        eq! { g.waits("held").await, one("Report", why), "the card says why the queued run stays" };
        eq! { g.waits("queued").await, [] };
        ok! { g.nothing_to_claim().await, "{state}" };
    }
    ex! { &g.s, "UPDATE goals.runs SET state = 'cancelled' WHERE run_id = $1", queued.0 };
    eq! { g.waits("held").await, one("Report", why) };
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

#[tokio::test]
async fn a_queued_run_waits_once_a_step_before_it_is_removed_or_changes_kind_and_independent_ones_go_on()
 {
    let g = Steps::new("steps_queued").await;
    let steps = plan(
        &g.s,
        g.goal,
        &[
            kinded("Collect", &[], PlannedKind::Other),
            kinded("Send", &[1], PlannedKind::Other),
            kinded("Count", &[], PlannedKind::Other),
            kinded("Print", &[], PlannedKind::Other),
        ],
    )
    .await;
    let source = g.finish(steps[0], 1, None).await;
    let send = g.queue(steps[1], StartedBy::Plan).await.unwrap();
    let count = g.queue(steps[2], StartedBy::Plan).await.unwrap();

    let changed = g
        .add(replacing(
            "Collect again",
            1,
            &[],
            Some(PlannedKind::Research),
        ))
        .await;
    let kind = "kind changed from other to research after the work had started";
    let held = [
        one(
            "Send",
            &format!("it comes after \"Collect again\", whose {kind}"),
        ),
        one("Collect again", &format!("its {kind}")),
    ]
    .concat();
    eq! { g.waits("held").await, held };
    eq! { g.waits("queued").await, one("Count", "") };
    g.claim(count).await;
    ok! { g.nothing_to_claim().await, "a step before it changed kind" };

    g.drop(changed, "not needed").await;
    let removed = "it comes after \"Collect again\", which was removed from the plan: not needed";
    eq! { g.waits("held").await, one("Send", removed) };
    let print = g.queue(steps[3], StartedBy::Plan).await.unwrap();
    g.claim(print).await;
    ok! { g.nothing_to_claim().await, "a step before it was removed" };

    // A replacement of the first kind stands in for it, and the run goes on with the file it was queued with.
    g.add(replacing(
        "Collect once more",
        5,
        &[],
        Some(PlannedKind::Other),
    ))
    .await;
    eq! { g.waits("held").await, [] };
    g.claim(send).await;
    eq! { g.inputs(send).await, [("notes.md".to_owned(), 1, source)] };
}

#[tokio::test]
async fn a_retry_someone_asked_for_is_given_out_whatever_its_inputs_become_while_it_is_queued() {
    let g = Steps::new("steps_retry_queued").await;
    let yes = || Some(json!({"approved": true}));
    let steps = plan(
        &g.s,
        g.goal,
        &[approval("Collect"), when_approved("Send", 1)],
    )
    .await;
    g.finish(steps[0], 1, yes()).await;
    let first = g.queue(steps[1], StartedBy::Plan).await.unwrap();
    let recheck = async |task: TaskId| ex! { &g.s, "UPDATE goals.tasks SET recheck = true WHERE task_id = $1", task.0 };
    g.reject(&g.claim(first).await).await;
    recheck(steps[0]).await;
    let newer = g.add(replacing("Collect again", 1, &[], None)).await;
    let second = g.finish(newer, 2, yes()).await;
    let retried = g.queue(steps[1], StartedBy::Agent).await.unwrap();

    // While it waits out a limit its input is corrected once more and now says no: either would keep a new attempt
    // from being queued.
    ex! { &g.s, "UPDATE goals.runs SET not_before = now() + interval '1 hour' WHERE run_id = $1", retried.0 };
    recheck(newer).await;
    let latest = g.add(replacing("Collect once more", 3, &[], None)).await;
    g.finish(latest, 3, Some(json!({"approved": false}))).await;
    ex! { &g.s, "UPDATE goals.runs SET not_before = now() WHERE run_id = $1", retried.0 };
    let against = async |retry: bool| -> Vec<String> {
        q1! { &g.s, "SELECT array_agg(kind) FROM goals.step_blocks($1, $2)", steps[1].0, retry }
    };
    eq! { against(false).await, ["skipped", "input_outdated"] };
    eq! { against(true).await, ["skipped"] };
    eq! { g.waits("held").await, [] };
    g.claim(retried).await;
    eq! { g.inputs(retried).await, [("notes.md".to_owned(), 2, second)] };
}

#[tokio::test]
async fn lost_access_holds_the_queued_runs_that_need_it_until_the_failed_step_ends_another_way() {
    // No owner request is linked to this goal, so before the rule such a failure held none of its steps.
    let g = Steps::new("steps_access").await;
    let code = |title: &str| NewTask {
        kind: goals::TaskKind::Code {
            repo: "https://git.example.com/shop.git".into(),
            base: None,
        },
        ..new_task(title, &[])
    };
    let tasks = [
        new_task("Same tool", &[]),
        new_task("Same item", &[]),
        code("Same repository"),
        new_task("Independent", &[]),
        code("Sign in"),
        code("Open"),
        new_task("Start", &[]),
        new_task("Asked for", &[]),
    ];
    let steps = plan(&g.s, g.goal, &tasks).await;
    let failing = &steps[4..7];
    let causes = [
        "authentication",
        "permission denied",
        "executable not found",
    ];
    let lines = [
        "The worker needs authentication. Sign in before trying again.",
        "The worker did not have the required permission.",
        "The worker could not find a required program.",
    ];
    let needs = [
        ("Same tool", "the tool codex", [true, false, true]),
        // It names no tool and never ran, so the plan would start it now.
        ("Asked for", "the tool codex", [true, false, true]),
        ("Same item", "the vault item \"mail\"", [true, true, false]),
        (
            "Same repository",
            "the same repository",
            [true, true, false],
        ),
    ];
    let mut running = Vec::new();
    for step in failing {
        let run = g.queue(*step, StartedBy::Plan).await.unwrap();
        running.push(g.claim(run).await);
    }
    let same_tool = g.queue(steps[0], StartedBy::Plan).await.unwrap();
    for other in &steps[1..4] {
        let queued = g.queue_on("claude", *other, StartedBy::Plan).await;
        ok! { queued.is_some() };
    }
    // Named only now, since a step that names an item is queued on the person's words alone.
    let item = json!([{"item": "mail", "field": "password", "env": "MAIL_PASSWORD"}]);
    let named: Vec<Uuid> = [&steps[1..2], failing]
        .concat()
        .iter()
        .map(|t| t.0)
        .collect();
    ex! { &g.s, "UPDATE goals.tasks SET secrets = $2 WHERE task_id = ANY ($1)", named, item };
    // A removed step that work had started with stays on the card.
    let mut removed = BTreeMap::new();
    for (i, (run, cause)) in running.iter().zip(causes).enumerate() {
        g.lose_access(run, cause).await;
        let title = &tasks[4 + i].title;
        let mut held: BTreeMap<String, String> = needs
            .iter()
            .filter(|(_, _, by)| by[i])
            .map(|(step, what, _)| {
                let why = format!(
                    "it needs {what}, which failed for \"{title}\": {}",
                    lines[i]
                );
                ((*step).to_owned(), why)
            })
            .collect();
        held.insert(title.clone(), format!("its last run failed: {}", lines[i]));
        held.extend(removed.clone());
        eq! { g.card_held().await, held, "{cause}" };
        if i < 2 {
            g.drop(failing[i], "another way").await;
            let why = "it was removed from the plan: another way";
            removed.insert(title.clone(), why.to_owned());
            let gone = g.card_held().await;
            ok! { needs.iter().all(|(step, ..)| !gone.contains_key(*step)), "{gone:?}" };
        }
    }

    // The run someone asked for is given out, and so is the retry of the failed step, before the older held run.
    ok! { g.nothing_to_claim().await };
    let asked = g.queue(steps[7], StartedBy::Agent).await.unwrap();
    g.claim(asked).await;
    ex! { &g.s, "UPDATE goals.tasks SET secrets = '[]' WHERE task_id = $1", failing[2].0 };
    let retry = NewRun {
        brief: "use the other program",
        started_by: StartedBy::Agent,
        tool: Some("codex"),
    };
    let retry = sh! { &g.s, |tx| {
        let failed: Uuid = tx.query_one("SELECT run_id FROM goals.runs WHERE task_id = $1", &[&failing[2].0]).await?.get(0);
        ok! { goals::run_verdict(tx, RunId(failed), &AgentId::new("alpha"), Verdict::Rejected, "again").await? };
        goals::run_queue(tx, failing[2], retry).await
    } };
    let retried = g.claim(retry.expect("the retry is queued")).await;
    ok! { g.nothing_to_claim().await, "the retry has not ended" };
    g.prove(&retried, 1, None).await;
    // The access is back. The item was named without the person's words, which the claim found, so that run still waits.
    let mut held = removed;
    let words = lina_core::permissions::secrets::NO_WORDS;
    let why = format!("the vault item \"mail\" is {words}");
    held.insert("Same item".into(), why);
    eq! { g.card_held().await, held };
    g.claim(same_tool).await;
}

#[tokio::test]
async fn a_program_missing_on_one_node_leaves_the_step_to_another_node_that_offers_the_tool() {
    let g = Steps::new("steps_missing_program").await;
    // One title ends as the other does.
    let titles = ["Start", "Vendors: Next", "Next"];
    let tasks = titles.map(|title| new_task(title, &[]));
    let steps = plan(&g.s, g.goal, &tasks).await;
    let failed = g.queue(steps[0], StartedBy::Plan).await.unwrap();
    let failed = g.claim(failed).await;
    let other_tool = g.queue_on("claude", steps[1], StartedBy::Plan).await;
    ok! { other_tool.is_some() };
    let next = g.queue(steps[2], StartedBy::Plan).await.unwrap();
    g.lose_access(&failed, "executable not found").await;
    ok! { g.card_held().await.contains_key("Next"), "no other node offers the tool" };
    // With no verdict open, `detail` lists what the goal waits for, and says held where the run is still queued.
    let agent = AgentId::new("alpha");
    let rejected = sh! { &g.s, |tx| goals::run_verdict(tx, failed.run, &agent, Verdict::Rejected, "look elsewhere").await };
    ok! { rejected };
    let line = "The worker could not find a required program.";
    let next_held =
        format!("held: Next: it needs the tool codex, which failed for \"Start\": {line}");
    let start_held = format!("held: Start: its last run failed: {line}");
    eq! { g.card().await["detail"], json!(["queued: Vendors: Next", start_held, next_held]) };

    let facts: nodes::Facts = serde_json::from_value(json!({"os": "linux", "arch": "x86_64",
        "cpus": 8, "memory": 16_000, "slots": 1, "steady": true, "fast_link": true}))
    .unwrap();
    let tools = ["codex".to_owned()];
    let other = sh! { &g.s, |tx| {
        nodes::machine_invite(tx, "spare", &AgentId::new("alpha"), "spare", LEASE).await?;
        let id = nodes::machine_join(tx, "spare", "synthetic-token-spare").await?.unwrap();
        nodes::machine_seen(tx, id, &tools, &facts).await?;
        Ok(id)
    } };
    eq! { g.card_held().await.into_keys().collect::<Vec<_>>(), ["Start"] };
    ok! { g.nothing_to_claim().await, "the program is missing on this node" };
    let given = sh! { &g.s, |tx| goals::run_claim(tx, other, &tools, &[], LEASE).await };
    eq! { given.map(|c| c.run), Some(next) };
}

#[tokio::test]
async fn a_removed_step_still_names_the_act_nobody_confirmed_and_the_steps_after_it_wait_for_the_answer()
 {
    let g = Steps::new("steps_removed_unknown").await;
    let steps = plan(
        &g.s,
        g.goal,
        &[new_task("Send mail", &[]), new_task("Report", &[1])],
    )
    .await;
    let run = g.queue(steps[0], StartedBy::Plan).await.unwrap();
    g.begin(&g.claim(run).await).await;
    g.drop(steps[0], "wrong list").await;

    let removed = "it was removed from the plan: wrong list";
    let after = "it comes after \"Send mail\", which was removed from the plan: wrong list";
    let held = [
        one("Send mail", &format!("{removed}; nobody has confirmed whether this took effect: Mail the vendors")),
        one("Report", &format!("{after}; nobody has confirmed whether this step of \"Send mail\" took effect: Mail the vendors")),
    ]
    .concat();
    eq! { g.waits("held").await, held };
    let reading = async || {
        sh! { &g.s, |tx| goals::stand(tx, g.goal).await }
            .unwrap()
            .reading
    };
    eq! { reading().await, Reading::Waiting, "only the person or a receipt can tell" };

    ex! { &g.s, "UPDATE goals.acts SET state = 'done' WHERE task_id = $1", steps[0].0 };
    eq! { g.waits("held").await, [one("Send mail", removed), one("Report", after)].concat() };
    eq! { reading().await, Reading::Running, "the session plans what comes instead" };
}

#[tokio::test]
async fn a_saved_plan_leaves_the_sign_in_out_of_every_form_of_a_repository_address() {
    let g = Steps::new("steps_addresses").await;
    // As the plan names it, and as the insert-only version keeps it.
    let addresses = [
        (
            "HTTPS://bot:synthetic-token@git.example.com/shop.git",
            "HTTPS://git.example.com/shop.git",
        ),
        (
            "Git+SSH://bot@git.example.com/shop.git",
            "Git+SSH://git.example.com/shop.git",
        ),
        (
            "bot:synthetic-token@git.example.com:shop.git",
            "git.example.com:shop.git",
        ),
        (
            "bot:synthetic@token@git.example.com/shop.git",
            "git.example.com/shop.git",
        ),
        (
            " https://bot:synthetic-token@git.example.com/shop.git",
            "https://git.example.com/shop.git",
        ),
        (
            "git@git.example.com:shops/shop.git",
            "git@git.example.com:shops/shop.git",
        ),
        (
            "git.example.com:shops/shop@2.git",
            "git.example.com:shops/shop@2.git",
        ),
        (
            "ssh://git.example.com:22/shop.git",
            "ssh://git.example.com:22/shop.git",
        ),
        (
            "https://git.example.com/@shops/shop.git",
            "https://git.example.com/@shops/shop.git",
        ),
        ("/srv/git/shop@2.git", "/srv/git/shop@2.git"),
        (
            "https:///bot:synthetic-token@git.example.com/shop.git",
            "https://git.example.com/shop.git",
        ),
        (
            "other::https://bot:synthetic-token@git.example.com/shop.git",
            "other::https://git.example.com/shop.git",
        ),
        ("file:///srv/a@b/shop.git", "file:///srv/a@b/shop.git"),
    ];
    let tasks = addresses.map(|(repo, _)| NewTask {
        kind: goals::TaskKind::Code {
            repo: repo.into(),
            base: None,
        },
        ..new_task("Fix the form", &[])
    });
    plan(&g.s, g.goal, &tasks).await;
    let graph: Value =
        q1! { &g.s, "SELECT graph FROM goals.plan_versions WHERE goal_id = $1", g.goal.0 };
    let saved: Vec<&str> = graph
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["repo"].as_str().unwrap())
        .collect();
    eq! { saved, addresses.map(|(_, kept)| kept) };
}

#[tokio::test]
async fn a_skip_names_the_step_whose_result_it_was_read_from() {
    let g = Steps::new("steps_skip_source").await;
    let steps = plan(
        &g.s,
        g.goal,
        &[approval("Review"), when_approved("Publish", 1)],
    )
    .await;
    g.finish(steps[0], 1, Some(json!({"approved": false})))
        .await;
    // No correction: the recorded result still counts, whatever the newer one says.
    let newer = g.add(replacing("Review again", 1, &[], None)).await;
    g.finish(newer, 2, Some(json!({"approved": true}))).await;
    let unmet = "its condition does not hold: approved of \"Review\" must be true and is false";
    eq! { g.waits("skipped").await, one("Publish", unmet) };
}

#[tokio::test]
async fn a_request_waits_for_access_until_no_goal_it_started_has_lost_it() {
    let g = Steps::new("steps_request_access").await;
    let mine = plan(
        &g.s,
        g.goal,
        &[new_task("Write report", &[]), new_task("Count", &[])],
    )
    .await;
    let other = open_goal(&g.s, "alpha", "Tell the shops", None).await;
    let theirs = plan(&g.s, other, &[new_task("Mail the shops", &[])]).await[0];
    let agent = AgentId::new("alpha");
    let request = sh! { &g.s, |tx| {
        let new = NewOwnerRequest {
            request_key: "steps-request-access",
            agent: &agent,
            intake_decision_id: None,
            conversation_id: None,
            turn_id: None,
            owner_message_id: None,
            summary: "Tell everyone",
            next_action: "follow the goals",
        };
        let request = ledger::record_owner_request(tx, new).await?.ledger_id;
        ledger::link_goal(tx, request, g.goal, None).await?;
        ledger::link_goal(tx, request, other, None).await?;
        Ok(request)
    } };
    let entry = async || sh! { &g.s, |tx| ledger::get_owner_request(tx, request).await }.unwrap();
    let mut failed = Vec::new();
    for step in [mine[0], theirs] {
        let run = g.queue(step, StartedBy::Plan).await.unwrap();
        let run = g.claim(run).await;
        g.lose_access(&run, "authentication").await;
        failed.push(run);
    }
    let count = g.queue(mine[1], StartedBy::Agent).await.unwrap();
    g.prove(&g.claim(count).await, 1, None).await;
    eq! { entry().await.blocker_kind, Some(BlockerKind::Authentication), "neither step has its sign-in back" };

    for (run, blocked) in failed.iter().zip([Some(BlockerKind::Authentication), None]) {
        let again = NewRun {
            brief: "use the new sign-in",
            started_by: StartedBy::Agent,
            tool: Some("codex"),
        };
        let queued = sh! { &g.s, |tx| {
            ok! { goals::run_verdict(tx, run.run, &agent, Verdict::Rejected, "signed in now").await? };
            goals::run_queue(tx, run.task, again).await
        } };
        g.prove(&g.claim(queued.unwrap()).await, 1, None).await;
        eq! { entry().await.blocker_kind, blocked };
    }
    let open = entry().await;
    eq! { (open.state, open.blocker_reason), (ledger::LedgerState::Open, None) };
    eq! { open.next_action, Some(format!("follow goal {}", other.0)) };
}
