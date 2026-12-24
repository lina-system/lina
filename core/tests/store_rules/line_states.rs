//! The states of a line (migration 0197): a line is replaced, ended or contested without being deleted, the person's
//! own lines change only by the person's word, a text close to a shown line is answered rather than written, and a
//! search shows only current and contested lines. Each change of state leaves its row in memory.line_events.

use tokio_postgres::Client;
use tokio_postgres::error::SqlState;

use crate::*;

type Event = (String, Option<String>, Option<String>, Option<String>);

fn event(k: &str, r: Option<&str>, b: Option<&str>, a: Option<&str>) -> Event {
    (
        k.into(),
        r.map(str::to_owned),
        b.map(str::to_owned),
        a.map(str::to_owned),
    )
}
fn out(k: &str, l: i64) -> (String, i64) {
    (k.into(), l)
}
fn shown(k: &str, s: Option<i64>, p: Option<i64>) -> (String, Option<i64>, Option<i64>) {
    (k.into(), s, p)
}

async fn said(o: &Client, uid: &str) -> i64 {
    let q = "INSERT INTO talk.messages (uid, source, agent_id, scope, role, speaker, content, content_sha256) VALUES ($1, 'agent', 'alpha', 'agent', 'user', 'owner', 'said to alpha', 'x') RETURNING message_id, grade";
    let (id, g): (i64, String) = r2(o, q, &[&uid]).await;
    assert_eq!(g, "owner");
    id
}

#[tokio::test]
async fn shared_agent_lines_need_the_persons_own_words_for_every_source() {
    let (db, owner) = open_owner("agent_line_sources").await;
    let alpha = agent(&db, "alpha").await;
    let beta = agent(&db, "beta").await;
    let page = "SELECT memory.page_of($1, $2)";
    for (subject, own, slug) in [
        ("person:beta", false, "person:beta"),
        ("agent:beta", false, "agent:beta"),
        ("agent:beta", true, "agent:beta@alpha"),
    ] {
        assert_eq!(one::<String>(&alpha, page, &[&subject, &own]).await, slug);
    }
    assert_eq!(
        q1::<String>(
            &beta,
            "SELECT slug FROM memory.pages WHERE type = 'agent'",
            &[]
        )
        .await,
        ["agent:beta"]
    );
    let user = said(&owner, "alpha:user").await;
    let message = "INSERT INTO talk.messages (uid, source, agent_id, scope, role, speaker, content, content_sha256)
        VALUES ($1, 'agent', 'alpha', 'agent', $2, $3, 'a reply', 'x') RETURNING message_id";
    let reply: i64 = one(&owner, message, &[&"alpha:reply", &"assistant", &"agent"]).await;
    let core: i64 = one(&owner, message, &[&"alpha:core", &"user", &"gateway"]).await;
    let add =
        "SELECT memory.add_line('agent:beta', NULL, current_date, 'Beta handles deliveries.', $1)";
    let id: i64 = one(&alpha, add, &[&vec![user]]).await;
    for sources in [vec![], vec![reply], vec![core], vec![user, reply]] {
        assert_eq!(
            err_code(alpha.query_one(add, &[&sources]).await),
            SqlState::INSUFFICIENT_PRIVILEGE
        );
    }
    assert_eq!(
        q1::<i64>(
            &beta,
            "SELECT message_id FROM memory.line_sources WHERE line_id = $1",
            &[&id]
        )
        .await,
        [user]
    );
}

async fn outside(o: &Client, uid: &str) -> i64 {
    let q = "INSERT INTO talk.messages (uid, source, scope, role, content, content_sha256, conversation_id) VALUES ($1, 'messages', 'agents', 'user', 'said outside', 'x', 'messages:discord:room') RETURNING message_id, grade";
    let (id, g): (i64, String) = r2(o, q, &[&uid]).await;
    assert_eq!(g, "external");
    id
}

struct Ctx {
    _db: support::Database,
    o: Client,
    a: Client,
    p: String,
}

