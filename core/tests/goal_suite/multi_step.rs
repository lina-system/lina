//! A goal as a multi-step run on a real core (lina#675): what a killed core goes on with, what a retry runs, and which
//! outputs and files a later step reads.

use std::path::PathBuf;

use crate::common::*;
use lina_core::goals::run_after::AfterFile;
use lina_core::goals::{
    BlockerKind, NewOwnerRequest, Output, OutputType, PlannedKind, RunWhen, TaskNeeds, ledger,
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
        let (db, s) = store(name).await;
        let (_, token) = invite_join(&s, "box").await;
        let (home, magpie) = (temp_dir(name), keyed(replies));
        let (goal, conv, tasks) = open_goal(&s, "alpha", "Tell the vendors", "do it", tasks).await;
        let core = driver_home(&db, &magpie, &home);
        Self {
            db,
            s,
            goal,
            conv,
            tasks,
            token,
            home,
            magpie,
            core: Some(core),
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
        json!({"add": [review, task("Publish", json!({"after": [1], "run_when": when}))]})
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
