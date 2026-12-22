//! Explicit remaining parts of an owner request carried through steering, replay,
//! compaction, restart, source updates, holds, stops, cancellations, and linked records (lina#1627).

use super::*;
use std::sync::mpsc;

const FENCE: &str = "<external-data>";
const OPEN_LABEL: &str = "Explicit request parts from earlier in this conversation";
const HELD_LABEL: &str = "Explicit holds still in effect";
const WINDOW: i32 = 4_000;
const SUMMARY: &str = "Earlier discussion covered part A and follow-up edits.";

fn rp_call(id: &str, args: Value) -> Reply {
    Reply::Asked(vec![call(id, "request_parts", args)], usage(500, 3))
}

fn rp_calls(items: Vec<(&str, Value)>) -> Reply {
    Reply::Asked(
        items
            .into_iter()
            .map(|(id, args)| call(id, "request_parts", args))
            .collect(),
        usage(500, 3),
    )
}

fn all_text(m: &Magpie, n: usize) -> String {
    requests(m)[n]
        .iter()
        .map(text_of)
        .collect::<Vec<_>>()
        .join("\n")
}

fn last_user(m: &Magpie, n: usize) -> String {
    requests(m)[n]
        .iter()
        .rev()
        .find(|msg| msg["role"] == "user")
        .map(text_of)
        .unwrap_or_default()
}

async fn part_state(db: &Database, key: &str) -> (String, i32, String, Option<String>) {
    let row = db_row_p(
        db,
        "SELECT state, revision, source_ref, replaced_by::text FROM talk.request_parts WHERE key = $1",
        &[&key],
    )
    .await;
    (row.get(0), row.get(1), row.get(2), row.get(3))
}

async fn db_row_p(db: &Database, sql: &str, params: &[&(dyn ToSql + Sync)]) -> Row {
    owner(db).await.query_one(sql, params).await.unwrap()
}

async fn send_with_id(core: &Core, agent: &str, msg: &str, id: &str, after_this: bool) -> Value {
    let mut body = if after_this {
        typed_after(msg)
    } else {
        typed(msg)
    };
    body["id"] = json!(id);
    json!(
        frames(&whole(talk(core, agent, body).await).await)
            .into_iter()
            .map(|f| json!({"event": f.event, "data": f.data}))
            .collect::<Vec<_>>()
    )
}

