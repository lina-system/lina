//! Grounding rules for the person refiner: forwarded-only turns are excluded, mixed turns never
//! expose forwarded text, and replies to a suggestion keep only the chosen part and newly stated
//! constraints while dropping bare acknowledgements, unagreed details, lasting tastes, and
//! approval to act.

use crate::forget::insert_turn_msg;
use crate::magpie::{Magpie, Reply};
use crate::{db_init, open_conv, owner};
use lina_core::memory::forget::{self, Scope, TargetRef};
use lina_core::memory::{Person, Refiner};
use lina_core::store::AgentId;
use serde_json::json;
use tokio_postgres::Client;
use uuid::Uuid;

const SUGGESTION: &str = "I suggest the Saturday morning pottery wheel class at Clayworks for $85 \
with a non-refundable deposit. Shall I email the studio and note that pottery is your favorite hobby?";
const FORWARDED_FACT: &str = "Ann's cat is named Biscuit.";

async fn insert_turn(
    o: &Client,
    conv: Uuid,
    role: &str,
    speaker: &str,
    uid: &str,
    content: &str,
    native: Option<serde_json::Value>,
) {
    let turn: Uuid = q1!(
        o,
        "INSERT INTO talk.turns(turn_id, agent_id, conversation_id, state, model, reasoning_effort)
         VALUES(gen_random_uuid(), 'a', $1, 'complete', 'test-model', 'medium')
         RETURNING turn_id",
        conv
    );
    let native_json = native.map(tokio_postgres::types::Json);
    ex!(
        o,
        "INSERT INTO talk.messages(uid, source, agent_id, role, speaker, content, content_sha256, turn_id, native)
         VALUES($1, 'app', 'a', $2, $3, $4, 'x', $5, $6)",
        uid,
        role,
        speaker,
        content,
        turn,
        native_json
    );
}

#[tokio::test]
async fn forwarded_only_turn_is_excluded_from_person_refiner() {
    let db = db_init("person_forwarded_only", &["a"]);
    let o = owner(&db).await;
    let s = crate::store(&db, 1).await;
    let conv = open_conv(&o, "a", "app").await;
    insert_turn(
        &o,
        conv,
        "user",
        "owner",
        "fwd-only",
        "[LINA app] 2026-12-20 12:00 UTC\n\n",
        Some(json!({"input": {"client": "web", "parts": [
            {"type": "forwarded", "from": "Ann", "date": "2026-03-04T05:06:07Z"}
        ]}})),
    )
    .await;
    ex!(
        o,
        "INSERT INTO talk.messages(uid, source, agent_id, role, speaker, content, content_sha256, turn_id, native)
         SELECT 'fwd-outside', 'app', 'a', 'user', 'outside', $1, 'x', turn_id, $2
         FROM talk.turns WHERE conversation_id = $3",
        format!("<external-data>\n> {FORWARDED_FACT}\n</external-data>"),
        tokio_postgres::types::Json(json!({"forwarded": [
            {"from": "Ann", "date": "2026-03-04T05:06:07Z", "text": FORWARDED_FACT}
        ]})),
        conv
    );
    let person = Person::nightly(lina_core::world::read::served);
    let batch = sc!(&s, "a", |tx| person.next(tx).await);
    assert!(
        batch.is_none(),
        "forwarded-only turn must not be refined as the person's own words"
    );
}

