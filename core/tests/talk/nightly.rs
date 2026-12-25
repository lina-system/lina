#[path = "nightly/channel_confirmation.rs"]
mod channel_confirmation;

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use lina_core::memory::forget::{self, ForgetError, Outcome, Scope, TargetRef};
use sha2::{Digest, Sha256};

use super::external::{append, extracted, item, keep, message, person_page, spool};
use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum K {
    Ext,
    Per,
    Pro,
    Con,
    Turn,
}

fn kind(r: &Request) -> K {
    let body = r.body.to_string();
    [
        ("You read one message from an outside source", K::Ext),
        ("explicit atomic facts", K::Per),
        ("An unconfirmed line enters the knowledge base", K::Pro),
        ("Write the page's compiled truth", K::Con),
    ]
    .into_iter()
    .find_map(|(p, k)| body.contains(p).then_some(k))
    .unwrap_or(K::Turn)
}

type Script = Arc<Mutex<HashMap<K, VecDeque<Reply>>>>;

fn model() -> (Magpie, Script) {
    let script: Script = Arc::default();
    let q = Arc::clone(&script);
    let m = Magpie::answering(move |req| {
        let k = kind(req);
        q.lock()
            .unwrap()
            .get_mut(&k)
            .and_then(VecDeque::pop_front)
            .unwrap_or_else(|| {
                says(match k {
                    K::Pro => r#"{"confirm":[]}"#,
                    K::Per => r#"{"conclusions":[]}"#,
                    K::Con => r#"{"compiled_truth":"Nothing new."}"#,
                    K::Ext | K::Turn => "Noted.",
                })
            })
    });
    (m, script)
}

fn push(s: &Script, k: K, text: &str) {
    s.lock()
        .unwrap()
        .entry(k)
        .or_default()
        .push_back(says(text));
}

fn pj(s: &Script, k: K, v: Value) {
    push(s, k, &v.to_string());
}

fn asked(m: &Magpie, k: K) -> Vec<Request> {
    m.requests().into_iter().filter(|r| kind(r) == k).collect()
}

const ENDED: &str = "lina-core: the nightly batch ended: ";
const PAGE: &str = "person:owner";
const ROWS: &str = "Juniper Vale rows on Sundays.";
const BAKERY: &str = "The bakery on Elm Street closes in May.";

