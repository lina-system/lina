use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use lina_core::store::{AgentId, Store, StoreError};
use lina_core::talk::kept;
use lina_core::talk::lines::{self, Conversation, Fit};
use lina_core::wire::frame::{CommandEnv, Effort, Open, When};
use lina_core::wire::pump::{Handle, Launch, Report};
use lina_core::wire::session::{End, Event};
use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedReceiver;
use tokio_postgres::Client;

use crate::forget::insert_turn_msg;
use crate::{db_init, open_conv, owner, store, strs, support, tmp_dir};

struct Fx {
    _db: support::Database,
    owner: Client,
    store: Store,
    sess: Conversation,
}
async fn fx(name: &str) -> Fx {
    let db = db_init(name, &["a"]);
    let o = owner(&db).await;
    let id = open_conv(&o, "a", "app").await;
    let st = store(&db, 4).await;
    Fx {
        _db: db,
        owner: o,
        store: st,
        sess: Conversation {
            agent: AgentId::new("a"),
            id,
        },
    }
}

impl Fx {
    async fn append(&self, l: &str) {
        sc! { &self.store, "a", |tx| lines::append(tx, &self.sess, None, l).await };
    }
    async fn rw(&self, from: u64, new: &[String], sz: u64) -> Fit {
        sc! { &self.store, "a", |tx| lines::rewrite(tx, &self.sess, None, from, new, sz).await }
    }
    async fn rows(&self) -> (Vec<String>, i64) {
        let rows = rows! { self.owner, "SELECT line FROM talk.session_lines WHERE conversation_id = $1 ORDER BY seq", self.sess.id };
        let sz = q1! { self.owner, "SELECT coalesce(sum(octet_length(line) + 1), 0)::bigint FROM talk.session_lines WHERE conversation_id = $1", self.sess.id };
        (rows, sz)
    }
    async fn msgs(
        &self,
    ) -> Vec<(
        String,
        String,
        Option<Value>,
        Option<String>,
        Option<String>,
        bool,
    )> {
        rows! { self.owner, "SELECT role, content, tool_calls, tool_call_id, tool_name, turn_id IS NULL FROM talk.messages WHERE conversation_id = $1 ORDER BY message_id", self.sess.id.to_string() => |r| (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4), r.get(5)) }
    }
    async fn start(&self, name: &str) -> (Handle, UnboundedReceiver<Report>, PathBuf, PathBuf) {
        let dir = tmp_dir(&format!("session-lines-{name}"));
        let rec = dir.join("record");
        let mut launch = Launch::new(
            env!("CARGO_BIN_EXE_engine-stand-in").into(),
            dir.clone(),
            dir.join("home"),
        );
        launch.args = vec![
            dir.join("env").into(),
            dir.join("pids").into(),
            "hello".into(),
            rec.clone().into(),
        ];
        let open = Open {
            system_prompt: "You are the build helper.".into(),
            subagent_prompt: None,
            tools: vec![],
            models: vec![],
            model: "example-large".into(),
            effort: Effort::None,
            session: "conversation".into(),
            mcp_servers: vec![],
            tool_limit: 0,
            result_max: lina_core::RESULT_MAX,
            env: CommandEnv::default(),
            write: None,
            round_limit: None,
            subagents: lina_core::talk::subagent::LIMITS,
            agents: vec![],
            edit: Default::default(),
            compaction: false,
            worker_activity: false,
            worker_commands: false,
            browser: None,
            request_ids: false,
            async_jobs: false,
            code_kernel: None,
            takes_over: false,
        };
        let (h, r) = kept::start(&self.store, self.sess.clone(), None, open, launch)
            .await
            .unwrap();
        (h, r, rec, dir)
    }
    async fn init_start(
        db: &str,
        name: &str,
        init: &[String],
    ) -> (Self, Handle, UnboundedReceiver<Report>, PathBuf, PathBuf) {
        let f = fx(db).await;
        for l in init {
            f.append(l).await;
        }
        let (h, r, rec, d) = f.start(name).await;
        (f, h, r, rec, d)
    }
}

