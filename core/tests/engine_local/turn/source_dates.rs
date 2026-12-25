use super::*;
use crate::{AgentId, Store};
use lina_core::store::StoreError;
use tokio_postgres::error::SqlState;

async fn evidence(
    store: &Store,
    agent: &str,
    span: i64,
) -> Result<(Vec<Value>, Option<Value>), StoreError> {
    store.scoped(&AgentId::new(agent), async |tx| {
        let dates = tx.query("SELECT jsonb_build_array(origin, published_on, period_start, period_end, read_at IS NOT NULL)
            FROM memory.sources ORDER BY origin", &[]).await?;
        let passage = tx.query_opt("SELECT jsonb_build_array(r.text, published_on, period_start, period_end, read_at IS NOT NULL)
            FROM memory.spans p JOIN memory.sources USING (source_id)
            CROSS JOIN LATERAL memory.read_span(p.span_id) r
            WHERE p.span_id = $1 AND r.state = 'ok'", &[&span]).await?;
        Ok((dates.iter().map(|r| r.get(0)).collect(), passage.map(|r| r.get(0))))
    }).await
}

#[tokio::test]
async fn a_repeated_read_keeps_one_set_of_document_dates_for_its_agent() {
    let c = TurnCtx::new("source_dates").await;
    let filing = "Filing date: 2024-02-29\n| Period | 2021-01-01 | 2021-12-31 |";
    let mut frames = vec![line_frame(json!({"type":"message", "id":"t1", "message":{
        "role":"assistant", "timestamp":1, "content":[
            {"type":"toolCall", "id":"f", "name":"read", "arguments":{"path":"report.md"}}
        ]
    }}))];
    for (source, text) in [
        ("report.md", filing),
        ("report.md", filing),
        ("plain.txt", "No dates in this document."),
        (
            "notes.md",
            "Updated: 2024-02-29\nPeriod: 2021-12-31 to 2021-01-01",
        ),
        (
            "article.html",
            r#"<meta property="article:published_time" content="2022-04-01T00:10:00+09:00">"#,
        ),
        (
            "table.md",
            "Published: 2023-02-29\nPeriod: 2020-01-01 to 2020-06-30",
        ),
    ] {
        frames.push(json!({"type":"read", "tool":"read", "call":"f", "kind":"file", "source":source, "text":text}));
    }
    frames.push(json!({"type":"line", "line":result_line("r1", "f", "read", false)}));
    frames.push(answer_frame("t2", Some(2), "Read."));
    c.post(&sending(&frames)).await;
    c.settled(1).await;

    let store = Store::connect(&c.database.app_dsn(), 1).await.unwrap();
    let span: i64 = store
        .scoped(&AgentId::new("alpha"), async |tx| {
            Ok(tx.query_one("SELECT memory.add_span(source_id, 0, 6) FROM memory.sources WHERE origin = 'report.md'", &[]).await?.get(0))
        })
        .await
        .unwrap();
    let (dates, passage) = evidence(&store, "alpha", span).await.unwrap();
    assert_eq!(
        passage,
        Some(json!([
            "Filing",
            "2024-02-29",
            "2021-01-01",
            "2021-12-31",
            true
        ]))
    );
    assert_eq!(
        dates,
        [
            json!(["article.html", "2022-04-01", null, null, true]),
            json!(["notes.md", null, null, null, true]),
            json!(["plain.txt", null, null, null, true]),
            json!(["report.md", "2024-02-29", "2021-01-01", "2021-12-31", true]),
            json!(["table.md", null, "2020-01-01", "2020-06-30", true]),
        ]
    );
    assert_eq!(
        evidence(&store, "beta", span).await.unwrap(),
        (vec![], None)
    );
    c.owner.batch_execute("CREATE POLICY withdrawn ON memory.sources AS RESTRICTIVE FOR SELECT TO lina_app USING (false)").await.unwrap();
    assert_eq!(
        evidence(&store, "alpha", span).await.unwrap(),
        (vec![], None)
    );
    c.owner
        .batch_execute("REVOKE SELECT ON memory.sources FROM lina_app")
        .await
        .unwrap();
    assert!(
        matches!(evidence(&store, "alpha", span).await, Err(StoreError::Postgres(e)) if e.code() == Some(&SqlState::INSUFFICIENT_PRIVILEGE))
    );
}

#[tokio::test]
async fn a_rendered_page_keeps_its_publication_date() {
    let c = TurnCtx::new("source_page_date").await;
    let frames = [
        line_frame(json!({"type":"message", "id":"t1", "message":{
            "role":"assistant", "timestamp":1, "content":[
                {"type":"toolCall", "id":"f", "name":"read", "arguments":{"path":"https://example.test/a"}}
            ]
        }})),
        json!({"type":"read", "tool":"read", "call":"f", "kind":"web_page", "source":"https://example.test/a",
            "text":"---\ntitle: Release\npublished: \"2026-05-02T09:00:00Z\"\n---\n\nThe release is out."}),
        json!({"type":"read", "tool":"read", "call":"f", "kind":"web_page", "source":"https://example.test/b",
            "text":"---\npublished: \"2026-05-03\"\n---\n\nAnother release is out."}),
        json!({"type":"line", "line":result_line("r1", "f", "read", false)}),
        answer_frame("t2", Some(2), "Read."),
    ];
    c.post(&sending(&frames)).await;
    c.settled(1).await;

    let store = Store::connect(&c.database.app_dsn(), 1).await.unwrap();
    let (dates, _) = evidence(&store, "alpha", 0).await.unwrap();
    assert_eq!(
        dates,
        [
            json!(["https://example.test/a", "2026-05-02", null, null, true]),
            json!(["https://example.test/b", "2026-05-03", null, null, true]),
        ]
    );
}

fn web_read(facts: Value) -> Vec<Value> {
    let mut frame = json!({"tool":"read", "call":"f"});
    let given = facts.as_object().unwrap().clone();
    frame.as_object_mut().unwrap().extend(given);
    vec![
        line_frame(json!({"type":"message", "id":"t1", "message":{
            "role":"assistant", "timestamp":1, "content":[
                {"type":"toolCall", "id":"f", "name":"read", "arguments":{"path":"https://example.test/old"}}
            ]
        }})),
        frame,
        json!({"type":"line", "line":result_line("r1", "f", "read", false)}),
        answer_frame("t2", Some(2), "Read."),
    ]
}

async fn rows(store: &Store, sql: &str) -> Vec<Value> {
    store
        .scoped(&AgentId::new("alpha"), async |tx| {
            Ok(tx.query(sql, &[]).await?.iter().map(|r| r.get(0)).collect())
        })
        .await
        .unwrap()
}

const READS: &str =
    "SELECT jsonb_build_array(address, final_url, outcome, code, http_status, retry_after_s,
        entries_total, source_id IS NOT NULL) FROM memory.source_reads ORDER BY read_id";

#[tokio::test]
async fn a_feed_gives_dates_to_entries_and_each_is_a_range_of_its_source() {
    let c = TurnCtx::new("source_feed").await;
    let head = "# 소식\n\nShowing 2 of 3 entries.\n\n";
    let dated = "## Dated\nPublished: 2026-06-01T23:30:00-08:00\n\n> It uses sk-invented0123456789abcdef. The release is out.";
    let edited = "## Edited\nUndated: the feed gives no publication date\nUpdated: 2026-06-15T12:00:00Z\n\n> The release is out.";
    let count = |text: &str| text.chars().count();
    let (first, second) = (count(head), count(head) + count(dated) + 7);
    // Not through the message, which the core masks on its own before the engine gets it.
    c.stand_in.next(&web_read(json!({
        "type":"read", "kind":"web_page", "source":"https://example.test/old", "final_url":"https://example.test/feed",
        "text": format!("{head}{dated}\n\n---\n\n{edited}\n\n---"),
        "feed":{"total":3, "entries":[
            {"key":"urn:1", "title":"Dated", "link":"https://example.test/1", "published":"2026-06-01T23:30:00-08:00",
                "start":first, "end":first + count(dated)},
            {"title":"Edited", "link":"https://example.test/2", "updated":"2026-06-15T12:00:00Z",
                "start":second, "end":second + count(edited)},
        ]}
    })));
    c.post("Read the news.").await;
    c.settled(1).await;

    let store = Store::connect(&c.database.app_dsn(), 1).await.unwrap();
    assert_eq!(
        rows(
            &store,
            "SELECT jsonb_build_array(origin, final_url, published_on) FROM memory.sources"
        )
        .await,
        [json!([
            "https://example.test/old",
            "https://example.test/feed",
            null
        ])]
    );
    let facts = "SELECT jsonb_build_array(entry_key, title, link, published_on,
            published_at = '2026-06-02T07:30:00Z', updated_at = '2026-06-15T12:00:00Z')
        FROM memory.source_entries ORDER BY n";
    assert_eq!(
        rows(&store, facts).await,
        [
            json!([
                "urn:1",
                "Dated",
                "https://example.test/1",
                "2026-06-01",
                true,
                null
            ]),
            json!([
                "https://example.test/2",
                "Edited",
                "https://example.test/2",
                null,
                null,
                true
            ]),
        ]
    );
    assert_eq!(
        rows(&store, READS).await,
        [json!([
            "https://example.test/old",
            "https://example.test/feed",
            "read",
            null,
            null,
            null,
            3,
            true
        ])]
    );

    let shown = rows(
        &store,
        "SELECT to_jsonb(substr(s.body, e.start_char + 1, e.end_char - e.start_char))
            FROM memory.source_entries e JOIN memory.sources s USING (source_id) ORDER BY e.n",
    )
    .await;
    let first = shown[0].as_str().unwrap();
    assert!(first.starts_with("## Dated\n") && first.ends_with("The release is out."));
    assert!(!first.contains("sk-invented"));
    assert_eq!(shown[1], json!(edited));
}