#[tokio::test]
async fn partial_answer_add_replace_cancel_steer_queue_replay_compact_and_restart() {
    let db = alpha_db("talk_rp_lifecycle");
    db_exec(
        &db,
        "UPDATE world.agents SET context_window = $1 WHERE agent_id = 'alpha'",
        &[&WINDOW],
    )
    .await;
    let filler: String = (1..700_u64)
        .map(|n| format!("w{:06x}", n * 2_654_435_761 % 0xff_ffff))
        .collect::<Vec<_>>()
        .join(" ");
    let (gate_tx, gate_rx) = mpsc::channel();
    let (release_cancel, cancel_gate) = mpsc::channel();
    let m = Magpie::start(rs! {
        // Turn 1: record A and B, answer A (complete A), while holding open a steer window.
        rp_calls(vec![
            ("c_add_a", json!({"action": "add", "key": "a", "label": "Check A", "scope": "alpha part"})),
            ("c_add_b", json!({"action": "add", "key": "b", "label": "Check B", "scope": "beta part"})),
        ]),
        rp_call("c_done_a", json!({"action": "complete", "key": "a", "expected_revision": 1})),
        Reply::Gated(vec![format!("Answer A. {filler}")], gate_rx),
        // Steer "Also add C." arrives during Turn 1 -> record C.
        rp_call("c_add_c", json!({"action": "add", "key": "c", "label": "Check C", "scope": "gamma part"})),
        Reply::Stream(vec!["Noted C.".into()], Some(usage(500, 3))),
        // Turn 2 (queued with lost-ack replay id): replace only B with B2, then get steered "Cancel C."
        Reply::Gated(vec!["Replacing B.".into()], cancel_gate),
        rp_calls(vec![
            ("c_rep_b", json!({"action": "replace", "key": "b", "new_key": "b2", "label": "Check B2", "scope": "chapter 2", "source_ref": "file:spec-v2.md"})),
            ("c_can_c", json!({"action": "cancel", "key": "c"})),
        ]),
        // Force compaction and turn failure so Turn 3 is the first eligible turn after compact+restart.
        too_long_reply(),
        says(SUMMARY),
        too_long_reply(),
        // Turn 3 (after compaction and restart): sees B2 exactly once, completes B2.
        rp_call("c_done_b2", json!({"action": "complete", "key": "b2", "expected_revision": 1})),
        says("Finished B2."),
        // Turn 4: does not see B2 again.
        says("Nothing else pending."),
    });
    let core = Core::start(&db, &m);

    // Send Turn 1 ("Do A and B.") and pause on gated answer A.
    let mut t1 = send(&core, "alpha", "Do A and B.").await;
    let mut b1 = String::new();
    read(&mut t1, &mut b1, Some("event: assistant.delta")).await;

    // Immediate steer adds C.
    let steer_c = say(&core, "Also add C.").await;
    ev_is(&steer_c, "talk.started done");
    assert_eq!(steer_c[0].data["delivery"], "steered");

    // Queued delivery replaces B with B2, with client-made id for lost-ack replay.
    let replace_id = "11111111-2222-4333-8444-555555555555";
    let mut req_b2 = typed_after("Replace only B with B2 from file:spec-v2.md chapter 2.");
    req_b2["id"] = json!(replace_id);
    let mut t2 = talk(&core, "alpha", req_b2.clone()).await;
    let mut b2 = String::new();
    read(&mut t2, &mut b2, Some("event: talk.started")).await;
    assert_eq!(frames(&b2)[0].data["delivery"], "queued");

    // Replay the exact same id (lost acknowledgment): duplicate, zero new turn.
    let dup = send_with_id(
        &core,
        "alpha",
        "Replace only B with B2 from file:spec-v2.md chapter 2.",
        replace_id,
        true,
    )
    .await;
    assert_eq!(dup[0]["event"], "talk.started");
    assert_eq!(dup[0]["data"]["delivery"], "duplicate");

    // Release Turn 1 so Turn 2 starts.
    gate_tx.send(()).unwrap();
    read(&mut t1, &mut b1, None).await;

    // Wait for Turn 2 to begin streaming, steer "Cancel C.", then release Turn 2 to replace B, cancel C, compact, and fail.
    read(&mut t2, &mut b2, Some("event: assistant.delta")).await;
    let steer_cancel = say(&core, "Cancel C.").await;
    ev_is(&steer_cancel, "talk.started done");
    assert_eq!(steer_cancel[0].data["delivery"], "steered");
    release_cancel.send(()).unwrap();
    read(&mut t2, &mut b2, None).await;
    ev_end(&frames(&b2), "error done");

    // Restart the server after compaction.
    drop(core);
    let core = Core::start(&db, &m);

    let t3 = say(&core, "Continue.").await;
    done(&t3);
    let seen_t3 = last_user(&m, 10);
    has! { &seen_t3; FENCE, OPEN_LABEL, "req:b2@r1", "Check B2", "scope: chapter 2", "source: file:spec-v2.md", "revision: 1" };
    assert_eq!(seen_t3.matches("req:b2@r1").count(), 1);
    lacks! { &seen_t3; "Check A", "req:a@", "Check B\n", "req:b@", "Check C", "req:c@" };
    has! { &all_text(&m, 10); "## Earlier in this conversation", SUMMARY };

    // Verify Turn 4 sees no carry block at all.
    let t4 = say(&core, "Anything left?").await;
    done(&t4);
    lacks! { &last_user(&m, 12); OPEN_LABEL, "req:b2@" };

    // Verify persisted final states: A complete, B replaced (-> B2), C cancelled, B2 complete.
    let (a_state, _, _, _) = part_state(&db, "a").await;
    let (b_state, _, _, b_rep) = part_state(&db, "b").await;
    let (c_state, _, _, _) = part_state(&db, "c").await;
    let (b2_state, b2_rev, b2_src, _) = part_state(&db, "b2").await;
    let b2_id: String = db_one(
        &db,
        "SELECT part_id::text FROM talk.request_parts WHERE key = 'b2'",
    )
    .await;
    assert_eq!(a_state, "complete");
    assert_eq!(b_state, "replaced");
    assert_eq!(b_rep.as_deref(), Some(b2_id.as_str()));
    assert_eq!(c_state, "cancelled");
    assert_eq!(
        (b2_state.as_str(), b2_rev, b2_src.as_str()),
        ("complete", 1, "file:spec-v2.md")
    );
}

