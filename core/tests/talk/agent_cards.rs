//! Self cards in briefings, peer cards in `plan` handoffs, and handing-agent cards in linked goal digests (lina#142).

use lina_core::memory::briefing;

use super::*;

const LINE_B: &str = "Beta delivers boxes before noon.";
const LINE_B_FROM_A: &str = "Alpha noted Beta double-checks dock codes.";
const LINE_A: &str = "Alpha keeps the shared dispatch calendar.";
const LINE_UPPER_B: &str = "Uppercase B is a separate agent page.";
const FIXED_RULE: &str = "Name the dock number first.";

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

async fn seed_agent_page(own: &Client, slug: &str, owner_id: &str, title: &str, compiled: &str) {
    let sql = "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth)
        VALUES ($1, $2, 'agent', $3, $4)
        ON CONFLICT (slug) DO UPDATE SET compiled_truth = excluded.compiled_truth";
    own.execute(sql, &[&slug, &owner_id, &title, &compiled])
        .await
        .unwrap();
}

async fn seed_line(own: &Client, slug: &str, at: &str, text: &str) -> i64 {
    let sql = "INSERT INTO memory.lines (agent_id, page_slug, at, grade, text)
        SELECT agent_id, slug, $2::text::date, 'agent', $3 FROM memory.pages WHERE slug = $1
        RETURNING line_id";
    own.query_one(sql, &[&slug, &at, &text])
        .await
        .unwrap()
        .get(0)
}

async fn seed_rule(own: &Client, stmt: &str) {
    let sql = "INSERT INTO memory.standing_rules (rule_id, version, kind, scope, agent_id, statement, source_uid, said_at, recorded_by, status)
        VALUES (gen_random_uuid(), 1, 'conduct', 'all', '*', $1, 'told', '2026-12-21 12:00+00'::timestamptz, 'agent:a', 'active')";
    own.execute(sql, &[&stmt]).await.unwrap();
}

fn route(r: &Request) -> &'static str {
    let is_goal = r.body["tools"]
        .as_array()
        .is_some_and(|t| t.iter().any(|x| x["function"]["name"] == "plan"));
    match (is_goal, sys(r).contains("You are Alpha,")) {
        (false, _) => "app",
        (true, true) => "goal_a",
        (true, false) => "goal_b",
    }
}

fn user_text(r: &Request) -> String {
    arr(&r.body["messages"])
        .iter()
        .filter(|m| m["role"] == "user")
        .map(text_of)
        .collect::<Vec<_>>()
        .join("\n")
}

fn plan_result(m: &Magpie, call_id: &str) -> Value {
    let raw = m
        .requests()
        .into_iter()
        .flat_map(|r| results(&r.body))
        .find(|(id, _)| id == call_id)
        .unwrap_or_else(|| panic!("no tool result for {call_id}"))
        .1;
    assert!(
        !raw.contains("<lina-saved-result>"),
        "plan result was truncated:\n{raw}"
    );
    serde_json::from_str(&raw).unwrap_or_else(|e| panic!("plan result not JSON ({e}):\n{raw}"))
}

fn hand_task(title: &str, doer: &str) -> Value {
    json!({
        "title": title,
        "purpose": format!("{title} done"),
        "done_when": format!("{title} confirmed"),
        "proof": [{"kind": "file", "what": "the receipt"}],
        "kind": "other",
        "brief": format!("{title}."),
        "agent": doer,
    })
}

