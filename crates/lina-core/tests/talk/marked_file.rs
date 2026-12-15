//! The nightly batch follows the person card (#132). While a page file is marked as the person's own, that file is the
//! card's compiled part, so the batch clears the person's shared page's compiled truth and writes none until the mark
//! is gone, and a line the write tool replaced reaches no request of the batch.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use super::*;

const ENDED: &str = "lina-core: the nightly batch ended: ";
const ASKS_COMPILED: &str = "Write the page's compiled truth";
const SHARED: &str = "person:owner";
const FILE: &str = "people/rowan-vale";
const FILE_TEXT: &str = "Rowan Vale keeps bees on the roof.";
const ADDED: &str = "Rowan swims at dawn.";
const OLD: &str = "Rowan lives in Lisbon.";
const NEW: &str = "Rowan moved to Porto in December.";
const FERN: &str = "person:Fern Ashby";
const FERN_OLD: &str = "Fern lives in Lisbon.";
const FERN_NEW: &str = "Fern lives in Porto.";
const WRITTEN: &str = "Lives in Porto now, by the harbour.";
const ONLY_WRITTEN: &str = "harbour";

type Turns = Arc<Mutex<VecDeque<Reply>>>;

/// The scripted model: a turn takes the next scripted reply, each refiner of the batch gets an answer of its shape.
fn model() -> (Magpie, Turns) {
    let turns: Turns = Arc::default();
    let queue = Arc::clone(&turns);
    let m = Magpie::answering(move |req| {
        let body = req.body.to_string();
        let refined = [
            ("explicit atomic facts", r#"{"conclusions":[]}"#.to_owned()),
            (
                "An unconfirmed line enters the knowledge base",
                r#"{"confirm":[]}"#.to_owned(),
            ),
            (
                ASKS_COMPILED,
                json!({"compiled_truth": WRITTEN}).to_string(),
            ),
        ]
        .into_iter()
        .find_map(|(p, a)| body.contains(p).then_some(a));
        match refined {
            Some(answer) => says(&answer),
            None => queue
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| says("Noted.")),
        }
    });
    (m, turns)
}

/// Runs the nightly batch once and turns it off again, so the clock starts none between steps.
async fn night(db: &Database, core: &Core) {
    let ended = || {
        core.stderr()
            .iter()
            .filter(|l| l.starts_with(ENDED))
            .count()
    };
    let before = ended();
    db_batch(
        db,
        "UPDATE public.routines SET state = 'on', next_due = now() WHERE job = 'nightly'",
    )
    .await;
    until("the nightly batch ended", || async {
        (ended() > before).then_some(())
    })
    .await;
    db_batch(
        db,
        "UPDATE public.routines SET state = 'off' WHERE job = 'nightly'",
    )
    .await;
}

async fn page(db: &Database, slug: &str, path: Option<&str>, person: &str, text: &str) {
    let (person, marked) = if path.is_some() {
        (None, Some(person))
    } else {
        (Some(person), None)
    };
    let sql = "INSERT INTO memory.pages (slug, agent_id, path, type, title, compiled_truth, content_sha256, person, marked_person, compiled_at)
        VALUES ($1, '*', $2, 'person', $1, $3, $2, $4, $5, '2026-11-20 12:00+00')";
    db_exec(db, sql, &[&slug, &path, &text, &person, &marked]).await;
}

async fn line(db: &Database, slug: &str, text: &str) -> i64 {
    let sql = "INSERT INTO memory.lines (agent_id, page_slug, at, grade, text) VALUES ('*', $1, '2026-11-20', 'agent', $2) RETURNING line_id";
    q1(db, sql, &[&slug, &text]).await
}

async fn compiled(db: &Database, slug: &str) -> String {
    q1(
        db,
        "SELECT compiled_truth FROM memory.pages WHERE slug = $1",
        &[&slug],
    )
    .await
}

async fn set_marked(db: &Database, person: Option<&str>) {
    let sql = "UPDATE memory.pages SET marked_person = $2 WHERE slug = $1";
    db_exec(db, sql, &[&FILE, &person]).await;
}

