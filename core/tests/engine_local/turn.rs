//! App conversation turns on the engine (lina#106).

use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio_postgres::Client;
use uuid::Uuid;

use super::magpie::{Magpie, Reply};
use super::server::{Core, TOKEN};
use super::support::{self, Database};
use super::{
    StandIn, WAIT, alpha, answer_frame, api, assistant_line, busy_frame, client, col, line_frame,
    owner_client, scalar, skill_md, wait_until,
};

#[path = "turn/agent_skill.rs"]
mod agent_skill;
#[path = "turn/approval_check.rs"]
mod approval_check;
#[path = "turn/exclusions.rs"]
mod exclusions;
#[path = "turn/feed.rs"]
mod feed;
#[path = "turn/figure_checks.rs"]
mod figure_checks;
#[path = "turn/forget_page.rs"]
mod forget_page;
#[path = "turn/forgotten_reads.rs"]
mod forgotten_reads;
#[path = "turn/kept_approval.rs"]
mod kept_approval;
#[path = "turn/learned_findings.rs"]
mod learned_findings;
#[path = "turn/line_chain.rs"]
mod line_chain;
#[path = "turn/node_undo.rs"]
mod node_undo;
#[path = "notebook.rs"]
mod notebook;
#[path = "turn/open_budget.rs"]
mod open_budget;
#[path = "remember.rs"]
mod remember;
#[path = "turn/source_dates.rs"]
mod source_dates;
#[path = "turn/unkept.rs"]
mod unkept;
#[path = "turn/verdicts.rs"]
mod verdicts;

const CARD: &str = "This call did not run: it needs the person's yes.";
const MISSING: &str = "does not exist";

struct TurnCtx {
    database: Database,
    magpie: Magpie,
    stand_in: StandIn,
    core: Core,
    owner: Client,
}

impl TurnCtx {
    async fn new(name: &str) -> Self {
        Self::with_args(name, &[]).await
    }

    async fn with_args(name: &str, setup: &[&str]) -> Self {
        Self::with_server(name, setup, |_| Vec::new()).await
    }

    async fn with_server(
        name: &str,
        setup: &[&str],
        args: impl FnOnce(&Path) -> Vec<String>,
    ) -> Self {
        Self::with_env(name, setup, args, &[]).await
    }

    async fn with_env(
        name: &str,
        setup: &[&str],
        args: impl FnOnce(&Path) -> Vec<String>,
        vars: &[(&str, &str)],
    ) -> Self {
        let database = support::database(&format!("engine_turn_{name}"));
        if setup.is_empty() {
            alpha(&database);
        } else {
            database.lina_core(setup);
        }
        let magpie = Magpie::start(Vec::new());
        let stand_in = StandIn::new("engine-turn", name);
        let extra = args(stand_in.home.parent().unwrap());
        let mut flags = vec!["--engine", stand_in.script.to_str().unwrap()];
        flags.extend(extra.iter().map(String::as_str));
        let core = Core::launch(&database, &magpie, vars, &flags);
        let owner = owner_client(&database).await;
        Self {
            database,
            magpie,
            stand_in,
            core,
            owner,
        }
    }

    async fn post(&self, msg: &str) -> Vec<(String, Value)> {
        post(&self.core, msg).await
    }
    async fn on_person(&self) -> Vec<Value> {
        on_person(&self.core).await
    }
    async fn history(&self) -> Value {
        history(&self.core).await
    }
    fn answer(&self, id: &str) -> Value {
        self.stand_in.answer(id)
    }
    fn of(&self, kind: &str) -> Vec<Value> {
        self.stand_in.of(kind)
    }

    async fn turns(&self) -> Vec<(Uuid, String)> {
        turns(&self.owner).await
    }
    async fn settled(&self, count: usize) -> Vec<(Uuid, String)> {
        settled(&self.owner, count).await
    }
    async fn scalar<T: tokio_postgres::types::FromSqlOwned>(
        &self,
        sql: &str,
        params: &[&(dyn tokio_postgres::types::ToSql + Sync)],
    ) -> T {
        scalar(&self.owner, sql, params).await
    }
    async fn col<T: tokio_postgres::types::FromSqlOwned>(
        &self,
        sql: &str,
        params: &[&(dyn tokio_postgres::types::ToSql + Sync)],
    ) -> Vec<T> {
        col(&self.owner, sql, params).await
    }

    async fn stop_after(&self, msg: &str, pause: Duration) -> Vec<(String, Value)> {
        let talking = self.post(msg);
        tokio::pin!(talking);
        wait_talking(
            &mut talking,
            || !self.of("say").is_empty(),
            "the turn never reached the engine",
        )
        .await;
        if !pause.is_zero() {
            tokio::time::sleep(pause).await;
        }
        let stopped = client()
            .post(format!("{}/alpha/talk/stop", self.core.agents))
            .header("x-lina-token", TOKEN)
            .send()
            .await
            .unwrap();
        assert_eq!(stopped.status(), 204);
        talking.await
    }

    async fn assert_stopped_after(&self, msg: &str, pause: Duration) {
        let stream = self.stop_after(msg, pause).await;
        let ev = events(&stream);
        assert_eq!(ev[ev.len() - 2..], ["run.cancelled", "done"], "{ev:?}");
        assert_eq!(self.settled(1).await[0].1, "interrupted");
    }

    async fn assert_one_card(&self, id: &str) {
        assert_card(&self.stand_in, id);
        let todos = self.on_person().await;
        assert_eq!(todos.len(), 1, "{todos:?}");
        assert_eq!(todos[0]["todo"]["options"], json!(["approve", "reject"]));
    }
}

impl StandIn {
    fn core_default(&self, db: &Database, magpie: &Magpie) -> Core {
        Core::start_with_args(db, magpie, &["--engine", self.script.to_str().unwrap()])
    }
}

async fn post(core: &Core, message: &str) -> Vec<(String, Value)> {
    post_body(
        core.agents.clone(),
        json!({"parts": [{"type": "text", "text": message}]}),
    )
    .await
}

async fn post_body(agents: String, body: Value) -> Vec<(String, Value)> {
    let r = client()
        .post(format!("{agents}/alpha/talk"))
        .header("x-lina-token", TOKEN)
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let text = tokio::time::timeout(WAIT, r.text())
        .await
        .expect("the stream ended")
        .unwrap();
    text.split("\n\n")
        .filter(|b| !b.trim().is_empty() && !b.starts_with(':'))
        .map(|b| {
            let f = |n: &str| {
                b.lines()
                    .find_map(|l| l.strip_prefix(n))
                    .unwrap_or_else(|| panic!("no {n:?} in {b:?}"))
                    .to_owned()
            };
            (f("event: "), serde_json::from_str(&f("data: ")).unwrap())
        })
        .collect()
}

fn awaiting(frames: &Value) -> String {
    format!("await:{frames}")
}
fn replying(id: &str) -> String {
    awaiting(&json!([answer_frame(id, None, "Done.")]))
}
fn sending(frames: &[Value]) -> String {
    let mut f = frames.to_vec();
    f.push(json!({"type": "settled", "says": 1, "outcome": "completed"}));
    format!("send:{}", Value::Array(f))
}

async fn exchange(req: reqwest::RequestBuilder) -> (u16, Value) {
    let r = req.header("x-lina-token", TOKEN).send().await.unwrap();
    (r.status().as_u16(), r.json().await.unwrap())
}

async fn on_person(core: &Core) -> Vec<Value> {
    let (status, listed) =
        exchange(client().get(format!("{}/goals/items?on_person=true", api(core)))).await;
    assert_eq!(status, 200);
    listed["items"].as_array().unwrap().clone()
}

async fn history(core: &Core) -> Value {
    let (status, hist) = exchange(client().get(format!("{}/alpha/talk", core.agents))).await;
    assert_eq!(status, 200);
    hist
}

