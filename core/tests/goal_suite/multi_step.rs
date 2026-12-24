//! A goal as a multi-step run on a real core (lina#675): what a killed core goes on with, what a retry runs, and which
//! outputs and files a later step reads.

use std::collections::HashMap;
use std::path::PathBuf;

use crate::common::*;
use lina_core::goals::run_after::AfterFile;
use lina_core::goals::{
    BlockerKind, NewOwnerRequest, Output, OutputType, PlannedKind, RunWhen, TaskNeeds, Uses, ledger,
};
use reqwest::StatusCode;

const NOTES: &str =
    "result: done\nstands: The notes are written.\nnext: Read them.\nartifacts: notes.md\n";
const REVIEWED: &str =
    "result: done\nstands: It is reviewed.\nnext: Go on.\nartifacts: notes.md, outputs.json\n";
const PROVED: &str = "result: done\nstands: The notes are written.\nnext: Read them.\nartifacts: notes.md\nproof 1: notes.md\n";
const BLOCKED: &str =
    "result: blocked\nstands: The list was the wrong one.\nnext: Name another list.\n";
const NEW_BRIEF: &str = "Read vendors-2024.csv and upload notes.md.";

fn step(title: &str, after: &[i32]) -> NewTask {
    NewTask {
        done_when: NOTES_CONDITION.into(),
        after: after.to_vec(),
        needs: TaskNeeds {
            planned_kind: Some(PlannedKind::Other),
            ..TaskNeeds::default()
        },
        ..new_task(title, other())
    }
}

fn replacing(title: &str, n: i32, kind: PlannedKind) -> NewTask {
    NewTask {
        needs: TaskNeeds {
            replaces: Some(n),
            planned_kind: Some(kind),
            ..TaskNeeds::default()
        },
        ..step(title, &[])
    }
}

fn when_approved(title: &str, equals: bool) -> NewTask {
    let mut task = step(title, &[1]);
    task.needs.run_when = Some(RunWhen {
        task: 1,
        field: "approved".into(),
        equals: json!(equals),
    });
    task
}

struct Steps {
    db: Database,
    s: Store,
    goal: GoalId,
    conv: Uuid,
    tasks: Vec<TaskId>,
    token: String,
    home: PathBuf,
    magpie: Magpie,
    /// `None` while the core is down.
    core: Option<Core>,
}