/// A store whose person has a marked page file and an empty shared page, and Fern's page with a line replaced and one
/// standing. With `replace`, the write tool replaces a line of the shared page with `NEW`. Without, the shared page
/// gets `NEW` as a plain line.
async fn marked(name: &str, replace: bool) -> (Database, Magpie, Turns, Core) {
    let db = database(name);
    for a in ["alpha", "beta"] {
        db.lina_core(&["agent", "set", a, "--model", "test-model"]);
    }
    page(&db, FILE, Some("people/rowan-vale.md"), "owner", FILE_TEXT).await;
    page(&db, SHARED, None, "owner", "").await;
    page(&db, FERN, None, "Fern Ashby", "").await;
    let fern_old = line(&db, FERN, FERN_OLD).await;
    let fern_new = line(
        &db,
        FERN,
        &format!("{FERN_NEW} Rent 82000 won. password=\"orchidDemo\""),
    )
    .await;
    db_exec(
        &db,
        "UPDATE memory.lines SET state = 'replaced', replaced_by = $2 WHERE line_id = $1",
        &[&fern_old, &fern_new],
    )
    .await;
    let (m, turns) = model();
    let core = Core::start(&db, &m);
    if !replace {
        line(&db, SHARED, NEW).await;
        return (db, m, turns, core);
    }
    let old = line(&db, SHARED, OLD).await;
    turns.lock().unwrap().extend(rs! {
        rcall!("call_replace", remember {"text": NEW, "replaces": format!("line:{old}")}),
        says("Noted."),
    });
    say(&core, "I moved from Lisbon to Porto in December.").await;
    let state: String = q1(
        &db,
        "SELECT state FROM memory.lines WHERE line_id = $1",
        &[&old],
    )
    .await;
    assert_eq!(state, "replaced");
    (db, m, turns, core)
}

/// Runs one night and returns the bodies of the batch's requests that ask for a compiled truth, after checking that
/// no request of the night holds a replaced line.
async fn asked_tonight(db: &Database, core: &Core, m: &Magpie) -> Vec<String> {
    let from = m.requests().len();
    night(db, core).await;
    let sent: Vec<String> = m.requests()[from..]
        .iter()
        .map(|r| r.body.to_string())
        .collect();
    for body in &sent {
        lacks! { body; OLD, FERN_OLD };
    }
    sent.into_iter()
        .filter(|b| b.contains(ASKS_COMPILED))
        .collect()
}

/// Asks alpha to open the shared page and search the word only the batch's compiled truth holds, and returns the
/// opened text and whether the search hit the shared page. Each `round` gives its calls ids of their own, since a
/// result is looked up by its call id in the whole conversation.
async fn open_and_search(core: &Core, m: &Magpie, turns: &Turns, round: &str) -> (String, bool) {
    let (open_id, search_id) = (format!("call_open_{round}"), format!("call_search_{round}"));
    turns.lock().unwrap().extend(rs! {
        rcalls! {
            &open_id => open {"ref": format!("page:{SHARED}")};
            &search_id => search {"query": ONLY_WRITTEN};
        },
        says("Done."),
    });
    say(core, "What do you know of me?").await;
    let sent = m.requests();
    let with = sent
        .iter()
        .rfind(|r| results(&r.body).iter().any(|(c, _)| *c == open_id))
        .expect("the request with the tool results");
    let opened = vs(&result_of(&with.body, &open_id), "text").to_owned();
    let found = result_of(&with.body, &search_id)["hits"]
        .as_array()
        .unwrap()
        .iter()
        .any(|h| h["ref"] == format!("page:{SHARED}"));
    (opened, found)
}

async fn shared_events(db: &Database) -> Vec<(String, String)> {
    let sql = "SELECT before, after FROM memory.line_events WHERE page_slug = $1 AND line_id IS NULL ORDER BY event_id";
    q2(db, sql, &[&SHARED]).await
}

async fn shared_vectors(db: &Database) -> i64 {
    db_cnt(
        db,
        "memory.embeddings WHERE kind = 'page' AND item_id = (SELECT page_id FROM memory.pages WHERE slug = 'person:owner')",
    )
    .await
}

