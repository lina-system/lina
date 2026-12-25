//! Forgetting what a goal had read is noted on the goal unless it is done (lina#2560): for each reader, in the transaction of the
//! request, whichever kind of item it names, and when a channel room is left out. A line that goes or changes in any
//! other way leaves no note, and neither does one that another source keeps.

use std::time::Duration;

use serde_json::json;
use tokio_postgres::Client;

use crate::*;

const WORK: &str = "INSERT INTO world.agents(agent_id, model) VALUES ('a', 'test');
    INSERT INTO talk.conversations(conversation_id, agent_id, kind, system_prompt) VALUES
        ('00000000-0000-0000-0000-0000000000c1', 'a', 'app', 'Sample'),
        ('00000000-0000-0000-0000-0000000000c2', 'a', 'goal', 'Sample');
    INSERT INTO talk.turns(turn_id, agent_id, conversation_id, state, model, reasoning_effort) VALUES
        ('00000000-0000-0000-0000-0000000000d1', 'a', '00000000-0000-0000-0000-0000000000c1', 'complete', 'm', 'medium'),
        ('00000000-0000-0000-0000-0000000000d2', 'a', '00000000-0000-0000-0000-0000000000c2', 'complete', 'm', 'medium'),
        ('00000000-0000-0000-0000-0000000000d3', 'a', '00000000-0000-0000-0000-0000000000c1', 'running', 'm', 'medium');
    INSERT INTO talk.messages(uid, source, agent_id, session_id, role, content, content_sha256, speaker, grade, ts, turn_id) VALUES
        ('told', 'agent', 'a', 's', 'user', 'The chairs are blue.', 'x1', 'owner', 'owner', now(), NULL),
        ('page', 'agent', 'a', 's', 'tool', '12 apples, 17 pears', 'x2', NULL, NULL, now(), '00000000-0000-0000-0000-0000000000d1'),
        ('list', 'agent', 'a', 's', 'tool', '12 apples, 17 pears', 'x5', NULL, NULL, now(), '00000000-0000-0000-0000-0000000000d1'),
        ('bill', 'agent', 'a', 's', 'tool', '12 apples, 17 pears', 'x6', NULL, NULL, now(), '00000000-0000-0000-0000-0000000000d1'),
        ('turn', 'agent', 'a', 's', 'user', 'Sum this up.', 'x3', 'owner', 'owner', now(), '00000000-0000-0000-0000-0000000000d1'),
        ('order', 'agent', 'a', 's', 'user', 'Forget it.', 'x4', 'owner', 'owner', now(), '00000000-0000-0000-0000-0000000000d3');
    INSERT INTO goals.goals(goal_id, agent, conversation_id, title, direction) VALUES
        ('00000000-0000-0000-0000-0000000000a1', 'a', '00000000-0000-0000-0000-0000000000c2', 'Garden', 'Count');
    INSERT INTO goals.tasks(task_id, goal_id, n, title, done_when, kind, brief, tool) VALUES
        ('00000000-0000-0000-0000-0000000000b1', '00000000-0000-0000-0000-0000000000a1', 1, 'Fruit', 'Checked', 'other', 'Count', 'subagent'),
        ('00000000-0000-0000-0000-0000000000b2', '00000000-0000-0000-0000-0000000000a1', 2, 'Nuts', 'Checked', 'other', 'Count', 'subagent');
    INSERT INTO goals.runs(run_id, task_id, attempt, brief, started_by) VALUES
        ('00000000-0000-0000-0000-0000000000f1', '00000000-0000-0000-0000-0000000000b1', 1, 'Count', 'plan'),
        ('00000000-0000-0000-0000-0000000000f2', '00000000-0000-0000-0000-0000000000b2', 1, 'Count', 'plan');";
const SESSION: (&str, &str) = ("turn_id", "00000000-0000-0000-0000-0000000000d2");
const RUN: (&str, &str) = ("run_id", "00000000-0000-0000-0000-0000000000f1");
const OTHER_RUN: (&str, &str) = ("run_id", "00000000-0000-0000-0000-0000000000f2");