impl Ctx {
    async fn open(name: &str) -> Self {
        let (_db, o) = open_owner(name).await;
        let a = agent(&_db, "alpha").await;
        let p = one(&a, "SELECT memory.page_of('person:owner', false)", &[]).await;
        Self { _db, o, a, p }
    }
    async fn rem(&self, t: &str, s: i64, r: Option<i64>, k: Option<i64>) -> (String, i64) {
        let q =
            "SELECT outcome, line_id FROM memory.remember_line($1, current_date, $2, $3, $4, $5)";
        r2(&self.a, q, &[&self.p, &t, &s, &r, &k]).await
    }
    async fn add(&self, t: &str, s: i64) -> Option<i64> {
        one(
            &self.a,
            "SELECT memory.add_line($1, NULL, current_date, $2, ARRAY[$3::bigint])",
            &[&self.p, &t, &s],
        )
        .await
    }
    async fn end(&self, l: i64, r: &str, s: i64) -> bool {
        one(
            &self.a,
            "SELECT memory.end_line($1, $2, ARRAY[$3::bigint])",
            &[&l, &r, &s],
        )
        .await
    }
    async fn contest(&self, l: i64, o: i64, s: i64) {
        run(
            &self.a,
            "SELECT memory.contest_lines($1, $2, ARRAY[$3::bigint])",
            &[&l, &o, &s],
        )
        .await;
    }
    async fn state(&self, l: i64) -> (String, Option<i64>, Option<i64>) {
        r3(
            &self.o,
            "SELECT state, replaced_by, contested_with FROM memory.lines WHERE line_id = $1",
            &[&l],
        )
        .await
    }
    async fn hist(&self, l: i64) -> Vec<Event> {
        let q = "SELECT kind, reason, before, after FROM memory.line_events WHERE line_id = $1 ORDER BY event_id";
        self.o
            .query(q, &[&l])
            .await
            .unwrap()
            .iter()
            .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
            .collect()
    }
}

#[tokio::test]
async fn a_replaced_line_stays_with_its_successor_and_a_second_replace_answers_closed() {
    let c = Ctx::open("line_states_replace").await;
    let first = said(&c.o, "alpha:first").await;
    let later = said(&c.o, "alpha:later").await;
    let last = said(&c.o, "alpha:last").await;
    let (nine, ten) = (
        "the ferry leaves at nine",
        "the ferry now leaves from the north pier at ten",
    );
    let (_, old) = c.rem(nine, first, None, None).await;
    let (kind, new) = c.rem(ten, later, Some(old), None).await;
    check! {
        kind => "added";
        c.state(old).await => shown("replaced", Some(new), None);
        c.state(new).await => shown("current", None, None);
        c.hist(old).await => [event("added", None, None, Some(nine)), event("replaced", None, Some(nine), None)];
        c.hist(new).await => [event("added", None, None, Some(ten))];
        c.rem("the ferry leaves at eleven", last, Some(old), None).await => out("closed", new);
    }
}

#[tokio::test]
async fn only_the_persons_own_message_replaces_or_ends_an_owner_line_or_a_file_line() {
    let c = Ctx::open("line_states_protected").await;
    let stranger = outside(&c.o, "messages:stranger").await;
    let person = said(&c.o, "alpha:person").await;
    let mut protected = Vec::new();
    let sql = "INSERT INTO memory.lines (page_slug, at, grade, in_file, text) VALUES ($1, current_date, $2, $3, $4) RETURNING line_id";
    table! { |(g, f, t)| { protected.push((one::<i64>(&c.o, sql, &[&c.p, &g, &f, &t]).await, t)); };
        ("owner", false, "the boat is called wren"); ("agent", true, "the mooring is at berth four");
    }
    for &(line, text) in &protected {
        let evs = [
            event("refused", Some("owner_line"), Some(text), None),
            event("refused", Some("owner_line"), Some(text), None),
        ];
        check! {
            c.rem("a stranger says it changed", stranger, Some(line), None).await => out("refused", line);
            c.end(line, "moved_away", stranger).await => false;
            c.state(line).await => shown("current", None, None);
            c.hist(line).await => evs;
        }
    }
    let (wren, berth) = (protected[0].0, protected[1].0);
    check! { count_of(&c.o, "SELECT count(*) FROM memory.lines", &[]).await => 2; }
    let (kind, heron) = c
        .rem("the boat is now called heron", person, Some(wren), None)
        .await;
    check! {
        kind => "added";
        c.state(wren).await => shown("replaced", Some(heron), None);
        c.end(berth, "moved_away", person).await => true;
        c.state(berth).await.0 => "ended";
    }
}

