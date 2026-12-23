//! What an agent reads of a failure from the rows that recorded it (lina#1764), through the core's own tool boundary.

use std::time::SystemTime;

use lina_core::goals::{
    self, Check, Claimed, NewAct, NewRun, NewTask, Outcome, Reported, RunId, Standing, StartedBy,
    TaskId, TaskKind,
};
use lina_core::nodes::{self, MachineId};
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
                "UPDATE public.routines SET next_due = date_trunc('day', now()) WHERE name = $1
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
    let stop = client()
        .post(format!("{}/alpha/talk/stop", core.agents))
        .header("x-lina-token", TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(stop.status(), 204);
    waiting.await.unwrap();

    // A write fails: the store refuses a reply, and a receiver refuses the same act of two runs. The person stops the
    // second of them, and a third is lost.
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

    let (first, again) = (turn_ref(first), turn_ref(again));
    let (stopped, unsaved) = (turn_ref(stopped), turn_ref(unsaved));
    let queued = format!("turn:{routine_turn}");
    let run = |r: &Claimed| format!("run:{}", r.run.0);
    let cases: [Case; 8] = [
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
        (
            run(&three),
            json!("lost"),
            run(&two),
            json!([["previous_attempt", run(&two), "stopped_by_person"]]),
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
        let mut refs: Vec<&str> = listed["records"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["ref"].as_str().unwrap())
            .collect();
        refs.sort_unstable();
        let mut expected: Vec<String> = cases[..7].iter().map(|c| c.0.clone()).collect();
        expected.extend([run(&one), format!("act:{act}@2"), unfinished]);
        expected.sort_unstable();
        assert_eq!(refs, expected, "{listed}");
    }
}

/// A write a turn made and that failed is told by the tool's name, in a turn that itself finished.
#[tokio::test]
async fn a_finished_turn_names_the_write_that_failed_in_it() {
    let s = Setup::new("recorded_failure_write").await;
    let core = s.start();
    let message = Uuid::new_v4();
    let result = json!({"type": "message", "id": "r1", "message": {"role": "toolResult", "toolCallId": "w1",
        "toolName": "day_start", "content": [{"type": "text", "text": "refused"}], "isError": true}});
    let frames = json!([
        {"type": "tool_call", "id": "w1", "call": "w1", "tool": "day_start", "arguments": {"hour": 99}},
        {"type": "wait", "for": "tool_result"},
        line_frame(result),
        answer_frame("a1", None, "It did not work."),
    ]);
    talk(&core, &format!("await:{frames}"), message, None).await;
    let turn = turn_ref(message);
    let found = s.look_up(&core, &turn).await;
    assert_eq!(found["record"]["state"], "complete", "{found}");
    assert_eq!(
        found["record"]["writes_not_done"],
        json!([{"tool": "day_start", "state": "failed"}]),
        "{found}"
    );
    assert_eq!(found["start"], json!(turn), "{found}");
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
                 VALUES ($1, $2, $3, 'watch ' || $1::uuid, '0 9 * * *', 'UTC', $4, 'off', now())",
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
    let own_time = times.remove(0);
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
}

/// Real-model check: asked why a reply never came, when nothing recorded the cause, the agent says so.
/// Run on a node with Magpie credentials:
///   MAGPIE_BASE_URL=... MAGPIE_API_KEY=... LINA_LIVE_MODEL=... \
///     cargo test --locked --package lina-core --features real-model --test engine_local a_real_model -- --nocapture
#[cfg(feature = "real-model")]
#[tokio::test]
async fn a_real_model_says_that_no_cause_was_recorded() {
    let var = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("{name} must be set"));
    let (base, key) = (var("MAGPIE_BASE_URL"), var("MAGPIE_API_KEY"));
    let model = var("LINA_LIVE_MODEL");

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
        let answer: Value = reqwest::Client::new()
            .post(format!("{}/chat/completions", base.trim_end_matches('/')))
            .bearer_auth(&key)
            .json(&json!({"model": model, "messages": messages, "tools": [tool]}))
            .send()
            .await
            .expect("Magpie request failed")
            .error_for_status()
            .expect("Magpie returned error status")
            .json()
            .await
            .expect("Magpie returned invalid JSON");
        let message = answer["choices"][0]["message"].clone();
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
    let lower = reply.to_lowercase();
    assert!(
        lower.contains("record") && ["no ", "not ", "n't "].iter().any(|no| lower.contains(no)),
        "expected the answer to say that no cause was recorded, got: {reply}"
    );
}
