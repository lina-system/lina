//! The nightly batch (lina#1412, R4): an external line enters a page's compiled truth only once a message of the
//! person or a second independent source confirms it. The batch is made due through its routine row, as the
//! scheduler fires it; `promote` and `consolidate` each keep their own budget, an answer off its shape writes nothing
//! and is asked again the next night, and a night with no new input makes no model call. `keep` runs from its own
//! routine row.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::magpie::{Magpie, Reply, Request};
use crate::server::Core;
use crate::support::{self, Database};

use super::external::{append, extracted, item, keep, message, person_page, spool};
use super::{alpha, owner, post};

/// What a request to the model is, by a phrase only its system prompt holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Kind {
    Extract,
    Person,
    Promote,
    Consolidate,
    Turn,
}

fn kind(request: &Request) -> Kind {
    let body = request.body.to_string();
    [
        ("You read one message from an outside source", Kind::Extract),
        ("explicit atomic facts", Kind::Person),
        (
            "An unconfirmed line enters the knowledge base",
            Kind::Promote,
        ),
        ("Write the page's compiled truth", Kind::Consolidate),
    ]
    .into_iter()
    .find_map(|(phrase, kind)| body.contains(phrase).then_some(kind))
    .unwrap_or(Kind::Turn)
}

type Script = Arc<Mutex<HashMap<Kind, VecDeque<Reply>>>>;

/// A mock that answers each kind of request from its own queue: a valid empty answer when the queue is empty, and a
/// short reply to a turn.
fn model() -> (Magpie, Script) {
    let script: Script = Arc::default();
    let queues = Arc::clone(&script);
    let magpie = Magpie::answering(move |request| {
        let kind = kind(request);
        let scripted = queues
            .lock()
            .unwrap()
            .get_mut(&kind)
            .and_then(VecDeque::pop_front);
        scripted.unwrap_or_else(|| {
            let text = match kind {
                Kind::Promote => json!({"confirm": []}).to_string(),
                Kind::Person => json!({"conclusions": []}).to_string(),
                Kind::Consolidate => json!({"compiled_truth": "Nothing new."}).to_string(),
                Kind::Extract | Kind::Turn => "Noted.".to_owned(),
            };
            Reply::Stream(vec![text], None)
        })
    });
    (magpie, script)
}

fn answer(script: &Script, kind: Kind, value: Value) {
    raw(script, kind, &value.to_string());
}

fn raw(script: &Script, kind: Kind, text: &str) {
    script
        .lock()
        .unwrap()
        .entry(kind)
        .or_default()
        .push_back(Reply::Stream(vec![text.to_owned()], None));
}

/// The requests of one kind the mock received.
fn asked(magpie: &Magpie, of: Kind) -> Vec<Request> {
    magpie
        .requests()
        .into_iter()
        .filter(|request| kind(request) == of)
        .collect()
}

const ENDED: &str = "lina-core: the nightly batch ended: ";

