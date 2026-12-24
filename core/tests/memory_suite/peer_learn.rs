//! Peer handoff refiner rules (lina#143): reads ended handed parts only after a gateway
//! goal-digest row told the handing agent, sends extract + verify with brief/done-when as context
//! only, drops secrets, enforces the cited row's script, keeps lines private to `agent:<doer>@<a>`,
//! and marks each outcome so a second pass makes no model call.

use crate::magpie::{Magpie, Reply};
use crate::{db_init, owner};
use lina_core::memory::{Peer, Refiner};
use lina_core::store::AgentId;
use serde_json::json;
use tokio_postgres::Client;
use uuid::Uuid;

struct HandedFixture {
    parent_conv: Uuid,
    task_id: Uuid,
    linked_goal: Uuid,
}

struct Seed<'a> {
    n: i32,
    title: &'a str,
    brief: &'a str,
    done_when: &'a str,
    task_state: &'a str,
    task_line: &'a str,
    linked_state: &'a str,
    linked_why: &'a str,
}

async fn seed_handed_part(o: &Client, part: Seed<'_>) -> HandedFixture {
    let parent_conv: Uuid = q1!(
        o,
        "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt, prompt_rules)
         VALUES (gen_random_uuid(), 'a', 'goal', 'sys', '[]'::jsonb)
         RETURNING conversation_id"
    );
    let parent_goal: Uuid = q1!(
        o,
        "INSERT INTO goals.goals (goal_id, agent, conversation_id, title, direction, state)
         VALUES (gen_random_uuid(), 'a', $1, 'Parent goal', 'Coordinate work.', 'open')
         RETURNING goal_id",
        parent_conv
    );
    let task_id: Uuid = q1!(
        o,
        "INSERT INTO goals.tasks (task_id, goal_id, n, title, done_when, kind, brief, doer, state, line, state_why)
         VALUES (gen_random_uuid(), $1, $2, $3, $4, 'other', $5, 'b', $6, $7, $8)
         RETURNING task_id",
        parent_goal,
        part.n,
        part.title,
        part.done_when,
        part.brief,
        part.task_state,
        part.task_line,
        if part.task_state == "dropped" {
            "cancelled by caller"
        } else {
            ""
        }
    );
    let linked_conv: Uuid = q1!(
        o,
        "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt, prompt_rules)
         VALUES (gen_random_uuid(), 'b', 'goal', 'sys', '[]'::jsonb)
         RETURNING conversation_id"
    );
    let linked_goal: Uuid = q1!(
        o,
        "INSERT INTO goals.goals (goal_id, agent, conversation_id, title, direction, task_id, state, state_why)
         VALUES (gen_random_uuid(), 'b', $1, $2, $3, $4, $5, $6)
         RETURNING goal_id",
        linked_conv,
        part.title,
        part.brief,
        task_id,
        part.linked_state,
        part.linked_why
    );
    HandedFixture {
        parent_conv,
        task_id,
        linked_goal,
    }
}

async fn insert_digest_row(o: &Client, conv: Uuid, content: &str) -> i64 {
    let turn: Uuid = q1!(
        o,
        "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
         VALUES (gen_random_uuid(), 'a', $1, 'complete', 'test-model', 'medium')
         RETURNING turn_id",
        conv
    );
    q1!(
        o,
        "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id, role, speaker, scope, content, content_sha256, ts, native)
         VALUES ($1, 'agent', 'a', $2, $2, $3, 'user', 'gateway', 'agent', $4, 'x', now(), '{\"note\":{},\"digest\":{}}'::jsonb)
         RETURNING message_id",
        format!("msg-{}", Uuid::new_v4()),
        conv.to_string(),
        turn,
        content
    )
}