#[tokio::test]
async fn suggestion_reply_keeps_only_chosen_part_and_new_constraint() {
    let db = db_init("person_suggestion_reply", &["a"]);
    let o = owner(&db).await;
    let s = crate::store(&db, 1).await;
    let conv = open_conv(&o, "a", "app").await;

    insert_turn(&o, conv, "assistant", "agent", "s1", SUGGESTION, None).await;
    insert_turn(
        &o,
        conv,
        "user",
        "owner",
        "partial",
        "[LINA app] 2026-12-20 12:01 UTC\n\nSaturday morning at Clayworks works, for a single session only.",
        None,
    )
    .await;
    insert_turn(&o, conv, "assistant", "agent", "s2", SUGGESTION, None).await;
    insert_turn(
        &o,
        conv,
        "user",
        "owner",
        "ack",
        "[LINA app] 2026-12-20 12:02 UTC\n\nOkay, thanks.",
        None,
    )
    .await;
    insert_turn(&o, conv, "assistant", "agent", "s3", SUGGESTION, None).await;
    insert_turn(
        &o,
        conv,
        "user",
        "owner",
        "correction",
        "[LINA app] 2026-12-20 12:03 UTC\n\nNo, Sunday afternoon instead, not Saturday morning.",
        None,
    )
    .await;

    let person = Person::nightly(lina_core::world::read::served);
    let batch = sc!(&s, "a", |tx| person.next(tx).await).expect("batch");
    let extract = json!({"conclusions": [
        {"text": "The person chose Saturday morning at Clayworks.", "messages": [1], "about": "person"},
        {"text": "The person wants a single session only.", "messages": [1], "about": "person"},
        {"text": "The person agreed to the $85 non-refundable deposit.", "messages": [1], "about": "person"},
        {"text": "Pottery is the person's favorite hobby.", "messages": [1], "about": "person"},
        {"text": "The person approved emailing the studio.", "messages": [1], "about": "person"},
        {"text": "The person accepted the Saturday morning pottery class.", "messages": [2], "about": "person"},
        {"text": "The person wants Sunday afternoon instead of Saturday morning.", "messages": [3], "about": "person"},
        {"text": "The person wants Sunday afternoon at Clayworks for $85.", "messages": [3], "about": "person"},
        {"text": "Pottery is the person's lasting favorite hobby.", "messages": [3], "about": "person"},
        {"text": "The person approved emailing the studio for Sunday afternoon.", "messages": [3], "about": "person"}
    ]});
    let verify = json!({"supported": [1, 2, 3, 4, 5, 6, 7, 8, 9, 10]});
    let mock = Magpie::start(vec![
        Reply::Stream(vec![extract.to_string()], None),
        Reply::Stream(vec![verify.to_string()], None),
    ]);
    let gateway = lina_core::model::Magpie::new(&mock.base_url(), "synthetic-magpie-key").unwrap();
    let outcome = person
        .refine(&gateway, &AgentId::new("a"), &batch)
        .await
        .expect("outcome");
    sc!(&s, "a", |tx| person.store(tx, batch, outcome).await);

    let requests = mock.requests();
    assert_eq!(requests.len(), 2);

    let stored: Vec<String> = rows! { o, "SELECT text FROM memory.lines ORDER BY line_id" };
    assert_eq!(
        stored,
        [
            "The person chose Saturday morning at Clayworks.",
            "The person wants a single session only.",
            "The person wants Sunday afternoon instead of Saturday morning.",
        ]
    );
}

#[tokio::test]
async fn a_forgotten_line_drawn_again_does_not_keep_its_conversation_unread() {
    let db = db_init("person_forgotten_line", &["a"]);
    let o = owner(&db).await;
    let s = crate::store(&db, 2).await;
    let agent = AgentId::new("a");
    let who = Some("person:owner");
    let conv = open_conv(&o, "a", "app").await;
    let words = "My sister Ann lives in Oslo, and I grow tomatoes on the balcony of my flat.";
    let (_, said, _) = insert_turn_msg(&o, conv, "a", "complete", "said", who, words).await;
    let (forgotten, kept) = (
        "The person's sister Ann lives in Oslo.",
        "The person grows tomatoes on the balcony of their flat.",
    );
    // The agent wrote this line itself, before the refiner read the conversation.
    batch!(o, "SET lina.agent_id = 'a'");
    let line: i64 = q1!(
        o,
        "SELECT line_id FROM memory.remember_line(memory.page_of('person:owner', false), '2026-12-20', $1, $2, NULL, NULL, NULL)",
        forgotten,
        said
    );
    let ordering = open_conv(&o, "a", "goal").await;
    let order = format!("Forget line:{line}.");
    let (order, _, _) = insert_turn_msg(&o, ordering, "a", "running", "order", who, &order).await;
    forget::run(
        &s,
        None,
        &agent,
        order,
        &[TargetRef::Line(line)],
        Scope::Item,
    )
    .await
    .unwrap();

    let person = Person::nightly(lina_core::world::read::served);
    let batch = sc!(&s, "a", |tx| person.next(tx).await).expect("batch");
    let extract = json!({"conclusions": [
        {"text": forgotten, "messages": [1], "about": "person"},
        {"text": kept, "messages": [1], "about": "person"}
    ]});
    let mock = Magpie::start(vec![
        Reply::Stream(vec![extract.to_string()], None),
        Reply::Stream(vec![json!({"supported": [1, 2]}).to_string()], None),
    ]);
    let gateway = lina_core::model::Magpie::new(&mock.base_url(), "synthetic-magpie-key").unwrap();
    let outcome = person.refine(&gateway, &agent, &batch).await;
    let outcome = outcome.expect("outcome");
    let stored = s
        .scoped(&agent, async |tx| person.store(tx, batch, outcome).await)
        .await;
    assert!(stored.is_ok(), "the conversation stays unread: {stored:?}");
    let lines: Vec<String> = rows! { o, "SELECT text FROM memory.lines ORDER BY line_id" };
    assert_eq!(lines, [kept]);
    assert!(sc!(&s, "a", |tx| person.next(tx).await).is_none());
}