async fn read(a: &Client, (by, id): (&str, &str), via: &str, item: &str, item_id: i64) {
    let sql =
        format!("INSERT INTO memory.reads({by}, via, {item}) VALUES ('{id}', '{via}', {item_id})");
    exec(a, &sql).await;
}

/// Who the notes since the last call are of. One request may leave several of the same reader.
async fn noted(o: &Client, seen: &mut i64) -> Vec<String> {
    let sql = "SELECT DISTINCT CASE WHEN run_id IS NULL THEN 'session' ELSE 'run ' || right(run_id::text, 1) END
        FROM goals.withdrawn_grounds WHERE ground_id > $1 ORDER BY 1";
    let new = q1(o, sql, &[&*seen]).await;
    let last = "SELECT coalesce(max(ground_id), 0) FROM goals.withdrawn_grounds";
    *seen = one(o, last, &[]).await;
    new
}

async fn receipts(o: &Client) -> i64 {
    count_of(o, "SELECT count(*) FROM memory.reads", &[]).await
}

/// A line drawn from a message, or from a passage of a kept source.
async fn line(a: &Client, page: &str, text: &str, messages: &[i64], spans: &[i64]) -> i64 {
    let sql = "SELECT memory.add_line(memory.page_of($1, false), NULL, current_date, $2, $3, $4)";
    one(a, sql, &[&page, &text, &messages, &spans]).await
}

/// Two passages of one source that overlap, and a line drawn from the first.
async fn passages(o: &Client, a: &Client, uid: &str) -> (i64, i64, i64, i64) {
    let keep = "INSERT INTO memory.sources(agent_id, turn_id, message_id, kind, origin, sha256, bytes, body)
        SELECT 'a', turn_id, $1, 'file', $2, encode(sha256('12 apples, 17 pears'::bytea), 'hex'), 19, '12 apples, 17 pears'
        FROM talk.messages WHERE message_id = $1 RETURNING source_id";
    let source: i64 = one(a, keep, &[&message(o, uid).await, &uid]).await;
    let first: i64 = one(a, "SELECT memory.add_span($1, 0, 9)", &[&source]).await;
    let second: i64 = one(a, "SELECT memory.add_span($1, 5, 15)", &[&source]).await;
    let text = format!("Twelve apples in {uid}");
    let line = line(a, "person:grocer", &text, &[], &[first]).await;
    (source, first, second, line)
}

/// A summary of the turn `d1`.
const LEAF: &str =
    "INSERT INTO memory.summaries(agent_id, conversation_id, depth, from_turn, to_turn, text)
    SELECT 'a', conversation_id, 0, seq, seq, 'Leaf.' FROM talk.turns
    WHERE turn_id = '00000000-0000-0000-0000-0000000000d1' RETURNING summary_id";

async fn message(o: &Client, uid: &str) -> i64 {
    let sql = "SELECT message_id FROM talk.messages WHERE uid = $1";
    one(o, sql, &[&uid]).await
}

async fn channel_line(o: &Client, a: &Client, key: &str, text: &str) -> i64 {
    let sql = "SELECT message_id FROM channels.messages WHERE key = $1";
    let source: i64 = one(o, sql, &[&key]).await;
    let add = "SELECT channels.add_line(memory.page_for('person','ferry','{}',false,true), NULL, current_date, $1, $2)";
    one(a, add, &[&text, &source]).await
}