#[tokio::test]
async fn replacing_or_ending_a_line_empties_the_compiled_truth_of_its_page_of_rows() {
    let c = Ctx::open("line_states_compiled").await;
    let person = said(&c.o, "alpha:person").await;
    let compiled = async |text: Option<&str>| -> String {
        if let Some(t) = text {
            run(
                &c.o,
                "UPDATE memory.pages SET compiled_truth = $2 WHERE slug = $1",
                &[&c.p, &t],
            )
            .await;
        }
        one(
            &c.o,
            "SELECT compiled_truth FROM memory.pages WHERE slug = $1",
            &[&c.p],
        )
        .await
    };
    let (_, lisbon) = c.rem("the office is in lisbon", person, None, None).await;
    seq! { compiled(Some("The office is in Lisbon.")).await; c.rem("the office moved to porto", person, Some(lisbon), None).await; }
    check! { compiled(None).await => ""; }
    let (_, bees) = c.rem("the garden has two hives", person, None, None).await;
    let mark = "INSERT INTO memory.refine_marks (refiner, subject, mark) VALUES ('consolidate', $1, 'read')";
    seq! { compiled(Some("The garden has two hives.")).await; run(&c.o, mark, &[&c.p]).await; }
    check! {
        c.end(bees, "sold", person).await => true;
        compiled(None).await => "";
        count_of(&c.o, "SELECT count(*) FROM memory.refine_marks WHERE refiner = 'consolidate'", &[]).await => 0;
    }
}

#[tokio::test]
async fn the_persons_message_replaces_a_line_of_their_marked_file_from_the_shared_page_only() {
    let c = Ctx::open("line_states_marked_file").await;
    let person = said(&c.o, "alpha:person").await;
    let own: String = one(&c.a, "SELECT memory.page_of('person:owner', true)", &[]).await;
    let harbour: i64 = one(&c.o, "WITH file AS (INSERT INTO memory.pages (slug, page_id, path, type, title, compiled_truth, content_sha256, marked_person)
                 VALUES ('people/keeper', 7, 'people/keeper.md', 'person', 'Keeper', '', 'x', 'owner') RETURNING slug)
        INSERT INTO memory.lines (page_slug, at, grade, in_file, text) SELECT slug, current_date, 'owner', true, 'the boat lies in the north harbour' FROM file RETURNING line_id", &[]).await;
    let txt = "the boat lies in the south harbour";
    let (kind, south) = c.rem(txt, person, Some(harbour), None).await;
    let q_rem =
        "SELECT outcome, line_id FROM memory.remember_line($1, current_date, $2, $3, $4, NULL)";
    check! {
        r2::<String, i64>(&c.a, q_rem, &[&own, &txt, &person, &Some(harbour)]).await => out("missing", harbour);
        kind => "added";
        c.state(harbour).await => shown("replaced", Some(south), None);
        one::<String>(&c.o, "SELECT page_slug FROM memory.lines WHERE line_id = $1", &[&south]).await => c.p;
    }
}