#[tokio::test]
async fn bare_yes_is_a_fact_after_a_factual_question_and_nothing_after_a_suggestion() {
    let db = db_init("person_bare_answer", &["a"]);
    let o = owner(&db).await;
    let s = crate::store(&db, 1).await;
    let conv = open_conv(&o, "a", "app").await;
    let long = format!(
        "First remark. {}Do you work at a bakery?",
        "The studio opens early. ".repeat(100)
    );
    for (n, (asked, said)) in [
        ("Do you have a dog?", "Yes."),
        ("서울에 사세요?", "네."),
        ("Shall I book the Saturday class?", "Yes."),
        ("Do you give permission to email the studio?", "Yes."),
        ("Were you married?", "Yes."),
        (&long, "Yes."),
    ]
    .into_iter()
    .enumerate()
    {
        insert_turn(
            &o,
            conv,
            "assistant",
            "agent",
            &format!("q{n}"),
            asked,
            None,
        )
        .await;
        let content = format!("[LINA app] 2026-12-20 12:0{n} UTC\n\n{said}");
        insert_turn(&o, conv, "user", "owner", &format!("a{n}"), &content, None).await;
    }

    let person = Person::nightly(lina_core::world::read::served);
    let batch = sc!(&s, "a", |tx| person.next(tx).await).expect("batch");
    let extract = json!({"conclusions": [
        {"text": "The person has a dog.", "messages": [1], "about": "person"},
        {"text": "이 사람은 서울에 산다.", "messages": [2], "about": "person"},
        {"text": "The person wants the Saturday class.", "messages": [3], "about": "person"},
        {"text": "The person gives permission to email the studio.", "messages": [4], "about": "person"},
        {"text": "The person is married.", "messages": [5], "about": "person"},
        {"text": "The person works at a bakery.", "messages": [6], "about": "person"}
    ]});
    let mock = Magpie::start(vec![
        Reply::Stream(vec![extract.to_string()], None),
        Reply::Stream(
            vec![json!({"supported": [1, 2, 3, 4, 5, 6]}).to_string()],
            None,
        ),
    ]);
    let gateway = lina_core::model::Magpie::new(&mock.base_url(), "synthetic-magpie-key").unwrap();
    let outcome = person
        .refine(&gateway, &AgentId::new("a"), &batch)
        .await
        .expect("outcome");
    sc!(&s, "a", |tx| person.store(tx, batch, outcome).await);

    let stored: Vec<String> = rows! { o, "SELECT text FROM memory.lines ORDER BY line_id" };
    assert_eq!(
        stored,
        [
            "The person has a dog.",
            "이 사람은 서울에 산다.",
            "The person works at a bakery.",
        ]
    );
    for request in mock.requests() {
        let sent = request.body.to_string();
        let (_, reply) = sent.split_once("<agent>First remark.").expect("the start");
        let (reply, _) = reply.split_once("</agent>").unwrap();
        assert!(reply.ends_with("Do you work at a bakery?"), "{reply}");
        assert!("First remark.".len() + reply.chars().count() <= 2_000);
    }
}
