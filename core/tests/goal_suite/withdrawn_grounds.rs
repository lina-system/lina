//! Forgetting a source holds the outward act that rests on it (lina#2560): an approval given before is not used, a card
//! opened before is not approved unread, and an act that had already started is recorded and not done again. Leaving a
//! room out does the same. An edit of the Brain file and a correction hold nothing.

use std::time::Duration;

use lina_core::goals::Begun;
use lina_core::permissions::outward::WITHDRAWN;
use tokio_postgres::Client;
use tokio_postgres::types::ToSql;

use crate::common::*;
use crate::outward::{acts, approve, ask, card, declare, draft, open_cards, running_on, spent};

const TOLD: &str = "The vendor still has blue chairs.";

/// Who read the source: a turn of the goal's own session, or one run.
#[derive(Clone, Copy)]
enum Reader {
    Session(Uuid),
    Run(RunId),
}

async fn owner(db: &Database) -> Client {
    let (client, connection) = tokio_postgres::connect(&db.owner_dsn(), tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    client
}

/// What the person said, as a stored message.
async fn told(o: &Client, uid: &str, turn: Option<Uuid>) -> i64 {
    let sql = "INSERT INTO talk.messages (uid, source, agent_id, session_id, role, speaker, grade, scope, content, content_sha256, ts, turn_id)
        VALUES ($1, 'agent', 'alpha', 's', 'user', 'owner', 'owner', 'agent', $2, 'x', now(), $3) RETURNING message_id";
    let row = o.query_one(sql, &[&uid, &TOLD, &turn]).await.unwrap();
    row.get(0)
}

async fn turn(o: &Client, conversation: Uuid, state: &str) -> Uuid {
    let sql = "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
        VALUES (gen_random_uuid(), 'alpha', $1, $2, 'test-model', 'medium') RETURNING turn_id";
    let row = o.query_one(sql, &[&conversation, &state]).await.unwrap();
    row.get(0)
}

/// The receipt of `by`, which opened the line.
async fn receive(o: &Client, s: &Store, by: Reader, line: i64) {
    let (turn, run): (Option<Uuid>, Option<Uuid>) = match by {
        Reader::Session(conversation) => (Some(turn(o, conversation, "complete").await), None),
        Reader::Run(run) => (None, Some(run.0)),
    };
    scoped(s, "alpha", async |tx| {
        let receipt =
            "INSERT INTO memory.reads (turn_id, run_id, via, line_id) VALUES ($1, $2, 'open', $3)";
        tx.execute(receipt, &[&turn, &run, &line]).await?;
        Ok(())
    })
    .await;
}

/// A line that was read, and the message of the person that orders LINA to forget it.
struct Source {
    line: i64,
    order: i64,
    turn: Uuid,
}

async fn read(o: &Client, s: &Store, by: Reader) -> Source {
    let message = told(o, "told-line", None).await;
    let add = "SELECT memory.add_line(memory.page_of('person:vendor', false), NULL, current_date, $1, ARRAY[$2::bigint])";
    let line = sq1::<i64>(s, "alpha", add, &[&TOLD, &message]).await;
    receive(o, s, by, line).await;
    let (turn, order) = ordered(o, s).await;
    Source { line, order, turn }
}

/// A running turn and the message in it that orders LINA to forget something.
async fn ordered(o: &Client, s: &Store) -> (Uuid, i64) {
    let turn = turn(o, goal_conv(s, "alpha").await, "running").await;
    (turn, told(o, "order", Some(turn)).await)
}

/// The person has LINA forget what was read. It waits for no transaction of an act, so a test may call it inside one.
async fn forget(o: &Client, source: &Source) {
    let line = "memory.forget_line($1, $2, 'owner', NULL)";
    forget_item(o, line, &source.line, source.order).await;
}

async fn forget_item(o: &Client, call: &str, item: &(dyn ToSql + Sync), order: i64) {
    let done = tokio::time::timeout(Duration::from_secs(60), async {
        let scope = "SELECT set_config('lina.agent_id', 'alpha', false)";
        o.query_one(scope, &[]).await.unwrap();
        let sql = format!("SELECT outcome FROM {call}");
        let row = o.query_one(sql.as_str(), &[item, &order]).await;
        assert_eq!(row.unwrap().get::<_, String>(0), "forgotten");
    });
    done.await
        .expect("the request to forget waits for no lock of the act");
}

/// The vendor's page with these lines. Gives its ref and the lines.
async fn page(o: &Client, s: &Store, texts: &[&str]) -> (String, Vec<i64>) {
    let message = told(o, "told-page", None).await;
    let add = "SELECT memory.add_line(memory.page_of('person:vendor', false), NULL, current_date, $1, ARRAY[$2::bigint])";
    let mut lines = Vec::new();
    for text in texts {
        lines.push(sq1::<i64>(s, "alpha", add, &[text, &message]).await);
    }
    let slug = "SELECT 'page:' || page_slug FROM memory.lines WHERE line_id = $1";
    let row = o.query_one(slug, &[&lines[0]]).await.unwrap();
    (row.get(0), lines)
}

/// The goal's session calls the tool in a turn of its own. Gives what the tool answered.
async fn session_calls(
    (db, s): (&Database, &Store),
    (goal, conversation): (GoalId, Uuid),
    tool: &str,
    args: Value,
) -> Value {
    let m = keyed(vec![("goal", call(tool, args)), ("goal", text("Noted."))]);
    let core = Core::start(db, &m);
    talk_item(&core, goal.0, "Look it up.").await;
    wait_settled(s, conversation).await;
    let answered = messages(&asked(&m, "goal")[1]);
    let answer = answered.iter().rfind(|m| m["role"] == "tool").unwrap();
    serde_json::from_str(&content(answer)).unwrap()
}

/// The lines the newest turn of the goal's session holds a receipt of.
async fn received(o: &Client, conversation: Uuid) -> Vec<i64> {
    let sql = "SELECT ARRAY(SELECT line_id FROM memory.reads WHERE via = 'open' AND line_id IS NOT NULL AND turn_id =
            (SELECT turn_id FROM talk.turns WHERE conversation_id = $1 ORDER BY seq DESC LIMIT 1)
        ORDER BY line_id)";
    o.query_one(sql, &[&conversation]).await.unwrap().get(0)
}

