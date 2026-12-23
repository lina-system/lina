//! One local original that a summary, a line, a page and a goal digest were built on is withdrawn. Its words leave those
//! records, search, the expansion of the summary and the history, also after the records are built again (lina#2216).
//!
//! Not covered, and still open:
//! - a search or open result stored before the withdrawal (lina#2505);
//! - a line that rests on the original and on a second source that stays (lina#1915);
//! - a later line that quotes the original: only the quote should go, and words not marked as a quote cannot be found;
//! - a goal digest that quotes the original itself instead of its summary.

use std::collections::BTreeSet;

use lina_core::RESULT_MAX;
use lina_core::goals;
use lina_core::memory::forget::{self, Scope, TargetRef};
use lina_core::memory::{Consolidate, Refiner, Summary, expand};
use lina_core::store::{AgentId, Store};
use lina_core::talk::history_pairs;
use serde_json::{Value, json};
use tokio_postgres::Client;
use uuid::Uuid;

use crate::magpie::{Magpie, Reply};
use crate::{db_init, open_conv, owner, store};

/// A word only the withdrawn original has, and one only the other original has.
const GONE: &str = "zanzibar";
const KEPT: &str = "quokka";
const VECTOR: &str = "('[1' || repeat(',0', 1023) || ']')::vector";

/// One turn in which `speaker` says `text`. Returns the turn's place and the message.
async fn said(
    c: &Client,
    (agent, conv, state): (&str, Uuid, &str),
    uid: &str,
    speaker: &str,
    text: &str,
) -> (Uuid, i64, i64) {
    let row = c
        .query_one(
            "WITH t AS (
                 INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
                 VALUES (gen_random_uuid(), $1, $2, $3, 'test-model', 'medium') RETURNING turn_id, seq)
             INSERT INTO talk.messages (uid, source, agent_id, holder, session_id, conversation_id, turn_id, role,
                 speaker, speaker_ref, scope, content, content_sha256, ts)
             SELECT $4, 'agent', $1, 'owner', $2::uuid::text, $2, turn_id, 'user', $5, 'person:owner', 'agent', $6, md5($6), now()
             FROM t RETURNING turn_id, (SELECT seq FROM t), message_id",
            &[&agent, &conv, &state, &uid, &speaker, &text],
        )
        .await
        .unwrap();
    (row.get(0), row.get(1), row.get(2))
}

/// Stores a leaf over the turns `from..=to` as the refiner does.
async fn leaf(s: &Store, agent: &str, conv: Uuid, (from, to): (i64, i64), text: &str) -> i64 {
    sc!(s, agent, |tx| {
        let sources: Vec<String> = trows!(
            tx,
            "SELECT revision FROM talk.summary_inputs($1, $2, $3) ORDER BY seq, message_id",
            conv,
            from,
            to
        );
        tx.execute(
            "SELECT memory.store_summary($1, 0, $2, $3, $4, $5)",
            &[&conv, &from, &to, &sources, &text],
        )
        .await?;
        Ok(tx
            .query_one(
                "SELECT summary_id FROM memory.summaries WHERE conversation_id = $1 AND from_turn = $2",
                &[&conv, &from],
            )
            .await?
            .get(0))
    })
}

/// Every column of the store with a row that holds `word`. A new table or column is covered without a change here.
async fn holding(c: &Client, word: &str) -> BTreeSet<String> {
    let tables: Vec<String> = rows!(
        c,
        "SELECT format('%I.%I', n.nspname, r.relname) FROM pg_class r JOIN pg_namespace n ON n.oid = r.relnamespace
         WHERE r.relkind = 'r' AND n.nspname <> 'information_schema' AND n.nspname NOT LIKE 'pg\\_%'"
    );
    let mut found = BTreeSet::new();
    for table in tables {
        let columns: Vec<String> = rows!(
            c,
            &format!(
                "SELECT DISTINCT e.key FROM {table} AS r, jsonb_each_text(to_jsonb(r)) AS e
                 WHERE strpos(lower(e.value), $1) > 0"
            ),
            word
        );
        found.extend(columns.iter().map(|column| format!("{table}.{column}")));
    }
    found
}

async fn found(s: &Store, word: &str) -> BTreeSet<String> {
    let refs: Vec<String> = srows!(
        s,
        "a",
        "SELECT ref FROM memory.search(ARRAY[$1], NULL, NULL, 50)",
        word
    );
    refs.into_iter().collect()
}

