use super::*;
use crate::{AgentId, Store};
use lina_core::figures::{CheckStatus, FigureKind, for_turn};

#[tokio::test]
async fn checks_figures_on_turn_completion_and_carries_unlinked_to_next_turn() {
    let c = TurnCtx::new("figure_checks").await;
    let filing =
        "Revenue: 125,000,000\u{c6d0}\nFiling date: 2024-02-29\nPeriod: 2021-01-01 to 2021-12-31\n";

    // Turn 1: reads a file (creating a source with three times), links one figure to tool:f1 and leaves 777 USD unlinked.
    let turn1_frames = json!([
        line_frame(json!({"type": "message", "id": "t1", "message": {
            "role": "assistant", "timestamp": 1, "content": [
                {"type": "toolCall", "id": "f1", "name": "read", "arguments": {"path": "report.md"}}
            ]
        }})),
        {"type": "read", "tool": "read", "call": "f1", "kind": "file", "source": "report.md", "text": filing},
        {"type": "line", "line": result_line("r1", "f1", "read", false)},
        answer_frame("t2", Some(2), "Source had 1.2\u{c5b5}\u{c6d0} [tool:f1] and unlinked 777 USD.")
    ]);
    c.post(&awaiting(&turn1_frames)).await;
    let settled1 = c.settled(1).await;
    let turn1_id = settled1[0].0;

    let store = Store::connect(&c.database.app_dsn(), 1).await.unwrap();
    let agent = AgentId::new("alpha");
    let checks1 = for_turn(&store, &agent, turn1_id).await.unwrap();
    assert_eq!(checks1.len(), 2, "{checks1:?}");
    assert_eq!(checks1[0].kind, FigureKind::Data);
    assert_eq!(checks1[0].status, CheckStatus::Rounded);
    assert_eq!(checks1[0].published_on.as_deref(), Some("2024-02-29"));
    assert_eq!(checks1[0].period_start.as_deref(), Some("2021-01-01"));
    assert_eq!(checks1[0].period_end.as_deref(), Some("2021-12-31"));
    assert!(checks1[0].read_at.is_some());
    assert_eq!(checks1[1].figure, "777 USD");
    assert_eq!(checks1[1].status, CheckStatus::Unlinked);

    // Create span:1 on the report.md source so Turn 2 can open it.
    let span_id: i64 = store
        .scoped(&agent, async |tx| {
            let row = tx
                .query_one(
                    "SELECT memory.add_span(source_id, 0, 21) FROM memory.sources WHERE origin = 'report.md'",
                    &[],
                )
                .await?;
            Ok(row.get(0))
        })
        .await
        .unwrap();
    assert_eq!(span_id, 1);

    // Turn 2: opens span:1, runs calculate (10 + 5 = 15 USD -> calc:1), and emits linked, fuzzy, forged-status, and unlinked figures.
    let calc_args = json!({
        "operation": "sum",
        "inputs": [
            {"value": "10", "unit": "USD", "period": "2021", "link": "message:current"},
            {"value": "5", "unit": "USD", "period": "2021", "link": "message:current"}
        ]
    });
    let answer2 = "\
Rounded 1.2\u{c5b5}\u{c6d0} [span:1], \
fuzzy 1.25\u{c5b5}\u{c6d0} [span:12], \
missing 9.9\u{c5b5}\u{c6d0} [span:1], \
far 1.25\u{c5b5}\u{c6d0} [span:9999], \
calc ok 15 USD [calc:1], \
calc bad 99 USD [calc:1] [matched], \
calc none 5 USD [calc:99], \
and code `888 USD`.";
    let turn2_frames = json!([
        line_frame(json!({"type": "message", "id": "t3", "message": {
            "role": "assistant", "timestamp": 3, "content": [
                {"type": "toolCall", "id": "o1", "name": "open", "arguments": {"ref": "span:1"}},
                {"type": "toolCall", "id": "c1", "name": "calculate", "arguments": calc_args}
            ]
        }})),
        tool_call("o1", "open", json!({"ref": "span:1"})),
        {"type": "line", "line": result_line("r2", "o1", "open", false)},
        tool_call("c1", "calculate", calc_args),
        {"type": "line", "line": result_line("r3", "c1", "calculate", false)},
        answer_frame("t4", Some(4), answer2)
    ]);
    c.post(&awaiting(&turn2_frames)).await;
    let settled2 = c.settled(2).await;
    let turn2_id = settled2[1].0;
    assert_eq!(c.answer("o1")["is_error"], json!(false));
    assert_eq!(c.answer("c1")["is_error"], json!(false));

    // Verify Turn 2 received Turn 1's unlinked figure as <external-data> notes, and it is not in history.
    let says = c.of("say");
    assert_eq!(says.len(), 2, "{says:?}");
    let notes2 = says[1]["notes"].as_str().unwrap_or_default();
    assert!(
        notes2.contains("<external-data>") && notes2.contains("777 USD"),
        "expected unlinked 777 USD in turn 2 notes: {notes2}"
    );

    let checks2 = for_turn(&store, &agent, turn2_id).await.unwrap();
    assert_eq!(checks2.len(), 7, "{checks2:?}");

    // 0: 1.2eok [span:1] -> passage rounded + three times
    assert_eq!(checks2[0].kind, FigureKind::Passage);
    assert_eq!(checks2[0].status, CheckStatus::Rounded);
    assert_eq!(checks2[0].resolved_link.as_deref(), Some("span:1"));
    assert_eq!(checks2[0].published_on.as_deref(), Some("2024-02-29"));
    assert_eq!(checks2[0].period_start.as_deref(), Some("2021-01-01"));
    assert_eq!(checks2[0].period_end.as_deref(), Some("2021-12-31"));
    assert!(checks2[0].read_at.is_some());

    // 1: 1.25eok [span:12] -> fuzzy bound to span:1 (distance 1 <= 2) -> matched
    assert_eq!(checks2[1].kind, FigureKind::Passage);
    assert_eq!(checks2[1].status, CheckStatus::Matched);
    assert_eq!(checks2[1].link.as_deref(), Some("span:12"));
    assert_eq!(checks2[1].resolved_link.as_deref(), Some("span:1"));

    // 2: 9.9eok [span:1] -> passage not_found (never differs)
    assert_eq!(checks2[2].kind, FigureKind::Passage);
    assert_eq!(checks2[2].status, CheckStatus::NotFound);
    assert!(checks2[2].answer_value.is_some());
    assert!(checks2[2].reason.is_some());

    // 3: 1.25eok [span:9999] -> distance > 2 -> unlinked
    assert_eq!(checks2[3].kind, FigureKind::Passage);
    assert_eq!(checks2[3].status, CheckStatus::Unlinked);
    assert!(checks2[3].resolved_link.is_none());

    // 4: 15 USD [calc:1] -> calculated matched
    assert_eq!(checks2[4].kind, FigureKind::Calculated);
    assert_eq!(checks2[4].status, CheckStatus::Matched);

    // 5: 99 USD [calc:1] [matched] -> model text cannot set status -> calculated differs
    assert_eq!(checks2[5].kind, FigureKind::Calculated);
    assert_eq!(checks2[5].status, CheckStatus::Differs);
    assert_eq!(checks2[5].answer_value.as_deref(), Some("99 USD"));
    assert_eq!(checks2[5].source_value.as_deref(), Some("15 USD"));
    assert!(checks2[5].reason.is_some());

    // 6: 5 USD [calc:99] -> no calculation row -> calculated unlinked
    assert_eq!(checks2[6].kind, FigureKind::Calculated);
    assert_eq!(checks2[6].status, CheckStatus::Unlinked);

    // Check statuses are never shown on screen (history contains no check metadata or unlinked data notes).
    let hist_text = c.history().await.to_string();
    for hidden in ["figure_checks", "not_found", "differs", "unlinked"] {
        assert!(
            !hist_text.contains(hidden),
            "check metadata {hidden} leaked to history: {hist_text}"
        );
    }

    // Turn 3: receives Turn 2's unlinked figures once, and does NOT repeat Turn 1's 777 USD.
    c.post(&replying("t5")).await;
    c.settled(3).await;
    let says3 = c.of("say");
    assert_eq!(says3.len(), 3, "{says3:?}");
    let notes3 = says3[2]["notes"].as_str().unwrap_or_default();
    assert!(
        notes3.contains("span:9999") && notes3.contains("calc:99"),
        "expected turn 2 unlinked figures in turn 3 notes: {notes3}"
    );
    assert!(
        !notes3.contains("777 USD"),
        "turn 1 unlinked figure should not repeat: {notes3}"
    );
}