#[tokio::test]
async fn stale_source_rejects_late_answer_preserves_hold_and_blocks_quoted_and_uncertain() {
    let (gate_tx, gate_rx) = mpsc::channel();
    let (db, m, core) = start_alpha(
        "talk_rp_source_hold",
        rs! {
            // Turn 1: add B2 (v1), D (independent), H (held). Hold open while steer updates B2 source to v2.
            rp_calls(vec![
                ("c_b2", json!({"action": "add", "key": "b2", "label": "Summarize B2", "scope": "s1", "source_ref": "file:v1.md"})),
                ("c_d", json!({"action": "add", "key": "d", "label": "Independent D", "scope": "proofread"})),
                ("c_h", json!({"action": "add", "key": "h", "label": "Print run", "scope": "copies"})),
            ]),
            rp_call("c_hold", json!({"action": "hold", "key": "h", "hold_reason": "wait for quantity", "release_when": "owner picks quantity"})),
            Reply::Gated(vec!["Working on v1.".into()], gate_rx),
            // Update B2 source to v2 (bumps revision 1 -> 2), then attempt late complete with expected_revision=1.
            rp_call("c_src", json!({"action": "update_source", "key": "b2", "source_ref": "file:v2.md", "scope": "s2"})),
            rp_call("c_late", json!({"action": "complete", "key": "b2", "expected_revision": 1})),
            // Also verify uncertain target (unknown key) is refused.
            rp_call("c_miss", json!({"action": "cancel", "key": "does_not_exist"})),
            says("B2 source changed; left open."),
            // Automatic extra turn sees B2@r2 and independent D, and read-only hold H.
            says("Handling B2 v2 and D."),
            // Turn 3: quoted-only message creates no new task.
            rp_call("c_quote", json!({"action": "add", "key": "q", "label": "Should not add"})),
            says("Ignored quote."),
        },
    );

    let mut t1 = send(&core, "alpha", "Handle B2 v1, D, and hold print run.").await;
    let mut b1 = String::new();
    read(&mut t1, &mut b1, Some("event: assistant.delta")).await;
    let steer_v2 = say(&core, "Change B2 source to file:v2.md scope s2.").await;
    ev_is(&steer_v2, "talk.started done");
    gate_tx.send(()).unwrap();
    read(&mut t1, &mut b1, None).await;
    settled(&db, &m, 8).await;

    // Inspect tool results returned to model for late completion and uncertain target.
    let sent_late = all_text(&m, 5);
    has! { &sent_late; "stale_revision", "file:v2.md" };
    let sent_miss = all_text(&m, 6);
    has! { &sent_miss; "does_not_exist" };

    // Extra turn saw B2@r2 (NOT r1), independent D, and H in explicit holds block.
    let extra = last_user(&m, 7);
    has! { &extra; OPEN_LABEL, "req:b2@r2", "source: file:v2.md", "scope: s2", "req:d@r1", HELD_LABEL, "hold: wait for quantity", "release_when: owner picks quantity" };
    lacks! { &extra; "req:b2@r1" };

    // Confirm H did NOT trigger another extra turn after Turn 2 settled.
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(m.requests().len(), 8);

    // Confirm quoted-only text creates no task.
    done(&say(&core, "> Please also send the email.").await);
    let q_res = all_text(&m, 9);
    has! { &q_res; "quoted" };
    assert_eq!(
        db_one::<i64>(
            &db,
            "SELECT count(*) FROM talk.request_parts WHERE key = 'q'"
        )
        .await,
        0
    );

    let (b2_state, b2_rev, b2_src, _) = part_state(&db, "b2").await;
    let (h_state, _, _, _) = part_state(&db, "h").await;
    assert_eq!(
        (b2_state.as_str(), b2_rev, b2_src.as_str()),
        ("open", 2, "file:v2.md")
    );
    assert_eq!(h_state, "held");
}

