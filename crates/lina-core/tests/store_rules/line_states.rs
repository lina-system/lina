//! The states of a line (migration 0197): a line is replaced, ended or contested without being deleted, the person's
//! own lines change only by the person's word, a text close to a shown line is answered rather than written, and a
//! search shows only current and contested lines. Each change of state leaves its row in brain.line_events.

use tokio_postgres::Client;
use tokio_postgres::error::SqlState;

use crate::{agent, connect, support};

const VECTOR: &str = "('[1' || repeat(',0', 1023) || ']')::vector";

/// (kind, reason, before, after) of one row of brain.line_events.
type Event = (String, Option<String>, Option<String>, Option<String>);

fn event(kind: &str, reason: Option<&str>, before: Option<&str>, after: Option<&str>) -> Event {
    (
        kind.to_owned(),
        reason.map(str::to_owned),
        before.map(str::to_owned),
        after.map(str::to_owned),
    )
}

/// The person's own message to alpha, graded owner.
async fn said(owner: &Client, uid: &str) -> i64 {
    let row = owner
        .query_one(
            "INSERT INTO memory.messages (uid, source, agent_id, scope, role, speaker, content, content_sha256)
             VALUES ($1, 'agent', 'alpha', 'agent', 'user', 'owner', 'said to alpha', 'x')
             RETURNING message_id, grade",
            &[&uid],
        )
        .await
        .unwrap();
    assert_eq!(row.get::<_, String>(1), "owner");
    row.get(0)
}

/// A message from outside, graded external, that every agent reads.
async fn outside(owner: &Client, uid: &str) -> i64 {
    let row = owner
        .query_one(
            "INSERT INTO memory.messages (uid, source, scope, role, content, content_sha256, conversation_id)
             VALUES ($1, 'messages', 'agents', 'user', 'said outside', 'x', 'messages:discord:room')
             RETURNING message_id, grade",
            &[&uid],
        )
        .await
        .unwrap();
    assert_eq!(row.get::<_, String>(1), "external");
    row.get(0)
}

async fn page(alpha: &Client) -> String {
    alpha
        .query_one("SELECT brain.person_page('owner', false)", &[])
        .await
        .unwrap()
        .get(0)
}

async fn remember(
    alpha: &Client,
    page: &str,
    text: &str,
    source: i64,
    replaces: Option<i64>,
    keeps: Option<i64>,
) -> (String, i64) {
    let row = alpha
        .query_one(
            "SELECT outcome, line_id FROM brain.remember_line($1, current_date, $2, $3, $4, $5)",
            &[&page, &text, &source, &replaces, &keeps],
        )
        .await
        .unwrap();
    (row.get(0), row.get(1))
}

fn outcome(kind: &str, line: i64) -> (String, i64) {
    (kind.to_owned(), line)
}

async fn add(alpha: &Client, page: &str, text: &str, source: i64) -> Option<i64> {
    alpha
        .query_one(
            "SELECT brain.add_line($1, NULL, current_date, $2, ARRAY[$3::bigint])",
            &[&page, &text, &source],
        )
        .await
        .unwrap()
        .get(0)
}

async fn end(alpha: &Client, line: i64, reason: &str, source: i64) -> bool {
    alpha
        .query_one(
            "SELECT brain.end_line($1, $2, ARRAY[$3::bigint])",
            &[&line, &reason, &source],
        )
        .await
        .unwrap()
        .get(0)
}

async fn contest(alpha: &Client, line: i64, other: i64, source: i64) {
    alpha
        .execute(
            "SELECT brain.contest_lines($1, $2, ARRAY[$3::bigint])",
            &[&line, &other, &source],
        )
        .await
        .unwrap();
}

/// A line's state, its successor and its partner.
async fn state(owner: &Client, line: i64) -> (String, Option<i64>, Option<i64>) {
    let row = owner
        .query_one(
            "SELECT state, replaced_by, contested_with FROM brain.lines WHERE line_id = $1",
            &[&line],
        )
        .await
        .unwrap();
    (row.get(0), row.get(1), row.get(2))
}

