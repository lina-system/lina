//! Contested facts in search and briefing (lina#152):
//! - `search` and the briefing carry the trusted side and its reason for a contested pair
//!   (filing `official` against a `secondary` article trusts the filing).
//! - A disagreement opens no to-do in `goals.todos`, on the person's own ground or elsewhere.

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