/// Ends the turn of the order, which a core that starts would otherwise take for an interrupted one.
async fn end_turn(o: &Client, source: &Source) {
    let sql = "UPDATE talk.turns SET state = 'complete' WHERE turn_id = $1";
    assert_eq!(o.execute(sql, &[&source.turn]).await.unwrap(), 1);
}

/// How many receipts the work still has.
async fn receipts(o: &Client) -> i64 {
    let sql = "SELECT count(*) FROM memory.reads WHERE via = 'open'";
    o.query_one(sql, &[]).await.unwrap().get(0)
}

async fn why(s: &Store, todo: Uuid) -> String {
    q1(
        s,
        "SELECT why FROM goals.todos WHERE todo_id = $1",
        &[&todo],
    )
    .await
}

fn waits(todo: Uuid) -> Option<Begun> {
    Some(Begun::Wait { todo: TodoId(todo) })
}

#[tokio::test]
async fn a_withdrawn_source_holds_an_approved_act() {
    let (db, s) = store("grounds_hold").await;
    let o = owner(&db).await;
    let (_, conversation, task) = one_task(&s).await;
    let (_, run, claim) = running_on(&s, "m1", task, "Tell the vendor.").await;
    let source = read(&o, &s, Reader::Session(conversation)).await;
    let todo = card(ask(&s, run, claim, &draft()).await);
    assert!(!why(&s, todo).await.contains(WITHDRAWN));
    approve(&s, todo, "approve").await;

    forget(&o, &source).await;
    assert_eq!(
        ask(&s, run, claim, &draft()).await,
        waits(todo),
        "an approval given before the withdrawal started the act"
    );
    assert_eq!(todo_state(&s, todo).await, "open");
    let said = why(&s, todo).await;
    assert!(
        said.contains(WITHDRAWN) && !said.contains("blue chairs"),
        "{said}"
    );
    assert_eq!(
        ask(&s, run, claim, &draft()).await,
        waits(todo),
        "the earlier approval stays unusable"
    );
    assert!(acts(&s, task).await.is_empty());
    assert_eq!((open_cards(&s).await, spent(&s).await), (1, 0));

    // The person read it and decides again: one approve is enough, and the act goes out once.
    approve(&s, todo, "approve").await;
    assert_eq!(ask(&s, run, claim, &draft()).await, Some(Begun::Go));
    assert_eq!((open_cards(&s).await, spent(&s).await), (0, 1));
}

