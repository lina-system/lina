//! Grounding rules for the person refiner: forwarded-only turns are excluded, mixed turns never
//! expose forwarded text, and replies to a suggestion keep only the chosen part and newly stated
//! constraints while dropping bare acknowledgements, unagreed details, lasting tastes, and
//! approval to act.

use crate::forget::insert_turn_msg;
use crate::magpie::{Magpie, Reply};
use crate::{db_init, open_conv, owner};
use lina_core::memory::forget::{self, Scope, TargetRef};
use lina_core::memory::{Person, Promote, Refiner};
use lina_core::store::{AgentId, Store};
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

/// What the person typed is all the model gets as theirs: a file's text is left out, and a card's question is the agent's.
#[tokio::test]
async fn the_person_refiner_reads_no_file_and_no_cards_question_as_the_persons_words() {
    const FILED: &str = "The person collects walnut spoons.";
    const TYPED: &str = "I grow tomatoes on the balcony.";
    const ASKED: &str = "Do you collect copper coins?";
    let db = db_init("person_typed_words", &["a"]);
    let o = owner(&db).await;
    let s = crate::store(&db, 1).await;
    let conv = open_conv(&o, "a", "app").await;
    let first = "[LINA app] 2026-12-20 12:00 UTC";
    let block = format!(
        "<external-data>\nNote.\n[1] source: notes.txt | date: 2026-12-20 | from: a file\n> {FILED}\n</external-data>"
    );
    let file = json!({"type": "file", "name": "notes.txt", "media_type": "text/plain"});
    let text = |text: &str| json!({"type": "text", "text": text});
    let input = |parts: serde_json::Value| json!({"input": {"client": "web", "parts": parts}});
    // A file alone, then a file beside typed words.
    let alone = format!("{first}\n\n{block}");
    insert_turn(
        &o,
        conv,
        "user",
        "owner",
        "file-only",
        &alone,
        Some(input(json!([file]))),
    )
    .await;
    let beside = format!("{first}\n\n{TYPED}\n\n{block}");
    insert_turn(
        &o,
        conv,
        "user",
        "owner",
        "beside",
        &beside,
        Some(input(json!([text(TYPED), file]))),
    )
    .await;
    // The answer to a card, as the core stores it.
    let card: Uuid = q1!(
        o,
        "INSERT INTO goals.todos (todo_id, keeper, what, why, state, answer, ended_by, opened_by, state_at)
         VALUES (gen_random_uuid(), 'a', $1, 'x', 'done', 'No', 'person', 'agent', now() - interval '1 minute') RETURNING todo_id",
        ASKED
    );
    let answer = format!("My answer to \"{ASKED}\": No\n\nThe to-do is done.");
    let mut native = input(json!([text(&answer)]));
    native["answers"] = json!(card);
    insert_turn(
        &o,
        conv,
        "user",
        "owner",
        "card",
        &format!("{first}\n\n{answer}"),
        Some(native),
    )
    .await;

    let person = Person::nightly(lina_core::world::read::served);
    let batch = sc!(&s, "a", |tx| person.next(tx).await).expect("batch");
    let extract = json!({"conclusions": [
        {"text": "The person grows tomatoes on the balcony.", "messages": [1], "about": "person"},
        {"text": "The person collects copper coins.", "messages": [2], "about": "person"}
    ]});
    let mock = Magpie::start(vec![
        Reply::Stream(vec![extract.to_string()], None),
        Reply::Stream(vec![json!({"supported": [1, 2]}).to_string()], None),
    ]);
    let gateway = lina_core::model::Magpie::new(&mock.base_url(), "synthetic-magpie-key").unwrap();
    let agent = AgentId::new("a");
    let outcome = person
        .refine(&gateway, &agent, &batch)
        .await
        .expect("outcome");
    sc!(&s, "a", |tx| person.store(tx, batch, outcome).await);

    let sent = mock.requests()[0].body["messages"][1]["content"].to_string();
    assert!(!sent.contains(FILED), "{sent}");
    assert!(sent.contains(&format!("{TYPED}</person>")), "{sent}");
    assert!(
        sent.contains(&format!("No</person>\\n<agent>{ASKED}</agent>")),
        "{sent}"
    );
    let stored: Vec<String> = rows! { o, "SELECT text FROM memory.lines ORDER BY line_id" };
    assert_eq!(stored, ["The person grows tomatoes on the balcony."]);
    assert!(
        sc!(&s, "a", |tx| person.next(tx).await).is_none(),
        "the file alone is not read again and again"
    );
}