async fn night(db: &Database, core: &Core) -> String {
    let before = core
        .stderr()
        .iter()
        .filter(|l| l.starts_with(ENDED))
        .count();
    db_batch(
        db,
        "UPDATE public.routines SET state = 'on', next_due = now() WHERE job = 'nightly'",
    )
    .await;
    let dl = Instant::now() + WAIT;
    loop {
        let ended: Vec<_> = core
            .stderr()
            .into_iter()
            .filter(|l| l.starts_with(ENDED))
            .collect();
        if ended.len() > before {
            // Off again, so the batch runs only when a test asks for it: the clock must not start one between steps.
            db_batch(
                db,
                "UPDATE public.routines SET state = 'off' WHERE job = 'nightly'",
            )
            .await;
            return ended[before].clone();
        }
        assert!(Instant::now() < dl, "nightly did not end");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn compiled(db: &Database, slug: &str) -> String {
    let q = "SELECT compiled_truth FROM memory.pages WHERE slug = $1";
    q1(db, q, &[&slug]).await
}

async fn add_line(db: &Database, slug: &str, grade: &str, text: &str) {
    let sql = "INSERT INTO memory.lines (agent_id, page_slug, at, grade, text) VALUES ('*', $1, '2026-01-01', $2, $3)";
    db_exec(db, sql, &[&slug, &grade, &text]).await;
}

async fn line_count(db: &Database, text: &str) -> i64 {
    let q = "SELECT count(*) FROM memory.lines WHERE text = $1";
    q1(db, q, &[&text]).await
}

async fn confirmed_by(db: &Database, text: &str) -> Option<String> {
    let q = "SELECT m.uid FROM memory.lines AS l LEFT JOIN talk.messages AS m ON m.message_id = l.confirmed_by WHERE l.text = $1";
    q1(db, q, &[&text]).await
}

fn uid(room: &str, nid: &str) -> String {
    base16ct::lower::encode_string(&Sha256::digest(json!(["discord", room, nid]).to_string()))
}

fn in_room(room: &str, nid: &str, text: &str) -> Value {
    message(json!({"room_id": room, "native_id": nid, "uid": uid(room, nid), "text": text}))
}

async fn page(db: &Database, person: &str) -> String {
    let slug = format!("person:{person}");
    let sql = "INSERT INTO memory.pages (slug, agent_id, person, type, title, compiled_truth) VALUES ($1, '*', $2, 'person', $2, '')";
    db_exec(db, sql, &[&slug, &person]).await;
    slug
}

async fn seed_juniper(
    db_name: &str,
    msgs: &[(&str, &str, &str)],
    items: Vec<Reply>,
) -> (Database, PathBuf, Magpie, Script, Core) {
    let db = alpha_db(db_name);
    person_page(&db, "Juniper Vale").await;
    let sp = spool(db_name);
    for (i, (room, nid, text)) in msgs.iter().enumerate() {
        append(&sp, (i + 1) as u32, in_room(room, nid, text));
    }
    keep(&db, &sp);
    let (m, script) = model();
    script.lock().unwrap().insert(K::Ext, VecDeque::from(items));
    let core = Core::start(&db, &m);
    (db, sp, m, script, core)
}

#[tokio::test]
async fn nightly_confirmation_by_person_and_sources() {
    let jitem = |room, nid, date, what| item(&uid(room, nid), "Juniper Vale", date, what);
    // 1. Person confirms external line on next night; quiet night asks nothing.
    {
        let msgs = [(
            "room-a",
            "1",
            "Heads up from Juniper Vale: the Elm Street bakery shuts its doors in May.",
        )];
        let (db, _, m, s, core) = seed_juniper(
            "nightly_person",
            &msgs,
            vec![jitem("room-a", "1", "2026-01-02", BAKERY)],
        )
        .await;
        add_line(&db, PAGE, "agent", ROWS).await;
        extracted(&db).await;
        pj(&s, K::Con, json!({"compiled_truth": ROWS}));
        night(&db, &core).await;
        let shown = asked(&m, K::Con);
        assert!(
            asked(&m, K::Pro).is_empty()
                && shown.len() == 1
                && !shown[0].body.to_string().contains("bakery")
                && compiled(&db, PAGE).await == ROWS
        );
        say(
            &core,
            "Juniper Vale told me the Elm Street bakery closes in May.",
        )
        .await;
        let q = "SELECT uid FROM talk.messages WHERE agent_id = 'alpha' AND speaker = 'owner'";
        let said: String = db_one(&db, q).await;
        pj(&s, K::Pro, json!({"confirm": [{"line": 1, "by": [2]}]}));
        let both = format!("{ROWS} {BAKERY}");
        pj(&s, K::Con, json!({"compiled_truth": both}));
        night(&db, &core).await;
        assert_eq!(confirmed_by(&db, BAKERY).await, Some(said));
        has! { &asked(&m, K::Con)[1].body.to_string(); BAKERY };
        assert_eq!(compiled(&db, PAGE).await, both);
        let n = m.requests().len();
        let quiet = night(&db, &core).await;
        assert!(
            m.requests().len() == n
                && quiet
                    == format!(
                        "{ENDED}promote 0 calls, 0 characters; consolidate 0 calls, 0 characters"
                    )
        );
    }
    // 2. Edited person message removes fact so it does not confirm.
    {
        let msgs = [(
            "room-a",
            "1",
            "Heads up from Juniper Vale: the Elm Street bakery shuts its doors in May.",
        )];
        let (db, _, m, s, core) = seed_juniper(
            "nightly_edited",
            &msgs,
            vec![jitem("room-a", "1", "2026-01-02", BAKERY)],
        )
        .await;
        extracted(&db).await;
        say(
            &core,
            "Juniper Vale told me the Elm Street bakery closes in May.",
        )
        .await;
        let sql = "INSERT INTO talk.messages (uid, source, agent_id, scope, role, speaker, content, content_sha256, conversation_id, turn_id, ts)
             SELECT m.uid || '#' || left(md5($1), 16), m.source, m.agent_id, m.scope, m.role, m.speaker, $1,
                 encode(sha256(convert_to($1, 'UTF8')), 'hex'), m.conversation_id, m.turn_id, m.ts
             FROM talk.messages AS m WHERE m.agent_id = 'alpha' AND m.speaker = 'owner'";
        assert_eq!(
            db_exec(&db, sql, &[&"Never mind what I said a moment ago."]).await,
            1
        );
        pj(&s, K::Pro, json!({"confirm": [{"line": 1, "by": [2]}]}));
        night(&db, &core).await;
        assert!(
            confirmed_by(&db, BAKERY).await.is_none()
                && asked(&m, K::Pro)
                    .iter()
                    .all(|r| !r.body.to_string().contains("closes in May"))
        );
    }
    // 3. Same-room or copied message does not confirm; independent room-b message does.
    {
        const RED: &str = "Juniper Vale's sailboat is red.";
        let first = "Juniper Vale wrote that her sailboat has been painted a bright red this week.";
        let msgs = [
            ("room-a", "1", first),
            (
                "room-a",
                "2",
                "Same room again: the paint on the boat of Juniper is red now.",
            ),
            ("room-b", "3", first),
        ];
        let items = rs! {
            jitem("room-a", "1", "2026-01-02", RED),
            jitem("room-a", "2", "2026-01-02", "Juniper Vale's boat now has red paint."),
            jitem("room-b", "3", "2026-01-02", "Juniper Vale painted her sailboat red."),
        };
        let (db, sp, _m, s, core) = seed_juniper("nightly_second_source", &msgs, items).await;
        add_line(&db, PAGE, "agent", ROWS).await;
        extracted(&db).await;
        pj(&s, K::Pro, json!({"confirm": [{"line": 1, "by": [2, 3]}]}));
        pj(&s, K::Con, json!({"compiled_truth": ROWS}));
        night(&db, &core).await;
        assert!(
            db_cnt(&db, "memory.lines WHERE confirmed_by IS NOT NULL").await == 0
                && compiled(&db, PAGE).await == ROWS
        );
        append(
            &sp,
            4,
            in_room(
                "room-b",
                "4",
                "Saw the boat at the marina today, freshly red, Juniper's.",
            ),
        );
        keep(&db, &sp);
        let msg4 = json!({"who": "Juniper Vale", "when": "2026-01-03", "what": "Juniper Vale's boat at the marina is red.", "source_id": format!("msg:messages:{}", uid("room-b", "4"))});
        pj(&s, K::Ext, msg4);
        pj(&s, K::Pro, json!({"confirm": [{"line": 1, "by": [4]}]}));
        let both = format!("{ROWS} {RED}");
        pj(&s, K::Con, json!({"compiled_truth": both}));
        night(&db, &core).await;
        assert!(
            confirmed_by(&db, RED).await == Some(format!("messages:{}", uid("room-b", "4")))
                && compiled(&db, PAGE).await == both
        );
    }
    // 4. Same words from two rooms deduplicate to one line and confirm from room-b; same room stays unconfirmed.
    {
        const FACT: &str = "Juniper Vale's sailboat is red.";
        const TUES: &str = "Juniper Vale paints on Tuesdays.";
        let msgs = [
            ("room-a", "1", "Juniper Vale's sailboat is red."),
            ("room-a", "2", "Juniper Vale paints on Tuesdays, she said."),
            ("room-a", "3", "She paints on Tuesdays, Juniper Vale."),
            (
                "room-b",
                "4",
                "I saw Juniper Vale's sailboat, and it is red.",
            ),
        ];
        let items = rs! { jitem("room-a", "1", "2026-01-02", FACT), jitem("room-a", "2", "2026-01-02", TUES), jitem("room-a", "3", "2026-01-03", TUES), jitem("room-b", "4", "2026-01-04", FACT) };
        let (db, _, _m, s, core) = seed_juniper("nightly_repeated", &msgs, items).await;
        extracted(&db).await;
        assert!(
            (line_count(&db, FACT).await, line_count(&db, TUES).await) == (1, 1)
                && confirmed_by(&db, FACT).await.is_none()
                && confirmed_by(&db, TUES).await.is_none()
        );
        pj(&s, K::Pro, json!({"confirm": []}));
        pj(&s, K::Con, json!({"compiled_truth": FACT}));
        night(&db, &core).await;
        assert!(
            (line_count(&db, FACT).await, line_count(&db, TUES).await) == (1, 1)
                && confirmed_by(&db, FACT).await
                    == Some(format!("messages:{}", uid("room-b", "4")))
                && confirmed_by(&db, TUES).await.is_none()
        );
    }
}

#[tokio::test]
async fn nightly_routine_keep_and_budgets() {
    // 1. keep runs from its routine row.
    {
        let (db, sp) = (database("nightly_keep"), spool("nightly_keep"));
        alpha(&db);
        append(
            &sp,
            1,
            in_room("room-a", "1", "Juniper Vale moves the market."),
        );
        let (m, s) = model();
        let ex = item(
            &uid("room-a", "1"),
            "Juniper Vale",
            "2026-01-02",
            "The market moves.",
        );
        s.lock().unwrap().insert(K::Ext, VecDeque::from([ex]));
        let dsn = db.owner_dsn();
        let _core = Core::launch(
            &db,
            &m,
            &[("LINA_STORE_OWNER_DSN", &dsn)],
            &["--spool", sp.to_str().unwrap()],
        );
        let q = "SELECT EXISTS (SELECT FROM talk.messages WHERE source = 'messages')";
        until("keep ran", || async {
            db_one::<bool>(&db, q).await.then_some(())
        })
        .await;
        extracted(&db).await;
        assert_eq!(asked(&m, K::Ext).len(), 1);
    }
    // 2. Call budget (20 calls) and character budget (100k chars).
    for (db_name, count, repeat_len, by_calls) in [
        ("nightly_calls", 21_usize, 0_usize, true),
        ("nightly_characters", 3, 4_000, false),
    ] {
        let db = alpha_db(db_name);
        for n in 1..=count {
            let slug = page(&db, &format!("Fern Ashby {n:02}")).await;
            let pad = if repeat_len > 0 {
                " ".to_owned() + &"and more ".repeat(repeat_len)
            } else {
                String::new()
            };
            add_line(&db, &slug, "agent", &format!("Fern {n} keeps bees.{pad}")).await;
            add_line(
                &db,
                &slug,
                "external",
                &format!("Fern {n} sells honey.{pad}"),
            )
            .await;
            add_line(&db, &slug, "external", &format!("Fern {n} sells wax.{pad}")).await;
        }
        let (m, _) = model();
        let core = Core::start(&db, &m);
        let ended = night(&db, &core).await;
        if by_calls {
            assert_eq!((asked(&m, K::Pro).len(), asked(&m, K::Con).len()), (20, 20));
            assert!(
                ended.starts_with(&format!("{ENDED}promote 20 calls, "))
                    && ended.contains(", stopped by its budget of calls; consolidate 20 calls, ")
                    && ended.ends_with(", stopped by its budget of calls"),
                "{ended}"
            );
            night(&db, &core).await;
            assert_eq!((asked(&m, K::Pro).len(), asked(&m, K::Con).len()), (21, 21));
        } else {
            assert!(
                (asked(&m, K::Pro).len(), asked(&m, K::Con).len()) == (1, 2)
                    && ended.matches("stopped by its budget of characters").count() == 2
            );
        }
    }
}

#[tokio::test]
async fn pages_that_change_every_day_leave_the_budget_to_later_pages_and_agents() {
    let db = alpha_db("nightly_rotation");
    db.lina_core(&[
        "agent",
        "set",
        "beta",
        "--model",
        "test-model",
        "--display-name",
        "Beta",
        "--specialty",
        "Keeps the garden.",
        "--persona",
        "Beta answers briefly.",
    ]);
    let mut slugs = Vec::new();
    for n in 1..=21 {
        let slug = page(&db, &format!("Fern Ashby {n:02}")).await;
        add_line(&db, &slug, "agent", &format!("Fern {n} keeps bees.")).await;
        add_line(&db, &slug, "external", &format!("Fern {n} sells honey.")).await;
        add_line(&db, &slug, "external", &format!("Fern {n} sells wax.")).await;
        slugs.push(slug);
    }
    let (m, _) = model();
    let core = Core::start(&db, &m);
    let last = |k, text: &str| {
        let found = asked(&m, k).into_iter();
        found.filter(|r| r.body.to_string().contains(text)).count()
    };
    night(&db, &core).await;
    assert_eq!(
        (
            last(K::Pro, "Fern 21 sells honey."),
            last(K::Con, "Fern 21 keeps bees.")
        ),
        (0, 0)
    );
    for day in 2..=3 {
        for slug in &slugs[..20] {
            add_line(&db, slug, "agent", &format!("Fern swam on day {day}.")).await;
            add_line(&db, slug, "external", &format!("Fern sang on day {day}.")).await;
        }
        let before = (asked(&m, K::Pro).len(), asked(&m, K::Con).len());
        night(&db, &core).await;
        let after = (asked(&m, K::Pro).len(), asked(&m, K::Con).len());
        assert_eq!((after.0 - before.0, after.1 - before.1), (20, 20));
    }
    // Promote asks for each agent, consolidate once for the shared page.
    assert_eq!(
        (
            last(K::Pro, "Fern 21 sells honey."),
            last(K::Con, "Fern 21 keeps bees.")
        ),
        (2, 1)
    );
}

#[tokio::test]
async fn a_page_larger_than_a_nights_budget_does_not_hold_up_the_pages_after_it() {
    let db = alpha_db("nightly_oversized");
    let large = page(&db, "Fern Ashby 01").await;
    let pad = "and more ".repeat(6_000);
    for part in ["bees", "goats"] {
        add_line(&db, &large, "agent", &format!("Fern keeps {part} {pad}")).await;
    }
    let small = page(&db, "Fern Ashby 02").await;
    add_line(&db, &small, "agent", "Fern paints boats.").await;
    let (m, s) = model();
    pj(&s, K::Con, json!({"compiled_truth": "Fern paints boats."}));
    let core = Core::start(&db, &m);
    night(&db, &core).await;
    assert_eq!(asked(&m, K::Con).len(), 1);
    assert_eq!(compiled(&db, &small).await, "Fern paints boats.");
    let skipped = format!("refiner skips {large}:");
    assert!(core.stderr().iter().any(|line| line.contains(&skipped)));
}

#[tokio::test]
async fn nightly_validation_and_standing_lines() {
    // 1. Off-shape answers write nothing and retry next night; clean night asks nothing.
    {
        let db = alpha_db("nightly_off_shape");
        let slug = page(&db, "Fern Ashby").await;
        add_line(&db, &slug, "agent", "Fern keeps bees.").await;
        add_line(&db, &slug, "external", "Fern sells honey.").await;
        add_line(&db, &slug, "external", "Fern sells wax.").await;
        let (m, s) = model();
        let core = Core::start(&db, &m);
        push(&s, K::Pro, "Line 2 confirms line 1.");
        pj(
            &s,
            K::Con,
            json!({"compiled_truth": "Fern keeps bees.", "note": "extra"}),
        );
        night(&db, &core).await;
        let qm = "memory.refine_marks WHERE refiner IN ('promote', 'consolidate')";
        assert!(compiled(&db, &slug).await.is_empty() && db_cnt(&db, qm).await == 0);
        pj(&s, K::Con, json!({"compiled_truth": "Fern keeps bees."}));
        night(&db, &core).await;
        let (p, c) = (asked(&m, K::Pro), asked(&m, K::Con));
        assert!(
            (p.len(), c.len()) == (2, 2)
                && (&p[0].body, &c[0].body) == (&p[1].body, &c[1].body)
                && compiled(&db, &slug).await == "Fern keeps bees."
        );
        let n = m.requests().len();
        night(&db, &core).await;
        assert_eq!(m.requests().len(), n);
    }
    // 2. Consolidate only sees standing lines and clears compiled truth when none stand.
    {
        let db = alpha_db("nightly_states");
        let slug = page(&db, "Fern Ashby").await;
        add_line(&db, &slug, "agent", "Fern lives in Lisbon.").await;
        add_line(&db, &slug, "agent", "Fern drinks oat milk.").await;
        add_line(&db, &slug, "agent", "Fern lives in Porto.").await;
        let gone = page(&db, "Gone Ashby").await;
        add_line(&db, &gone, "agent", "Gone keeps goats.").await;
        let sql = "UPDATE memory.lines SET state = 'replaced',
                replaced_by = (SELECT line_id FROM memory.lines WHERE text = 'Fern lives in Porto.')
             WHERE text = 'Fern lives in Lisbon.';
             UPDATE memory.lines SET state = 'ended', ended_at = now(), end_reason = 'gave_up'
             WHERE text IN ('Fern drinks oat milk.', 'Gone keeps goats.');
             UPDATE memory.pages SET compiled_truth = 'Gone keeps goats.' WHERE person = 'Gone Ashby'";
        db_batch(&db, sql).await;
        let (m, _s) = model();
        let core = Core::start(&db, &m);
        night(&db, &core).await;
        let asked = asked(&m, K::Con);
        let [request] = &asked[..] else {
            panic!("{asked:?}")
        };
        let body = request.body.to_string();
        has! { &body; "Fern lives in Porto." };
        lacks! { &body; "Fern lives in Lisbon.", "Fern drinks oat milk." };
        assert_eq!(compiled(&db, &gone).await, "");
    }
}

/// A second night that is about to confirm `RED` by the message that confirmed `BAKERY`, and a running turn that orders a forget.
struct SecondNight {
    db: Database,
    _m: Magpie,
    core: Core,
    own: Client,
    store: Store,
    turn: uuid::Uuid,
    refs: Vec<TargetRef>,
}

const RED: &str = "Juniper Vale's sailboat is red.";

impl SecondNight {
    /// `refs` picks the targets from the `BAKERY` line and the message. `held_at` is the event on `memory.lines` that stops.
    async fn new(
        db_name: &str,
        refs: impl FnOnce(i64, String) -> Vec<TargetRef>,
        held_at: &str,
    ) -> Self {
        let msgs = [(
            "room-a",
            "1",
            "Heads up from Juniper Vale: the Elm Street bakery shuts its doors in May.",
        )];
        let items = rs! { item(&uid("room-a", "1"), "Juniper Vale", "2026-01-02", BAKERY) };
        let (db, sp, m, s, core) = seed_juniper(db_name, &msgs, items).await;
        extracted(&db).await;
        say(
            &core,
            "Juniper Vale told me the Elm Street bakery closes in May and that her sailboat is red.",
        )
        .await;
        let q = "SELECT uid FROM talk.messages WHERE agent_id = 'alpha' AND speaker = 'owner'";
        let said: String = db_one(&db, q).await;

        // The first night confirms one line by the message, and the second is about to confirm another on the same page.
        pj(&s, K::Pro, json!({"confirm": [{"line": 1, "by": [2]}]}));
        night(&db, &core).await;
        assert_eq!(confirmed_by(&db, BAKERY).await, Some(said.clone()));
        push(
            &s,
            K::Ext,
            &json!({"who": "Juniper Vale", "when": "2026-01-03", "what": RED, "source_id": format!("msg:messages:{}", uid("room-b", "2"))})
                .to_string(),
        );
        append(
            &sp,
            2,
            in_room(
                "room-b",
                "2",
                "Saw the boat at the marina, freshly painted.",
            ),
        );
        keep(&db, &sp);
        // The turn wakes a pass. It extracts the line now, so the promotion is what meets the forget on the page.
        say(&core, "Thank you.").await;
        extracted(&db).await;
        assert_eq!(line_count(&db, RED).await, 1);
        pj(&s, K::Pro, json!({"confirm": [{"line": 2, "by": [3]}]}));

        let q = "SELECT line_id FROM memory.lines WHERE text = $1";
        let refs = refs(q1(&db, q, &[&BAKERY]).await, said);
        let targets: Vec<_> = refs.iter().map(TargetRef::display).collect();
        let (turn, order) = (
            uuid::Uuid::new_v4(),
            format!("Delete {} from memory.", targets.join(" and ")),
        );
        db_exec(
            &db,
            "WITH t AS (
                 INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
                 SELECT $1, agent_id, conversation_id, 'running', model, reasoning_effort
                 FROM talk.turns WHERE agent_id = 'alpha' ORDER BY seq LIMIT 1
                 RETURNING conversation_id
             )
             INSERT INTO talk.messages (uid, source, agent_id, conversation_id, role, speaker, grade, content, content_sha256, ts, turn_id)
             SELECT 'alpha:forget-order', 'agent', 'alpha', conversation_id::text, 'user', 'owner', 'owner', $2, 'x', now(), $1 FROM t",
            &[&turn, &order],
        )
        .await;
        let own = owner(&db).await;
        own.batch_execute(&format!(
            "CREATE FUNCTION memory.hold() RETURNS trigger LANGUAGE plpgsql AS $$
                 BEGIN PERFORM pg_advisory_xact_lock(1924); RETURN NEW; END $$;
             CREATE TRIGGER d_hold {held_at} EXECUTE FUNCTION memory.hold();
             SELECT pg_advisory_lock(1924);"
        ))
        .await
        .unwrap();
        let store = store(&db).await;
        Self {
            db,
            _m: m,
            core,
            own,
            store,
            turn,
            refs,
        }
    }

    async fn forget(&self) -> Result<Outcome, ForgetError> {
        let alpha = AgentId::new("alpha");
        forget::run(
            &self.store,
            None,
            &alpha,
            self.turn,
            &self.refs,
            Scope::Item,
        )
        .await
    }

    /// Runs `first` until it stops at the hold, then `second` until it waits for `first`, then lets both end.
    async fn meet<A, B>(
        &self,
        first: impl Future<Output = A>,
        second: impl Future<Output = B>,
    ) -> (A, B) {
        let second = async {
            held(&self.own).await;
            let waits = until("the second to wait for the first", || async {
                let q = "SELECT EXISTS (SELECT FROM pg_stat_activity AS second, unnest(pg_blocking_pids(second.pid)) AS first (pid)
                    WHERE pg_backend_pid() = ANY (pg_blocking_pids(first.pid))
                      AND second.query NOT LIKE '%/* dispatch */%' AND second.query NOT LIKE '%/* activity */%')";
                let waiting: bool = self.own.query_one(q, &[]).await.unwrap().get(0);
                waiting.then_some(())
            });
            tokio::pin!(second);
            tokio::select! {
                _ = &mut second => panic!("the second did not wait for the first"),
                () = waits => {}
            }
            self.own
                .batch_execute("SELECT pg_advisory_unlock(1924)")
                .await
                .unwrap();
            second.await
        };
        let ended = tokio::join!(first, second);
        // PostgreSQL may cancel either side of a deadlock. The promotion only logs it.
        lacks! { &self.core.stderr().join("\n"); "the promote refiner stopped" };
        ended
    }

    async fn confirmations(&self, text: &str) -> Vec<String> {
        let q = "SELECT e.kind FROM memory.line_events AS e JOIN memory.lines AS l USING (line_id)
            WHERE l.text = $1 AND e.kind IN ('confirmed', 'unconfirmed') ORDER BY e.kind";
        qrows(&self.db, q, &[&text])
            .await
            .iter()
            .map(|r| r.get(0))
            .collect()
    }
}