#[tokio::test]
async fn each_kind_of_request_to_forget_is_noted() {
    let (db, o) = open_owner("grounds_noted").await;
    exec(&o, WORK).await;
    exec(&o, include_str!("../fixtures/channels/confirmation.sql")).await;
    let a = agent(&db, "a").await;
    let order = message(&o, "order").await;
    let forgotten = async |call: &str, id: i64| {
        let sql = format!("SELECT outcome FROM {call}");
        let outcome: String = one(&a, &sql, &[&id, &order]).await;
        assert_eq!(outcome, "forgotten", "{call}");
    };
    let mut seen = 0;

    // A line. The session read it twice and the run once.
    let chairs = line(
        &a,
        "person:orchard",
        "Blue chairs",
        &[message(&o, "told").await],
        &[],
    )
    .await;
    for (by, via) in [(SESSION, "open"), (SESSION, "search"), (RUN, "open")] {
        read(&a, by, via, "line_id", chairs).await;
    }
    let forget_line = "memory.forget_line($1, $2, 'owner', NULL)";
    exec(&a, "BEGIN").await;
    forgotten(forget_line, chairs).await;
    exec(&a, "ROLLBACK").await;
    assert!(
        noted(&o, &mut seen).await.is_empty(),
        "a request that was rolled back left a note"
    );
    forgotten(forget_line, chairs).await;
    assert_eq!(
        noted(&o, &mut seen).await,
        ["run 1", "session"],
        "a forgotten line was not noted for each reader"
    );
    let again = format!("SELECT outcome FROM {forget_line}");
    let again: String = one(&a, &again, &[&chairs, &order]).await;
    assert_eq!(again, "already_forgotten");
    assert!(noted(&o, &mut seen).await.is_empty());

    // A message, with the passage kept from it and the line drawn from that.
    let (_, span, _, apples) = passages(&o, &a, "page").await;
    read(&a, SESSION, "open", "span_id", span).await;
    read(&a, RUN, "open", "line_id", apples).await;
    forgotten(
        "talk.forget_message((SELECT uid FROM talk.messages WHERE message_id = $1), $2, 'owner')",
        message(&o, "page").await,
    )
    .await;
    assert_eq!(noted(&o, &mut seen).await, ["run 1", "session"]);

    // A kept source.
    let (source, span, _, apples) = passages(&o, &a, "list").await;
    read(&a, SESSION, "open", "span_id", span).await;
    read(&a, RUN, "open", "line_id", apples).await;
    forgotten("memory.forget_source($1, $2, 'owner')", source).await;
    assert_eq!(noted(&o, &mut seen).await, ["run 1", "session"]);

    // A passage, with the one that overlaps it.
    let (_, span, overlaps, apples) = passages(&o, &a, "bill").await;
    read(&a, SESSION, "open", "span_id", overlaps).await;
    read(&a, RUN, "open", "line_id", apples).await;
    forgotten("memory.forget_span($1, $2, 'owner')", span).await;
    assert_eq!(noted(&o, &mut seen).await, ["run 1", "session"]);

    // A summary goes with a message of its turn.
    let summary: i64 = one(&o, LEAF, &[]).await;
    read(&a, RUN, "summary", "summary_id", summary).await;
    forgotten(
        "talk.forget_message((SELECT uid FROM talk.messages WHERE message_id = $1), $2, 'owner')",
        message(&o, "turn").await,
    )
    .await;
    assert_eq!(noted(&o, &mut seen).await, ["run 1"]);

    // A summary of another turn, in which a tool had shown the forgotten line. Nobody else had read the line.
    let shelves = line(
        &a,
        "person:joiner",
        "Pine shelves",
        &[message(&o, "told").await],
        &[],
    )
    .await;
    let shown = "INSERT INTO talk.messages(uid, source, agent_id, session_id, role, tool_name, tool_call_id, content, content_sha256, ts, turn_id, conversation_id)
        SELECT 'shown', 'agent', 'a', 's', 'tool', 'open', 'c1', $1, 'x7', now(), turn_id, conversation_id
        FROM talk.turns WHERE turn_id = '00000000-0000-0000-0000-0000000000d1'";
    let result = json!({"ref": format!("line:{shelves}"), "kind": "line", "text": "Pine shelves"});
    run(&o, shown, &[&result.to_string()]).await;
    let summary: i64 = one(&o, LEAF, &[]).await;
    read(&a, RUN, "summary", "summary_id", summary).await;
    forgotten(forget_line, shelves).await;
    assert_eq!(
        noted(&o, &mut seen).await,
        ["run 1"],
        "a summary that quotes a forgotten line was not noted"
    );

    // A page.
    let told = message(&o, "told").await;
    let tables = line(&a, "person:joiner", "Oak tables", &[told], &[]).await;
    read(&a, SESSION, "search", "line_id", tables).await;
    let page = "SELECT p.page_id FROM memory.pages p JOIN memory.lines l ON l.page_slug = p.slug WHERE l.line_id = $1";
    let page: i64 = one(&o, page, &[&tables]).await;
    forgotten(
        "memory.forget_page((SELECT slug FROM memory.pages WHERE page_id = $1), false, $2, 'owner')",
        page,
    )
    .await;
    assert_eq!(noted(&o, &mut seen).await, ["session"]);

    // A channel message, and then the other room as a whole.
    let sailing = channel_line(&o, &a, "3", "First sailing").await;
    read(&a, RUN, "open", "line_id", sailing).await;
    let third = "SELECT message_id FROM channels.messages WHERE key = '3'";
    let third: i64 = one(&o, third, &[]).await;
    forgotten("memory.forget_channel($1, $2, 'owner')", third).await;
    assert_eq!(noted(&o, &mut seen).await, ["run 1"]);
    let ferry = channel_line(&o, &a, "1", "Ferry at nine").await;
    read(&a, SESSION, "search", "line_id", ferry).await;
    db.lina_core(&["keep", "channels", "leave-out", "sample", "self", "a"]);
    assert_eq!(noted(&o, &mut seen).await, ["session"]);

    assert_eq!(receipts(&o).await, 0);
    let named = "SELECT count(*) FROM goals.withdrawn_grounds WHERE lines IS NOT NULL OR findings IS NOT NULL";
    assert_eq!(count_of(&o, named, &[]).await, 0, "a note names its source");
}

