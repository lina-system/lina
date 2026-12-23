//! Contested facts in search and briefing (lina#152):
//! - `search` and the briefing carry the trusted side and its reason for a contested pair
//!   (filing `official` against a `secondary` article trusts the filing).
//! - A disagreement opens no to-do in `goals.todos`, on the person's own ground or elsewhere.
//! - A shared line contested with one agent's private line names that line, and says whom it trusts, only to that agent.

use super::*;

#[tokio::test]
async fn search_and_briefing_carry_trusted_side_and_reason_and_open_no_todo() {
    let (db, m, core) = start_agents(
        "talk_contested",
        &["beta"],
        rs! {
            says("Noted."),
            rcall!("call_find_rev", search {"query": "Harborline"}),
            rcall!("call_find_cap", search {"query": "retainer"}),
            says("Harborline has two Q1 revenue figures: 42 million USD from the official filing and 38 million USD from a secondary article. I trust 42 million USD because it comes from an official filing over secondary reporting.")
        },
    );
    alpha(&db);
    done(&say(&core, "Keep the Harborline notes.").await);

    let said_row = qrow(
        &db,
        "SELECT turn_id, message_id FROM talk.messages WHERE speaker = 'owner'",
        &[],
    )
    .await;
    let (turn, said): (uuid::Uuid, i64) = (said_row.get(0), said_row.get(1));

    let own = owner(&db).await;
    own.execute(
        "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth, person)
         VALUES ('person:owner', '*', 'person', 'owner', '', 'owner')",
        &[],
    )
    .await
    .unwrap();

    // 1. Confirmed external contested pair on person:owner: official filing vs secondary article.
    let filing_body = "Harborline Q1 revenue was 42 million USD per Q1 Form 10-Q.";
    let article_body = "Harborline Q1 revenue was 38 million USD according to a news summary.";
    let filing_src: i64 = own
        .query_one(
            "INSERT INTO memory.sources (agent_id, turn_id, message_id, kind, standing, origin, sha256, bytes, body, published_on)
             VALUES ('alpha', $1, $2, 'web_page', 'official', 'https://sec.example.org/harborline-10q',
                     encode(sha256(convert_to($3, 'UTF8')), 'hex'), octet_length($3), $3, '2026-04-15')
             RETURNING source_id",
            &[&turn, &said, &filing_body],
        )
        .await
        .unwrap()
        .get(0);
    let article_src: i64 = own
        .query_one(
            "INSERT INTO memory.sources (agent_id, turn_id, message_id, kind, standing, origin, sha256, bytes, body, published_on)
             VALUES ('alpha', $1, $2, 'web_page', 'secondary', 'https://news.example.org/harborline-q1',
                     encode(sha256(convert_to($3, 'UTF8')), 'hex'), octet_length($3), $3, '2026-04-15')
             RETURNING source_id",
            &[&turn, &said, &article_body],
        )
        .await
        .unwrap()
        .get(0);
    let filing_span: i64 = own
        .query_one(
            "INSERT INTO memory.spans (source_id, agent_id, start_char, end_char, sha256)
             SELECT source_id, agent_id, 0, char_length(body), encode(sha256(convert_to(body, 'UTF8')), 'hex')
             FROM memory.sources WHERE source_id = $1 RETURNING span_id",
            &[&filing_src],
        )
        .await
        .unwrap()
        .get(0);
    let article_span: i64 = own
        .query_one(
            "INSERT INTO memory.spans (source_id, agent_id, start_char, end_char, sha256)
             SELECT source_id, agent_id, 0, char_length(body), encode(sha256(convert_to(body, 'UTF8')), 'hex')
             FROM memory.sources WHERE source_id = $1 RETURNING span_id",
            &[&article_src],
        )
        .await
        .unwrap()
        .get(0);

    let filing_line: i64 = own
        .query_one(
            "INSERT INTO memory.lines (agent_id, page_slug, at, grade, text, subject_key, confirmed_by)
             VALUES ('*', 'person:owner', '2026-04-15', 'external', 'Harborline Q1 revenue was 42 million USD.', 'harborline_q1_rev', $1)
             RETURNING line_id",
            &[&said],
        )
        .await
        .unwrap()
        .get(0);
    let article_line: i64 = own
        .query_one(
            "INSERT INTO memory.lines (agent_id, page_slug, at, grade, text, subject_key, confirmed_by)
             VALUES ('*', 'person:owner', '2026-04-15', 'external', 'Harborline Q1 revenue was 38 million USD.', 'harborline_q1_rev', $1)
             RETURNING line_id",
            &[&said],
        )
        .await
        .unwrap()
        .get(0);
    own.execute(
        "INSERT INTO memory.line_sources (line_id, message_id, span_id, agent_id)
         VALUES ($1, $3, $4, '*'), ($2, $3, $5, '*')",
        &[
            &filing_line,
            &article_line,
            &said,
            &filing_span,
            &article_span,
        ],
    )
    .await
    .unwrap();
    own.batch_execute(&format!(
        "UPDATE memory.lines SET state = 'contested', contested_with = {article_line} WHERE line_id = {filing_line};
         UPDATE memory.lines SET state = 'contested', contested_with = {filing_line} WHERE line_id = {article_line};"
    ))
    .await
    .unwrap();

    // 2. Plain contested pair on the person's own ground (contract cap: owner vs agent).
    let owner_cap: i64 = own
        .query_one(
            "INSERT INTO memory.lines (agent_id, page_slug, at, grade, text, subject_key)
             VALUES ('*', 'person:owner', '2026-04-15', 'owner', 'The retainer contract cap is 12,000 USD.', 'retainer_cap')
             RETURNING line_id",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    let agent_cap: i64 = own
        .query_one(
            "INSERT INTO memory.lines (agent_id, page_slug, at, grade, text, subject_key)
             VALUES ('*', 'person:owner', '2026-04-15', 'agent', 'The retainer contract cap is 15,000 USD.', 'retainer_cap')
             RETURNING line_id",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    own.batch_execute(&format!(
        "UPDATE memory.lines SET state = 'contested', contested_with = {agent_cap} WHERE line_id = {owner_cap};
         UPDATE memory.lines SET state = 'contested', contested_with = {owner_cap} WHERE line_id = {agent_cap};"
    ))
    .await
    .unwrap();

    // Talk to beta in a brand-new conversation so the briefing renders the contested lines.
    done(
        &post(
            &core,
            "beta",
            "What is Harborline's Q1 revenue and the retainer cap?",
        )
        .await,
    );

    // Check the briefing in the system prompt sent on beta's turn.
    let requests = m.requests();
    let prompt = sys(&requests[1]);
    has! {
        prompt;
        &format!(
            "Harborline Q1 revenue was 42 million USD. (2026-04-15, from someone else, line:{filing_line}, contested with line:{article_line}, trusts line:{filing_line}: an official filing or record over secondary reporting)"
        ),
        &format!(
            "Harborline Q1 revenue was 38 million USD. (2026-04-15, from someone else, line:{article_line}, contested with line:{filing_line}, trusts line:{filing_line}: an official filing or record over secondary reporting)"
        ),
        &format!(
            "The retainer contract cap is 12,000 USD. (2026-04-15, line:{owner_cap}, contested with line:{agent_cap}, trusts line:{owner_cap}: the person's own word over an agent line)"
        )
    };

    // Check search results for the external contested pair (filing vs secondary article).
    let found_rev = result_of(&requests[2].body, "call_find_rev");
    let external = vs(&found_rev, "external");
    has! {
        external;
        &format!("source: line:{filing_line} | date: 2026-04-15T00:00:00Z | from: line of page:person:owner, contested with line:{article_line}, trusts line:{filing_line} (an official filing or record over secondary reporting), passages span:{filing_span}"),
        &format!("source: line:{article_line} | date: 2026-04-15T00:00:00Z | from: line of page:person:owner, contested with line:{filing_line}, trusts line:{filing_line} (an official filing or record over secondary reporting), passages span:{article_span}")
    };

    // Check search results for the plain contested pair (owner vs agent).
    let found_cap = result_of(&requests[3].body, "call_find_cap");
    for (id, other) in [(owner_cap, agent_cap), (agent_cap, owner_cap)] {
        let hit = found_cap["hits"]
            .as_array()
            .unwrap()
            .iter()
            .find(|h| h["ref"] == format!("line:{id}"))
            .unwrap_or_else(|| panic!("line:{id} missing in {found_cap}"));
        assert_eq!(hit["state"], "contested");
        assert_eq!(hit["contested_with"], format!("line:{other}"));
        assert_eq!(hit["trusted"], format!("line:{owner_cap}"));
        assert_eq!(
            hit["trust_reason"],
            "the person's own word over an agent line"
        );
    }

    // Disagreements open no to-do, on the person's own ground or elsewhere.
    assert_eq!(db_cnt(&db, "goals.todos").await, 0);
}

