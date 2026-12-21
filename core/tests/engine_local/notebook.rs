use super::*;

const IDEA: &str = "Sort receipts by date";
const EXPECTED: &str = "Unsorted receipts: 1";

fn step(name: &str, args: Value, observed: Option<&str>) -> Vec<Value> {
    let mut frames = Vec::new();
    if let Some(text) = observed {
        let read = format!("read-{name}");
        frames.extend([
            line_frame(json!({"type":"message", "id":format!("start-{name}"), "message":{
                "role":"assistant", "timestamp":1, "content":[{"type":"toolCall", "id":read,
                    "name":"read", "arguments":{"path":"counts.txt"}}]}})),
            json!({"type":"read", "tool":"read", "call":read, "kind":"file", "source":"counts.txt", "text":text}),
            json!({"type":"line", "line":result_line(&format!("result-{name}"), &read, "read", false)}),
        ]);
    }
    frames.push(tool_call(name, "notebook", args));
    frames.push(json!({"type":"wait", "for":"tool_result"}));
    frames
}

fn result(c: &TurnCtx, name: &str) -> Value {
    let reply = c.answer(name);
    serde_json::from_str(reply["text"].as_str().unwrap()).unwrap()
}

async fn call(
    c: &TurnCtx,
    name: &str,
    request: &str,
    args: Value,
    observed: Option<&str>,
) -> Value {
    let mut frames = step(name, args, observed);
    frames.push(answer_frame(&format!("end-{name}"), None, "Checked."));
    c.stand_in.next(&frames);
    c.post(request).await;
    result(c, name)
}

async fn open(c: &TurnCtx, expected: &str) -> String {
    let result = call(
        c,
        "open",
        "Test sorting by date.",
        json!({"action":"open", "idea":IDEA, "expected":expected}),
        None,
    )
    .await;
    assert_eq!(result["verdict"], "open", "{result}");
    result["id"].as_str().unwrap().to_owned()
}

async fn read(c: &TurnCtx, suffix: &str) -> Value {
    let (status, body) =
        exchange(client().get(format!("{}/alpha/notebook{suffix}", c.core.agents))).await;
    assert_eq!(status, 200, "{body}");
    body
}

async fn keep_line(c: &TurnCtx, expected: &str, source: &str) -> Value {
    let id = open(c, expected).await;
    let attempt = call(
        c,
        "measure",
        "Record the count.",
        json!({"action":"try", "id":id, "method":"Count", "measured":expected}),
        Some(source),
    )
    .await;
    assert_eq!(attempt["verdict"], "open", "{attempt}");
    let kept = call(
        c,
        "keep",
        "Keep it.",
        json!({"action":"keep", "id":id}),
        None,
    )
    .await;
    assert_eq!(kept["verdict"], "kept", "{kept}");
    let detail = read(c, &format!("/{id}")).await;
    assert_eq!(detail["entry"]["expected"], expected);
    assert_eq!(detail["tries"][0]["measured"], expected);
    detail
}

#[tokio::test]
async fn notebook_preserves_prediction_indentation_and_trailing_spaces() {
    let c = TurnCtx::new("notebook_spaces").await;
    keep_line(&c, "  count: 1  ", "Header\n  count: 1  \nEnd").await;
}