#[tokio::test]
async fn a_card_opened_before_the_withdrawal_is_not_approved_unread() {
    let (db, s) = store("grounds_unread").await;
    let o = owner(&db).await;
    let (_, conversation, task) = one_task(&s).await;
    let (_, run, claim) = running_on(&s, "m1", task, "Tell the vendor.").await;
    let source = read(&o, &s, Reader::Session(conversation)).await;
    let todo = card(ask(&s, run, claim, &draft()).await);
    let revision = "SELECT approval ->> 'revision' FROM goals.todos WHERE todo_id = $1";
    let shown: String = q1(&s, revision, &[&todo]).await;

    forget(&o, &source).await;
    end_turn(&o, &source).await;
    // The run asking again does not change the card while the person may be looking at it.
    assert_eq!(ask(&s, run, claim, &draft()).await, waits(todo));

    // Through the route, whose refusal has to keep what the store wrote on the card.
    let m = keyed(vec![]);
    let core = Core::start(&db, &m);
    let url = format!("/goals/items/{todo}/answer");
    let yes = json!({"option": "approve"});
    let (status, body) = post_json(&core, &url, Some(&yes), true).await;
    assert_eq!(
        (status, body["error"]["code"].as_str()),
        (409, Some("answer_refused")),
        "a card from before the withdrawal was approved unread"
    );
    assert_eq!(todo_state(&s, todo).await, "open");
    assert!(why(&s, todo).await.contains(WITHDRAWN));
    assert_ne!(q1::<String>(&s, revision, &[&todo]).await, shown);
    assert_eq!(ask(&s, run, claim, &draft()).await, waits(todo));

    assert_eq!(post_json(&core, &url, Some(&yes), true).await.0, 200);
    assert_eq!(ask(&s, run, claim, &draft()).await, Some(Begun::Go));
}

#[tokio::test]
async fn only_the_work_that_read_it_waits() {
    let (db, s) = store("grounds_scope").await;
    let o = owner(&db).await;
    let tasks = [
        new_task("Tell the vendor", other()),
        new_task("Tell the carrier", other()),
    ];
    let (_, _, first) = open_goal(&s, "alpha", "Buy chairs", "do it well", &tasks).await;
    let lone = [new_task("Tell the painter", other())];
    let (_, _, second) = open_goal(&s, "alpha", "Paint the hall", "do it well", &lone).await;
    let mut held = Vec::new();
    for (name, task) in [("m1", first[0]), ("m2", first[1]), ("m3", second[0])] {
        let (_, run, claim) = running_on(&s, name, task, "Tell them.").await;
        let todo = card(ask(&s, run, claim, &draft()).await);
        approve(&s, todo, "approve").await;
        held.push((run, claim, todo));
    }
    let [reader, sibling, other_goal] = held[..] else {
        unreachable!("three runs were started")
    };
    let source = read(&o, &s, Reader::Run(reader.0)).await;

    forget(&o, &source).await;
    assert_eq!(
        ask(&s, reader.0, reader.1, &draft()).await,
        waits(reader.2),
        "the act of the run that read the source started"
    );
    for (run, claim, _) in [sibling, other_goal] {
        assert_eq!(ask(&s, run, claim, &draft()).await, Some(Begun::Go));
    }
}

#[tokio::test]
async fn a_withdrawal_just_before_the_start_holds_the_act() {
    let (db, s) = store("grounds_before").await;
    let o = owner(&db).await;
    let (goal, conversation, task) = one_task(&s).await;
    let (_, run, claim) = running_on(&s, "m1", task, "Tell the vendor.").await;
    let source = read(&o, &s, Reader::Session(conversation)).await;
    let todo = card(ask(&s, run, claim, &draft()).await);
    approve(&s, todo, "approve").await;

    // The run's transaction is already open when the withdrawal commits.
    let begun = shared(&s, async |tx| {
        tx.query_one("SELECT 1", &[]).await?;
        forget(&o, &source).await;
        declare(tx, run, claim, &draft()).await
    })
    .await;
    assert_eq!(
        begun.map(|(_, begun)| begun),
        waits(todo),
        "the act started although the withdrawal had committed"
    );
    assert!(acts(&s, task).await.is_empty());
    assert_eq!((open_cards(&s).await, spent(&s).await), (1, 0));
    goals::outward_withdrawn(&s).await;
    assert!(recorded(&s, goal).await.is_empty(), "nothing had started");
}