#[tokio::test]
async fn a_date_the_store_cannot_hold_costs_neither_the_entry_nor_the_read() {
    let c = TurnCtx::new("source_odd_dates").await;
    let dates = [
        ("2026-06-01T00:00:00+23:00", Some("2026-06-01"), false),
        ("+99999-06-01", None, false),
        ("15 Jun 99999 12:00:00 GMT", None, false),
        ("-999-01-01", None, false),
        ("00- 01- 01", None, false),
        ("000-01- 01", None, false),
        ("2016-12-31T23:59:60.999999999Z", Some("2016-12-31"), true),
        ("Mon, 15 Jun 2026 09:00:00 KST", Some("2026-06-15"), false),
    ];
    let (mut text, mut entries) = (String::new(), Vec::new());
    for (n, (date, ..)) in dates.iter().enumerate() {
        let start = text.chars().count();
        text += &format!("## Item {n}\nPublished: {date}");
        entries.push(json!({"key": n.to_string(), "title": format!("Item {n}"), "published": date, "updated": date,
            "start": start, "end": text.chars().count()}));
        text += "\n\n---\n\n";
    }
    let mut frames = web_read(json!({
        "type":"read", "kind":"web_page", "source":"https://example.test/old", "text": text,
        "feed":{"total": dates.len(), "entries": entries}
    }));
    frames.insert(2, json!({"type":"read", "tool":"read", "call":"f", "kind":"web_page", "source":"https://example.test/page",
        "text":"---\npublished: \"-999-01-01\"\n---\n\nA page."}));
    c.stand_in.next(&frames);
    c.post("Read the news.").await;
    c.settled(1).await;

    let store = Store::connect(&c.database.app_dsn(), 1).await.unwrap();
    let kept = "SELECT jsonb_build_array(published_on, published_at IS NOT NULL, updated_at IS NOT NULL) FROM memory.source_entries ORDER BY n";
    let expected = dates.map(|(_, day, time)| json!([day, time, time]));
    assert_eq!(rows(&store, kept).await, expected);
    let pages =
        "SELECT jsonb_build_array(origin, published_on) FROM memory.sources ORDER BY origin";
    assert_eq!(
        rows(&store, pages).await,
        [
            json!(["https://example.test/old", null]),
            json!(["https://example.test/page", null])
        ]
    );
    assert_eq!(rows(&store, READS).await.len(), 2);
    let marked = "SELECT to_jsonb(outside_tool) FROM talk.turns";
    assert_eq!(rows(&store, marked).await, [json!("read")]);
}

