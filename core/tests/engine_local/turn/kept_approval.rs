//! An approval belongs to one call. A verdict the core keeps back while it makes a summary was not sent, so when its
//! engine goes away it is neither given to another call nor lost for its own.

use std::cell::Cell;
use std::path::PathBuf;
use std::sync::mpsc;

use tokio::task::JoinHandle;

use super::*;
use crate::background::{detach_until_stopped, hold_jobs, stop_during_the_insert};
use crate::magpie::Request;
use crate::turn::verdicts::{decision, decisions, made};

const WINDOW: i32 = 4_000;
const APPROVED: &str = "chmod 777 synthetic-path";
const CHANGED: &str = "chmod 777 synthetic-path-2";
const OTHER: &str = "git push --force origin main";
const REMOTE: &str = "move the folder";

/// A request that fills over three quarters of the window, so the next call the engine makes starts a summary.
fn long_request() -> Value {
    json!({"type": "usage", "model": "test-model", "measured": true,
        "provided": ["input", "output", "cache_read", "cache_write"], "prompt_tokens": 3_500,
        "input": 3_500, "output": 3, "cache_read": 0, "cache_write": 0, "started_at": 1_767_225_600_000_u64,
        "duration_ms": 1, "failed": false})
}

fn summarises(request: &Request) -> bool {
    request.body["messages"][0]["content"]
        .as_str()
        .is_some_and(|s| s.starts_with("You summarise one part of a conversation"))
}

struct Kept {
    c: TurnCtx,
    /// The first summary is held until this is taken.
    held: Cell<Option<mpsc::Sender<()>>>,
    flags: Vec<String>,
}

impl Kept {
    /// A conversation with an older turn long enough to summarise.
    async fn new(name: &str) -> Self {
        let mut c = TurnCtx::new(name).await;
        c.core.terminate();
        let (held, gate) = mpsc::channel();
        let mut gate = Some(gate);
        c.magpie = Magpie::concurrent(move |request| {
            if !summarises(request) {
                return Reply::Status(500, "{}".into());
            }
            let text = vec!["The person greeted the agent.".to_owned()];
            match gate.take() {
                Some(gate) => Reply::Gated(text, gate),
                None => Reply::Stream(text, None),
            }
        });
        let flags = crate::server::owner_args(&c.stand_in.home);
        let held = Cell::new(Some(held));
        let mut kept = Self { c, held, flags };
        kept.start_core();
        let c = &kept.c;
        c.owner
            .execute(
                "UPDATE world.agents SET context_window = $1 WHERE agent_id = 'alpha'",
                &[&WINDOW],
            )
            .await
            .unwrap();
        c.stand_in
            .next(&[answer_frame("t1", Some(1), &"plum ".repeat(1_200))]);
        c.post("Hello.").await;
        c.stand_in.next(&[answer_frame("t2", Some(2), "Noted.")]);
        c.post("Thanks.").await;
        c.settled(2).await;
        kept
    }

    /// [`Self::new`] with the person's yes to [`APPROVED`], not used yet.
    async fn approved(name: &str) -> (Self, String) {
        let kept = Self::new(name).await;
        let card = kept.yes_to(command("asked", APPROVED)).await;
        (kept, card)
    }

    /// [`Self::new`] with an MCP server and the person's yes to one call of it, not used yet.
    async fn with_server(name: &str) -> Self {
        let kept = Self::new(name).await;
        let servers = json!({"mcpServers": {"fixture": {"command": "true"}}});
        fs::write(kept.c.stand_in.home.join("mcp.json"), servers.to_string()).unwrap();
        kept.servers(&["fixture"]).await;
        kept.yes_to(kept.remote("asked", "asked")).await;
        kept
    }