#[tokio::test]
async fn marked_file_holds_the_compiled_truth_and_replaced_lines_stay_out() {
    // 1. While the file is marked, the night writes the shared page no compiled truth; the next new conversation's
    //    card holds the file and the new line; once the mark is gone, the next night writes it from standing lines.
    {
        let (db, m, _, core) = marked("talk_marked_file", true).await;
        let asked = asked_tonight(&db, &core, &m).await;
        let [fern] = &asked[..] else {
            panic!("one compiled truth asked for, Fern's: {asked:?}")
        };
        has! { fern; FERN_NEW, "Rent 82000 won" };
        lacks! { fern; "orchidDemo" };
        assert!(compiled(&db, SHARED).await.is_empty());
        assert_eq!(compiled(&db, FERN).await, WRITTEN);

        post(&core, "beta", "hi").await;
        let card = sys(m.requests().last().unwrap()).to_owned();
        let top = format!(
            "\n\n## The person\nAs of 2026-11-20, page:{FILE}. A newer line below wins over it.\n\n{FILE_TEXT}\n\n- {NEW} ("
        );
        has! { &card; &top };
        lacks! { &card; OLD };

        set_marked(&db, None).await;
        let asked = asked_tonight(&db, &core, &m).await;
        let [shared] = &asked[..] else {
            panic!("one compiled truth asked for, the shared page's: {asked:?}")
        };
        has! { shared; NEW };
        lacks! { shared; FILE_TEXT };
        assert_eq!(compiled(&db, SHARED).await, WRITTEN);
    }
    // 2. The batch wrote the shared page before the mark, and a line was only added since. The first marked night
    //    clears that compiled truth once, as any rewrite does, so neither open, search nor the page's vector carries
    //    it; later marked nights leave it cleared; once the mark is gone, the next night writes it again, even from
    //    the very lines it last read.
    {
        let (db, m, turns, core) = marked("talk_marked_file_earlier", false).await;
        set_marked(&db, None).await;
        let asked = asked_tonight(&db, &core, &m).await;
        assert!(asked.iter().any(|b| b.contains(NEW)), "{asked:?}");
        assert_eq!(compiled(&db, SHARED).await, WRITTEN);
        line(&db, SHARED, ADDED).await;
        let vector = "INSERT INTO memory.embeddings (kind, item_id, agent_id, model, dim, embedding)
            SELECT 'page', page_id, '*', 'm', 1024, ('[1' || repeat(',0', 1023) || ']')::vector FROM memory.pages WHERE slug = $1";
        db_exec(&db, vector, &[&SHARED]).await;
        let (opened, found) = open_and_search(&core, &m, &turns, "unmarked").await;
        assert!(opened.starts_with(WRITTEN) && found, "{opened:?}");
        let events = shared_events(&db).await.len();

        set_marked(&db, Some("owner")).await;
        let asked = asked_tonight(&db, &core, &m).await;
        assert!(asked.is_empty(), "{asked:?}");
        assert_eq!(compiled(&db, SHARED).await, "");
        assert_eq!(shared_vectors(&db).await, 0);
        let cleared = shared_events(&db).await;
        assert_eq!(cleared.len(), events + 1);
        assert_eq!(cleared[events], (WRITTEN.to_owned(), String::new()));
        let (opened, found) = open_and_search(&core, &m, &turns, "marked").await;
        has! { &opened; NEW, ADDED };
        lacks! { &opened; ONLY_WRITTEN };
        assert!(!found);
        post(&core, "beta", "hi").await;
        let card = sys(m.requests().last().unwrap()).to_owned();
        has! { &card; FILE_TEXT, &format!("- {ADDED} (") };
        lacks! { &card; ONLY_WRITTEN };

        let asked = asked_tonight(&db, &core, &m).await;
        assert!(asked.is_empty(), "{asked:?}");
        assert_eq!(compiled(&db, SHARED).await, "");
        assert_eq!(shared_events(&db).await.len(), events + 1);

        for round in ["after the added line", "from the lines it last read"] {
            set_marked(&db, None).await;
            let asked = asked_tonight(&db, &core, &m).await;
            let [shared] = &asked[..] else {
                panic!("{round}: one compiled truth asked for, the shared page's: {asked:?}")
            };
            has! { shared; NEW, ADDED };
            assert_eq!(compiled(&db, SHARED).await, WRITTEN, "{round}");
            set_marked(&db, Some("owner")).await;
            assert!(asked_tonight(&db, &core, &m).await.is_empty(), "{round}");
            assert_eq!(compiled(&db, SHARED).await, "", "{round}");
        }
        assert_eq!(compiled(&db, FILE).await, FILE_TEXT);
        let standing = "memory.lines WHERE page_slug = 'person:owner' AND state = 'current'";
        assert_eq!(db_cnt(&db, standing).await, 2);
    }
}