/// The forget of a channel message and of a rule clean the earlier results themselves (lina#2505). A summary that goes
/// with such a result is noted like that of a forgotten line.
#[tokio::test]
async fn a_summary_of_a_result_that_showed_a_channel_message_or_a_rule_is_noted() {
    let (db, o) = open_owner("grounds_results").await;
    exec(&o, WORK).await;
    exec(&o, include_str!("../fixtures/channels/confirmation.sql")).await;
    let a = agent(&db, "a").await;
    let order = message(&o, "order").await;
    let mut seen = 0;
    let shown = "INSERT INTO talk.messages(uid, source, agent_id, session_id, role, tool_name, tool_call_id, content, content_sha256, ts, turn_id, conversation_id)
        SELECT $1, 'agent', 'a', 's', 'tool', $1, $1, $2, 'x7', now(), turn_id, conversation_id
        FROM talk.turns WHERE turn_id = '00000000-0000-0000-0000-0000000000d1'";
    let summary = async || {
        let summary: i64 = one(&o, LEAF, &[]).await;
        read(&a, RUN, "summary", "summary_id", summary).await;
    };

    let ferry = channel_line(&o, &a, "3", "First sailing").await;
    let result = json!({"ref": format!("line:{ferry}"), "kind": "line", "text": "First sailing"});
    run(&o, shown, &[&"open", &result.to_string()]).await;
    summary().await;
    let third = "SELECT message_id FROM channels.messages WHERE key = '3'";
    let third: i64 = one(&o, third, &[]).await;
    let forget = "SELECT outcome FROM memory.forget_channel($1, $2, 'owner')";
    let outcome: String = one(&a, forget, &[&third, &order]).await;
    assert_eq!(outcome, "forgotten");
    assert_eq!(
        noted(&o, &mut seen).await,
        ["run 1"],
        "a summary that quotes a forgotten channel message was not noted"
    );

    let rule = "00000000-0000-0000-0000-0000000000e1";
    let add = "INSERT INTO memory.standing_rules (rule_id, version, kind, scope, agent_id, statement, source_uid, said_at, recorded_by, status)
        VALUES ('00000000-0000-0000-0000-0000000000e1', 1, 'conduct', 'agent', 'agent:a', 'Always count twice.', 'turn', now(), 'agent:a', 'active')";
    exec(&o, add).await;
    let result = json!([{"id": rule, "version": 1, "text": "Always count twice."}]);
    run(&o, shown, &[&"rule", &result.to_string()]).await;
    summary().await;
    exec(&a, "BEGIN").await;
    exec(&a, &format!("SELECT talk.forget_rule_calls('{rule}')")).await;
    let forget = format!("SELECT memory.forget_rule('{rule}', $1, 'owner')");
    let outcome: String = one(&a, &forget, &[&order]).await;
    exec(&a, "COMMIT").await;
    assert_eq!(outcome, "forgotten");
    assert_eq!(
        noted(&o, &mut seen).await,
        ["run 1"],
        "a summary that quotes a forgotten rule was not noted"
    );
    assert_eq!(receipts(&o).await, 0);
}

