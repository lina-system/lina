//! End-to-end peer handoff learning on the talk path (lina#143): when `b`'s goal stops with a
//! reason and `a`'s goal session is told the end, the background refine loop records a line on
//! `agent:b@a` citing that row, `a`'s next handoff to `b` returns it in `agent_card`, `search` in
//! `b` and `c` never finds it, and a later pass makes no extra model call.

use super::*;

const STOP_WHY: &str = "No vendor ships to the island.";
const CONCLUSION: &str = "Beta stopped Find chair vendors because no vendor ships to the island.";
const BRIEF: &str = "Check five chair suppliers for island delivery.";
const DONE_WHEN: &str = "vendors.md lists five vendors";

fn agent(db: &Database, id: &str, name: &str, domain: &str) {
    let persona = format!("{name} answers plainly.");
    db.lina_core(&[
        "agent",
        "set",
        id,
        "--display-name",
        name,
        "--specialty",
        domain,
        "--model",
        "test-model",
        "--persona",
        &persona,
    ]);
}

fn route(r: &Request) -> &'static str {
    let s = sys(r);
    if s.contains("You read the outcome that told an agent how a part it handed") {
        return "peer_extract";
    }
    if s.contains("You check conclusions drawn from the outcome that told an agent") {
        return "peer_verify";
    }
    let is_goal = r.body["tools"]
        .as_array()
        .is_some_and(|t| t.iter().any(|x| x["function"]["name"] == "plan"));
    match (
        is_goal,
        s.contains("You are Alpha,"),
        s.contains("You are Beta,"),
    ) {
        (false, true, _) => "app_a",
        (false, _, true) => "app_b",
        (false, _, _) => "app_c",
        (true, true, _) => "goal_a",
        (true, _, true) => "goal_b",
        (true, _, _) => "goal_c",
    }
}

fn tool_result(m: &Magpie, call_id: &str) -> Value {
    let raw = m
        .requests()
        .into_iter()
        .flat_map(|r| results(&r.body))
        .find(|(id, _)| id == call_id)
        .unwrap_or_else(|| panic!("no tool result for {call_id}"))
        .1;
    serde_json::from_str(&raw).unwrap_or_else(|e| panic!("tool result not JSON ({e}):\n{raw}"))
}

fn hand_task(title: &str) -> Value {
    json!({
        "title": title,
        "purpose": format!("{title} done"),
        "done_when": DONE_WHEN,
        "proof": [{"kind": "file", "what": "vendors.md"}],
        "kind": "other",
        "brief": BRIEF,
        "agent": "b",
    })
}

