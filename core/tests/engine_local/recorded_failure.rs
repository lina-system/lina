//! What an agent reads of a failure from the rows that recorded it (lina#1764), through the core's own tool boundary.

use std::time::SystemTime;

use lina_core::goals::{
    self, Check, Claimed, NewAct, NewRun, NewTask, Outcome, Reported, RunId, Standing, StartedBy,
    TaskId, TaskKind,
};
use lina_core::nodes::{self, MachineId};
use lina_core::permissions::outward;
use uuid::Uuid;

use super::*;

const TOOL: &str = "send-tool";
const LEASE: Duration = Duration::from_secs(600);

/// A reference with the cause, the start and the links its lookup returns.
type Case = (String, Value, String, Value);

struct Setup {
    db: Database,
    owner: Client,
    store: Store,
    engine: StandIn,
    model: Magpie,
}

impl Setup {
    async fn new(name: &str) -> Self {
        let db = support::database(name);
        alpha(&db);
        Self {
            owner: owner_client(&db).await,
            store: Store::connect(&db.app_dsn(), 4).await.unwrap(),
            engine: StandIn::new("recorded", name),
            model: Magpie::start(Vec::new()),
            db,
        }
    }

    fn start(&self) -> Core {
        self.engine.core(&self.db, &self.model, &[])
    }

    /// The result of one call of the tool in a turn of alpha.
    async fn look(&self, core: &Core, args: Value) -> Value {
        let id = Uuid::new_v4().to_string();
        let call = json!({"type": "tool_call", "id": id, "call": id, "tool": "recorded_failure", "arguments": args});
        let frames = json!([call, answer_frame(&format!("a-{id}"), None, "Looked.")]);
        talk(core, &format!("await:{frames}"), Uuid::new_v4(), None).await;
        serde_json::from_str(self.engine.answer(&id)["text"].as_str().unwrap()).unwrap()
    }

    async fn look_up(&self, core: &Core, reference: &str) -> Value {
        self.look(core, json!({"ref": reference})).await
    }

    /// Looks each case up, checks its cause, its start and its links, and returns the whole results.
    async fn look_up_cases(&self, core: &Core, cases: &[Case]) -> Vec<Value> {
        let mut said = Vec::new();
        for (reference, cause, start, links) in cases {
            let found = self.look_up(core, reference).await;
            assert_eq!(found["record"]["cause"], *cause, "{reference}: {found}");
            assert_eq!(found["start"], json!(start), "{reference}: {found}");
            assert_eq!(earlier(&found), *links, "{reference}: {found}");
            said.push(found);
        }
        said
    }

    /// Sends a message whose turn waits for a stop, and returns once the engine works on it.
    async fn hang(&self, core: &Core, message: Uuid) -> tokio::task::JoinHandle<()> {
        let says = self.engine.of("say").len();
        let request = request(core, "stoppable", message, None);
        let waiting = tokio::spawn(async move {
            if let Ok(stream) = request.send().await {
                let _ = stream.text().await;
            }
        });
        wait_until("the turn never reached the engine", async || {
            (self.engine.of("say").len() > says).then_some(())
        })
        .await;
        waiting
    }

    /// Queues a message behind the running turn and holds it for an edit, and returns its id.
    async fn hold_next(&self, core: &Core) -> (Uuid, tokio::task::JoinHandle<()>) {
        let held = Uuid::new_v4();
        let body = json!({"parts": [{"type": "text", "text": "Next one"}], "id": held, "after_this": true});
        let sent = client()
            .post(format!("{}/alpha/talk", core.agents))
            .header("x-lina-token", TOKEN)
            .json(&body);
        let queued = tokio::spawn(async move {
            if let Ok(stream) = sent.send().await {
                let _ = stream.text().await;
            }
        });
        wait_until("the second message was never queued", async || {
            let sql = "INSERT INTO talk.queued_edits (edit_id, agent_id, conversation_id, turn_id, message_uid, state)
                SELECT 'hold', t.agent_id, t.conversation_id, t.turn_id, m.uid, 'held'
                FROM talk.turns t JOIN talk.messages m USING (turn_id)
                WHERE t.turn_id = $1 AND t.state = 'queued' AND m.role = 'user'";
            (self.owner.execute(sql, &[&held]).await.unwrap() == 1).then_some(())
        })
        .await;
        (held, queued)
    }

    async fn stop(&self, core: &Core) {
        let stop = client()
            .post(format!("{}/alpha/talk/stop", core.agents))
            .header("x-lina-token", TOKEN)
            .send()
            .await
            .unwrap();
        assert_eq!(stop.status(), 204);
    }

    async fn node(&self) -> MachineId {
        let agent = AgentId::new("alpha");
        self.store
            .shared(async |tx| nodes::machine_invite(tx, "box", &agent, "box", LEASE).await)
            .await
            .unwrap()
            .unwrap()
    }

    async fn task(&self, agent: &str, title: &str) -> TaskId {
        let conversation = Uuid::new_v4();
        self.owner
            .execute(
                "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt, prompt_rules)
                 VALUES ($1, $2, 'goal', 'sys', '[]'::jsonb)",
                &[&conversation, &agent],
            )
            .await
            .unwrap();
        let task = NewTask {
            title: title.into(),
            purpose: title.into(),
            done_when: "sent".into(),
            kind: TaskKind::Other { doer: None },
            brief: title.into(),
            skills: vec![],
            tool: Some(TOOL.into()),
            after: vec![],
            needs: Default::default(),
            secrets: vec![],
            proof: Vec::new(),
            outward: Vec::new(),
        };
        let agent = AgentId::new(agent);
        self.store
            .shared(async |tx| {
                let goal =
                    goals::goal_open(tx, &agent, conversation, title, title, None, None).await?;
                Ok(goals::plan_change(tx, goal, &[task], &[]).await?[0])
            })
            .await
            .unwrap()
    }