/// What the core wrote on the goal by itself.
async fn recorded(s: &Store, goal: GoalId) -> Vec<String> {
    let sql = "SELECT sentence FROM goals.decisions WHERE goal_id = $1 AND origin = 'default' ORDER BY decision_id";
    col1(s, sql, &[&goal.0]).await
}

#[tokio::test]
async fn a_withdrawal_just_after_the_start_is_recorded_and_the_act_is_not_repeated() {
    let (db, s) = store("grounds_after").await;
    let o = owner(&db).await;
    let (goal, conversation, task) = one_task(&s).await;
    let (_, run, claim) = running_on(&s, "m1", task, "Tell the vendor.").await;
    let source = read(&o, &s, Reader::Session(conversation)).await;
    let todo = card(ask(&s, run, claim, &draft()).await);
    approve(&s, todo, "approve").await;

    // The start is written and not yet committed, so the withdrawal that commits now cannot see it.
    let begun = shared(&s, async |tx| {
        let begun = declare(tx, run, claim, &draft()).await?;
        forget(&o, &source).await;
        Ok(begun)
    })
    .await;
    assert_eq!(begun.map(|(_, begun)| begun), Some(Begun::Go));

    goals::outward_withdrawn(&s).await;
    goals::outward_withdrawn(&s).await;
    let record = recorded(&s, goal).await;
    assert_eq!(
        record.len(),
        1,
        "the goal's record does not say once that a ground went after the start: {record:?}"
    );
    assert!(
        record[0].contains("withdrawn after task 1 had started") && !record[0].contains("chairs"),
        "{record:?}"
    );
    assert_eq!(
        ask(&s, run, claim, &draft()).await,
        Some(Begun::OutcomeUnknown),
        "a started act is not done again"
    );
    assert_eq!(acts(&s, task).await, [("started".to_owned(), true)]);
    assert_eq!((open_cards(&s).await, spent(&s).await), (0, 1));
}

#[tokio::test]
async fn an_act_whose_card_was_approved_again_after_the_start_is_still_recorded() {
    let (db, s) = store("grounds_reopened").await;
    let o = owner(&db).await;
    let (goal, conversation, task) = one_task(&s).await;
    let (_, run, claim) = running_on(&s, "m1", task, "Tell the vendor.").await;
    let source = read(&o, &s, Reader::Session(conversation)).await;
    let todo = card(ask(&s, run, claim, &draft()).await);
    approve(&s, todo, "approve").await;
    assert_eq!(ask(&s, run, claim, &draft()).await, Some(Begun::Go));
    forget(&o, &source).await;

    // Before the driver's pass the person opens the card again and approves it, which writes the new number on it.
    let reopened = shared(&s, async |tx| goals::todo_reopen(tx, TodoId(todo)).await).await;
    assert_eq!(reopened, goals::Reopened::Open);
    while todo_state(&s, todo).await == "open" {
        scoped(&s, "alpha", async |tx| {
            goals::todo_answer(tx, TodoId(todo), goals::Answer::Option("approve")).await
        })
        .await;
    }

    goals::outward_withdrawn(&s).await;
    let record = recorded(&s, goal).await;
    assert_eq!(
        record.len(),
        1,
        "approving the card again lost the record of the started act: {record:?}"
    );
    assert_eq!(
        ask(&s, run, claim, &draft()).await,
        Some(Begun::OutcomeUnknown)
    );
    assert_eq!(acts(&s, task).await, [("started".to_owned(), true)]);
}