fn shown(
    kind: &str,
    successor: Option<i64>,
    partner: Option<i64>,
) -> (String, Option<i64>, Option<i64>) {
    (kind.to_owned(), successor, partner)
}

async fn history(owner: &Client, line: i64) -> Vec<Event> {
    owner
        .query(
            "SELECT kind, reason, before, after FROM brain.line_events WHERE line_id = $1 ORDER BY event_id",
            &[&line],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| (row.get(0), row.get(1), row.get(2), row.get(3)))
        .collect()
}

async fn refused(client: &Client, sql: &str) -> SqlState {
    client
        .batch_execute(sql)
        .await
        .unwrap_err()
        .code()
        .unwrap()
        .clone()
}

#[tokio::test]
async fn a_replaced_line_stays_with_its_successor_and_a_second_replace_answers_closed() {
    let database = support::database("line_states_replace");
    let owner = connect(&database.owner_dsn()).await;
    let first = said(&owner, "alpha:first").await;
    let later = said(&owner, "alpha:later").await;
    let last = said(&owner, "alpha:last").await;
    let alpha = agent(&database, "alpha").await;
    let page = page(&alpha).await;
    let nine = "the ferry leaves at nine";
    let ten = "the ferry now leaves from the north pier at ten";

    let (_, old) = remember(&alpha, &page, nine, first, None, None).await;
    let (kind, new) = remember(&alpha, &page, ten, later, Some(old), None).await;

    assert_eq!(kind, "added");
    assert_eq!(state(&owner, old).await, shown("replaced", Some(new), None));
    assert_eq!(state(&owner, new).await, shown("current", None, None));
    assert_eq!(
        history(&owner, old).await,
        [
            event("added", None, None, Some(nine)),
            event("replaced", None, Some(nine), None),
        ]
    );
    assert_eq!(
        history(&owner, new).await,
        [event("added", None, None, Some(ten))]
    );

    assert_eq!(
        remember(
            &alpha,
            &page,
            "the ferry leaves at eleven",
            last,
            Some(old),
            None
        )
        .await,
        outcome("closed", new)
    );
}

