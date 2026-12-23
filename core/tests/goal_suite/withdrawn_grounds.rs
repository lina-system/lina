//! A withdrawn source holds the outward act that rests on it (lina#2560): an approval given before is not used, a card
//! opened before is not approved unread, and an act that had already started is recorded and not done again.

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
async fn told(o: &Client, uid: &str) -> i64 {
    let sql = "INSERT INTO talk.messages (uid, source, agent_id, session_id, role, speaker, grade, scope, content, content_sha256, ts)
        VALUES ($1, 'agent', 'alpha', 's', 'user', 'owner', 'owner', 'agent', $2, 'x', now()) RETURNING message_id";
    o.query_one(sql, &[&uid, &TOLD]).await.unwrap().get(0)
}

/// A line drawn from a message of the person, and the receipt of `by` that read it. Gives the message.
async fn read(o: &Client, s: &Store, by: Reader) -> i64 {
    let message = told(o, "told-line").await;
    let (turn, run): (Option<Uuid>, Option<Uuid>) = match by {
        Reader::Session(conversation) => {
            let sql = "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
                VALUES (gen_random_uuid(), 'alpha', $1, 'complete', 'test-model', 'medium') RETURNING turn_id";
            let row = o.query_one(sql, &[&conversation]).await.unwrap();
            (Some(row.get(0)), None)
        }
        Reader::Run(run) => (None, Some(run.0)),
    };
    scoped(s, "alpha", async |tx| {
        let add = "SELECT memory.add_line(memory.page_of('person:vendor', false), NULL, current_date, $1, ARRAY[$2::bigint])";
        let line: i64 = tx.query_one(add, &[&TOLD, &message]).await?.get(0);
        let receipt = "INSERT INTO memory.reads (turn_id, run_id, via, line_id) VALUES ($1, $2, 'open', $3)";
        tx.execute(receipt, &[&turn, &run, &line]).await?;
        Ok(())
    })
    .await;
    message
}

/// Forgets the message. It waits for no transaction of an act, so a test may call it inside one.
async fn withdraw(o: &Client, message: i64) {
    let sql = "UPDATE talk.messages SET forgotten_at = now() WHERE message_id = $1";
    let forgot = tokio::time::timeout(Duration::from_secs(60), o.execute(sql, &[&message]))
        .await
        .expect("the withdrawal waits for no lock of the act");
    assert_eq!(forgot.unwrap(), 1);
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
    let message = read(&o, &s, Reader::Session(conversation)).await;
    let todo = card(ask(&s, run, claim, &draft()).await);
    assert!(!why(&s, todo).await.contains(WITHDRAWN));
    approve(&s, todo, "approve").await;

    withdraw(&o, message).await;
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
    let message = read(&o, &s, Reader::Session(conversation)).await;
    let todo = card(ask(&s, run, claim, &draft()).await);
    let revision = "SELECT approval ->> 'revision' FROM goals.todos WHERE todo_id = $1";
    let shown: String = q1(&s, revision, &[&todo]).await;

    withdraw(&o, message).await;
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
    let message = read(&o, &s, Reader::Run(reader.0)).await;

    withdraw(&o, message).await;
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
    let message = read(&o, &s, Reader::Session(conversation)).await;
    let todo = card(ask(&s, run, claim, &draft()).await);
    approve(&s, todo, "approve").await;

    // The run's transaction is already open when the withdrawal commits.
    let begun = shared(&s, async |tx| {
        tx.query_one("SELECT 1", &[]).await?;
        withdraw(&o, message).await;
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
    let message = read(&o, &s, Reader::Session(conversation)).await;
    let todo = card(ask(&s, run, claim, &draft()).await);
    approve(&s, todo, "approve").await;

    // The start is written and not yet committed, so the withdrawal that commits now cannot see it.
    let begun = shared(&s, async |tx| {
        let begun = declare(tx, run, claim, &draft()).await?;
        withdraw(&o, message).await;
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
async fn a_withdrawn_decision_spends_no_approval() {
    let (db, s) = store("grounds_decision").await;
    let o = owner(&db).await;
    let (_, _, task) = one_task(&s).await;
    let (_, run, claim) = running_on(&s, "m1", task, "Tell the vendor.").await;
    let message = told(&o, "told-decision").await;
    let sql = "INSERT INTO permissions.decisions (agent_id, kind, what, choice, evidence)
        VALUES ('alpha', 'kept', 'message_send', 'sent it', $1) RETURNING decision_id";
    let cites = json!({"sources": [{"kind": "message", "id": message}]});
    let decision: i64 = o.query_one(sql, &[&cites]).await.unwrap().get(0);
    let todo = card(ask(&s, run, claim, &draft()).await);
    let named = "SELECT (approval #>> '{decision,id}')::bigint FROM goals.todos WHERE todo_id = $1";
    assert_eq!(q1::<Option<i64>>(&s, named, &[&todo]).await, Some(decision));
    approve(&s, todo, "approve").await;

    let gone = "DELETE FROM talk.messages WHERE message_id = $1";
    assert_eq!(o.execute(gone, &[&message]).await.unwrap(), 1);
    assert_eq!(
        ask(&s, run, claim, &draft()).await,
        waits(todo),
        "an approval was spent on a card whose decision was withdrawn"
    );
    assert_eq!((open_cards(&s).await, spent(&s).await), (1, 0));
    assert!(why(&s, todo).await.contains(WITHDRAWN));
    // A card that still named it could never be approved.
    assert_eq!(q1::<Option<i64>>(&s, named, &[&todo]).await, None);
    approve(&s, todo, "approve").await;
    assert_eq!(ask(&s, run, claim, &draft()).await, Some(Begun::Go));
}