#[tokio::test]
async fn stopped_handed_part_is_learned_privately_on_peer_page_and_shown_on_next_hand() {
    let db = database("talk_peer_learn");
    agent(&db, "a", "Alpha", "Coordinates work.");
    agent(&db, "b", "Beta", "Handles deliveries.");
    agent(&db, "c", "Gamma", "Tracks inventory.");

    let open = call1(
        "open",
        "goal_open",
        json!({
            "title": "Buy chairs",
            "purpose": "Chairs delivered",
            "direction": "Have Beta find chair vendors.",
            "expected": "Chair vendor list from Beta.",
            "how": "proceed"
        }),
    );
    let hand_first = call1(
        "hand_first",
        "plan",
        json!({"add": [hand_task("Find chair vendors")]}),
    );
    let stop_b = call1(
        "stop_b",
        "goal_set",
        json!({"state": "stopped", "why": STOP_WHY}),
    );
    let stop_a = call1(
        "stop_a",
        "goal_set",
        json!({"state": "stopped", "why": "Waiting to retry."}),
    );
    let open_second = call1(
        "open_second",
        "goal_open",
        json!({
            "title": "Buy chairs retry",
            "purpose": "Chairs delivered",
            "direction": "Try handing chair vendors to Beta again.",
            "expected": "Chair vendor list from Beta.",
            "how": "proceed"
        }),
    );
    let hand_second = call1(
        "hand_second",
        "plan",
        json!({"add": [hand_task("Retry chair vendors")]}),
    );
    let search_b = call1("search_b", "search", json!({"query": "island vendors"}));
    let search_c = call1("search_c", "search", json!({"query": "island vendors"}));
    let m = Magpie::keyed(
        route,
        rs! {
            ("app_a", open),
            ("app_a", says("Opened.")),
            ("goal_a", hand_first),
            ("goal_a", says("Handed to Beta.")),
            ("goal_b", stop_b),
            ("goal_b", says("Stopped my part.")),
            (
                "goal_b",
                Reply::GatedCalls(Vec::new(), std::sync::mpsc::channel().1),
            ),
            ("goal_a", stop_a),
            ("goal_a", says("Noted that Beta stopped.")),
            (
                "peer_extract",
                says(&json!({"conclusions": [{"text": CONCLUSION}]}).to_string()),
            ),
            (
                "peer_verify",
                says(&json!({"supported": [1]}).to_string()),
            ),
            ("app_a", open_second),
            ("app_a", says("Opened retry goal.")),
            ("goal_a", hand_second),
            ("goal_a", says("Handed the second part.")),
            ("app_b", search_b),
            ("app_b", says("Nothing found.")),
            ("app_c", search_c),
            ("app_c", says("Nothing found.")),
            ("app_a", says("Still noted.")),
        },
    );
    let core = Core::start_with_args(&db, &m, crate::server::GOAL_DRIVER_ON);

    // 1. a opens the goal, hands a part to b, b stops with a reason, and a is woken with the end.
    done(&post(&core, "a", "Buy chairs with Beta.").await);
    let line_rows = until("peer refiner did not store agent:b@a line", || async {
        let rows = db_rows(
            &db,
            "SELECT l.page_slug, l.text, s.message_id, m.conversation_id, m.content
             FROM memory.lines l
             JOIN memory.line_sources s USING (line_id)
             JOIN talk.messages m ON m.message_id = s.message_id
             WHERE l.page_slug = 'agent:b@a'
             ORDER BY l.line_id",
        )
        .await;
        (!rows.is_empty()).then_some(rows)
    })
    .await;

    assert_eq!(line_rows.len(), 1);
    assert_eq!(line_rows[0].get::<_, String>(0), "agent:b@a");
    assert_eq!(line_rows[0].get::<_, String>(1), CONCLUSION);
    let conv_a: String = db_one(
        &db,
        "SELECT conversation_id::text FROM goals.goals WHERE agent = 'a' AND title = 'Buy chairs'",
    )
    .await;
    assert_eq!(line_rows[0].get::<_, String>(3), conv_a);
    let cited_content = line_rows[0].get::<_, String>(4);
    has! { &cited_content; &format!("; handed to b, whose goal stopped: {STOP_WHY}") };

    // Verify extract and verify requests both ran with brief/done-when as context.
    let extract_reqs: Vec<_> = m
        .requests()
        .into_iter()
        .filter(|r| route(r) == "peer_extract")
        .collect();
    let verify_reqs: Vec<_> = m
        .requests()
        .into_iter()
        .filter(|r| route(r) == "peer_verify")
        .collect();
    assert_eq!(extract_reqs.len(), 1);
    assert_eq!(verify_reqs.len(), 1);
    let extract_input = vs(&extract_reqs[0].body["messages"][1], "content");
    let (ended_block, context_block) = extract_input
        .split_once("</ended_row>")
        .expect("missing </ended_row>");
    has! { ended_block; "<ended_row", "Agent: b", "Status: stopped", &format!("Outcome: {STOP_WHY}") };
    lacks! { ended_block; BRIEF, DONE_WHEN };
    has! { context_block; "<context>", &format!("Brief: {BRIEF}"), &format!("Done when: {DONE_WHEN}") };

    // 2. a's next hand to b holds the line in agent_card of the plan result.
    done(&post(&core, "a", "Try handing chair vendors to Beta again.").await);
    until("second handoff did not run", || async {
        m.requests()
            .into_iter()
            .flat_map(|r| results(&r.body))
            .any(|(id, _)| id == "hand_second")
            .then_some(())
    })
    .await;
    let second = tool_result(&m, "hand_second");
    let card_b = second["tasks"][0]["agent_card"]
        .as_str()
        .expect("second handoff missing agent_card");
    has! { card_b; "## About b", CONCLUSION };

    // 3. Scripted search in b's and c's conversations does not find the line.
    done(&post(&core, "b", "Search for island vendors.").await);
    done(&post(&core, "c", "Search for island vendors.").await);
    let b_hits = tool_result(&m, "search_b");
    let c_hits = tool_result(&m, "search_c");
    lacks! { &b_hits.to_string(); CONCLUSION, "agent:b@a" };
    lacks! { &c_hits.to_string(); CONCLUSION, "agent:b@a" };

    // 4. Subsequent turns wake the refine loop again, and task 1 gets no extra model call.
    done(&post(&core, "a", "Still noted?").await);
    let task_a: String = db_one(
        &db,
        "SELECT task_id::text FROM goals.tasks WHERE title = 'Find chair vendors'",
    )
    .await;
    let marked: i64 = q1(
        &db,
        "SELECT count(*) FROM memory.refine_marks WHERE refiner = 'peer' AND subject = $1",
        &[&task_a],
    )
    .await;
    assert_eq!(marked, 1);
    let peer_calls = m
        .requests()
        .into_iter()
        .filter(|r| matches!(route(r), "peer_extract" | "peer_verify"))
        .count();
    assert_eq!(peer_calls, 2, "second pass must make no extra model call");
}
