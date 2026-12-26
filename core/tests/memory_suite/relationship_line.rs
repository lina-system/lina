//! A quarrel is kept as relationship memory and nowhere in World (lina#179), and the sentence of the right panel comes
//! from that memory alone.

use super::forget::insert_turn_msg;
use crate::magpie::{Magpie, Reply};
use crate::turn_extraction::wait_for;
use crate::{db_init, open_conv, owner};
use lina_core::application::affection;
use lina_core::application::context::system_clock;
use lina_core::application::display_rule::Reading;
use lina_core::application::inner_life::Refusals;
use lina_core::application::relationship_line;
use lina_core::memory::bonds::{BondEventInput, EventKind};
use lina_core::memory::forget::{self, Scope, TargetRef};
use lina_core::memory::{Person, Refiner};
use lina_core::store::{AgentId, Store};
use serde_json::{Value, json};
use tokio_postgres::Client;
use uuid::Uuid;

const QUARREL: &str =
    "The person and the agent quarrelled over a skipped backup, and the person apologised for it.";
const LINE: &str = "We sorted out that skipped backup together.";
const NEW_LINE: &str = "INSERT INTO memory.lines (agent_id, page_slug, at, grade, text)
    SELECT 'a', slug, current_date, 'agent', 'They cook.' FROM memory.pages WHERE person = 'owner' AND agent_id = 'a'";

/// Everything World and an agent's affection, friendships and tastes hold, as text.
const WORLD: &str = "SELECT string_agg(query_to_xml(format('SELECT * FROM %I.%I', table_schema, table_name), true, false, '')::text, '')
    FROM information_schema.tables WHERE table_type = 'BASE TABLE' AND (table_schema = 'world'
        OR (table_schema = 'memory' AND table_name ~ '^(bond|friendship|taste)'))";

fn text(said: &str) -> Reply {
    Reply::Stream(vec![said.to_owned()], None)
}

fn gateway(mock: &Magpie) -> lina_core::model::Magpie {
    lina_core::model::Magpie::new(&mock.base_url(), "synthetic-magpie-key").unwrap()
}

/// A quarrel in the conversation of agent `a` that ended, read by the person refiner.
async fn quarrel(o: &Client, s: &Store) {
    let conv = open_conv(o, "a", "app").await;
    let drawn = json!([{"text": QUARREL, "messages": [1, 2], "about": "us"}]);
    let (person, batch, outcome) = read_quarrel(o, s, conv, "quarrel", drawn).await;
    sc!(s, "a", |tx| person.store(tx, batch, outcome).await);
}

/// What the person refiner draws from the messages `<uid>-0` and `<uid>-1`, before it is stored.
async fn read_quarrel(
    o: &Client,
    s: &Store,
    conv: Uuid,
    uid: &str,
    conclusions: Value,
) -> (
    Person,
    <Person as Refiner>::Batch,
    <Person as Refiner>::Output,
) {
    for (n, said) in [
        "Stop going on about the backup.",
        "You were right about the backup. I'm sorry I skipped it.",
    ]
    .iter()
    .enumerate()
    {
        let turn: Uuid = q1!(
            o,
            "INSERT INTO talk.turns(turn_id, agent_id, conversation_id, state, model, reasoning_effort)
             VALUES(gen_random_uuid(), 'a', $1, 'complete', 'test-model', 'medium') RETURNING turn_id",
            conv
        );
        ex!(
            o,
            "INSERT INTO talk.messages(uid, source, agent_id, role, speaker, content, content_sha256, turn_id)
             VALUES($1, 'app', 'a', 'user', 'owner', $2, 'x', $3)",
            format!("{uid}-{n}"),
            format!("[LINA app] 2026-12-20 12:0{n} UTC\n\n{said}"),
            turn
        );
    }
    let person = Person::nightly(lina_core::world::read::served);
    let batch = sc!(s, "a", |tx| person.next(tx).await).expect("batch");
    let supported: Vec<usize> = (1..=conclusions.as_array().unwrap().len()).collect();
    let mock = Magpie::start(vec![
        text(&json!({"conclusions": conclusions}).to_string()),
        text(&json!({"supported": supported}).to_string()),
    ]);
    let outcome = person
        .refine(&gateway(&mock), &AgentId::new("a"), &batch)
        .await
        .expect("outcome");
    (person, batch, outcome)
}