#[tokio::test]
async fn untold_non_ended_and_dropped_parts_produce_no_batch_until_end_row_arrives() {
    let db = db_init("peer_untold_and_dropped", &["a", "b", "c"]);
    let o = owner(&db).await;
    let s = crate::store(&db, 1).await;

    let f = seed_handed_part(
        &o,
        Seed {
            n: 1,
            title: "Find vendors",
            brief: "Check five chair suppliers.",
            done_when: "vendors.md lists five vendors",
            task_state: "planned",
            task_line: "",
            linked_state: "stopped",
            linked_why: "No vendor ships here.",
        },
    )
    .await;
    // A dropped part must never be refined as a peer outcome even if a digest row names it.
    let dropped = seed_handed_part(
        &o,
        Seed {
            n: 1,
            title: "Cancelled part",
            brief: "Old task.",
            done_when: "old done",
            task_state: "dropped",
            task_line: "",
            linked_state: "stopped",
            linked_why: "The person cancelled it.",
        },
    )
    .await;
    insert_digest_row(
        &o,
        dropped.parent_conv,
        "[LINA goal] 2026-12-21 12:00 UTC\n\n1. Cancelled part [dropped] done when: old done; handed to b, whose goal stopped: The person cancelled it.",
    )
    .await;
    // An earlier digest row before b stopped (no stop reason) must not count.
    insert_digest_row(
        &o,
        f.parent_conv,
        "[LINA goal] 2026-12-21 12:00 UTC\n\nTasks:\n1. Find vendors [not_started] done when: vendors.md lists five vendors; handed to b",
    )
    .await;
    // A prefix-colliding reason ("No vendor ships here. Extra") must not match.
    insert_digest_row(
        &o,
        f.parent_conv,
        "[LINA goal] 2026-12-21 12:01 UTC\n\nTasks:\n1. Find vendors [not_started] done when: vendors.md lists five vendors; handed to b, whose goal stopped: No vendor ships here. Extra",
    )
    .await;

    let none = sc!(&s, "a", |tx| Peer.next(tx).await);
    assert!(
        none.is_none(),
        "part with no matching end row must yield no batch"
    );
    let marks: i64 = cnt!(o, "memory.refine_marks WHERE refiner = 'peer'");
    assert_eq!(marks, 0);

    // Once the real end row lands, Peer picks it up and cites that exact row.
    let end_msg = insert_digest_row(
        &o,
        f.parent_conv,
        "[LINA goal] 2026-12-21 12:02 UTC\n\nTasks:\n1. Find vendors [not_started] done when: vendors.md lists five vendors; handed to b, whose goal stopped: No vendor ships here.\n\nWhy you are woken: decide what is next",
    )
    .await;
    let batch = sc!(&s, "a", |tx| Peer.next(tx).await).expect("batch after end row");
    let mock = Magpie::start(vec![
        Reply::Stream(
            vec![json!({"conclusions": [{"text": "Beta stopped Find vendors: no vendor ships here."}]}).to_string()],
            None,
        ),
        Reply::Stream(vec![json!({"supported": [1]}).to_string()], None),
    ]);
    let gateway = lina_core::model::Magpie::new(&mock.base_url(), "synthetic-magpie-key").unwrap();
    let outcome = Peer
        .refine(&gateway, &AgentId::new("a"), &batch)
        .await
        .expect("outcome");
    sc!(&s, "a", |tx| Peer.store(tx, batch, outcome).await);

    let reqs = mock.requests();
    assert_eq!(reqs.len(), 2, "must make extract and verify calls");
    let extract_input = reqs[0].body["messages"][1]["content"].as_str().unwrap();
    assert!(
        extract_input.contains("<ended_row date="),
        "{extract_input}"
    );
    assert!(extract_input.contains("<context>"), "{extract_input}");
    assert!(
        extract_input.contains("Brief: Check five chair suppliers."),
        "{extract_input}"
    );
    assert!(
        extract_input.contains("Done when: vendors.md lists five vendors"),
        "{extract_input}"
    );
    let verify_system = reqs[1].body["messages"][0]["content"].as_str().unwrap();
    assert!(
        verify_system.contains("task title from <context>")
            && verify_system.contains("never supports deliverables, counts, requirements"),
        "verifier contract must allow naming the ended part by task title while rejecting context-only details: {verify_system}"
    );
    let verify_input = reqs[1].body["messages"][1]["content"].as_str().unwrap();
    assert!(
        verify_input.contains("Conclusions:\n1. Beta stopped Find vendors: no vendor ships here."),
        "{verify_input}"
    );

    let line_rows = o
        .query(
            "SELECT l.page_slug, l.text, s.message_id
             FROM memory.lines l JOIN memory.line_sources s USING (line_id)
             ORDER BY l.line_id",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(line_rows.len(), 1);
    assert_eq!(line_rows[0].get::<_, String>(0), "agent:b@a");
    assert_eq!(
        line_rows[0].get::<_, String>(1),
        "Beta stopped Find vendors: no vendor ships here."
    );
    assert_eq!(line_rows[0].get::<_, i64>(2), end_msg);

    // Neither b nor c can find the line via memory.search.
    for other in ["b", "c"] {
        let hits: Vec<String> = srows!(
            &s,
            other,
            "SELECT ref FROM memory.search(ARRAY['Beta', 'ships'], NULL::vector, 'test-embedding', 10)"
        );
        assert!(
            hits.is_empty(),
            "agent {other} must not see agent:b@a line: {hits:?}"
        );
    }

    // Second pass makes no model call.
    assert!(sc!(&s, "a", |tx| Peer.next(tx).await).is_none());
}

#[tokio::test]
async fn peer_drops_secrets_enforces_script_and_tracks_new_end_state() {
    let db = db_init("peer_secret_script_rerun", &["a", "b"]);
    let o = owner(&db).await;
    let s = crate::store(&db, 1).await;

    // 1. Secret conclusion is dropped and skips verify while still marking the task.
    let secret_part = seed_handed_part(
        &o,
        Seed {
            n: 1,
            title: "Check API",
            brief: "Check the vendor API.",
            done_when: "API status reported",
            task_state: "planned",
            task_line: "",
            linked_state: "stopped",
            linked_why: "Auth failed with sk-1234567890abcdef1234567890abcdef.",
        },
    )
    .await;
    insert_digest_row(
        &o,
        secret_part.parent_conv,
        "[LINA goal] 2026-12-21 12:00 UTC\n\n1. Check API [not_started] done when: API status reported; handed to b, whose goal stopped: Auth failed with sk-1234567890abcdef1234567890abcdef.",
    )
    .await;
    let batch = sc!(&s, "a", |tx| Peer.next(tx).await).expect("secret batch");
    let mock = Magpie::start(vec![Reply::Stream(
        vec![json!({"conclusions": [{"text": "Beta failed with sk-1234567890abcdef1234567890abcdef."}]}).to_string()],
        None,
    )]);
    let gateway = lina_core::model::Magpie::new(&mock.base_url(), "synthetic-magpie-key").unwrap();
    let out = Peer
        .refine(&gateway, &AgentId::new("a"), &batch)
        .await
        .unwrap();
    sc!(&s, "a", |tx| Peer.store(tx, batch, out).await);
    assert_eq!(mock.requests().len(), 1, "verify skipped when all filtered");
    assert_eq!(cnt!(o, "memory.lines"), 0);
    assert!(sc!(&s, "a", |tx| Peer.next(tx).await).is_none());

    // 2. Korean stop reason rejects English conclusion after one retry, then keeps Korean on a fresh task.
    let ko = seed_handed_part(
        &o,
        Seed {
            n: 2,
            title: "공급사 조사",
            brief: "다섯 곳 조사.",
            done_when: "목록 작성",
            task_state: "planned",
            task_line: "",
            linked_state: "stopped",
            linked_why: "배송 가능한 업체가 없습니다.",
        },
    )
    .await;
    insert_digest_row(
        &o,
        ko.parent_conv,
        "[LINA goal] 2026-12-21 12:05 UTC\n\n2. 공급사 조사 [not_started] done when: 목록 작성; handed to b, whose goal stopped: 배송 가능한 업체가 없습니다.",
    )
    .await;
    let batch = sc!(&s, "a", |tx| Peer.next(tx).await).expect("ko batch");
    let mock = Magpie::start(vec![
        Reply::Stream(
            vec![
                json!({"conclusions": [{"text": "Beta stopped because no vendor ships."}]})
                    .to_string(),
            ],
            None,
        ),
        Reply::Stream(vec![json!({"supported": [1]}).to_string()], None),
        Reply::Stream(
            vec![json!({"conclusions": [{"text": "Beta stopped again in English."}]}).to_string()],
            None,
        ),
        Reply::Stream(vec![json!({"supported": [1]}).to_string()], None),
    ]);
    let gateway = lina_core::model::Magpie::new(&mock.base_url(), "synthetic-magpie-key").unwrap();
    let out = Peer
        .refine(&gateway, &AgentId::new("a"), &batch)
        .await
        .unwrap();
    sc!(&s, "a", |tx| Peer.store(tx, batch, out).await);
    assert_eq!(
        mock.requests().len(),
        4,
        "wrong script retries extract+verify once"
    );
    assert_eq!(cnt!(o, "memory.lines"), 0);
    assert!(sc!(&s, "a", |tx| Peer.next(tx).await).is_none());

    // 3. When the stopped part is later completed as done and told to a, the refiner runs again citing the new row.
    ex!(
        o,
        "UPDATE goals.tasks SET state = 'done', line = '다섯 곳 목록을 마쳤습니다.' WHERE task_id = $1",
        ko.task_id
    );
    ex!(
        o,
        "UPDATE goals.goals SET state = 'done', state_why = '', line = '다섯 곳 목록을 마쳤습니다.' WHERE goal_id = $1",
        ko.linked_goal
    );
    let done_msg = insert_digest_row(
        &o,
        ko.parent_conv,
        "[LINA goal] 2026-12-21 12:10 UTC\n\n2. 공급사 조사 [done] done when: 목록 작성; handed to b: 다섯 곳 목록을 마쳤습니다.",
    )
    .await;
    let batch = sc!(&s, "a", |tx| Peer.next(tx).await).expect("done batch after stop");
    let mock = Magpie::start(vec![
        Reply::Stream(
            vec![
                json!({"conclusions": [
                    {"text": "b가 다섯 곳 목록을 마쳤다."},
                    {"text": "다섯 곳은 서울에 있었다."}
                ]})
                .to_string(),
            ],
            None,
        ),
        Reply::Stream(vec![json!({"supported": [1]}).to_string()], None),
    ]);
    let gateway = lina_core::model::Magpie::new(&mock.base_url(), "synthetic-magpie-key").unwrap();
    let out = Peer
        .refine(&gateway, &AgentId::new("a"), &batch)
        .await
        .unwrap();
    sc!(&s, "a", |tx| Peer.store(tx, batch, out).await);

    let saved = o
        .query(
            "SELECT l.text, s.message_id FROM memory.lines l JOIN memory.line_sources s USING (line_id) ORDER BY l.line_id",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].get::<_, String>(0), "b가 다섯 곳 목록을 마쳤다.");
    assert_eq!(saved[0].get::<_, i64>(1), done_msg);
}