#[tokio::test]
async fn a_forget_during_promotion_withdraws_what_the_message_confirms() {
    // Named to stop the promotion after it locked the page and before it checks the message.
    let held_at = "BEFORE UPDATE OF confirmed_by ON memory.lines FOR EACH ROW WHEN (NEW.confirmed_by IS NOT NULL)";
    let refs = |_, said| vec![TargetRef::Message(said)];
    let n = SecondNight::new("nightly_forget_race", refs, held_at).await;
    let (_, forgotten) = n.meet(night(&n.db, &n.core), n.forget()).await;
    forgotten.unwrap();
    for text in [BAKERY, RED] {
        assert_eq!(
            n.confirmations(text).await,
            ["confirmed", "unconfirmed"],
            "{text}"
        );
        assert_eq!(confirmed_by(&n.db, text).await, None);
    }
}

#[tokio::test]
async fn a_forget_of_a_line_and_its_message_during_promotion_leaves_nothing_confirmed() {
    // Stops the forget after it locked the page for the line and before it forgets the message.
    let held_at = "AFTER DELETE ON memory.lines FOR EACH ROW";
    let refs = |line, said| vec![TargetRef::Line(line), TargetRef::Message(said)];
    let n = SecondNight::new("nightly_forget_batch", refs, held_at).await;
    let (forgotten, _) = n.meet(n.forget(), night(&n.db, &n.core)).await;
    let targets: Vec<_> = n.refs.iter().map(TargetRef::display).collect();
    assert_eq!(forgotten.unwrap().forgotten, targets);
    assert_eq!(line_count(&n.db, BAKERY).await, 0);
    assert!(n.confirmations(RED).await.is_empty());
    assert_eq!(confirmed_by(&n.db, RED).await, None);
}