#[tokio::test]
async fn self_card_plan_handoff_and_taker_goal_session() {
    let db = database("talk_agent_cards");
    agent(&db, "a", "Alpha", "Keeps the calendar.");
    agent(&db, "b", "Beta", "Handles deliveries.");
    agent(&db, "c", "Gamma", "Tracks inventory.");
    let own = owner(&db).await;

    seed_agent_page(&own, "agent:b", "*", "b", "").await;
    let b_line = seed_line(&own, "agent:b", "2026-12-20", LINE_B).await;
    seed_agent_page(&own, "agent:b@a", "a", "b", "").await;
    seed_line(&own, "agent:b@a", "2026-12-20", LINE_B_FROM_A).await;
    seed_agent_page(&own, "agent:a", "*", "a", "").await;
    seed_line(&own, "agent:a", "2026-12-20", LINE_A).await;
    seed_agent_page(&own, "agent:B", "*", "B", "").await;
    seed_line(&own, "agent:B", "2026-12-20", LINE_UPPER_B).await;

    let open = call1(
        "open",
        "goal_open",
        json!({
            "title": "Move the boxes",
            "purpose": "Boxes delivered",
            "direction": "Have Beta deliver the boxes.",
            "expected": "Boxes delivered by Beta.",
            "how": "proceed"
        }),
    );
    let hand = call1(
        "hand",
        "plan",
        json!({"add": [hand_task("Deliver the boxes", "b")]}),
    );
    let m = Magpie::keyed(
        route,
        rs! {
            ("app", says("Hello from Beta.")),
            ("app", says("Hello from Gamma.")),
            ("app", open),
            ("app", says("Opened.")),
            ("goal_a", hand),
            ("goal_a", says("Handed to Beta.")),
            ("goal_b", says("Taking the part.")),
            ("goal_b", says("Still on it.")),
            ("app", says("Noted.")),
        },
    );
    let core = Core::start(&db, &m);

    // 1. b's new conversation holds agent:b in its self card before who b is, not agent:b@a or agent:B.
    done(&post(&core, "b", "hi").await);
    let b_sys = sys(&m.requests()[0]).to_owned();
    let self_pos = b_sys
        .find("## About you\n")
        .expect("missing self card for b");
    let who_pos = b_sys.find("You are Beta, a LINA agent.").unwrap();
    assert!(
        self_pos < who_pos,
        "self card must precede identity:\n{b_sys}"
    );
    has! { &b_sys[self_pos..who_pos]; LINE_B };
    lacks! { &b_sys; LINE_B_FROM_A, LINE_UPPER_B };
    let b_receipt: i64 = q1(
        &db,
        "SELECT count(*) FROM memory.reads WHERE agent_id = 'b' AND via = 'briefing' AND line_id = $1",
        &[&b_line],
    )
    .await;
    assert_eq!(b_receipt, 1, "self card line must record briefing receipt");

    // 2. c has no line about itself: no self card, byte for byte identical to base + identity + others + persona.
    done(&post(&core, "c", "hi").await);
    let c_sys = sys(&m.requests()[1]).to_owned();
    lacks! { &c_sys; "## About you", "What you know of the person" };
    let expected_c = [
        base(),
        "You are Gamma, a LINA agent.\nYour domain: Tracks inventory.".to_owned(),
        "The other LINA agents, with the id the tools take for each:\n- Alpha, id a: Keeps the calendar.\n- Beta, id b: Handles deliveries.".to_owned(),
        "Gamma answers plainly.".to_owned(),
    ]
    .join("\n\n");
    assert_eq!(c_sys, expected_c);

    // 3. a opens a goal and hands a part to b via plan; tool result holds both lines; a's stored prompt is unchanged.
    done(&post(&core, "a", "Move the boxes.").await);
    let goal_a: String = db_one(
        &db,
        "SELECT goal_id::text FROM goals.goals WHERE agent = 'a'",
    )
    .await;
    let stored_a_before: String = db_one(
        &db,
        "SELECT system_prompt FROM talk.conversations WHERE agent_id = 'a' AND kind = 'goal'",
    )
    .await;
    done(&reply_to(&core, &goal_a, "Have Beta deliver the boxes.").await);
    let stored_a_after: String = db_one(
        &db,
        "SELECT system_prompt FROM talk.conversations WHERE agent_id = 'a' AND kind = 'goal'",
    )
    .await;
    assert_eq!(
        stored_a_before, stored_a_after,
        "plan handoff must not modify a's stored system prompt"
    );
    let planned = plan_result(&m, "hand");
    let card_b = planned["tasks"][0]["agent_card"]
        .as_str()
        .expect("plan result missing agent_card");
    has! { card_b; "## About b", LINE_B, LINE_B_FROM_A };

    // 4. First request of b's linked goal session holds agent:a and names a as the handing agent.
    let goal_b: String = db_one(
        &db,
        "SELECT goal_id::text FROM goals.goals WHERE agent = 'b' AND task_id IS NOT NULL",
    )
    .await;
    let before_b_goal = m.requests().len();
    done(&reply_to(&core, &goal_b, "Go ahead.").await);
    let first_b_goal = &m.requests()[before_b_goal];
    assert_eq!(route(first_b_goal), "goal_b");
    let first_digest = user_text(first_b_goal);
    has! { &first_digest; "Handed by: Alpha, id a", "## About a", LINE_A };

    // 5. Re-rendering b's goal session because fixed rules changed still holds the handing agent's card.
    seed_rule(&own, FIXED_RULE).await;
    let before_b_again = m.requests().len();
    done(&reply_to(&core, &goal_b, "Status?").await);
    let second_b_goal = &m.requests()[before_b_again];
    has! { sys(second_b_goal); "## The person's fixed rules", FIXED_RULE };
    let second_digest = user_text(second_b_goal);
    has! { &second_digest; "Handed by: Alpha, id a", "## About a", LINE_A };

    // 6. Withdrawing agent:b's line triggers briefing::fresh and drops the self card on b's next turn.
    own.execute(
        "UPDATE memory.lines SET state = 'ended', ended_at = now(), end_reason = 'forgotten' WHERE line_id = $1",
        &[&b_line],
    )
    .await
    .unwrap();
    let before_b_after = m.requests().len();
    done(&post(&core, "b", "still there?").await);
    let reqs = m.requests();
    let b_sys_after = sys(&reqs[before_b_after]);
    lacks! { b_sys_after; "## About you", LINE_B };
}