#[tokio::test]
async fn an_ended_quarrel_is_one_line_of_the_pairs_memory_and_none_of_world() {
    let db = db_init("quarrel_memory", &["a"]);
    let o = owner(&db).await;
    let s = crate::store(&db, 1).await;
    quarrel(&o, &s).await;
    // The sentence the server writes from it is memory as well.
    ex!(
        o,
        "UPDATE world.agents SET persona = 'Ada is brief.' WHERE agent_id = 'a'"
    );
    ex!(o, "SELECT world.set_enabled(true, now())");
    let model = gateway(&Magpie::start(vec![text(LINE)]));
    let written =
        relationship_line::write(&s, &model, &AgentId::new("a"), &mut Refusals::default()).await;
    assert_eq!(written.unwrap(), Reading::Stored);
    assert_eq!(sentences(&o).await, [LINE]);
    let kept: Vec<String> = rows! { o, "SELECT l.text FROM memory.lines AS l JOIN memory.pages AS p ON p.slug = l.page_slug
    WHERE p.person = 'owner' AND p.agent_id = 'a' AND l.state = 'current'" };
    assert_eq!(kept, [QUARREL]);
    // The hurt names the message it came from. Memory keeps its two short phrases and none of what the message said.
    let said: (i64, String) = o
        .query_one(
            "SELECT message_id, message_id::text || ':' || xmin::text FROM talk.messages WHERE uid = 'quarrel-0'",
            &[],
        )
        .await
        .map(|r| (r.get(0), r.get(1)))
        .unwrap();
    let now = system_clock()();
    let mut hurt =
        BondEventInput::deriver_reading(EventKind::RoughWords, "quarrel", now.date_naive(), now);
    hurt.message_id = Some(said.0);
    hurt.source_revision = Some(said.1);
    hurt.about_phrase = Some("a sharp word in the evening".to_owned());
    hurt.expected_phrase = Some("a calmer tone".to_owned());
    sc!(&s, "a", |tx| {
        affection::apply(tx, &hurt).await.unwrap();
        Ok(())
    });
    let world: String = q1!(o, WORLD);
    assert!(world.contains("a sharp word in the evening") && world.contains("a calmer tone"));
    assert!(!world.to_lowercase().contains("backup"));
}

#[tokio::test]
async fn the_relationship_sentence_rests_on_unchanged_relationship_memory_alone() {
    let db = db_init("relationship_line", &["a"]);
    let o = owner(&db).await;
    let s = crate::store(&db, 1).await;
    let a = AgentId::new("a");
    ex!(
        o,
        "UPDATE world.agents SET persona = 'Ada is brief.' WHERE agent_id = 'a'"
    );
    let mock = Magpie::start(vec![
        text("Two. Sentences."),
        text(LINE),
        text("We talk often."),
    ]);
    let model = gateway(&mock);
    let mut refusals = Refusals::default();
    let mut write = async || {
        relationship_line::write(&s, &model, &a, &mut refusals)
            .await
            .unwrap()
    };
    let shown = async || sc!(&s, "a", |tx| relationship_line::current(tx).await);

    ex!(o, "SELECT world.set_enabled(true, now())");
    assert_eq!(write().await, Reading::NotDue, "nothing is remembered yet");
    quarrel(&o, &s).await;
    assert!(matches!(write().await, Reading::Refused(_)));
    assert_eq!(shown().await, None);
    assert_eq!(write().await, Reading::Stored);
    assert_eq!(shown().await.as_deref(), Some(LINE));
    assert_eq!(write().await, Reading::NotDue);

    let asked = mock.requests();
    assert_eq!(asked.len(), 2);
    let sent: serde_json::Value =
        serde_json::from_str(asked[1].body["messages"][1]["content"].as_str().unwrap()).unwrap();
    assert_eq!(sent.as_object().unwrap().len(), 2);
    assert_eq!(sent["persona"], "Ada is brief.");
    assert!(sent["notes"].as_str().unwrap().contains(QUARREL));

    // A sentence never outlives the memory it was written from.
    ex!(
        o,
        "UPDATE memory.pages SET compiled_truth = 'They plan trips.' WHERE person = 'owner' AND agent_id = 'a'"
    );
    assert_eq!(shown().await, None);
    assert_eq!(write().await, Reading::Stored);
    assert_eq!(shown().await.as_deref(), Some("We talk often."));

    // With World off the core's fixed sentence stands, and the agent's own is back with World.
    ex!(o, "SELECT world.set_enabled(false, now())");
    assert_eq!(shown().await, None);
    ex!(o, "SELECT world.set_enabled(true, now())");
    assert_eq!(shown().await.as_deref(), Some("We talk often."));
}

/// The stored sentences, whether or not a read would show them.
async fn sentences(o: &Client) -> Vec<String> {
    rows! { o, "SELECT line FROM memory.relationship_lines" }
}

/// The person tells agent `a` to forget the one line of their relationship memory.
async fn forget_the_line(o: &Client, s: &Store) {
    let line: i64 = q1!(
        o,
        "SELECT line_id FROM memory.lines WHERE text = $1",
        QUARREL
    );
    let conv: Uuid = q1!(
        o,
        "SELECT conversation_id FROM talk.conversations WHERE agent_id = 'a'"
    );
    let order = format!("Forget line:{line}");
    let (turn, _, _) = insert_turn_msg(o, conv, "a", "running", "order", None, &order).await;
    let a = AgentId::new("a");
    forget::run(s, None, &a, turn, &[TargetRef::Line(line)], Scope::Item)
        .await
        .unwrap();
}

async fn ready(name: &str) -> (crate::support::Database, Client, Store) {
    let db = db_init(name, &["a"]);
    let o = owner(&db).await;
    let s = crate::store(&db, 4).await;
    ex!(
        o,
        "UPDATE world.agents SET persona = 'Ada is brief.' WHERE agent_id = 'a'"
    );
    ex!(o, "SELECT world.set_enabled(true, now())");
    quarrel(&o, &s).await;
    (db, o, s)
}

#[tokio::test]
async fn every_change_of_the_relationship_memory_erases_the_sentence_written_from_it() {
    let (_db, o, s) = ready("relationship_erased").await;
    let changes = [
        "UPDATE memory.lines SET text = text || ' It ended well.'",
        "UPDATE memory.lines SET state = 'ended', ended_at = now(), end_reason = 'corrected'",
        "UPDATE memory.lines SET state = 'current', ended_at = NULL, end_reason = NULL",
        "UPDATE memory.pages SET compiled_truth = 'They plan trips.' WHERE person = 'owner' AND agent_id = 'a'",
        NEW_LINE,
        "DELETE FROM memory.lines WHERE text = 'They cook.'",
        "DELETE FROM memory.pages WHERE person = 'owner' AND agent_id = 'a'",
    ];
    for change in changes {
        sc!(&s, "a", |tx| {
            tx.execute(
                "SELECT memory.set_relationship_line($1, repeat('0', 64))",
                &[&LINE],
            )
            .await?;
            Ok(())
        });
        assert_eq!(sentences(&o).await, [LINE], "before {change}");
        // Marking a line as used changes nothing the sentence rests on.
        ex!(o, "UPDATE memory.lines SET use_state = 'read'");
        assert_eq!(sentences(&o).await, [LINE], "before {change}");
        ex!(o, change);
        assert_eq!(sentences(&o).await, [""; 0], "after {change}");
    }
}

#[tokio::test]
async fn forgetting_the_only_line_leaves_no_sentence_stored() {
    let (_db, o, s) = ready("relationship_forgotten").await;
    let model = gateway(&Magpie::start(vec![text(LINE)]));
    let (a, mut refusals) = (AgentId::new("a"), Refusals::default());
    let mut write = async || {
        relationship_line::write(&s, &model, &a, &mut refusals)
            .await
            .unwrap()
    };
    assert_eq!(write().await, Reading::Stored);
    assert_eq!(sentences(&o).await, [LINE]);
    forget_the_line(&o, &s).await;
    assert_eq!(sentences(&o).await, [""; 0]);
    assert_eq!(write().await, Reading::NotDue, "nothing is left to say");
}

#[tokio::test]
async fn a_sentence_is_not_stored_when_its_memory_is_forgotten_while_the_model_writes_it() {
    let (db, o, s) = ready("relationship_race").await;
    let (asked, mut was_asked) = tokio::sync::mpsc::unbounded_channel();
    let (go, may_answer) = std::sync::mpsc::channel::<()>();
    let mock = Magpie::answering(move |_| {
        asked.send(()).unwrap();
        may_answer.recv().unwrap();
        text(LINE)
    });
    let model = gateway(&mock);
    let (a, mut refusals) = (AgentId::new("a"), Refusals::default());

    // A forget that has not committed yet: the write neither waits for it nor stores the sentence.
    let mut other = owner(&db).await;
    let open = other.transaction().await.unwrap();
    let (written, ()) = tokio::join!(
        relationship_line::write(&s, &model, &a, &mut refusals),
        async {
            was_asked.recv().await.unwrap();
            open.execute("DELETE FROM memory.lines WHERE text = $1", &[&QUARREL])
                .await
                .unwrap();
            go.send(()).unwrap();
        }
    );
    assert!(matches!(written.unwrap(), Reading::Refused(_)));
    open.rollback().await.unwrap();
    assert_eq!(sentences(&o).await, [""; 0]);

    // One that has.
    let (written, ()) = tokio::join!(
        relationship_line::write(&s, &model, &a, &mut refusals),
        async {
            was_asked.recv().await.unwrap();
            forget_the_line(&o, &s).await;
            go.send(()).unwrap();
        }
    );
    assert!(matches!(written.unwrap(), Reading::Refused(_)));
    assert_eq!(sentences(&o).await, [""; 0]);
}

#[tokio::test]
async fn a_sentence_is_not_stored_when_world_is_turned_off_while_the_model_writes_it() {
    let (_db, o, s) = ready("relationship_world_off").await;
    let (asked, mut was_asked) = tokio::sync::mpsc::unbounded_channel();
    let (go, may_answer) = std::sync::mpsc::channel::<()>();
    let mock = Magpie::answering(move |_| {
        asked.send(()).unwrap();
        may_answer.recv().unwrap();
        text(LINE)
    });
    let model = gateway(&mock);
    let (a, mut refusals) = (AgentId::new("a"), Refusals::default());
    let (written, ()) = tokio::join!(
        relationship_line::write(&s, &model, &a, &mut refusals),
        async {
            was_asked.recv().await.unwrap();
            ex!(o, "SELECT world.set_enabled(false, now())");
            go.send(()).unwrap();
        }
    );
    assert!(matches!(written.unwrap(), Reading::Refused(_)));
    assert_eq!(sentences(&o).await, [""; 0]);
}

#[tokio::test]
async fn a_sentence_is_not_stored_while_a_new_line_is_being_added() {
    let (db, o, s) = ready("relationship_adding").await;
    let model = gateway(&Magpie::start(vec![text(LINE)]));
    let mut other = owner(&db).await;
    let open = other.transaction().await.unwrap();
    open.execute(NEW_LINE, &[]).await.unwrap();
    let written =
        relationship_line::write(&s, &model, &AgentId::new("a"), &mut Refusals::default())
            .await
            .unwrap();
    assert!(matches!(written, Reading::Refused(_)), "{written:?}");
    open.commit().await.unwrap();
    assert_eq!(sentences(&o).await, [""; 0]);
}

#[tokio::test]
async fn a_line_added_while_the_sentence_is_being_stored_erases_it() {
    let (db, o, s) = ready("relationship_added").await;
    let other = owner(&db).await;
    let (held, is_held) = tokio::sync::oneshot::channel();
    let store = async {
        sc!(&s, "a", |tx| {
            let hold: bool = tx
                .query_one("SELECT memory.hold_relationship_memory()", &[])
                .await?
                .get(0);
            assert!(hold);
            tx.execute(
                "SELECT memory.set_relationship_line($1, repeat('0', 64))",
                &[&LINE],
            )
            .await?;
            held.send(()).unwrap();
            wait_for(
                &o,
                "SELECT EXISTS (SELECT FROM pg_stat_activity
                 WHERE datname = current_database() AND wait_event_type = 'Lock')",
            )
            .await;
            Ok(())
        });
    };
    let add = async {
        is_held.await.unwrap();
        ex!(other, NEW_LINE);
    };
    tokio::join!(store, add);
    assert_eq!(sentences(&o).await, [""; 0]);
}