#[tokio::test]
async fn a_line_that_another_source_keeps_is_still_a_ground() {
    let (db, o) = open_owner("grounds_kept").await;
    exec(&o, WORK).await;
    exec(&o, include_str!("../fixtures/channels/confirmation.sql")).await;
    // Today a line goes with the first of its sources. Here it outlives one, as it will once that rule changes.
    exec(
        &o,
        "ALTER TABLE memory.line_sources DISABLE TRIGGER line_sources_drop_line;
        ALTER TABLE memory.line_channel_sources DISABLE TRIGGER line_channel_sources_drop_line",
    )
    .await;
    let a = agent(&db, "a").await;
    let order = message(&o, "order").await;
    let (told, other) = (message(&o, "told").await, message(&o, "turn").await);
    let forgotten = async |call: &str, id: i64| {
        let sql = format!("SELECT outcome FROM {call}");
        let outcome: String = one(&a, &sql, &[&id, &order]).await;
        assert_eq!(outcome, "forgotten", "{call}");
    };
    let mut seen = 0;

    let chairs = line(&a, "person:orchard", "Blue chairs", &[told, other], &[]).await;
    read(&a, SESSION, "open", "line_id", chairs).await;
    forgotten(
        "talk.forget_message((SELECT uid FROM talk.messages WHERE message_id = $1), $2, 'owner')",
        told,
    )
    .await;
    assert!(
        noted(&o, &mut seen).await.is_empty(),
        "a kept line was noted with its message"
    );

    let (source, span, _, _) = passages(&o, &a, "page").await;
    let apples = line(&a, "person:orchard", "Many apples", &[other], &[span]).await;
    read(&a, RUN, "open", "line_id", apples).await;
    forgotten("memory.forget_source($1, $2, 'owner')", source).await;
    assert!(
        noted(&o, &mut seen).await.is_empty(),
        "a kept line was noted with its passage"
    );

    let ferry = channel_line(&o, &a, "1", "Ferry at nine").await;
    let link = "INSERT INTO memory.line_sources (line_id, message_id) VALUES ($1, $2)";
    run(&o, link, &[&ferry, &other]).await;
    read(&a, SESSION, "search", "line_id", ferry).await;
    db.lina_core(&["keep", "channels", "leave-out", "sample", "self", "a"]);
    assert!(
        noted(&o, &mut seen).await.is_empty(),
        "a kept line was noted with its room"
    );

    let kept = "SELECT count(*) FROM memory.lines WHERE line_id = ANY($1)";
    assert_eq!(count_of(&o, kept, &[&vec![chairs, apples, ferry]]).await, 3);

    // Who read the forgotten passage itself lost a ground, whatever became of the line.
    let (_, span, _, _) = passages(&o, &a, "list").await;
    let pears = line(&a, "person:orchard", "Many pears", &[other], &[span]).await;
    read(&a, RUN, "open", "line_id", pears).await;
    read(&a, RUN, "open", "span_id", span).await;
    forgotten("memory.forget_span($1, $2, 'owner')", span).await;
    assert_eq!(
        noted(&o, &mut seen).await,
        ["run 1"],
        "a passage that was read and went was not noted"
    );
}

#[tokio::test]
async fn a_stopped_goal_is_noted_and_a_done_one_is_not() {
    let (db, o) = open_owner("grounds_stopped").await;
    exec(&o, WORK).await;
    let a = agent(&db, "a").await;
    let (told, order) = (message(&o, "told").await, message(&o, "order").await);
    let mut seen = 0;
    let end = "UPDATE goals.goals SET state = $1, state_at = now()";
    let forget = "SELECT outcome FROM memory.forget_line($1, $2, 'owner', NULL)";
    for (state, text, who) in [
        ("stopped", "Blue chairs", vec!["session"]),
        ("done", "Oak tables", vec![]),
    ] {
        let line = line(&a, "person:orchard", text, &[told], &[]).await;
        read(&a, SESSION, "open", "line_id", line).await;
        run(&o, end, &[&state]).await;
        let outcome: String = one(&a, forget, &[&line, &order]).await;
        assert_eq!(outcome, "forgotten");
        assert_eq!(
            noted(&o, &mut seen).await,
            who,
            "who is noted of a goal that is {state}"
        );
    }
}

