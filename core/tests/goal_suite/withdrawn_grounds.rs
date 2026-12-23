//! Forgetting a source holds the outward act that rests on it (lina#2560): an approval given before is not used, a card
//! opened before is not approved unread, and an act that had already started is recorded and not done again. Leaving a
//! room out does the same. An edit of the Brain file and a correction hold nothing.

use std::time::Duration;

use lina_core::goals::Begun;
use lina_core::permissions::outward::WITHDRAWN;
use tokio_postgres::Client;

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
    let turn = turn(o, goal_conv(s, "alpha").await, "running").await;
    let order = told(o, "order", Some(turn)).await;
    Source { line, order, turn }
}

/// The person has LINA forget what was read. It waits for no transaction of an act, so a test may call it inside one.
async fn forget(o: &Client, source: &Source) {
    let done = tokio::time::timeout(Duration::from_secs(60), async {
        let scope = "SELECT set_config('lina.agent_id', 'alpha', false)";
        o.query_one(scope, &[]).await.unwrap();
        let sql = "SELECT outcome FROM memory.forget_line($1, $2, 'owner', NULL)";
        let row = o.query_one(sql, &[&source.line, &source.order]).await;
        assert_eq!(row.unwrap().get::<_, String>(0), "forgotten");
    });
    done.await
        .expect("the request to forget waits for no lock of the act");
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
async fn leaving_a_room_out_holds_an_approved_act() {
    let (db, s) = store("grounds_room").await;
    let o = owner(&db).await;
    let (_, conversation, task) = one_task(&s).await;
    let (_, run, claim) = running_on(&s, "m1", task, "Tell the vendor.").await;
    o.batch_execute(include_str!("../fixtures/channels/confirmation.sql"))
        .await
        .unwrap();
    let message = "SELECT message_id FROM memory.channel_messages WHERE key = '1'";
    let message: i64 = o.query_one(message, &[]).await.unwrap().get(0);
    let add = "SELECT memory.add_channel_line(memory.page_for('person', 'ferry', '{}', false, true), NULL, current_date, 'Ferry at nine', $1)";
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