#[tokio::test]
async fn an_ended_line_keeps_its_time_and_reason_and_cannot_be_ended_again() {
    let c = Ctx::open("line_states_end").await;
    let person = said(&c.o, "alpha:person").await;
    let text = "the gym membership runs until june";
    let (_, line) = c.rem(text, person, None, None).await;
    let q = "SELECT state, ended_at IS NOT NULL, end_reason FROM memory.lines WHERE line_id = $1";
    check! {
        c.end(line, "cancelled", person).await => true;
        r3::<String, bool, String>(&c.o, q, &[&line]).await => ("ended".to_owned(), true, "cancelled".to_owned());
        c.hist(line).await => [event("added", None, None, Some(text)), event("ended", Some("cancelled"), Some(text), None)];
    }
    assert_refused(
        &c.a,
        &format!("SELECT memory.end_line({line}, 'cancelled', ARRAY[{person}::bigint])"),
        SqlState::INSUFFICIENT_PRIVILEGE,
    )
    .await;
}

#[tokio::test]
async fn contested_lines_point_at_each_other_until_one_is_replaced_or_deleted() {
    let c = Ctx::open("line_states_contest").await;
    let person = said(&c.o, "alpha:person").await;
    let gone = outside(&c.o, "messages:gone").await;
    let (tuesday, friday) = (
        "the dentist appointment is on tuesday",
        "the checkup was booked for friday morning",
    );
    let a = c.add(tuesday, person).await.unwrap();
    let b = c.add(friday, person).await.unwrap();
    c.contest(a, b, person).await;
    check! {
        c.state(a).await => shown("contested", None, Some(b));
        c.state(b).await => shown("contested", None, Some(a));
        c.hist(a).await.pop().unwrap() => event("contested", None, Some(tuesday), None);
        c.hist(b).await.pop().unwrap() => event("contested", None, Some(friday), None);
    }
    let (_, next) = c
        .rem("the dentist moved it to thursday", person, Some(a), None)
        .await;
    check! { c.state(a).await => shown("replaced", Some(next), None); c.state(b).await => shown("current", None, None); }
    let d = c.add("someone heard it was cancelled", gone).await.unwrap();
    seq! {
        c.contest(b, d, person).await;
        run(&c.o, "DELETE FROM talk.messages WHERE message_id = $1", &[&gone]).await;
        assert_eq!(c.state(b).await, shown("current", None, None));
        c.contest(b, next, person).await;
        run(&c.o, "DELETE FROM memory.pages WHERE slug = $1", &[&c.p]).await;
        assert_eq!(count_of(&c.o, "SELECT count(*) FROM memory.lines", &[]).await, 0);
    }
}

#[tokio::test]
async fn a_similar_text_is_answered_through_remember_and_written_through_add_line() {
    let c = Ctx::open("line_states_similar").await;
    let (first, second, third) = (
        said(&c.o, "alpha:first").await,
        said(&c.o, "alpha:second").await,
        said(&c.o, "alpha:third").await,
    );
    let (base, near) = (
        "the ferry to the island leaves at nine",
        "the ferry to the island leaves at nine daily",
    );
    let (_, line) = c.rem(base, first, None, None).await;
    table! { |s| { assert_eq!(c.rem(near, s, None, None).await, out("similar", line)); }; second; first; }
    let (kind, kept) = c.rem(near, second, None, Some(line)).await;
    check! {
        c.hist(line).await.len() => 1;
        kind == "added" && kept != line => true;
        c.add("the ferry to the island leaves at nine weekly", third).await.is_some() => true;
        c.rem("no ferry runs this winter", third, Some(line), None).await.0 => "added";
        // Said before the message that replaced the line, so it does not bring the line back; a later one does.
        c.add(base, second).await => None;
    }
    let fourth = said(&c.o, "alpha:fourth").await;
    check! {
        c.add(base, fourth).await.unwrap() != line => true;
    }
}

#[tokio::test]
async fn two_alike_texts_of_one_message_are_two_lines() {
    let c = Ctx::open("line_states_alike").await;
    let person = said(&c.o, "alpha:person").await;
    let daughter = c
        .add("the person's daughter starts school in march", person)
        .await;
    let son = c
        .add("the person's son starts school in march", person)
        .await;
    check! { daughter.is_some() && son.is_some() && daughter != son => true; }
}