#[tokio::test]
async fn only_the_persons_own_message_replaces_or_ends_an_owner_line_or_a_file_line() {
    let database = support::database("line_states_protected");
    let owner = connect(&database.owner_dsn()).await;
    let stranger = outside(&owner, "messages:stranger").await;
    let person = said(&owner, "alpha:person").await;
    let alpha = agent(&database, "alpha").await;
    let page = page(&alpha).await;
    let mut protected = Vec::new();
    for (grade, in_file, text) in [
        ("owner", false, "the boat is called wren"),
        ("agent", true, "the mooring is at berth four"),
    ] {
        let line: i64 = owner
            .query_one(
                "INSERT INTO brain.lines (page_slug, at, grade, in_file, text)
                 VALUES ($1, current_date, $2, $3, $4) RETURNING line_id",
                &[&page, &grade, &in_file, &text],
            )
            .await
            .unwrap()
            .get(0);
        protected.push((line, text));
    }

    for &(line, text) in &protected {
        let other = "a stranger says it changed";
        assert_eq!(
            remember(&alpha, &page, other, stranger, Some(line), None).await,
            outcome("refused", line)
        );
        assert!(!end(&alpha, line, "moved_away", stranger).await);
        assert_eq!(state(&owner, line).await, shown("current", None, None));
        assert_eq!(
            history(&owner, line).await,
            [
                event("refused", Some("owner_line"), Some(text), None),
                event("refused", Some("owner_line"), Some(text), None),
            ]
        );
    }
    let lines: i64 = owner
        .query_one("SELECT count(*) FROM brain.lines", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(lines, 2);

    let (wren, berth) = (protected[0].0, protected[1].0);
    let (kind, heron) = remember(
        &alpha,
        &page,
        "the boat is now called heron",
        person,
        Some(wren),
        None,
    )
    .await;
    assert_eq!(kind, "added");
    assert_eq!(
        state(&owner, wren).await,
        shown("replaced", Some(heron), None)
    );
    assert!(end(&alpha, berth, "moved_away", person).await);
    assert_eq!(state(&owner, berth).await.0, "ended");
}

/// The compiled truth may still say what a closed line said, so it goes with the line and consolidation writes it again.
#[tokio::test]
async fn replacing_or_ending_a_line_empties_the_compiled_truth_of_its_page_of_rows() {
    let database = support::database("line_states_compiled");
    let owner = connect(&database.owner_dsn()).await;
    let person = said(&owner, "alpha:person").await;
    let alpha = agent(&database, "alpha").await;
    let page = page(&alpha).await;
    let compiled = async |text: Option<&str>| -> String {
        if let Some(text) = text {
            owner
                .execute(
                    "UPDATE brain.pages SET compiled_truth = $2 WHERE slug = $1",
                    &[&page, &text],
                )
                .await
                .unwrap();
        }
        owner
            .query_one(
                "SELECT compiled_truth FROM brain.pages WHERE slug = $1",
                &[&page],
            )
            .await
            .unwrap()
            .get(0)
    };
    let (_, lisbon) = remember(&alpha, &page, "the office is in lisbon", person, None, None).await;
    compiled(Some("The office is in Lisbon.")).await;

    remember(
        &alpha,
        &page,
        "the office moved to porto",
        person,
        Some(lisbon),
        None,
    )
    .await;
    assert_eq!(compiled(None).await, "");

    let (_, bees) = remember(
        &alpha,
        &page,
        "the garden has two hives",
        person,
        None,
        None,
    )
    .await;
    compiled(Some("The garden has two hives.")).await;
    owner
        .execute(
            "INSERT INTO memory.refine_marks (refiner, subject, mark) VALUES ('consolidate', $1, 'read')",
            &[&page],
        )
        .await
        .unwrap();
    assert!(end(&alpha, bees, "sold", person).await);
    assert_eq!(compiled(None).await, "");
    // With its mark left, consolidation would skip a page whose standing lines it had read before.
    let marks: i64 = owner
        .query_one(
            "SELECT count(*) FROM memory.refine_marks WHERE refiner = 'consolidate'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(marks, 0);
}

/// A card shows a marked file's lines beside the shared page's, so the person corrects one in the same words.
#[tokio::test]
async fn the_persons_message_replaces_a_line_of_their_marked_file_from_the_shared_page_only() {
    let database = support::database("line_states_marked_file");
    let owner = connect(&database.owner_dsn()).await;
    let person = said(&owner, "alpha:person").await;
    let alpha = agent(&database, "alpha").await;
    let shared = page(&alpha).await;
    let own: String = alpha
        .query_one("SELECT brain.person_page('owner', true)", &[])
        .await
        .unwrap()
        .get(0);
    let harbour: i64 = owner
        .query_one(
            "WITH root AS (INSERT INTO brain.roots (path, mapping) VALUES ('wiki', '{}') RETURNING root_id),
             file AS (
                INSERT INTO brain.pages (slug, page_id, root_id, path, type, title, compiled_truth, content_sha256,
                                         marked_person)
                SELECT 'people/keeper', 7, root_id, 'people/keeper.md', 'person', 'Keeper', '', 'x', 'owner' FROM root
                RETURNING slug)
             INSERT INTO brain.lines (page_slug, at, grade, in_file, text)
             SELECT slug, current_date, 'owner', true, 'the boat lies in the north harbour' FROM file
             RETURNING line_id",
            &[],
        )
        .await
        .unwrap()
        .get(0);

    assert_eq!(
        remember(
            &alpha,
            &own,
            "the boat lies in the south harbour",
            person,
            Some(harbour),
            None
        )
        .await,
        outcome("missing", harbour)
    );
    let (kind, south) = remember(
        &alpha,
        &shared,
        "the boat lies in the south harbour",
        person,
        Some(harbour),
        None,
    )
    .await;
    assert_eq!(kind, "added");
    assert_eq!(
        state(&owner, harbour).await,
        shown("replaced", Some(south), None)
    );
    let on: String = owner
        .query_one(
            "SELECT page_slug FROM brain.lines WHERE line_id = $1",
            &[&south],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(on, shared);
}

#[tokio::test]
async fn an_ended_line_keeps_its_time_and_reason_and_cannot_be_ended_again() {
    let database = support::database("line_states_end");
    let owner = connect(&database.owner_dsn()).await;
    let person = said(&owner, "alpha:person").await;
    let alpha = agent(&database, "alpha").await;
    let page = page(&alpha).await;
    let text = "the gym membership runs until june";
    let (_, line) = remember(&alpha, &page, text, person, None, None).await;

    assert!(end(&alpha, line, "cancelled", person).await);

    let row = owner
        .query_one(
            "SELECT state, ended_at IS NOT NULL, end_reason FROM brain.lines WHERE line_id = $1",
            &[&line],
        )
        .await
        .unwrap();
    assert_eq!(
        (row.get(0), row.get(1), row.get(2)),
        ("ended".to_owned(), true, "cancelled".to_owned())
    );
    assert_eq!(
        history(&owner, line).await,
        [
            event("added", None, None, Some(text)),
            event("ended", Some("cancelled"), Some(text), None),
        ]
    );
    let again = format!("SELECT brain.end_line({line}, 'cancelled', ARRAY[{person}::bigint])");
    assert_eq!(
        refused(&alpha, &again).await,
        SqlState::INSUFFICIENT_PRIVILEGE
    );
}

#[tokio::test]
async fn contested_lines_point_at_each_other_until_one_is_replaced_or_deleted() {
    let database = support::database("line_states_contest");
    let owner = connect(&database.owner_dsn()).await;
    let person = said(&owner, "alpha:person").await;
    let gone = outside(&owner, "messages:gone").await;
    let alpha = agent(&database, "alpha").await;
    let page = page(&alpha).await;
    let tuesday = "the dentist appointment is on tuesday";
    let friday = "the checkup was booked for friday morning";
    let a = add(&alpha, &page, tuesday, person).await.unwrap();
    let b = add(&alpha, &page, friday, person).await.unwrap();

    contest(&alpha, a, b, person).await;

    assert_eq!(state(&owner, a).await, shown("contested", None, Some(b)));
    assert_eq!(state(&owner, b).await, shown("contested", None, Some(a)));
    assert_eq!(
        history(&owner, a).await.pop().unwrap(),
        event("contested", None, Some(tuesday), None)
    );
    assert_eq!(
        history(&owner, b).await.pop().unwrap(),
        event("contested", None, Some(friday), None)
    );

    let (_, c) = remember(
        &alpha,
        &page,
        "the dentist moved it to thursday",
        person,
        Some(a),
        None,
    )
    .await;
    assert_eq!(state(&owner, a).await, shown("replaced", Some(c), None));
    assert_eq!(state(&owner, b).await, shown("current", None, None));

    // A partner whose source is deleted goes, and leaves the other current.
    let d = add(&alpha, &page, "someone heard it was cancelled", gone)
        .await
        .unwrap();
    contest(&alpha, b, d, person).await;
    owner
        .execute(
            "DELETE FROM memory.messages WHERE message_id = $1",
            &[&gone],
        )
        .await
        .unwrap();
    assert_eq!(state(&owner, b).await, shown("current", None, None));

    // Both lines of a pair go in one statement when their page goes.
    contest(&alpha, b, c, person).await;
    owner
        .execute("DELETE FROM brain.pages WHERE slug = $1", &[&page])
        .await
        .unwrap();
    let lines: i64 = owner
        .query_one("SELECT count(*) FROM brain.lines", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(lines, 0);
}

#[tokio::test]
async fn a_similar_text_is_answered_through_remember_and_written_through_add_line() {
    let database = support::database("line_states_similar");
    let owner = connect(&database.owner_dsn()).await;
    let first = said(&owner, "alpha:first").await;
    let second = said(&owner, "alpha:second").await;
    let third = said(&owner, "alpha:third").await;
    let alpha = agent(&database, "alpha").await;
    let page = page(&alpha).await;
    let base = "the ferry to the island leaves at nine";
    // Seven of its eight terms are in base.
    let near = "the ferry to the island leaves at nine daily";

    let (_, line) = remember(&alpha, &page, base, first, None, None).await;
    // From another message, and from the very message the line was drawn from.
    for source in [second, first] {
        assert_eq!(
            remember(&alpha, &page, near, source, None, None).await,
            outcome("similar", line)
        );
    }
    assert_eq!(history(&owner, line).await.len(), 1);
    let (kind, kept) = remember(&alpha, &page, near, second, None, Some(line)).await;
    assert_eq!(kind, "added");
    assert_ne!(kept, line);

    let weekly = add(
        &alpha,
        &page,
        "the ferry to the island leaves at nine weekly",
        third,
    )
    .await;
    assert!(weekly.is_some());

    // Once replaced, the line no longer holds its text against a new one.
    let (kind, _) = remember(
        &alpha,
        &page,
        "no ferry runs this winter",
        third,
        Some(line),
        None,
    )
    .await;
    assert_eq!(kind, "added");
    let again = add(&alpha, &page, base, second).await.unwrap();
    assert_ne!(again, line);
}

#[tokio::test]
async fn two_alike_texts_of_one_message_are_two_lines() {
    let database = support::database("line_states_alike");
    let owner = connect(&database.owner_dsn()).await;
    let person = said(&owner, "alpha:person").await;
    let alpha = agent(&database, "alpha").await;
    let page = page(&alpha).await;

    // Every term of the second is in the first ("son" in "person's"), yet they are two facts.
    let daughter = add(
        &alpha,
        &page,
        "the person's daughter starts school in march",
        person,
    )
    .await;
    let son = add(
        &alpha,
        &page,
        "the person's son starts school in march",
        person,
    )
    .await;

    assert!(daughter.is_some());
    assert!(son.is_some());
    assert_ne!(daughter, son);
}

#[tokio::test]
async fn a_search_finds_the_new_line_and_not_the_replaced_or_ended_one_on_either_leg() {
    let database = support::database("line_states_search");
    let owner = connect(&database.owner_dsn()).await;
    let person = said(&owner, "alpha:person").await;
    let alpha = agent(&database, "alpha").await;
    let page = page(&alpha).await;
    let (_, old) = remember(
        &alpha,
        &page,
        "the kayak is stored in the boathouse",
        person,
        None,
        None,
    )
    .await;
    let (_, new) = remember(
        &alpha,
        &page,
        "the kayak is kept in the garage now",
        person,
        Some(old),
        None,
    )
    .await;
    let (_, broken) = remember(
        &alpha,
        &page,
        "the kayak paddle is broken",
        person,
        None,
        None,
    )
    .await;
    assert!(end(&alpha, broken, "repaired", person).await);
    for line in [old, new, broken] {
        alpha
            .execute(
                &format!(
                    "SELECT vec.put('line', $1, 'm', {VECTOR},
                         md5((SELECT text FROM brain.lines WHERE line_id = $1)))"
                ),
                &[&line],
            )
            .await
            .unwrap();
    }

    for (terms, vector) in [("kayak", "NULL"), ("nothing", VECTOR)] {
        let refs: Vec<String> = alpha
            .query(
                &format!(
                    "SELECT ref FROM memory.search(ARRAY[$1]::text[], {vector}, 'm', 50) WHERE kind = 'line'"
                ),
                &[&terms],
            )
            .await
            .unwrap()
            .iter()
            .map(|row| row.get(0))
            .collect();
        assert_eq!(refs, [format!("line:{new}")], "{terms}");
    }
}

/// A closed line keeps its vector. Fifty of them nearer to the query than a current line must not use up the vector
/// leg's fifty places.
#[tokio::test]
async fn fifty_ended_lines_nearer_in_meaning_do_not_hide_a_current_line() {
    let database = support::database("line_states_search_nearest");
    let owner = connect(&database.owner_dsn()).await;
    let person = said(&owner, "alpha:person").await;
    let alpha = agent(&database, "alpha").await;
    let page = page(&alpha).await;
    owner
        .execute(
            "INSERT INTO brain.lines (page_slug, at, grade, text, state, ended_at, end_reason)
             SELECT $1, current_date, 'agent', 'the canoe was at mooring ' || n, 'ended', now(), 'moved'
             FROM generate_series(1, 50) AS n",
            &[&page],
        )
        .await
        .unwrap();
    let (_, live) = remember(
        &alpha,
        &page,
        "the canoe is on the trailer",
        person,
        None,
        None,
    )
    .await;
    let further = "('[1,1' || repeat(',0', 1022) || ']')::vector";
    alpha
        .batch_execute(&format!(
            "SELECT vec.put('line', l.line_id, 'm',
                        CASE WHEN l.line_id = {live} THEN {further} ELSE {VECTOR} END, md5(l.text))
             FROM brain.lines AS l"
        ))
        .await
        .unwrap();

    let refs: Vec<String> = alpha
        .query(
            &format!("SELECT ref FROM memory.search(ARRAY['nothing'], {VECTOR}, 'm', 50)"),
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| row.get(0))
        .collect();
    assert_eq!(refs, [format!("line:{live}")]);
}

#[tokio::test]
async fn the_table_refuses_a_state_without_its_fields_and_fields_without_their_state() {
    let database = support::database("line_states_checks");
    let owner = connect(&database.owner_dsn()).await;
    let other: i64 = owner
        .query_one(
            "INSERT INTO brain.lines (who, at, grade, text) VALUES ('mina', current_date, 'agent', 'x')
             RETURNING line_id",
            &[],
        )
        .await
        .unwrap()
        .get(0);

    for (columns, values) in [
        ("state", "'gone'".to_owned()),
        ("state, replaced_by", format!("'current', {other}")),
        ("state, ended_at", "'ended', now()".to_owned()),
        ("state, end_reason", "'ended', 'moved'".to_owned()),
        (
            "state, ended_at, end_reason",
            "'ended', now(), 'Moved Away'".to_owned(),
        ),
        (
            "state, ended_at, end_reason",
            "'current', now(), 'moved'".to_owned(),
        ),
        ("state", "'contested'".to_owned()),
        ("state, contested_with", format!("'current', {other}")),
    ] {
        let sql = format!(
            "INSERT INTO brain.lines (who, at, grade, text, {columns})
             VALUES ('mina', current_date, 'agent', 'y', {values})"
        );
        assert_eq!(
            refused(&owner, &sql).await,
            SqlState::CHECK_VIOLATION,
            "{sql}"
        );
    }
}

#[tokio::test]
async fn an_agent_cannot_call_the_rules_behind_write_line() {
    let database = support::database("line_states_grants");
    let alpha = agent(&database, "alpha").await;

    for statement in [
        "SELECT brain.person_said('{}')",
        "SELECT brain.similar_line('x', NULL, 'x', NULL)",
        "SELECT brain.check_sources('{}')",
    ] {
        assert_eq!(
            refused(&alpha, statement).await,
            SqlState::INSUFFICIENT_PRIVILEGE,
            "{statement}"
        );
    }
}