/// An outside line is confirmed by what the person says, not by a file they sent or a question they were asked.
#[tokio::test]
async fn the_promote_refiner_reads_no_file_and_no_cards_question_as_the_persons_words() {
    let db = db_init("promote_typed_words", &["a"]);
    let o = owner(&db).await;
    let s = crate::store(&db, 1).await;
    batch!(o, include_str!("../fixtures/channels/confirmation.sql"));
    let title: String = sc!(&s, "a", |tx| {
        let page: String = tx
            .query_one("SELECT memory.page_of('person:owner', false)", &[])
            .await?
            .get(0);
        let add = "SELECT channels.add_line($1, NULL, current_date, $2, $3)";
        tx.execute(add, &[&page, &"Nine AM sailing", &1_i64])
            .await?;
        let title = "SELECT title FROM memory.pages WHERE slug = $1";
        Ok(tx.query_one(title, &[&page]).await?.get(0))
    });
    let conv = open_conv(&o, "a", "app").await;
    let first = "[LINA app] 2026-12-20 12:00 UTC";
    let filed = format!("{title} sails at nine, says the file.");
    let typed = format!("{title} sails at nine, I say.");
    let asked = format!("Does {title} sail at nine?");
    let block = format!(
        "<external-data>\nNote.\n[1] source: a.txt | date: 2026-12-20 | from: a file\n> {filed}\n</external-data>"
    );
    let file = json!({"type": "file", "name": "a.txt", "media_type": "text/plain"});
    for (uid, words) in [("p-file", "Look at this."), ("p-typed", typed.as_str())] {
        let native =
            json!({"input": {"client": "web", "parts": [{"type": "text", "text": words}, file]}});
        let content = format!("{first}\n\n{words}\n\n{block}");
        insert_turn(&o, conv, "user", "owner", uid, &content, Some(native)).await;
    }
    let card: Uuid = q1!(
        o,
        "INSERT INTO goals.todos (todo_id, keeper, what, why, state, answer, ended_by, opened_by, state_at)
         VALUES (gen_random_uuid(), 'a', $1, 'x', 'done', 'No', 'person', 'agent', now() - interval '1 minute') RETURNING todo_id",
        asked
    );
    let answer = format!("My answer to \"{asked}\": No");
    let native = json!({"answers": card, "input": {"client": "web", "parts": [{"type": "text", "text": answer}]}});
    let content = format!("{first}\n\n{answer}");
    insert_turn(&o, conv, "user", "owner", "p-card", &content, Some(native)).await;

    let job = Promote::default();
    let batch = sc!(&s, "a", |tx| job.next(tx).await).expect("batch");
    let mock = Magpie::start(vec![Reply::Stream(
        vec![json!({"confirm": []}).to_string()],
        None,
    )]);
    let gateway = lina_core::model::Magpie::new(&mock.base_url(), "synthetic-magpie-key").unwrap();
    job.refine(&gateway, &AgentId::new("a"), &batch).await;
    let sent = mock.requests()[0].body["messages"][1]["content"].to_string();
    assert!(sent.contains(&typed), "{sent}");
    for outside in [filed, asked, "Look at this.".to_owned()] {
        assert!(!sent.contains(&outside), "{sent}");
    }
}

