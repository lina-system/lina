use super::*;
use lina_core::calculate::{Comparison, parse_quantity, rerun};
use uuid::Uuid;

#[tokio::test]
async fn calculate_returns_a_link_for_the_growth_in_the_answer() {
    let r = rs! {
        rcall!("call_growth", calculate {"operation": "cagr", "inputs": [
            {"value":"1", "unit":"\u{c5b5}\u{c6d0}", "period":"2022", "link":"message:current"},
            {"value":"12100", "unit":"\u{b9cc}\u{c6d0}", "period":"2024", "link":"message:current"}
        ]}), says("10% [calc:1]")
    };
    let (db, m, _core, _) = ask_ok(
        "calculate_growth",
        r,
        "Sales went from 1\u{c5b5}\u{c6d0} in 2022 to 12100\u{b9cc}\u{c6d0} in 2024. What was the annual growth rate?",
    )
    .await;
    let result = result_of(&m.requests()[1].body, "call_growth");
    assert_eq!(result["value"], "10", "{result}");
    assert_eq!(result["unit"], "%");
    assert_eq!(result["link"], "calc:1");
    let turn: Uuid = db_one(&db, "SELECT turn_id FROM talk.calculations").await;
    let store = store(&db).await;
    let alpha = AgentId::new("alpha");
    db_batch(
        &db,
        "UPDATE talk.calculations SET value = '99', unit = 'USD'",
    )
    .await;
    let calc = rerun(&store, &alpha, turn, "calc:1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!((calc.value.as_str(), calc.unit.as_str()), ("10", "%"));
    assert!(calc.inputs[0].sources.is_empty());
    assert_ne!(calc.inputs[0].link, "message:current");
    for (agent, id, link) in [
        ("beta", turn, "calc:1"),
        ("alpha", Uuid::nil(), "calc:1"),
        ("alpha", turn, "calc:2"),
        ("alpha", turn, "calc:01"),
    ] {
        assert!(
            rerun(&store, &AgentId::new(agent), id, link)
                .await
                .unwrap()
                .is_none()
        );
    }
    db_batch(
        &db,
        "UPDATE talk.messages SET forgotten_at = now() WHERE role = 'user'",
    )
    .await;
    assert!(
        rerun(&store, &alpha, turn, "calc:1")
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn refuses_missing_unknown_and_mismatched_links_without_a_row() {
    let input = json!({"value":"4", "unit":"USD", "period":"2024", "link":"message:current"});
    let attempt = |id, link: Option<&str>| {
        let mut second = input.clone();
        match link {
            Some(link) => second["link"] = json!(link),
            None => {
                second.as_object_mut().unwrap().remove("link");
            }
        }
        call1(
            id,
            "calculate",
            json!({"operation":"sum", "inputs":[input, second]}),
        )
    };
    let r = rs! {
        attempt("call_missing", None), attempt("call_bad", Some("tool:missing")),
        attempt("call_good", Some("message:current")), attempt("call_mismatch", Some("calc:1")),
        says("8 USD [calc:1]")
    };
    let (db, m, _core, _) = ask_ok("calculate_refused", r, "Add 4 USD and 4 USD for 2024.").await;
    let requests = m.requests();
    assert_eq!(result_of(&requests[3].body, "call_good")["value"], "8");
    for (i, id) in [(2, "call_bad"), (4, "call_mismatch")] {
        assert!(result_of(&requests[i].body, id)["error"].is_string());
    }
    assert_eq!(db_cnt(&db, "talk.calculations").await, 1);
}

#[tokio::test]
async fn a_repeated_read_keeps_the_original_source_until_it_is_deleted() {
    let text = "24 USD\nFiling date: 2024-02-29\nPeriod: 2021-01-01 to 2021-12-31\n";
    let r = rs! {
        rcall!("call_both", read {"path":"other.md;report.md"}),
        rcall!("call_again", read {"path":"report.md"}),
        rcall!("call_list", work_list {}),
        rcall!("call_sum", calculate {"operation":"sum", "inputs":[
            {"value":"24", "unit":"USD", "period":"2021", "link":"tool:call_again"},
            {"value":"0", "unit":"USD", "period":"unknown", "link":"tool:call_list"}
        ]}), says("24 USD [calc:1]")
    };
    let (db, _, _m, _core, frames) = ask_wd(
        "calculate_repeat",
        &[("other.md", text), ("report.md", text)],
        r,
        "Read both files, reread the report and add any outstanding work costs.",
    )
    .await;
    done(&frames);
    let row: Value = db_one(
        &db,
        "SELECT jsonb_build_array(s.source_id, to_char(s.read_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'))
         FROM memory.sources s JOIN talk.messages m USING (message_id)
         WHERE s.origin LIKE '%report.md' AND m.tool_call_id = 'call_both'",
    )
    .await;
    let store = store(&db).await;
    let agent = AgentId::new("alpha");
    let turn: Uuid = db_one(&db, "SELECT turn_id FROM talk.calculations").await;
    let calc = rerun(&store, &agent, turn, "calc:1")
        .await
        .unwrap()
        .unwrap();
    let [source] = calc.inputs[0].sources.as_slice() else {
        panic!("the second read must keep just the report")
    };
    assert_eq!(json!([source.source_id, source.read_at]), row);
    assert_eq!(source.published_on.as_deref(), Some("2024-02-29"));
    assert_eq!(source.period_start.as_deref(), Some("2021-01-01"));
    assert_eq!(source.period_end.as_deref(), Some("2021-12-31"));
    assert!(calc.inputs[1].sources.is_empty());
    db_batch(
        &db,
        "DELETE FROM memory.sources WHERE origin LIKE '%report.md'",
    )
    .await;
    assert!(
        rerun(&store, &agent, turn, "calc:1")
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn a_chained_calculation_keeps_each_source_and_loses_an_invalid_span() {
    let db = alpha_db("calculate_span");
    let dir = workdir(&db, "calculate_span");
    fs::write(
        dir.join("report.md"),
        "24 USD\nFiling date: 2024-02-29\nPeriod: 2021-01-01 to 2021-12-31\n",
    )
    .unwrap();
    fs::write(dir.join("note.md"), "8 USD\n").unwrap();
    let (open, gate) = std::sync::mpsc::channel();
    let r = rs! {
        rcall!("call_report", read {"path":"report.md"}),
        rcall!("call_note", read {"path":"note.md"}),
        Reply::GatedCalls(vec![call("call_sum", "calculate", json!({"operation":"sum", "inputs":[
            {"value":"24", "unit":"USD", "period":"2021", "link":"span:1"},
            {"value":"8", "unit":"USD", "period":"unknown", "link":"tool:call_note"}
        ]}))], gate),
        rcall!("call_ratio", calculate {"operation":"ratio", "inputs":[
            {"value":"32", "unit":"USD", "period":"unknown", "link":"calc:1"},
            {"value":"8", "unit":"USD", "period":"unknown", "link":"tool:call_note"}
        ]}), says("4 [calc:2]")
    };
    let (m, core) = run(&db, r);
    let store = store(&db).await;
    let agent = AgentId::new("alpha");
    let (frames, ()) = tokio::join!(
        say(
            &core,
            "Read the report and note, add the amounts and divide by the second."
        ),
        async {
            until_requests(&m, 3).await;
            store.scoped(&agent, async |tx| {
            tx.query_one("SELECT memory.add_span(source_id, 0, 6) FROM memory.sources WHERE origin LIKE '%report.md'", &[]).await?;
            Ok(())
        }).await.unwrap();
            open.send(()).unwrap();
        }
    );
    done(&frames);
    assert_eq!(result_of(&m.requests()[4].body, "call_ratio")["value"], "4");
    let turn: Uuid = db_one(
        &db,
        "SELECT turn_id FROM talk.calculations WHERE row_id = 2",
    )
    .await;
    let calc = rerun(&store, &agent, turn, "calc:2")
        .await
        .unwrap()
        .unwrap();
    let [report, note] = &calc.inputs[0].sources[..] else {
        panic!("missing sources")
    };
    assert_eq!(report.span_id, Some(1));
    assert_eq!(report.published_on.as_deref(), Some("2024-02-29"));
    assert_eq!(report.period_start.as_deref(), Some("2021-01-01"));
    assert_eq!(report.period_end.as_deref(), Some("2021-12-31"));
    assert!(
        note.published_on.is_none() && note.period_start.is_none() && note.period_end.is_none()
    );
    assert!(!note.read_at.is_empty() && !report.read_at.is_empty());
    assert_eq!(
        calc.inputs[1].sources.as_slice(),
        std::slice::from_ref(note)
    );
    assert_eq!(
        calc.compare_printed(&parse_quantity("4", "").unwrap()),
        Some(Comparison::Matched)
    );
    for edited in ["value = '31'", "value = '32', unit = 'EUR'"] {
        db_batch(
            &db,
            &format!("UPDATE talk.calculations SET {edited} WHERE row_id = 1"),
        )
        .await;
        assert!(
            rerun(&store, &agent, turn, "calc:2")
                .await
                .unwrap()
                .is_none()
        );
    }
    db_batch(
        &db,
        "UPDATE talk.calculations SET value = '32', unit = 'USD' WHERE row_id = 1",
    )
    .await;
    assert!(
        rerun(&store, &agent, turn, "calc:2")
            .await
            .unwrap()
            .is_some()
    );
    db_batch(&db, "UPDATE memory.spans SET sha256 = repeat('0', 64)").await;
    assert!(
        rerun(&store, &agent, turn, "calc:2")
            .await
            .unwrap()
            .is_none()
    );
}