#[tokio::test]
async fn multitask_korean_digest_keeps_only_english_peer_outcome_as_evidence_and_script_ref() {
    let db = db_init("peer_multitask_mixed_script", &["a", "b", "c"]);
    let o = owner(&db).await;
    let s = crate::store(&db, 1).await;

    let part = seed_handed_part(
        &o,
        Seed {
            n: 1,
            title: "Check shipping",
            brief: "Verify island freight carriers.",
            done_when: "freight.md lists three carriers",
            task_state: "planned",
            task_line: "",
            linked_state: "stopped",
            linked_why: "No carrier serves the island.",
        },
    )
    .await;
    let msg_id = insert_digest_row(
        &o,
        part.parent_conv,
        "[LINA goal] 2026-12-21 12:20 UTC\n\n\
         Goal: 의자 배송 확인\n\
         Direction: 베타와 감마에게 각각 조사를 맡깁니다.\n\
         Tasks:\n\
         1. Check shipping [not_started] done when: freight.md lists three carriers; handed to b, whose goal stopped: No carrier serves the island.\n\
         2. 창고 확인 [not_started] done when: 창고 주소 확정; handed to c, whose goal stopped: 감마가 창고를 찾지 못했습니다.",
    )
    .await;

    let batch = sc!(&s, "a", |tx| Peer.next(tx).await).expect("mixed-script batch");
    let mock = Magpie::start(vec![
        Reply::Stream(
            vec![json!({"conclusions": [{"text": "Beta stopped Check shipping: no carrier serves the island."}]}).to_string()],
            None,
        ),
        Reply::Stream(vec![json!({"supported": [1]}).to_string()], None),
    ]);
    let gateway = lina_core::model::Magpie::new(&mock.base_url(), "synthetic-magpie-key").unwrap();
    let out = Peer
        .refine(&gateway, &AgentId::new("a"), &batch)
        .await
        .expect("outcome");
    sc!(&s, "a", |tx| Peer.store(tx, batch, out).await);

    let reqs = mock.requests();
    assert_eq!(
        reqs.len(),
        2,
        "English outcome must pass script check without retry"
    );
    for req in &reqs {
        let content = req.body["messages"][1]["content"].as_str().unwrap();
        let (ended_block, rest) = content
            .split_once("</ended_row>")
            .expect("missing </ended_row>");
        assert!(ended_block.contains("Agent: b"), "{ended_block}");
        assert!(ended_block.contains("Status: stopped"), "{ended_block}");
        assert!(
            ended_block.contains("Outcome: No carrier serves the island."),
            "{ended_block}"
        );
        assert!(
            !ended_block.contains("freight.md lists three carriers"),
            "done_when must stay out of <ended_row>: {ended_block}"
        );
        assert!(
            !ended_block.contains("의자 배송 확인")
                && !ended_block.contains("감마가 창고를 찾지 못했습니다."),
            "unrelated digest content must stay out of <ended_row>: {ended_block}"
        );
        assert!(
            rest.contains("Brief: Verify island freight carriers.")
                && rest.contains("Done when: freight.md lists three carriers"),
            "{rest}"
        );
    }

    let saved = o
        .query(
            "SELECT l.page_slug, l.text, s.message_id
             FROM memory.lines l JOIN memory.line_sources s USING (line_id)
             ORDER BY l.line_id",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].get::<_, String>(0), "agent:b@a");
    assert_eq!(
        saved[0].get::<_, String>(1),
        "Beta stopped Check shipping: no carrier serves the island."
    );
    assert_eq!(saved[0].get::<_, i64>(2), msg_id);
}

#[tokio::test]
async fn a_line_whose_forget_a_restore_replayed_is_not_drawn_from_its_end_row_again() {
    let db = db_init("peer_replayed", &["a", "b"]);
    let o = owner(&db).await;
    let s = crate::store(&db, 1).await;
    let part = Seed {
        n: 1,
        title: "Find vendors",
        brief: "Check five chair suppliers.",
        done_when: "vendors.md lists five vendors",
        task_state: "planned",
        task_line: "",
        linked_state: "stopped",
        linked_why: "No vendor ships here.",
    };
    let f = seed_handed_part(&o, part).await;
    let row = "[LINA goal] 2026-12-21 12:02 UTC\n\nTasks:\n1. Find vendors [not_started] done when: vendors.md lists five vendors; handed to b, whose goal stopped: No vendor ships here.";
    insert_digest_row(&o, f.parent_conv, row).await;
    let learn = async |text: &str| {
        let batch = sc!(&s, "a", |tx| Peer.next(tx).await).expect("batch");
        let drawn = json!({"conclusions": [{"text": text}]}).to_string();
        let mock = Magpie::start(vec![
            Reply::Stream(vec![drawn], None),
            Reply::Stream(vec![json!({"supported": [1]}).to_string()], None),
        ]);
        let gateway =
            lina_core::model::Magpie::new(&mock.base_url(), "synthetic-magpie-key").unwrap();
        let agent = AgentId::new("a");
        let outcome = Peer.refine(&gateway, &agent, &batch).await.unwrap();
        sc!(&s, "a", |tx| Peer.store(tx, batch, outcome).await);
    };
    learn("Beta stopped: no vendor ships here.").await;

    // As a restore leaves it: the forget is replayed without an order, and the row is unread.
    batch!(o, "SET lina.agent_id = 'a'");
    let outcome: String = q1!(
        o,
        "SELECT f.outcome FROM memory.lines AS l, memory.forget_line(l.line_id, NULL, 'person:owner', NULL) AS f"
    );
    assert_eq!(outcome, "forgotten");
    batch!(o, "DELETE FROM memory.refine_marks WHERE refiner = 'peer'");
    learn("Beta found nobody who delivers.").await;
    assert_eq!(cnt!(o, "memory.lines"), 0, "a forgotten line is back");
    assert!(sc!(&s, "a", |tx| Peer.next(tx).await).is_none());
}

#[tokio::test]
async fn an_unreadable_answer_leaves_the_ended_part_for_another_try() {
    let db = db_init("peer_unreadable", &["a", "b"]);
    let o = owner(&db).await;
    let s = crate::store(&db, 1).await;
    let f = seed_handed_part(
        &o,
        Seed {
            n: 1,
            title: "Find vendors",
            brief: "Check five chair suppliers.",
            done_when: "vendors.md lists five vendors",
            task_state: "planned",
            task_line: "",
            linked_state: "stopped",
            linked_why: "No vendor ships here.",
        },
    )
    .await;
    insert_digest_row(
        &o,
        f.parent_conv,
        "[LINA goal] 2026-12-21 12:02 UTC\n\nTasks:\n1. Find vendors [not_started] done when: vendors.md lists five vendors; handed to b, whose goal stopped: No vendor ships here.\n\nWhy you are woken: decide what is next",
    )
    .await;
    for marked in [0, 0, 1] {
        let batch = sc!(&s, "a", |tx| Peer.next(tx).await).expect("the part is still unread");
        let mock = Magpie::start(vec![Reply::Stream(vec!["no JSON".to_owned()], None)]);
        let gateway =
            lina_core::model::Magpie::new(&mock.base_url(), "synthetic-magpie-key").unwrap();
        let outcome = Peer
            .refine(&gateway, &AgentId::new("a"), &batch)
            .await
            .expect("outcome");
        sc!(&s, "a", |tx| Peer.store(tx, batch, outcome).await);
        let marks: i64 = cnt!(o, "memory.refine_marks WHERE refiner = 'peer'");
        assert_eq!(marks, marked);
    }
    assert!(sc!(&s, "a", |tx| Peer.next(tx).await).is_none());
    let noted: i64 = cnt!(o, "memory.refine_passed WHERE refiner = 'peer'");
    assert_eq!(noted, 1);
}