#[tokio::test]
async fn a_page_opened_through_the_tool_is_a_ground() {
    let (db, s) = store("grounds_opened").await;
    let o = owner(&db).await;
    let (goal, conversation, task) = one_task(&s).await;
    let (page, lines) = page(&o, &s, &[TOLD, "The vendor opens at nine."]).await;
    let args = json!({"ref": page});
    let opened = session_calls((&db, &s), (goal, conversation), "open", args).await;
    assert_contains_all(opened["text"].as_str().unwrap(), &[TOLD, "opens at nine"]);
    let (_, run, claim) = running_on(&s, "m1", task, "Tell the vendor.").await;
    let todo = card(ask(&s, run, claim, &draft()).await);
    approve(&s, todo, "approve").await;

    let (_, order) = ordered(&o, &s).await;
    let line = "memory.forget_line($1, $2, 'owner', NULL)";
    forget_item(&o, line, &lines[0], order).await;
    assert_eq!(
        ask(&s, run, claim, &draft()).await,
        waits(todo),
        "an act that rests on a line of an opened page started"
    );
    approve(&s, todo, "approve").await;
    let whole = "memory.forget_page(substr($1, 6), false, $2, 'owner')";
    forget_item(&o, whole, &page, order).await;
    assert_eq!(
        ask(&s, run, claim, &draft()).await,
        waits(todo),
        "an act that rests on an opened page started"
    );
    assert!(why(&s, todo).await.contains(WITHDRAWN));
    approve(&s, todo, "approve").await;
    assert_eq!(ask(&s, run, claim, &draft()).await, Some(Begun::Go));
}

#[tokio::test]
async fn a_slice_of_a_page_leaves_receipts_of_its_own_lines_only() {
    let (db, s) = store("grounds_slices").await;
    let o = owner(&db).await;
    let (goal, conversation, _) = one_task(&s).await;
    // Four bytes a character: the answer is cut at its byte limit, before its 8,000 characters.
    let texts: Vec<String> = (0..10)
        .map(|n| format!("{n} {}", "🍎".repeat(900)))
        .collect();
    let texts: Vec<&str> = texts.iter().map(String::as_str).collect();
    let (page, lines) = page(&o, &s, &texts).await;
    let shown = |answer: &Value| -> Vec<i64> {
        let text = answer["text"].as_str().unwrap();
        let has = |line: &i64| text.contains(&format!("[line:{line}] "));
        lines.iter().copied().filter(has).collect()
    };

    let args = json!({"ref": page});
    let first = session_calls((&db, &s), (goal, conversation), "open", args).await;
    let next = first["next"].as_i64().unwrap();
    assert!(next < 8_000, "the answer was not cut: {next}");
    let early = shown(&first);
    assert_eq!(
        received(&o, conversation).await,
        early,
        "the first slice left no receipt of exactly its own lines"
    );

    let args = json!({"ref": page, "at": next});
    let second = session_calls((&db, &s), (goal, conversation), "open", args).await;
    let late = shown(&second);
    assert_eq!(received(&o, conversation).await, late);
    assert!(
        !early.contains(&lines[9]) && !late.contains(&lines[0]) && late.contains(&lines[9]),
        "{early:?} {late:?}"
    );
}

#[tokio::test]
async fn a_compiled_text_leaves_receipts_of_the_lines_it_is_written_from() {
    let (db, s) = store("grounds_compiled").await;
    let o = owner(&db).await;
    let (goal, conversation, _) = one_task(&s).await;
    let (page, lines) = page(&o, &s, &[TOLD, "The vendor opens at nine."]).await;
    // An outside line shows its ref on the page and not its text, and no compiled text is written from it.
    o.batch_execute(include_str!("../fixtures/channels/confirmation.sql"))
        .await
        .unwrap();
    let message = "SELECT message_id FROM channels.messages WHERE key = '1'";
    let message: i64 = o.query_one(message, &[]).await.unwrap().get(0);
    let add = "SELECT channels.add_line(substr($1, 6), NULL, current_date, 'Ferry at nine', $2)";
    let outside = sq1::<i64>(&s, "alpha", add, &[&page, &message]).await;

    let args = json!({"ref": page});
    let opened = session_calls((&db, &s), (goal, conversation), "open", args.clone()).await;
    let opened = opened["text"].as_str().unwrap();
    assert!(opened.contains(&format!("[line:{outside}] ")) && !opened.contains("Ferry"));
    assert_eq!(
        received(&o, conversation).await,
        lines,
        "an opened page left no receipt of exactly the lines whose text it shows"
    );

    // The compiled text fills the whole answer, so no line is shown beside it.
    let compiled = "The vendor sells chairs. ".repeat(400);
    scoped(&s, "alpha", async |tx| {
        let set = "SELECT memory.set_compiled(substr($1, 6), $2)";
        tx.execute(set, &[&page, &compiled]).await?;
        Ok(())
    })
    .await;
    let opened = session_calls((&db, &s), (goal, conversation), "open", args.clone()).await;
    assert!(!opened["text"].as_str().unwrap().contains("[line:"));
    assert_eq!(
        received(&o, conversation).await,
        lines,
        "a compiled text left no receipt of the lines it is written from"
    );

    // The text of a page with a file is the file's own, so it says nothing of the lines that are not shown.
    let file = "UPDATE memory.pages SET path = 'people/vendor.md' WHERE slug = substr($1, 6)";
    assert_eq!(o.execute(file, &[&page]).await.unwrap(), 1);
    let opened = session_calls((&db, &s), (goal, conversation), "open", args).await;
    assert!(
        opened["text"]
            .as_str()
            .unwrap()
            .starts_with("The vendor sells")
    );
    assert_eq!(
        received(&o, conversation).await,
        Vec::<i64>::new(),
        "the text of a file left a receipt of a line that was not shown"
    );
}