/// The references search gives for a word of the message `a:<name>`: every record built on it, and the digest `wake`.
async fn built_on(c: &Client, name: &str, line: i64, summary: i64, wake: &str) -> BTreeSet<String> {
    let digest: String = q1!(
        c,
        "SELECT 'msg:' || uid FROM talk.messages WHERE content = $1",
        wake
    );
    BTreeSet::from([
        format!("line:{line}"),
        format!("msg:a:{name}"),
        format!("sum:{summary}"),
        "page:crates".to_owned(),
        digest,
    ])
}

async fn expanded(s: &Store, args: Value) -> Value {
    let max = RESULT_MAX.min(expand::EXPAND_MAX_BYTES);
    expand::run(s, &AgentId::new("a"), &args, max)
        .await
        .unwrap()
}

/// The answer for `sum:<id>` without the reference the caller itself gave.
async fn omitted(s: &Store, id: i64) -> Value {
    let mut answer = expanded(s, json!({"ref": format!("sum:{id}")})).await;
    let given = answer.as_object_mut().unwrap().remove("ref");
    eq!(given, Some(json!(format!("sum:{id}"))));
    answer
}

async fn wake(s: &Store, conv: Uuid) -> String {
    sc!(s, "a", |tx| goals::test_admit_wake(
        tx,
        &AgentId::new("a"),
        conv
    )
    .await)
}