#[tokio::test]
async fn notebook_keeps_the_original_span_of_a_crlf_line() {
    let c = TurnCtx::new("notebook_crlf").await;
    let prefix = "R\u{e9}sum\u{e9}\r\ncount: 10\r\nnot count: 1\r\n";
    let line = "count: 1";
    let source = format!("{prefix}{line}\r\n");
    let detail = keep_line(&c, line, &source).await;
    let span: i64 = detail["tries"][0]["span_id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let row = c
        .owner
        .query_one(
            "SELECT start_char, end_char FROM memory.spans WHERE span_id = $1",
            &[&span],
        )
        .await
        .unwrap();
    let start = i32::try_from(prefix.chars().count()).unwrap();
    assert_eq!(row.get::<_, i32>(0), start);
    let end = start + i32::try_from(line.chars().count()).unwrap();
    assert_eq!(row.get::<_, i32>(1), end);
}

#[tokio::test]
async fn notebook_accepts_an_unchanged_source_only_after_a_same_turn_reread() {
    let c = TurnCtx::new("notebook_reread").await;
    let id = open(&c, EXPECTED).await;
    let mut attempt = json!({"action":"try", "id":id, "method":"Count", "measured":EXPECTED});
    let mut frames = step("first", attempt.clone(), Some(EXPECTED));
    frames.extend(step("drop", json!({"action":"drop", "id":id}), None));
    frames.extend(step("reopen", json!({"action":"reopen", "id":id}), None));
    attempt["changed"] = json!("Use the revised parser");
    frames.extend(step("stale", attempt.clone(), None));
    frames.extend(step("reread", attempt.clone(), Some(EXPECTED)));
    frames.extend(step("duplicate", attempt, None));
    frames.extend(step("keep", json!({"action":"keep", "id":id}), None));
    frames.push(answer_frame("end", None, "Checked."));
    c.stand_in.next(&frames);
    c.post("Drop the first result and repeat the count.").await;

    assert_eq!(result(&c, "first")["verdict"], "open");
    assert_eq!(result(&c, "drop")["verdict"], "dropped");
    assert_eq!(result(&c, "reopen")["verdict"], "open");
    assert!(result(&c, "stale")["error"].is_string());
    assert_eq!(result(&c, "reread")["verdict"], "open");
    assert!(result(&c, "duplicate")["error"].is_string());
    assert_eq!(result(&c, "keep")["verdict"], "kept");
    let detail = read(&c, &format!("/{id}")).await;
    let tries = detail["tries"].as_array().unwrap();
    assert_eq!(tries.len(), 2);
    assert_eq!(tries[0]["turn_id"], tries[1]["turn_id"]);
    assert_eq!(tries[0]["source_id"], tries[1]["source_id"]);
    assert_eq!(tries[0]["span_id"], tries[1]["span_id"]);
    assert_eq!(tries[1]["measured"], EXPECTED);
    assert_eq!(tries[1]["changed"], "Use the revised parser");

    let source: i64 = tries[0]["source_id"].as_str().unwrap().parse().unwrap();
    c.owner
        .execute(
            "DELETE FROM memory.sources WHERE source_id = $1",
            &[&source],
        )
        .await
        .unwrap();
    let after = read(&c, &format!("/{id}")).await;
    assert_eq!(after["tries"], json!([]));
    assert_eq!(after["entry"]["verdict"], "open");
}

#[tokio::test]
async fn notebook_requires_a_fresh_match_after_a_drop_and_forgets_the_try_with_its_source() {
    let c = TurnCtx::new("notebook").await;
    skill_md(&c.core.home, "tidy", "tidy", "Tidies notes.");
    let skill = c.core.home.join("skills/tidy/SKILL.md");
    let original = fs::read(&skill).unwrap();
    let id = open(&c, EXPECTED).await;
    let path = format!("/{id}");
    let keep = json!({"action":"keep", "id":id});
    let attempt = json!({"action":"try", "id":id, "method":"Read the count", "measured":EXPECTED});
    let wrong = "Unsorted receipts: 10";
    let refused = call(
        &c,
        "partial",
        "Check the count.",
        attempt.clone(),
        Some(wrong),
    )
    .await;
    assert!(refused["error"].is_string(), "{refused}");
    let recorded = call(
        &c,
        "miss",
        "Record the result.",
        json!({"measured":wrong, "action":"try", "id":id, "method":"Count receipts"}),
        Some(wrong),
    )
    .await;
    assert_eq!(recorded["verdict"], "open", "{recorded}");
    let edit = call(
        &c,
        "edit",
        "Change the prediction.",
        json!({"action":"open", "idea":"sort   RECEIPTS by date", "expected":wrong}),
        None,
    )
    .await;
    assert!(edit["error"].is_string());
    assert!(call(&c, "missed", "Keep it.", keep.clone(), None).await["error"].is_string());
    let dropped = call(
        &c,
        "drop",
        "Drop sorting by date.",
        json!({"action":"drop", "id":id}),
        None,
    )
    .await;
    assert_eq!(dropped["verdict"], "dropped");
    let found = call(
        &c,
        "find",
        "Have we tried this?",
        json!({"action":"search", "query":"RECEIPTS"}),
        None,
    )
    .await;
    assert_eq!(found, json!({"entries":[dropped]}));
    assert_eq!(read(&c, "").await, found);
    let reopened = call(
        &c,
        "reopen",
        "Reopen that idea.",
        json!({"action":"reopen", "id":id}),
        None,
    )
    .await;
    assert_eq!(reopened["verdict"], "open");
    assert!(
        call(&c, "repeat", "Try again.", attempt.clone(), Some(EXPECTED)).await["error"]
            .is_string()
    );
    let changed = "The date parser now handles short years";
    let mut retry = attempt;
    retry["changed"] = json!(changed);
    let actual = format!("Totals\n{EXPECTED}\nEnd");
    assert_eq!(
        call(&c, "retry", "Use short years.", retry, Some(&actual)).await["verdict"],
        "open"
    );
    assert_eq!(
        call(&c, "keep", "Keep it.", keep.clone(), None).await["verdict"],
        "kept"
    );
    let detail = read(&c, &path).await;
    assert_eq!(detail["entry"]["expected"], EXPECTED);
    assert_eq!(detail["entry"]["verdict"], "kept");
    assert_eq!(detail["tries"][0]["measured"], wrong);
    let evidence = &detail["tries"][1];
    assert_eq!(evidence["changed"], changed);
    assert_eq!(evidence["measured"], EXPECTED);
    assert_eq!(evidence["source_kind"], "file");
    let src: i64 = evidence["source_id"].as_str().unwrap().parse().unwrap();
    let span: i64 = evidence["span_id"].as_str().unwrap().parse().unwrap();
    assert_eq!(
        c.scalar::<i64>(
            "SELECT source_id FROM memory.spans WHERE span_id = $1",
            &[&span]
        )
        .await,
        src
    );
    assert_eq!(c.scalar::<i64>("SELECT (SELECT count(*) FROM memory.standing_rules) + (SELECT count(*) FROM memory.lines)", &[]).await, 0);
    assert!(!c.core.home.join("library").exists());
    assert!(!c.core.home.join("toolbox").exists());
    assert_eq!(fs::read(&skill).unwrap(), original);
    assert_eq!(fs::read_dir(c.core.home.join("skills")).unwrap().count(), 1);
    c.owner
        .execute("DELETE FROM memory.sources WHERE source_id = $1", &[&src])
        .await
        .unwrap();
    let after = read(&c, &path).await;
    assert_eq!(after["entry"]["verdict"], "open");
    assert_eq!(after["tries"], json!([detail["tries"][0]]));
    assert!(!after.to_string().contains(changed));
    assert_eq!(
        c.scalar::<i64>(
            "SELECT count(*) FROM memory.notebook_tries WHERE changed IS NOT NULL",
            &[]
        )
        .await,
        0
    );
    assert_eq!(read(&c, "").await["entries"][0], after["entry"]);
    assert!(call(&c, "lost", "Keep it.", keep, None).await["error"].is_string());
}

#[tokio::test]
async fn notebook_rejects_credentials_and_unobserved_measurements() {
    let c = TurnCtx::new("notebook_private").await;
    let secret = format!("sk-{}", "a".repeat(32));
    let refused = call(
        &c,
        "unsafe",
        "Open another idea.",
        json!({"action":"open", "idea":secret, "expected":EXPECTED}),
        None,
    )
    .await;
    assert!(refused["error"].is_string() && !refused.to_string().contains(&secret));
    assert_eq!(read(&c, "").await, json!({"entries":[]}));
    let id = open(&c, EXPECTED).await;
    let invented = call(
        &c,
        "invented",
        "Count them.",
        json!({"action":"try", "id":id, "method":"Count", "measured":EXPECTED}),
        None,
    )
    .await;
    assert!(invented["error"].is_string());
    let refused = call(
        &c,
        "unsafe_method",
        "Record the try.",
        json!({"action":"try", "id":id, "method":secret, "measured":EXPECTED}),
        Some(EXPECTED),
    )
    .await;
    assert!(refused["error"].is_string() && !refused.to_string().contains(&secret));
    assert_eq!(read(&c, &format!("/{id}")).await["tries"], json!([]));
    assert_eq!(
        c.scalar::<i64>("SELECT count(*) FROM memory.notebook_tries", &[])
            .await,
        0
    );
}

#[tokio::test]
async fn notebook_review_inputs_keep_distinct_sessions_and_only_live_matching_spans() {
    use lina_core::store::{AgentId, Store};

    let c = TurnCtx::new("notebook_review").await;
    let store = Store::connect(&c.database.app_dsn(), 2).await.unwrap();
    let alpha = AgentId::new("alpha");
    let evidence = "SELECT t.conversation_id, n.idea, e.source_id, e.span_id
        FROM memory.notebook_entries n JOIN memory.notebook_evidence e ON e.entry_id = n.id
        JOIN talk.turns t ON t.turn_id = e.turn_id
        WHERE n.verdict = 'kept' AND e.matches ORDER BY n.idea";
    let inputs = async |agent: &AgentId| {
        store
            .scoped(agent, async |tx| Ok(tx.query(evidence, &[]).await?))
            .await
            .unwrap()
    };
    for (position, (idea, expected)) in [
        ("Group receipts", "Missing dates: 0"),
        ("Index manuals", "Missing titles: 0"),
    ]
    .into_iter()
    .enumerate()
    {
        let id: Uuid = c.scalar("INSERT INTO memory.notebook (agent_id, idea, expected) VALUES ('alpha', $1, $2) RETURNING id", &[&idea, &expected]).await;
        let seed = "WITH session AS (
            INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
            VALUES (gen_random_uuid(), 'alpha', 'goal', 'test') RETURNING conversation_id
        ), turn AS (
            INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
            SELECT gen_random_uuid(), 'alpha', conversation_id, 'complete', 'test', 'medium' FROM session RETURNING turn_id
        ), message AS (
            INSERT INTO talk.messages (uid, source, agent_id, role, content, content_sha256, turn_id)
            SELECT gen_random_uuid()::text, 'agent', 'alpha', 'tool', 'result', 'x', turn_id FROM turn RETURNING message_id, turn_id
        ) INSERT INTO memory.sources (agent_id, turn_id, message_id, kind, origin, sha256, bytes, body)
            SELECT 'alpha', turn_id, message_id, 'file', $1, encode(sha256(convert_to($2::text, 'UTF8')), 'hex'),
                octet_length($2::text), $2 FROM message RETURNING source_id";
        let source: i64 = c.scalar(seed, &[&idea, &expected]).await;
        let insert =
            "INSERT INTO memory.notebook_tries (entry_id, agent_id, turn_id, method, observed_at, span_id)
            SELECT $1, agent_id, turn_id, 'Count', read_at, memory.add_span(source_id, 0, char_length(body))
            FROM memory.sources WHERE source_id = $2";
        store
            .scoped(&alpha, async |tx| {
                Ok(tx.execute(insert, &[&id, &source]).await?)
            })
            .await
            .unwrap();
        assert_eq!(inputs(&alpha).await.len(), position);
        let kept = call(
            &c,
            &format!("keep-{position}"),
            "Keep this result.",
            json!({"action":"keep", "id":id}),
            None,
        )
        .await;
        assert_eq!(kept["verdict"], "kept", "{kept}");
        assert_eq!(inputs(&alpha).await.len(), position + 1);
    }
    let rows = inputs(&alpha).await;
    assert_ne!(rows[0].get::<_, Uuid>(0), rows[1].get::<_, Uuid>(0));
    assert_ne!(rows[0].get::<_, &str>(1), rows[1].get::<_, &str>(1));
    for column in [2, 3] {
        assert_ne!(rows[0].get::<_, i64>(column), rows[1].get::<_, i64>(column));
    }
    assert!(inputs(&AgentId::new("beta")).await.is_empty());
    let source = rows[0].get::<_, i64>(2);
    c.owner
        .execute(
            "DELETE FROM memory.sources WHERE source_id = $1",
            &[&source],
        )
        .await
        .unwrap();
    let remaining = inputs(&alpha).await;
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].get::<_, &str>(1), "Index manuals");
}