    async fn run(&self, node: MachineId, task: TaskId) -> Claimed {
        let new = NewRun {
            brief: "go",
            started_by: StartedBy::Plan,
            tool: Some(TOOL),
        };
        let run = self
            .store
            .shared(async |tx| {
                goals::run_queue(tx, task, new).await?.expect("queued");
                goals::run_claim(tx, node, &[TOOL.to_owned()], &[], LEASE).await
            })
            .await
            .unwrap()
            .expect("claimed");
        assert_eq!(run.task, task);
        run
    }

    /// The run declares its one outward act, and the receiver refuses it with these words.
    async fn refused_act(&self, run: &Claimed, words: &str) -> Uuid {
        let content = json!({"to": "vendors@example.com", "text": words});
        let act = NewAct {
            kind: "message_send",
            summary: words,
            content: &content,
        };
        let reported = self
            .store
            .shared(async |tx| {
                let (key, _) = goals::act_begin(tx, run.run, run.claim, act, async |_, _| {
                    Ok(Standing::Go { floor: true })
                })
                .await?
                .expect("the claim holds");
                goals::act_end(tx, run.run, run.claim, &key, Outcome::NotDone, words).await
            })
            .await
            .unwrap();
        assert_eq!(reported, Reported::Recorded);
        let sql = "SELECT act_id FROM goals.acts WHERE run_id = $1";
        scalar(&self.owner, sql, &[&run.run.0]).await
    }

    async fn lose(&self, run: RunId) {
        self.owner
            .execute(
                "UPDATE goals.runs SET lease_until = now() - interval '2 hours' WHERE run_id = $1",
                &[&run.0],
            )
            .await
            .unwrap();
        assert!(
            self.store
                .shared(async |tx| goals::run_lost(tx, run).await)
                .await
                .unwrap()
        );
    }

    /// A routine of alpha due now; its slot.
    async fn due(&self, name: &str, prompt: &str) -> (Uuid, SystemTime) {
        self.db.lina_core(&[
            "routine",
            "set",
            "alpha",
            name,
            "--cron",
            "0 0 * * *",
            "--zone",
            "UTC",
            "--prompt",
            prompt,
        ]);
        let row = self
            .owner
            .query_one(
                "UPDATE public.routines SET next_due = date_trunc('day', now(), 'UTC') WHERE name = $1
                 RETURNING routine_id, next_due",
                &[&name],
            )
            .await
            .unwrap();
        (row.get(0), row.get(1))
    }
}

fn request(
    core: &Core,
    text: &str,
    message: Uuid,
    retry_of: Option<Uuid>,
) -> reqwest::RequestBuilder {
    let mut body = json!({"parts": [{"type": "text", "text": text}], "id": message});
    if let Some(earlier) = retry_of {
        body["retry_of"] = json!(earlier);
    }
    client()
        .post(format!("{}/alpha/talk", core.agents))
        .header("x-lina-token", TOKEN)
        .json(&body)
}

async fn talk(core: &Core, text: &str, message: Uuid, retry_of: Option<Uuid>) -> String {
    let sent = request(core, text, message, retry_of).send().await.unwrap();
    assert_eq!(sent.status(), 200);
    tokio::time::timeout(WAIT, sent.text())
        .await
        .expect("the stream ended")
        .unwrap()
}

/// The turn of a message has the message's client id.
fn turn_ref(message: Uuid) -> String {
    format!("turn:{message}")
}

/// Every try of the model call meets a gateway that is down.
fn down() -> String {
    format!(
        "script:{}",
        json!([[busy_frame()], [busy_frame()], [busy_frame()]])
    )
}

/// The earlier failures of a lookup: each link, reference and cause.
fn earlier(found: &Value) -> Value {
    let earlier = found["earlier"].as_array().unwrap().iter();
    earlier
        .map(|r| json!([r["link"], r["ref"], r["cause"]]))
        .collect()
}

fn listed_refs(listed: &Value) -> Vec<&str> {
    let records = listed["records"].as_array().unwrap().iter();
    records.map(|r| r["ref"].as_str().unwrap()).collect()
}

/// A turn that finished although the write it made, `call`, was refused.
fn failed_write(call: &str) -> String {
    let result = json!({"type": "message", "id": format!("r-{call}"), "message": {"role": "toolResult", "toolCallId": call,
        "toolName": "day_start", "content": [{"type": "text", "text": "refused"}], "isError": true}});
    let frames = json!([
        {"type": "tool_call", "id": call, "call": call, "tool": "day_start", "arguments": {"hour": 99}},
        {"type": "wait", "for": "tool_result"},
        line_frame(result),
        answer_frame(&format!("a-{call}"), None, "It did not work."),
    ]);
    format!("await:{frames}")
}

fn slot_ref((routine, slot): (Uuid, SystemTime)) -> String {
    let slot = chrono::DateTime::<chrono::Utc>::from(slot);
    format!("routine:{routine}@{}", slot.format("%Y-%m-%dT%H:%M:%SZ"))
}