#[tokio::test]
async fn a_page_with_a_date_the_store_cannot_hold_is_kept_without_it() {
    let c = TurnCtx::new("source_odd_page_dates").await;
    let front = "---\npublished: \"000-01- 01\"\n---\n\nA page.";
    let meta = r#"<meta property="article:published_time" content="000-01- 01">A page."#;
    let mut frames = web_read(json!({
        "type":"read", "kind":"web_page", "source":"https://example.test/front", "text": front
    }));
    frames.insert(
        2,
        json!({"type":"read", "tool":"read", "call":"f", "kind":"web_page",
        "source":"https://example.test/meta", "text": meta}),
    );
    c.stand_in.next(&frames);
    c.post("Read the news.").await;
    c.settled(1).await;

    let store = Store::connect(&c.database.app_dsn(), 1).await.unwrap();
    let pages =
        "SELECT jsonb_build_array(origin, published_on) FROM memory.sources ORDER BY origin";
    assert_eq!(
        rows(&store, pages).await,
        [
            json!(["https://example.test/front", null]),
            json!(["https://example.test/meta", null])
        ]
    );
}

#[tokio::test]
async fn a_title_masked_only_on_its_own_stays_masked() {
    let c = TurnCtx::new("source_title_alone").await;
    let title = "password=hunter2secret&user=bob";
    let text = format!("## {title}\n\n> Words.");
    c.stand_in.next(&web_read(json!({
        "type":"read", "kind":"web_page", "source":"https://example.test/old", "text": text,
        "feed":{"total":1, "entries":[{"key":"urn:1", "title":title, "start":0, "end":text.chars().count()}]}
    })));
    c.post("Read the news.").await;
    c.settled(1).await;

    let store = Store::connect(&c.database.app_dsn(), 1).await.unwrap();
    let kept = rows(&store, "SELECT to_jsonb(title) FROM memory.source_entries").await;
    assert_eq!(kept.len(), 1);
    assert!(!kept[0].to_string().contains("hunter2secret"), "{kept:?}");
}