#[tokio::test]
async fn a_summary_found_by_search_is_a_ground() {
    let (db, s) = store("grounds_found").await;
    let o = owner(&db).await;
    let (goal, conversation, task) = one_task(&s).await;
    let chat = "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
        VALUES (gen_random_uuid(), 'alpha', 'app', 'Sample') RETURNING conversation_id";
    let chat: Uuid = o.query_one(chat, &[]).await.unwrap().get(0);
    let earlier = turn(&o, chat, "complete").await;
    told(&o, "told-earlier", Some(earlier)).await;
    let summary = "INSERT INTO memory.summaries (agent_id, conversation_id, depth, from_turn, to_turn, text)
        SELECT 'alpha', conversation_id, 0, seq, seq, 'The quillwort order went to the vendor.' FROM talk.turns
        WHERE turn_id = $1";
    o.execute(summary, &[&earlier]).await.unwrap();
    let args = json!({"query": "quillwort"});
    let found = session_calls((&db, &s), (goal, conversation), "search", args).await;
    assert_eq!(found["hits"][0]["kind"], "sum", "{found}");
    let (_, run, claim) = running_on(&s, "m1", task, "Tell the vendor.").await;
    let todo = card(ask(&s, run, claim, &draft()).await);
    approve(&s, todo, "approve").await;

    let (_, order) = ordered(&o, &s).await;
    let message = "talk.forget_message($1, $2, 'owner')";
    forget_item(&o, message, &"told-earlier", order).await;
    assert_eq!(
        ask(&s, run, claim, &draft()).await,
        waits(todo),
        "an act that rests on a summary found by search started"
    );
    assert!(why(&s, todo).await.contains(WITHDRAWN));
}

/// A finding that rests on two other sources and repeats the words of a message. Forgetting the message withdraws it,
/// though none of its passages goes (lina#2505).
#[tokio::test]
async fn a_finding_that_only_quotes_the_forgotten_text_is_a_ground() {
    const CODE: &str = "The gate code is TB99871 now.";
    let (db, s) = store("grounds_quoting").await;
    let o = owner(&db).await;
    let (_, conversation, task) = one_task(&s).await;
    let (_, run, claim) = running_on(&s, "m1", task, "Tell the vendor.").await;
    let chat = turn(&o, goal_conv(&s, "alpha").await, "complete").await;
    let mut spans: Vec<i64> = Vec::new();
    for body in ["Live source one.", "Live source two."] {
        let message = told(&o, body, Some(chat)).await;
        let keep = "INSERT INTO memory.sources (agent_id, turn_id, message_id, kind, origin, sha256, bytes, body)
            VALUES ('alpha', $1, $2, 'file', $3, encode(sha256(convert_to($3, 'UTF8')), 'hex'), octet_length($3), $3)
            RETURNING source_id";
        let row = o.query_one(keep, &[&chat, &message, &body]).await.unwrap();
        let source: i64 = row.get(0);
        spans.push(sq1(&s, "alpha", "SELECT memory.add_span($1, 0, 16)", &[&source]).await);
    }
    let passages = json!([{"id": "summary", "field": "summary", "text": "Open the gate with TB99871.",
        "by": "review", "span_ids": spans}]);
    let save = "SELECT finding_id FROM memory.save_finding('gate', NULL, 'Gate', $1, NULL)";
    let finding: Uuid = sq1(&s, "alpha", save, &[&passages]).await;
    let reader = turn(&o, conversation, "complete").await;
    scoped(&s, "alpha", async |tx| {
        let receipt = "INSERT INTO memory.reads (turn_id, via, finding_id, finding_version) VALUES ($1, 'open', $2, 1)";
        tx.execute(receipt, &[&reader, &finding]).await?;
        Ok(())
    })
    .await;
    told(&o, "told-code", None).await;
    let say = "UPDATE talk.messages SET content = $1 WHERE uid = 'told-code'";
    o.execute(say, &[&CODE]).await.unwrap();
    let todo = card(ask(&s, run, claim, &draft()).await);
    approve(&s, todo, "approve").await;

    let (_, order) = ordered(&o, &s).await;
    let message = "talk.forget_message($1, $2, 'owner')";
    forget_item(&o, message, &"told-code", order).await;
    let left = "SELECT status, (SELECT count(*) FROM memory.spans) FROM memory.findings WHERE finding_id = $1";
    let left = o.query_one(left, &[&finding]).await.unwrap();
    let left: (String, i64) = (left.get(0), left.get(1));
    assert_eq!(left, ("withdrawn".to_owned(), 2));
    assert_eq!(
        ask(&s, run, claim, &draft()).await,
        waits(todo),
        "an act that rests on a finding withdrawn for its words started"
    );
    assert!(why(&s, todo).await.contains(WITHDRAWN));
}