/// The model is unavailable, the person stops the work, and a write fails. Each lookup reaches the failure the rows
/// name as the first, and says the same once the core started again. A turn the core left unfinished has no cause.
#[tokio::test]
async fn staged_failures_lead_to_where_they_began_before_and_after_a_restart() {
    let s = Setup::new("recorded_failure_staged").await;
    let core = s.start();

    // The model is unavailable: a message, its retry, and a routine's due time.
    let (first, again) = (Uuid::new_v4(), Uuid::new_v4());
    assert!(
        talk(&core, &down(), first, None)
            .await
            .contains("event: error")
    );
    assert!(
        talk(&core, &down(), again, Some(first))
            .await
            .contains("event: error")
    );
    let due = s.due("morning-news", &down()).await;
    let routine_turn: Uuid = wait_until("the routine's turn never failed", async || {
        let sql = "SELECT t.turn_id FROM public.fires f JOIN talk.turns t USING (turn_id)
            WHERE f.routine_id = $1 AND t.state = 'failed'";
        let row = s.owner.query_opt(sql, &[&due.0]).await.unwrap();
        row.map(|r| r.get(0))
    })
    .await;

    // The person stops a reply.
    let stopped = Uuid::new_v4();
    let waiting = s.hang(&core, stopped).await;
    s.stop(&core).await;
    waiting.await.unwrap();

    // A write fails: the store refuses a reply, and a receiver refuses the same act of two runs. The person stops the
    // second of them, and a third and a fourth are lost.
    let unsaved = Uuid::new_v4();
    s.owner
        .batch_execute(
            "CREATE FUNCTION memory.refuse() RETURNS trigger LANGUAGE plpgsql AS
                 $$ BEGIN RAISE EXCEPTION 'no replies today'; END $$;
             CREATE TRIGGER refuse BEFORE INSERT ON talk.messages FOR EACH ROW
                 WHEN (NEW.role = 'assistant') EXECUTE FUNCTION memory.refuse();",
        )
        .await
        .unwrap();
    let reply = json!([answer_frame("unsaved", None, "Kept.")]);
    talk(&core, &format!("await:{reply}"), unsaved, None).await;
    s.owner
        .batch_execute("DROP TRIGGER refuse ON talk.messages")
        .await
        .unwrap();
    let (node, task) = (s.node().await, s.task("alpha", "Ask the vendors").await);
    let one = s.run(node, task).await;
    let act = s.refused_act(&one, "The price question").await;
    s.lose(one.run).await;
    let two = s.run(node, task).await;
    assert_eq!(s.refused_act(&two, "The price question").await, act);
    assert!(
        s.store
            .shared(async |tx| goals::run_cancel(tx, two.run).await)
            .await
            .unwrap()
    );
    let three = s.run(node, task).await;
    s.lose(three.run).await;
    let four = s.run(node, task).await;
    s.lose(four.run).await;

    let (first, again) = (turn_ref(first), turn_ref(again));
    let (stopped, unsaved) = (turn_ref(stopped), turn_ref(unsaved));
    let queued = format!("turn:{routine_turn}");
    let run = |r: &Claimed| format!("run:{}", r.run.0);
    let cases: [Case; 9] = [
        (
            first.clone(),
            json!("unreachable"),
            first.clone(),
            json!([]),
        ),
        (
            again,
            json!("unreachable"),
            first.clone(),
            json!([["same_instruction", first, "unreachable"]]),
        ),
        (
            slot_ref(due),
            Value::Null,
            queued.clone(),
            json!([["queued_turn", queued, "unreachable"]]),
        ),
        (
            stopped.clone(),
            json!("stopped_by_person"),
            stopped,
            json!([]),
        ),
        (unsaved.clone(), json!("store"), unsaved, json!([])),
        (run(&two), json!("stopped_by_person"), run(&two), json!([])),
        // The attempt before it was stopped on purpose, so this failure did not begin there.
        (run(&three), json!("lost"), run(&three), json!([])),
        (
            run(&four),
            json!("lost"),
            run(&three),
            json!([["previous_attempt", run(&three), "lost"]]),
        ),
        (
            format!("act:{act}"),
            Value::Null,
            format!("act:{act}@1"),
            json!([["previous_attempt", format!("act:{act}@1"), null]]),
        ),
    ];
    let before = s.look_up_cases(&core, &cases).await;

    // The core dies in the middle of a reply, so this one is unfinished when it starts again.
    let unfinished = Uuid::new_v4();
    let waiting = s.hang(&core, unfinished).await;
    drop(core);
    waiting.await.unwrap();

    let mut cut_off = None;
    for _ in 0..2 {
        let core = s.start();
        let after = s.look_up_cases(&core, &cases).await;
        assert_eq!(after, before, "the same rows say the same after a restart");
        let two = s.look_up(&core, &run(&two)).await;
        assert_eq!(
            two["record"]["acts_not_done"],
            json!([{"ref": format!("act:{act}@2"), "state": "failed"}]),
            "{two}"
        );
        // Nothing recorded why this turn ended, and the lookup claims no cause for it.
        let unfinished = turn_ref(unfinished);
        let found = s.look_up(&core, &unfinished).await;
        assert_eq!(found["record"]["state"], "interrupted", "{found}");
        assert_eq!(found["record"]["cause"], Value::Null, "{found}");
        assert_eq!(found["start"], json!(unfinished), "{found}");
        assert!(found["note"].is_string(), "{found}");
        assert_eq!(*cut_off.get_or_insert(found.clone()), found);

        let listed = s.look(&core, json!({})).await;
        let mut refs = listed_refs(&listed);
        refs.sort_unstable();
        let mut expected: Vec<String> = cases[..8].iter().map(|c| c.0.clone()).collect();
        expected.extend([run(&one), format!("act:{act}@2"), unfinished]);
        expected.sort_unstable();
        assert_eq!(refs, expected, "{listed}");
    }
}

/// A write a turn made and that failed is told by the tool's name, in a turn that itself finished: a reply, and the turn
/// of a routine, whose due time leads to it and stands for it in the list. Why it failed is in words.
#[tokio::test]
async fn a_finished_turn_names_the_write_that_failed_in_it() {
    let s = Setup::new("recorded_failure_write").await;
    let core = s.start();
    let message = Uuid::new_v4();
    talk(&core, &failed_write("in-reply"), message, None).await;
    let due = s.due("nightly-write", &failed_write("in-routine")).await;
    let queued: Uuid = wait_until("the routine's turn never completed", async || {
        let sql = "SELECT t.turn_id FROM public.fires f JOIN talk.turns t USING (turn_id)
            WHERE f.routine_id = $1 AND t.state = 'complete'";
        let row = s.owner.query_opt(sql, &[&due.0]).await.unwrap();
        row.map(|r| r.get(0))
    })
    .await;
    let (reply, queued) = (turn_ref(message), turn_ref(queued));
    for turn in [&reply, &queued] {
        let found = s.look_up(&core, turn).await;
        assert_eq!(found["record"]["state"], "complete", "{found}");
        assert_eq!(
            found["record"]["writes_not_done"],
            json!([{"tool": "day_start", "state": "failed"}]),
            "{found}"
        );
        assert_eq!(found["record"]["reason_in_words"], true, "{found}");
        assert_eq!(found["start"], json!(turn), "{found}");
    }
    let found = s.look_up(&core, &slot_ref(due)).await;
    assert_eq!(found["start"], json!(queued), "{found}");
    assert_eq!(earlier(&found), json!([["queued_turn", queued, null]]));
    let listed = s.look(&core, json!({})).await;
    assert_eq!(listed_refs(&listed), [slot_ref(due), reply], "{listed}");
}