fn sz(ls: &[String]) -> u64 {
    ls.iter().map(|l| l.len() as u64 + 1).sum()
}
fn say(h: &Handle, tag: &str, v: Value) {
    h.say(format!("{tag}:{v}"), When::Now, None);
}
fn assistant(id: &str, text: &str) -> String {
    json!({"type": "message", "id": id, "message": {"role": "assistant", "content": [{"type": "text", "text": text}, {"type": "toolCall", "id": "call_1", "name": "search", "arguments": {"query": "build status"}}]}}).to_string()
}
fn tool_res(id: &str, text: &str) -> String {
    json!({"type": "message", "id": id, "message": {"role": "toolResult", "toolCallId": "call_1", "toolName": "search", "isError": false, "content": [{"type": "text", "text": text}]}}).to_string()
}
fn user(id: &str) -> String {
    json!({"type": "message", "id": id, "message": {"role": "user", "content": "Is the build green?"}}).to_string()
}
fn lframes(ls: &[String]) -> Value {
    Value::Array(
        ls.iter()
            .map(|l| json!({"type": "line", "line": l}))
            .collect(),
    )
}

async fn ended(reps: &mut UnboundedReceiver<Report>) -> (Vec<Event>, String) {
    tokio::time::timeout(Duration::from_secs(30), async {
        let mut evs = Vec::new();
        loop {
            match reps.recv().await.expect("session end") {
                Report::Event(e) => evs.push(e),
                Report::End(e) => return (evs, e.name().to_owned()),
            }
        }
    })
    .await
    .expect("test hung")
}
async fn rep(reps: &mut UnboundedReceiver<Report>) -> Option<Report> {
    tokio::time::timeout(Duration::from_secs(30), reps.recv())
        .await
        .expect("test hung")
}
async fn wait_until(cond: impl AsyncFn() -> bool, what: &str) {
    tokio::time::timeout(Duration::from_secs(30), async {
        while !cond().await {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect(what);
}

#[tokio::test]
async fn a_line_is_one_row_byte_for_byte_with_the_message_rows_it_says() {
    let f = fx("lines_one_row").await;
    let odd = "{\"type\":\"note\",\"text\":\"tab\there \\u0000 한글 é  \"}  ".to_owned();
    let (u, said, res) = (
        user("m0"),
        assistant("m1", "on it"),
        tool_res("m2", "passed"),
    );
    for l in [&odd, &u, &said, &res] {
        f.append(l).await;
    }
    let (rows, total) = f.rows().await;
    eq! { (&rows, total as u64), (&vec![odd.clone(), u, said, res], sz(&rows)) };
    let len: i32 =
        q1! { f.owner, "SELECT octet_length(line) FROM talk.session_lines WHERE seq = 0" };
    eq! { len, odd.len() as i32 };
    let by_s: i64 = q1! { f.owner, "SELECT count(*) FROM talk.messages WHERE session_id = $1::uuid::text AND conversation_id = $1::uuid::text", f.sess.id };
    eq! { by_s, 2 };
    let uids: Vec<String> = rows! { f.owner, "SELECT uid FROM talk.messages ORDER BY message_id" };
    let c = f.sess.id.simple();
    eq! { uids, [format!("agent:a:{c}:m1:0"), format!("agent:a:{c}:m2:0")] };
    let calls = json!([{"id": "call_1", "type": "function", "function": {"name": "search", "arguments": "{\"query\":\"build status\"}"}}]);
    eq! { f.msgs().await, [("assistant".into(), "on it".into(), Some(calls), None, None, true), ("tool".into(), "passed".into(), None, Some("call_1".into()), Some("search".into()), true)] };
}

#[tokio::test]
async fn nul_and_transaction_atomicity_hold() {
    let f = fx("lines_nul").await;
    let line = tool_res("m2", "a\0b");
    ok! { line.contains("a\\u0000b"), "NUL escaped in line" };
    f.append(&line).await;
    eq! { f.rows().await.0, [line] };
    let msgs = f.msgs().await;
    eq! { (msgs.len(), msgs[0].1.as_str()), (1, "ab") };

    let f = fx("lines_one_transaction").await;
    let failed = f
        .store
        .scoped(&f.sess.agent, async |tx| {
            lines::append(tx, &f.sess, None, &assistant("m1", "on it")).await?;
            tx.execute("SELECT 1 / 0", &[]).await?;
            Ok::<(), StoreError>(())
        })
        .await;
    ok! { failed.is_err() && f.rows().await.0.is_empty() && f.msgs().await.is_empty() };
}

#[tokio::test]
async fn valid_rewrites_replace_tails_and_preserve_messages() {
    let conv_msgs = || {
        vec![
            "title".into(),
            user("m0"),
            assistant("m1", "on it"),
            tool_res("m2", "passed"),
        ]
    };
    #[rustfmt::skip]
    let cases = [
        ("lines_first_write", vec![], 0u64, strs(&["title", "header"]), strs(&["title", "header"]), false),
        ("lines_failed_write", strs(&["title", "header", "half-writ", "lost"]), 2, strs(&["entry two", "entry three", "entry four"]), strs(&["title", "header", "entry two", "entry three", "entry four"]), false),
        ("lines_move", conv_msgs(), 0, conv_msgs(), conv_msgs(), true),
    ];
    for (db, init, from, new, want, check_msgs) in cases {
        let f = fx(db).await;
        for l in &init {
            f.append(l).await;
        }
        let before = if check_msgs {
            Some(f.msgs().await)
        } else {
            None
        };
        if let Some(m) = &before {
            eq! { m.len(), 2 };
        }
        eq! { f.rw(from, &new, sz(&want)).await, Fit::Applied, "{db}" };
        let (rows, total) = f.rows().await;
        eq! { (rows, total as u64), (want.clone(), sz(&want)), "{db}" };
        if let Some(m) = before {
            eq! { f.msgs().await, m, "no message row twice" };
        }
    }
}

#[tokio::test]
async fn bad_rewrites_end_session_without_changing_lines() {
    let beyond_sz = sz(&strs(&["title", "header", "x", "entry"]));
    #[rustfmt::skip]
    let cases = [
        ("lines_wrong_size", "wrong-size", &["title", "header", "entry"][..], 1u64, &["changed", "more"][..], 1u64, false),
        ("lines_beyond", "beyond", &["title", "header"][..], 3, &["entry"][..], beyond_sz, true),
    ];
    for (db, name, init, from, new, size, pre) in cases {
        let init_s = strs(init);
        let (f, h, mut reps, _, _) = Fx::init_start(db, name, &init_s).await;
        if pre {
            eq! { (f.rw(from, &strs(new), size).await, f.rows().await.0), (Fit::Size, init_s.clone()) };
        }
        say(
            &h,
            "send",
            json!([{"type": "rewrite", "from": from, "lines": new, "size": size}]),
        );
        eq! { (ended(&mut reps).await.1.as_str(), f.rows().await.0), ("size", init_s) };
    }
}

#[tokio::test]
async fn lines_in_the_pipe_are_kept_when_the_caller_is_gone() {
    let (f, h, reps, _, _) = Fx::init_start("lines_caller_gone", "caller-gone", &[]).await;
    drop(reps);
    let written = strs(&["late one", "late two"]);
    say(&h, "late", lframes(&written));
    wait_until(
        async || f.rows().await.0.len() >= written.len(),
        "lines stored",
    )
    .await;
    eq! { f.rows().await.0, written };
}

#[tokio::test]
async fn stop_timing_keeps_quick_late_lines_and_cuts_held_lines() {
    for (db, name, hold) in [
        ("lines_late_after_stop", "late-after-stop", false),
        ("lines_held_after_stop", "held-after-stop", true),
    ] {
        let (f, h, mut reps, _, dir) = Fx::init_start(db, name, &[]).await;
        let (first, second) = (dir.join("first"), dir.join("second"));
        let mut list = vec![
            json!({"type": "piece", "answer": "1", "text": "working"}),
            json!({"type": "wait", "file": first}),
        ];
        if !hold {
            list.push(json!({"type": "piece", "answer": "1", "text": " still"}));
        }
        list.extend([
            json!({"type": "line", "line": "early"}),
            json!({"type": "wait", "file": second}),
            json!({"type": "line", "line": if hold { "held" } else { "late" }}),
        ]);
        if hold {
            batch! { f.owner, "CREATE FUNCTION memory.hold() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.line = 'held' THEN PERFORM pg_advisory_xact_lock(477); END IF; RETURN NEW; END $$; CREATE TRIGGER hold BEFORE INSERT ON talk.session_lines FOR EACH ROW EXECUTE FUNCTION memory.hold(); SELECT pg_advisory_lock(477);" };
        }
        say(&h, "await", Value::Array(list));
        ok! { matches!(rep(&mut reps).await, Some(Report::Event(Event::Piece { .. }))) };
        h.stop();
        fs::write(&first, "").unwrap();
        if !hold {
            ok! { matches!(rep(&mut reps).await, Some(Report::Event(Event::Piece { .. }))) };
        }
        eq! { rep(&mut reps).await, Some(Report::Event(Event::Line("early".into()))) };
        tokio::time::sleep(Duration::from_millis(1500)).await;
        let handed = std::time::Instant::now();
        fs::write(&second, "").unwrap();
        if hold {
            eq! { rep(&mut reps).await, Some(Report::End(End::Store)) };
            ok! { handed.elapsed() >= Duration::from_millis(900) };
            eq! { f.rows().await.0, ["early"] };
            batch! { f.owner, "DROP TRIGGER hold ON talk.session_lines; SELECT pg_advisory_unlock(477);" };
        } else {
            eq! { rep(&mut reps).await, Some(Report::Event(Event::Line("late".into()))) };
            drop(h);
            eq! { f.rows().await.0, ["early", "late"] };
        }
    }
}

#[tokio::test]
async fn every_line_an_engine_wrote_before_it_died_is_kept_and_sent_to_the_next_engine() {
    let written = vec![
        "title".into(),
        user("m0"),
        "tab\there  한글 ".into(),
        assistant("m1", "on it"),
    ];
    let (f, h, mut reps, _, _) = Fx::init_start("lines_killed", "killed-first", &[]).await;
    say(&h, "send-and-die", lframes(&written));
    let (evs, end) = ended(&mut reps).await;
    eq! { end, "exited", "engine died mid-turn" };
    ok! { evs.contains(&Event::Piece { answer: "1".into(), text: "mid-turn".into() }) };
    eq! { f.rows().await.0, written, "every line kept" };

    let (h, mut reps, rec, _) = f.start("killed-second").await;
    wait_until(async || rec.exists(), "engine reads lines").await;
    drop(h);
    ended(&mut reps).await;
    let sent: Vec<String> = serde_json::from_str(&fs::read_to_string(rec).unwrap()).unwrap();
    eq! { sent, written, "same lines before open" };
}

#[test]
fn an_answer_that_ended_in_an_error_says_its_text_and_none_of_its_calls() {
    let line = json!({"type": "message", "id": "e1", "message": {"role": "assistant", "timestamp": 1, "stopReason": "error", "content": [{"type": "text", "text": "Looking."}, {"type": "toolCall", "id": "c1", "name": "search", "arguments": {}}]}}).to_string();
    eq! { lines::derive(&line, None), [lines::Derived::Assistant { id: "1".into(), bubble: 0, content: "Looking.".into(), calls: vec![] }] };
}

/// Two turns made calls with the same id, and no result was stored for them. The one whose turn has ended is emptied by the
/// forget, the running ones when their turn ends. Lines that the engine, or a read from before the forget, writes back
/// do not bring the words again.
#[tokio::test]
async fn a_forget_empties_the_saved_lines_of_ended_calls_and_of_running_ones_at_their_end() {
    let f = fx("lines_forgotten_calls").await;
    let conv = f.sess.id;
    let call = |id: &str, name: &str, args: Value| json!({"type": "toolCall", "id": id, "name": name, "arguments": args});
    let line = |id: &str, calls: &[Value]| {
        json!({"type": "message", "id": id, "message": {"role": "assistant", "content": calls}})
            .to_string()
    };
    let result = |text: &str| {
        json!({"type": "message", "id": "m2", "message": {"role": "toolResult", "toolCallId": "call_3", "toolName": "remember",
            "isError": false, "content": [{"type": "text", "text": text}]}}).to_string()
    };
    let hens = json!({"text": "Keeps hens."});
    let feed = json!({"action": "add", "text": "Feed the hens."});
    let list = json!({"action": "list"});
    let mut old = vec![
        "title".to_owned(),
        line(
            "m0",
            &[call("call_1", "remember", json!({"text": "Keeps bees."}))],
        ),
        line(
            "m1",
            &[
                call("call_1", "remember", hens.clone()),
                call("call_2", "rule", feed.clone()),
                call("call_3", "remember", json!({"text": "Hens eat corn."})),
                call("call_4", "rule", list.clone()),
            ],
        ),
        result(r#"{"error":"no"}"#),
    ];
    for l in &old {
        f.append(l).await;
    }
    let o = &f.owner;
    let (ended, _, _) =
        insert_turn_msg(o, conv, "a", "complete", "a:bees", None, "I keep bees.").await;
    let (running, _, _) = insert_turn_msg(o, conv, "a", "running", "a:hens", None, "Hens.").await;
    let aside = open_conv(o, "a", "goal").await;
    let (_, order, _) =
        insert_turn_msg(o, aside, "a", "running", "a:order", None, "Forget it.").await;
    let own = "UPDATE talk.messages SET turn_id = $1 WHERE split_part(uid, ':', -2) = ANY($2)";
    ex!(o, own, ended, vec!["m0"]);
    ex!(o, own, running, vec!["m1", "m2"]);
    // The saved result already reads as forgotten, and its call does not.
    old[3] = result("This item was forgotten.");
    ex!(
        o,
        "UPDATE talk.session_lines SET line = $1 WHERE seq = 3",
        old[3]
    );

    let forget = async |uid: &str| {
        let forgotten: String = sc! { &f.store, "a", |tx| {
            Ok(tx.query_one("SELECT outcome FROM talk.forget_message($1, $2, 'owner')", &[&uid, &order]).await?.get(0))
        } };
        eq! { forgotten, "forgotten" };
    };
    let empty = json!({});
    let in_lines = async || -> Vec<Value> {
        let mut found = Vec::new();
        for line in &f.rows().await.0[1..3] {
            let line: Value = serde_json::from_str(line).unwrap();
            let calls = line["message"]["content"].as_array().unwrap();
            found.extend(calls.iter().map(|c| c["arguments"].clone()));
        }
        found
    };
    let in_rows = async || -> Vec<Value> {
        let rows: Vec<String> = rows! { o, "SELECT c.call #>> '{function,arguments}' FROM talk.messages AS m, jsonb_array_elements(m.tool_calls) WITH ORDINALITY AS c (call, n) WHERE m.conversation_id = $1 ORDER BY m.message_id, c.n", conv.to_string() };
        rows.iter()
            .map(|a| serde_json::from_str(a).unwrap())
            .collect()
    };

    forget("a:bees").await;
    let left = [
        &empty,
        &hens,
        &feed,
        &json!({"text": "Hens eat corn."}),
        &list,
    ]
    .map(Clone::clone);
    eq! { (in_lines().await, in_rows().await), (left.to_vec(), left.to_vec()), "the ended call" };

    forget("a:hens").await;
    let left = [&empty, &hens, &feed, &empty, &list].map(Clone::clone);
    eq! { (in_lines().await, in_rows().await), (left.to_vec(), left.to_vec()), "the call with a result" };
    eq! { f.rw(0, &old, sz(&old)).await, Fit::Applied };
    eq! { in_lines().await, left, "after the engine's rewrite" };
    sc! { &f.store, "a", |tx| lines::replace(tx, &f.sess, &old).await };
    eq! { in_lines().await, left, "after a replace" };

    ex!(
        o,
        "UPDATE talk.turns SET state = 'complete' WHERE turn_id = $1",
        running
    );
    let left = [&empty, &empty, &empty, &empty, &list].map(Clone::clone);
    eq! { in_rows().await, left, "after the turn" };
    eq! { f.rows().await.0, Vec::<String>::new(), "the next turn builds its lines from the rows" };
}

/// A model can use a call id again. Forgetting what one result rests on leaves the saved line of the other as it is,
/// whichever came first. A result with a note after its JSON is cleaned too.
#[tokio::test]
async fn a_forget_leaves_the_saved_result_of_another_call_with_the_same_id() {
    let f = fx("lines_shared_call_id").await;
    let conv = f.sess.id;
    let result = |id: &str, call: &str, tool: &str, text: &str| {
        json!({"type": "message", "id": id, "message": {"role": "toolResult", "toolCallId": call, "toolName": tool,
            "isError": false, "content": [{"type": "text", "text": text}]}}).to_string()
    };
    let bees = r#"{"answer":"The person keeps bees.","sources":["msg:a:bees"]}"#;
    let kiln = r#"{"answer":"The kiln is blue.","sources":["msg:a:kiln"]}"#;
    let hit_bees = r#"{"hits":[{"ref":"msg:a:bees","kind":"msg","excerpt":"I keep bees."}]}"#;
    let noted_bees = &format!("{hit_bees}\nNote: a third call.");
    let noted_kiln = r#"{"hits":[{"ref":"msg:a:kiln","kind":"msg","excerpt":"The kiln is blue."}]}
Note: a third call."#;
    let texts = [
        ("call_1", "ask", bees),
        ("call_1", "ask", kiln),
        ("call_2", "ask", kiln),
        ("call_2", "ask", bees),
        ("call_3", "search", hit_bees),
        ("call_3", "search", noted_kiln),
        ("call_4", "search", noted_kiln),
        ("call_4", "search", hit_bees),
        ("call_5", "search", hit_bees),
        ("call_5", "search", noted_bees),
        ("call_6", "search", noted_bees),
    ];
    let ids: Vec<String> = (0..texts.len()).map(|n| format!("m{n}")).collect();
    for (id, (call, tool, text)) in ids.iter().zip(texts) {
        f.append(&result(id, call, tool, text)).await;
    }
    let o = &f.owner;
    insert_turn_msg(o, conv, "a", "complete", "a:bees", None, "I keep bees.").await;
    let (running, _, _) =
        insert_turn_msg(o, conv, "a", "running", "a:kiln", None, "The kiln is blue.").await;
    let aside = open_conv(o, "a", "goal").await;
    let (_, order, _) =
        insert_turn_msg(o, aside, "a", "running", "a:order", None, "Forget it.").await;
    ex!(
        o,
        "UPDATE talk.messages SET turn_id = $1 WHERE split_part(uid, ':', -2) = ANY($2)",
        running,
        ids
    );
    let forgotten: String = sc! { &f.store, "a", |tx| {
        Ok(tx.query_one("SELECT outcome FROM talk.forget_message('a:bees', $1, 'owner')", &[&order]).await?.get(0))
    } };
    eq! { forgotten, "forgotten" };

    let lines = f.rows().await.0;
    let rows: Vec<String> =
        rows! { o, "SELECT content FROM talk.messages WHERE role = 'tool' ORDER BY message_id" };
    eq! { (lines.len(), rows.len()), (texts.len(), texts.len()) };
    let mut wrong = Vec::new();
    for (n, (call, tool, text)) in texts.into_iter().enumerate() {
        if text.contains("kiln") {
            if lines[n] != result(&ids[n], call, tool, text) || rows[n] != text {
                wrong.push(format!("{} {call} lost its text", ids[n]));
            }
        } else {
            for (place, now) in [("line", &lines[n]), ("row", &rows[n])] {
                if now.contains("keep") {
                    wrong.push(format!("{} {call} {place} keeps the words", ids[n]));
                }
            }
        }
    }
    eq! { wrong, Vec::<String>::new() };
}