async fn turns(owner: &Client) -> Vec<(Uuid, String)> {
    owner
        .query(
            "SELECT turn_id, state FROM talk.turns WHERE agent_id = 'alpha' ORDER BY seq",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect()
}

async fn settled(owner: &Client, count: usize) -> Vec<(Uuid, String)> {
    wait_until("the turns never settled", async || {
        let t = turns(owner).await;
        (t.len() == count && t.iter().all(|(_, s)| s != "queued" && s != "running")).then_some(t)
    })
    .await
}

async fn wait_talking<F: Future>(
    talking: &mut std::pin::Pin<&mut F>,
    mut ready: impl FnMut() -> bool,
    msg: &str,
) {
    let deadline = Instant::now() + WAIT;
    while !ready() {
        assert!(Instant::now() < deadline, "{msg}");
        tokio::select! {
            _ = &mut *talking => panic!("the turn ended before ready: {msg}"),
            () = tokio::time::sleep(Duration::from_millis(50)) => {}
        }
    }
}

fn ask(id: &str, tool: &str, arguments: Value, tier: &str, targets: Option<&[&Path]>) -> Value {
    let mut f = json!({"type": "ask", "id": id, "call": id, "tool": tool, "arguments": arguments, "tier": tier});
    if let Some(t) = targets {
        f["targets"] = json!(t);
    }
    f
}

fn command(id: &str, text: &str) -> Value {
    ask(id, "bash", json!({"command": text}), "exec", None)
}
fn tool_call(id: &str, tool: &str, arguments: Value) -> Value {
    json!({"type": "tool_call", "id": id, "call": id, "tool": tool, "arguments": arguments})
}
fn events(stream: &[(String, Value)]) -> Vec<&str> {
    stream.iter().map(|(e, _)| e.as_str()).collect()
}
fn result_line(id: &str, call: &str, tool: &str, error: bool) -> String {
    json!({"type": "message", "id": id, "message": {"role": "toolResult", "toolCallId": call, "toolName": tool, "content": [{"type": "text", "text": "result"}], "isError": error}}).to_string()
}

fn assert_card(stand_in: &StandIn, id: &str) {
    let a = stand_in.answer(id);
    assert_eq!(a["verdict"], "block");
    assert!(a["reason"].as_str().unwrap().starts_with(CARD), "{a}");
}

#[tokio::test]
async fn a_message_is_answered_by_a_turn_on_the_engine() {
    let c = TurnCtx::new("answer").await;
    let frames = json!([
        {"type": "line", "line": assistant_line("e1", None, "The build is green.")},
        {"type": "settled", "says": 1, "outcome": "completed"},
    ]);
    let stream = c.post(&format!("send:{frames}")).await;
    assert_eq!(
        events(&stream),
        [
            "talk.started",
            "run.started",
            "message.started",
            "assistant.delta",
            "assistant.completed",
            "run.completed",
            "done"
        ],
        "{stream:?}"
    );
    let (_, completed) = &stream[4];
    assert_eq!(completed["content"], "The build is green.");
    assert_eq!(stream[5].1["message_id"], completed["message_id"]);
    let hist = c.history().await;
    let said: Vec<&Value> = hist["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["role"] == "assistant")
        .collect();
    assert_eq!(said.len(), 1, "{hist}");
    assert_eq!(
        (&said[0]["content"], &said[0]["id"]),
        (&json!("The build is green."), &completed["message_id"])
    );
    let t = c.settled(1).await;
    assert_eq!(t[0].1, "complete");
    let rows: Vec<Option<Uuid>> = c
        .col(
            "SELECT turn_id FROM talk.messages WHERE agent_id = 'alpha' AND role = 'assistant'",
            &[],
        )
        .await;
    assert_eq!(rows, [Some(t[0].0)]);
    let say = c.of("say").into_iter().next().unwrap();
    let opening: String = c
        .scalar(
            "SELECT content FROM talk.messages WHERE turn_id = $1 AND role = 'user'",
            &[&t[0].0],
        )
        .await;
    assert_eq!(
        say["text"], opening,
        "the say is the stored message as it is"
    );
}

/// Compaction locks the conversation and then its summaries, a forget the other way.
#[tokio::test]
async fn compaction_waits_for_a_forget_before_it_locks_the_conversation() {
    use lina_core::store::{AgentId, Store};
    use lina_core::talk::{TestServices, Turn, presend, test_engine, test_run_turn};

    use crate::goal_history::{insert_msg, insert_turn};

    let stand_in = StandIn::new("engine-turn", "compaction-forget");
    stand_in.every(&[answer_frame("a1", Some(1_767_225_600_000), "Noted.")]);
    let database = support::database("engine_turn_compaction_forget");
    alpha(&database);
    let (owner, forget) = (owner_client(&database).await, owner_client(&database).await);
    let store = Store::connect(&database.app_dsn(), 2).await.unwrap();
    // A stale conversation is compacted at the start of its next turn.
    let conv: Uuid = scalar(
        &owner,
        "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt, stale)
         VALUES (gen_random_uuid(), 'alpha', 'app', 'sys', true) RETURNING conversation_id",
        &[],
    )
    .await;
    let words = "And the weather?";
    let id = insert_turn(&owner, conv, "queued").await;
    insert_msg(
        &owner,
        "said",
        conv,
        Some(id),
        "user",
        "owner",
        words,
        json!({}),
        None,
        None,
        "now()",
    )
    .await;
    // What a running forget holds.
    forget
        .batch_execute(
            "BEGIN; SELECT pg_advisory_xact_lock(hashtextextended('talk.forget_quoted_results', 0))",
        )
        .await
        .unwrap();
    let agent = AgentId::new("alpha");
    let turn = Turn::test_new(agent, conv, id, "said".into(), words.into(), false);
    let services = TestServices::new(
        store,
        stand_in.home.clone(),
        std::sync::Arc::new(presend::Disabled),
    );
    let engine = test_engine(stand_in.script.clone(), stand_in.home.clone());
    let (frames, _heard) = tokio::sync::mpsc::unbounded_channel();
    tokio::join!(
        test_run_turn(&services, &engine, turn, frames, std::future::pending()),
        async {
            let waits = "SELECT EXISTS (SELECT FROM pg_stat_activity
                WHERE datname = current_database() AND wait_event_type = 'Lock')";
            wait_until("the compaction did not wait for the forget", async || {
                scalar::<bool>(&owner, waits, &[]).await.then_some(())
            })
            .await;
            let row = "SELECT FROM talk.conversations WHERE conversation_id = $1 FOR UPDATE NOWAIT";
            forget.execute(row, &[&conv]).await.unwrap();
            forget.batch_execute("COMMIT").await.unwrap();
        }
    );
    let compacted = "SELECT NOT c.stale AND t.state = 'complete'
        FROM talk.turns AS t JOIN talk.conversations AS c USING (conversation_id) WHERE t.turn_id = $1";
    assert!(scalar::<bool>(&owner, compacted, &[&id]).await);
}

/// A conversation's compaction is the core's (lina#110): its `open` leaves the engine's own off, as it did before. Its
/// commands are judged one by one, so it gets no code kernel (lina#2002).
#[tokio::test]
async fn a_conversation_leaves_compaction_to_the_core_and_has_no_code_kernel() {
    let c = TurnCtx::new("compaction-off").await;
    c.post(&format!(
        "send:{}",
        json!([{"type": "settled", "says": 1, "outcome": "completed"}])
    ))
    .await;
    let opens = c.of("open");
    assert!(!opens.is_empty());
    assert!(
        opens
            .iter()
            .all(|o| o.get("compaction").is_none() && o.get("code_kernel").is_none()),
        "{opens:?}"
    );
}

#[tokio::test]
async fn the_engine_opens_at_the_turns_effort() {
    let c = TurnCtx::with_args(
        "effort",
        &[
            "agent",
            "set",
            "alpha",
            "--model",
            "test-model",
            "--reasoning-effort",
            "low",
        ],
    )
    .await;
    c.post(&format!(
        "send:{}",
        json!([{"type": "settled", "says": 1, "outcome": "completed"}])
    ))
    .await;
    assert_eq!(c.of("open")[0]["effort"], "low");
}

fn arguments(tool: &str) -> Value {
    match tool {
        "cache_breaks" => json!({}),
        "area_page" => json!({}),
        "agent_skill" => json!({"action": "list"}),
        "ask" => json!({"question": "What notes are saved?"}),
        "calculate" => super::calculation_args(),
        "check_review" => {
            json!({"check": "00000000-0000-0000-0000-000000000000", "outcome": "unclear", "evidence_source": 1})
        }
        "clarify" => {
            json!({"question": "Which day?", "choices": ["Monday", "Friday"], "recommend": "Monday", "reason": "The room is free on Monday."})
        }
        "day_start" => json!({"hour": 6}),
        "duty" => json!({"action": "list"}),
        "exclude" => json!({"action": "list"}),
        "expand" => json!({"ref": "sum:999999999"}),
        "feed_propose" => {
            json!({"page": "https://example.com/none", "passage": "Doors open at noon.", "title": "Doors", "event": "Doors", "change": "announced", "summary": "Doors open.", "reason": "It is near.", "topics": ["Doors"], "publisher": "Example"})
        }
        "forget" => json!({"refs": ["line:1"]}),
        "goal_open" => {
            json!({"title": "Tidy the notes", "purpose": "Keep the notes short", "direction": "Cut old entries", "expected": "Old entries removed.", "how": "organize"})
        }
        "goal_tell" => json!({"goal": "no-such-goal"}),
        "kind" => json!({"how": "organize"}),
        "mcp_connection" => {
            json!({"action": "connect", "url": "https://example.invalid/mcp", "route": "sample", "account": "default"})
        }
        "notebook" => json!({"action": "search", "query": "notes"}),
        "notifications_set" => json!({"enabled": true}),
        "open" => json!({"ref": "no-such-ref"}),
        "recorded_failure" => json!({}),
        "remember" => json!({"text": "The person likes short notes."}),
        "request_parts" => json!({"action": "list"}),
        "rule" => json!({"action": "list"}),
        "report" => {
            json!({"title": "Notes", "summary": "Short", "body": "The notes are short.", "line": "Short notes"})
        }
        "report_guide" => json!({}),
        "routine_set" => json!({"name": "daily-notes"}),
        "search" => json!({"query": "notes"}),
        "secrets" => json!({"action": "list"}),
        "skill_view" => json!({"name": "no-such-skill"}),
        "skills_list" => json!({}),
        "todo_close" => json!({"todo": "no-such-todo", "answer": "done", "source": "the notes"}),
        "todo_open" => json!({"what": "Read the notes"}),
        "todo_prepare" => json!({"todo": "no-such-todo", "line": "The notes are read."}),
        "view" => json!({"do": "guide"}),
        "work_list" => json!({}),
        other => panic!("no arguments for the host tool {other}: add a line for it"),
    }
}

#[tokio::test]
async fn each_host_tool_answers_through_the_boundary() {
    let c = TurnCtx::new("host-tools").await;
    c.post(&replying("h0")).await;
    let tools = c.stand_in.tools();
    assert!(
        tools.contains(&"search".to_owned()) && !tools.contains(&"terminal".to_owned()),
        "{tools:?}"
    );
    let mut calls: Vec<Value> = tools
        .iter()
        .map(|t| tool_call(&format!("h-{t}"), t, arguments(t)))
        .collect();
    calls.push(tool_call(
        "h-terminal",
        "terminal",
        json!({"command": "ls"}),
    ));

    // Send in batches so the combined tool-call script stays under the talk route's body limit.
    // Each ends with a reply: the core runs a turn of its own after a message without one, and the next batch would join it.
    for (n, chunk) in calls.chunks(16).enumerate() {
        let mut frames = chunk.to_vec();
        frames.push(answer_frame(&format!("done-{n}"), None, "Done."));
        c.post(&awaiting(&Value::Array(frames))).await;
    }

    for tool in &tools {
        let a = c.answer(&format!("h-{tool}"));
        assert_eq!(a["type"], "tool_result");
        let text = a["text"].as_str().unwrap();
        assert!(!text.contains(MISSING), "{tool}: {text}");
        let res: Value = serde_json::from_str(text).unwrap();
        assert_eq!(a["is_error"], res.get("error").is_some(), "{tool}");
    }
    let refused = c.answer("h-terminal");
    assert!(
        refused["text"].as_str().unwrap().contains(MISSING),
        "{refused}"
    );
    assert_eq!(refused["is_error"], true);
}

#[tokio::test]
async fn a_hardline_command_and_a_credential_write_are_blocked_with_the_rules_reason() {
    let c = TurnCtx::new("blocked").await;
    let cred = c.core.home.join(".env");
    let asks = json!([
        command("b-rm", "rm -rf /"),
        ask(
            "b-env",
            "write",
            json!({"path": "@~/.env", "content": "TOKEN=x"}),
            "write",
            Some(&[&cred])
        ),
        ask(
            "b-none",
            "write",
            json!({"path": "notes.md"}),
            "write",
            None
        ),
    ]);
    c.post(&awaiting(&asks)).await;
    let rm = c.answer("b-rm");
    assert_eq!(
        (&rm["verdict"], &rm["reason"]),
        (
            &json!("block"),
            &json!("recursive delete of root filesystem")
        )
    );
    let env = c.answer("b-env");
    assert_eq!(env["verdict"], "block");
    let reason = env["reason"].as_str().unwrap();
    assert!(
        reason.starts_with("Write denied:")
            && reason.ends_with("is a protected system/credential file."),
        "{reason}"
    );
    let none = c.answer("b-none");
    assert_eq!(none["verdict"], "block");
    assert!(
        none["reason"]
            .as_str()
            .unwrap()
            .contains("not available here"),
        "{none}"
    );
    assert!(c.on_person().await.is_empty(), "a block opens no card");
}

#[tokio::test]
async fn a_command_that_asks_is_a_card_whose_approval_lets_it_run_once_after_a_restart() {
    let mut c = TurnCtx::new("card").await;
    let push = "git push --force origin main";
    c.post(&awaiting(&json!([
        command("c-1", push),
        command("c-2", push)
    ])))
    .await;
    for id in ["c-1", "c-2"] {
        assert_card(&c.stand_in, id);
    }
    let todos = c.on_person().await;
    assert_eq!(
        todos.len(),
        1,
        "the same call asked twice is one to-do: {todos:?}"
    );
    assert_eq!(todos[0]["todo"]["options"], json!(["approve", "reject"]));
    let hist = c.history().await;
    let cards: Vec<&Value> = hist["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["ref"]["kind"] == "item")
        .collect();
    assert_eq!(cards.len(), 1, "{hist}");
    assert_eq!(cards[0]["ref"]["id"], todos[0]["id"]);

    c.stand_in.next(&[answer_frame("k2", None, "Done.")]);
    let url = format!(
        "{}/goals/items/{}/answer",
        api(&c.core),
        todos[0]["id"].as_str().unwrap()
    );
    let (status, _) = exchange(approve(&url)).await;
    assert_eq!(status, 200);
    let t = c.settled(2).await;
    let answered: i64 = c
        .scalar(
            "SELECT count(*) FROM talk.messages WHERE turn_id = $1 AND native ? 'answers'",
            &[&t[1].0],
        )
        .await;
    assert_eq!(answered, 1, "the answer queued a turn that carries it");

    c.core.terminate();
    let core = c.stand_in.core_default(&c.database, &c.magpie);
    post(
        &core,
        &awaiting(&json!([
            command("c-3", push),
            answer_frame("k3", None, "Done.")
        ])),
    )
    .await;
    post(&core, &awaiting(&json!([command("c-4", push)]))).await;
    assert_eq!(c.answer("c-3")["verdict"], "allow");
    assert_card(&c.stand_in, "c-4");
}

/// The owner's device approves the card at `url`.
fn approve(url: &str) -> reqwest::RequestBuilder {
    client()
        .post(url)
        .header("x-forwarded-for", crate::server::OWNER_ADDRESS)
        .json(&json!({"option": "approve"}))
}

#[tokio::test]
async fn a_core_without_an_owner_device_takes_no_answer_to_an_approval() {
    let c = TurnCtx::with_server("approval_no_owner", &[], |_| {
        crate::server::NO_OWNER
            .iter()
            .map(|arg| (*arg).to_owned())
            .collect()
    })
    .await;
    c.post(&awaiting(&json!([command(
        "original",
        "chmod 777 example"
    )])))
    .await;
    let cards = c.on_person().await;
    let id = cards[0]["id"].as_str().unwrap();
    let url = format!("{}/goals/items/{id}/answer", api(&c.core));
    let token_only = |choice: &str| client().post(&url).json(&json!({"option": choice}));
    for request in [token_only("approve"), token_only("reject"), approve(&url)] {
        let (status, body) = exchange(request).await;
        assert_eq!(
            (status, body["error"]["code"].as_str()),
            (403, Some("not_owner_device")),
            "{body}"
        );
    }
    assert_eq!(c.on_person().await[0]["id"], id);
    assert_eq!(
        c.scalar::<i64>("SELECT count(*) FROM permissions.call_grants", &[])
            .await,
        0
    );
    assert_eq!(c.turns().await.len(), 1);
}

#[tokio::test]
async fn a_stale_approval_view_cannot_issue_a_grant() {
    let c = TurnCtx::new("stale_approval").await;
    c.post(&awaiting(&json!([command(
        "original",
        "chmod 777 example"
    )])))
    .await;
    let cards = c.on_person().await;
    let id = cards[0]["id"].as_str().unwrap();
    c.owner.execute(
        "UPDATE goals.todos SET approval = approval || jsonb_build_object('data', jsonb_build_object('valid_until', extract(epoch FROM now()) - 1)) WHERE todo_id = $1",
        &[&Uuid::parse_str(id).unwrap()],
    ).await.unwrap();
    let url = format!("{}/goals/items/{id}/answer", api(&c.core));
    let (status, _) = exchange(approve(&url)).await;
    assert_eq!(status, 409);
    assert_eq!(
        c.scalar::<i64>("SELECT count(*) FROM permissions.call_grants", &[])
            .await,
        0
    );
    assert_eq!(c.turns().await.len(), 1);
    assert_eq!(c.on_person().await[0]["id"], id);
}

#[tokio::test]
async fn an_approval_survives_failed_writes_and_lets_only_one_racing_call_through() {
    let c = TurnCtx::new("approval_race").await;
    let ask = |id| command(id, "chmod 777 example");
    c.post(&awaiting(&json!([
        tool_call("occupied", "work_list", json!({})),
        ask("original")
    ])))
    .await;
    let card = &c.on_person().await[0];
    let url = format!(
        "{}/goals/items/{}/answer",
        api(&c.core),
        card["id"].as_str().unwrap()
    );
    let approve = || exchange(approve(&url));
    c.owner
        .batch_execute(
            "ALTER TABLE permissions.call_grants ADD CONSTRAINT fail_answer CHECK (false)",
        )
        .await
        .unwrap();
    assert_eq!(approve().await.0, 500);
    assert_eq!(c.on_person().await[0]["id"], card["id"]);
    c.owner
        .batch_execute(
            "ALTER TABLE permissions.call_grants DROP CONSTRAINT fail_answer;
             ALTER TABLE talk.tool_calls ADD CONSTRAINT fail_stage CHECK (call_id <> 'failed')",
        )
        .await
        .unwrap();
    c.stand_in.next(&[answer_frame("noted", None, "Noted.")]);
    assert_eq!(approve().await.0, 200);
    c.settled(2).await;
    let mut reused = ask("reused");
    reused["call"] = json!("occupied");
    c.post(&awaiting(&json!([
        reused,
        ask("failed"),
        answer_frame("retry", None, "Try again.")
    ])))
    .await;
    assert_eq!(c.answer("reused")["verdict"], "block");
    assert_eq!(c.answer("failed")["verdict"], "block");
    assert!(c.on_person().await.is_empty());

    c.owner
        .batch_execute("BEGIN; LOCK TABLE permissions.call_grants IN ACCESS EXCLUSIVE MODE")
        .await
        .unwrap();
    let both = awaiting(&json!([ask("first"), ask("second")]));
    tokio::join!(c.post(&both), async {
        wait_until("both calls must be waiting for the grant", async || {
            let waiting: i64 = c
                .scalar(
                    "SELECT count(DISTINCT pid) FROM pg_locks
                     WHERE database = (SELECT oid FROM pg_database WHERE datname = current_database())
                       AND relation = 'permissions.call_grants'::regclass AND NOT granted",
                    &[],
                )
                .await;
            (waiting == 2).then_some(())
        })
        .await;
        c.owner.batch_execute("COMMIT").await.unwrap();
    });
    let (winner, other) = if c.answer("first")["verdict"] == "allow" {
        ("first", "second")
    } else {
        ("second", "first")
    };
    assert_eq!(c.answer(winner)["verdict"], "allow");
    c.assert_one_card(other).await;
}

#[tokio::test]
async fn a_write_to_a_git_config_is_a_card_named_by_the_file_the_engine_resolved() {
    let c = TurnCtx::new("write_card").await;
    let dir = c.stand_in.record.parent().unwrap();
    let (config, notes) = (dir.join(".git/config"), dir.join("notes.md"));
    let asks = json!([
        ask(
            "w-config",
            "write",
            json!({"path": "[.git/config]", "content": "[core]"}),
            "write",
            Some(&[&config])
        ),
        ask(
            "w-notes",
            "write",
            json!({"path": "notes.md", "content": "hello"}),
            "write",
            Some(&[&notes])
        ),
    ]);
    c.post(&awaiting(&asks)).await;
    assert_eq!(c.answer("w-notes")["verdict"], "allow");
    c.assert_one_card("w-config").await;
}

#[tokio::test]
async fn a_read_of_an_address_on_this_machine_is_a_card() {
    let c = TurnCtx::new("private_read").await;
    let addr = Path::new("http://127.0.0.1:8080/x");
    c.post(&awaiting(&json!([ask(
        "p-1",
        "read",
        json!({"path": addr}),
        "read",
        Some(&[addr])
    )])))
    .await;
    c.assert_one_card("p-1").await;
}

#[tokio::test]
async fn a_stop_ends_the_turn_on_the_engine_as_interrupted() {
    let c = TurnCtx::new("stop").await;
    c.assert_stopped_after("stoppable", Duration::ZERO).await;
    assert!(!c.of("stop").is_empty(), "the engine was told to stop");
    assert!(c.of("hold").is_empty(), "a person's stop holds nothing");
}

#[tokio::test]
async fn a_stop_while_a_held_engine_waits_for_an_answer_ends_the_turn() {
    const TEXT: &str = "The person prefers green tea.";
    let c = TurnCtx::new("stop_held").await;
    // `remember` waits inside its insert until the test lets it go.
    c.owner
        .batch_execute(
            "CREATE FUNCTION talk.hold_answer() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN
                 PERFORM pg_advisory_xact_lock(65302);
                 RETURN NEW;
             END $$;
             CREATE TRIGGER hold_answer BEFORE INSERT ON memory.lines
                 FOR EACH ROW EXECUTE FUNCTION talk.hold_answer();
             SELECT pg_advisory_lock(65302);",
        )
        .await
        .unwrap();
    c.stand_in.next(&[
        line_frame(json!({"type": "message", "id": "a1", "message": {"role": "assistant", "timestamp": 1, "stopReason": "toolUse", "content": [
            {"type": "toolCall", "id": "slow", "name": "remember", "arguments": {"text": TEXT}},
            {"type": "toolCall", "id": "after", "name": "work_list", "arguments": {}},
        ]}})),
        tool_call("slow", "remember", json!({"text": TEXT})),
        json!({"type": "held"}),
        tool_call("after", "work_list", json!({})),
    ]);
    let talking = c.post(TEXT);
    tokio::pin!(talking);
    // The core reads the engine's frames in order, so an answer to the later call means it has read `held`.
    wait_talking(
        &mut talking,
        || c.of("tool_result").iter().any(|r| r["id"] == "after"),
        "the core never answered the call after the hold",
    )
    .await;
    assert!(
        !c.of("tool_result").iter().any(|r| r["id"] == "slow"),
        "the slow call is still open when the stop comes"
    );
    let stopped = client()
        .post(format!("{}/alpha/talk/stop", c.core.agents))
        .header("x-lina-token", TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(stopped.status(), 204);
    wait_talking(
        &mut talking,
        || !c.of("stop").is_empty(),
        "the engine was never told to stop",
    )
    .await;
    c.owner
        .batch_execute("SELECT pg_advisory_unlock(65302)")
        .await
        .unwrap();

    let stream = talking.await;
    let ev = events(&stream);
    assert_eq!(ev[ev.len() - 2..], ["run.cancelled", "done"], "{ev:?}");
    assert_eq!(c.settled(1).await[0].1, "interrupted");

    let next = c.post(&replying("s2")).await;
    assert!(events(&next).contains(&"run.completed"), "{next:?}");
}

#[tokio::test]
async fn no_line_of_an_engine_reaches_the_store_after_the_next_turn_read_the_lines() {
    let c = TurnCtx::new("linger").await;
    c.post(&format!(
        "linger:{}",
        json!([{"type": "line", "line": "held"}])
    ))
    .await;
    let talking = c.post("stoppable");
    tokio::pin!(talking);
    let first = fs::read_to_string(format!("{}.linger", c.stand_in.record.display())).unwrap();
    let gone = || {
        !std::process::Command::new("kill")
            .args(["-0", &first])
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap()
            .success()
    };
    wait_talking(
        &mut talking,
        || c.of("say").len() >= 2 && gone(),
        "the second turn never ran beside an ended first engine",
    )
    .await;
    let stopped = client()
        .post(format!("{}/alpha/talk/stop", c.core.agents))
        .header("x-lina-token", TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(stopped.status(), 204);
    talking.await;
    c.settled(2).await;

    let stored: Vec<String> = c
        .col("SELECT line FROM talk.session_lines ORDER BY seq", &[])
        .await;
    let opened: Vec<String> =
        serde_json::from_str(&fs::read_to_string(&c.stand_in.record).unwrap()).unwrap();
    assert_eq!(
        stored[..opened.len()],
        opened,
        "the session changed a line the engine of its last turn was opened with"
    );
    assert!(
        !stored.iter().any(|l| l == "held"),
        "the session holds the line the first engine wrote after the next turn read the lines"
    );
}

#[tokio::test]
async fn a_busy_gateway_is_sent_retry_after_the_named_wait_and_a_refusal_is_not() {
    let c = TurnCtx::new("retry").await;
    let asked = Instant::now();
    c.post("refused:503").await;
    assert!(asked.elapsed() >= Duration::from_secs(3), "the named wait");
    assert_eq!(c.of("retry").len(), 1);
    let stream = c.post("refused:400").await;
    assert!(events(&stream).contains(&"error"), "{stream:?}");
    assert_eq!(c.of("retry").len(), 1, "a refusal is final");
    let states: Vec<String> = c.settled(2).await.into_iter().map(|(_, s)| s).collect();
    assert_eq!(states, ["complete", "failed"]);
}

#[tokio::test]
async fn a_stop_while_a_retry_waits_ends_the_turn_as_interrupted() {
    let c = TurnCtx::new("retry_stop").await;
    c.assert_stopped_after("refused:503", Duration::from_millis(500))
        .await;
    assert!(c.of("retry").is_empty());
}

#[tokio::test]
async fn an_engine_that_dies_leaves_its_last_standard_error_in_the_cores_log_only() {
    let c = TurnCtx::new("stderr").await;
    let key = "sk-proj-abcdefghijklmnop123456";
    let stream = c
        .post(&format!(
            "complain-and-die:the add-on failed to load\nOPENAI_API_KEY={key}"
        ))
        .await;
    let (_, error) = stream
        .iter()
        .find(|(e, _)| e == "error")
        .expect("the turn failed");
    assert!(
        !error.to_string().contains("add-on"),
        "the tail never reaches the client: {error}"
    );
    c.core.logged("the add-on failed to load").await;
    let log = c.core.stderr().join("\n");
    assert!(
        log.contains("failed on the engine") && !log.contains(key),
        "{log}"
    );
}

#[tokio::test]
async fn a_clarify_call_answers_at_once_and_is_the_persons_todo() {
    let c = TurnCtx::new("clarify").await;
    let q = json!({"question": "Which day?", "choices": ["Monday", "Friday"], "recommend": "Monday", "reason": "The room is free on Monday."});
    let stream = c
        .post(&awaiting(&json!([tool_call("q-1", "clarify", q)])))
        .await;
    assert_eq!(stream.last().unwrap().0, "done");
    let answer = c.answer("q-1");
    assert_eq!(
        (&answer["type"], &answer["is_error"]),
        (&json!("tool_result"), &json!(false))
    );
    let res: Value = serde_json::from_str(answer["text"].as_str().unwrap()).unwrap();
    assert!(res["asked"].is_string(), "{res}");
    let todos = c.on_person().await;
    assert_eq!(todos.len(), 1, "{todos:?}");
    assert_eq!(
        (&todos[0]["title"], &todos[0]["todo"]["options"]),
        (&json!("Which day?"), &json!(["Monday", "Friday"]))
    );
}

#[tokio::test]
async fn the_stream_shows_each_tool_call_that_runs_from_its_start_to_its_end() {
    let c = TurnCtx::new("tool_frames").await;
    let push = "git push --force origin main";
    let calls = json!({"type": "message", "id": "t1", "message": {"role": "assistant", "timestamp": 1, "content": [
        {"type": "toolCall", "id": "h-1", "name": "search", "arguments": {"query": "notes"}},
        {"type": "toolCall", "id": "x-1", "name": "bash", "arguments": {"command": push}},
    ]}});
    let frames = json!([
        line_frame(calls),
        tool_call("h-1", "search", json!({"query": "notes"})),
        command("x-1", push),
        {"type": "line", "line": result_line("r1", "h-1", "search", false)},
        {"type": "line", "line": result_line("r2", "x-1", "bash", true)},
        {"type": "line", "line": assistant_line("t2", Some(2), "Asked.")},
    ]);
    let stream = c.post(&awaiting(&frames)).await;
    let tools: Vec<(&str, &str, &str, &str)> = stream
        .iter()
        .filter(|(e, _)| e.starts_with("tool."))
        .map(|(e, d)| {
            (
                e.as_str(),
                d["call_id"].as_str().unwrap(),
                d["step"].as_str().unwrap(),
                d["preview"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        tools,
        [
            ("tool.started", "h-1", "memory", "notes"),
            ("tool.completed", "h-1", "memory", "notes"),
        ],
        "{stream:?}"
    );
    let last_tool = stream
        .iter()
        .rposition(|(e, _)| e.starts_with("tool."))
        .unwrap();
    let completed = stream
        .iter()
        .position(|(e, d)| e == "assistant.completed" && d["content"] == "Asked.")
        .expect("the answer completed");
    assert!(last_tool < completed, "{stream:?}");
}

#[tokio::test]
async fn the_history_keeps_the_tool_calls_before_a_reply_as_the_stream_named_them() {
    let c = TurnCtx::new("tool_history").await;
    let calls = json!({"type": "message", "id": "t1", "message": {"role": "assistant", "timestamp": 1, "content": [
        {"type": "toolCall", "id": "h-1", "name": "search", "arguments": {"query": "notes"}},
        {"type": "toolCall", "id": "f-1", "name": "read", "arguments": {"path": "plan.md"}},
    ]}});
    let stream = c
        .post(&sending(&[
            line_frame(calls),
            tool_call("h-1", "search", json!({"query": "notes"})),
            json!({"type": "line", "line": result_line("r1", "h-1", "search", false)}),
            json!({"type": "line", "line": result_line("r2", "f-1", "read", true)}),
            json!({"type": "line", "line": assistant_line("t2", Some(2), "Read.")}),
        ]))
        .await;
    let live: Vec<(&str, &str, &str)> = stream
        .iter()
        .filter(|(e, _)| e == "tool.started")
        .map(|(_, d)| {
            (
                d["call_id"].as_str().unwrap(),
                d["step"].as_str().unwrap(),
                d["preview"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        live,
        [
            ("h-1", "memory", "notes"),
            ("f-1", "reading_a_file", "plan.md")
        ],
        "{stream:?}"
    );
    c.settled(1).await;
    let hist = c.history().await;
    let reply = hist["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["content"] == "Read.")
        .unwrap_or_else(|| panic!("{hist}"));
    let kept: Vec<(&str, &str, &str, &str, &str)> = reply["tools"]
        .as_array()
        .unwrap_or_else(|| panic!("{reply}"))
        .iter()
        .map(|t| {
            (
                t["call_id"].as_str().unwrap(),
                t["tool_name"].as_str().unwrap(),
                t["step"].as_str().unwrap(),
                t["preview"].as_str().unwrap(),
                t["state"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        kept,
        [
            ("h-1", "search", "memory", "notes", "done"),
            ("f-1", "read", "reading_a_file", "plan.md", "failed")
        ],
        "{reply}"
    );
    assert!(
        reply["tools"]
            .as_array()
            .unwrap()
            .iter()
            .all(|t| t["ms"].is_u64()),
        "{reply}"
    );
    let user = hist["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "user")
        .unwrap();
    assert!(user.get("tools").is_none(), "{user}");
}

#[tokio::test]
async fn a_read_whose_result_line_comes_in_a_rewrite_is_a_source() {
    let c = TurnCtx::new("read_rewrite").await;
    let call = json!({"type": "message", "id": "t1", "message": {"role": "assistant", "timestamp": 1, "content": [{"type": "toolCall", "id": "f-1", "name": "read", "arguments": {"path": "plan.md"}}]}}).to_string();
    let result = result_line("r1", "f-1", "read", false);
    let frames = [
        json!({"type": "line", "line": call}),
        json!({"type": "read", "tool": "read", "call": "f-1", "kind": "file", "source": "/srv/work/plan.md", "text": "The plan.\n"}),
        json!({"type": "rewrite", "from": 0, "lines": [call, result], "size": call.len() + result.len() + 2}),
    ];
    c.post(&sending(&frames)).await;
    // The turn ends on a call, not a reply, so its message gets the one extra turn (lina#599).
    let ended = c.settled(2).await;
    assert!(ended.iter().all(|(_, s)| s == "complete"), "{ended:?}");
    let kept: Vec<(String, String, String)> = c.owner
        .query("SELECT s.origin, s.body, m.tool_call_id FROM memory.sources s JOIN talk.messages m USING (message_id) WHERE s.agent_id = 'alpha' AND s.kind = 'file'", &[])
        .await.unwrap().iter().map(|r| (r.get(0), r.get(1), r.get(2))).collect();
    assert_eq!(
        kept,
        [(
            "/srv/work/plan.md".into(),
            "The plan.\n".into(),
            "f-1".into()
        )]
    );
}

#[tokio::test]
async fn a_call_the_engine_never_answered_ends_failed_with_the_turn() {
    let c = TurnCtx::new("open_call").await;
    let call = json!({"type": "message", "id": "t1", "message": {"role": "assistant", "timestamp": 1, "content": [{"type": "toolCall", "id": "x-1", "name": "search", "arguments": {"query": "make"}}]}}).to_string();
    let stream = c
        .post(&format!(
            "send-and-die:{}",
            Value::Array(vec![json!({"type": "line", "line": call})])
        ))
        .await;
    let tools: Vec<(&str, &str)> = stream
        .iter()
        .filter(|(e, _)| e.starts_with("tool."))
        .map(|(e, d)| (e.as_str(), d["call_id"].as_str().unwrap()))
        .collect();
    assert_eq!(
        tools,
        [("tool.started", "x-1"), ("tool.failed", "x-1")],
        "{stream:?}"
    );
    let ended = stream.iter().position(|(e, _)| e == "tool.failed").unwrap();
    let error = stream
        .iter()
        .position(|(e, _)| e == "error")
        .expect("the turn failed");
    assert!(ended < error, "{stream:?}");
}

#[tokio::test]
async fn the_opening_say_carries_the_turns_notes_and_the_prompt_stays_the_stored_one() {
    let c = TurnCtx::new("notes").await;
    skill_md(&c.core.home, "tidy", "tidy", "Tidies the notes.");
    c.post(&replying("n1")).await;
    c.post(&replying("n2")).await;

    let says = c.of("say");
    assert_eq!(says.len(), 2, "{says:?}");
    let first = says[0]["notes"]
        .as_str()
        .expect("the opening say has notes");
    assert!(
        first.starts_with("Today is ") && !first.contains("test-model"),
        "{first}"
    );
    assert!(
        first.contains("\n\n[LINA skills]\n") && first.contains("- tidy: Tidies the notes."),
        "{first}"
    );
    let second = says[1]["notes"].as_str().expect("each turn has notes");
    assert!(!second.contains("tidy"), "a skill is told once: {second}");
    let t = c.settled(2).await;
    let noted: i64 = c
        .scalar(
            "SELECT count(*) FROM talk.messages WHERE turn_id = $1 AND native ? 'skills'",
            &[&t[0].0],
        )
        .await;
    assert_eq!(noted, 1, "the note is a row of its turn");
    let stored: String = c
        .scalar(
            "SELECT system_prompt FROM talk.conversations WHERE agent_id = 'alpha'",
            &[],
        )
        .await;
    let opens = c.of("open");
    assert_eq!(opens.len(), 2);
    for open in opens {
        assert_eq!(open["system_prompt"], stored.as_str());
    }
}

#[tokio::test]
async fn the_skills_note_names_skill_view_and_tells_each_skill_once() {
    let database = support::database("engine_turn_skills_note");
    alpha(&database);
    let magpie = Magpie::answering(|_| Reply::Stream(vec!["Hi.".into()], None));
    let stand_in = StandIn::new("engine-turn", "skills-note");
    skill_md(&stand_in.home, "tidy", "tidy", "Tidies the notes.");
    // Each turn answers, so no message is left owed a turn of its own (lina#599) that a stopping core would race.
    let mut core = stand_in.core(&database, &magpie, &[]);
    post(&core, &replying("s1")).await;
    core.terminate();
    skill_md(&stand_in.home, "sort", "sort", "Sorts the notes.");

    let mut core = stand_in.core(&database, &magpie, &[]);
    post(&core, &replying("s2")).await;
    post(&core, &replying("s3")).await;
    core.terminate();

    let says = stand_in.of("say");
    assert_eq!(
        says.len(),
        3,
        "a say for each message and no other: {says:?}"
    );
    let first = says[0]["notes"]
        .as_str()
        .expect("the opening say has notes");
    assert!(
        first.contains("with skill_view(name)") && first.contains("- tidy: Tidies the notes."),
        "{first}"
    );
    let second = says[1]["notes"]
        .as_str()
        .expect("the say after a new skill has notes");
    assert!(
        !second.contains("tidy") && second.contains("- sort: Sorts the notes."),
        "{second}"
    );
    let again = says[2]["notes"].as_str().unwrap_or_default();
    assert!(
        !again.contains("tidy") && !again.contains("sort"),
        "the note told them again: {again}"
    );
}

#[tokio::test]
async fn a_message_during_a_turn_steers_it_and_one_after_this_opens_the_next() {
    let c = TurnCtx::new("steer").await;
    let holding = c.post("hold");
    tokio::pin!(holding);
    wait_talking(
        &mut holding,
        || !c.of("say").is_empty(),
        "the turn never reached the engine",
    )
    .await;

    let after = tokio::spawn(post_body(
        c.core.agents.clone(),
        json!({"parts": [{"type": "text", "text": sending(&[json!({"type": "line", "line": assistant_line("a1", Some(2), "Afterwards.")})])}], "after_this": true}),
    ));
    wait_until("the message after this was not queued", async || {
        (c.turns().await.len() >= 2).then_some(())
    })
    .await;
    let steered = c
        .post(&sending(&[
            json!({"type": "line", "line": assistant_line("s1", Some(1), "Steered.")}),
        ]))
        .await;
    let held = holding.await;
    let after = after.await.unwrap();

    assert_eq!(events(&steered), ["talk.started", "done"], "{steered:?}");
    assert_eq!(steered[0].1["delivery"], "steered");
    let completed: Vec<&Value> = held
        .iter()
        .filter(|(e, _)| e == "assistant.completed")
        .map(|(_, d)| &d["content"])
        .collect();
    assert_eq!(
        completed,
        ["Steered."],
        "the settled the steer crossed did not end the turn: {held:?}"
    );
    assert_eq!(
        events(&held)[events(&held).len() - 2..],
        ["run.completed", "done"]
    );
    assert_eq!(after[0].1["delivery"], "queued");
    assert!(
        after
            .iter()
            .any(|(e, d)| e == "assistant.completed" && d["content"] == "Afterwards."),
        "{after:?}"
    );
    let t = c.settled(2).await;
    assert!(t.iter().all(|(_, s)| s == "complete"), "{t:?}");
    let users: Vec<String> = c
        .col("SELECT content FROM talk.messages WHERE turn_id = $1 AND role = 'user' AND (native IS NULL OR native->'input' IS NOT NULL) ORDER BY message_id", &[&t[0].0])
        .await;
    assert_eq!(
        users.len(),
        2,
        "the steer is a row of the running turn: {users:?}"
    );
    let says = c.of("say");
    assert_eq!(says.len(), 3, "{says:?}");
    assert_eq!(
        (&says[1]["when"], &says[1]["text"]),
        (&json!("now"), &json!(users[1]))
    );
    assert!(says[1].get("notes").is_none() && says[2]["notes"].is_string());
}

#[tokio::test]
async fn each_usage_frame_is_a_model_call_row_and_the_last_is_the_turns() {
    let c = TurnCtx::new("usage").await;
    let all = ["input", "output", "cache_read", "cache_write"];
    let failed = json!({"type": "usage", "model": "test-model", "measured": true, "provided": all, "prompt_tokens": 135,
        "input": 100, "output": 20, "cache_read": 30, "cache_write": 5, "cost": 0.01, "started_at": 1_767_225_600_000_u64,
        "duration_ms": 1500, "first_token_ms": 300, "failed": true});
    let answered = json!({"type": "usage", "model": "test-model", "measured": true, "provided": all, "prompt_tokens": 10,
        "input": 10, "output": 2, "cache_read": 0, "cache_write": 0, "started_at": 1_767_225_602_000_u64,
        "duration_ms": 800, "failed": false});
    let stream = c
        .post(&sending(&[
            failed,
            json!({"type": "line", "line": assistant_line("u1", Some(1_767_225_602_000), "Done.")}),
            answered,
        ]))
        .await;
    let t = c.settled(1).await;
    let calls: Vec<(String, i64, bool, i32, Option<i32>, Value)> = c.owner
        .query("SELECT purpose, (extract(epoch FROM started_at) * 1000)::bigint, failed, duration_ms, first_token_ms, usage FROM public.model_calls WHERE turn_id = $1 AND agent_id = 'alpha' ORDER BY started_at", &[&t[0].0])
        .await.unwrap().iter().map(|r| (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4), r.get(5))).collect();
    // A cache write the engine reported stays apart from the reads, and a reported zero stays a zero.
    let last = json!({"prompt_tokens": 10, "completion_tokens": 2, "total_tokens": 12,
        "prompt_tokens_details": {"cached_tokens": 0, "cache_write_tokens": 0}});
    assert_eq!(
        calls,
        [
            (
                "turn".into(),
                1_767_225_600_000,
                true,
                1500,
                Some(300),
                json!({"prompt_tokens": 135, "completion_tokens": 20, "total_tokens": 155,
                    "prompt_tokens_details": {"cached_tokens": 30, "cache_write_tokens": 5}, "cost": 0.01})
            ),
            (
                "turn".into(),
                1_767_225_602_000,
                false,
                800,
                None,
                last.clone()
            ),
        ]
    );
    let usage: Value = c
        .scalar(
            "SELECT usage FROM talk.turns WHERE turn_id = $1",
            &[&t[0].0],
        )
        .await;
    assert_eq!(usage, last);
    assert_eq!(
        stream.iter().find(|(e, _)| e == "run.completed").unwrap().1["usage"],
        last
    );
}

#[tokio::test]
async fn an_answer_streams_in_bubbles_named_as_their_rows() {
    let c = TurnCtx::new("bubbles").await;
    let at = 1_767_225_600_000_u64;
    let piece = |text: &str| json!({"type": "piece", "answer": at.to_string(), "text": text});
    let stream = c
        .post(&sending(&[
            piece("One.\n\nT"),
            piece("wo."),
            json!({"type": "line", "line": assistant_line("b1", Some(at), "One.\n\nTwo.")}),
        ]))
        .await;
    let conv: Uuid = c
        .scalar(
            "SELECT conversation_id FROM talk.conversations WHERE agent_id = 'alpha'",
            &[],
        )
        .await;
    let ids: Vec<String> = (0..2)
        .map(|b| format!("agent:alpha:{}:{at}:{b}", conv.simple()))
        .collect();
    let started: Vec<&str> = stream
        .iter()
        .filter(|(e, _)| e == "message.started")
        .map(|(_, d)| d["message"]["id"].as_str().unwrap())
        .collect();
    assert_eq!(started, ids, "{stream:?}");
    let first_delta = stream
        .iter()
        .position(|(e, _)| e == "assistant.delta")
        .unwrap();
    let first_completed = stream
        .iter()
        .position(|(e, _)| e == "assistant.completed")
        .unwrap();
    assert!(
        first_delta < first_completed,
        "the text streams before the turn ends: {stream:?}"
    );
    let streamed: Vec<(String, String)> = stream
        .iter()
        .filter(|(e, _)| e == "assistant.completed")
        .map(|(_, d)| {
            (
                d["message_id"].as_str().unwrap().into(),
                d["content"].as_str().unwrap().into(),
            )
        })
        .collect();
    let hist = c.history().await;
    let shown: Vec<(String, String)> = hist["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["role"] == "assistant")
        .map(|m| {
            (
                m["id"].as_str().unwrap().into(),
                m["content"].as_str().unwrap().into(),
            )
        })
        .collect();
    let expected = vec![
        (ids[0].clone(), "One.".into()),
        (ids[1].clone(), "Two.".into()),
    ];
    assert_eq!(streamed, expected);
    assert_eq!(shown, expected, "{hist}");
}

async fn scripted(name: &str, turns_val: Value) -> (String, usize) {
    let c = TurnCtx::new(name).await;
    c.post(&format!("script:{turns_val}")).await;
    let retries = c.of("retry").len();
    let (turn, state) = c.settled(1).await.remove(0);
    assert_eq!(state, "failed");
    let error = c
        .scalar("SELECT error FROM talk.turns WHERE turn_id = $1", &[&turn])
        .await;
    (error, retries)
}

#[tokio::test]
async fn a_failure_that_is_no_model_calls_is_not_retried_and_keeps_its_text() {
    let failed = json!({"type": "settled", "says": 1, "outcome": "failed", "error": {"message": "no key for the model", "model_call": false}});
    let (error, retries) = scripted("no_call", json!([[failed]])).await;
    assert_eq!((retries, error.as_str()), (0, "no key for the model"));
}

#[tokio::test]
async fn a_call_that_keeps_failing_is_attempted_three_times() {
    let (_, retries) = scripted(
        "spent",
        json!([[busy_frame()], [busy_frame()], [busy_frame()]]),
    )
    .await;
    assert_eq!(retries, 2);
}

#[tokio::test]
async fn a_failed_call_that_already_wrote_text_is_not_asked_again() {
    let frames = json!([
        {"type": "piece", "answer": "1", "text": "The build"},
        {"type": "usage", "model": "test-model", "input": 1, "output": 1, "cache_read": 0, "cache_write": 0, "started_at": 1, "duration_ms": 2, "failed": true},
        busy_frame(),
    ]);
    let (_, retries) = scripted("heard", json!([frames])).await;
    assert_eq!(retries, 0);
}

#[tokio::test]
async fn a_call_made_by_the_turns_last_words_stays_with_them() {
    let c = TurnCtx::new("tool_last_words").await;
    let said_and_called = json!({"type": "message", "id": "t1", "message": {"role": "assistant", "timestamp": 2, "content": [
        {"type": "text", "text": "Looking."},
        {"type": "toolCall", "id": "f-1", "name": "read", "arguments": {"path": "plan.md"}},
    ]}});
    c.post(&sending(&[
        json!({"type": "line", "line": assistant_line("t0", Some(1), "First.")}),
        line_frame(said_and_called),
        json!({"type": "line", "line": result_line("r1", "f-1", "read", false)}),
    ]))
    .await;
    // The turn ends on a call, not a reply, so its message gets the one extra turn (lina#599).
    c.settled(2).await;
    let hist = c.history().await;
    let steps = |text: &str| {
        hist["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["content"] == text)
            .unwrap_or_else(|| panic!("{hist}"))
            .get("tools")
            .map(|t| {
                t.as_array()
                    .unwrap()
                    .iter()
                    .map(|t| t["call_id"].as_str().unwrap().to_owned())
                    .collect::<Vec<_>>()
            })
    };
    assert_eq!(steps("Looking."), Some(vec!["f-1".to_owned()]), "{hist}");
    assert_eq!(steps("First."), None, "{hist}");
}

#[tokio::test]
async fn a_search_and_a_page_read_keep_what_they_found_with_the_step() {
    let c = TurnCtx::new("tool_found").await;
    let calls = json!({"type": "message", "id": "t1", "message": {"role": "assistant", "timestamp": 1, "content": [
        {"type": "toolCall", "id": "s-1", "name": "web_search", "arguments": {"query": "quiet keyboards"}},
        {"type": "toolCall", "id": "p-1", "name": "read", "arguments": {"path": "https://example.com/k"}},
        {"type": "toolCall", "id": "p-2", "name": "read", "arguments": {"path": "https://example.org/a"}},
        {"type": "toolCall", "id": "s-2", "name": "web_search", "arguments": {"query": "nothing"}},
        {"type": "toolCall", "id": "f-1", "name": "read", "arguments": {"path": "plan.md"}},
    ]}});
    let result = |id: &str, call: &str, tool: &str, details: Value, error: bool| {
        json!({"type": "line", "line": json!({"type": "message", "id": id, "message": {"role": "toolResult", "toolCallId": call,
            "toolName": tool, "content": [{"type": "text", "text": "the full result"}], "details": details, "isError": error}}).to_string()})
    };
    let sources: Vec<Value> = (1..=4)
        .map(|i| json!({"title": format!("Keyboard {i}"), "url": format!("https://shop{i}.example/k"), "snippet": "what the page says"}))
        .collect();
    let mut sources = sources;
    // A parameter after the secret one: the typed words are masked on the way in, and a masked value runs up to the next delimiter.
    sources[0]["url"] = json!("https://owner:secret@shop1.example/k?access_token=secret&n=1");
    let stream = c
        .post(&sending(&[
            line_frame(calls),
            result("r1", "s-1", "web_search", json!({"response": {"sources": sources}}), false),
            result("r2", "p-1", "read", json!({"kind": "url", "url": "https://example.com/k", "finalUrl": "https://www.example.com/keyboards"}), false),
            result("r2b", "p-2", "read", json!({"kind": "url", "url": "https://example.org/a", "finalUrl": "https://example.org/a/"}), false),
            result("r3", "s-2", "web_search", json!({"response": {"sources": [{"title": "Never shown", "url": "https://x.example/"}]}}), true),
            result("r4", "f-1", "read", json!({"kind": "file"}), false),
            json!({"type": "line", "line": assistant_line("t2", Some(2), "Found three.")}),
        ]))
        .await;
    let pages = |found: &Value| -> Vec<(Option<String>, String)> {
        assert_eq!(found["trust"], "untrusted", "{found}");
        found["pages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| {
                (
                    p["title"].as_str().map(str::to_owned),
                    p["url"].as_str().unwrap().to_owned(),
                )
            })
            .collect()
    };
    let searched = vec![
        (
            Some("Keyboard 1".to_owned()),
            "https://***:***@shop1.example/k?access_token=***&n=1".to_owned(),
        ),
        (
            Some("Keyboard 2".to_owned()),
            "https://shop2.example/k".to_owned(),
        ),
        (
            Some("Keyboard 3".to_owned()),
            "https://shop3.example/k".to_owned(),
        ),
    ];
    // A page read has no title: it keeps where a redirect took it, and nothing when it landed where it asked.
    let read = vec![(None, "https://www.example.com/keyboards".to_owned())];
    let ended = |call: &str| {
        stream
            .iter()
            .find(|(e, d)| e.starts_with("tool.") && e != "tool.started" && d["call_id"] == call)
            .map(|(_, d)| d.clone())
            .unwrap_or_else(|| panic!("{stream:?}"))
    };
    let started: Vec<(&str, &str)> = stream
        .iter()
        .filter(|(e, _)| e == "tool.started")
        .map(|(_, d)| (d["call_id"].as_str().unwrap(), d["step"].as_str().unwrap()))
        .collect();
    assert_eq!(
        started,
        [
            ("s-1", "searching_the_web"),
            ("p-1", "reading_a_page"),
            ("p-2", "reading_a_page"),
            ("s-2", "searching_the_web"),
            ("f-1", "reading_a_file")
        ],
        "{stream:?}"
    );
    assert_eq!(pages(&ended("s-1")["found"]), searched);
    assert_eq!(pages(&ended("p-1")["found"]), read);
    assert!(
        ["p-2", "s-2", "f-1"]
            .iter()
            .all(|call| ended(call).get("found").is_none()),
        "{stream:?}"
    );

    c.settled(1).await;
    let hist = c.history().await;
    let reply = hist["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["content"] == "Found three.")
        .unwrap_or_else(|| panic!("{hist}"));
    let tools = reply["tools"]
        .as_array()
        .unwrap_or_else(|| panic!("{reply}"));
    let kept = |call: &str| {
        tools
            .iter()
            .find(|t| t["call_id"] == call)
            .unwrap_or_else(|| panic!("{reply}"))
    };
    assert_eq!(pages(&kept("s-1")["found"]), searched);
    assert_eq!(pages(&kept("p-1")["found"]), read);
    assert!(
        ["p-2", "s-2", "f-1"]
            .iter()
            .all(|call| kept(call).get("found").is_none()),
        "{reply}"
    );
    // The full result stays in the tool's row, where the model's context is read from.
    let rows: Vec<String> = c
        .owner
        .query(
            "SELECT content FROM talk.messages WHERE role = 'tool' ORDER BY message_id",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert_eq!(rows, ["the full result"; 5]);
}

#[tokio::test]
async fn each_card_answer_survives_reopening_and_only_the_current_one_grants() {
    let mut c = TurnCtx::new("approval_answers").await;
    c.core.terminate();
    let args = crate::server::owner_args(&c.stand_in.home);
    c.core = c.stand_in.core(
        &c.database,
        &c.magpie,
        &args.iter().map(String::as_str).collect::<Vec<_>>(),
    );
    c.post(&awaiting(&json!([command(
        "question",
        "chmod 777 synthetic-path"
    )])))
    .await;
    let card = &c.on_person().await[0];
    let id = card["id"].as_str().unwrap();
    let url = format!("{}/goals/items/{id}", api(&c.core));
    let request = |action: &str| {
        client()
            .post(format!("{url}/{action}"))
            .header("x-forwarded-for", crate::server::OWNER_ADDRESS)
    };
    let mut answers = Vec::new();
    for (i, choice) in ["approve", "reject", "approve"].iter().enumerate() {
        if i > 0 {
            assert_eq!(exchange(request("reopen")).await.0, 200);
            let active:i64 = c.scalar("SELECT count(*) FROM permissions.call_grants WHERE revoked_at IS NULL AND used_at IS NULL", &[]).await;
            assert_eq!(active, 0);
        }
        c.stand_in
            .next(&[answer_frame(&format!("reply-{i}"), None, "Noted.")]);
        assert_eq!(
            exchange(request("answer").json(&json!({"option":choice})))
                .await
                .0,
            200
        );
        let turns = c.settled(i + 2).await;
        let native: Value = c
            .scalar(
                "SELECT native FROM talk.messages WHERE turn_id=$1 AND role='user'",
                &[&turns[i + 1].0],
            )
            .await;
        assert_eq!(native["answers"], id);
        let answer = native["approval_answer_id"]
            .as_i64()
            .expect("the follow-up identifies this answer");
        assert!(!answers.contains(&answer));
        answers.push(answer);
        let active:Option<i64> = c.scalar("SELECT max(answer_id) FROM permissions.call_grants WHERE revoked_at IS NULL AND used_at IS NULL", &[]).await;
        assert_eq!(active, (*choice == "approve").then_some(answer));
    }
    c.core.terminate();
    c.core = c.stand_in.core(
        &c.database,
        &c.magpie,
        &args.iter().map(String::as_str).collect::<Vec<_>>(),
    );
    let rows = c.owner.query("SELECT decision_id,choice,evidence,what FROM permissions.decisions WHERE kind='approval_answer' ORDER BY decision_id", &[]).await.unwrap();
    assert_eq!(rows.len(), 3);
    for (i, row) in rows.iter().enumerate() {
        assert_eq!(row.get::<_, i64>(0), answers[i]);
        assert_eq!(row.get::<_, &str>(1), ["approve", "reject", "approve"][i]);
        let evidence: Value = row.get(2);
        assert_eq!(evidence["card"], id);
        assert_eq!(evidence["method"], "button");
        assert_eq!(evidence["by"]["device"], "phone");
        assert_eq!(evidence["request_turn"], c.turns().await[0].0.to_string());
        assert!(!evidence.to_string().contains("synthetic-path"));
        assert!(!row.get::<_, &str>(3).contains("synthetic-path"));
    }
    assert_eq!(
        c.scalar::<i64>(
            "SELECT count(*) FROM permissions.standing_decisions WHERE kind='approval_answer'",
            &[]
        )
        .await,
        0
    );
}

#[tokio::test]
async fn a_rejected_legacy_approval_stays_revoked_until_a_fresh_yes_after_restart() {
    use lina_core::store::{AgentId, Store};
    use lina_core::talk::take_approval;

    let mut c = TurnCtx::new("legacy_approval").await;
    c.core.terminate();
    let args = crate::server::owner_args(&c.stand_in.home);
    let flags = args.iter().map(String::as_str).collect::<Vec<_>>();
    c.core = c.stand_in.core(&c.database, &c.magpie, &flags);
    c.post(&awaiting(&json!([command(
        "question",
        "chmod 777 synthetic-path"
    )])))
    .await;
    let card = &c.on_person().await[0];
    let id = card["id"].as_str().unwrap();
    let row = c.owner.query_one(
        "WITH approved AS (
            UPDATE goals.todos SET state='done', answer='approve', ended_by='person'
            WHERE todo_id=$1 RETURNING keeper, once_key, what)
         INSERT INTO permissions.call_grants(agent_id,conversation_id,content_version,summary)
         SELECT keeper,split_part(once_key,':',2)::uuid,split_part(once_key,':',4),what FROM approved
         RETURNING conversation_id,content_version,summary",
        &[&Uuid::parse_str(id).unwrap()],
    ).await.unwrap();
    let (conv, version, summary): (Uuid, &str, &str) = (row.get(0), row.get(1), row.get(2));
    for (i, choice) in ["reject", "approve"].into_iter().enumerate() {
        let request = |action: &str| {
            client()
                .post(format!("{}/goals/items/{id}/{action}", api(&c.core)))
                .header("x-forwarded-for", crate::server::OWNER_ADDRESS)
        };
        assert_eq!(exchange(request("reopen")).await.0, 200);
        c.stand_in
            .next(&[answer_frame(&format!("reply-{i}"), None, "Noted.")]);
        let answer = request("answer").json(&json!({"option":choice}));
        assert_eq!(exchange(answer).await.0, 200);
        c.settled(i + 2).await;
        c.core.terminate();
        c.core = c.stand_in.core(&c.database, &c.magpie, &flags);
        let store = Store::connect(&c.database.app_dsn(), 1).await.unwrap();
        store
            .scoped(&AgentId::new("alpha"), async |tx| {
                assert_eq!(
                    take_approval(tx, conv, version, summary, None).await?,
                    choice == "approve"
                );
                assert!(!take_approval(tx, conv, version, summary, None).await?);
                Ok(())
            })
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn approval_interruption_before_use_revokes_the_answer() {
    let mut c = TurnCtx::new("stop_before_use").await;
    c.core.terminate();
    let args = crate::server::owner_args(&c.stand_in.home);
    c.core = c.stand_in.core(
        &c.database,
        &c.magpie,
        &args.iter().map(String::as_str).collect::<Vec<_>>(),
    );
    c.post(&awaiting(&json!([command(
        "original",
        "chmod 777 synthetic-path"
    )])))
    .await;
    let cards = c.on_person().await;
    let id = cards[0]["id"].as_str().unwrap();
    let url = format!("{}/goals/items/{id}/answer", api(&c.core));
    c.stand_in.next(&[
        json!({"type":"wait","for":"stop"}),
        json!({"type":"settled","says":1,"outcome":"stopped"}),
    ]);
    assert_eq!(
        exchange(
            client()
                .post(&url)
                .header("x-forwarded-for", crate::server::OWNER_ADDRESS)
                .json(&json!({"option":"approve"}))
        )
        .await
        .0,
        200
    );
    wait_until("answer reached the engine", async || {
        (c.of("say").len() >= 2).then_some(())
    })
    .await;
    let stop = client()
        .post(format!("{}/alpha/talk/stop", c.core.agents))
        .header("x-lina-token", TOKEN)
        .header("x-forwarded-for", crate::server::OWNER_ADDRESS)
        .send()
        .await
        .unwrap();
    assert_eq!(stop.status(), 204);
    assert_eq!(c.settled(2).await[1].1, "interrupted");
    assert!(c.scalar::<bool>("SELECT used_at IS NULL AND revoked_at IS NOT NULL AND answer_id IS NOT NULL FROM permissions.call_grants",&[]).await);
    assert_eq!(c.scalar::<i64>("SELECT count(*) FROM permissions.decisions WHERE kind='approval_answer' AND choice='approve'",&[]).await,1);
}

#[tokio::test]
async fn approval_ref_must_match_the_current_registered_answer() {
    use lina_core::permissions::ApprovalRef;
    use lina_core::store::{AgentId, Store};
    use lina_core::talk::{interrupt_approval, take_approval};
    let mut c = TurnCtx::new("bound_answer").await;
    c.core.terminate();
    let args = crate::server::owner_args(&c.stand_in.home);
    c.core = c.stand_in.core(
        &c.database,
        &c.magpie,
        &args.iter().map(String::as_str).collect::<Vec<_>>(),
    );
    c.post(&awaiting(&json!([command(
        "question",
        "chmod 777 synthetic-path"
    )])))
    .await;
    let card = &c.on_person().await[0];
    let id = card["id"].as_str().unwrap();
    let card_id = Uuid::parse_str(id).unwrap();
    let url = format!("{}/goals/items/{id}", api(&c.core));
    let request = |a: &str| {
        client()
            .post(format!("{url}/{a}"))
            .header("x-forwarded-for", crate::server::OWNER_ADDRESS)
    };
    c.owner.execute("UPDATE goals.todos SET approval=approval || jsonb_build_object('code','delete_for_good','data',jsonb_build_object('action','forget','scope','page_and_history')) WHERE todo_id=$1", &[&card_id]).await.unwrap();
    let store = Store::connect(&c.database.app_dsn(), 1).await.unwrap();
    let agent = AgentId::new("alpha");
    let mut previous = None;
    for (i, choice) in ["approve", "reject", "approve"].into_iter().enumerate() {
        if i > 0 {
            assert_eq!(exchange(request("reopen")).await.0, 200);
        }
        c.stand_in
            .next(&[answer_frame(&format!("reply-{i}"), None, "Noted.")]);
        let (status, body) = exchange(request("answer").json(&json!({"option":choice}))).await;
        assert_eq!(status, 200, "{body}");
        let turns = c.settled(i + 2).await;
        let turn = turns[i + 1].0;
        let answer_id:i64=c.scalar("SELECT (native->>'approval_answer_id')::bigint FROM talk.messages WHERE turn_id=$1 AND role='user'",&[&turn]).await;
        let current = ApprovalRef {
            answer_id,
            card_id,
            request_turn: turns[0].0,
        };
        store
            .scoped(&AgentId::new("other"), async |tx| {
                assert!(
                    tx.query_opt(
                        "SELECT decision_id FROM permissions.decisions WHERE decision_id=$1",
                        &[&answer_id]
                    )
                    .await?
                    .is_none()
                );
                Ok(())
            })
            .await
            .unwrap();
        store.scoped(&agent,async |tx| {
            let row=tx.query_one("SELECT conversation_id,content_version,summary FROM permissions.call_grants",&[]).await?;
            let (conv,version,stored):(Uuid,&str,&str)=(row.get(0),row.get(1),row.get(2));
            let summary=card["title"].as_str().unwrap();
            assert_ne!(summary,stored);
            assert!(!take_approval(tx,conv,version,stored,None).await?);
            for reference in [None,previous, Some(ApprovalRef{card_id:Uuid::new_v4(),..current}),Some(ApprovalRef{request_turn:Uuid::new_v4(),..current})]{
                assert!(!take_approval(tx,conv,version,summary,reference).await?);
            }
            assert!(!take_approval(tx,conv,"changed",summary,Some(current)).await?);
            assert!(!take_approval(tx,conv,version,"changed",Some(current)).await?);
            if choice=="reject" { assert!(!take_approval(tx,conv,version,summary,Some(current)).await?); return Ok(()); }
            tx.batch_execute("SAVEPOINT apply_answer").await?;
            assert!(take_approval(tx,conv,version,summary,Some(current)).await?);
            assert!(!take_approval(tx,conv,version,summary,Some(current)).await?);
            tx.batch_execute("ROLLBACK TO SAVEPOINT apply_answer").await?;
            if i==2 {
                interrupt_approval(tx,turn).await?;
                assert!(!take_approval(tx,conv,version,summary,Some(current)).await?);
                tx.batch_execute("ROLLBACK TO SAVEPOINT apply_answer").await?;
                assert!(take_approval(tx,conv,version,summary,Some(current)).await?);
            }
            Ok(())
        }).await.unwrap();
        if choice == "approve" {
            previous = Some(current);
        }
    }
    assert_eq!(
        c.scalar::<i64>(
            "SELECT count(*) FROM permissions.call_grants WHERE used_at IS NOT NULL",
            &[]
        )
        .await,
        1
    );
}

#[tokio::test]
async fn forget_tool_obeys_a_korean_command_and_refuses_what_is_not_one() {
    let c = TurnCtx::new("ko-forget").await;
    let line: i64 = c
        .scalar(
            "INSERT INTO memory.lines(agent_id,at,grade,text,who)
             VALUES ('*',current_date,'owner','파란 난초를 키운다.','person:owner') RETURNING line_id",
            &[],
        )
        .await;
    let line_ref = format!("line:{line}");
    for (id, words, left) in [
        ("negated", format!("{line_ref} 잊지 마"), 1_i64),
        ("quoted", format!("\"{line_ref} 잊어줘\""), 1),
        ("asked", format!("{line_ref} 언제 지웠어?"), 1),
        ("command", format!("{line_ref} 잊어줘"), 0),
    ] {
        c.stand_in.next(&[
            tool_call(id, "forget", json!({"refs": [line_ref]})),
            answer_frame(id, None, "ok"),
        ]);
        c.post(&words).await;
        let kept: i64 = c
            .scalar(
                "SELECT count(*) FROM memory.lines WHERE line_id = $1",
                &[&line],
            )
            .await;
        assert_eq!(kept, left, "{words}: {}", c.answer(id));
    }
}

/// The three fields in which `forget` reports what is left, each filled and empty (docs/core/pages.md).
#[tokio::test]
async fn forget_reports_what_is_left_and_nothing_where_nothing_is() {
    // The parts of `pending` a report names, by the word that tells each from the others.
    let pending = |report: &Value| -> Vec<&str> {
        let texts = report["pending"].as_array().cloned().unwrap_or_default();
        texts
            .iter()
            .map(|text| {
                let text = text.as_str().unwrap();
                [
                    ("session", "25 hours"),
                    ("tool result", "30 days"),
                    ("backup", "30 days"),
                    ("Brain", "queued"),
                ]
                .iter()
                .find(|(what, when)| text.contains(what) && text.contains(when))
                .unwrap_or_else(|| panic!("{text}"))
                .0
            })
            .collect()
    };
    let everywhere = ["session", "tool result", "backup"];
    let forget = async |c: &TurnCtx, id: &str, words: &str, refs: &[&str]| -> Value {
        c.stand_in.next(&[
            tool_call(id, "forget", json!({"refs": refs})),
            answer_frame(id, None, "ok"),
        ]);
        c.post(words).await;
        line_chain::parsed(&c.stand_in, id)
    };
    let outside = |report: &Value| {
        let text = report["outside_control"].as_str().unwrap_or_default();
        text.contains("model provider") && text.contains("another person")
    };

    let c = TurnCtx::with_server("forget_report", &[], |root| {
        let brain = root.join("forge/brain.git");
        let made = std::process::Command::new("git")
            .args(["init", "--quiet", "--bare", "--initial-branch=main"])
            .arg(&brain)
            .status()
            .unwrap();
        assert!(made.success());
        vec![
            "--forge".to_owned(),
            format!("file://{}/{{repo}}.git", root.join("forge").display()),
        ]
    })
    .await;
    let mut told = Vec::new();
    for (id, said) in [("kiln", "My kiln is blue."), ("wheel", "My wheel is red.")] {
        c.stand_in.next(&[answer_frame(id, None, "Noted.")]);
        c.post(said).await;
        let uid: String = c
            .scalar(
                "SELECT uid FROM talk.messages WHERE speaker = 'owner' ORDER BY message_id DESC LIMIT 1",
                &[],
            )
            .await;
        let line: i64 = c
            .scalar(
                "WITH line AS (
                    INSERT INTO memory.lines (agent_id, at, grade, text, who)
                    VALUES ('*', current_date, 'owner', $1, 'person:owner') RETURNING line_id
                 ) INSERT INTO memory.line_sources (line_id, message_id, agent_id)
                 SELECT line_id, message_id, '*' FROM line, talk.messages WHERE uid = $2 RETURNING line_id",
                &[&said, &uid],
            )
            .await;
        told.push((format!("line:{line}"), format!("msg:{uid}")));
    }
    let [(kiln, kiln_said), (wheel, wheel_said)] = &told[..] else {
        unreachable!()
    };

    // The message a forgotten line came from is kept, and the report says so.
    let report = forget(&c, "f-line", &format!("Forget {kiln}"), &[kiln]).await;
    assert_eq!(report["forgotten"], json!([kiln]), "{report}");
    assert_eq!(report["still_kept"], json!([kiln_said]), "{report}");
    assert_eq!(pending(&report), everywhere, "{report}");
    assert!(outside(&report), "{report}");

    // With its message forgotten too, nothing is kept.
    let words = format!("Forget {wheel} and {wheel_said}");
    let report = forget(&c, "f-both", &words, &[wheel, wheel_said]).await;
    assert_eq!(report["forgotten"], json!([wheel, wheel_said]), "{report}");
    assert!(report["still_kept"].is_null(), "{report}");
    assert_eq!(pending(&report), everywhere, "{report}");

    // Nothing was removed this time, so nothing waits to be cleaned up.
    let report = forget(&c, "f-again", &format!("Forget {wheel}"), &[wheel]).await;
    assert_eq!(report["already_forgotten"], json!([wheel]), "{report}");
    assert!(report["pending"].is_null(), "{report}");

    // A refused request erases nothing and reports nothing.
    let report = forget(&c, "f-asked", &format!("What is {kiln}?"), &[kiln]).await;
    assert!(report["error"].is_string(), "{report}");
    for field in ["still_kept", "pending", "outside_control"] {
        assert!(report[field].is_null(), "{field}: {report}");
    }

    // A page of a Brain this core does not reach stays there until its removal can run.
    let c = TurnCtx::new("forget_report_page").await;
    c.owner
        .batch_execute(
            "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth, path)
             VALUES ('glaze', '*', 'concept', 'Glaze', 'Cobalt.', 'concepts/glaze.md')",
        )
        .await
        .unwrap();
    let report = forget(&c, "f-page", "Forget page:glaze", &["page:glaze"]).await;
    assert_eq!(report["forgotten"], json!(["page:glaze"]), "{report}");
    assert!(report["still_kept"].is_null(), "{report}");
    let with_brain = [&everywhere[..], &["Brain"]].concat();
    assert_eq!(pending(&report), with_brain, "{report}");
}

#[tokio::test]
async fn an_engine_error_logs_sanitized_detail_and_hides_it_from_the_person() {
    let name_marker = "engine_err_name_marker";
    let msg_marker = "engine_err_msg_marker";
    let secret = format!("sk-{}", "a".repeat(36));
    let url_secret = "https://alice:TopSecretPass99@db.example.invalid/app";
    let message =
        format!("{msg_marker}\nline2\t\x07\x1b[31m {secret} {url_secret} password=InlinePass99");
    let name = format!("{name_marker}\n\x07extra");
    let err_frame = json!({"type": "error", "name": name, "message": message});

    let c = TurnCtx::new("engine_error_log").await;
    c.stand_in.next(&[err_frame]);
    let events = c.post("Trigger error.").await;
    let (turn, state) = c.settled(1).await.remove(0);
    assert_eq!(state, "failed");

    let error_events: Vec<&Value> = events
        .iter()
        .filter(|(ev, _)| ev == "error")
        .map(|(_, data)| data)
        .collect();
    assert_eq!(error_events.len(), 1, "{events:?}");
    assert_eq!(error_events[0]["cause"], "ended_early");

    let db_error: String = c
        .scalar("SELECT error FROM talk.turns WHERE turn_id = $1", &[&turn])
        .await;
    assert!(
        db_error.contains(name_marker),
        "turn error missing name marker: {db_error:?}"
    );
    assert!(
        db_error.contains(msg_marker),
        "turn error missing message marker: {db_error:?}"
    );
    assert!(
        !db_error.chars().any(char::is_control),
        "turn error has control chars: {db_error:?}"
    );
    for leaked in [
        secret.as_str(),
        &secret[..16],
        "TopSecretPass99",
        "InlinePass99",
    ] {
        assert!(
            !db_error.contains(leaked),
            "turn error leaked {leaked:?}: {db_error:?}"
        );
    }

    c.core.logged("failed on the engine (ended_early)").await;
    let logged: Vec<String> = c
        .core
        .stderr()
        .into_iter()
        .filter(|line| line.contains("failed on the engine (ended_early)"))
        .collect();
    assert_eq!(logged.len(), 1, "{logged:?}");
    let line = &logged[0];
    assert!(line.contains(name_marker), "{line:?}");
    assert!(line.contains(msg_marker), "{line:?}");
    assert!(!line.chars().any(char::is_control), "{line:?}");
    for leaked in [
        secret.as_str(),
        &secret[..16],
        "TopSecretPass99",
        "InlinePass99",
    ] {
        assert!(!line.contains(leaked), "log leaked {leaked:?}: {line:?}");
    }

    // Nothing from the engine error reaches the person's stream, conversation, or notices.
    let stream_text = format!("{events:?}");
    let hist_text = c.history().await.to_string();
    let (status, notices_body) = exchange(client().get(format!("{}/notices", api(&c.core)))).await;
    assert_eq!(status, 200);
    let notices_text = notices_body.to_string();
    let notice_rows: Vec<String> = c
        .col(
            "SELECT coalesce(sentence, '') || ' ' || coalesce(data::text, '') FROM talk.notices",
            &[],
        )
        .await;
    let outgoing_rows: Vec<String> = c
        .col(
            "SELECT coalesce(title, '') || ' ' || coalesce(body, '') FROM public.outgoing",
            &[],
        )
        .await;
    let forbidden_person = [
        name_marker,
        msg_marker,
        secret.as_str(),
        "TopSecretPass99",
        "InlinePass99",
    ];
    for text in [
        stream_text.as_str(),
        hist_text.as_str(),
        notices_text.as_str(),
    ]
    .into_iter()
    .chain(notice_rows.iter().map(String::as_str))
    .chain(outgoing_rows.iter().map(String::as_str))
    {
        for needle in forbidden_person {
            assert!(
                !text.contains(needle),
                "person-visible text leaked {needle:?}: {text}"
            );
        }
    }

    let msg_holders: Vec<String> = c.col(support::HOLDERS, &[&msg_marker]).await;
    assert_eq!(msg_holders, vec!["talk.turns.error"], "{msg_holders:?}");
    for needle in [
        secret.as_str(),
        &secret[..16],
        "TopSecretPass99",
        "InlinePass99",
    ] {
        let holders: Vec<String> = c.col(support::HOLDERS, &[&needle]).await;
        assert!(
            holders.is_empty(),
            "database still holds {needle:?} in {holders:?}"
        );
    }

    // Second turn: a secret standing right across the 512-char limit (500..543) is masked before cutting.
    let boundary_secret = format!("sk-{}", "b".repeat(40));
    let boundary_message = format!("{} {boundary_secret} trailing", "x".repeat(499));
    let boundary_err = json!({"type": "error", "name": "failed", "message": boundary_message});
    let from = c.core.stderr().len();
    c.stand_in.next(&[boundary_err]);
    c.post("Trigger boundary error.").await;
    let (boundary_turn, boundary_state) = c.settled(2).await.remove(1);
    assert_eq!(boundary_state, "failed");
    let boundary_db_error: String = c
        .scalar(
            "SELECT error FROM talk.turns WHERE turn_id = $1",
            &[&boundary_turn],
        )
        .await;
    c.core
        .logged_after(from, "failed on the engine (ended_early)")
        .await;
    let boundary_line = c
        .core
        .stderr()
        .into_iter()
        .skip(from)
        .find(|l| l.contains("failed on the engine (ended_early)"))
        .unwrap();
    for text in [boundary_db_error.as_str(), boundary_line.as_str()] {
        assert!(
            !text.contains(&boundary_secret)
                && !text.contains(&boundary_secret[..11])
                && !text.contains(&boundary_secret[..7]),
            "boundary secret leaked: {text:?}"
        );
        assert!(text.contains("«redacted:"), "missing mask: {text:?}");
    }
    let prefix = "the engine session ended: engine (failed): ";
    let kept_message = boundary_db_error.strip_prefix(prefix).unwrap();
    assert!(
        kept_message.chars().count() <= 512,
        "message exceeded limit: {}",
        kept_message.chars().count()
    );
    for needle in [
        boundary_secret.as_str(),
        &boundary_secret[..11],
        &boundary_secret[..7],
    ] {
        let holders: Vec<String> = c.col(support::HOLDERS, &[&needle]).await;
        assert!(
            holders.is_empty(),
            "database still holds {needle:?} in {holders:?}"
        );
    }
}

#[tokio::test]
async fn an_engine_error_masks_split_secrets_key_block_and_boundary() {
    let exact_secret = "invented-session-secret-77";
    let multiline_secret = "multiline-session\nsecret-88";
    let ctrl_secret = "ctrl-session\x07secret-99";
    let pattern_sk = format!("sk-{}", "c".repeat(36));
    let boundary_sk = format!("sk-{}", "d".repeat(40));
    let (pem_begin, pem_end) = (
        ["-----BEGIN ", "PRIVATE KEY-----"].concat(),
        ["-----END ", "PRIVATE KEY-----"].concat(),
    );
    let pem_body = "c3ludGhldGljS2V5Qm9keU1hdGVyaWFs";

    let database = support::database("engine_turn_engine_error_split_secrets");
    alpha(&database);
    let magpie = Magpie::start(Vec::new());
    let stand_in = StandIn::new("engine-turn", "engine_error_split_secrets");
    let servers = json!({
        "mcpServers": {
            "fixture": {
                "command": "true",
                "env": {
                    "EXACT_TOKEN": exact_secret,
                    "MULTILINE_TOKEN": multiline_secret,
                    "CTRL_TOKEN": ctrl_secret
                }
            }
        }
    });
    fs::write(stand_in.home.join("mcp.json"), servers.to_string()).unwrap();
    let core = stand_in.core(&database, &magpie, &[]);
    let owner = owner_client(&database).await;
    let c = TurnCtx {
        database,
        magpie,
        stand_in,
        core,
        owner,
    };
    let servers_list: &[&str] = &["fixture"];
    c.owner
        .execute(
            "UPDATE world.agents SET mcp_servers = $1 WHERE agent_id = 'alpha'",
            &[&servers_list],
        )
        .await
        .unwrap();

    let split_with = |secret: &str, sep: &str| format!("{}{sep}{}", &secret[..6], &secret[6..]);
    let name = format!("err {}", split_with(exact_secret, "\x1b"));
    let message = format!(
        "{} {} {} {} {} {} {multiline_secret} {ctrl_secret}\n{pem_begin}\n{pem_body}\n{pem_end}",
        split_with(&pattern_sk, "\0"),
        split_with(&pattern_sk, "\x1b"),
        split_with(&pattern_sk, "\x7f"),
        split_with(exact_secret, "\0"),
        split_with(exact_secret, "\x1b"),
        split_with(exact_secret, "\x7f"),
    );

    let from = c.core.stderr().len();
    c.stand_in
        .next(&[json!({"type": "error", "name": name, "message": message})]);
    c.post("Trigger split secret error.").await;
    let (turn, state) = c.settled(1).await.remove(0);
    assert_eq!(state, "failed");

    let db_error: String = c
        .scalar("SELECT error FROM talk.turns WHERE turn_id = $1", &[&turn])
        .await;
    c.core
        .logged_after(from, "failed on the engine (ended_early)")
        .await;
    let line = c
        .core
        .stderr()
        .into_iter()
        .skip(from)
        .find(|l| l.contains("failed on the engine (ended_early)"))
        .unwrap();

    let forbidden = [
        pattern_sk.as_str(),
        &pattern_sk[..12],
        &pattern_sk[..7],
        exact_secret,
        "multiline-session",
        "secret-88",
        "ctrl-session",
        "secret-99",
        pem_body,
    ];
    for text in [db_error.as_str(), line.as_str()] {
        assert!(!text.chars().any(char::is_control), "ctrl leaked: {text:?}");
        assert!(text.contains("«redacted"), "missing mask: {text:?}");
        assert!(
            text.contains("[REDACTED PRIVATE KEY]"),
            "missing key block mask: {text:?}"
        );
        for needle in forbidden {
            assert!(!text.contains(needle), "leaked {needle:?}: {text:?}");
        }
    }
    for needle in forbidden {
        let holders: Vec<String> = c.col(support::HOLDERS, &[&needle]).await;
        assert!(
            holders.is_empty(),
            "database still holds {needle:?} in {holders:?}"
        );
    }

    // Second turn: split pattern secret straddling the 512-char limit is masked before cutting.
    let split_boundary = split_with(&boundary_sk, "\x1b");
    let boundary_message = format!("{} {split_boundary} tail", "x".repeat(499));
    let from = c.core.stderr().len();
    c.stand_in
        .next(&[json!({"type": "error", "name": "failed", "message": boundary_message})]);
    c.post("Trigger split boundary error.").await;
    let (boundary_turn, boundary_state) = c.settled(2).await.remove(1);
    assert_eq!(boundary_state, "failed");

    let boundary_db_error: String = c
        .scalar(
            "SELECT error FROM talk.turns WHERE turn_id = $1",
            &[&boundary_turn],
        )
        .await;
    c.core
        .logged_after(from, "failed on the engine (ended_early)")
        .await;
    let boundary_line = c
        .core
        .stderr()
        .into_iter()
        .skip(from)
        .find(|l| l.contains("failed on the engine (ended_early)"))
        .unwrap();

    for text in [boundary_db_error.as_str(), boundary_line.as_str()] {
        assert!(!text.chars().any(char::is_control), "ctrl leaked: {text:?}");
        assert!(text.contains("«redacted:"), "missing mask: {text:?}");
        for needle in [boundary_sk.as_str(), &boundary_sk[..11], &boundary_sk[..7]] {
            assert!(
                !text.contains(needle),
                "boundary secret leaked {needle:?}: {text:?}"
            );
        }
    }
    let kept_message = boundary_db_error
        .strip_prefix("the engine session ended: engine (failed): ")
        .unwrap();
    assert!(
        kept_message.chars().count() <= 512,
        "message exceeded limit: {}",
        kept_message.chars().count()
    );
    for needle in [boundary_sk.as_str(), &boundary_sk[..11], &boundary_sk[..7]] {
        let holders: Vec<String> = c.col(support::HOLDERS, &[&needle]).await;
        assert!(
            holders.is_empty(),
            "database still holds {needle:?} in {holders:?}"
        );
    }
}