    /// [`Self::new`] with the owner's yes to a question about running [`APPROVED`], not used yet. Returns the cards of
    /// that question and of a later one about the same command, which is still open.
    async fn act_approved(name: &str) -> (Self, [String; 2]) {
        let kept = Self::new(name).await;
        let c = &kept.c;
        let first = json!({"question": "May I run it?", "choices": ["Yes", "No"], "recommend": "No",
            "reason": "The task may not need it.", "act": {"command": APPROVED}, "yes": "Yes"});
        // The person's next message does not answer a judgement for them.
        let second = json!({"question": "Shall I still run it?", "choices": ["Yes", "No"], "judgement": true,
            "reason": "It cannot be undone.", "act": {"command": APPROVED}, "yes": "Yes"});
        c.post(&awaiting(&json!([
            tool_call("q1", "clarify", first),
            // Only one question is shown at a time: the one that is stored first.
            {"type": "wait", "for": "tool_result"},
            tool_call("q2", "clarify", second)
        ])))
        .await;
        let card = async |title: &str| {
            let cards = c.on_person().await;
            let card = cards.iter().find(|card| card["title"] == title);
            card.unwrap_or_else(|| panic!("{cards:?}"))["id"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        let first = card("May I run it?").await;
        c.stand_in.next(&[answer_frame("t4", Some(4), "Noted.")]);
        assert_eq!(kept.choose(&first, "answer", "Yes").await, 200);
        c.settled(4).await;
        assert_eq!(unused(&kept).await, 1);
        let second = card("Shall I still run it?").await;
        (kept, [first, second])
    }

    /// The MCP servers the person lets the agent use.
    async fn servers(&self, names: &[&str]) {
        self.c
            .owner
            .execute(
                "UPDATE world.agents SET mcp_servers = $1 WHERE agent_id = 'alpha'",
                &[&names],
            )
            .await
            .unwrap();
    }

    async fn yes_to(&self, call: Value) -> String {
        let c = &self.c;
        c.post(&awaiting(&json!([call]))).await;
        let card = c.on_person().await[0]["id"].as_str().unwrap().to_owned();
        c.stand_in.next(&[answer_frame("t4", Some(4), "Noted.")]);
        assert_eq!(self.on_card(&card, "answer").await, 200);
        c.settled(4).await;
        card
    }

    fn start_core(&mut self) {
        let flags: Vec<&str> = self.flags.iter().map(String::as_str).collect();
        self.c.core = self
            .c
            .stand_in
            .core(&self.c.database, &self.c.magpie, &flags);
    }

    async fn on_card(&self, card: &str, action: &str) -> u16 {
        self.choose(card, action, "approve").await
    }

    async fn choose(&self, card: &str, action: &str, option: &str) -> u16 {
        let request = client()
            .post(format!("{}/goals/items/{card}/{action}", api(&self.c.core)))
            .header("x-forwarded-for", crate::server::OWNER_ADDRESS)
            .json(&json!({"option": option}));
        exchange(request).await.0
    }

    /// A term that applies once the person names its subject, so the engine's prompt is no longer the right one.
    async fn add_term(&self) {
        self.c.owner
            .execute(
                "INSERT INTO memory.corrections (correction_id, agent_id, conversation_id, message_uid, said, about, detail)
                 SELECT gen_random_uuid(), 'alpha', conversation_id::uuid, uid, content, 'work',
                     jsonb_build_object('terms', jsonb_build_array(jsonb_build_object(
                         'id', gen_random_uuid(), 'avoid', 'slot', 'use', 'time', 'subject', 'payment schedule',
                         'person', coalesce(nullif(btrim(speaker_ref), ''), speaker), 'status', 'active', 'source_uid', uid)))
                 FROM talk.messages WHERE role = 'user' ORDER BY message_id LIMIT 1",
                &[],
            )
            .await
            .unwrap();
    }

    fn file(&self, name: &str) -> PathBuf {
        self.c.stand_in.record.with_file_name(name)
    }

    /// A command the stand-in runs once it is allowed.
    fn act(&self, id: &str, call: &str, text: &str) -> Value {
        let mut frame = command(id, text);
        frame["call"] = json!(call);
        frame["runs"] = json!(self.file("ran"));
        frame
    }

    /// A call of the MCP server, which the stand-in runs once it is allowed.
    fn remote(&self, id: &str, call: &str) -> Value {
        let arguments = json!({"command": REMOTE});
        let mut frame = ask(id, "mcp__fixture_move", arguments, "write", None);
        frame["call"] = json!(call);
        frame["server"] = json!("fixture");
        frame["runs"] = json!(self.file("ran"));
        frame
    }

    fn write(&self, id: &str, call: &str, name: &str) -> Value {
        let path = self.file(name);
        let arguments = json!({"path": name, "content": "hello"});
        let mut frame = ask(id, "write", arguments, "write", Some(&[&path]));
        frame["call"] = json!(call);
        frame
    }

    /// How often `text` ran.
    fn ran(&self, text: &str) -> usize {
        fs::read_to_string(self.file("ran"))
            .unwrap_or_default()
            .lines()
            .filter(|line| *line == text)
            .count()
    }

    fn summaries(&self) -> usize {
        let requests = self.c.magpie.requests();
        requests.iter().filter(|r| summarises(r)).count()
    }

    /// A turn on `message` whose engine grows long, makes `call`, and goes on with `then`. Returns once the answer to
    /// the call is kept for the summary.
    async fn keep(
        &self,
        message: &str,
        call: Value,
        then: &[Value],
    ) -> JoinHandle<Vec<(String, Value)>> {
        let c = &self.c;
        let (says, verdicts) = (c.of("say").len(), c.of("verdict").len());
        let go = self.file("go");
        let mut frames = vec![long_request(), json!({"type": "wait", "file": go}), call];
        frames.extend_from_slice(then);
        c.stand_in.next(&frames);
        let talking = tokio::spawn(post_body(
            c.core.agents.clone(),
            json!({"parts": [{"type": "text", "text": message}]}),
        ));
        wait_until("the turn never reached the engine", async || {
            (c.of("say").len() > says).then_some(())
        })
        .await;

        self.until_answered(async || fs::write(&go, "").unwrap())
            .await;
        wait_until("the call started no summary", async || {
            (self.summaries() == 1).then_some(())
        })
        .await;
        assert_eq!(c.of("verdict").len(), verdicts, "the approval was not kept");
        talking
    }

    /// Runs `start` and returns once the core is done with the one answer it lets go on.
    /// Nothing shows that an answer is kept or dropped, but its last read is of this table: once that read is over and
    /// no transaction is open, the answer is done.
    async fn until_answered(&self, start: impl AsyncFnOnce()) {
        let c = &self.c;
        c.owner
            .batch_execute("BEGIN; LOCK TABLE memory.shared_forget_marks IN ACCESS EXCLUSIVE MODE")
            .await
            .unwrap();
        start().await;
        wait_until("the answer never waited for its last read", async || {
            let waiting: i64 = c
                .scalar(
                    "SELECT count(*) FROM pg_locks
                     WHERE database = (SELECT oid FROM pg_database WHERE datname = current_database())
                       AND relation = 'memory.shared_forget_marks'::regclass AND NOT granted",
                    &[],
                )
                .await;
            (waiting == 1).then_some(())
        })
        .await;
        c.owner.batch_execute("ROLLBACK").await.unwrap();
        self.idle().await;
    }

    /// Waits until the core has no transaction open.
    async fn idle(&self) {
        let c = &self.c;
        wait_until("the core's transactions never ended", async || {
            let open: i64 = c
                .scalar(
                    "SELECT count(*) FROM pg_stat_activity
                     WHERE datname = current_database() AND usename = 'lina_app' AND xact_start IS NOT NULL",
                    &[],
                )
                .await;
            (open == 0).then_some(())
        })
        .await;
    }

    /// Waits until these are the locks the core's sessions wait for, in alphabetical order. Two periodic jobs that queue
    /// for the events lock on their own clock are not counted: the dispatcher of notifications, and a job that has not
    /// touched a table yet, as the run activity notifier every 10 seconds.
    async fn blocked(&self, locks: &[&str]) {
        let deadline = Instant::now() + WAIT;
        loop {
            let waiting: Vec<(String, bool, String)> = self
                .c
                .owner
                .query(
                    "SELECT wait_event, query NOT LIKE '%/* dispatch */%' AND query NOT LIKE '%/* activity */%' AND (wait_event <> 'advisory' OR EXISTS (
                         SELECT FROM pg_locks l WHERE l.pid = a.pid AND l.locktype = 'relation')), query
                     FROM pg_stat_activity a
                     WHERE datname = current_database() AND wait_event_type = 'Lock' ORDER BY wait_event",
                    &[],
                )
                .await
                .unwrap()
                .iter()
                .map(|row| (row.get(0), row.get(1), row.get(2)))
                .collect();
            let counted = waiting.iter().filter(|(_, counts, _)| *counts);
            if counted
                .map(|(lock, ..)| lock.as_str())
                .eq(locks.iter().copied())
            {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "the core never waited for {locks:?}; waiting (lock, counted, query): {waiting:#?}"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Sends a message that starts a new engine in the running turn, which then writes `frames`.
    async fn replace(&self, frames: &[Value]) {
        let c = &self.c;
        let opens = c.of("open").len();
        let mut next = vec![json!({"type": "wait", "for": "say"})];
        next.extend_from_slice(frames);
        next.push(answer_frame("done", Some(9), "Done."));
        c.stand_in.next(&next);
        c.post("Check the payment schedule too.").await;
        wait_until("the steer started no new engine", async || {
            (c.of("open").len() == opens + 1).then_some(())
        })
        .await;
    }

    /// Stops the turn. Returns once the core has told the engine.
    async fn stop(&self) {
        let c = &self.c;
        let stopped = client()
            .post(format!("{}/alpha/talk/stop", c.core.agents))
            .header("x-lina-token", TOKEN)
            .send()
            .await
            .unwrap();
        assert_eq!(stopped.status(), 204);
        wait_until("the stop was not heard", async || {
            (!c.of("stop").is_empty()).then_some(())
        })
        .await;
    }

    /// Another call, the approved one with changed content, and the approved one itself.
    fn three_calls(&self) -> Vec<Value> {
        vec![
            self.act("a1", "other", OTHER),
            self.act("a2", "changed", CHANGED),
            self.act("a3", "again", APPROVED),
        ]
    }

    /// After [`Self::three_calls`], only the approved call ran, and the yes is used up by that.
    async fn assert_only_the_approved_call_ran_once(&self) {
        let c = &self.c;
        assert_card(&c.stand_in, "a1");
        assert_card(&c.stand_in, "a2");
        assert_eq!(c.answer("a3")["verdict"], "allow");
        assert_eq!(c.on_person().await.len(), 2, "no second card for the yes");
        self.assert_never_started("kept").await;
        c.post(&awaiting(&json!([self.act("a4", "once-more", APPROVED)])))
            .await;
        assert_card(&c.stand_in, "a4");
        assert_eq!(
            [APPROVED, CHANGED, OTHER].map(|text| self.ran(text)),
            [1, 0, 0]
        );
    }

    async fn assert_never_started(&self, call: &str) {
        let recorded: i64 = self
            .c
            .scalar(
                "SELECT (SELECT count(*) FROM talk.tool_calls WHERE call_id = $1)
                    + (SELECT count(*) FROM talk.messages WHERE tool_call_id = $1)",
                &[&call],
            )
            .await;
        assert_eq!(recorded, 0, "{call} never ran, so nothing says it may have");
    }
}

/// An answer kept while a summary is made belongs to the engine that asked. A steer can replace that engine, and the
/// new one counts its asks from `a1` again.
#[tokio::test]
async fn an_approval_kept_for_a_summary_never_reaches_the_engine_a_steer_starts() {
    let kept = Kept::new("kept_approval").await;
    let c = &kept.c;
    kept.add_term().await;
    let write = kept.write("a1", "kept", "notes.md");
    let talking = kept.keep("Write the notes.", write, &[]).await;

    // The new engine asks as `a1` about a command that needs the person's yes, and then grows long itself.
    kept.replace(&[
        kept.act("a1", "other", OTHER),
        json!({"type": "wait", "for": "verdict"}),
        long_request(),
        kept.write("a2", "more", "more.md"),
    ])
    .await;
    assert!(
        c.of("hold").is_empty(),
        "the steer came before the answer was kept"
    );
    wait_until("the new engine's command got no card", async || {
        (!c.on_person().await.is_empty()).then_some(())
    })
    .await;
    drop(kept.held.take());
    talking.await.unwrap();

    c.assert_one_card("a1").await;
    let answered: Vec<Value> = c.of("verdict").iter().map(|v| v["id"].clone()).collect();
    assert_eq!(answered, ["a1", "a2"]);
    assert_eq!(c.answer("a2")["verdict"], "allow");
    assert_eq!(kept.ran(OTHER), 0);
    assert_eq!(
        kept.summaries(),
        2,
        "the new engine's own length starts a summary"
    );
    assert_eq!(c.settled(3).await[2].1, "complete");
    kept.assert_never_started("kept").await;
}

#[tokio::test]
async fn a_yes_kept_for_a_summary_is_left_to_its_own_call_after_a_steer() {
    let (kept, _) = Kept::approved("kept_steer").await;
    kept.add_term().await;
    let act = kept.act("a1", "kept", APPROVED);
    let talking = kept.keep("Open the folder.", act, &[]).await;
    kept.replace(&kept.three_calls()).await;
    talking.await.unwrap();
    kept.assert_only_the_approved_call_ran_once().await;
}

/// A failed request leaves the call it settled over without a reader, on the same engine and on a fresh one.
async fn kept_then_retried(name: &str, fresh: bool) {
    let (kept, _) = Kept::approved(name).await;
    let c = &kept.c;
    let settle = kept.file("settle");
    let mut frames = vec![json!({"type": "wait", "file": settle}), busy_frame()];
    let mut later = kept.three_calls();
    later.push(answer_frame("done", Some(9), "Done."));
    if !fresh {
        frames.push(json!({"type": "wait", "for": "retry"}));
        // The same engine goes on counting its asks.
        for (n, call) in later.iter_mut().take(3).enumerate() {
            call["id"] = json!(format!("b{}", n + 1));
        }
        frames.append(&mut later);
    }
    let act = kept.act("a1", "kept", APPROVED);
    let talking = kept.keep("Check the payment schedule.", act, &frames).await;
    let opens = c.of("open").len();
    if fresh {
        kept.add_term().await;
        c.stand_in.next(&later);
    }
    fs::write(&settle, "").unwrap();
    wait_until("the retry's calls got no cards", async || {
        (c.on_person().await.len() == 2).then_some(())
    })
    .await;
    drop(kept.held.take());
    talking.await.unwrap();
    assert_eq!(c.of("open").len(), opens + usize::from(fresh), "{name}");
    let id = |n: u8| format!("{}{n}", if fresh { 'a' } else { 'b' });
    assert_card(&c.stand_in, &id(1));
    assert_card(&c.stand_in, &id(2));
    assert_eq!(c.answer(&id(3))["verdict"], "allow", "{name}");
    assert_eq!(
        [APPROVED, CHANGED, OTHER].map(|text| kept.ran(text)),
        [1, 0, 0],
        "{name}"
    );
    kept.assert_never_started("kept").await;
}

#[tokio::test]
async fn a_yes_kept_for_a_summary_is_left_to_its_own_call_after_a_retry() {
    kept_then_retried("kept_retry_same", false).await;
}

#[tokio::test]
async fn a_yes_kept_for_a_summary_is_left_to_its_own_call_after_a_retry_on_a_fresh_engine() {
    kept_then_retried("kept_retry_fresh", true).await;
}

#[tokio::test]
async fn a_yes_kept_for_a_summary_outlives_a_failed_engine_and_a_restart() {
    let (mut kept, _) = Kept::approved("kept_failed").await;
    let fail = kept.file("fail");
    let act = kept.act("a1", "kept", APPROVED);
    let then = [
        json!({"type": "wait", "file": fail}),
        json!({"type": "error", "name": "failed", "message": "boom"}),
    ];
    let talking = kept.keep("Open the folder.", act, &then).await;
    fs::write(&fail, "").unwrap();
    talking.await.unwrap();
    assert_eq!(kept.c.settled(5).await[4].1, "failed");
    drop(kept.held.take());
    kept.c.core.terminate();
    kept.start_core();
    let mut calls = kept.three_calls();
    calls.push(answer_frame("done", Some(9), "Done."));
    kept.c.post(&awaiting(&Value::from(calls))).await;
    kept.assert_only_the_approved_call_ran_once().await;
}

/// The engine may have run what it was allowed, so its yes is spent whatever becomes of the engine.
#[tokio::test]
async fn a_yes_an_engine_was_told_of_is_spent_when_a_steer_replaces_it() {
    let (kept, _) = Kept::approved("kept_sent").await;
    let c = &kept.c;
    kept.add_term().await;
    c.stand_in.next(&[
        kept.act("a1", "sent", APPROVED),
        json!({"type": "wait", "for": "stop"}),
    ]);
    let talking = tokio::spawn(post_body(
        c.core.agents.clone(),
        json!({"parts": [{"type": "text", "text": "Open the folder."}]}),
    ));
    wait_until("the approved call never ran", async || {
        (kept.ran(APPROVED) == 1).then_some(())
    })
    .await;
    kept.replace(&[kept.act("a1", "again", APPROVED)]).await;
    talking.await.unwrap();
    c.assert_one_card("a1").await;
    assert_eq!(kept.ran(APPROVED), 1);
    let state: String = c
        .scalar(
            "SELECT state FROM talk.tool_calls WHERE call_id = 'sent'",
            &[],
        )
        .await;
    assert_eq!(state, "unknown");
}

#[tokio::test]
async fn a_yes_that_was_withdrawn_or_cannot_be_given_back_lets_nothing_run() {
    for (name, withdrawn, old) in [
        ("kept_withdrawn", true, false),
        ("kept_withdrawn_old", true, true),
        ("kept_store_fails", false, false),
    ] {
        let (kept, card) = Kept::approved(name).await;
        let c = &kept.c;
        if old {
            // As a yes from before answers were recorded.
            c.owner
                .batch_execute("UPDATE permissions.call_grants SET answer_id = NULL")
                .await
                .unwrap();
        }
        kept.add_term().await;
        let act = kept.act("a1", "kept", APPROVED);
        let talking = kept.keep("Open the folder.", act, &[]).await;
        if withdrawn {
            assert_eq!(kept.on_card(&card, "reopen").await, 200);
        } else {
            c.owner
                .batch_execute(
                    "CREATE FUNCTION permissions.fail_give_back() RETURNS trigger LANGUAGE plpgsql AS $$
                        BEGIN RAISE EXCEPTION 'no write'; END $$;
                     CREATE TRIGGER fail_give_back BEFORE UPDATE ON permissions.call_grants FOR EACH ROW
                        WHEN (OLD.used_at IS NOT NULL AND NEW.used_at IS NULL)
                        EXECUTE FUNCTION permissions.fail_give_back()",
                )
                .await
                .unwrap();
        }
        kept.replace(&[kept.act("a1", "again", APPROVED)]).await;
        talking.await.unwrap();
        c.assert_one_card("a1").await;
        assert_eq!(kept.ran(APPROVED), 0, "{name}");
        let staged: i64 = c
            .scalar(
                "SELECT count(*) FROM talk.tool_calls WHERE call_id = 'kept'",
                &[],
            )
            .await;
        assert_eq!(staged, i64::from(!withdrawn), "one transaction: {name}");
    }
}

/// A host tool has run by the time its result is kept, so the engine that asked reads it before a steer replaces it.
#[tokio::test]
async fn a_result_kept_for_a_summary_reaches_its_engine_before_a_steer_replaces_it() {
    let kept = Kept::new("kept_result").await;
    let c = &kept.c;
    kept.add_term().await;
    let then = [
        json!({"type": "wait", "for": "tool_result"}),
        json!({"type": "held"}),
        json!({"type": "wait", "for": "stop"}),
    ];
    let listed = tool_call("c1", "work_list", json!({}));
    let talking = kept.keep("List the work.", listed, &then).await;
    kept.replace(&[]).await;
    talking.await.unwrap();
    let sent = c.stand_in.sent();
    let last = |kind: &str| sent.iter().rposition(|f| f["type"] == kind);
    assert_eq!(c.of("tool_result").len(), 1);
    assert!(last("tool_result") < last("open"), "{sent:?}");
}

/// The answer is still being made when the engine settles over its ask. The retry asks for the same call, and a fresh
/// engine has an `a1` of its own open by then.
async fn answered_late(name: &str, fresh: bool) {
    let (kept, _) = Kept::approved(name).await;
    let c = &kept.c;
    let settle = kept.file("settle");
    let yes = owner_client(&c.database).await;
    yes.batch_execute("BEGIN; SELECT FROM permissions.call_grants FOR UPDATE")
        .await
        .unwrap();
    let (other, again) = if fresh { ("a1", "a2") } else { ("b1", "b2") };
    // The core has read both asks once it answers the call after them.
    let mut later = vec![
        kept.act(other, "other", OTHER),
        kept.act(again, "again", APPROVED),
        tool_call("c1", "work_list", json!({})),
        answer_frame("done", Some(9), "Done."),
    ];
    let mut frames = vec![
        kept.act("a1", "kept", APPROVED),
        json!({"type": "wait", "file": settle}),
        busy_frame(),
    ];
    if !fresh {
        frames.push(json!({"type": "wait", "for": "retry"}));
        frames.append(&mut later);
    }
    c.stand_in.next(&frames);
    let talking = tokio::spawn(post_body(
        c.core.agents.clone(),
        json!({"parts": [{"type": "text", "text": "Check the payment schedule."}]}),
    ));
    kept.blocked(&["transactionid"]).await;
    if fresh {
        kept.add_term().await;
        c.stand_in.next(&later);
    }
    fs::write(&settle, "").unwrap();
    wait_until("the retry's calls never reached the core", async || {
        (!c.of("tool_result").is_empty()).then_some(())
    })
    .await;
    yes.batch_execute("ROLLBACK").await.unwrap();
    talking.await.unwrap();

    c.assert_one_card(other).await;
    assert_eq!(c.answer(again)["verdict"], "allow", "{name}");
    assert_eq!([APPROVED, OTHER].map(|text| kept.ran(text)), [1, 0]);
    kept.assert_never_started("kept").await;
}

#[tokio::test]
async fn a_yes_still_being_answered_is_left_to_its_own_call_after_a_retry() {
    answered_late("kept_late_same", false).await;
}

#[tokio::test]
async fn a_yes_still_being_answered_is_left_to_its_own_call_after_a_retry_on_a_fresh_engine() {
    answered_late("kept_late_fresh", true).await;
}

/// An engine asks twice for the approved call and settles over both asks. The first one's yes is to be given back while
/// the second one, which found it used, holds its row and waits for the goals. The engine goes on with `then` after the
/// retry. Returns the turn, and the session that holds the goals.
async fn asked_twice(
    kept: &Kept,
    then: &[Value],
) -> (JoinHandle<Vec<(String, Value)>>, tokio_postgres::Client) {
    let c = &kept.c;
    let settle = kept.file("settle");
    let (yes, goals) = (
        owner_client(&c.database).await,
        owner_client(&c.database).await,
    );
    yes.batch_execute("BEGIN; SELECT FROM permissions.call_grants FOR UPDATE")
        .await
        .unwrap();
    let mut frames = vec![
        kept.act("a1", "kept", APPROVED),
        kept.act("a2", "twin", APPROVED),
        json!({"type": "wait", "file": settle}),
        busy_frame(),
        json!({"type": "wait", "for": "retry"}),
    ];
    frames.extend_from_slice(then);
    c.stand_in.next(&frames);
    let talking = tokio::spawn(post_body(
        c.core.agents.clone(),
        json!({"parts": [{"type": "text", "text": "Check the payment schedule."}]}),
    ));
    kept.blocked(&["transactionid", "tuple"]).await;
    goals
        .batch_execute("BEGIN; SELECT pg_advisory_xact_lock(hashtextextended('public.events', 0))")
        .await
        .unwrap();
    fs::write(&settle, "").unwrap();
    wait_until("the engine got no retry", async || {
        (!c.of("retry").is_empty()).then_some(())
    })
    .await;
    yes.batch_execute("ROLLBACK").await.unwrap();
    kept.blocked(&["advisory", "transactionid"]).await;
    (talking, goals)
}

/// The yeses that a call can still use.
async fn unused(kept: &Kept) -> i64 {
    kept.c
        .scalar(
            "SELECT count(*) FROM permissions.call_grants WHERE used_at IS NULL AND revoked_at IS NULL",
            &[],
        )
        .await
}

#[tokio::test]
async fn a_yes_is_given_back_while_the_same_call_is_still_being_answered() {
    let (kept, _) = Kept::approved("kept_twice").await;
    let c = &kept.c;
    let then = [
        kept.act("b1", "again", APPROVED),
        answer_frame("done", Some(9), "Done."),
    ];
    let (talking, goals) = asked_twice(&kept, &then).await;
    goals.batch_execute("ROLLBACK").await.unwrap();
    talking.await.expect("the turn hangs");
    assert_eq!(c.answer("b1")["verdict"], "allow");
    assert_eq!(kept.ran(APPROVED), 1);
    let rows: Vec<String> = c
        .col(
            "SELECT concat_ws(' ', state, dispatch, question ->> 'kind') FROM talk.tool_calls
             WHERE call_id IN ('kept', 'twin')",
            &[],
        )
        .await;
    assert_eq!(rows, ["done not_sent approval"], "only the card of one");
    assert_eq!(c.on_person().await.len(), 1, "that card stays open");
}

#[tokio::test]
async fn a_stop_is_heard_while_a_yes_is_given_back() {
    let (kept, _) = Kept::approved("kept_twice_stop").await;
    let end = kept.file("end");
    let then = [
        json!({"type": "wait", "for": "stop"}),
        json!({"type": "wait", "file": end}),
        json!({"type": "settled", "says": 1, "outcome": "stopped"}),
    ];
    let (talking, goals) = asked_twice(&kept, &then).await;
    kept.stop().await;
    goals.batch_execute("ROLLBACK").await.unwrap();
    // A give-back that went on would be stored by now.
    kept.idle().await;
    fs::write(&end, "").unwrap();
    let ev = talking.await.unwrap();
    assert!(events(&ev).contains(&"run.cancelled"), "{ev:?}");
    assert_eq!(kept.ran(APPROVED), 0);
    assert_eq!(unused(&kept).await, 0, "a stop ends the yes");
}

/// The loop also finds a stop while it starts a background job, and not only where it waits for the next event.
#[tokio::test]
async fn a_stop_found_while_a_job_is_started_ends_a_yes_that_is_given_back() {
    let (kept, _) = Kept::approved("kept_twice_stop_job").await;
    let c = &kept.c;
    let (start, end) = (kept.file("start"), kept.file("end"));
    let then = [
        json!({"type": "wait", "file": start}),
        detach_until_stopped("d1", "Held"),
        json!({"type": "wait", "for": "stop"}),
        json!({"type": "wait", "file": end}),
        json!({"type": "settled", "says": 1, "outcome": "stopped"}),
    ];
    let (talking, goals) = asked_twice(&kept, &then).await;
    hold_jobs(&c.owner).await;
    c.owner
        .batch_execute("SELECT pg_advisory_lock(1999)")
        .await
        .unwrap();
    fs::write(&start, "").unwrap();
    stop_during_the_insert(&c.core, &c.owner, false).await;
    c.owner
        .batch_execute("SELECT pg_advisory_unlock(1999)")
        .await
        .unwrap();
    wait_until("the stop was not heard", async || {
        (!c.of("stop").is_empty()).then_some(())
    })
    .await;
    goals.batch_execute("ROLLBACK").await.unwrap();
    // A give-back that went on would be stored by now.
    kept.idle().await;
    fs::write(&end, "").unwrap();
    let ev = talking.await.unwrap();
    assert!(events(&ev).contains(&"run.cancelled"), "{ev:?}");
    let jobs = c.of("detach_accepted");
    assert_eq!(jobs.len(), 1);
    assert!(jobs[0]["job_id"].is_null(), "the job was started");
    assert_eq!(kept.ran(APPROVED), 0);
    assert_eq!(unused(&kept).await, 0, "a stop ends the yes");
}

/// A read of the new engine's call fails after the stop, so the turn ends as failed and not as stopped.
#[tokio::test]
async fn a_stopped_turn_that_then_fails_gives_no_yes_back() {
    let (kept, _) = Kept::approved("kept_twice_stop_fail").await;
    let c = &kept.c;
    let list = kept.file("list");
    let then = [
        json!({"type": "wait", "file": list}),
        tool_call("c1", "work_list", json!({})),
        json!({"type": "wait", "for": "stop"}),
        json!({"type": "wait", "file": kept.file("never")}),
    ];
    let (talking, goals) = asked_twice(&kept, &then).await;
    let marks = owner_client(&c.database).await;
    marks
        .batch_execute("BEGIN; LOCK TABLE memory.shared_forget_marks IN ACCESS EXCLUSIVE MODE")
        .await
        .unwrap();
    fs::write(&list, "").unwrap();
    kept.blocked(&["advisory", "relation", "transactionid"])
        .await;
    kept.stop().await;
    c.owner
        .execute(
            "SELECT pg_cancel_backend(pid) FROM pg_stat_activity
             WHERE datname = current_database() AND wait_event_type = 'Lock' AND wait_event = 'relation'",
            &[],
        )
        .await
        .unwrap();
    // The end of the turn is stored under the lock that the goals hold.
    kept.blocked(&["advisory"]).await;
    marks.batch_execute("ROLLBACK").await.unwrap();
    goals.batch_execute("ROLLBACK").await.unwrap();
    talking.await.unwrap();
    assert_eq!(c.turns().await.last().unwrap().1, "failed");
    assert_eq!(kept.ran(APPROVED), 0);
    assert_eq!(unused(&kept).await, 0, "a stop ends the yes");
}

#[tokio::test]
async fn a_turn_that_ends_while_a_yes_is_given_back_still_gives_it_back() {
    let (kept, _) = Kept::approved("kept_twice_end").await;
    let end = kept.file("end");
    let then = [
        json!({"type": "wait", "file": end}),
        answer_frame("done", Some(9), "Done."),
    ];
    let (talking, goals) = asked_twice(&kept, &then).await;
    assert_eq!(unused(&kept).await, 0);
    fs::write(&end, "").unwrap();
    wait_until("the yes was lost with the turn", async || {
        (unused(&kept).await == 1).then_some(())
    })
    .await;
    goals.batch_execute("ROLLBACK").await.unwrap();
    talking.await.unwrap();
    assert_eq!(kept.ran(APPROVED), 0);
    kept.assert_never_started("kept").await;
}

fn assert_no_server(c: &TurnCtx, id: &str) {
    let answer = c.answer(id);
    assert_eq!(answer["verdict"], "block", "{answer}");
    let reason = answer["reason"].as_str().unwrap();
    assert!(
        reason.contains("no longer has the MCP server 'fixture'"),
        "{reason}"
    );
}

/// The yes comes back when its engine is replaced, but the call that wants to use it is judged by the list of now.
#[tokio::test]
async fn a_yes_given_back_lets_no_call_of_a_removed_server_run() {
    let kept = Kept::with_server("kept_server_replaced").await;
    let c = &kept.c;
    kept.add_term().await;
    let talking = kept
        .keep("Open the folder.", kept.remote("a1", "kept"), &[])
        .await;
    kept.servers(&[]).await;
    kept.replace(&[kept.remote("a1", "again")]).await;
    talking.await.unwrap();
    assert_no_server(c, "a1");
    assert_eq!(kept.ran(REMOTE), 0);
    kept.assert_never_started("kept").await;
}

/// The engine that asked is still there when the summary ends. Returns what the call's row says.
async fn kept_for_its_engine(kept: &Kept, servers: &[&str]) -> Vec<String> {
    let c = &kept.c;
    let done = [answer_frame("done", Some(9), "Done.")];
    let talking = kept
        .keep("Open the folder.", kept.remote("a1", "kept"), &done)
        .await;
    kept.servers(servers).await;
    drop(kept.held.take());
    talking.await.unwrap();
    c.col(
        "SELECT concat_ws(' ', state, dispatch) FROM talk.tool_calls WHERE call_id = 'kept'",
        &[],
    )
    .await
}

#[tokio::test]
async fn a_kept_yes_lets_no_call_of_a_removed_server_run() {
    let kept = Kept::with_server("kept_server_gone").await;
    let c = &kept.c;
    let row = kept_for_its_engine(&kept, &[]).await;
    assert_eq!(kept.ran(REMOTE), 0, "the server was removed");
    assert_no_server(c, "a1");
    assert_eq!(row, ["done not_sent"]);
    // The refused call used the yes: it does not wake when the server is back.
    kept.servers(&["fixture"]).await;
    c.post(&awaiting(&json!([kept.remote("a2", "later")])))
        .await;
    c.assert_one_card("a2").await;
    assert_eq!(kept.ran(REMOTE), 0);
}

/// The engine reports an error for both reads. Only the one that was sent says something about the server.
#[tokio::test]
async fn a_kept_read_that_is_refused_later_is_no_check_of_its_server() {
    for (name, servers, checks) in [
        ("kept_read_sent", &["fixture"][..], vec![false]),
        ("kept_read_refused", &[][..], vec![]),
    ] {
        let kept = Kept::with_server(name).await;
        let c = &kept.c;
        let mut read = kept.remote("a1", "read");
        read["tier"] = json!("read");
        let failed = result_line("e1", "read", "mcp__fixture_move", true);
        let then = [
            json!({"type": "wait", "for": "verdict"}),
            json!({"type": "line", "line": failed}),
            answer_frame("done", Some(9), "Done."),
        ];
        let talking = kept.keep("Read the folder.", read, &then).await;
        kept.servers(servers).await;
        drop(kept.held.take());
        talking.await.unwrap();
        if servers.is_empty() {
            assert_no_server(c, "a1");
        } else {
            assert_eq!(c.answer("a1")["verdict"], "allow");
        }
        let read: Vec<bool> = c
            .col(
                "SELECT ok FROM permissions.mcp_checks WHERE route = 'fixture' AND kind = 'read'",
                &[],
            )
            .await;
        assert_eq!(read, checks, "{name}");
    }
}

/// A message that replaces the engine waits for a kept result, and the kept yes beside it goes out in that time.
#[tokio::test]
async fn a_kept_yes_beside_a_result_lets_no_call_of_a_removed_server_run() {
    let kept = Kept::with_server("kept_server_steer").await;
    let c = &kept.c;
    kept.add_term().await;
    let list = kept.file("list");
    let then = [
        json!({"type": "wait", "file": list}),
        tool_call("c1", "work_list", json!({})),
        json!({"type": "wait", "for": "verdict"}),
        json!({"type": "held"}),
        json!({"type": "wait", "for": "stop"}),
    ];
    let talking = kept
        .keep("Open the folder.", kept.remote("a1", "kept"), &then)
        .await;
    kept.until_answered(async || fs::write(&list, "").unwrap())
        .await;
    assert!(c.of("tool_result").is_empty(), "the result was not kept");
    kept.servers(&[]).await;
    kept.replace(&[]).await;
    talking.await.unwrap();
    assert_eq!(kept.ran(REMOTE), 0, "the server was removed");
    assert_no_server(c, "a1");
    assert_eq!(c.of("tool_result").len(), 1);
    let row: Vec<String> = c
        .col(
            "SELECT concat_ws(' ', state, dispatch) FROM talk.tool_calls WHERE call_id = 'kept'",
            &[],
        )
        .await;
    assert_eq!(row, ["done not_sent"]);
}

#[tokio::test]
async fn a_kept_yes_lets_its_call_run_once_while_the_server_is_there() {
    let kept = Kept::with_server("kept_server_there").await;
    let c = &kept.c;
    kept_for_its_engine(&kept, &["fixture"]).await;
    assert_eq!(c.answer("a1")["verdict"], "allow");
    c.post(&awaiting(&json!([kept.remote("a2", "later")])))
        .await;
    c.assert_one_card("a2").await;
    assert_eq!(kept.ran(REMOTE), 1);
}

#[tokio::test]
async fn a_stop_is_heard_while_a_kept_yes_is_judged_again() {
    let kept = Kept::with_server("kept_server_stop").await;
    let c = &kept.c;
    let then = [
        json!({"type": "wait", "for": "stop"}),
        json!({"type": "settled", "says": 1, "outcome": "stopped"}),
    ];
    let talking = kept
        .keep("Open the folder.", kept.remote("a1", "kept"), &then)
        .await;
    kept.servers(&[]).await;
    let row = owner_client(&c.database).await;
    row.batch_execute("BEGIN; SELECT FROM talk.tool_calls WHERE call_id = 'kept' FOR UPDATE")
        .await
        .unwrap();
    drop(kept.held.take());
    kept.blocked(&["transactionid"]).await;
    kept.stop().await;
    row.batch_execute("ROLLBACK").await.unwrap();
    let ev = talking.await.unwrap();
    assert!(events(&ev).contains(&"run.cancelled"), "{ev:?}");
    assert_eq!(kept.ran(REMOTE), 0);
}

/// No summary keeps this answer: it is ready while the turn waits to store a message, and the server goes in that time.
#[tokio::test]
async fn a_yes_that_waits_for_the_turn_lets_no_call_of_a_removed_server_run() {
    let kept = Kept::with_server("kept_server_waited").await;
    let c = &kept.c;
    let (yes, messages) = (
        owner_client(&c.database).await,
        owner_client(&c.database).await,
    );
    yes.batch_execute("BEGIN; SELECT FROM permissions.call_grants FOR UPDATE")
        .await
        .unwrap();
    c.stand_in.next(&[
        kept.remote("a1", "kept"),
        answer_frame("done", Some(9), "Done."),
    ]);
    let post = |text: &str| {
        tokio::spawn(post_body(
            c.core.agents.clone(),
            json!({"parts": [{"type": "text", "text": text}]}),
        ))
    };
    let talking = post("Open the folder.");
    kept.blocked(&["transactionid"]).await;
    messages
        .batch_execute("BEGIN; LOCK TABLE talk.messages IN SHARE MODE")
        .await
        .unwrap();
    let steering = post("Then close it.");
    kept.blocked(&["relation", "transactionid"]).await;
    c.owner
        .batch_execute("BEGIN; LOCK TABLE memory.shared_forget_marks IN ACCESS EXCLUSIVE MODE")
        .await
        .unwrap();
    yes.batch_execute("ROLLBACK").await.unwrap();
    kept.blocked(&["relation", "relation"]).await;
    c.owner.batch_execute("ROLLBACK").await.unwrap();
    // That was the last read of the answer, so only the message has a transaction open once the answer is ready. The
    // core's periodic work opens short ones too, so one query asks for the whole state.
    wait_until("the message is not the only one being stored", async || {
        let waits: Vec<bool> = c
            .col(
                "SELECT starts_with(query, 'INSERT INTO talk.messages') AND wait_event = 'relation'
                 FROM pg_stat_activity
                 WHERE datname = current_database() AND usename = 'lina_app' AND xact_start IS NOT NULL",
                &[],
            )
            .await;
        (waits == [true]).then_some(())
    })
    .await;
    // The ask that opened the card has its verdict from before.
    assert!(
        c.of("verdict").iter().all(|v| v["id"] != "a1"),
        "the turn still waits"
    );
    kept.servers(&[]).await;
    messages.batch_execute("ROLLBACK").await.unwrap();
    talking.await.unwrap();
    steering.await.unwrap();
    let turns: i64 = c
        .scalar(
            "SELECT count(DISTINCT turn_id) FROM talk.messages
             WHERE role = 'user' AND (content LIKE '%Open the folder.' OR content LIKE '%Then close it.')",
            &[],
        )
        .await;
    assert_eq!(turns, 1, "the running turn stored the message itself");
    assert_eq!(kept.ran(REMOTE), 0, "the server was removed");
    assert_no_server(c, "a1");
}

/// A yes to a question still grants an MCP write, which is on the approval floor, but not while approvals need a passkey.
#[tokio::test]
async fn a_yes_to_an_mcp_write_lets_nothing_run_while_an_approval_needs_a_passkey() {
    for (name, passkey) in [("mcp_yes_button", false), ("mcp_yes_passkey", true)] {
        let kept = Kept::new(name).await;
        let c = &kept.c;
        let servers = json!({"mcpServers": {"fixture": {"command": "true"}}});
        fs::write(c.stand_in.home.join("mcp.json"), servers.to_string()).unwrap();
        kept.servers(&["fixture"]).await;
        let question = json!({"question": "May I move it?", "choices": ["Yes", "No"], "recommend": "No",
            "reason": "The task may not need it.", "act": {"tool": "mcp__fixture_move"}, "yes": "Yes"});
        c.post(&awaiting(&json!([tool_call("q1", "clarify", question)])))
            .await;
        let card = c.on_person().await[0]["id"].as_str().unwrap().to_owned();
        c.stand_in.next(&[answer_frame("t4", Some(4), "Noted.")]);
        assert_eq!(kept.choose(&card, "answer", "Yes").await, 200);
        c.settled(4).await;
        assert_eq!(unused(&kept).await, 1, "{name}");
        if passkey {
            c.owner
                .batch_execute(
                    r#"INSERT INTO public.settings (rev, by, base, settings)
                    VALUES (1, '{"kind": "cli", "principal": "owner", "device": "local"}', 0,
                        '{"approvals": {"passkey": true}}')"#,
                )
                .await
                .unwrap();
        }
        c.post(&awaiting(&json!([kept.remote("a1", "move")]))).await;
        if passkey {
            c.assert_one_card("a1").await;
        } else {
            assert_eq!(c.answer("a1")["verdict"], "allow");
        }
        assert_eq!(kept.ran(REMOTE), usize::from(!passkey), "{name}");
        assert_eq!(unused(&kept).await, 0, "{name}");
    }
}

/// The card is reopened while the summary is made, and the engine that asked is still there.
#[tokio::test]
async fn a_kept_yes_whose_card_is_reopened_lets_nothing_run() {
    for (name, reopened) in [("kept_reopened", true), ("kept_not_reopened", false)] {
        let (kept, card) = Kept::approved(name).await;
        let c = &kept.c;
        let done = [answer_frame("done", Some(9), "Done.")];
        let act = kept.act("a1", "kept", APPROVED);
        let talking = kept.keep("Open the folder.", act, &done).await;
        if reopened {
            assert_eq!(kept.on_card(&card, "reopen").await, 200);
        }
        drop(kept.held.take());
        talking.await.unwrap();
        assert_eq!(kept.ran(APPROVED), usize::from(!reopened), "{name}");
        let answer = c.answer("a1");
        if reopened {
            assert_eq!(answer["verdict"], "block");
            let reason = answer["reason"].as_str().unwrap();
            assert!(reason.contains("took back their yes"), "{reason}");
            let row: Vec<String> = c
                .col(
                    "SELECT concat_ws(' ', state, dispatch) FROM talk.tool_calls WHERE call_id = 'kept'",
                    &[],
                )
                .await;
            assert_eq!(row, ["done not_sent"]);
        } else {
            assert_eq!(answer["verdict"], "allow");
        }
        c.post(&awaiting(&json!([kept.act("a2", "later", APPROVED)])))
            .await;
        c.assert_one_card("a2").await;
        assert_eq!(kept.ran(APPROVED), usize::from(!reopened), "{name}");
    }
}

/// The history names the last verdict on the call, not the one that let it run before the yes was taken back.
#[tokio::test]
async fn the_history_names_the_refusal_of_a_kept_yes_that_was_taken_back() {
    for (name, reopened, rules) in [
        (
            "kept_history_reopened",
            true,
            ["blocked policy.block.taken_back"],
        ),
        ("kept_history", false, ["allowed approval.grant"]),
    ] {
        let (kept, card) = Kept::approved(name).await;
        let done = [
            made("made", &[("kept", "bash")]),
            answer_frame("done", Some(9), "Done."),
        ];
        let act = kept.act("a1", "kept", APPROVED);
        let talking = kept.keep("Open the folder.", act, &done).await;
        if reopened {
            assert_eq!(kept.on_card(&card, "reopen").await, 200);
        }
        drop(kept.held.take());
        talking.await.unwrap();
        let mut named = Vec::new();
        for (_, id) in decisions(&kept.c.history().await, "Done.") {
            let row = decision(&kept.c, id.expect("the call names its decision")).await;
            assert!(row["label"].as_str().is_some_and(|l| !l.is_empty()));
            let part = |v: &Value| v.as_str().unwrap().to_owned();
            named.push(format!(
                "{} {}",
                part(&row["kind"]),
                part(&row["evidence"]["rule"])
            ));
        }
        assert_eq!(named, rules, "{name}");
    }
}

/// Takes the yes of [`Kept::act_approved`] back: a no to the later question, or the first one asked again.
async fn take_back(kept: &Kept, [first, second]: &[String; 2], reopen: bool) {
    let status = match reopen {
        true => kept.on_card(first, "reopen").await,
        false => kept.choose(second, "answer", "No").await,
    };
    assert_eq!(status, 200);
}

/// The engine that asked is still there when the summary ends. `reopen` says how the yes is taken back, if it is.
async fn act_kept_for_its_engine(name: &str, reopen: Option<bool>) {
    let (kept, cards) = Kept::act_approved(name).await;
    let done = [answer_frame("done", Some(9), "Done.")];
    let act = kept.act("a1", "kept", APPROVED);
    let talking = kept.keep("Open the folder.", act, &done).await;
    if let Some(reopen) = reopen {
        take_back(&kept, &cards, reopen).await;
    }
    drop(kept.held.take());
    talking.await.unwrap();
    assert_eq!(kept.ran(APPROVED), usize::from(reopen.is_none()), "{name}");
    if reopen.is_some() {
        let answer = kept.c.answer("a1");
        let reason = answer["reason"].as_str().unwrap();
        assert!(reason.contains("took back their yes"), "{reason}");
    }
}

#[tokio::test]
async fn a_kept_yes_to_an_act_lets_it_run_once() {
    act_kept_for_its_engine("kept_act", None).await;
}

#[tokio::test]
async fn a_kept_yes_to_an_act_lets_nothing_run_after_a_later_no() {
    act_kept_for_its_engine("kept_act_no", Some(false)).await;
}

#[tokio::test]
async fn a_kept_yes_to_an_act_lets_nothing_run_after_its_question_is_reopened() {
    act_kept_for_its_engine("kept_act_reopened", Some(true)).await;
}

/// The yes is taken back before the engine that asked is replaced.
async fn act_kept_then_replaced(name: &str, reopen: bool) {
    let (kept, cards) = Kept::act_approved(name).await;
    kept.add_term().await;
    let act = kept.act("a1", "kept", APPROVED);
    let talking = kept.keep("Open the folder.", act, &[]).await;
    take_back(&kept, &cards, reopen).await;
    kept.replace(&[kept.act("a1", "again", APPROVED)]).await;
    talking.await.unwrap();
    assert_eq!(kept.ran(APPROVED), 0, "{name}");
    assert_card(&kept.c.stand_in, "a1");
    kept.assert_never_started("kept").await;
}

#[tokio::test]
async fn a_yes_to_an_act_does_not_return_with_a_new_engine_after_a_later_no() {
    act_kept_then_replaced("kept_act_new_no", false).await;
}

#[tokio::test]
async fn a_yes_to_an_act_does_not_return_with_a_new_engine_after_its_question_is_reopened() {
    act_kept_then_replaced("kept_act_new_reopened", true).await;
}

/// A search result lets the engine that asked go on once its line is stored. One that comes too late for its engine
/// must not let the next engine go on, and no ask of that one waits for it.
#[tokio::test]
async fn a_result_that_outlives_its_engine_releases_nothing_in_the_next_one() {
    let kept = Kept::new("kept_late_result").await;
    let c = &kept.c;
    let (settle, late) = (kept.file("settle"), kept.file("late"));
    let row = owner_client(&c.database).await;
    row.batch_execute(
        "BEGIN; INSERT INTO talk.tool_calls (conversation_id, call_id, agent_id, turn_id, state)
             SELECT conversation_id, 'lost', agent_id, turn_id, 'done' FROM talk.turns ORDER BY seq LIMIT 1",
    )
    .await
    .unwrap();
    let mut search = tool_call("c1", "search", json!({"query": "plum"}));
    search["call"] = json!("lost");
    c.stand_in.next(&[
        search,
        json!({"type": "wait", "file": settle}),
        busy_frame(),
    ]);
    let talking = tokio::spawn(post_body(
        c.core.agents.clone(),
        json!({"parts": [{"type": "text", "text": "Check the payment schedule."}]}),
    ));
    kept.blocked(&["transactionid"]).await;
    kept.add_term().await;
    // The new engine writes a line for the call its predecessor left open.
    c.stand_in.next(&[
        kept.act("a1", "other", OTHER),
        json!({"type": "wait", "for": "verdict"}),
        json!({"type": "wait", "file": late}),
        json!({"type": "line", "line": result_line("r1", "lost", "search", true)}),
        tool_call("c1", "work_list", json!({})),
        answer_frame("done", Some(9), "Done."),
    ]);
    fs::write(&settle, "").unwrap();
    wait_until("the retry's ask waited for the search", async || {
        (!c.of("verdict").is_empty()).then_some(())
    })
    .await;
    assert!(c.of("tool_result").is_empty(), "the search still runs");
    kept.until_answered(async || row.batch_execute("ROLLBACK").await.unwrap())
        .await;
    fs::write(&late, "").unwrap();
    talking.await.unwrap();
    assert_eq!(c.of("tool_result").len(), 1);
    assert!(c.of("continue").is_empty(), "{:?}", c.of("continue"));
    c.assert_one_card("a1").await;
}