impl Steps {
    async fn start(name: &str, tasks: &[NewTask], replies: Vec<(&'static str, Reply)>) -> Self {
        let mut steps = Self::planned(name, tasks, replies).await;
        steps.start_core();
        steps
    }
    /// The goal is planned and no core is up yet.
    async fn planned(name: &str, tasks: &[NewTask], replies: Vec<(&'static str, Reply)>) -> Self {
        let (db, s) = store(name).await;
        let (_, token) = invite_join(&s, "box").await;
        let (home, magpie) = (temp_dir(name), keyed(replies));
        let (goal, conv, tasks) = open_goal(&s, "alpha", "Tell the vendors", "do it", tasks).await;
        Self {
            db,
            s,
            goal,
            conv,
            tasks,
            token,
            home,
            magpie,
            core: None,
        }
    }
    /// The process is killed with SIGKILL and gone when this returns.
    fn kill_core(&mut self) {
        drop(self.core.take().expect("the core is up"));
    }
    fn start_core(&mut self) {
        assert!(self.core.is_none());
        self.core = Some(driver_home(&self.db, &self.magpie, &self.home));
    }
    fn core(&self) -> &Core {
        self.core.as_ref().expect("the core is up")
    }
    fn runner(&self) -> Runner {
        Runner::new(self.core(), &self.token)
    }
    async fn add(&self, tasks: &[NewTask]) -> Vec<TaskId> {
        shared(&self.s, async |tx| {
            goals::plan_change(tx, self.goal, tasks, &[]).await
        })
        .await
    }
    /// The next run, which must be one of `task`, brings `notes` and ends as done.
    async fn finish(&self, task: TaskId, notes: &'static [u8]) -> Given {
        let runner = self.runner();
        let given = runner.take().await;
        assert_eq!(given.task, task);
        runner.upload(&given, "notes.md", notes).await;
        runner.exit(&given, NOTES).await;
        until("the step is not done", async || {
            task_state(&self.s, task).await == "done"
        })
        .await;
        given
    }
    /// Uploads the notes and `outputs` of a run and ends it as done. Returns once the core has judged it.
    async fn record(&self, given: &Given, outputs: &'static [u8]) {
        let runner = self.runner();
        runner.upload(given, "notes.md", b"counted").await;
        runner.upload(given, "outputs.json", outputs).await;
        runner.exit(given, REVIEWED).await;
        until("the run is not judged", async || {
            let sql = "SELECT state <> 'checking' OR verification_outcome IS NOT NULL FROM goals.runs WHERE run_id = $1";
            q1(&self.s, sql, &[&given.run.0]).await
        })
        .await;
    }
    /// The person corrects the target, so the result of `task` no longer counts, and `again` replaces it.
    async fn correct(&self, task: TaskId, again: NewTask) -> TaskId {
        let sql = "UPDATE goals.tasks SET recheck = true WHERE task_id = $1";
        exec(&self.s, sql, &[&task.0]).await;
        self.add(&[again]).await[0]
    }
    /// The waits of a kind on the goal's card, as `(task, why)`.
    async fn waits(&self, kind: &str) -> Vec<(String, String)> {
        let card = item(self.core(), self.goal.0).await;
        let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
        let waits = card["goal"]["waits"].as_array().unwrap().iter();
        waits
            .filter(|w| w["kind"] == kind)
            .map(|w| (text(&w["task"]), text(&w["why"])))
            .collect()
    }
}

fn wait(task: &str, why: &str) -> (String, String) {
    (task.to_owned(), why.to_owned())
}

#[tokio::test]
async fn a_core_killed_between_steps_starts_each_ready_step_once_and_repeats_none() {
    let tasks = [
        step("Collect", &[]),
        step("Count", &[]),
        step("Report", &[1]),
        step("Publish", &[2]),
    ];
    let mut g = Steps::start("steps_sweep", &tasks, Vec::new()).await;
    // The first two runs are queued here when the driver has not done so yet, so the test rests on the sweeps alone.
    for (task, new) in g.tasks.iter().zip(&tasks).take(2) {
        let run = NewRun {
            brief: &new.brief,
            started_by: StartedBy::Plan,
            tool: new.tool.as_deref(),
        };
        shared(&g.s, async |tx| goals::run_queue(tx, *task, run).await).await;
    }
    let runner = g.runner();
    let (one, two) = (runner.take().await, runner.take().await);
    let (collect, count) = if one.task == g.tasks[0] {
        (one, two)
    } else {
        (two, one)
    };
    assert_eq!((collect.task, count.task), (g.tasks[0], g.tasks[1]));
    for given in [&collect, &count] {
        runner.upload(given, "notes.md", b"so far").await;
    }

    // Each end reaches the store while no core is up, so only the sweep of the next start can go on from it.
    for (ended, next) in [(&collect, g.tasks[2]), (&count, g.tasks[3])] {
        g.kill_core();
        assert!(end_run(&g.s, ended.run, Claim(ended.claim), Some(NOTES)).await);
        assert!(runs(&g.s, next).await.is_empty());
        g.start_core();
        wait_runs(&g.s, next, 1).await;
    }

    let all = goal_runs(&g.s, g.goal).await;
    let shown: Vec<_> = all
        .iter()
        .map(|r| (r.attempt, r.state.as_str(), r.started_by.as_str()))
        .collect();
    let (done, next) = ((1, "proven", "plan"), (1, "queued", "plan"));
    assert_eq!(shown, [done, done, next, next]);
    assert_eq!((all[0].id, all[1].id), (collect.run, count.run));
    assert!(g.magpie.requests().is_empty(), "no session had to nudge it");
}

#[tokio::test]
async fn a_retry_after_the_mail_step_was_deleted_finishes_the_report_and_sends_no_mail() {
    let again =
        json!({"task": 1, "verdict": "retry", "note": "The list was wrong.", "brief": NEW_BRIEF});
    let mail = json!({"task": 2, "verdict": "retry", "note": "Send it after all."});
    let drop = json!({"drop": [{"task": 2, "why": "the vendors know already"}]});
    let replies = vec![
        ("goal", call("plan", drop)),
        ("goal", call_id("mail", "verify", mail)),
        ("goal", call("verify", again)),
        ("goal", text("The report runs again.")),
        ("goal", done("The report is written.")),
        ("goal", text("The goal is done.")),
        ("app", text("The report is written.")),
    ];
    let tasks = [
        step("Write report", &[]),
        step("Send mail", &[1]),
        step("File the report", &[1]),
    ];
    let g = Steps::start("steps_mail", &tasks, replies).await;
    let [report, mail, file] = g.tasks[..] else {
        unreachable!()
    };
    assert_eq!(g.runner().take_exit(BLOCKED).await.task, report);
    wait_runs(&g.s, report, 2).await;
    let removed = "it was removed from the plan: the vendors know already";
    let refused = tool_result_text(&asked(&g.magpie, "goal")[2], "mail");
    assert!(refused.contains(removed), "{refused}");
    assert_eq!(g.waits("held").await, [wait("Send mail", removed)]);

    let retried = g.finish(report, b"the report").await;
    assert!(retried.brief.contains(NEW_BRIEF), "{}", retried.brief);
    g.finish(file, b"filed").await;
    reads(&g.s, g.goal, Reading::Done, &[]).await;
    assert!(runs(&g.s, mail).await.is_empty(), "no mail is sent");
}

#[tokio::test]
async fn a_retry_of_an_edited_step_runs_its_saved_definition_and_keeps_the_failed_attempt() {
    let edited = json!({
        "title": "Collect from 2024", "purpose": "Collect", "kind": "other", "replaces": 1,
        "done_when": NOTES_CONDITION, "proof": [{"kind": "file", "what": "the notes"}], "brief": NEW_BRIEF,
    });
    let drop = json!([{"task": 1, "why": "the list was the wrong year"}]);
    let wider = "Read vendors-2024.csv with the closed shops and upload notes.md.";
    let retry = json!({"task": 1, "verdict": "retry", "note": "The closed shops were missing.", "brief": wider});
    let replies = vec![
        ("goal", call("plan", json!({"drop": drop, "add": [edited]}))),
        ("goal", text("It reads the list of 2024.")),
        ("goal", call_id("retry", "verify", retry)),
        ("goal", text("It reads the closed shops too.")),
    ];
    let tasks = [step("Collect", &[]), step("Send", &[1])];
    let g = Steps::start("steps_edited", &tasks, replies).await;
    let failed = g.runner().take_exit(BLOCKED).await;
    let engine = Runner::engine(g.core(), &g.token);
    let second = engine.take_exit(BLOCKED).await;
    assert!(second.brief.contains(NEW_BRIEF), "{}", second.brief);
    assert_ne!(second.task, failed.task);

    // The session names the step by its old number and gets the one that stands for it.
    wait_asked(&g.magpie, "goal", 4).await;
    let retried = tool_result_text(&asked(&g.magpie, "goal")[3], "retry");
    assert_eq!(retried, r#"{"queued":3}"#);
    let third = engine.take().await;
    assert_eq!(third.task, second.task);
    assert!(third.brief.contains(wider), "{}", third.brief);
    engine.upload(&third, "notes.md", b"the list of 2024").await;
    engine.exit(&third, PROVED).await;
    let send = g.runner().take().await;
    assert_eq!(send.task, g.tasks[1]);
    let given = AfterFile {
        task: 1,
        name: "notes.md".into(),
        content: b"the list of 2024".to_vec(),
    };
    assert_eq!(send.after, [given]);

    let sql =
        "SELECT r.definition, r.plan_version FROM goals.runs r JOIN goals.tasks t USING (task_id)
        WHERE t.goal_id = $1 ORDER BY t.n, r.attempt";
    let used = rows2::<String, i32>(&g.s, sql, &[&g.goal.0]).await;
    let used: Vec<_> = used.iter().map(|(d, v)| (d.as_str(), *v)).collect();
    let (saved, replaced, revised) = (("saved", 1), ("replacement", 2), ("revised", 2));
    assert_eq!(used, [saved, ("saved", 2), replaced, revised]);
    let kept = runs(&g.s, failed.task).await;
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].id, failed.run);
    assert_eq!(kept[0].brief, tasks[0].brief);
}

#[tokio::test]
async fn an_uploaded_output_of_the_wrong_type_goes_back_and_a_valid_one_picks_the_branch_with_no_model_call()
 {
    let mut review = step("Review", &[]);
    review.needs.outputs = vec![Output {
        name: "approved".into(),
        kind: OutputType::Boolean,
        values: Vec::new(),
    }];
    let tasks = [
        review,
        when_approved("Publish", true),
        when_approved("Archive", false),
    ];
    let g = Steps::start("steps_outputs", &tasks, Vec::new()).await;
    let runner = g.runner();
    let mut attempts = Vec::new();
    for outputs in [
        &br#"{"approved": "no"}"#[..],
        &br#"{"approved": false}"#[..],
    ] {
        let given = runner.take().await;
        assert_eq!(given.task, g.tasks[0]);
        runner.upload(&given, "notes.md", b"reviewed").await;
        runner.upload(&given, "outputs.json", outputs).await;
        runner.exit(&given, REVIEWED).await;
        attempts.push(given.run);
    }
    wait_runs(&g.s, g.tasks[2], 1).await;

    let kept = runs(&g.s, g.tasks[0]).await;
    assert_eq!(kept.iter().map(|r| r.id).collect::<Vec<_>>(), attempts);
    let why = "exit: outputs.json: approved must be true or false";
    assert_eq!(
        (kept[0].state.as_str(), kept[0].cause.as_str()),
        ("rejected", why)
    );
    let sql = "SELECT state, outputs FROM goals.runs WHERE run_id = $1";
    let recorded: (String, Value) = row2(&g.s, sql, &[&attempts[1].0]).await;
    assert_eq!(recorded, ("proven".into(), json!({"approved": false})));
    assert!(runs(&g.s, g.tasks[1]).await.is_empty());
    let unmet = "its condition does not hold: approved of \"Review\" must be true and is false";
    assert_eq!(g.waits("skipped").await, [wait("Publish", unmet)]);
    assert!(g.magpie.requests().is_empty(), "no model was asked");
}

/// A step that records `count`, which must repeat the count of step 1 when it comes after that one.
fn counting(title: &str, after: &[i32]) -> NewTask {
    let mut task = step(title, after);
    task.needs.outputs = vec![Output {
        name: "count".into(),
        kind: OutputType::Integer,
        values: Vec::new(),
    }];
    let used = after.iter().map(|n| Uses {
        task: *n,
        output: Some("count".into()),
        file: None,
        field: "count".into(),
    });
    task.needs.uses = used.collect();
    task
}

#[tokio::test]
async fn a_step_that_uses_an_earlier_result_is_proven_only_by_an_output_made_from_the_version_it_was_given()
 {
    let collect = counting("Collect", &[]);
    let report = counting("Report", &[1]);
    // It names the file it read by its hash instead.
    let mut print = step("Print", &[1]);
    print.needs.outputs = vec![Output {
        name: "read".into(),
        kind: OutputType::String,
        values: Vec::new(),
    }];
    print.needs.uses = vec![Uses {
        task: 1,
        output: None,
        file: Some("notes.md".into()),
        field: "read".into(),
    }];
    let mut announce = step("Announce", &[1]);
    announce.needs.order_only = vec![1];
    let mut again = counting("Collect again", &[]);
    again.needs.replaces = Some(1);
    let retry =
        json!({"task": 2, "verdict": "retry", "note": "The list grew.", "brief": NEW_BRIEF});
    let replies = vec![
        ("goal", call("verify", retry)),
        ("goal", text("It reads the newer list.")),
        ("goal", text("The report still names the old count.")),
    ];
    let tasks = [collect, report, print, announce];
    let g = Steps::start("steps_uses", &tasks, replies).await;
    let runner = g.runner();
    // Every worker here claims success. Returns how the core judged the run.
    let record = async |given: &Given, outputs: &'static [u8]| -> (String, String) {
        runner.upload(given, "notes.md", b"counted").await;
        runner.upload(given, "outputs.json", outputs).await;
        runner.exit(given, REVIEWED).await;
        let sql = "SELECT state, cause FROM goals.runs WHERE run_id = $1";
        let mut judged = (String::new(), String::new());
        until("the run is not judged", async || {
            judged = row2(&g.s, sql, &[&given.run.0]).await;
            judged.0 != "checking"
        })
        .await;
        judged
    };
    let first = runner.take().await;
    assert_eq!(record(&first, br#"{"count": 3}"#).await.0, "proven");

    let mut next = HashMap::new();
    for _ in 0..3 {
        let given = runner.take().await;
        next.insert(given.task.0, given);
    }
    let [_, report, print, announce] = g.tasks[..] else {
        unreachable!()
    };
    let told = &next[&announce.0];
    assert!(told.after.is_empty(), "it only waits, so it gets no files");
    runner.upload(told, "notes.md", b"told").await;
    runner.exit(told, NOTES).await;
    until("a step that only waits is not done", async || {
        task_state(&g.s, announce).await == "done"
    })
    .await;
    let read = json!({"read": sha256_hex(b"counted")}).to_string();
    let judged = record(&next[&print.0], read.leak().as_bytes()).await;
    assert_eq!(judged.0, "proven", "{}", judged.1);
    let brief = &next[&report.0].brief;
    assert!(
        brief.contains("the count in after/1/outputs.json"),
        "{brief}"
    );
    let ignored = "exit: outputs.json: count must be the count task 1 recorded, 3, and is 4";
    let judged = record(&next[&report.0], br#"{"count": 4}"#).await;
    assert_eq!(judged, ("rejected".into(), ignored.into()));

    // The core's own second attempt is given the same input. Then the input is replaced and the session asks again.
    let second = runner.take().await;
    assert_eq!(second.task, report);
    let newer = g.add(&[again]).await[0];
    let source = runner.take().await;
    assert_eq!(source.task, newer);
    assert_eq!(record(&source, br#"{"count": 5}"#).await.0, "proven");
    runner.exit(&second, BLOCKED).await;
    let third = runner.take().await;
    assert_eq!(third.task, report);
    let replaced = "exit: outputs.json: count must be the count task 1 recorded, 5, and is 3";
    let judged = record(&third, br#"{"count": 3}"#).await;
    assert_eq!(judged, ("rejected".into(), replaced.into()));
    assert_ne!(task_state(&g.s, report).await, "done");
}

#[tokio::test]
async fn a_step_planned_before_uses_existed_gets_the_earlier_files_and_is_proven_as_before() {
    let tasks = [step("Collect", &[]), step("Send", &[1])];
    let g = Steps::start("steps_older", &tasks, Vec::new()).await;
    g.finish(g.tasks[0], b"the list").await;
    let send = g.finish(g.tasks[1], b"sent").await;
    let given = AfterFile {
        task: 1,
        name: "notes.md".into(),
        content: b"the list".to_vec(),
    };
    assert_eq!(send.after, [given]);
}

#[tokio::test]
async fn a_result_made_from_an_input_that_was_corrected_since_is_neither_proven_nor_accepted() {
    let review = NewTask {
        done_when: "The review names the count.".into(),
        ..counting("Review", &[1])
    };
    let tasks = [counting("Collect", &[]), review, counting("Report", &[1])];
    let accept = json!({"task": 2, "verdict": "accept", "note": "It names the count."});
    let replies = vec![
        ("goal", text("I read it later.")),
        ("goal", call_id("accept", "verify", accept)),
        ("goal", text("It waits for the new count.")),
        ("goal", text("The report waits too.")),
    ];
    let g = Steps::start("steps_corrected", &tasks, replies).await;
    let runner = g.runner();
    let record = async |given: &Given| {
        runner.upload(given, "notes.md", b"counted").await;
        runner
            .upload(given, "outputs.json", br#"{"count": 3}"#)
            .await;
        runner.exit(given, REVIEWED).await;
    };
    let collect = runner.take().await;
    record(&collect).await;
    let (one, two) = (runner.take().await, runner.take().await);
    let (review, report) = if one.task == g.tasks[1] {
        (one, two)
    } else {
        (two, one)
    };
    record(&review).await;
    wait_asked(&g.magpie, "goal", 1).await;
    wait_settled(&g.s, g.conv).await;

    // The person corrects what is counted. Step 1 no longer counts, and the step that replaces it is not done.
    let sql = "UPDATE goals.tasks SET recheck = true WHERE task_id = $1";
    exec(&g.s, sql, &[&collect.task.0]).await;
    let mut again = counting("Collect again", &[]);
    again.needs.replaces = Some(1);
    g.add(&[again]).await;
    let replaced = runner.take().await;
    runner.exit(&replaced, BLOCKED).await;
    wait_asked(&g.magpie, "goal", 3).await;
    let why = "its input from task 1 no longer counts, since the target or method was corrected; \
               a retry takes the result of the task that replaces it";
    let refused = tool_result_text(&asked(&g.magpie, "goal")[2], "accept");
    assert!(refused.contains(why), "{refused}");
    assert_eq!(runs(&g.s, review.task).await[0].state, "unverified");

    record(&report).await;
    until("the report is not judged", async || {
        runs(&g.s, report.task).await[0].state != "checking"
    })
    .await;
    let judged = &runs(&g.s, report.task).await[0];
    let why = format!("exit: outputs.json: {why}");
    assert_eq!((judged.state.as_str(), &judged.cause), ("rejected", &why));
}

fn handed_part() -> NewTask {
    NewTask {
        kind: TaskKind::Other {
            doer: Some(alpha()),
        },
        tool: None,
        ..step("Ask the vendors", &[])
    }
}

#[tokio::test]
async fn a_failed_check_of_a_handed_part_holds_the_step_that_uses_it_and_the_card_says_why() {
    let verdict = || {
        vec![Output {
            name: "verdict".into(),
            kind: OutputType::String,
            values: vec!["passed".into()],
        }]
    };
    let mut check = step("Check prices", &[1]);
    check.needs.order_only = vec![1];
    check.needs.outputs = verdict();
    let mut order = step("Order", &[2]);
    order.needs.outputs = verdict();
    order.needs.uses = vec![Uses {
        task: 2,
        output: Some("verdict".into()),
        file: None,
        field: "verdict".into(),
    }];
    let accept = json!({"task": 2, "verdict": "accept", "note": "The agent said it is done."});
    let replies = vec![
        ("goal", call_id("accept", "verify", accept)),
        ("goal", text("The prices are not right.")),
        ("goal", text("The order goes on.")),
    ];
    let tasks = [handed_part(), check, order];
    let mut g = Steps::planned("steps_check", &tasks, replies).await;
    let [part, check, order] = g.tasks[..] else {
        unreachable!()
    };
    // The other agent's goal ends and says that it is done, which ends the part.
    let agent = alpha();
    let ended = g.s.scoped(&agent, async |tx| {
        let taker = goals::handoff::taker(tx, &alpha()).await?.unwrap();
        let title = goals::GoalTitle::parse("Ask the vendors").unwrap();
        let goal = goals::handoff::hand_part(tx, &taker, part, title, "Ask them.").await?;
        goals::goal_done(tx, goal, Some("Acme asks 40 a chair."), &[], &[]).await
    });
    assert!(ended.await.unwrap());
    g.start_core();

    let runner = g.runner();
    let record = async |given: &Given, outputs: &'static [u8]| {
        runner.upload(given, "notes.md", b"checked").await;
        runner.upload(given, "outputs.json", outputs).await;
        runner.exit(given, REVIEWED).await;
        until("the check is not judged", async || {
            runs(&g.s, given.task).await.last().unwrap().state != "checking"
        })
        .await;
    };
    let given = runner.take().await;
    assert_eq!(given.task, check);
    let reported = "- task 1 (Ask the vendors), done by alpha: Acme asks 40 a chair.";
    assert!(given.brief.contains(reported), "{}", given.brief);
    record(&given, br#"{"verdict": "failed"}"#).await;
    let judged = &runs(&g.s, check).await[0];
    let cause = "exit: outputs.json: verdict must be one of: passed";
    assert_eq!(
        (judged.state.as_str(), judged.cause.as_str()),
        ("unverified", cause)
    );
    wait_asked(&g.magpie, "goal", 2).await;
    let refused = tool_result_text(&asked(&g.magpie, "goal")[1], "accept");
    assert!(
        refused.contains("its verdict is not the passing one"),
        "{refused}"
    );
    wait_settled(&g.s, g.conv).await;
    let why = format!("it comes after the check \"Check prices\", which has not passed: {cause}");
    assert_eq!(g.waits("held").await, [wait("Order", &why)]);
    assert!(runs(&g.s, order).await.is_empty(), "it is held");
    assert_eq!(goal_state(&g.s, g.goal).await, "open");

    // A check that passes lets it go on.
    let again = NewRun {
        brief: NEW_BRIEF,
        started_by: StartedBy::Agent,
        tool: tasks[1].tool.as_deref(),
    };
    let queued = shared(&g.s, async |tx| {
        let rejected = goals::Verdict::Rejected;
        assert!(goals::run_verdict(tx, given.run, &alpha(), rejected, "Ask again.").await?);
        goals::run_queue(tx, check, again).await
    });
    assert!(queued.await.is_some());
    record(&runner.take().await, br#"{"verdict": "passed"}"#).await;
    assert_eq!(runner.take().await.task, order);
}

#[tokio::test]
async fn a_plan_is_refused_until_each_step_says_what_it_uses_of_the_ones_before_it() {
    let task = |title: &str, more: Value| {
        let mut task = json!({
            "title": title, "purpose": title, "kind": "other", "done_when": NOTES_CONDITION,
            "proof": [{"kind": "file", "what": "the notes"}], "brief": title,
            "outputs": [{"name": "count", "type": "integer"}],
        });
        let fields = task.as_object_mut().unwrap();
        fields.extend(more.as_object().unwrap().clone());
        task
    };
    let plan = |more: Value| {
        let mut report = task("Report", json!({"after": [2]}));
        let fields = report.as_object_mut().unwrap();
        fields.extend(more.as_object().unwrap().clone());
        json!({"add": [task("Collect", json!({})), report]})
    };
    let uses = |n: i32| json!([{"task": n, "output": "count", "field": "count"}]);
    let through = json!({"add": [
        task("Read prices", json!({"after": [1], "order_only": [1]})),
        task("Report", json!({"after": [2], "uses": uses(2)})),
    ]});
    let refusals = [
        (
            "used",
            plan(json!({"after": [1], "uses": uses(1)})),
            "the task 'Report' comes after task 1 ('Ask the vendors'), which is handed to an agent, and that agent's word is no proof",
        ),
        (
            "silent",
            plan(json!({"after": [1]})),
            "the task 'Report' comes after task 1 ('Ask the vendors'), which is handed to an agent, and that agent's word is no proof",
        ),
        (
            "through",
            through,
            "'Report' reads task 2 ('Read prices'), which comes after 'Ask the vendors', a part handed to an agent, so 'Read prices' has to check",
        ),
        (
            "unsaid",
            plan(json!({})),
            "the task 'Report' comes after task 2: when its result needs that task's result, name it in uses",
        ),
    ];
    let mut replies: Vec<_> = refusals
        .iter()
        .map(|(id, args, _)| ("goal", call_id(id, "plan", args.clone())))
        .collect();
    replies.push((
        "goal",
        call_id("said", "plan", plan(json!({"uses": uses(2)}))),
    ));
    replies.push(("goal", text("It is planned.")));
    let g = Steps::start("steps_unsaid", &[handed_part()], replies).await;
    wait_asked(&g.magpie, "goal", 6).await;
    let last = &asked(&g.magpie, "goal")[5];
    for (id, _, why) in &refusals {
        let refused = tool_result_text(last, id);
        assert!(refused.contains(why), "{id}: {refused}");
    }
    let sql = "SELECT s -> 'uses' FROM goals.plan_versions v, jsonb_array_elements(v.graph) s
        WHERE v.goal_id = $1 AND s ->> 'title' = 'Report'";
    let saved: Vec<Value> = col1(&g.s, sql, &[&g.goal.0]).await;
    assert_eq!(
        saved,
        [uses(2)],
        "only the last plan is saved, with its uses"
    );
}

#[tokio::test]
async fn a_plan_whose_condition_names_a_field_no_step_records_is_refused_whole() {
    let task = |title: &str, more: Value| {
        let mut task = json!({
            "title": title, "purpose": title, "kind": "other", "done_when": NOTES_CONDITION,
            "proof": [{"kind": "file", "what": "the notes"}], "brief": title,
        });
        let fields = task.as_object_mut().unwrap();
        fields.extend(more.as_object().unwrap().clone());
        task
    };
    let plan = |field: &str| {
        let outputs = json!([{"name": "approved", "type": "boolean"}]);
        let when = json!({"task": 1, "field": field, "equals": true});
        let review = task("Review", json!({"outputs": outputs}));
        json!({"add": [review, task("Publish", json!({"after": [1], "order_only": [1], "run_when": when}))]})
    };
    let replies = vec![
        ("goal", call_id("signed", "plan", plan("signed"))),
        ("goal", call_id("approved", "plan", plan("approved"))),
        ("goal", text("It is planned.")),
    ];
    let g = Steps::start("steps_refused", &[], replies).await;
    wait_asked(&g.magpie, "goal", 3).await;
    let last = &asked(&g.magpie, "goal")[2];
    let refused = tool_result_text(last, "signed");
    let why =
        "run_when of 'Publish' reads signed, which task 1 ('Review') does not declare in outputs";
    assert!(refused.contains(why), "{refused}");
    let sql = "SELECT title FROM goals.tasks WHERE goal_id = $1 ORDER BY n";
    let planned: Vec<String> = col1(&g.s, sql, &[&g.goal.0]).await;
    assert_eq!(
        planned,
        ["Review", "Publish"],
        "only the second plan is saved"
    );
}

#[tokio::test]
async fn a_waiting_step_reads_the_file_recorded_before_two_restarts_and_a_retry_leaves_that_evidence()
 {
    let retry =
        json!({"task": 2, "verdict": "retry", "note": "The list was old.", "brief": NEW_BRIEF});
    let replies = vec![
        ("goal", text("The mail goes to all of them.")),
        ("goal", call("verify", retry)),
        ("goal", text("It reads the newer list.")),
    ];
    let tasks = [step("Collect", &[]), step("Send", &[1])];
    let mut g = Steps::start("steps_replaced", &tasks, replies).await;
    let send = g.tasks[1];
    let asks = NewTodo {
        task: Some(send),
        ..new_todo(Some(g.goal), "Which vendors get the mail?")
    };
    let todo = open_todo(&g.s, "alpha", asks).await;
    let first = g.finish(g.tasks[0], b"the first list").await;
    let newer = g
        .add(&[replacing("Collect again", 1, PlannedKind::Other)])
        .await;
    let second = g.finish(newer[0], b"the second list").await;
    for _ in 0..2 {
        g.kill_core();
        g.start_core();
    }
    assert!(runs(&g.s, send).await.is_empty(), "it waits for the answer");

    answer_item(g.core(), todo.0, "All of them.").await;
    let notes = |content: &[u8]| AfterFile {
        task: 1,
        name: "notes.md".into(),
        content: content.to_vec(),
    };
    let resumed = g.runner().take().await;
    assert_eq!(resumed.task, send);
    assert_eq!(resumed.after, [notes(b"the first list")]);
    wait_asked(&g.magpie, "goal", 1).await;
    wait_settled(&g.s, g.conv).await;

    g.runner().exit(&resumed, BLOCKED).await;
    let retried = g.runner().take().await;
    assert_eq!(retried.after, [notes(b"the second list")]);
    let sql = "SELECT i.source_run, encode(i.sha256, 'hex') FROM goals.run_inputs i JOIN goals.runs r USING (run_id)
        WHERE r.task_id = $1 ORDER BY r.attempt";
    let evidence = rows2::<Uuid, String>(&g.s, sql, &[&send.0]).await;
    let given = [
        (first.run.0, sha256_hex(b"the first list")),
        (second.run.0, sha256_hex(b"the second list")),
    ];
    assert_eq!(evidence, given);
}

#[tokio::test]
async fn a_failed_model_sign_in_holds_the_other_engine_steps_while_independent_steps_finish() {
    let engine_step = |title: &str| NewTask {
        tool: Some("lina-engine".into()),
        ..step(title, &[])
    };
    let tasks = [
        engine_step("Write report"),
        step("Collect", &[]),
        step("Count", &[2]),
    ];
    // Only the person's words and the resume at the end wake the session.
    let later = (0..4).map(|_| ("goal", text("The report is tried again later.")));
    let mut replies: Vec<_> = later.collect();
    replies.extend([
        ("app", call("work_list", json!({}))),
        ("app", text("Listed.")),
    ]);
    let g = Steps::start("steps_sign_in", &tasks, replies).await;
    let request = shared(&g.s, async |tx| {
        let new = NewOwnerRequest {
            request_key: "steps-sign-in",
            agent: &alpha(),
            intake_decision_id: None,
            conversation_id: Some(g.conv),
            turn_id: None,
            owner_message_id: None,
            summary: "Tell the vendors",
            next_action: "follow the goal",
        };
        let request = ledger::record_owner_request(tx, new).await?.ledger_id;
        ledger::link_goal(tx, request, g.goal, None).await?;
        Ok(request)
    })
    .await;
    let [report, collect, count] = g.tasks[..] else {
        unreachable!()
    };
    let engine = Runner::engine(g.core(), &g.token);
    let failed = engine.take().await;
    assert_eq!(failed.task, report);
    let refused = json!({"cause": "authentication", "exit_code": 1, "result": null, "head": null});
    assert_eq!(engine.end(&failed, refused).await, StatusCode::NO_CONTENT);
    until("the request is not blocked", async || {
        let read = async |tx: &Transaction<'_>| ledger::get_owner_request(tx, request).await;
        let entry = shared(&g.s, read).await.unwrap();
        entry.blocker_kind == Some(BlockerKind::Authentication)
    })
    .await;

    let check = g.add(&[engine_step("Check figures")]).await[0];
    g.finish(collect, b"the vendors").await;
    until(
        "lost access in one step stopped an independent one",
        async || runs(&g.s, count).await.len() == 1,
    )
    .await;
    g.finish(count, b"12 vendors").await;
    let line = "The worker needs authentication. Sign in before trying again.";
    let lost = format!("it needs the tool lina-engine, which failed for \"Write report\": {line}");
    let mut held = g.waits("held").await;
    held.sort();
    let failed = format!("its last run failed: {line}");
    assert_eq!(
        held,
        [wait("Check figures", &lost), wait("Write report", &failed)]
    );
    let detail = [
        "verify: Write report".to_owned(),
        format!("held: Write report: {failed}"),
        format!("held: Check figures: {lost}"),
    ];
    let card = item(g.core(), g.goal.0).await;
    assert_eq!(card["detail"], json!(detail), "waits and detail agree");
    assert!(runs(&g.s, check).await.is_empty(), "it needs the sign-in");
    assert!(
        g.magpie.requests().is_empty(),
        "only the person can sign in"
    );

    // The agent reads the same reason in its note of changed goals, in work_list and in the goal's digest.
    talk(g.core(), "Show my work").await;
    let app = asked(&g.magpie, "app");
    let note = joined(&app[0]);
    assert!(note.contains(&detail.join("; ")), "{note}");
    let listed = tool_results(&app[1])[0]["goals"][0].to_string();
    let cut = "held: Write report: its last run failed: The worker needs authentication.";
    assert!(listed.contains(cut), "{listed}");
    talk_item(g.core(), g.goal.0, "How is it going?").await;
    let digest = digest(&g.magpie, 0);
    let stand = format!("Stand: running\n- {}", detail.join("\n- "));
    assert!(digest.contains(&stand), "{digest}");

    shared(&g.s, async |tx| {
        assert!(goals::goal_stop(tx, g.goal, "signing in").await?);
        assert!(goals::goal_resume(tx, g.goal).await?);
        Ok(())
    })
    .await;
    assert_eq!(engine.take().await.task, check);
}

#[tokio::test]
async fn queued_runs_the_plan_holds_back_take_no_place_from_an_independent_step() {
    let tasks = [
        step("Collect", &[]),
        step("Send", &[1]),
        step("Print", &[1]),
        step("Publish", &[1]),
    ];
    let g = Steps::start("steps_places", &tasks, Vec::new()).await;
    g.finish(g.tasks[0], b"the list").await;
    for held in &g.tasks[1..] {
        wait_runs(&g.s, *held, 1).await;
    }
    let changed = replacing("Collect again", 1, PlannedKind::Research);
    let added = g.add(&[changed, step("Count", &[])]).await;
    let given = g.runner().take().await;
    assert_eq!(given.task, added[1], "the older runs are not given out");
    let held: Vec<String> = g.waits("held").await.into_iter().map(|(t, _)| t).collect();
    assert_eq!(held, ["Send", "Print", "Publish", "Collect again"]);
}

/// A review that records a decision, which a later step can start on.
fn deciding(title: &str) -> NewTask {
    let mut task = step(title, &[]);
    task.needs.outputs = vec![Output {
        name: "decision".into(),
        kind: OutputType::String,
        values: Vec::new(),
    }];
    task
}

/// Its review said "later", which skips "Publish"; then the target was corrected and "Review again" replaced it. "Count"
/// still runs, so nothing has woken the session yet.
async fn skipped_then_corrected(name: &str, replies: Vec<(&'static str, Reply)>) -> (Steps, Given) {
    let mut publish = step("Publish", &[1]);
    publish.needs.run_when = Some(RunWhen {
        task: 1,
        field: "decision".into(),
        equals: json!("yes"),
    });
    let tasks = [deciding("Review"), publish, step("Count", &[])];
    let g = Steps::start(name, &tasks, replies).await;
    let (one, two) = (g.runner().take().await, g.runner().take().await);
    let (review, count) = if one.task == g.tasks[0] {
        (one, two)
    } else {
        (two, one)
    };
    g.record(&review, br#"{"decision": "later"}"#).await;
    let unmet =
        "its condition does not hold: decision of \"Review\" must be \"yes\" and is \"later\"";
    assert_eq!(g.waits("skipped").await, [wait("Publish", unmet)]);
    let mut again = deciding("Review again");
    again.needs.replaces = Some(1);
    g.correct(review.task, again).await;
    assert_eq!(
        g.waits("skipped").await,
        [],
        "the old review decides nothing"
    );
    (g, count)
}

#[tokio::test]
async fn a_step_skipped_on_a_result_that_was_corrected_runs_when_the_new_one_says_yes_before_the_goal_can_end()
 {
    let retry = json!({"task": 2, "verdict": "retry", "note": "The new review says yes."});
    let replies = vec![
        ("goal", done("It is reviewed.")),
        ("goal", call("verify", retry)),
        ("goal", text("It is being published.")),
        ("goal", done("It is published.")),
        ("goal", text("The goal is done.")),
        ("app", text("It is published.")),
    ];
    let (g, count) = skipped_then_corrected("steps_skip_yes", replies).await;
    let publish = g.tasks[1];
    let again = g.runner().take().await;
    g.record(&again, br#"{"decision": "yes"}"#).await;
    let why = "its recorded input from step 1 no longer counts, since the target or method was corrected; \
               a retry takes the one from step 4";
    assert_eq!(g.waits("held").await, [wait("Publish", why)]);
    assert_eq!(g.waits("skipped").await, []);

    g.runner().upload(&count, "notes.md", b"counted").await;
    g.runner().exit(&count, NOTES).await;
    wait_asked(&g.magpie, "goal", 2).await;
    let refused = tool_refusal(&asked(&g.magpie, "goal")[1]).to_string();
    assert!(refused.contains("Publish"), "{refused}");
    assert_eq!(goal_state(&g.s, g.goal).await, "open");
    g.finish(publish, b"published").await;
    reads(&g.s, g.goal, Reading::Done, &[]).await;
    assert_eq!(runs(&g.s, publish).await.len(), 1);
}

#[tokio::test]
async fn a_step_skipped_on_a_result_that_was_corrected_stays_skipped_for_what_the_new_one_says() {
    let replies = vec![
        ("goal", done("It is reviewed.")),
        ("goal", text("The goal is done.")),
        ("app", text("It is reviewed.")),
    ];
    let (g, count) = skipped_then_corrected("steps_skip_no", replies).await;
    let again = g.runner().take().await;
    g.record(&again, br#"{"decision": "no"}"#).await;
    let unmet =
        "its condition does not hold: decision of \"Review again\" must be \"yes\" and is \"no\"";
    assert_eq!(g.waits("skipped").await, [wait("Publish", unmet)]);
    assert_eq!(g.waits("held").await, []);

    g.runner().upload(&count, "notes.md", b"counted").await;
    g.runner().exit(&count, NOTES).await;
    reads(&g.s, g.goal, Reading::Done, &[]).await;
    assert_eq!(g.waits("skipped").await, [wait("Publish", unmet)]);
    assert!(runs(&g.s, g.tasks[1]).await.is_empty());
}

#[tokio::test]
async fn a_correction_inside_the_review_window_sends_the_run_back_and_starts_nothing_on_its_result()
{
    let tasks = [
        counting("Collect", &[]),
        counting("Report", &[1]),
        step("Send", &[2]),
    ];
    let mut g = Steps::planned("steps_window", &tasks, Vec::new()).await;
    let home = g.home.to_str().unwrap().to_owned();
    let env = [
        ("LINA_HOME", home.as_str()),
        ("LINA_REVIEW_WINDOW_SECS", "600"),
    ];
    g.core = Some(Core::launch(&g.db, &g.magpie, &env, GOAL_DRIVER_ON));
    let deadline_passes = async |given: &Given| {
        let sql =
            "UPDATE goals.runs SET review_deadline = now() - interval '1 second' WHERE run_id = $1";
        exec(&g.s, sql, &[&given.run.0]).await;
    };
    let in_window = async |given: &Given| -> (String, Option<String>) {
        let sql = "SELECT state, verification_outcome FROM goals.runs WHERE run_id = $1";
        row2(&g.s, sql, &[&given.run.0]).await
    };
    let waiting = ("checking".to_owned(), Some("proven".to_owned()));
    let collect = g.runner().take().await;
    g.record(&collect, br#"{"count": 3}"#).await;
    assert_eq!(in_window(&collect).await, waiting);
    deadline_passes(&collect).await;
    let report = g.runner().take().await;
    assert_eq!(report.task, g.tasks[1]);
    g.record(&report, br#"{"count": 3}"#).await;
    assert_eq!(in_window(&report).await, waiting);

    let mut again = counting("Collect again", &[]);
    again.needs.replaces = Some(1);
    g.correct(collect.task, again).await;
    deadline_passes(&report).await;
    until("the report is not judged", async || {
        runs(&g.s, report.task).await[0].state != "checking"
    })
    .await;
    let judged = runs(&g.s, report.task).await;
    let why = "its input from task 1 no longer counts, since the target or method was corrected; \
               a retry takes the result of the task that replaces it";
    assert_eq!(
        (judged[0].state.as_str(), judged[0].cause.as_str()),
        ("rejected", why)
    );
    assert_eq!(
        judged.len(),
        1,
        "the core does not repeat it on the old input"
    );
    assert_eq!(task_state(&g.s, report.task).await, "planned");
    assert!(
        runs(&g.s, g.tasks[2]).await.is_empty(),
        "nothing starts on it"
    );
}

#[tokio::test]
async fn a_code_run_that_ignored_the_earlier_result_goes_back_with_both_values_and_a_right_one_waits_for_review()
 {
    let mut fix = NewTask {
        kind: TaskKind::Code {
            repo: "https://git.example.com/shop.git".into(),
            base: None,
        },
        done_when: "The form shows the count.".into(),
        ..counting("Fix the form", &[1])
    };
    fix.needs.planned_kind = Some(PlannedKind::Code);
    let replies = vec![("goal", text("I review the branch later."))];
    let g = Steps::start("steps_code", &[counting("Collect", &[]), fix], replies).await;
    let collect = g.runner().take().await;
    g.record(&collect, br#"{"count": 3}"#).await;
    let head = "0123456789abcdef0123456789abcdef01234567";
    let ignored = "exit: outputs.json: count must be the count task 1 recorded, 3, and is 4";
    for (attempt, outputs, judged) in [
        (0, &br#"{"count": 4}"#[..], ("rejected", ignored)),
        (
            1,
            &br#"{"count": 3}"#[..],
            ("unverified", "exit: the pushed branch needs review"),
        ),
    ] {
        let given = g.runner().take().await;
        assert_eq!(given.task, g.tasks[1]);
        g.runner().upload(&given, "notes.md", b"fixed").await;
        g.runner().upload(&given, "outputs.json", outputs).await;
        let end = json!({"cause": "exit", "exit_code": 0, "result": REVIEWED, "head": head});
        assert_eq!(g.runner().end(&given, end).await, StatusCode::NO_CONTENT);
        until("the code run is not judged", async || {
            runs(&g.s, given.task).await[attempt].state != "checking"
        })
        .await;
        let run = &runs(&g.s, given.task).await[attempt];
        assert_eq!((run.state.as_str(), run.cause.as_str()), judged);
    }
}
