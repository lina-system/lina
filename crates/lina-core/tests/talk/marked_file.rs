//! The nightly batch follows the person card (#132). While a page file is marked as the person's own, that file is the
//! card's compiled part, so the batch writes no second compiled truth for the person's shared page, and a line the
//! write tool replaced reaches no request of the batch.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use super::*;

const ENDED: &str = "lina-core: the nightly batch ended: ";
const ASKS_COMPILED: &str = "Write the page's compiled truth";
const SHARED: &str = "person:owner";
const FILE: &str = "people/rowan-vale";
const FILE_TEXT: &str = "Rowan Vale keeps bees on the roof.";
const EARLIER: &str = "Rowan has lived in Lisbon for years.";
const OLD: &str = "Rowan lives in Lisbon.";
const NEW: &str = "Rowan moved to Porto in December.";
const FERN: &str = "person:Fern Ashby";
const FERN_OLD: &str = "Fern lives in Lisbon.";
const FERN_NEW: &str = "Fern lives in Porto.";
const WRITTEN: &str = "Lives in Porto now.";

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

/// A store whose person has a marked page file and a shared page, and Fern's page with a line replaced and one
/// standing. With no `earlier` compiled truth, the write tool replaces a line of the shared page. With one, the shared
/// page gets a new standing line only: a replacement would clear that compiled truth as stale (`memory.stale_compiled`).
async fn marked(name: &str, earlier: &str) -> (Database, Magpie, Core) {
    let db = database(name);
    for a in ["alpha", "beta"] {
        db.lina_core(&["agent", "set", a, "--model", "test-model"]);
    }
    page(&db, FILE, Some("people/rowan-vale.md"), "owner", FILE_TEXT).await;
    page(&db, SHARED, None, "owner", earlier).await;
    page(&db, FERN, None, "Fern Ashby", "").await;
    let fern_old = line(&db, FERN, FERN_OLD).await;
    let fern_new = line(&db, FERN, FERN_NEW).await;
    db_exec(
        &db,
        "UPDATE memory.lines SET state = 'replaced', replaced_by = $2 WHERE line_id = $1",
        &[&fern_old, &fern_new],
    )
    .await;
    let (m, turns) = model();
    let core = Core::start(&db, &m);
    if !earlier.is_empty() {
        line(&db, SHARED, NEW).await;
        return (db, m, core);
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
    (db, m, core)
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

#[tokio::test]
async fn marked_file_holds_the_compiled_truth_and_replaced_lines_stay_out() {
    // 1. While the file is marked, the night writes the shared page no compiled truth; the next new conversation's
    //    card holds the file and the new line; once the mark is gone, the next night writes it from standing lines.
    {
        let (db, m, core) = marked("talk_marked_file", "").await;
        let asked = asked_tonight(&db, &core, &m).await;
        let [fern] = &asked[..] else {
            panic!("one compiled truth asked for, Fern's: {asked:?}")
        };
        has! { fern; FERN_NEW };
        assert!(compiled(&db, SHARED).await.is_empty());
        assert_eq!(compiled(&db, FERN).await, WRITTEN);

        post(&core, "beta", "hi").await;
        let card = sys(m.requests().last().unwrap()).to_owned();
        let top = format!(
            "\n\n## The person\nAs of 2026-11-20, page:{FILE}. A newer line below wins over it.\n\n{FILE_TEXT}\n\n- {NEW} ("
        );
        has! { &card; &top };
        lacks! { &card; OLD };

        db_exec(
            &db,
            "UPDATE memory.pages SET marked_person = NULL WHERE slug = $1",
            &[&FILE],
        )
        .await;
        let asked = asked_tonight(&db, &core, &m).await;
        let [shared] = &asked[..] else {
            panic!("one compiled truth asked for, the shared page's: {asked:?}")
        };
        has! { shared; NEW };
        lacks! { shared; FILE_TEXT };
        assert_eq!(compiled(&db, SHARED).await, WRITTEN);
    }
    // 2. A compiled truth the shared page held before the mark stays as it was.
    {
        let (db, m, core) = marked("talk_marked_file_earlier", EARLIER).await;
        let asked = asked_tonight(&db, &core, &m).await;
        assert!(asked.len() == 1 && asked[0].contains(FERN_NEW), "{asked:?}");
        assert_eq!(compiled(&db, SHARED).await, EARLIER);
    }
}