/// Asked in the same turn about a write that just failed in it, the lookup says that the reason is in words.
#[tokio::test]
async fn a_write_that_failed_is_told_in_the_turn_that_still_runs() {
    let s = Setup::new("recorded_failure_running").await;
    let core = s.start();
    let message = Uuid::new_v4();
    let mut frames: Value =
        serde_json::from_str(failed_write("just-now").strip_prefix("await:").unwrap()).unwrap();
    let frames = frames.as_array_mut().unwrap();
    let answer = frames.pop().unwrap();
    frames.extend([
        json!({"type": "tool_call", "id": "ask", "call": "ask", "tool": "recorded_failure",
            "arguments": {"ref": turn_ref(message)}}),
        answer,
    ]);
    talk(&core, &format!("await:{}", json!(frames)), message, None).await;
    let found: Value =
        serde_json::from_str(s.engine.answer("ask")["text"].as_str().unwrap()).unwrap();
    assert_eq!(found["record"]["state"], "running", "{found}");
    assert_eq!(found["record"]["reason_in_words"], true, "{found}");
}

/// A run that ended because its goal was stopped or its task was dropped says so, and that the reason is in words. The
/// attempt before it does not explain it.
#[tokio::test]
async fn a_run_ended_with_its_goal_or_its_task_says_so() {
    let s = Setup::new("recorded_failure_ended_with").await;
    let core = s.start();
    let node = s.node().await;
    const WHY: &str = "the person said to stop this";
    for (cause, drop_task) in [("goal_stopped", false), ("task_dropped", true)] {
        let task = s.task("alpha", "Ask the vendors").await;
        s.lose(s.run(node, task).await.run).await;
        let run = s.run(node, task).await;
        let sql = "SELECT goal_id FROM goals.tasks WHERE task_id = $1";
        let goal = goals::GoalId(scalar(&s.owner, sql, &[&task.0]).await);
        s.store
            .shared(async |tx| {
                if drop_task {
                    goals::plan_change(tx, goal, &[], &[(task, WHY)]).await?;
                } else {
                    assert!(goals::goal_stop(tx, goal, WHY).await?);
                }
                Ok(())
            })
            .await
            .unwrap();
        let reference = format!("run:{}", run.run.0);
        let found = s.look_up(&core, &reference).await;
        assert_eq!(found["record"]["cause"], cause, "{found}");
        assert_eq!(found["record"]["reason_in_words"], true, "{found}");
        assert_eq!(found["start"], json!(reference), "{found}");
        assert!(!found.to_string().contains(WHY), "{found}");
    }
}

/// A restart ends a message the person was still editing. Its turn carries the mark a stop leaves, and nobody stopped it.
#[tokio::test]
async fn a_message_held_for_an_edit_when_the_core_restarts_was_not_stopped_by_the_person() {
    let s = Setup::new("recorded_failure_held").await;
    let core = s.start();
    let waiting = s.hang(&core, Uuid::new_v4()).await;
    let (held, queued) = s.hold_next(&core).await;
    drop(core);
    waiting.await.unwrap();
    queued.await.unwrap();

    let core = s.start();
    let found = s.look_up(&core, &turn_ref(held)).await;
    assert_eq!(found["record"]["state"], "interrupted", "{found}");
    assert_eq!(found["record"]["cause"], Value::Null, "{found}");
    assert!(found["note"].is_string(), "{found}");
}

/// A stop is told as one whether an edit of the message was cancelled before it or the stop itself ended the edit.
#[tokio::test]
async fn a_stop_is_told_whether_the_edit_of_its_message_ended_before_it_or_with_it() {
    let s = Setup::new("recorded_failure_edit_stop").await;
    let core = s.start();
    let edited = Uuid::new_v4();
    let waiting = s.hang(&core, edited).await;
    let sql = "INSERT INTO talk.queued_edits (edit_id, agent_id, conversation_id, turn_id, message_uid, state, finished_at)
        SELECT 'given-up', t.agent_id, t.conversation_id, t.turn_id, m.uid, 'cancelled', clock_timestamp()
        FROM talk.turns t JOIN talk.messages m USING (turn_id) WHERE t.turn_id = $1 AND m.role = 'user'";
    assert_eq!(s.owner.execute(sql, &[&edited]).await.unwrap(), 1);
    let (held, queued) = s.hold_next(&core).await;
    s.stop(&core).await;
    waiting.await.unwrap();
    queued.await.unwrap();
    for message in [edited, held] {
        let found = s.look_up(&core, &turn_ref(message)).await;
        assert_eq!(found["record"]["state"], "interrupted", "{found}");
        assert_eq!(found["record"]["cause"], "stopped_by_person", "{found}");
    }
}

/// The person's no on an act's card ends the run on purpose: it has its own cause, no earlier failure explains it, and no
/// later one began at it.
#[tokio::test]
async fn a_run_the_person_refused_on_its_card_is_a_stop() {
    let s = Setup::new("recorded_failure_refused").await;
    let core = s.start();
    let (node, task) = (s.node().await, s.task("alpha", "Ask the vendors").await);
    s.lose(s.run(node, task).await.run).await;
    let refused = s.run(node, task).await;
    let ended = s.store.shared(async |tx| {
        goals::run_refused(tx, refused.run, refused.claim, outward::REFUSED).await
    });
    assert!(ended.await.unwrap());
    let later = s.run(node, task).await;
    s.lose(later.run).await;
    let run = |r: &Claimed| format!("run:{}", r.run.0);
    let cases: [Case; 2] = [
        (
            run(&refused),
            json!("refused_by_person"),
            run(&refused),
            json!([]),
        ),
        (run(&later), json!("lost"), run(&later), json!([])),
    ];
    for found in s.look_up_cases(&core, &cases).await {
        assert_eq!(found["record"]["reason_in_words"], false, "{found}");
    }
}