#[tokio::test]
async fn agent_card_caps_and_two_handed_parts_return_both_whole() {
    let db = database("talk_agent_cards_caps");
    agent(&db, "a", "Alpha", "Coordinates work.");
    agent(&db, "b", "Beta", "Handles deliveries.");
    agent(&db, "d", "Delta", "Books rooms.");
    let own = owner(&db).await;

    // Seed shared pages with compiled_truth > cap and many lines so both caps are exercised.
    let long_compiled = (0..30)
        .map(|i| format!("Compiled fact {i:02}: keeps a steady written schedule."))
        .collect::<Vec<_>>()
        .join("\n");
    seed_agent_page(&own, "agent:b", "*", "b", &long_compiled).await;
    seed_agent_page(&own, "agent:b@a", "a", "b", "").await;
    seed_agent_page(&own, "agent:d", "*", "d", "").await;
    seed_agent_page(&own, "agent:d@a", "a", "d", "").await;
    for i in 0..40 {
        let day = format!("2026-11-{:02}", (i % 28) + 1);
        seed_line(
            &own,
            "agent:b",
            &day,
            &format!("Shared note {i:02} about Beta: {}", "s".repeat(60)),
        )
        .await;
        seed_line(
            &own,
            "agent:b@a",
            &day,
            &format!("Private note {i:02} about Beta: {}", "p".repeat(80)),
        )
        .await;
        seed_line(
            &own,
            "agent:d",
            &day,
            &format!("Shared note {i:02} about Delta: {}", "x".repeat(60)),
        )
        .await;
        seed_line(
            &own,
            "agent:d@a",
            &day,
            &format!("Private note {i:02} about Delta: {}", "y".repeat(80)),
        )
        .await;
    }

    // Check shared-only card cap (<= 800) and self card cap (<= 2,000) directly against the store.
    let store = Store::connect(&db.app_dsn(), 2).await.unwrap();
    let (a_id, b_id, d_id) = (AgentId::new("a"), AgentId::new("b"), AgentId::new("d"));
    let self_b = store
        .scoped(&b_id, async |tx| {
            briefing::agent_card(tx, &b_id, &b_id).await
        })
        .await
        .unwrap();
    assert!(
        !self_b.is_empty() && self_b.chars().count() <= 2_000,
        "{}",
        self_b.chars().count()
    );
    has! { &self_b; "The rest is in page:agent:b." };

    let expected_b = store
        .scoped(&a_id, async |tx| {
            briefing::agent_card(tx, &a_id, &b_id).await
        })
        .await
        .unwrap();
    let expected_d = store
        .scoped(&a_id, async |tx| {
            briefing::agent_card(tx, &a_id, &d_id).await
        })
        .await
        .unwrap();
    for (label, card) in [("b", &expected_b), ("d", &expected_d)] {
        assert!(
            card.chars().count() <= 2_000,
            "{label}: {}",
            card.chars().count()
        );
        let (shared_part, private_part) = card.split_once("\n\nYour notes:").expect("both parts");
        assert!(
            shared_part.chars().count() <= 800,
            "{label} shared part is {} chars:\n{shared_part}",
            shared_part.chars().count()
        );
        assert!(!private_part.is_empty());
    }
    has! { &expected_b; "The rest is in page:agent:b." };

    // Shared-only peer card (no private page for viewer c) must stay <= 800 chars.
    agent(&db, "c", "Gamma", "Checks logs.");
    let c_id = AgentId::new("c");
    let shared_only = store
        .scoped(&c_id, async |tx| {
            briefing::agent_card(tx, &c_id, &d_id).await
        })
        .await
        .unwrap();
    assert!(
        !shared_only.is_empty() && shared_only.chars().count() <= 800,
        "shared-only peer card is {} chars",
        shared_only.chars().count()
    );

    // One plan call handing parts to both b and d returns both cards whole.
    let open = call1(
        "open",
        "goal_open",
        json!({
            "title": "Move and book",
            "purpose": "Boxes moved and room booked",
            "direction": "Hand both parts out.",
            "expected": "Boxes delivered and room booked.",
            "how": "proceed"
        }),
    );
    let hand_both = call1(
        "hand_both",
        "plan",
        json!({"add": [hand_task("Deliver boxes", "b"), hand_task("Book room", "d")]}),
    );
    let m = Magpie::keyed(
        route,
        rs! {
            ("app", open),
            ("app", says("Opened.")),
            ("goal_a", hand_both),
            ("goal_a", says("Handed both parts.")),
        },
    );
    let core = Core::start(&db, &m);
    done(&post(&core, "a", "Move and book.").await);
    let goal_a: String = db_one(
        &db,
        "SELECT goal_id::text FROM goals.goals WHERE agent = 'a'",
    )
    .await;
    done(&reply_to(&core, &goal_a, "Hand both parts out.").await);

    let result = plan_result(&m, "hand_both");
    let got_b = result["tasks"][0]["agent_card"].as_str().unwrap();
    let got_d = result["tasks"][1]["agent_card"].as_str().unwrap();
    assert_eq!(got_b, expected_b);
    assert_eq!(got_d, expected_d);
}