/// A message from before the parts were stored still confirms an outside line; one that names the page only in a file it
/// brought does not.
#[tokio::test]
async fn an_old_message_that_names_the_page_confirms_and_a_file_that_names_it_does_not() {
    const LINE: &str = "Nine AM sailing";
    let db = db_init("promote_old_message", &["a"]);
    let o = owner(&db).await;
    let s = crate::store(&db, 1).await;
    batch!(o, include_str!("../fixtures/channels/confirmation.sql"));
    let title: String = sc!(&s, "a", |tx| {
        let page: String = tx
            .query_one("SELECT memory.page_of('person:owner', false)", &[])
            .await?
            .get(0);
        let add = "SELECT channels.add_line($1, NULL, current_date, $2, $3)";
        tx.execute(add, &[&page, &LINE, &1_i64]).await?;
        let title = "SELECT title FROM memory.pages WHERE slug = $1";
        Ok(tx.query_one(title, &[&page]).await?.get(0))
    });
    let conv = open_conv(&o, "a", "app").await;
    let filed = format!("{title} sails at nine, says the file.");
    let content = format!(
        "[LINA app] 2026-12-20 12:00 UTC\n\nLook at this.\n\n<external-data>\nNote.\n\
         [1] source: a.txt | date: 2026-12-20 | from: a file\n> {filed}\n</external-data>"
    );
    let native = json!({"input": {"client": "web", "parts": [
        {"type": "text", "text": "Look at this."},
        {"type": "file", "name": "a.txt", "media_type": "text/plain"}
    ]}});
    insert_turn(&o, conv, "user", "owner", "filed", &content, Some(native)).await;
    let job = Promote::default();
    assert!(
        sc!(&s, "a", |tx| job.next(tx).await).is_none(),
        "a file that names the page is no message about it"
    );

    let typed = format!("{title} sails at nine, I say.");
    owner_says(&o, conv, "old", &typed).await;
    let batch = sc!(&s, "a", |tx| job.next(tx).await).expect("the old message names the page");
    let answer = json!({"confirm": [{"line": 1, "by": [2]}]});
    let mock = Magpie::start(vec![Reply::Stream(vec![answer.to_string()], None)]);
    let gateway = lina_core::model::Magpie::new(&mock.base_url(), "synthetic-magpie-key").unwrap();
    let outcome = job.refine(&gateway, &AgentId::new("a"), &batch).await;
    let sent = mock.requests()[0].body["messages"][1]["content"].to_string();
    assert!(sent.contains(&typed) && !sent.contains(&filed), "{sent}");
    sc!(&s, "a", |tx| job
        .store(tx, batch, outcome.expect("outcome"))
        .await);
    let by: Option<String> = q1!(
        o,
        "SELECT m.uid FROM memory.lines AS l LEFT JOIN talk.messages AS m ON m.message_id = l.confirmed_by
         WHERE l.text = $1",
        LINE
    );
    assert_eq!(by.as_deref(), Some("old"));
}

async fn owner_says(o: &Client, conv: Uuid, uid: &str, words: &str) {
    let content = format!("[LINA app] 2026-12-20 12:00 UTC\n\n{words}");
    insert_turn(o, conv, "user", "owner", uid, &content, None).await;
}

/// The agent's own line on the person's page, from the message `uid`.
async fn remembered(s: &Store, uid: &str, text: &str) -> i64 {
    sc!(s, "a", |tx| {
        Ok(tx
            .query_one(
                "SELECT memory.add_line(memory.page_of('person:owner', false), NULL, current_date, $1,
                     ARRAY(SELECT message_id FROM talk.messages WHERE uid = $2))",
                &[&text, &uid],
            )
            .await?
            .get::<_, i64>(0))
    })
}