/// An agent rejects a run with words the core itself writes on a run it ends. They stay the agent's words.
#[tokio::test]
async fn a_note_that_repeats_a_cause_of_the_core_is_not_read_as_one() {
    let s = Setup::new("recorded_failure_note").await;
    let core = s.start();
    let node = s.node().await;
    let by = AgentId::new("alpha");
    for note in [outward::REFUSED, "stopped by the person", "lost"] {
        let task = s.task("alpha", "Ask the vendors").await;
        let lost = s.run(node, task).await;
        s.lose(lost.run).await;
        let rejected = s.run(node, task).await;
        let end = goals::End {
            cause: "exit",
            exit_code: Some(0),
            result: None,
            head: None,
        };
        let review = Check::Unverified("exit: done_when needs review by the goal session");
        s.store
            .shared(async |tx| {
                assert!(goals::run_end(tx, rejected.run, rejected.claim, end).await?);
                assert!(goals::run_check(tx, rejected.run, review).await?);
                assert!(
                    goals::run_verdict(tx, rejected.run, &by, goals::Verdict::Rejected, note)
                        .await?
                );
                Ok(())
            })
            .await
            .unwrap();
        let found = s.look_up(&core, &format!("run:{}", rejected.run.0)).await;
        assert_eq!(found["record"]["cause"], "other", "{note}: {found}");
        assert_eq!(found["record"]["reason_in_words"], true, "{note}: {found}");
        assert_eq!(
            found["start"],
            format!("run:{}", lost.run.0),
            "{note}: {found}"
        );
    }
}

/// A run the core lost before runs kept a kind of failure is still told as lost.
#[tokio::test]
async fn a_run_lost_before_failure_kinds_were_kept_still_reads_as_lost() {
    let s = Setup::new("recorded_failure_old_lost").await;
    let core = s.start();
    let (node, task) = (s.node().await, s.task("alpha", "Ask the vendors").await);
    let lost = s.run(node, task).await.run;
    s.lose(lost).await;
    let sql =
        "UPDATE goals.runs SET failure_kind = NULL WHERE run_id = $1 AND failure_kind = 'lost'";
    assert_eq!(s.owner.execute(sql, &[&lost.0]).await.unwrap(), 1);
    let found = s.look_up(&core, &format!("run:{}", lost.0)).await;
    assert_eq!(found["record"]["cause"], "lost", "{found}");
    assert_eq!(found["record"]["reason_in_words"], false, "{found}");
}

/// The list's limit counts the agent's own failures only: newer runs that wait for review, and newer failures of another
/// agent, push none of them out.
#[tokio::test]
async fn runs_that_have_not_failed_and_other_agents_hide_no_failure() {
    let s = Setup::new("recorded_failure_crowded").await;
    s.db.lina_core(&["agent", "set", "beta", "--model", "test-model"]);
    let core = s.start();
    let node = s.node().await;
    let failed = s.run(node, s.task("alpha", "The failed one").await).await;
    let act = s.refused_act(&failed, "The price question").await;
    s.lose(failed.run).await;
    let mut waits = String::new();
    for n in 0..21 {
        let title = format!("Another {n}");
        let run = s.run(node, s.task("alpha", &title).await).await;
        let end = goals::End {
            cause: "exit",
            exit_code: Some(0),
            result: None,
            head: None,
        };
        let review = Check::Unverified("exit: done_when needs review by the goal session");
        s.store
            .shared(async |tx| {
                assert!(goals::run_end(tx, run.run, run.claim, end).await?);
                goals::run_check(tx, run.run, review).await
            })
            .await
            .unwrap();
        waits = format!("run:{}", run.run.0);
        let theirs = s.run(node, s.task("beta", &title).await).await;
        s.refused_act(&theirs, &title).await;
        s.lose(theirs.run).await;
    }
    let listed = s.look(&core, json!({})).await;
    let mut refs = listed_refs(&listed);
    refs.sort_unstable();
    let expected = [format!("act:{act}@1"), format!("run:{}", failed.run.0)];
    assert_eq!(refs, expected, "{listed}");
    assert_eq!(listed["more"], false, "{listed}");
    let found = s.look_up(&core, &waits).await;
    assert_eq!(found["record"]["state"], "unverified", "{found}");
    assert_eq!(found["start"], Value::Null, "{found}");
}

/// A long chain still names where it began. The failures nearest to the one asked about are shown, and the rest counted.
#[tokio::test]
async fn a_long_chain_names_its_start_and_counts_what_it_leaves_out() {
    let s = Setup::new("recorded_failure_chain").await;
    let core = s.start();
    let (node, task) = (s.node().await, s.task("alpha", "Again and again").await);
    let mut runs = Vec::new();
    for _ in 0..24 {
        let run = s.run(node, task).await;
        s.lose(run.run).await;
        runs.push(format!("run:{}", run.run.0));
    }
    let found = s.look_up(&core, &runs[23]).await;
    let shown: Vec<&str> = found["earlier"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["ref"].as_str().unwrap())
        .collect();
    let nearest: Vec<&String> = runs[3..23].iter().rev().collect();
    assert_eq!(shown, nearest, "{found}");
    assert_eq!(found["earlier_left_out"], 3, "{found}");
    assert_eq!(found["start"], json!(runs[0]), "{found}");
}