#[tokio::test]
async fn a_withdrawn_original_leaves_its_summary_line_page_and_digest_and_does_not_return_with_a_rebuild()
 {
    let db = db_init("withdraw_original", &["a", "b"]);
    let (c, s) = (owner(&db).await, store(&db, 1).await);
    let conv = open_conv(&c, "a", "goal").await;
    let agent = AgentId::new("a");
    sh!(&s, |tx| goals::goal_open(
        tx,
        &agent,
        conv,
        "Move the crates",
        "By Friday.",
        None,
        None
    )
    .await);
    let done = ("a", conv, "complete");
    let kept_text = format!("The {KEPT} crate is in the cellar.");
    let gone_text = format!("The {GONE} crate is in the attic.");
    let (kept_turn, first, kept) = said(&c, done, "a:kept", "owner", &kept_text).await;
    let (_, second, gone) = said(&c, done, "a:gone", "owner", &gone_text).await;
    // Enough later entries that the digest names the first two turns only through their summary.
    for n in 0..10 {
        said(&c, done, &format!("a:later-{n}"), "owner", "Noted.").await;
    }
    // A rule and an understanding that rest on a later message only.
    ex!(
        c,
        "INSERT INTO memory.standing_rules (rule_id, version, kind, scope, agent_id, statement, source_uid, said_at, recorded_by, status)
         VALUES (gen_random_uuid(), 1, 'conduct', 'agent', 'agent:a', 'Label every crate.', 'a:later-0', now(), 'a', 'active')"
    );

    // A summary job that has read the original, and has not stored its text yet.
    let job = Summary::compressing(conv, 1);
    let mock = Magpie::start(Vec::new());
    let gateway = lina_core::model::Magpie::new(&mock.base_url(), "synthetic-magpie-key").unwrap();
    let pending = sc!(&s, "a", |tx| job.next(tx).await).unwrap();
    let late = job.refine(&gateway, &agent, &pending).await.unwrap();
    assert!(late.contains(GONE) && late.contains(KEPT), "{late}");

    let both = format!("The {KEPT} crate is below, the {GONE} crate above.");
    let summary = leaf(&s, "a", conv, (first, second), &both).await;
    ex!(
        c,
        "INSERT INTO memory.pages (slug, agent_id, holder, type, title, compiled_truth)
         VALUES ('crates', '*', 'owner', 'concept', 'Crates', $1)",
        both
    );
    let mut lines = Vec::new();
    for (word, message) in [(GONE, gone), (KEPT, kept)] {
        let line: i64 = q1!(
            c,
            "INSERT INTO memory.lines (page_slug, agent_id, holder, at, grade, text)
             VALUES ('crates', '*', 'owner', current_date, 'owner', $1) RETURNING line_id",
            format!("One {word} crate is stored.")
        );
        ex!(
            c,
            "INSERT INTO memory.line_sources (line_id, message_id, agent_id) VALUES ($1, $2, 'a')",
            line,
            message
        );
        ex!(
            c,
            "INSERT INTO memory.reads (agent_id, holder, turn_id, via, line_id, line_spans)
             VALUES ('a', 'owner', $1, 'search', $2, '{}')",
            kept_turn,
            line
        );
        ex!(
            c,
            "INSERT INTO memory.extraction_jobs (kind, item, agent_id, holder) VALUES ('kept', $1, '*', 'owner')
             ON CONFLICT DO NOTHING",
            message
        );
        ex!(
            c,
            "WITH answer AS (
                 INSERT INTO memory.ask_cache (agent_id, holder, question_key, about_key, holders_key, versions_hash, answer, citations)
                 VALUES ('a', 'owner', $1, '', 'owner', 'v', $1, '[]') RETURNING cache_id)
             INSERT INTO memory.ask_cache_deps (cache_id, agent_id, holder, kind, item_id)
             SELECT cache_id, 'a', 'owner', 'line', $2 FROM answer",
            format!("Where is the {word} crate?"),
            line
        );
        lines.push(line);
    }
    ex!(
        c,
        "WITH l AS (
             INSERT INTO memory.lines (page_slug, agent_id, holder, at, grade, text)
             VALUES ('crates', '*', 'owner', current_date, 'owner', 'Likes labelled crates.') RETURNING line_id)
         INSERT INTO memory.line_sources (line_id, message_id, agent_id)
         SELECT line_id, (SELECT message_id FROM talk.messages WHERE uid = 'a:later-0'), 'a' FROM l"
    );
    ex!(
        c,
        "INSERT INTO memory.reads (agent_id, holder, turn_id, via, summary_id) VALUES ('a', 'owner', $1, 'summary', $2)",
        kept_turn,
        summary
    );
    let vectors = [
        ("msg", gone),
        ("msg", kept),
        ("line", lines[0]),
        ("line", lines[1]),
        ("sum", summary),
    ];
    for (kind, id) in vectors {
        let text = match kind {
            "msg" => "SELECT content FROM talk.messages WHERE message_id = $1",
            "line" => "SELECT text FROM memory.lines WHERE line_id = $1",
            _ => "SELECT text FROM memory.summaries WHERE summary_id = $1",
        };
        let sql = format!("SELECT memory.put_vector('{kind}', $1, 'm', {VECTOR}, md5(({text})))");
        sc!(&s, "a", |tx| {
            tx.execute(&sql, &[&id]).await?;
            Ok(())
        });
    }
    eq!(cnt!(c, "memory.embeddings"), 5);
    let digest = wake(&s, conv).await;
    assert!(digest.contains(&both), "{digest}");

    // Another agent's summary, which this agent cannot read.
    let other = open_conv(&c, "b", "app").await;
    let (_, seq, _) = said(
        &c,
        ("b", other, "complete"),
        "b:0",
        "owner",
        "A private word.",
    )
    .await;
    let private = leaf(&s, "b", other, (seq, seq), "A private word.").await;

    // The withdrawal must take the words out of each of these places, so each must hold them first.
    let places = [
        "memory.ask_cache.answer",
        "memory.lines.text",
        "memory.pages.compiled_truth",
        "memory.summaries.text",
        "talk.messages.content",
    ];
    for (word, name, line) in [(GONE, "gone", lines[0]), (KEPT, "kept", lines[1])] {
        let held = holding(&c, word).await;
        for place in places {
            assert!(held.contains(place), "{place} never held {word}: {held:?}");
        }
        eq!(
            found(&s, word).await,
            built_on(&c, name, line, summary, &digest).await
        );
    }
    let page = json!({"ref": format!("sum:{summary}"), "budget_tokens": 15});
    let page = expanded(&s, page).await;
    assert!(page.to_string().contains(KEPT) && !page.to_string().contains(GONE));
    let next = json!({"ref": format!("sum:{summary}"), "next": page["next"]});
    let shown = expanded(&s, next.clone()).await;
    assert!(shown.to_string().contains(GONE), "{shown}");

    let app = open_conv(&c, "a", "app").await;
    let words = "Forget msg:a:gone.";
    let (order, _, _) = said(&c, ("a", app, "running"), "a:order", "owner", words).await;
    let target = [TargetRef::Message("a:gone".into())];
    let outcome = forget::run(&s, None, &agent, order, &target, Scope::Item)
        .await
        .unwrap();
    eq!(outcome.forgotten, ["msg:a:gone"]);

    // The job stores what it read before the withdrawal, and the second page of the expansion is asked for.
    sc!(&s, "a", |tx| job.store(tx, pending, late).await);
    eq!(holding(&c, GONE).await, BTreeSet::new());
    // The stored digest loses the quote and stays.
    let marked = format!("[sum:{summary}] This item was forgotten.");
    eq!(
        cnt!(c, "talk.messages WHERE strpos(content, $1) > 0", marked),
        1
    );
    let shown = expanded(&s, next).await;
    eq!(shown["blocks"], json!([]));
    eq!(shown["status"], json!(expand::PARTLY_OMITTED));

    // Withdrawn, private and absent look the same.
    let answer = omitted(&s, summary).await;
    eq!(answer, omitted(&s, private).await);
    eq!(answer, omitted(&s, 999_999_999).await);

    // Nothing points at the withdrawn records, and the records of the other original stay.
    let line_reads = "memory.reads WHERE line_id = $1";
    eq!(cnt!(c, line_reads, lines[0]), 0);
    eq!(cnt!(c, line_reads, lines[1]), 1);
    eq!(cnt!(c, "memory.reads WHERE summary_id IS NOT NULL"), 0);
    let job_outcome =
        "SELECT outcome FROM memory.extraction_jobs WHERE kind = 'kept' AND item = $1";
    let outcomes: [Option<String>; 2] = [q1!(c, job_outcome, gone), q1!(c, job_outcome, kept)];
    eq!(outcomes, [Some("withdrawn".to_owned()), None]);
    let left: Vec<(String, i64)> = rows!(
        c,
        "SELECT kind, item_id FROM memory.embeddings ORDER BY kind"
        => |r| (r.get(0), r.get(1))
    );
    eq!(
        left,
        [("line".to_owned(), lines[1]), ("msg".to_owned(), kept)]
    );
    eq!(cnt!(c, "memory.ask_cache"), 1);

    // Build the derived records again from what is left.
    let fresh = sc!(&s, "a", |tx| job.next(tx).await).unwrap();
    let text = job.refine(&gateway, &agent, &fresh).await.unwrap();
    assert!(text.contains(KEPT) && !text.contains(GONE), "{text}");
    sc!(&s, "a", |tx| job.store(tx, fresh, text).await);
    let compiled = json!({"compiled_truth": format!("One {KEPT} crate is stored.")}).to_string();
    let mock = Magpie::start(vec![Reply::Stream(vec![compiled], None)]);
    let gateway = lina_core::model::Magpie::new(&mock.base_url(), "synthetic-magpie-key").unwrap();
    let night = Consolidate::default();
    let fresh = sc!(&s, "a", |tx| night.next(tx).await).unwrap();
    let text = night.refine(&gateway, &agent, &fresh).await.unwrap();
    sc!(&s, "a", |tx| night.store(tx, fresh, text).await);
    let asked = mock.requests()[0].body.to_string();
    assert!(asked.contains(KEPT) && !asked.contains(GONE), "{asked}");
    let digest = wake(&s, conv).await;
    assert!(digest.contains(KEPT) && !digest.contains(GONE), "{digest}");

    eq!(holding(&c, GONE).await, BTreeSet::new());
    let held = holding(&c, KEPT).await;
    for place in places {
        assert!(held.contains(place), "{place} lost {KEPT}: {held:?}");
    }
    // What was settled later on its own support is untouched.
    let rule = "memory.standing_rules WHERE status = 'active' AND statement = 'Label every crate.'";
    eq!(cnt!(c, rule), 1);
    let understood = "memory.lines WHERE state = 'current' AND text = 'Likes labelled crates.'";
    eq!(cnt!(c, understood), 1);
    eq!(found(&s, GONE).await, BTreeSet::new());
    let rebuilt: i64 = q1!(
        c,
        "SELECT summary_id FROM memory.summaries WHERE agent_id = 'a'"
    );
    eq!(
        found(&s, KEPT).await,
        built_on(&c, "kept", lines[1], rebuilt, &digest).await
    );
    let shown = expanded(&s, json!({"ref": format!("sum:{rebuilt}")})).await;
    assert!(shown.to_string().contains(&kept_text), "{shown}");
    let history = sc!(&s, "a", |tx| history_pairs(tx, &agent, conv).await);
    let history = format!("{history:?}");
    assert!(
        history.contains(&kept_text) && !history.contains(GONE),
        "{history}"
    );
}