#[tokio::test]
async fn leaving_a_room_out_locks_its_messages_before_its_lines() {
    let (db, o) = open_owner("grounds_order").await;
    exec(&o, WORK).await;
    exec(&o, include_str!("../fixtures/channels/confirmation.sql")).await;
    let a = agent(&db, "a").await;
    let ferry = channel_line(&o, &a, "1", "Ferry at nine").await;

    // Another message of the room is held, as the extraction holds the one it reads before it locks a line.
    exec(&o, "BEGIN").await;
    exec(
        &o,
        "SELECT FROM channels.messages WHERE key = '2' FOR SHARE",
    )
    .await;
    let left = tokio::task::spawn_blocking(move || {
        db.lina_core(&["keep", "channels", "leave-out", "sample", "self", "a"]);
        db
    });
    let waits = "SELECT EXISTS (SELECT FROM pg_locks WHERE NOT granted AND pg_backend_pid() = ANY(pg_blocking_pids(pid)))";
    tokio::time::timeout(Duration::from_secs(60), async {
        while !one::<bool>(&o, waits, &[]).await {}
    })
    .await
    .expect("leaving the room out waits for the message");
    let free = "SELECT line_id FROM memory.lines WHERE line_id = $1 FOR UPDATE NOWAIT";
    let free = o.query_one(free, &[&ferry]).await;
    assert!(
        free.is_ok(),
        "leaving a room out holds a line while it waits for a message: {free:?}"
    );
    exec(&o, "COMMIT").await;
    let _db = left.await.unwrap();
    let kept = "SELECT count(*) FROM memory.lines WHERE line_id = $1";
    assert_eq!(count_of(&o, kept, &[&ferry]).await, 0);
}

#[tokio::test]
async fn what_is_no_request_to_forget_leaves_no_note() {
    let (db, o) = open_owner("grounds_silent").await;
    exec(&o, WORK).await;
    let a = agent(&db, "a").await;
    let told = message(&o, "told").await;
    let mut seen = 0;

    // An edit of the Brain file takes the line and its receipt.
    let index = async |sha: &str, text: &str| {
        let pages = json!([{
            "slug": "tea", "path": "tea.md", "type": "concept", "title": "Tea", "compiled": "",
            "sha256": sha.repeat(64), "lines": [{"at": "2026-01-01", "grade": "owner", "text": text}],
        }]);
        o.execute("SELECT memory.index('head', $1)", &[&pages])
            .await
            .unwrap();
    };
    index("a", "Tea is green.").await;
    let in_file = "SELECT line_id FROM memory.lines WHERE in_file";
    read(&a, SESSION, "open", "line_id", one(&o, in_file, &[]).await).await;
    index("b", "Tea is black.").await;
    assert_eq!(receipts(&o).await, 0);
    assert!(noted(&o, &mut seen).await.is_empty(), "an edit was noted");

    // A line that goes without a request, as when an account is split from a person.
    let chairs = line(&a, "person:orchard", "Blue chairs", &[told], &[]).await;
    read(&a, SESSION, "open", "line_id", chairs).await;
    run(
        &o,
        "DELETE FROM memory.lines WHERE line_id = $1",
        &[&chairs],
    )
    .await;
    assert_eq!(receipts(&o).await, 0);
    assert!(
        noted(&o, &mut seen).await.is_empty(),
        "a line that only went was noted"
    );

    // The run goes, and not what it had read.
    let tables = line(&a, "person:joiner", "Oak tables", &[told], &[]).await;
    read(&a, OTHER_RUN, "open", "line_id", tables).await;
    let gone = "DELETE FROM goals.runs WHERE run_id = '00000000-0000-0000-0000-0000000000f2'";
    exec(&o, gone).await;
    assert_eq!(receipts(&o).await, 0);
    assert!(
        noted(&o, &mut seen).await.is_empty(),
        "a deleted run left a note"
    );

    // A correction keeps the old line beside its successor.
    read(&a, SESSION, "open", "line_id", tables).await;
    let correct = "SELECT outcome FROM memory.remember_line(memory.page_of('person:joiner', false), current_date,
        'The joiner now builds only shelves from pine', $1, $2, NULL)";
    assert_eq!(one::<String>(&a, correct, &[&told, &tables]).await, "added");
    assert!(
        noted(&o, &mut seen).await.is_empty(),
        "a correction was noted"
    );
}