#[tokio::test]
async fn an_entrys_title_and_key_keep_nothing_its_text_hides() {
    let c = TurnCtx::new("source_title_mask").await;
    let title = "-----BEGIN PRIVATE KEY----- aW52ZW50ZWQ more";
    // The reader takes the tags out of a title and leaves the identifier as it is.
    let key = "<b>-----BEGIN PRIVATE KEY----- aW52ZW50ZWQ</b> more";
    let text = format!("## {title}\n\n> aW52ZW50ZWQ= -----END PRIVATE KEY-----");
    c.stand_in.next(&web_read(json!({
        "type":"read", "kind":"web_page", "source":"https://example.test/old", "text": text,
        "feed":{"total":1, "entries":[{"key":key, "title":title, "start":0, "end":text.chars().count()}]}
    })));
    c.post("Read the news.").await;
    c.settled(1).await;

    let store = Store::connect(&c.database.app_dsn(), 1).await.unwrap();
    let kept = "SELECT jsonb_build_array(e.title, e.entry_key, s.body) FROM memory.source_entries e JOIN memory.sources s USING (source_id)";
    let kept = rows(&store, kept).await;
    assert_eq!(kept.len(), 1);
    assert!(!kept[0].to_string().contains("aW52ZW50ZWQ"), "{kept:?}");
}