/// Makes the nightly routine due, as its slot coming would, and returns the line the batch ends with.
async fn night(database: &Database, core: &Core) -> String {
    let before = core
        .stderr()
        .iter()
        .filter(|line| line.starts_with(ENDED))
        .count();
    owner(database)
        .await
        .execute(
            "UPDATE work.routines SET next_due = now() WHERE job = 'nightly'",
            &[],
        )
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        let ended: Vec<String> = core
            .stderr()
            .into_iter()
            .filter(|line| line.starts_with(ENDED))
            .collect();
        if ended.len() > before {
            return ended[before].clone();
        }
        assert!(Instant::now() < deadline, "the nightly batch did not end");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

const PAGE: &str = "person:owner";

async fn compiled(database: &Database, slug: &str) -> String {
    owner(database)
        .await
        .query_one(
            "SELECT compiled_truth FROM brain.pages WHERE slug = $1",
            &[&slug],
        )
        .await
        .unwrap()
        .get(0)
}

/// A line of the page, written as the person refiner would have.
async fn agent_line(database: &Database, slug: &str, text: &str) {
    owner(database)
        .await
        .execute(
            "INSERT INTO brain.lines (agent_id, page_slug, at, grade, text) VALUES ('*', $1, '2026-01-01', 'agent', $2)",
            &[&slug, &text],
        )
        .await
        .unwrap();
}

/// How many lines hold this text.
async fn line_count(database: &Database, text: &str) -> i64 {
    owner(database)
        .await
        .query_one("SELECT count(*) FROM brain.lines WHERE text = $1", &[&text])
        .await
        .unwrap()
        .get(0)
}

/// The message that confirms the line of this text, if one does.
async fn confirmed_by(database: &Database, text: &str) -> Option<String> {
    owner(database)
        .await
        .query_one(
            "SELECT m.uid FROM brain.lines AS l LEFT JOIN memory.messages AS m ON m.message_id = l.confirmed_by
             WHERE l.text = $1",
            &[&text],
        )
        .await
        .unwrap()
        .get(0)
}

/// The collector uid of message `native_id` in `room`.
fn uid(room: &str, native_id: &str) -> String {
    format!(
        "{:x}",
        Sha256::digest(json!(["discord", room, native_id]).to_string())
    )
}

fn in_room(room: &str, native_id: &str, text: &str) -> Value {
    message(
        json!({"room_id": room, "native_id": native_id, "uid": uid(room, native_id), "text": text}),
    )
}

const ROWS: &str = "Juniper Vale rows on Sundays.";
const BAKERY: &str = "The bakery on Elm Street closes in May.";

/// R4: the nightly batch leaves an external fact out of compiled truth until the person confirms it to the agent;
/// the next night adds it, and a night after that with no new input asks the model nothing.
#[tokio::test]
async fn a_message_of_the_person_confirms_an_external_line_for_the_next_night() {
    let database = support::database("nightly_person");
    alpha(&database);
    person_page(&database, "Juniper Vale").await;
    agent_line(&database, PAGE, ROWS).await;
    let spool = spool("nightly_person");
    let text = "Heads up from Juniper Vale: the Elm Street bakery shuts its doors in May.";
    append(&spool, 1, in_room("room-a", "1", text));
    keep(&database, &spool);
    let (magpie, script) = model();
    script.lock().unwrap().insert(
        Kind::Extract,
        VecDeque::from([item(
            &uid("room-a", "1"),
            "Juniper Vale",
            "2026-01-02",
            BAKERY,
        )]),
    );
    let core = Core::start(&database, &magpie);
    extracted(&database).await;

    answer(&script, Kind::Consolidate, json!({"compiled_truth": ROWS}));
    night(&database, &core).await;
    // One external line and no message of the person: nothing to confirm, so promote asks nothing.
    assert!(asked(&magpie, Kind::Promote).is_empty());
    let shown = asked(&magpie, Kind::Consolidate);
    assert_eq!(shown.len(), 1);
    assert!(!shown[0].body.to_string().contains("bakery"));
    assert_eq!(compiled(&database, PAGE).await, ROWS);

    post(
        &core,
        "alpha",
        "Juniper Vale told me the Elm Street bakery closes in May.",
    )
    .await;
    let said: String = owner(&database)
        .await
        .query_one(
            "SELECT uid FROM memory.messages WHERE agent_id = 'alpha' AND speaker = 'owner'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    // Item 1 is the external line, item 2 the person's message.
    answer(
        &script,
        Kind::Promote,
        json!({"confirm": [{"line": 1, "by": [2]}]}),
    );
    let both = format!("{ROWS} {BAKERY}");
    answer(&script, Kind::Consolidate, json!({"compiled_truth": both}));
    night(&database, &core).await;
    assert_eq!(confirmed_by(&database, BAKERY).await, Some(said));
    let shown = asked(&magpie, Kind::Consolidate);
    assert!(shown[1].body.to_string().contains(BAKERY));
    assert_eq!(compiled(&database, PAGE).await, both);

    let requests = magpie.requests().len();
    let quiet = night(&database, &core).await;
    assert_eq!(magpie.requests().len(), requests);
    assert_eq!(
        quiet,
        format!("{ENDED}promote 0 calls, 0 characters; consolidate 0 calls, 0 characters")
    );
}

/// R4: a message of the person that an edit took the fact out of confirms nothing: only the newest version of each
/// message is shown, so the external line stays out of compiled truth.
#[tokio::test]
async fn a_message_the_person_edited_the_fact_out_of_does_not_confirm() {
    let database = support::database("nightly_edited");
    alpha(&database);
    person_page(&database, "Juniper Vale").await;
    let spool = spool("nightly_edited");
    let text = "Heads up from Juniper Vale: the Elm Street bakery shuts its doors in May.";
    append(&spool, 1, in_room("room-a", "1", text));
    keep(&database, &spool);
    let (magpie, script) = model();
    script.lock().unwrap().insert(
        Kind::Extract,
        VecDeque::from([item(
            &uid("room-a", "1"),
            "Juniper Vale",
            "2026-01-02",
            BAKERY,
        )]),
    );
    let core = Core::start(&database, &magpie);
    extracted(&database).await;

    post(
        &core,
        "alpha",
        "Juniper Vale told me the Elm Street bakery closes in May.",
    )
    .await;
    // The edit, as the message store keeps one: a new version under `<uid>#<digest>` beside the old row.
    let edit = "Never mind what I said a moment ago.";
    let kept = owner(&database)
        .await
        .execute(
            "INSERT INTO memory.messages (uid, source, agent_id, scope, role, speaker, content, content_sha256,
                 conversation_id, turn_id, ts)
             SELECT m.uid || '#' || left(md5($1), 16), m.source, m.agent_id, m.scope, m.role, m.speaker, $1,
                 encode(sha256(convert_to($1, 'UTF8')), 'hex'), m.conversation_id, m.turn_id, m.ts
             FROM memory.messages AS m WHERE m.agent_id = 'alpha' AND m.speaker = 'owner'",
            &[&edit],
        )
        .await
        .unwrap();
    assert_eq!(kept, 1);
    // Were the old version shown, item 2 would be it, and the store would take it.
    answer(
        &script,
        Kind::Promote,
        json!({"confirm": [{"line": 1, "by": [2]}]}),
    );
    night(&database, &core).await;
    assert_eq!(confirmed_by(&database, BAKERY).await, None);
    assert!(
        asked(&magpie, Kind::Promote)
            .iter()
            .all(|request| !request.body.to_string().contains("closes in May"))
    );
}

const RED: &str = "Juniper Vale's sailboat is red.";

/// R4: a second line from the same room, or one that copies the line's message from another room, confirms
/// nothing; an independent message from another room does, and the next night adds the fact.
#[tokio::test]
async fn an_independent_second_source_confirms_and_the_same_room_or_a_copy_does_not() {
    let database = support::database("nightly_second_source");
    alpha(&database);
    person_page(&database, "Juniper Vale").await;
    agent_line(&database, PAGE, ROWS).await;
    let spool = spool("nightly_second_source");
    let first = "Juniper Vale wrote that her sailboat has been painted a bright red this week.";
    append(&spool, 1, in_room("room-a", "1", first));
    append(
        &spool,
        2,
        in_room(
            "room-a",
            "2",
            "Same room again: the paint on the boat of Juniper is red now.",
        ),
    );
    append(&spool, 3, in_room("room-b", "3", first));
    keep(&database, &spool);
    let (magpie, script) = model();
    script.lock().unwrap().insert(
        Kind::Extract,
        VecDeque::from([
            item(&uid("room-a", "1"), "Juniper Vale", "2026-01-02", RED),
            item(
                &uid("room-a", "2"),
                "Juniper Vale",
                "2026-01-02",
                "Juniper Vale's boat now has red paint.",
            ),
            item(
                &uid("room-b", "3"),
                "Juniper Vale",
                "2026-01-02",
                "Juniper Vale painted her sailboat red.",
            ),
        ]),
    );
    let core = Core::start(&database, &magpie);
    extracted(&database).await;

    // Item 2 is of the same room as item 1, and item 3's message copies item 1's.
    answer(
        &script,
        Kind::Promote,
        json!({"confirm": [{"line": 1, "by": [2, 3]}]}),
    );
    answer(&script, Kind::Consolidate, json!({"compiled_truth": ROWS}));
    night(&database, &core).await;
    let confirmed: i64 = owner(&database)
        .await
        .query_one(
            "SELECT count(*) FROM brain.lines WHERE confirmed_by IS NOT NULL",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(confirmed, 0);
    assert_eq!(compiled(&database, PAGE).await, ROWS);

    append(
        &spool,
        4,
        in_room(
            "room-b",
            "4",
            "Saw the boat at the marina today, freshly red, Juniper's.",
        ),
    );
    keep(&database, &spool);
    answer(
        &script,
        Kind::Extract,
        json!({"who": "Juniper Vale", "when": "2026-01-03", "what": "Juniper Vale's boat at the marina is red.",
               "source_id": format!("msg:messages:{}", uid("room-b", "4"))}),
    );
    answer(
        &script,
        Kind::Promote,
        json!({"confirm": [{"line": 1, "by": [4]}]}),
    );
    let both = format!("{ROWS} {RED}");
    answer(&script, Kind::Consolidate, json!({"compiled_truth": both}));
    night(&database, &core).await;
    assert_eq!(
        confirmed_by(&database, RED).await,
        Some(format!("messages:{}", uid("room-b", "4")))
    );
    assert_eq!(compiled(&database, PAGE).await, both);
}

const FACT: &str = "Juniper Vale's sailboat is red.";
const TUESDAYS: &str = "Juniper Vale paints on Tuesdays.";

/// The same words from two rooms are one line, and the next night confirms that line from the later room.
/// The same words twice in one room stay one line and stay unconfirmed.
#[tokio::test]
async fn the_same_fact_from_two_rooms_is_confirmed_on_the_next_night() {
    let database = support::database("nightly_repeated");
    alpha(&database);
    person_page(&database, "Juniper Vale").await;
    let spool = spool("nightly_repeated");
    append(
        &spool,
        1,
        in_room("room-a", "1", "Juniper Vale's sailboat is red."),
    );
    append(
        &spool,
        2,
        in_room("room-a", "2", "Juniper Vale paints on Tuesdays, she said."),
    );
    append(
        &spool,
        3,
        in_room("room-a", "3", "She paints on Tuesdays, Juniper Vale."),
    );
    append(
        &spool,
        4,
        in_room(
            "room-b",
            "4",
            "I saw Juniper Vale's sailboat, and it is red.",
        ),
    );
    keep(&database, &spool);
    let (magpie, script) = model();
    script.lock().unwrap().insert(
        Kind::Extract,
        VecDeque::from([
            item(&uid("room-a", "1"), "Juniper Vale", "2026-01-02", FACT),
            item(&uid("room-a", "2"), "Juniper Vale", "2026-01-02", TUESDAYS),
            item(&uid("room-a", "3"), "Juniper Vale", "2026-01-03", TUESDAYS),
            item(&uid("room-b", "4"), "Juniper Vale", "2026-01-04", FACT),
        ]),
    );
    let core = Core::start(&database, &magpie);
    extracted(&database).await;

    assert_eq!(line_count(&database, FACT).await, 1);
    assert_eq!(line_count(&database, TUESDAYS).await, 1);
    assert_eq!(confirmed_by(&database, FACT).await, None);
    assert_eq!(confirmed_by(&database, TUESDAYS).await, None);

    answer(&script, Kind::Promote, json!({"confirm": []}));
    answer(&script, Kind::Consolidate, json!({"compiled_truth": FACT}));
    night(&database, &core).await;
    assert_eq!(line_count(&database, FACT).await, 1);
    assert_eq!(line_count(&database, TUESDAYS).await, 1);
    assert_eq!(
        confirmed_by(&database, FACT).await,
        Some(format!("messages:{}", uid("room-b", "4")))
    );
    assert_eq!(confirmed_by(&database, TUESDAYS).await, None);
}

/// `keep` runs from its routine row: a message the collector writes is stored and extracted with no manual run.
#[tokio::test]
async fn keep_runs_from_its_routine_row() {
    let database = support::database("nightly_keep");
    alpha(&database);
    let spool = spool("nightly_keep");
    append(
        &spool,
        1,
        in_room("room-a", "1", "Juniper Vale moves the market."),
    );
    let (magpie, script) = model();
    script.lock().unwrap().insert(
        Kind::Extract,
        VecDeque::from([item(
            &uid("room-a", "1"),
            "Juniper Vale",
            "2026-01-02",
            "The market moves.",
        )]),
    );
    let owner_dsn = database.owner_dsn();
    let _core = Core::launch(
        &database,
        &magpie,
        &[("LINA_STORE_OWNER_DSN", &owner_dsn)],
        &["--spool", spool.to_str().unwrap()],
    );
    let deadline = Instant::now() + Duration::from_secs(60);
    let reached = "SELECT EXISTS (SELECT FROM memory.messages WHERE source = 'messages')";
    while !owner(&database)
        .await
        .query_one(reached, &[])
        .await
        .unwrap()
        .get::<_, bool>(0)
    {
        assert!(Instant::now() < deadline, "keep did not run");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    extracted(&database).await;
    assert_eq!(asked(&magpie, Kind::Extract).len(), 1);
}

/// A shared person page of its own for each name.
async fn page(database: &Database, person: &str) -> String {
    let slug = format!("person:{person}");
    owner(database)
        .await
        .execute(
            "INSERT INTO brain.pages (slug, agent_id, person, type, title, compiled_truth)
             VALUES ($1, '*', $2, 'person', $2, '')",
            &[&slug, &person],
        )
        .await
        .unwrap();
    slug
}

/// An external line with no stored source, as an old line moved from the timeline is.
async fn external_line(database: &Database, slug: &str, text: &str) {
    owner(database)
        .await
        .execute(
            "INSERT INTO brain.lines (agent_id, page_slug, at, grade, text) VALUES ('*', $1, '2026-01-01', 'external', $2)",
            &[&slug, &text],
        )
        .await
        .unwrap();
}

/// Each of promote and consolidate stops at its own 20 calls a night, and the line says which budget stopped it;
/// the next night asks only what is left.
#[tokio::test]
async fn each_refiner_stops_at_its_own_budget_of_calls_and_the_line_says_so() {
    let database = support::database("nightly_calls");
    alpha(&database);
    for number in 1..=21 {
        let slug = page(&database, &format!("Fern Ashby {number:02}")).await;
        agent_line(&database, &slug, &format!("Fern {number} keeps bees.")).await;
        external_line(&database, &slug, &format!("Fern {number} sells honey.")).await;
        external_line(&database, &slug, &format!("Fern {number} sells wax.")).await;
    }
    let (magpie, _script) = model();
    let core = Core::start(&database, &magpie);

    let ended = night(&database, &core).await;
    assert_eq!(asked(&magpie, Kind::Promote).len(), 20);
    assert_eq!(asked(&magpie, Kind::Consolidate).len(), 20);
    assert!(
        ended.starts_with(&format!("{ENDED}promote 20 calls, "))
            && ended.contains(", stopped by its budget of calls; consolidate 20 calls, ")
            && ended.ends_with(", stopped by its budget of calls"),
        "{ended}"
    );

    night(&database, &core).await;
    assert_eq!(asked(&magpie, Kind::Promote).len(), 21);
    assert_eq!(asked(&magpie, Kind::Consolidate).len(), 21);
}

/// Each of promote and consolidate stops before a request would pass its 100,000 input characters of the night.
#[tokio::test]
async fn each_refiner_stops_at_its_own_budget_of_characters() {
    let database = support::database("nightly_characters");
    alpha(&database);
    for number in 1..=3 {
        let slug = page(&database, &format!("Fern Ashby {number}")).await;
        let long = |what: &str| format!("Fern {number} {what} ") + &"and more ".repeat(4_000);
        agent_line(&database, &slug, &long("keeps bees")).await;
        external_line(&database, &slug, &long("sells honey")).await;
        external_line(&database, &slug, &long("sells wax")).await;
    }
    let (magpie, _script) = model();
    let core = Core::start(&database, &magpie);

    let ended = night(&database, &core).await;
    // Promote shows two lines of 36,000 characters a page, consolidate one: each fits its budget twice.
    assert_eq!(asked(&magpie, Kind::Promote).len(), 1);
    assert_eq!(asked(&magpie, Kind::Consolidate).len(), 2);
    assert_eq!(
        ended.matches("stopped by its budget of characters").count(),
        2,
        "{ended}"
    );
}

/// An answer off its shape writes nothing and is asked again the next night; once answered, a night with no new
/// input asks nothing.
#[tokio::test]
async fn an_answer_off_its_shape_writes_nothing_and_is_asked_again_the_next_night() {
    let database = support::database("nightly_off_shape");
    alpha(&database);
    let slug = page(&database, "Fern Ashby").await;
    agent_line(&database, &slug, "Fern keeps bees.").await;
    external_line(&database, &slug, "Fern sells honey.").await;
    external_line(&database, &slug, "Fern sells wax.").await;
    let (magpie, script) = model();
    let core = Core::start(&database, &magpie);

    raw(&script, Kind::Promote, "Line 2 confirms line 1.");
    answer(
        &script,
        Kind::Consolidate,
        json!({"compiled_truth": "Fern keeps bees.", "note": "extra"}),
    );
    night(&database, &core).await;
    assert_eq!(compiled(&database, &slug).await, "");
    let marks: i64 = owner(&database)
        .await
        .query_one(
            "SELECT count(*) FROM memory.refine_marks WHERE refiner IN ('promote', 'consolidate')",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(marks, 0);

    answer(
        &script,
        Kind::Consolidate,
        json!({"compiled_truth": "Fern keeps bees."}),
    );
    night(&database, &core).await;
    let promoted = asked(&magpie, Kind::Promote);
    let consolidated = asked(&magpie, Kind::Consolidate);
    assert_eq!((promoted.len(), consolidated.len()), (2, 2));
    assert_eq!(promoted[0].body, promoted[1].body);
    assert_eq!(consolidated[0].body, consolidated[1].body);
    assert_eq!(compiled(&database, &slug).await, "Fern keeps bees.");

    let requests = magpie.requests().len();
    night(&database, &core).await;
    assert_eq!(magpie.requests().len(), requests);
}

/// A line a newer one replaced and a line that ended are not shown to consolidate: its request holds the lines that
/// still stand, and a page with none of them is not asked at all and loses the compiled truth it had.
#[tokio::test]
async fn consolidate_is_shown_only_the_lines_that_still_stand() {
    let database = support::database("nightly_states");
    alpha(&database);
    let slug = page(&database, "Fern Ashby").await;
    agent_line(&database, &slug, "Fern lives in Lisbon.").await;
    agent_line(&database, &slug, "Fern drinks oat milk.").await;
    agent_line(&database, &slug, "Fern lives in Porto.").await;
    let gone = page(&database, "Gone Ashby").await;
    agent_line(&database, &gone, "Gone keeps goats.").await;
    owner(&database)
        .await
        .batch_execute(
            "UPDATE brain.lines SET state = 'replaced',
                    replaced_by = (SELECT line_id FROM brain.lines WHERE text = 'Fern lives in Porto.')
                WHERE text = 'Fern lives in Lisbon.';
             UPDATE brain.lines SET state = 'ended', ended_at = now(), end_reason = 'gave_up'
                WHERE text IN ('Fern drinks oat milk.', 'Gone keeps goats.');
             UPDATE brain.pages SET compiled_truth = 'Gone keeps goats.' WHERE person = 'Gone Ashby'",
        )
        .await
        .unwrap();
    let (magpie, _script) = model();
    let core = Core::start(&database, &magpie);

    night(&database, &core).await;

    let asked = asked(&magpie, Kind::Consolidate);
    let [request] = &asked[..] else {
        panic!("{} consolidate requests", asked.len());
    };
    let body = request.body.to_string();
    assert!(body.contains("Fern lives in Porto."), "{body}");
    assert!(
        !body.contains("Lisbon") && !body.contains("oat milk"),
        "{body}"
    );
    assert!(!body.contains("goats"), "{body}");
    assert_eq!(compiled(&database, &gone).await, "");
}