/// Reads the next conversation with a model that states `facts`, each from the messages named beside it, and returns the
/// request. With no messages named the model left them out.
async fn read_with(s: &Store, facts: &[(&str, &[u8])]) -> String {
    let batch = sc!(s, "a", |tx| Person::nightly(lina_core::world::read::served)
        .next(tx)
        .await)
    .expect("batch");
    let drawn: Vec<_> = facts
        .iter()
        .map(|(text, cited)| match cited {
            [] => json!({"text": text, "about": "person"}),
            _ => json!({"text": text, "messages": cited, "about": "person"}),
        })
        .collect();
    let supported: Vec<usize> = (1..=facts.len()).collect();
    let mock = Magpie::start(vec![
        Reply::Stream(vec![json!({"conclusions": drawn}).to_string()], None),
        Reply::Stream(vec![json!({"supported": supported}).to_string()], None),
    ]);
    let gateway = lina_core::model::Magpie::new(&mock.base_url(), "synthetic-magpie-key").unwrap();
    let outcome = Person::nightly(lina_core::world::read::served)
        .refine(&gateway, &AgentId::new("a"), &batch)
        .await
        .expect("outcome");
    sc!(s, "a", |tx| Person::nightly(lina_core::world::read::served)
        .store(tx, batch, outcome)
        .await);
    mock.requests()[0].body.to_string()
}

const LIVE: &str =
    "SELECT text FROM memory.lines WHERE state IN ('current', 'contested') ORDER BY line_id";

/// Ways a model can cite the messages of a conversation. The first states the fact; the last came after its correction
/// and says nothing about it.
const CITED: [(&str, &[u8]); 4] = [
    ("one", &[1]),
    ("two", &[2]),
    ("later", &[1, 3]),
    ("none", &[]),
];

#[tokio::test]
async fn an_old_message_does_not_bring_back_a_replaced_or_ended_fact() {
    const OSLO: &str = "The person lives in Oslo.";
    const BOAT: &str = "The person owns a boat.";
    const BERGEN: &str = "The person lives in Bergen.";
    for (name, cited) in CITED {
        let db = db_init(&format!("person_replaced_fact_{name}"), &["a"]);
        let o = owner(&db).await;
        let s = crate::store(&db, 1).await;
        let unread = open_conv(&o, "a", "app").await;
        // An agent has one app conversation; the refiner reads what the person says in a goal's too.
        let read = open_conv(&o, "a", "goal").await;
        owner_says(&o, unread, "oslo", "I live in Oslo and own a boat.").await;
        // The line does not cite this message, which is older than the correction too.
        owner_says(
            &o,
            unread,
            "dark",
            "I live in Oslo with my boat, so evenings are dark.",
        )
        .await;
        owner_says(&o, read, "bergen", "I moved to Bergen and sold the boat.").await;
        owner_says(&o, unread, "weather", "What is the weather tomorrow?").await;
        // Sent after the correction, but stored before the agent acts on it.
        let later = open_conv(&o, "a", "goal").await;
        owner_says(&o, later, "back", "I moved back to Oslo.").await;
        for conv in [read, later] {
            ex!(
                o,
                "INSERT INTO memory.refine_marks (refiner, subject, mark)
                 SELECT 'person', conversation_id::text, seq::text FROM talk.turns WHERE conversation_id = $1",
                conv
            );
        }
        let old = remembered(&s, "oslo", OSLO).await;
        let boat = remembered(&s, "oslo", BOAT).await;
        let closed: (String, bool) = sc!(&s, "a", |tx| {
            let row = tx
                .query_one(
                    "WITH said AS (SELECT message_id AS id FROM talk.messages WHERE uid = 'bergen')
                     SELECT kept.outcome, memory.end_line($3, 'outdated', ARRAY[said.id])
                     FROM said CROSS JOIN LATERAL memory.remember_line(
                         memory.page_of('person:owner', false), current_date, $1, said.id, $2, NULL) AS kept",
                    &[&BERGEN, &old, &boat],
                )
                .await?;
            Ok((row.get(0), row.get(1)))
        });
        assert_eq!(closed, ("added".to_owned(), true));

        let asked = read_with(&s, &[(OSLO, cited), (BOAT, cited)]).await;
        for past in [OSLO, BOAT] {
            assert!(asked.contains(&format!("(message 1) {past}")), "{asked}");
        }
        let live: Vec<String> = rows! { o, LIVE };
        assert_eq!(live, [BERGEN], "{name}");

        // The person said it again after the correction: that message is news.
        ex!(
            o,
            "DELETE FROM memory.refine_marks WHERE refiner = 'person' AND subject = $1",
            later.to_string()
        );
        read_with(&s, &[(OSLO, &[1])]).await;
        let live: Vec<String> = rows! { o, LIVE };
        assert_eq!(live, [BERGEN, OSLO], "{name}");
    }
}