#[tokio::test]
async fn a_failed_read_is_kept_as_one_and_goes_with_its_forgotten_message() {
    let c = TurnCtx::new("source_failed_read").await;
    let mut frames = web_read(json!({
        "type":"read_failed", "source":"https://reader:invented@example.test/old", "final_url":"https://example.test/down",
        "code":"server_error", "status":503, "retry_after_s":120
    }));
    frames.insert(
        2,
        json!({"type":"read", "tool":"read", "call":"f", "kind":"web_page", "source":"https://example.test/blank", "text":""}),
    );
    c.stand_in.next(&frames);
    c.post("Read the news.").await;
    c.settled(1).await;

    let store = Store::connect(&c.database.app_dsn(), 1).await.unwrap();
    assert_eq!(
        rows(&store, READS).await,
        [
            json!([
                "https://***:***@example.test/old",
                "https://example.test/down",
                "failed",
                "server_error",
                503,
                120,
                null,
                false
            ]),
            json!([
                "https://example.test/blank",
                null,
                "empty",
                null,
                null,
                null,
                null,
                false
            ]),
        ]
    );
    let kept = "SELECT to_jsonb(count(*)) FROM memory.sources";
    assert_eq!(rows(&store, kept).await, [json!(0)]);

    // Only a message of a running turn can order it.
    c.owner
        .batch_execute(
            "WITH turn AS (INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
                SELECT gen_random_uuid(), agent_id, conversation_id, 'running', model, reasoning_effort FROM talk.turns
                RETURNING turn_id, agent_id, conversation_id)
            INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id, role, speaker, scope, content, content_sha256, ts)
                SELECT 'order', 'agent', agent_id, conversation_id::text, conversation_id::text, turn_id, 'user', 'owner', 'agent', 'Forget that.', 'x', now() FROM turn",
        )
        .await
        .unwrap();
    let forget = "SELECT to_jsonb(f.outcome) FROM talk.messages AS t, talk.messages AS o,
            LATERAL talk.forget_message(t.uid, o.message_id, 'owner') AS f
        WHERE t.role = 'tool' AND o.uid = 'order'";
    assert_eq!(rows(&store, forget).await, [json!("forgotten")]);
    assert_eq!(rows(&store, READS).await, Vec::<Value>::new());
}

#[tokio::test]
async fn a_second_tool_call_reading_the_same_file_sets_reread_at_and_links_the_source() {
    let c = TurnCtx::new("source_reread_calc").await;
    let filing = "24 USD\nFiling date: 2024-02-29\nPeriod: 2021-01-01 to 2021-12-31\n";
    let calc_args = json!({
        "operation": "sum",
        "inputs": [
            {"value": "24", "unit": "USD", "period": "2021", "link": "tool:f2"},
            {"value": "6", "unit": "USD", "period": "2021", "link": "message:current"}
        ]
    });
    let frames = json!([
        line_frame(json!({"type": "message", "id": "t1", "message": {
            "role": "assistant", "timestamp": 1, "content": [
                {"type": "toolCall", "id": "f1", "name": "read", "arguments": {"path": "report.md"}},
                {"type": "toolCall", "id": "f2", "name": "read", "arguments": {"path": "report.md"}},
                {"type": "toolCall", "id": "c1", "name": "calculate", "arguments": calc_args}
            ]
        }})),
        {"type": "read", "tool": "read", "call": "f1", "kind": "file", "source": "report.md", "text": filing},
        {"type": "line", "line": result_line("r1", "f1", "read", false)},
        {"type": "read", "tool": "read", "call": "f2", "kind": "file", "source": "report.md", "text": filing},
        {"type": "line", "line": result_line("r2", "f2", "read", false)},
        tool_call("c1", "calculate", calc_args),
        {"type": "line", "line": result_line("r3", "c1", "calculate", false)},
        answer_frame("t2", Some(2), "30 USD [calc:1]")
    ]);
    c.post(&awaiting(&frames)).await;
    c.settled(1).await;
    assert_eq!(c.answer("c1")["is_error"], json!(false));

    let store = Store::connect(&c.database.app_dsn(), 1).await.unwrap();
    let agent = AgentId::new("alpha");
    let (source_id, reread, turn): (i64, bool, Uuid) = store
        .scoped(&agent, async |tx| {
            let row = tx
                .query_one(
                    "SELECT source_id, reread_at IS NOT NULL, turn_id FROM memory.sources WHERE origin = 'report.md'",
                    &[],
                )
                .await?;
            Ok((row.get(0), row.get(1), row.get(2)))
        })
        .await
        .unwrap();
    assert!(reread, "a second read must record reread_at");
    let calc = lina_core::calculate::rerun(&store, &agent, turn, "calc:1")
        .await
        .unwrap()
        .unwrap();
    let [source] = calc.inputs[0].sources.as_slice() else {
        panic!("the second read must keep just the report");
    };
    assert_eq!(source.source_id, source_id);
    assert_eq!(source.published_on.as_deref(), Some("2024-02-29"));
}