#[tokio::test]
async fn a_search_finds_the_new_line_and_not_the_replaced_or_ended_one_on_either_leg() {
    let c = Ctx::open("line_states_search").await;
    let person = said(&c.o, "alpha:person").await;
    let (_, old) = c
        .rem("the kayak is stored in the boathouse", person, None, None)
        .await;
    let (_, new) = c
        .rem(
            "the kayak is kept in the garage now",
            person,
            Some(old),
            None,
        )
        .await;
    let (_, broken) = c
        .rem("the kayak paddle is broken", person, None, None)
        .await;
    assert!(c.end(broken, "repaired", person).await);
    let put = format!(
        "SELECT memory.put_vector('line', $1, 'm', {VECTOR}, md5((SELECT text FROM memory.lines WHERE line_id = $1)))"
    );
    table! { |l| { run(&c.a, &put, &[&l]).await; }; old; new; broken; }
    table! { |(t, v)| { assert_eq!(query_strs(&c.a, &format!("SELECT ref FROM memory.search(ARRAY['{t}']::text[], {v}, 'm', 50) WHERE kind = 'line'")).await, [format!("line:{new}")], "{t}"); };
        ("kayak", "NULL"); ("nothing", VECTOR);
    }
}

#[tokio::test]
async fn ended_replaced_and_forgotten_lines_nearer_at_2048_do_not_hide_a_current_or_contested_line()
{
    let c = Ctx::open("line_states_search_2048").await;
    let person = said(&c.o, "alpha:person").await;
    let gone = said(&c.o, "alpha:gone").await;
    let ins = "INSERT INTO memory.lines (page_slug, at, grade, text, state, ended_at, end_reason) SELECT $1, current_date, 'agent', 'the canoe was at mooring ' || n, 'ended', now(), 'moved' FROM generate_series(1, 50) AS n";
    run(&c.o, ins, &[&c.p]).await;
    let (_, old) = c.rem("the canoe is in the shed", person, None, None).await;
    let (_, live) = c
        .rem("the canoe is on the trailer", person, Some(old), None)
        .await;
    let forgotten = c
        .add("the boathouse key hangs by the door", gone)
        .await
        .unwrap();
    let tuesday = c.add("the regatta is on tuesday", person).await.unwrap();
    let friday = c
        .add("the race was booked for friday morning", person)
        .await
        .unwrap();
    c.contest(tuesday, friday, person).await;
    // Cosine distance `d` from the query (axis 1), the rest along an axis of the line's own. Every hidden line is
    // nearer than every shown one, and there are more of them than the leg's limit of 50.
    let at = |d: f64| {
        format!(
            "(SELECT array_agg(CASE WHEN n = 1 THEN {} WHEN n = l.line_id % 2000 + 2 THEN {} ELSE 0 END::real ORDER BY n)::vector FROM generate_series(1, 2048) AS n)",
            1.0 - d,
            (1.0 - (1.0 - d).powi(2)).sqrt()
        )
    };
    exec(&c.a, &format!(
        "SELECT memory.put_vector('line', l.line_id, 'm', CASE l.line_id WHEN {live} THEN {} WHEN {tuesday} THEN {} WHEN {friday} THEN {} ELSE {} END, md5(l.text)) FROM memory.lines AS l",
        at(0.01), at(0.02), at(0.03), at(0.001)
    )).await;
    exec(
        &c.o,
        &format!("UPDATE talk.messages SET forgotten_at = now() WHERE message_id = {gone}"),
    )
    .await;
    check! {
        c.state(old).await.0 => "replaced";
        count_of(&c.o, "SELECT count(*) FROM memory.embeddings_2048 WHERE kind = 'line'", &[]).await => 55;
        count_of(&c.o, &format!("SELECT count(*) FROM memory.embeddings_2048 WHERE item_id = {forgotten}"), &[]).await => 1;
    }
    let query = "(SELECT array_agg((n = 1)::int::real ORDER BY n)::vector FROM generate_series(1, 2048) AS n)";
    let search = format!(
        "SELECT ref FROM memory.search(ARRAY['nothing'], {query}, 'm', 50) WHERE kind = 'line'"
    );
    let leg = format!(
        "EXPLAIN SELECT item_id FROM memory.embeddings_2048 ORDER BY embedding <=> {query}::halfvec(2048) LIMIT 50"
    );
    for (setting, indexed) in [
        ("SET enable_seqscan = off; SET enable_indexscan = on", true),
        ("SET enable_seqscan = on; SET enable_indexscan = off", false),
    ] {
        exec(&c.a, setting).await;
        exec(&c.o, setting).await;
        let plan = query_strs(&c.o, &leg).await.join("\n");
        assert_eq!(plan.contains("embeddings_2048_hnsw"), indexed, "{plan}");
        assert_eq!(
            query_strs(&c.a, &search).await,
            [
                format!("line:{live}"),
                format!("line:{tuesday}"),
                format!("line:{friday}")
            ],
            "{setting}"
        );
    }
}