#[tokio::test]
async fn remember_tool_passes_subject_key_and_triggers_contested_reconciliation() {
    let (db, _m, core) = start_agents(
        "talk_contested_remember",
        &[],
        rs! {
            rcall!(
                "call_rem_1",
                remember {
                    "text": "The retainer contract cap is 12,000 USD.",
                    "subject_key": "retainer_cap"
                }
            ),
            says("Kept the first cap."),
            rcall!(
                "call_rem_2",
                remember {
                    "text": "The retainer contract cap is 15,000 USD.",
                    "subject_key": "retainer_cap"
                }
            ),
            says("Kept the second cap.")
        },
    );
    alpha(&db);

    done(&say(&core, "The retainer contract cap is 12,000 USD.").await);
    done(&say(&core, "The retainer contract cap is 15,000 USD.").await);

    let own = owner(&db).await;
    let rows = own
        .query(
            "SELECT line_id, state, contested_with, subject_key
             FROM memory.lines
             WHERE subject_key = 'retainer_cap'
             ORDER BY line_id",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(rows.len(), 2);
    let id1: i64 = rows[0].get(0);
    let id2: i64 = rows[1].get(0);
    assert_eq!(rows[0].get::<_, String>(1), "contested");
    assert_eq!(rows[0].get::<_, Option<i64>>(2), Some(id2));
    assert_eq!(
        rows[0].get::<_, Option<String>>(3).as_deref(),
        Some("retainer_cap")
    );
    assert_eq!(rows[1].get::<_, String>(1), "contested");
    assert_eq!(rows[1].get::<_, Option<i64>>(2), Some(id1));
    assert_eq!(
        rows[1].get::<_, Option<String>>(3).as_deref(),
        Some("retainer_cap")
    );
    assert_eq!(db_cnt(&db, "goals.todos").await, 0);
}

#[tokio::test]
async fn consolidate_input_carries_contested_partner_and_trust_verdict() {
    const ENDED: &str = "lina-core: the nightly batch ended: ";
    let db = alpha_db("talk_contested_consolidate");
    let m = Magpie::answering(|req| {
        let body = req.body.to_string();
        if body.contains("Write the page's compiled truth") {
            says(
                r#"{"compiled_truth":"Harborline Q1 revenue is contested between 42 million USD (trusted official filing) and 38 million USD (secondary reporting)."}"#,
            )
        } else if body.contains("An unconfirmed line enters the knowledge base") {
            says(r#"{"confirm":[]}"#)
        } else if body.contains("explicit atomic facts") {
            says(r#"{"conclusions":[]}"#)
        } else {
            says("Noted.")
        }
    });
    let core = Core::start(&db, &m);
    done(&say(&core, "Keep Harborline notes.").await);

    let said_row = qrow(
        &db,
        "SELECT turn_id, message_id FROM talk.messages WHERE speaker = 'owner'",
        &[],
    )
    .await;
    let (turn, said): (uuid::Uuid, i64) = (said_row.get(0), said_row.get(1));

    let own = owner(&db).await;
    own.execute(
        "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth)
         VALUES ('org:harborline', '*', 'organization', 'Harborline', '')",
        &[],
    )
    .await
    .unwrap();
    let filing_body = "Harborline Q1 revenue was 42 million USD per Form 10-Q.";
    let article_body = "Harborline Q1 revenue was 38 million USD per news summary.";
    let filing_src: i64 = own
        .query_one(
            "INSERT INTO memory.sources (agent_id, turn_id, message_id, kind, standing, origin, sha256, bytes, body, published_on)
             VALUES ('alpha', $1, $2, 'web_page', 'official', 'https://sec.example.org/harborline-10q',
                     encode(sha256(convert_to($3, 'UTF8')), 'hex'), octet_length($3), $3, '2026-04-15')
             RETURNING source_id",
            &[&turn, &said, &filing_body],
        )
        .await
        .unwrap()
        .get(0);
    let article_src: i64 = own
        .query_one(
            "INSERT INTO memory.sources (agent_id, turn_id, message_id, kind, standing, origin, sha256, bytes, body, published_on)
             VALUES ('alpha', $1, $2, 'web_page', 'secondary', 'https://news.example.org/harborline-q1',
                     encode(sha256(convert_to($3, 'UTF8')), 'hex'), octet_length($3), $3, '2026-04-15')
             RETURNING source_id",
            &[&turn, &said, &article_body],
        )
        .await
        .unwrap()
        .get(0);
    let filing_span: i64 = own
        .query_one(
            "INSERT INTO memory.spans (source_id, agent_id, start_char, end_char, sha256)
             SELECT source_id, agent_id, 0, char_length(body), encode(sha256(convert_to(body, 'UTF8')), 'hex')
             FROM memory.sources WHERE source_id = $1 RETURNING span_id",
            &[&filing_src],
        )
        .await
        .unwrap()
        .get(0);
    let article_span: i64 = own
        .query_one(
            "INSERT INTO memory.spans (source_id, agent_id, start_char, end_char, sha256)
             SELECT source_id, agent_id, 0, char_length(body), encode(sha256(convert_to(body, 'UTF8')), 'hex')
             FROM memory.sources WHERE source_id = $1 RETURNING span_id",
            &[&article_src],
        )
        .await
        .unwrap()
        .get(0);
    let filing_line: i64 = own
        .query_one(
            "INSERT INTO memory.lines (agent_id, page_slug, at, grade, text, subject_key, confirmed_by)
             VALUES ('*', 'org:harborline', '2026-04-15', 'external', 'Harborline Q1 revenue was 42 million USD.', 'q1_revenue', $1)
             RETURNING line_id",
            &[&said],
        )
        .await
        .unwrap()
        .get(0);
    let article_line: i64 = own
        .query_one(
            "INSERT INTO memory.lines (agent_id, page_slug, at, grade, text, subject_key, confirmed_by)
             VALUES ('*', 'org:harborline', '2026-04-15', 'external', 'Harborline Q1 revenue was 38 million USD.', 'q1_revenue', $1)
             RETURNING line_id",
            &[&said],
        )
        .await
        .unwrap()
        .get(0);
    own.execute(
        "INSERT INTO memory.line_sources (line_id, message_id, span_id, agent_id)
         VALUES ($1, $3, $4, '*'), ($2, $3, $5, '*')",
        &[
            &filing_line,
            &article_line,
            &said,
            &filing_span,
            &article_span,
        ],
    )
    .await
    .unwrap();
    own.batch_execute(&format!(
        "UPDATE memory.lines SET state = 'contested', contested_with = {article_line} WHERE line_id = {filing_line};
         UPDATE memory.lines SET state = 'contested', contested_with = {filing_line} WHERE line_id = {article_line};"
    ))
    .await
    .unwrap();

    // Trigger the nightly consolidation pass and wait for it to finish.
    let before = core
        .stderr()
        .iter()
        .filter(|l| l.starts_with(ENDED))
        .count();
    db_batch(
        &db,
        "UPDATE public.routines SET state = 'on', next_due = now() WHERE job = 'nightly'",
    )
    .await;
    let dl = Instant::now() + WAIT;
    loop {
        if core
            .stderr()
            .iter()
            .filter(|l| l.starts_with(ENDED))
            .count()
            > before
        {
            db_batch(
                &db,
                "UPDATE public.routines SET state = 'off' WHERE job = 'nightly'",
            )
            .await;
            break;
        }
        assert!(Instant::now() < dl, "nightly did not end");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let requests = m.requests();
    let con_req = requests
        .iter()
        .find(|r| {
            let body = r.body.to_string();
            body.contains("Write the page's compiled truth")
                && body.contains("The page: Harborline")
        })
        .expect("consolidation request for Harborline");
    let body = con_req.body.to_string();
    has! {
        &body;
        &format!(
            "external line, contested with line:{article_line}, trusts line:{filing_line}: an official filing or record over secondary reporting"
        ),
        &format!(
            "external line, contested with line:{filing_line}, trusts line:{filing_line}: an official filing or record over secondary reporting"
        )
    };
}

#[tokio::test]
async fn consolidate_excludes_unconfirmed_contested_partner_from_verdict() {
    const ENDED: &str = "lina-core: the nightly batch ended: ";
    let db = alpha_db("talk_contested_unconfirmed_consolidate");
    let m = Magpie::answering(|req| {
        let body = req.body.to_string();
        if body.contains("Write the page's compiled truth") {
            says(r#"{"compiled_truth":"Harborline Q1 revenue was 38 million USD."}"#)
        } else if body.contains("An unconfirmed line enters the knowledge base") {
            says(r#"{"confirm":[]}"#)
        } else if body.contains("explicit atomic facts") {
            says(r#"{"conclusions":[]}"#)
        } else {
            says("Noted.")
        }
    });
    let core = Core::start(&db, &m);
    done(&say(&core, "Keep Harborline notes.").await);

    let said_row = qrow(
        &db,
        "SELECT turn_id, message_id FROM talk.messages WHERE speaker = 'owner'",
        &[],
    )
    .await;
    let (turn, said): (uuid::Uuid, i64) = (said_row.get(0), said_row.get(1));

    let own = owner(&db).await;
    own.execute(
        "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth)
         VALUES ('org:harborline', '*', 'organization', 'Harborline', '')",
        &[],
    )
    .await
    .unwrap();
    let filing_body = "Harborline Q1 revenue was 42 million USD per Form 10-Q.";
    let article_body = "Harborline Q1 revenue was 38 million USD per news summary.";
    let filing_src: i64 = own
        .query_one(
            "INSERT INTO memory.sources (agent_id, turn_id, message_id, kind, standing, origin, sha256, bytes, body, published_on)
             VALUES ('alpha', $1, $2, 'web_page', 'official', 'https://sec.example.org/harborline-10q',
                     encode(sha256(convert_to($3, 'UTF8')), 'hex'), octet_length($3), $3, '2026-04-15')
             RETURNING source_id",
            &[&turn, &said, &filing_body],
        )
        .await
        .unwrap()
        .get(0);
    let article_src: i64 = own
        .query_one(
            "INSERT INTO memory.sources (agent_id, turn_id, message_id, kind, standing, origin, sha256, bytes, body, published_on)
             VALUES ('alpha', $1, $2, 'web_page', 'secondary', 'https://news.example.org/harborline-q1',
                     encode(sha256(convert_to($3, 'UTF8')), 'hex'), octet_length($3), $3, '2026-04-15')
             RETURNING source_id",
            &[&turn, &said, &article_body],
        )
        .await
        .unwrap()
        .get(0);
    let filing_span: i64 = own
        .query_one(
            "INSERT INTO memory.spans (source_id, agent_id, start_char, end_char, sha256)
             SELECT source_id, agent_id, 0, char_length(body), encode(sha256(convert_to(body, 'UTF8')), 'hex')
             FROM memory.sources WHERE source_id = $1 RETURNING span_id",
            &[&filing_src],
        )
        .await
        .unwrap()
        .get(0);
    let article_span: i64 = own
        .query_one(
            "INSERT INTO memory.spans (source_id, agent_id, start_char, end_char, sha256)
             SELECT source_id, agent_id, 0, char_length(body), encode(sha256(convert_to(body, 'UTF8')), 'hex')
             FROM memory.sources WHERE source_id = $1 RETURNING span_id",
            &[&article_src],
        )
        .await
        .unwrap()
        .get(0);
    // Filing line is UNCONFIRMED (confirmed_by IS NULL); article line is CONFIRMED.
    let filing_line: i64 = own
        .query_one(
            "INSERT INTO memory.lines (agent_id, page_slug, at, grade, text, subject_key)
             VALUES ('*', 'org:harborline', '2026-04-15', 'external', 'Harborline Q1 revenue was 42 million USD.', 'q1_revenue')
             RETURNING line_id",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    let article_line: i64 = own
        .query_one(
            "INSERT INTO memory.lines (agent_id, page_slug, at, grade, text, subject_key, confirmed_by)
             VALUES ('*', 'org:harborline', '2026-04-15', 'external', 'Harborline Q1 revenue was 38 million USD.', 'q1_revenue', $1)
             RETURNING line_id",
            &[&said],
        )
        .await
        .unwrap()
        .get(0);
    own.execute(
        "INSERT INTO memory.line_sources (line_id, message_id, span_id, agent_id)
         VALUES ($1, $3, $4, '*'), ($2, $3, $5, '*')",
        &[
            &filing_line,
            &article_line,
            &said,
            &filing_span,
            &article_span,
        ],
    )
    .await
    .unwrap();
    own.batch_execute(&format!(
        "UPDATE memory.lines SET state = 'contested', contested_with = {article_line} WHERE line_id = {filing_line};
         UPDATE memory.lines SET state = 'contested', contested_with = {filing_line} WHERE line_id = {article_line};"
    ))
    .await
    .unwrap();

    let before = core
        .stderr()
        .iter()
        .filter(|l| l.starts_with(ENDED))
        .count();
    db_batch(
        &db,
        "UPDATE public.routines SET state = 'on', next_due = now() WHERE job = 'nightly'",
    )
    .await;
    let dl = Instant::now() + WAIT;
    loop {
        if core
            .stderr()
            .iter()
            .filter(|l| l.starts_with(ENDED))
            .count()
            > before
        {
            db_batch(
                &db,
                "UPDATE public.routines SET state = 'off' WHERE job = 'nightly'",
            )
            .await;
            break;
        }
        assert!(Instant::now() < dl, "nightly did not end");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let requests = m.requests();
    let con_req = requests
        .iter()
        .find(|r| {
            let body = r.body.to_string();
            body.contains("Write the page's compiled truth")
                && body.contains("The page: Harborline")
        })
        .expect("consolidation request for Harborline");
    let body = con_req.body.to_string();
    has! {
        &body;
        "Harborline Q1 revenue was 38 million USD."
    };
    lacks! {
        &body;
        &format!("line:{filing_line}"),
        &format!("trusts line:{filing_line}"),
        "contested with"
    };
}

#[tokio::test]
async fn remember_adopts_subject_key_on_unkeyed_line_and_reconciles() {
    const FACT_A: &str = "Harborline Q1 revenue was 42 million USD.";
    const FACT_B: &str = "Harborline Q1 revenue was 38 million USD.";
    let db = alpha_db("talk_contested_remember_adopt_key");
    let replies = rs! {
        rcall!("call_unkeyed", remember {"text": FACT_A}), says("Kept."),
        rcall!("call_adopt", remember {"text": FACT_A, "subject_key": "q1_revenue"}), says("Keyed."),
        rcall!("call_dup", remember {"text": FACT_A, "subject_key": "q1_revenue"}), says("Known."),
        rcall!("call_conflict", remember {"text": FACT_B, "subject_key": "q1_revenue"}), says("Contested."),
        rcall!("call_other_key", remember {"text": FACT_A, "subject_key": "q1_guidance"}), says("Separate."),
    };
    let (m, core) = run(&db, replies);
    done(&say(&core, "Harborline Q1 revenue was 42 million USD.").await);
    done(&say(&core, "File that under Q1 revenue.").await);
    done(&say(&core, "Same Q1 revenue again.").await);
    done(
        &say(
            &core,
            "Another note says Harborline Q1 revenue was 38 million USD.",
        )
        .await,
    );
    done(&say(&core, "That 42 million USD figure was also Q1 guidance.").await);

    let sent = m.requests();
    let unkeyed = result_of(&sent[1].body, "call_unkeyed");
    let adopt = result_of(&sent[3].body, "call_adopt");
    let dup = result_of(&sent[5].body, "call_dup");
    let conflict = result_of(&sent[7].body, "call_conflict");
    let other_key = result_of(&sent[9].body, "call_other_key");

    let ref_a = vs(&unkeyed, "kept").to_owned();
    let line_a: i64 = ref_a.strip_prefix("line:").unwrap().parse().unwrap();
    let ref_b = vs(&conflict, "kept").to_owned();
    let line_b: i64 = ref_b.strip_prefix("line:").unwrap().parse().unwrap();

    assert_eq!(adopt, json!({"kept": ref_a}));
    assert_eq!(
        dup,
        json!({"kept": ref_a, "known": true, "status": "held", "reason": "duplicate"})
    );
    assert_ne!(line_b, line_a);
    // Different subject_key is not rejected as a duplicate by admission::review; it reaches
    // memory.write_line, which asks the caller to confirm via keeps/replaces (similar).
    assert_eq!(other_key["similar"]["ref"], ref_a);
    assert_eq!(other_key.get("reason"), None);

    let own = owner(&db).await;
    let row_a = own
        .query_one(
            "SELECT state, subject_key, contested_with FROM memory.lines WHERE line_id = $1",
            &[&line_a],
        )
        .await
        .unwrap();
    let row_b = own
        .query_one(
            "SELECT state, subject_key, contested_with FROM memory.lines WHERE line_id = $1",
            &[&line_b],
        )
        .await
        .unwrap();
    assert_eq!(row_a.get::<_, String>(0), "contested");
    assert_eq!(
        row_a.get::<_, Option<String>>(1).as_deref(),
        Some("q1_revenue")
    );
    assert_eq!(row_a.get::<_, Option<i64>>(2), Some(line_b));
    assert_eq!(row_b.get::<_, String>(0), "contested");
    assert_eq!(
        row_b.get::<_, Option<String>>(1).as_deref(),
        Some("q1_revenue")
    );
    assert_eq!(row_b.get::<_, Option<i64>>(2), Some(line_a));
}

/// A shared line (`agent` grade) that alpha contested with a private line of its own (`owner` grade), on one shared
/// page: `(shared, private)`. The store owner writes the private line, as no tool puts one on a shared page.
async fn contested_with_alphas_own(db: &Database) -> (i64, i64) {
    db.lina_core(&["agent", "set", "beta", "--model", "test-model"]);
    db_exec(
        db,
        "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth)
         VALUES ('retainer', '*', 'concept', 'Retainer', '')",
        &[],
    )
    .await;
    let insert = "INSERT INTO memory.lines (agent_id, page_slug, at, grade, text)
         VALUES ($1, 'retainer', '2026-04-15', $2, $3) RETURNING line_id";
    let shared: i64 = q1(
        db,
        insert,
        &[&"*", &"agent", &"The retainer cap is 15,000 USD."],
    )
    .await;
    let private: i64 = q1(
        db,
        insert,
        &[&"alpha", &"owner", &"The retainer cap is 12,000 USD."],
    )
    .await;
    db_batch(
        db,
        &format!(
            "BEGIN; SET LOCAL ROLE lina_app; SELECT set_config('lina.agent_id', 'alpha', true);
             SELECT memory.contest_lines({shared}, {private}, '{{}}'); COMMIT;"
        ),
    )
    .await;
    (shared, private)
}

/// What an agent that cannot read `private` is told of `shared`: an ordinary line, and nothing of the private one.
fn hides_partner(line: &Value, private: i64) {
    lacks! { &line.to_string(); &format!("line:{private}") };
    for key in ["contested_with", "trusted", "trust_reason"] {
        assert!(line.get(key).is_none(), "{key} in {line}");
    }
    assert_eq!(line["state"], "current", "{line}");
}

/// What the agent that holds `private` is told of a line of the pair.
fn names_partner(line: &Value, partner: i64, private: i64) {
    assert_eq!(line["state"], "contested", "{line}");
    assert_eq!(line["contested_with"], format!("line:{partner}"));
    assert_eq!(line["trusted"], format!("line:{private}"));
    assert_eq!(
        line["trust_reason"],
        "the person's own word over an agent line"
    );
}

#[tokio::test]
async fn search_names_a_private_contested_partner_only_to_its_own_agent() {
    let db = alpha_db("talk_contested_private_search");
    let (shared, private) = contested_with_alphas_own(&db).await;
    let (m, core) = run(
        &db,
        rs! {
            rcall!("call_alpha", search {"query": "retainer cap"}),
            says("Two caps."),
            rcall!("call_beta", search {"query": "retainer cap"}),
            says("One cap.")
        },
    );
    done(&post(&core, "alpha", "What is the cap?").await);
    done(&post(&core, "beta", "What is the cap?").await);
    let requests = m.requests();
    let hit = |found: &Value, id: i64| -> Option<Value> {
        let hits = found["hits"].as_array().unwrap();
        hits.iter()
            .find(|h| h["ref"] == format!("line:{id}"))
            .cloned()
    };

    let alphas = result_of(&requests[1].body, "call_alpha");
    names_partner(&hit(&alphas, shared).unwrap(), private, private);
    names_partner(&hit(&alphas, private).unwrap(), shared, private);

    let betas = result_of(&requests[3].body, "call_beta");
    assert!(hit(&betas, private).is_none(), "{betas}");
    hides_partner(&hit(&betas, shared).unwrap(), private);
}

/// A disagreement of three: the line that points to the private one is shown against the side the agent can read.
#[tokio::test]
async fn search_shows_the_readable_side_beside_a_private_contested_partner() {
    let db = alpha_db("talk_contested_private_three");
    let (shared, private) = contested_with_alphas_own(&db).await;
    // A disagreement of more than two shares a subject.
    db_exec(
        &db,
        "UPDATE memory.lines SET subject_key = 'retainer cap' WHERE line_id IN ($1, $2)",
        &[&shared, &private],
    )
    .await;
    let third: i64 = q1(
        &db,
        "INSERT INTO memory.lines (agent_id, page_slug, at, grade, text, state, contested_with, subject_key)
         VALUES ('*', 'retainer', '2026-04-15', 'agent', 'The retainer cap is 18,000 USD.', 'contested', $1,
                 'Retainer Cap')
         RETURNING line_id",
        &[&shared],
    )
    .await;
    let (m, core) = run(
        &db,
        rs! {
            rcall!("call_beta", search {"query": "retainer cap"}),
            says("Two caps.")
        },
    );
    done(&post(&core, "beta", "What is the cap?").await);
    let betas = result_of(&m.requests()[1].body, "call_beta");
    lacks! { &betas.to_string(); &format!("line:{private}") };
    for (line, rival) in [(shared, third), (third, shared)] {
        let hits = betas["hits"].as_array().unwrap();
        let hit = hits.iter().find(|h| h["ref"] == format!("line:{line}"));
        let hit = hit.unwrap_or_else(|| panic!("line:{line} in {betas}"));
        assert_eq!(hit["state"], "contested", "{hit}");
        assert_eq!(hit["contested_with"], format!("line:{rival}"), "{hit}");
    }
}

#[tokio::test]
async fn open_names_a_private_contested_partner_only_to_its_own_agent() {
    let db = alpha_db("talk_contested_private_open");
    let (shared, private) = contested_with_alphas_own(&db).await;
    let line = format!("line:{shared}");
    let (m, core) = run(
        &db,
        rs! {
            rcall!("call_alpha_line", open {"ref": &line}),
            rcall!("call_alpha_page", open {"ref": "page:retainer"}),
            says("Two caps."),
            rcall!("call_beta_line", open {"ref": &line}),
            rcall!("call_beta_page", open {"ref": "page:retainer"}),
            says("One cap.")
        },
    );
    done(&post(&core, "alpha", "What is the cap?").await);
    done(&post(&core, "beta", "What is the cap?").await);
    let requests = m.requests();
    let contested = format!("contested with line:{private}");

    let alphas = &requests[2].body;
    names_partner(&result_of(alphas, "call_alpha_line"), private, private);
    has! { &result_of(alphas, "call_alpha_page").to_string(); &contested };

    // Checked together, so one failure shows what each reading says.
    let betas = &requests[5].body;
    let opened = result_of(betas, "call_beta_line");
    let page = result_of(betas, "call_beta_page");
    lacks! { &format!("{opened}\n{page}"); &format!("line:{private}") };
    hides_partner(&opened, private);
}

/// A shared line replaced by one agent's private line: only that agent is told which line replaced it.
#[tokio::test]
async fn open_names_a_private_successor_only_to_its_own_agent() {
    let db = alpha_db("talk_private_successor_open");
    let (shared, private) = contested_with_alphas_own(&db).await;
    db_exec(
        &db,
        "UPDATE memory.lines SET state = CASE line_id WHEN $1 THEN 'replaced' ELSE 'current' END,
             replaced_by = CASE line_id WHEN $1 THEN $2::bigint END, contested_with = NULL
         WHERE line_id IN ($1, $2)",
        &[&shared, &private],
    )
    .await;
    let line = format!("line:{shared}");
    let (m, core) = run(
        &db,
        rs! {
            rcall!("call_alpha_line", open {"ref": &line}),
            rcall!("call_alpha_page", open {"ref": "page:retainer"}),
            says("Replaced."),
            rcall!("call_beta_line", open {"ref": &line}),
            rcall!("call_beta_page", open {"ref": "page:retainer"}),
            says("Replaced.")
        },
    );
    done(&post(&core, "alpha", "What is the cap?").await);
    done(&post(&core, "beta", "What is the cap?").await);
    let requests = m.requests();

    let alphas = &requests[2].body;
    let opened = result_of(alphas, "call_alpha_line");
    assert_eq!(opened["replaced_by"], format!("line:{private}"), "{opened}");
    has! { &result_of(alphas, "call_alpha_page").to_string(); &format!("replaced by line:{private}") };

    let betas = &requests[5].body;
    let opened = result_of(betas, "call_beta_line");
    let page = result_of(betas, "call_beta_page");
    assert_eq!(opened["state"], "replaced", "{opened}");
    has! { &page.to_string(); &format!("[line:{shared}]") };
    lacks! { &format!("{opened}\n{page}"); &format!("line:{private}") };
}