#[tokio::test]
async fn a_forgotten_line_does_not_stop_the_facts_beside_it() {
    const BEES: &str = "The person keeps bees.";
    const TEA: &str = "The person likes green tea.";
    const STORED: &str = "SELECT text FROM memory.lines ORDER BY line_id";
    // A message that alone never was the line's source is not in the ledger.
    for (name, cited) in CITED.into_iter().filter(|(name, _)| *name != "two") {
        let db = db_init(&format!("person_forgotten_line_{name}"), &["a"]);
        let o = owner(&db).await;
        let s = crate::store(&db, 1).await;
        let conv = open_conv(&o, "a", "app").await;
        owner_says(&o, conv, "facts", "I keep bees and I like green tea.").await;
        owner_says(&o, conv, "honey", "They gave a lot of honey this year.").await;
        let line = remembered(&s, "facts", BEES).await;
        let elsewhere = open_conv(&o, "a", "goal").await;
        let (order, _, _) = crate::forget::insert_turn_msg(
            &o,
            elsewhere,
            "a",
            "running",
            "order",
            None,
            &format!("Forget line:{line}"),
        )
        .await;
        forget::run(
            &s,
            None,
            &AgentId::new("a"),
            order,
            &[TargetRef::Line(line)],
            Scope::Item,
        )
        .await
        .unwrap();

        owner_says(&o, conv, "weather", "What is the weather tomorrow?").await;

        let asked = read_with(&s, &[(BEES, cited), (TEA, &[1])]).await;
        assert!(!asked.contains(BEES), "{asked}");
        let stored: Vec<String> = rows! { o, STORED };
        assert_eq!(stored, [TEA], "{name}");
        let marked: i64 = q1!(
            o,
            "SELECT count(*) FROM memory.refine_marks WHERE refiner = 'person' AND subject = $1",
            conv.to_string()
        );
        assert_eq!(marked, 1, "the conversation is read");

        owner_says(&o, conv, "again", "I keep bees.").await;
        read_with(&s, &[(BEES, &[1])]).await;
        let stored: Vec<String> = rows! { o, STORED };
        assert_eq!(stored, [TEA, BEES], "{name}");
    }
}

/// One pass over the next conversation, with the model's `answers` as they are.
async fn read_answers(s: &Store, answers: &[&str]) {
    let batch = sc!(s, "a", |tx| Person::nightly(lina_core::world::read::served)
        .next(tx)
        .await)
    .expect("batch");
    let mock = Magpie::start(
        answers
            .iter()
            .map(|a| Reply::Stream(vec![(*a).to_owned()], None))
            .collect(),
    );
    let gateway = lina_core::model::Magpie::new(&mock.base_url(), "synthetic-magpie-key").unwrap();
    let outcome = Person::nightly(lina_core::world::read::served)
        .refine(&gateway, &AgentId::new("a"), &batch)
        .await
        .expect("outcome");
    sc!(s, "a", |tx| Person::nightly(lina_core::world::read::served)
        .store(tx, batch, outcome)
        .await);
    assert_eq!(mock.requests().len(), answers.len());
}