#[tokio::test]
async fn fifty_ended_lines_nearer_in_meaning_do_not_hide_a_current_line() {
    let c = Ctx::open("line_states_search_nearest").await;
    let person = said(&c.o, "alpha:person").await;
    let ins = "INSERT INTO memory.lines (page_slug, at, grade, text, state, ended_at, end_reason) SELECT $1, current_date, 'agent', 'the canoe was at mooring ' || n, 'ended', now(), 'moved' FROM generate_series(1, 50) AS n";
    run(&c.o, ins, &[&c.p]).await;
    let (_, live) = c
        .rem("the canoe is on the trailer", person, None, None)
        .await;
    let further = "('[1,1' || repeat(',0', 1022) || ']')::vector";
    seq! {
        exec(&c.a, &format!("SELECT memory.put_vector('line', l.line_id, 'm', CASE WHEN l.line_id = {live} THEN {further} ELSE {VECTOR} END, md5(l.text)) FROM memory.lines AS l")).await;
        assert_eq!(query_strs(&c.a, &format!("SELECT ref FROM memory.search(ARRAY['nothing'], {VECTOR}, 'm', 50)")).await, [format!("line:{live}")]);
    }
}

#[tokio::test]
async fn the_table_refuses_a_state_without_its_fields_and_fields_without_their_state() {
    let c = Ctx::open("line_states_checks").await;
    let other: i64 = one(&c.o, "INSERT INTO memory.lines (who, at, grade, text) VALUES ('mina', current_date, 'agent', 'x') RETURNING line_id", &[]).await;
    table! { |(cols, vals)| { assert_refused(&c.o, &format!("INSERT INTO memory.lines (who, at, grade, text, {cols}) VALUES ('mina', current_date, 'agent', 'y', {vals})"), SqlState::CHECK_VIOLATION).await; };
        ("state", "'gone'".into()); ("state, replaced_by", format!("'current', {other}")); ("state, ended_at", "'ended', now()".into());
        ("state, end_reason", "'ended', 'moved'".into()); ("state, ended_at, end_reason", "'ended', now(), 'Moved Away'".into());
        ("state, ended_at, end_reason", "'current', now(), 'moved'".into()); ("state", "'contested'".into()); ("state, contested_with", format!("'current', {other}"));
    }
}

#[tokio::test]
async fn an_agent_cannot_call_the_rules_behind_write_line() {
    let c = Ctx::open("line_states_grants").await;
    refused! { &c.a, SqlState::INSUFFICIENT_PRIVILEGE =>
        "SELECT memory.person_said('{}')"; "SELECT memory.similar_line('x', NULL, 'x', NULL)"; "SELECT memory.check_sources('{}')";
    }
}