/// A call that still runs repeats the text of a forgotten line. It is emptied when its turn ends, long after the request,
/// and the summary of that turn goes only then (lina#2505).
#[tokio::test]
async fn a_summary_withdrawn_when_a_running_turn_ends_is_a_ground() {
    let (db, s) = store("grounds_late").await;
    let o = owner(&db).await;
    let (_, conversation, task) = one_task(&s).await;
    let (_, run, claim) = running_on(&s, "m1", task, "Tell the vendor.").await;
    let chat = goal_conv(&s, "alpha").await;
    let kept = turn(&o, chat, "complete").await;
    let message = told(&o, "told-kept", Some(kept)).await;
    let add = "SELECT memory.add_line(memory.page_of('person:vendor', false), NULL, current_date, $1, ARRAY[$2::bigint])";
    let line = sq1::<i64>(&s, "alpha", add, &[&TOLD, &message]).await;
    let runs = turn(&o, chat, "running").await;
    let calls = json!([{"id": "call_1", "type": "function",
        "function": {"name": "remember", "arguments": json!({"text": TOLD}).to_string()}}]);
    for by in [kept, runs] {
        let made = "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id, role, scope, content, content_sha256, ts, tool_calls)
            VALUES ('made-' || $1::uuid, 'agent', 'alpha', $2, $2, $1, 'assistant', 'agent', '', 'x', now(), $3)";
        o.execute(made, &[&by, &chat.to_string(), &calls])
            .await
            .unwrap();
    }
    let result = "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id, role, scope, content, content_sha256, ts, tool_call_id, tool_name)
        VALUES ('result', 'agent', 'alpha', $2, $2, $1, 'tool', 'agent', $3, 'x', now(), 'call_1', 'remember')";
    let answer = json!({"kept": format!("line:{line}")}).to_string();
    o.execute(result, &[&kept, &chat.to_string(), &answer])
        .await
        .unwrap();
    let summary = "INSERT INTO memory.summaries (agent_id, conversation_id, depth, from_turn, to_turn, text)
        SELECT 'alpha', conversation_id, 0, seq, seq, $2 FROM talk.turns WHERE turn_id = $1 RETURNING summary_id";
    let summary: i64 = o.query_one(summary, &[&runs, &TOLD]).await.unwrap().get(0);
    let reader = turn(&o, conversation, "complete").await;
    scoped(&s, "alpha", async |tx| {
        let receipt =
            "INSERT INTO memory.reads (turn_id, via, summary_id) VALUES ($1, 'summary', $2)";
        tx.execute(receipt, &[&reader, &summary]).await?;
        Ok(())
    })
    .await;

    let (_, order) = ordered(&o, &s).await;
    let forget_line = "memory.forget_line($1, $2, 'owner', NULL)";
    forget_item(&o, forget_line, &line, order).await;
    let left = "SELECT count(*) FROM memory.summaries";
    let count = async || -> i64 { o.query_one(left, &[]).await.unwrap().get(0) };
    assert_eq!(count().await, 1, "the call still runs");
    let todo = card(ask(&s, run, claim, &draft()).await);
    approve(&s, todo, "approve").await;

    let end = "UPDATE talk.turns SET state = 'complete' WHERE turn_id = $1";
    o.execute(end, &[&runs]).await.unwrap();
    assert_eq!(count().await, 0, "the emptied call takes the summary along");
    assert_eq!(
        ask(&s, run, claim, &draft()).await,
        waits(todo),
        "an act that rests on a summary withdrawn at the end of a turn started"
    );
    assert!(why(&s, todo).await.contains(WITHDRAWN));
}

