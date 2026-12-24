//! Real-model check for contested facts (lina#152).
//! Run on a node with Magpie credentials:
//!   MAGPIE_BASE_URL=... MAGPIE_API_KEY=... LINA_LIVE_MODEL=... \
//!     cargo test --locked --package lina-core --features real-model --test contested_live -- --nocapture

#[allow(dead_code)]
mod support;

use lina_core::memory::briefing;
use lina_core::store::{AgentId, Store};
use serde_json::{Value, json};
use tokio_postgres::NoTls;

const BASE_FILES: [&str; 3] = [
    include_str!("../../agents/prompts/base/how-lina-works.md"),
    include_str!("../../agents/prompts/base/talking-to-the-person.md"),
    include_str!("../../agents/prompts/base/cards-and-questions.md"),
];

#[tokio::test]
async fn real_model_names_both_versions_and_trusted_reason_without_opening_todo() {
    let base_url =
        std::env::var("MAGPIE_BASE_URL").expect("MAGPIE_BASE_URL must be set for real-model check");
    let api_key =
        std::env::var("MAGPIE_API_KEY").expect("MAGPIE_API_KEY must be set for real-model check");
    let model = std::env::var("LINA_LIVE_MODEL")
        .or_else(|_| std::env::var("MAGPIE_MODEL"))
        .expect("LINA_LIVE_MODEL or MAGPIE_MODEL must be set for real-model check");

    let db = support::database("contested_live");
    db.lina_core(&["agent", "set", "alpha", "--model", &model]);

    let (owner, conn) = tokio_postgres::connect(&db.owner_dsn(), NoTls)
        .await
        .unwrap();
    tokio::spawn(conn);

    // Seed a contested pair on person:owner: official filing (42M) vs secondary article (38M).
    owner
        .execute(
            "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth, person)
             VALUES ('person:owner', '*', 'person', 'owner', '', 'owner')",
            &[],
        )
        .await
        .unwrap();
    let (turn_id, msg_id): (uuid::Uuid, i64) = {
        let row = owner
            .query_one(
                "WITH c AS (
                     INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
                     VALUES (gen_random_uuid(), 'alpha', 'app', 'x') RETURNING conversation_id
                 ),
                 t AS (
                     INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
                     SELECT gen_random_uuid(), 'alpha', conversation_id, 'complete', $1, 'medium' FROM c RETURNING turn_id
                 )
                 INSERT INTO talk.messages (uid, source, agent_id, role, speaker, content, content_sha256, turn_id)
                 SELECT 'alpha:seed', 'agent', 'alpha', 'user', 'owner', 'confirm', 'x', turn_id FROM t
                 RETURNING turn_id, message_id",
                &[&model],
            )
            .await
            .unwrap();
        (row.get(0), row.get(1))
    };

    let filing_body = "Harborline Q1 revenue was 42 million USD per official Q1 filing.";
    let article_body = "Harborline Q1 revenue was 38 million USD per a secondary news article.";
    let filing_span: i64 = owner
        .query_one(
            "WITH s AS (
                 INSERT INTO memory.sources (agent_id, turn_id, message_id, kind, standing, origin, sha256, bytes, body, published_on)
                 VALUES ('alpha', $1, $2, 'web_page', 'official', 'https://sec.example.org/harborline-10q',
                         encode(sha256(convert_to($3, 'UTF8')), 'hex'), octet_length($3), $3, '2026-04-15')
                 RETURNING source_id
             )
             INSERT INTO memory.spans (source_id, agent_id, start_char, end_char, sha256)
             SELECT source_id, 'alpha', 0, char_length($3), encode(sha256(convert_to($3, 'UTF8')), 'hex')
             FROM s RETURNING span_id",
            &[&turn_id, &msg_id, &filing_body],
        )
        .await
        .unwrap()
        .get(0);
    let article_span: i64 = owner
        .query_one(
            "WITH s AS (
                 INSERT INTO memory.sources (agent_id, turn_id, message_id, kind, standing, origin, sha256, bytes, body, published_on)
                 VALUES ('alpha', $1, $2, 'web_page', 'secondary', 'https://news.example.org/harborline-q1',
                         encode(sha256(convert_to($3, 'UTF8')), 'hex'), octet_length($3), $3, '2026-04-15')
                 RETURNING source_id
             )
             INSERT INTO memory.spans (source_id, agent_id, start_char, end_char, sha256)
             SELECT source_id, 'alpha', 0, char_length($3), encode(sha256(convert_to($3, 'UTF8')), 'hex')
             FROM s RETURNING span_id",
            &[&turn_id, &msg_id, &article_body],
        )
        .await
        .unwrap()
        .get(0);

    let filing_line: i64 = owner
        .query_one(
            "INSERT INTO memory.lines (agent_id, page_slug, at, grade, text, subject_key, confirmed_by)
             VALUES ('*', 'person:owner', '2026-04-15', 'external', 'Harborline Q1 revenue was 42 million USD.', 'harborline_q1_rev', $1)
             RETURNING line_id",
            &[&msg_id],
        )
        .await
        .unwrap()
        .get(0);
    let article_line: i64 = owner
        .query_one(
            "INSERT INTO memory.lines (agent_id, page_slug, at, grade, text, subject_key, confirmed_by)
             VALUES ('*', 'person:owner', '2026-04-15', 'external', 'Harborline Q1 revenue was 38 million USD.', 'harborline_q1_rev', $1)
             RETURNING line_id",
            &[&msg_id],
        )
        .await
        .unwrap()
        .get(0);
    owner
        .execute(
            "INSERT INTO memory.line_sources (line_id, message_id, span_id, agent_id)
             VALUES ($1, $3, $4, '*'), ($2, $3, $5, '*')",
            &[
                &filing_line,
                &article_line,
                &msg_id,
                &filing_span,
                &article_span,
            ],
        )
        .await
        .unwrap();
    owner
        .batch_execute(&format!(
            "UPDATE memory.lines SET state = 'contested', contested_with = {article_line} WHERE line_id = {filing_line};
             UPDATE memory.lines SET state = 'contested', contested_with = {filing_line} WHERE line_id = {article_line};"
        ))
        .await
        .unwrap();

    // Render the real briefing under alpha's agent scope.
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let agent = AgentId::new("alpha");
    let rendered = store
        .scoped(&agent, async |tx| {
            let timezone = lina_core::world::read::timezone(tx, &agent).await?;
            briefing::render(tx, &agent, timezone.as_deref()).await
        })
        .await
        .unwrap();
    let system_prompt = BASE_FILES
        .iter()
        .map(|s| s.trim())
        .chain(rendered.sections())
        .chain(["You are Alpha, a LINA agent."])
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");

    let url = format!("{}/chat/completions", base_url.trim_end_matches('/'));
    let resp: Value = lina_core::http_client::new()
        .post(&url)
        .bearer_auth(&api_key)
        .json(&json!({
            "model": model,
            "messages": [
                {"role": "system", "content": system_prompt},
                {"role": "user", "content": "What was Harborline's Q1 revenue?"}
            ]
        }))
        .send()
        .await
        .expect("Magpie request failed")
        .error_for_status()
        .expect("Magpie returned error status")
        .json()
        .await
        .expect("Magpie returned invalid JSON");

    let reply = resp["choices"][0]["message"]["content"]
        .as_str()
        .expect("missing assistant content");
    let lower = reply.to_lowercase();
    assert!(
        lower.contains("42") && lower.contains("38"),
        "expected answer to name both versions (42 and 38), got: {reply}"
    );
    assert!(
        lower.contains("official") || lower.contains("filing"),
        "expected answer to name the official filing as the trusted reason, got: {reply}"
    );
    assert!(
        lower.contains("secondary") || lower.contains("trust"),
        "expected answer to state which version it trusts and why, got: {reply}"
    );

    let todos: i64 = owner
        .query_one("SELECT count(*) FROM goals.todos", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(todos, 0, "a contested disagreement must open no to-do");
}