/// Storing a line about the pair erases the sentence and then asks for the message the line rests on. A forget holds its
/// messages when it erases the sentence with a line, so the refiner keeps forgets out before it writes.
#[tokio::test]
async fn storing_lines_about_the_pair_never_deadlocks_with_a_forget_of_their_message() {
    let (db, o, s) = ready("relationship_forget_order").await;
    sc!(&s, "a", |tx| {
        tx.execute(
            "SELECT memory.set_relationship_line($1, repeat('0', 64))",
            &[&LINE],
        )
        .await?;
        Ok(())
    });
    let kept = "The person and the agent laughed about the old backup quarrel.";
    let gone = "The person and the agent agreed to test every backup together.";
    let drawn = json!([
        {"text": kept, "messages": [1], "about": "us"},
        {"text": gone, "messages": [2], "about": "us"},
    ]);
    let conv: Uuid = q1!(
        o,
        "SELECT conversation_id FROM talk.conversations WHERE agent_id = 'a'"
    );
    let (person, batch, outcome) = read_quarrel(&o, &s, conv, "later", drawn).await;

    let line: i64 = q1!(
        o,
        "SELECT line_id FROM memory.lines WHERE text = $1",
        QUARREL
    );
    let refs = [
        TargetRef::Line(line),
        TargetRef::Message("later-1".to_owned()),
    ];
    let order = format!(
        "Forget {}.",
        refs.each_ref().map(TargetRef::display).join(" and ")
    );
    let (turn, _, _) = insert_turn_msg(&o, conv, "a", "running", "order", None, &order).await;

    // Stops the refiner at the message of its first line, after that line erased the sentence.
    let gate = owner(&db).await;
    gate.batch_execute("BEGIN; SELECT FROM talk.messages WHERE uid = 'later-0' FOR UPDATE")
        .await
        .unwrap();
    let pid: i32 = q1!(gate, "SELECT pg_backend_pid()");
    let until = async |waits: &str| {
        tokio::time::timeout(std::time::Duration::from_secs(30), async {
            while !o.query_one(waits, &[&pid]).await.unwrap().get::<_, bool>(0) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("timed out: {waits}"));
    };
    let a = AgentId::new("a");
    let forgetting = async {
        until(
            "SELECT EXISTS (SELECT FROM pg_stat_activity WHERE $1 = ANY (pg_blocking_pids(pid)))",
        )
        .await;
        forget::run(&s, None, &a, turn, &refs, Scope::Item).await
    };
    let open_gate = async {
        until(
            "SELECT EXISTS (SELECT FROM pg_stat_activity AS second, unnest(pg_blocking_pids(second.pid)) AS first (pid)
             WHERE $1 = ANY (pg_blocking_pids(first.pid)))",
        )
        .await;
        gate.batch_execute("COMMIT").await.unwrap();
    };
    let (stored, forgotten, ()) = tokio::join!(
        s.scoped(&a, async move |tx| person.store(tx, batch, outcome).await),
        forgetting,
        open_gate
    );
    stored.expect("the refiner stores its lines");
    forgotten.expect("the forget goes through");
    let left: Vec<String> = rows! { o, "SELECT text FROM memory.lines ORDER BY line_id" };
    assert_eq!(left, [kept]);
    assert_eq!(sentences(&o).await, [""; 0]);
}