#[tokio::test]
async fn an_owner_page_that_leaves_the_files_leaves_no_note() {
    let (db, o) = open_owner("grounds_page").await;
    exec(&o, WORK).await;
    let a = agent(&db, "a").await;
    let page = |slug: &str, text: &str| {
        json!({
            "slug": slug, "path": format!("{slug}.md"), "type": "concept", "title": slug, "compiled": "",
            "sha256": "a".repeat(64), "lines": [{"at": "2026-01-01", "grade": "owner", "text": text}],
        })
    };
    let (tea, cup) = (
        page("tea", "Tea is green."),
        page("cup", "The cup is tall."),
    );
    let index = "SELECT memory.index('head', $1)";
    o.execute(index, &[&json!([tea, cup])]).await.unwrap();
    let line = "SELECT line_id FROM memory.lines WHERE page_slug = 'cup'";
    read(&a, SESSION, "open", "line_id", one(&o, line, &[]).await).await;
    o.execute(index, &[&json!([tea])]).await.unwrap();
    assert_eq!(receipts(&o).await, 0);
    assert!(
        noted(&o, &mut 0).await.is_empty(),
        "a removed page was noted"
    );
}

#[tokio::test]
async fn a_message_deleted_without_a_request_leaves_no_note() {
    let (db, o) = open_owner("grounds_deleted").await;
    exec(&o, WORK).await;
    let a = agent(&db, "a").await;
    let turn = message(&o, "turn").await;
    let tables = line(&a, "person:joiner", "Oak tables", &[turn], &[]).await;
    read(&a, SESSION, "open", "line_id", tables).await;
    let summary: i64 = one(&o, LEAF, &[]).await;
    read(&a, RUN, "summary", "summary_id", summary).await;
    run(
        &o,
        "DELETE FROM talk.messages WHERE message_id = $1",
        &[&turn],
    )
    .await;
    assert_eq!(receipts(&o).await, 0);
    assert!(
        noted(&o, &mut 0).await.is_empty(),
        "a plain delete was noted"
    );
}

#[tokio::test]
async fn linking_two_people_and_splitting_them_leaves_no_note() {
    let (db, o) = open_owner("grounds_people").await;
    exec(&o, WORK).await;
    exec(&o, include_str!("../fixtures/channels/confirmation.sql")).await;
    exec(
        &o,
        "INSERT INTO channels.accounts(channel, key, name) VALUES ('sample', 'f1', 'Ferry'), ('sample', 'f2', 'Ferry');
        UPDATE channels.messages m SET sender = a.account_id FROM channels.accounts a
            WHERE (m.key, a.key) IN (('1', 'f1'), ('2', 'f2'));
        INSERT INTO memory.link_proposals(n, account_a, account_b, evidence)
            SELECT 1, min(account_id), max(account_id), jsonb_build_object('name', 'Ferry')
            FROM channels.accounts WHERE key IN ('f1', 'f2')",
    )
    .await;
    let a = agent(&db, "a").await;
    let ferry = channel_line(&o, &a, "1", "Ferry at nine").await;
    let link = "INSERT INTO memory.line_channel_sources(line_id, message_id)
        SELECT $1, message_id FROM channels.messages WHERE key = '2'";
    run(&o, link, &[&ferry]).await;
    read(&a, SESSION, "open", "line_id", ferry).await;

    db.lina_core(&["roster", "answer", "1", "same"]);
    assert_eq!(receipts(&o).await, 1, "linking keeps what was read");
    // Splitting them again deletes the line that rests on both, with its receipt.
    db.lina_core(&["roster", "split", "sample", "f1"]);
    assert_eq!(receipts(&o).await, 0);
    assert!(
        noted(&o, &mut 0).await.is_empty(),
        "linking or splitting people was noted"
    );
}