#[tokio::test]
async fn leaving_a_room_out_holds_an_approved_act() {
    let (db, s) = store("grounds_room").await;
    let o = owner(&db).await;
    let (_, conversation, task) = one_task(&s).await;
    let (_, run, claim) = running_on(&s, "m1", task, "Tell the vendor.").await;
    o.batch_execute(include_str!("../fixtures/channels/confirmation.sql"))
        .await
        .unwrap();
    let message = "SELECT message_id FROM channels.messages WHERE key = '1'";
    let message: i64 = o.query_one(message, &[]).await.unwrap().get(0);
    let add = "SELECT channels.add_line(memory.page_for('person', 'ferry', '{}', false, true), NULL, current_date, 'Ferry at nine', $1)";
    let line = sq1::<i64>(&s, "alpha", add, &[&message]).await;
    receive(&o, &s, Reader::Session(conversation), line).await;
    let todo = card(ask(&s, run, claim, &draft()).await);
    approve(&s, todo, "approve").await;

    db.lina_core(&["keep", "channels", "leave-out", "sample", "self", "a"]);
    assert_eq!(
        ask(&s, run, claim, &draft()).await,
        waits(todo),
        "an act that rests on a room that was left out started"
    );
    assert!(why(&s, todo).await.contains(WITHDRAWN));
    assert_eq!((open_cards(&s).await, spent(&s).await), (1, 0));
}

#[tokio::test]
async fn an_edit_of_the_brain_file_or_a_correction_holds_nothing() {
    let (db, s) = store("grounds_edit").await;
    let o = owner(&db).await;
    let (_, conversation, task) = one_task(&s).await;
    let (_, run, claim) = running_on(&s, "m1", task, "Tell the vendor.").await;
    let by = Reader::Session(conversation);
    let file = |sha: &str, text: &str| {
        json!([{
            "slug": "chairs", "path": "chairs.md", "type": "concept", "title": "Chairs", "compiled": "",
            "sha256": sha.repeat(64), "lines": [{"at": "2026-01-01", "grade": "owner", "text": text}],
        }])
    };
    let index = async |pages: Value| {
        shared(&s, async |tx| {
            tx.execute("SELECT memory.index('head', $1)", &[&pages])
                .await?;
            Ok(())
        })
        .await;
    };
    index(file("a", "The chairs are for the hall.")).await;
    let in_file = "SELECT line_id FROM memory.lines WHERE in_file";
    let in_file: i64 = o.query_one(in_file, &[]).await.unwrap().get(0);
    receive(&o, &s, by, in_file).await;
    let old = read(&o, &s, by).await.line;
    let todo = card(ask(&s, run, claim, &draft()).await);
    approve(&s, todo, "approve").await;
    assert_eq!(receipts(&o).await, 2);

    index(file("b", "The chairs are for the kitchen.")).await;
    assert_eq!(
        receipts(&o).await,
        1,
        "the edited line took its receipt along"
    );
    let later = told(&o, "told-later", None).await;
    let correct = "SELECT outcome FROM memory.remember_line(memory.page_of('person:vendor', false), current_date, $1, $2, $3, NULL)";
    let words = "The vendor sold the last ones and has only red stools left.";
    assert_eq!(
        sq1::<String>(&s, "alpha", correct, &[&words, &later, &old]).await,
        "added"
    );
    let state = "SELECT state FROM memory.lines WHERE line_id = $1";
    let state: String = o.query_one(state, &[&old]).await.unwrap().get(0);
    assert_eq!(state, "replaced");

    assert_eq!(
        ask(&s, run, claim, &draft()).await,
        Some(Begun::Go),
        "an edit or a correction held the act"
    );
    assert_eq!((open_cards(&s).await, spent(&s).await), (0, 1));
}