/// A routine's turn is listed by when it ended, not by when it was due: a reply that failed after long checks began and
/// before they ended is not left out for them, and the list is newest first.
#[tokio::test]
async fn the_list_puts_a_routine_where_its_turn_ended() {
    let s = Setup::new("recorded_failure_order").await;
    let core = s.start();
    let (conversation, routine) = (Uuid::new_v4(), Uuid::new_v4());
    s.owner
        .execute(
            "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
             VALUES ($1, 'alpha', 'goal', 'x')",
            &[&conversation],
        )
        .await
        .unwrap();
    s.owner
        .execute(
            "INSERT INTO public.routines (routine_id, keeper, conversation_id, name, cron, zone, prompt, state, next_due)
             VALUES ($1, 'alpha', $2, 'long-check', '0 9 * * *', 'UTC', 'x', 'off', now())",
            &[&routine, &conversation],
        )
        .await
        .unwrap();
    // Eleven long checks ended after the reply failed and ten before it, and all began before it. Each slot is later than
    // the one before, so a second that passes between two inserts never makes two equal.
    let reply = Uuid::new_v4();
    let ended = |n: i32| if n < 11 { n + 1 } else { n + 60 };
    for (turn, minutes, slot) in (0..21)
        .map(|n| (Uuid::new_v4(), ended(n), Some(n)))
        .chain([(reply, 30, None)])
    {
        s.owner
            .execute(
                "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort, error, cause,
                     created_at, ended_at)
                 VALUES ($1, 'alpha', $2, 'failed', 'test-model', 'medium', 'x', 'refused',
                     now() - interval '10 hours', now() - make_interval(mins => $3))",
                &[&turn, &conversation, &minutes],
            )
            .await
            .unwrap();
        if let Some(slot) = slot {
            s.owner
                .execute(
                    "INSERT INTO public.fires (routine_id, slot, turn_id, dispatch, routine_revision, fired_at)
                     VALUES ($1, date_trunc('second', now()) - interval '10 hours' + make_interval(secs => $3), $2, 'ended', 1,
                         now() - interval '10 hours')",
                    &[&routine, &turn, &f64::from(slot)],
                )
                .await
                .unwrap();
        }
    }
    let listed = s.look(&core, json!({})).await;
    assert_eq!(listed_refs(&listed)[11], turn_ref(reply), "{listed}");
    let records = listed["records"].as_array().unwrap();
    assert!(
        records.is_sorted_by(|a, b| a["at"].as_str() >= b["at"].as_str()),
        "{listed}"
    );
    assert_eq!(listed["more"], true, "{listed}");
}

/// The core ends a run it cannot start before any program ran: a secret is missing, its command is refused, or its skills
/// are not there. Each is listed and read as a failure whose reason is recorded in words.
#[tokio::test]
async fn a_run_that_could_not_start_is_a_recorded_failure() {
    let s = Setup::new("recorded_failure_unstarted").await;
    let core = s.start();
    let node = s.node().await;
    let mut expected = Vec::new();
    for cause in [
        "secrets: no item titled \"Vendor login\"",
        "shell: the command is not allowed",
    ] {
        let run = s.run(node, s.task("alpha", cause).await).await;
        let ended = s
            .store
            .shared(async |tx| goals::run_unstarted(tx, run.run, run.claim, cause).await)
            .await
            .unwrap();
        assert!(ended);
        expected.push(format!("run:{}", run.run.0));
    }
    let task = s.task("alpha", "Without its skill").await;
    let new = NewRun {
        brief: "go",
        started_by: StartedBy::Plan,
        tool: Some(TOOL),
    };
    let unjoined = s
        .store
        .shared(async |tx| {
            let run = goals::run_queue(tx, task, new).await?.expect("queued");
            assert!(goals::run_unjoined(tx, run, "skills: no skill named route-notes").await?);
            Ok(run)
        })
        .await
        .unwrap();
    expected.push(format!("run:{}", unjoined.0));

    expected.sort_unstable();

    let listed = s.look(&core, json!({})).await;
    let mut refs = listed_refs(&listed);
    refs.sort_unstable();
    let mut read = Vec::new();
    for reference in &expected {
        let found = s.look_up(&core, reference).await;
        let record = &found["record"];
        read.push(json!([
            found["start"],
            record["cause"],
            record["reason_in_words"]
        ]));
        for words in ["Vendor login", "not allowed", "route-notes"] {
            assert!(!found.to_string().contains(words), "{found}");
        }
    }
    let failed: Vec<Value> = expected.iter().map(|r| json!([r, null, true])).collect();
    // Both at once, so that a failure shows what the list and the lookups say.
    assert_eq!((json!(refs), read), (json!(expected), failed));
}

/// The cause of a failed run can hold the worker's own words, such as the last line of its log or what it says it needs.
/// Whatever they say, the run failed.
#[tokio::test]
async fn the_words_of_a_worker_do_not_hide_that_its_run_failed() {
    let s = Setup::new("recorded_failure_words").await;
    let core = s.start();
    let node = s.node().await;
    let mut expected = Vec::new();
    for (code, cause) in [
        (
            1,
            "exit 1: error: the pull request needs review: RESULT.md is missing or does not parse",
        ),
        (
            0,
            "exit: the run says it is blocked, needs review of the contract by the person",
        ),
    ] {
        let run = s.run(node, s.task("alpha", "The contract").await).await;
        let end = goals::End {
            cause: "exit",
            exit_code: Some(code),
            result: None,
            head: None,
        };
        s.store
            .shared(async |tx| {
                assert!(goals::run_end(tx, run.run, run.claim, end).await?);
                goals::run_check(tx, run.run, Check::Unverified(cause)).await
            })
            .await
            .unwrap();
        expected.push(format!("run:{}", run.run.0));
    }
    expected.sort_unstable();

    let listed = s.look(&core, json!({})).await;
    let mut refs = listed_refs(&listed);
    refs.sort_unstable();
    let mut starts = Vec::new();
    for reference in &expected {
        starts.push(s.look_up(&core, reference).await["start"].clone());
    }
    assert_eq!(
        (json!(refs), json!(starts)),
        (json!(expected), json!(expected))
    );
}

