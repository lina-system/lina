//! What an open goal had read is noted on it when it is withdrawn (lina#2560): once for each reader, in the transaction
//! of the withdrawal, whichever way the source goes, and never for work that is itself deleted.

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

/// Who each note since the last call is of, oldest first.
async fn noted(o: &Client, seen: &mut usize) -> Vec<String> {
    let sql =
        "SELECT CASE WHEN run_id IS NULL THEN 'session' ELSE 'run ' || right(run_id::text, 1) END
        FROM goals.withdrawn_grounds ORDER BY ground_id";
    let all = query_strs(o, sql).await;
    let new = all[*seen..].to_vec();
    *seen = all.len();
    new
}

async fn message(o: &Client, uid: &str) -> i64 {
    let sql = "SELECT message_id FROM talk.messages WHERE uid = $1";
    one(o, sql, &[&uid]).await
}

async fn channel_line(o: &Client, a: &Client, key: &str, text: &str) -> i64 {
    let sql = "SELECT message_id FROM memory.channel_messages WHERE key = $1";
    let source: i64 = one(o, sql, &[&key]).await;
    let add = "SELECT memory.add_channel_line(memory.page_for('person','ferry','{}',false,true), NULL, current_date, $1, $2)";
    one(a, add, &[&text, &source]).await
}

#[tokio::test]
async fn each_way_of_withdrawing_is_noted_once() {
    let (db, o) = open_owner("grounds_noted").await;
    exec(&o, WORK).await;
    exec(&o, include_str!("../fixtures/channels/confirmation.sql")).await;
    let a = agent(&db, "a").await;
    let order = message(&o, "order").await;
    let mut seen = 0;

    // A line, forgotten on the person's order. The session read it twice and the run once.
    let add = "SELECT memory.add_line(memory.page_of('person:orchard', false), NULL, current_date, 'Blue chairs', ARRAY[$1::bigint])";
    let line: i64 = one(&a, add, &[&message(&o, "told").await]).await;
    for (by, via) in [(SESSION, "open"), (SESSION, "search"), (RUN, "open")] {
        read(&a, by, via, "line_id", line).await;
    }
    let forget = "SELECT outcome FROM memory.forget_line($1, $2, 'owner', NULL)";
    exec(&a, "BEGIN").await;
    assert_eq!(
        one::<String>(&a, forget, &[&line, &order]).await,
        "forgotten"
    );
    exec(&a, "ROLLBACK").await;
    assert!(
        noted(&o, &mut seen).await.is_empty(),
        "a withdrawal that was rolled back left a note"
    );
    assert_eq!(
        one::<String>(&a, forget, &[&line, &order]).await,
        "forgotten"
    );
    assert_eq!(
        noted(&o, &mut seen).await,
        ["run 1", "session"],
        "a forgotten line was not noted once for each reader"
    );

    // A passage, whose message is deleted.
    exec(&a, "INSERT INTO memory.sources(agent_id, turn_id, message_id, kind, origin, sha256, bytes, body)
        SELECT 'a', turn_id, message_id, 'file', 'fruit', encode(sha256('12 apples, 17 pears'::bytea), 'hex'), 19, '12 apples, 17 pears'
        FROM talk.messages WHERE uid = 'page'").await;
    let span: i64 = one(
        &a,
        "SELECT memory.add_span(source_id, 0, 9) FROM memory.sources",
        &[],
    )
    .await;
    read(&a, SESSION, "open", "span_id", span).await;
    exec(&o, "DELETE FROM talk.messages WHERE uid = 'page'").await;
    assert_eq!(noted(&o, &mut seen).await, ["session"]);

    // A summary, of a turn whose message is forgotten.
    let leaf =
        "INSERT INTO memory.summaries(agent_id, conversation_id, depth, from_turn, to_turn, text)
        SELECT 'a', conversation_id, 0, seq, seq, 'Leaf.' FROM talk.turns
        WHERE turn_id = '00000000-0000-0000-0000-0000000000d1' RETURNING summary_id";
    let summary: i64 = one(&o, leaf, &[]).await;
    read(&a, RUN, "summary", "summary_id", summary).await;
    let forget = "SELECT outcome FROM talk.forget_message('turn', $1, 'owner')";
    assert_eq!(one::<String>(&a, forget, &[&order]).await, "forgotten");
    assert_eq!(noted(&o, &mut seen).await, ["run 1"]);

    // A line from a channel room that is left out.
    let line = channel_line(&o, &a, "1", "Ferry at nine").await;
    read(&a, SESSION, "search", "line_id", line).await;
    db.lina_core(&["keep", "channels", "leave-out", "sample", "self", "a"]);
    assert_eq!(noted(&o, &mut seen).await, ["session"]);

    // The run goes, and not what it had read.
    let line = channel_line(&o, &a, "3", "First sailing").await;
    read(&a, OTHER_RUN, "open", "line_id", line).await;
    exec(
        &o,
        "DELETE FROM goals.runs WHERE run_id = '00000000-0000-0000-0000-0000000000f2'",
    )
    .await;
    let receipts = "SELECT count(*) FROM memory.reads WHERE line_id = $1";
    assert_eq!(count_of(&o, receipts, &[&line]).await, 0);
    assert!(noted(&o, &mut seen).await.is_empty());
}