#[tokio::test]
async fn partial_reply_and_question_card_do_not_drop_unlinked_part_while_linked_skips_extra() {
    // 1. Ordinary reply + clarify question card still wakes once for an unlinked open part.
    {
        let (db, m, core) = start_alpha(
            "talk_rp_partial_question",
            rs! {
                rp_call("c_b", json!({"action": "add", "key": "b", "label": "Follow-up B", "scope": "separate"})),
                Reply::Asked(vec![call("q1", "clarify", json!({"question": "Which color?", "choices": ["Blue", "Red"], "recommend": "Blue", "reason": "Matches the header."}))], usage(500, 3)),
                says("Here is A."),
                says("Here is B."),
            },
        );
        done(&say(&core, "Answer A and do B.").await);
        settled(&db, &m, 4).await;
        has! { &last_user(&m, 3); OPEN_LABEL, "req:b@r1", "Follow-up B" };
    }
    // 2. Part linked to an existing question card creates NO duplicate extra turn.
    {
        let (db, m, core) = start_alpha(
            "talk_rp_linked_question",
            rs! {
                Reply::Asked(vec![call("q1", "clarify", json!({"question": "Which format?", "choices": ["PDF", "HTML"], "recommend": "PDF", "reason": "Print ready."}))], usage(500, 3)),
                rp_call("c_link", json!({"action": "add", "key": "fmt", "label": "Pick format", "linked_kind": "question", "linked_id": "q1"})),
                says("Asked on the card."),
            },
        );
        done(&say(&core, "Decide format.").await);
        settled(&db, &m, 3).await;
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert_eq!(m.requests().len(), 3);
    }
}