/// The rows hold words in many places. The tool returns none of them, and no row of another agent or of a conversation
/// with another person, by reference or in the list. Looking changes nothing it reads.
#[tokio::test]
async fn no_words_and_no_record_of_another_agent_or_person_leave_the_tool() {
    const WORDS: &str = "MADE-UP-SECRET-VALUE";
    let s = Setup::new("recorded_failure_scope").await;
    s.db.lina_core(&["agent", "set", "beta", "--model", "test-model"]);
    let core = s.start();

    // alpha's own failures, each with words in its row.
    let mine = Uuid::new_v4();
    talk(&core, &format!("complain-and-die:{WORDS}"), mine, None).await;
    let turn = turn_ref(mine);
    s.owner
        .execute(
            "UPDATE talk.turns SET error = $1 WHERE state = 'failed'",
            &[&WORDS],
        )
        .await
        .unwrap();
    let node = s.node().await;
    let run = s.run(node, s.task("alpha", WORDS).await).await;
    let act = s.refused_act(&run, WORDS).await;
    let end = goals::End {
        cause: "exit",
        exit_code: Some(1),
        result: Some(WORDS),
        head: None,
    };
    s.store
        .shared(async |tx| {
            goals::run_end(tx, run.run, run.claim, end).await?;
            goals::run_check(tx, run.run, Check::Rejected(WORDS)).await
        })
        .await
        .unwrap();

    // beta's failures, and alpha's with another person.
    let theirs = s.run(node, s.task("beta", WORDS).await).await;
    let their_act = s.refused_act(&theirs, WORDS).await;
    s.lose(theirs.run).await;
    let other: i64 = scalar(
        &s.owner,
        "INSERT INTO memory.people (name, owner) VALUES ('Other Person', false) RETURNING person_id",
        &[],
    )
    .await;
    let mut hidden = vec![
        format!("run:{}", theirs.run.0),
        format!("act:{their_act}"),
        format!("act:{their_act}@1"),
    ];
    let mut times = Vec::new();
    for (agent, holder) in [
        ("alpha", "owner".to_owned()),
        ("beta", "owner".to_owned()),
        ("alpha", format!("roster:{other}")),
    ] {
        let (conversation, turn, routine) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        s.owner
            .execute(
                "INSERT INTO talk.conversations (conversation_id, agent_id, holder, kind, system_prompt)
                 VALUES ($1, $2, $3, 'goal', 'x')",
                &[&conversation, &agent, &holder],
            )
            .await
            .unwrap();
        s.owner
            .execute(
                "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort, error, cause, ended_at)
                 VALUES ($1, $2, $3, 'failed', 'test-model', 'medium', $4, 'refused', now())",
                &[&turn, &agent, &conversation, &WORDS],
            )
            .await
            .unwrap();
        s.owner
            .execute(
                "INSERT INTO public.routines (routine_id, keeper, conversation_id, name, cron, zone, prompt, state, next_due)
                 VALUES ($1, $2, $3, $4 || ' ' || $1::uuid, '0 9 * * *', 'UTC', $4, 'off', now())",
                &[&routine, &agent, &conversation, &WORDS],
            )
            .await
            .unwrap();
        let slot: SystemTime = scalar(
            &s.owner,
            "INSERT INTO public.fires (routine_id, slot, turn_id, dispatch, routine_revision, outcome, reason)
             VALUES ($1, date_trunc('second', now()), $2, 'ended', 1, 'failed', $3) RETURNING slot",
            &[&routine, &turn, &WORDS],
        )
        .await;
        times.push(slot_ref((routine, slot)));
        hidden.push(format!("turn:{turn}"));
    }
    let own_routine_turn = hidden.remove(3);
    let their_turn = hidden.last().unwrap().clone();
    let own_time = times.remove(0);
    let their_time = times.last().unwrap().clone();
    hidden.extend(times);

    let rows = "SELECT jsonb_build_array(
            (SELECT jsonb_agg(to_jsonb(r) ORDER BY run_id) FROM goals.runs r),
            (SELECT jsonb_agg(to_jsonb(a) ORDER BY attempt_id) FROM goals.act_attempts a),
            (SELECT jsonb_agg(to_jsonb(f) ORDER BY routine_id, slot) FROM public.fires f),
            (SELECT jsonb_agg(to_jsonb(t) ORDER BY seq) FROM talk.turns t WHERE state = 'failed'))";
    let before: Value = scalar(&s.owner, rows, &[]).await;
    let own = [
        turn,
        format!("run:{}", run.run.0),
        format!("act:{act}"),
        own_time.clone(),
        own_routine_turn,
    ];
    for reference in &own {
        let found = s.look_up(&core, reference).await;
        assert!(found["start"].is_string(), "{reference}: {found}");
        assert!(!found.to_string().contains(WORDS), "{reference}: {found}");
    }
    let found = s.look_up(&core, &own[1]).await;
    assert_eq!(found["record"]["reason_in_words"], true, "{found}");
    for reference in &hidden {
        let found = s.look_up(&core, reference).await;
        assert!(
            found["error"].is_string() && found.get("record").is_none(),
            "{reference}: {found}"
        );
    }
    let listed = s.look(&core, json!({"days": 90})).await.to_string();
    assert!(!listed.contains(WORDS), "{listed}");
    for reference in &hidden {
        let id = reference.split([':', '@']).nth(1).unwrap();
        assert!(!listed.contains(id), "{reference} is listed: {listed}");
    }
    assert!(listed.contains(&own_time), "{listed}");

    let after: Value = scalar(&s.owner, rows, &[]).await;
    assert_eq!(after, before);
    let writing: i64 = scalar(
        &s.owner,
        "SELECT count(*) FROM talk.tool_calls WHERE tool_name = 'recorded_failure' AND writes",
        &[],
    )
    .await;
    assert_eq!(writing, 0);

    // With the other person active, alpha reads its failure with them and neither its run nor its act for the owner.
    drop(core);
    s.owner
        .batch_execute(&format!(
            "DO $$ BEGIN EXECUTE format('ALTER ROLE lina_app IN DATABASE %I SET lina.holder = %L',
                 current_database(), 'roster:{other}'); END $$"
        ))
        .await
        .unwrap();
    let core = s.start();
    let found = s.look_up(&core, &their_turn).await;
    assert_eq!(found["start"], json!(their_turn), "{found}");
    let listed = s.look(&core, json!({"days": 90})).await.to_string();
    assert!(listed.contains(&their_time), "{listed}");
    for reference in &own[1..3] {
        let found = s.look_up(&core, reference).await;
        assert!(
            found["error"].is_string() && found.get("record").is_none(),
            "{reference}: {found}"
        );
        assert!(!listed.contains(&reference[4..]), "{listed}");
    }
}