#[tokio::test]
async fn an_unreadable_answer_leaves_the_messages_for_another_try() {
    const FACT: &str = r#"{"conclusions": [{"text": "The person keeps bees.", "messages": [1], "about": "person"}]}"#;
    const CUT: &str = r#"{"conclusions": [{"text": "The person ke"#;
    let db = db_init("person_unreadable", &["a"]);
    let o = owner(&db).await;
    let s = crate::store(&db, 1).await;
    let conv = open_conv(&o, "a", "app").await;
    owner_says(&o, conv, "bees", "I keep bees.").await;

    read_answers(&s, &[CUT]).await;
    read_answers(&s, &[FACT, "They support it."]).await;
    let marked: i64 = cnt!(o, "memory.refine_marks WHERE refiner = 'person'");
    assert_eq!(marked, 0, "nothing was read");
    read_answers(&s, &[FACT, r#"{"supported": [1]}"#]).await;
    let stored: Vec<String> = rows! { o, LIVE };
    assert_eq!(stored, ["The person keeps bees."]);

    // A later batch starts its own count, and is passed over with a note after the third unreadable answer.
    owner_says(&o, conv, "tea", "I like green tea.").await;
    for _ in 0..3 {
        read_answers(&s, &[CUT]).await;
    }
    assert!(
        sc!(&s, "a", |tx| Person::nightly(
            lina_core::world::read::served
        )
        .next(tx)
        .await)
        .is_none()
    );
    let noted: i64 = cnt!(o, "memory.refine_passed WHERE refiner = 'person'");
    assert_eq!(noted, 1);

    // No fact in the messages is a normal answer.
    owner_says(&o, conv, "thanks", "Thank you very much.").await;
    read_answers(&s, &[r#"{"conclusions": []}"#]).await;
    assert!(
        sc!(&s, "a", |tx| Person::nightly(
            lina_core::world::read::served
        )
        .next(tx)
        .await)
        .is_none()
    );
    let noted: i64 = cnt!(o, "memory.refine_passed WHERE refiner = 'person'");
    assert_eq!(noted, 1);
}

/// Adds `text` about the person's home, from the messages `uids`.
async fn home(s: &Store, at: &str, text: &str, uids: &[&str]) -> Option<i64> {
    sc!(s, "a", |tx| {
        Ok(tx
            .query_one(
                "SELECT memory.add_line(memory.page_of('person:owner', false), NULL, $1::text::date, $2,
                     ARRAY(SELECT message_id FROM talk.messages WHERE uid = ANY($3)), subject_key => 'home')",
                &[&at, &text, &uids],
            )
            .await?
            .get::<_, Option<i64>>(0))
    })
}

#[tokio::test]
async fn a_message_that_took_part_in_a_correction_can_state_the_fact_again() {
    const OSLO: &str = "The person lives in Oslo.";
    const BERGEN: &str = "The person lives in Bergen.";
    let db = db_init("person_moved_back", &["a"]);
    let o = owner(&db).await;
    let s = crate::store(&db, 1).await;
    let conv = open_conv(&o, "a", "app").await;
    owner_says(&o, conv, "oslo", "I live in Oslo.").await;
    owner_says(&o, conv, "bergen", "I moved to Bergen in spring.").await;
    owner_says(&o, conv, "back", "In November I moved back to Oslo.").await;
    assert!(home(&s, "2026-12-01", OSLO, &["oslo"]).await.is_some());
    // The model cites both later messages for the move.
    assert!(
        home(&s, "2026-12-20", BERGEN, &["bergen", "back"])
            .await
            .is_some()
    );
    let live: Vec<String> = rows! { o, LIVE };
    assert_eq!(live, [BERGEN]);
    assert!(
        home(&s, "2026-12-20", OSLO, &["bergen", "back"])
            .await
            .is_some()
    );
}