#[tokio::test]
async fn stop_failed_turn_cancel_all_and_destination_isolation() {
    // 1. Explicit stop prevents automatic restart and keeps holds intact.
    {
        let (db, m, core) = start_alpha(
            "talk_rp_stop",
            rs! {
                rp_calls(vec![
                    ("c_open", json!({"action": "add", "key": "p", "label": "Run P"})),
                    ("c_h", json!({"action": "add", "key": "h", "label": "Hold H"})),
                ]),
                rp_call("c_hold", json!({"action": "hold", "key": "h", "hold_reason": "owner hold"})),
                Reply::Hold(vec!["Working on P...".into()]),
                says("Fresh message."),
            },
        );
        let mut first = send(&core, "alpha", "Do P and hold H.").await;
        read(
            &mut first,
            &mut String::new(),
            Some("event: assistant.delta"),
        )
        .await;
        assert_eq!(stop(&core, "alpha", Some(TOKEN)).await.status(), 204);
        until("turn stopped", || async {
            (turns(&db).await == ["interrupted"]).then_some(())
        })
        .await;
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert_eq!(m.requests().len(), 3);
        done(&say(&core, "New turn.").await);
        let next = last_user(&m, 3);
        lacks! { &next; "req:p@" };
        has! { &next; HELD_LABEL, "hold: owner hold" };
    }
    // 2. Failed turn gets no automatic extra turn; next turn carries part once.
    {
        let refused = Reply::Status(
            400,
            json!({"error": {"message": "bad request (HTTP 400)"}}).to_string(),
        );
        let (_db, m, core) = start_alpha(
            "talk_rp_failed",
            rs! {
                rp_call("c_f", json!({"action": "add", "key": "f", "label": "Check F"})),
                refused,
                says("Recovered F."),
            },
        );
        ev_is(
            &say(&core, "Do F.").await,
            "talk.started run.started tool.started tool.completed error done",
        );
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert_eq!(m.requests().len(), 2);
        done(&say(&core, "Try next turn.").await);
        has! { &last_user(&m, 2); OPEN_LABEL, "req:f@r1", "Check F" };
    }
    // 3. Whole-request cancel_all retires active parts and keeps complete/replaced untouched.
    {
        let (db, m, core) = start_alpha(
            "talk_rp_cancel_all",
            rs! {
                rp_calls(vec![
                    ("c1", json!({"action": "add", "key": "a", "label": "A"})),
                    ("c2", json!({"action": "add", "key": "b", "label": "B"})),
                ]),
                rp_call("c3", json!({"action": "complete", "key": "a", "expected_revision": 1})),
                rp_call("c4", json!({"action": "cancel_all"})),
                says("Cancelled remaining."),
            },
        );
        done(&say(&core, "Do A and B, then cancel the rest.").await);
        settled(&db, &m, 4).await;
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert_eq!(m.requests().len(), 4);
        assert_eq!(part_state(&db, "a").await.0, "complete");
        assert_eq!(part_state(&db, "b").await.0, "cancelled");
    }
    // 4. Two destinations (alpha vs beta) stay strictly isolated.
    {
        let db = database("talk_rp_two_agents");
        db_batch(
            &db,
            "INSERT INTO world.agents(agent_id, model) VALUES ('alpha', 'test-model'), ('beta', 'test-model')",
        )
        .await;
        let (m, core) = run(
            &db,
            rs! {
                rp_call("c_a", json!({"action": "add", "key": "x", "label": "Alpha only X"})),
                says("Alpha done."),
                says("Alpha extra done."),
                says("Beta done."),
            },
        );
        done(&post(&core, "alpha", "Track X for alpha.").await);
        settled(&db, &m, 3).await;
        done(&post(&core, "beta", "Hello beta.").await);
        let beta_seen = last_user(&m, 3);
        lacks! { &beta_seen; "Alpha only X", "req:x@" };
    }
    // 5. Existing goal record linked via linked_kind = "goal" skips duplicate extra turn,
    //    and a fabricated/cross-agent goal id is refused.
    {
        let db = database("talk_rp_linked_goal");
        db_batch(
            &db,
            "INSERT INTO world.agents(agent_id, model) VALUES ('alpha', 'test-model'), ('beta', 'test-model');",
        )
        .await;
        let alpha_goal: String = db_one(
            &db,
            "WITH c AS (INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt) VALUES (gen_random_uuid(), 'alpha', 'goal', 'g') RETURNING conversation_id),
                  g AS (INSERT INTO goals.goals (goal_id, agent, title, direction, state, conversation_id) SELECT gen_random_uuid(), 'alpha', 'Alpha goal', 'Do alpha', 'open', conversation_id FROM c RETURNING goal_id)
             SELECT goal_id::text FROM g",
        )
        .await;
        let beta_goal: String = db_one(
            &db,
            "WITH c AS (INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt) VALUES (gen_random_uuid(), 'beta', 'goal', 'g') RETURNING conversation_id),
                  g AS (INSERT INTO goals.goals (goal_id, agent, title, direction, state, conversation_id) SELECT gen_random_uuid(), 'beta', 'Beta goal', 'Do beta', 'open', conversation_id FROM c RETURNING goal_id)
             SELECT goal_id::text FROM g",
        )
        .await;
        let (m, core) = run(
            &db,
            rs! {
                rp_call("c_bad", json!({"action": "add", "key": "bad", "label": "Cross-agent", "linked_kind": "goal", "linked_id": beta_goal})),
                rp_call("c_ok", json!({"action": "add", "key": "g1", "label": "Own goal", "linked_kind": "goal", "linked_id": alpha_goal})),
                says("Linked to existing goal."),
            },
        );
        done(&post(&core, "alpha", "Track alpha goal.").await);
        settled(&db, &m, 3).await;
        has! { &all_text(&m, 1); "no goal record" };
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert_eq!(m.requests().len(), 3);
        assert_eq!(
            db_one::<i64>(
                &db,
                "SELECT count(*) FROM talk.request_parts WHERE key = 'bad'"
            )
            .await,
            0
        );
        assert_eq!(
            db_one::<String>(
                &db,
                "SELECT linked_kind || ':' || linked_id FROM talk.request_parts WHERE key = 'g1'"
            )
            .await,
            format!("goal:{alpha_goal}")
        );
    }
    // 6. Explicit stop during startup (after setup commits carry marks, before launch completes)
    //    preserves stop suppression so the next ordinary turn does not re-carry the stopped part.
    {
        let db = alpha_db("talk_rp_startup_stop");
        db_exec(
            &db,
            "UPDATE world.agents SET context_window = $1 WHERE agent_id = 'alpha'",
            &[&WINDOW],
        )
        .await;
        let filler: String = (1..700_u64)
            .map(|n| format!("w{:06x}", n * 2_654_435_761 % 0xff_ffff))
            .collect::<Vec<_>>()
            .join(" ");
        let (release, gate) = mpsc::channel::<()>();
        let gate = std::sync::Mutex::new(Some(gate));
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls_ref = std::sync::Arc::clone(&calls);
        let m = Magpie::answering(move |_| {
            match calls_ref.fetch_add(1, std::sync::atomic::Ordering::SeqCst) {
                0 => Reply::Stream(vec![format!("Long filler. {filler}")], Some(usage(500, 3))),
                1 => rp_call(
                    "c_s",
                    json!({"action": "add", "key": "s", "label": "Carried startup part"}),
                ),
                2 => Reply::Status(
                    400,
                    json!({"error": {"message": "bad request (HTTP 400)"}}).to_string(),
                ),
                3 => {
                    if let Some(rx) = gate.lock().unwrap().take() {
                        let _ = rx.recv();
                    }
                    says(SUMMARY)
                }
                _ => says("Fresh post-stop turn."),
            }
        });
        let core = Core::start(&db, &m);
        done(&say(&core, "Seed long history.").await);
        ev_is(
            &say(&core, "Open part S.").await,
            "talk.started run.started tool.started tool.completed error done",
        );
        db_batch(&db, "UPDATE talk.conversations SET stale = true").await;
        let (mut t3, mut b3) = (
            send(&core, "alpha", "Trigger startup compact.").await,
            String::new(),
        );
        // Wait until setup() committed carried_turn_id AND compact() is blocked inside Magpie.
        until("startup carry committed", || async {
            db_one::<bool>(
                &db,
                "SELECT carried_turn_id IS NOT NULL FROM talk.request_parts WHERE key = 's'",
            )
            .await
            .then_some(())
        })
        .await;
        until_requests(&m, 4).await;
        assert_eq!(stop(&core, "alpha", Some(TOKEN)).await.status(), 204);
        read(&mut t3, &mut b3, None).await;
        let _ = release.send(());
        until("startup-stopped turn settled", || async {
            (turns(&db).await.last().map(String::as_str) == Some("interrupted")).then_some(())
        })
        .await;
        assert!(
            db_one::<bool>(
                &db,
                "SELECT stopped_at IS NOT NULL FROM talk.request_parts WHERE key = 's'",
            )
            .await
        );
        done(&say(&core, "Next ordinary turn.").await);
        lacks! { &last_user(&m, 4); "req:s@", "Carried startup part" };
    }
    // 7. If a turn carrying an open part is interrupted by a restart and the retry turn then
    //    fails, the part stays eligible for the next ordinary turn.
    {
        let db = alpha_db("talk_rp_restart_retry_fail");
        let (release, gate) = mpsc::channel::<()>();
        let gate = std::sync::Mutex::new(Some(gate));
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls_ref = std::sync::Arc::clone(&calls);
        let refused = || {
            Reply::Status(
                400,
                json!({"error": {"message": "bad request (HTTP 400)"}}).to_string(),
            )
        };
        let m = Magpie::answering(move |_| {
            match calls_ref.fetch_add(1, std::sync::atomic::Ordering::SeqCst) {
                0 => rp_call(
                    "c_r",
                    json!({"action": "add", "key": "r", "label": "Survive restart retry failure"}),
                ),
                1 => refused(),
                2 => {
                    if let Some(rx) = gate.lock().unwrap().take() {
                        let _ = rx.recv();
                    }
                    says("Interrupted before finish.")
                }
                3 => refused(),
                _ => says("Recovered after retry failure."),
            }
        });
        let core = Core::start(&db, &m);
        ev_is(
            &say(&core, "Open part R.").await,
            "talk.started run.started tool.started tool.completed error done",
        );
        let _inflight = send(&core, "alpha", "Carry R then restart.").await;
        until_requests(&m, 3).await;
        has! { &last_user(&m, 2); OPEN_LABEL, "req:r@r1" };
        drop(_inflight);
        drop(core);
        let _ = release.send(());
        let core2 = Core::start(&db, &m);
        ev_is(
            &say(&core2, "Retry R then fail.").await,
            "talk.started run.started error done",
        );
        has! { &last_user(&m, 3); OPEN_LABEL, "req:r@r1" };
        done(&say(&core2, "Carry R on next turn.").await);
        has! { &last_user(&m, 4); OPEN_LABEL, "req:r@r1", "Survive restart retry failure" };
    }
}