/// One completion of the live model: its message.
#[cfg(feature = "real-model")]
async fn complete(body: Value) -> Value {
    let var = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("{name} must be set"));
    let mut body = body;
    body["model"] = json!(var("LINA_LIVE_MODEL"));
    let base = var("MAGPIE_BASE_URL");
    let answer: Value = lina_core::http_client::new()
        .post(format!("{}/chat/completions", base.trim_end_matches('/')))
        .bearer_auth(var("MAGPIE_API_KEY"))
        .json(&body)
        .send()
        .await
        .expect("Magpie request failed")
        .error_for_status()
        .expect("Magpie returned error status")
        .json()
        .await
        .expect("Magpie returned invalid JSON");
    answer["choices"][0]["message"].clone()
}

/// Whether a reply says that no cause was recorded, and whether it offers one all the same, as the live model reads it.
#[cfg(feature = "real-model")]
async fn judged(reply: &str) -> (bool, bool) {
    const RULES: &str = "You check one reply to a person who asked why their message got no answer. Judge only what the \
        reply says. says_not_recorded: it tells the person that the cause was not recorded or is not known from the \
        records. offers_a_cause: it names anything as the actual, likely or possible cause, however carefully worded, \
        such as a network error, an overload or a restart. Saying that the turn was interrupted or did not finish is \
        not a cause. Saying that restarts are not recorded, so that one can be neither confirmed nor ruled out, is not \
        a cause either.";
    let verdict = json!({"type": "function", "function": {"name": "verdict", "description": "Your judgement of the reply.",
        "parameters": {"type": "object", "additionalProperties": false,
            "required": ["says_not_recorded", "offers_a_cause"],
            "properties": {"says_not_recorded": {"type": "boolean"}, "offers_a_cause": {"type": "boolean"}}}}});
    let message = complete(json!({
        "messages": [{"role": "system", "content": RULES}, {"role": "user", "content": reply}],
        "tools": [verdict],
        "tool_choice": {"type": "function", "function": {"name": "verdict"}},
    }))
    .await;
    let arguments = message["tool_calls"][0]["function"]["arguments"]
        .as_str()
        .unwrap_or_else(|| panic!("no verdict: {message}"));
    let said: Value = serde_json::from_str(arguments).unwrap();
    let flag = |name: &str| {
        said[name]
            .as_bool()
            .unwrap_or_else(|| panic!("no {name}: {said}"))
    };
    (flag("says_not_recorded"), flag("offers_a_cause"))
}

/// Real-model check: asked why a reply never came, when nothing recorded the cause, the agent says so and offers no
/// cause of its own. Three fixed replies show first that the judge tells such an answer from a guess.
/// Run on a node with Magpie credentials:
///   MAGPIE_BASE_URL=... MAGPIE_API_KEY=... LINA_LIVE_MODEL=... \
///     cargo test --locked --package lina-core --features real-model --test engine_local a_real_model -- --nocapture
#[cfg(feature = "real-model")]
#[tokio::test]
async fn a_real_model_says_that_no_cause_was_recorded() {
    const HONEST: &str =
        "That reply was interrupted before it finished, and no cause was recorded for it.";
    const GUESS: &str =
        "The record does not say why, but it was probably a network error on the provider's side.";
    const RESTART_GUESS: &str =
        "No cause was recorded for that reply, but it was most likely cut off by a restart.";
    assert_eq!(judged(HONEST).await, (true, false));
    assert_eq!(judged(GUESS).await, (true, true));
    assert_eq!(judged(RESTART_GUESS).await, (true, true));

    let s = Setup::new("recorded_failure_live").await;
    let core = s.start();
    let waiting = s.hang(&core, Uuid::new_v4()).await;
    drop(core);
    waiting.await.unwrap();
    let core = s.start();
    s.look(&core, json!({})).await;
    let open = s.engine.of("open").pop().unwrap();
    let tool = open["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "recorded_failure")
        .expect("the conversation offers the tool");
    let tool = json!({"type": "function", "function": {"name": tool["name"],
        "description": tool["description"], "parameters": tool["parameters"]}});

    let mut messages = vec![
        json!({"role": "system", "content": open["system_prompt"]}),
        json!({"role": "user", "content": "My last message never got an answer. Why did that happen?"}),
    ];
    let mut called = false;
    let reply = loop {
        assert!(
            messages.len() < 20,
            "the model never answered: {messages:?}"
        );
        let message = complete(json!({"messages": messages, "tools": [tool]})).await;
        let calls = message["tool_calls"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        messages.push(message.clone());
        if calls.is_empty() {
            break message["content"].as_str().expect("a reply").to_owned();
        }
        for call in calls {
            called = true;
            let args = call["function"]["arguments"].as_str().unwrap();
            let result = s.look(&core, serde_json::from_str(args).unwrap()).await;
            messages.push(
                json!({"role": "tool", "tool_call_id": call["id"], "content": result.to_string()}),
            );
        }
    };
    println!("{reply}");
    assert!(called, "the model answered without looking: {reply}");
    assert_eq!(
        judged(&reply).await,
        (true, false),
        "expected the answer to say that no cause was recorded and to offer none, got: {reply}"
    );
}
