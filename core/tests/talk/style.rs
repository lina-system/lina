//! End-to-end tests for learned talking style lines, own-words enforcement, frozen briefing
//! placement, goal/run exclusion, and permanent forgetting (lina#564).

use uuid::Uuid;

use super::*;
use lina_core::memory::briefing::Briefing;
use lina_core::memory::style::{
    self, BehaviorCode, GoalContext, StateContext, StyleContext, TimeContext,
};

const RULES_HEADING: &str = "## The person's fixed rules\n";
const PERSON_HEADING: &str = "## The person\n";

fn ignore_background(req: &Request) -> Option<Reply> {
    if let Some(reply) = source_facts(req) {
        return Some(reply);
    }
    let has_tools = req.body["tools"].as_array().is_some_and(|t| !t.is_empty());
    (!has_tools).then(|| says(r#"{"conclusions":[]}"#))
}

#[tokio::test]
async fn rule_refuses_partial_and_reworded_sentences_and_accepts_verbatim_sentence() {
    let r = rs! {
        rcalls! {
            "call_partial" => rule {"action":"add","text":"be rude"};
            "call_reword" => rule {"action":"add","text":"Always be polite."};
            "call_exact" => rule {"action":"add","text":"Never be rude."}
        },
        says("Saved.")
    };
    let (db, m, core) = start_alpha("style_own_words", r);
    say_ok(&core, "Never be rude.").await;
    let sent = m.requests();
    assert!(result_of(&sent[1].body, "call_partial")["error"].is_string());
    assert!(result_of(&sent[1].body, "call_reword")["error"].is_string());
    assert!(result_of(&sent[1].body, "call_exact")["id"].is_string());
    assert_eq!(
        q1::<String>(&db, "SELECT statement FROM memory.standing_rules", &[]).await,
        "Never be rude."
    );
}

#[tokio::test]
async fn style_correction_captures_candidate_adopts_through_gate_places_after_rules_and_excludes_goals_and_runs()
 {
    let r = rs! {
        rcall!("call_style", rule {
            "action": "correct",
            "about": "style",
            "text": "Just give me the answer.",
            "reason": "too long",
            "context_goal": "goal_running"
        }),
        says("Understood."),
        says("Here is the reply."),
        rcall!("call_open", goal_open {
            "title": "Check report",
            "purpose": "Verify quarterly numbers",
            "direction": "Review totals.",
            "expected": "Quarterly totals verified.",
            "how": "proceed"
        }),
        says("Opened."),
        says("Goal session ready."),
        says("Updated.")
    };
    // Route background refiner calls away from the script so backdating turns to expire
    // the prompt cache never lets the person refiner consume `call_open`.
    let db = alpha_db("style_capture_gate_place");
    let m = Magpie::start_with_background(r, ignore_background);
    let core = Core::start(&db, &m);
    let own = owner(&db).await;
    // Plant one fixed rule so we can assert ordering (fixed rules before style block before person card).
    own.execute(
        "INSERT INTO memory.standing_rules (rule_id, version, kind, scope, agent_id, statement, source_uid, said_at, recorded_by, status)
         VALUES (gen_random_uuid(), 1, 'conduct', 'agent', 'agent:alpha', 'Keep numbers exact.', 'old', '2026-12-01 00:00+00', 'agent:alpha', 'active')",
        &[],
    )
    .await
    .unwrap();
    own.execute(
        "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth, person)
         VALUES ('person:owner', '*', 'person', 'owner', '', 'owner')",
        &[],
    )
    .await
    .unwrap();
    own.execute(
        "INSERT INTO memory.lines (agent_id, page_slug, at, grade, text)
         VALUES ('*', 'person:owner', '2026-12-01', 'owner', 'Works in Seoul.')",
        &[],
    )
    .await
    .unwrap();

    // 1. Single style correction writes memory.corrections(about='style') + candidate on person:owner@alpha.
    say_ok(&core, "That was too long. Just give me the answer.").await;
    let corr: (String, String, String) = {
        let row = own
            .query_one(
                "SELECT about, reason, detail->>'statement' FROM memory.corrections WHERE about = 'style'",
                &[],
            )
            .await
            .unwrap();
        (row.get(0), row.get(1), row.get(2))
    };
    assert_eq!(
        corr,
        (
            "style".into(),
            "too long".into(),
            "Just give me the answer.".into()
        )
    );
    let (style_id, page_slug, status): (Uuid, String, String) = {
        let row = own
            .query_one(
                "SELECT style_id, page_slug, status FROM memory.style_lines",
                &[],
            )
            .await
            .unwrap();
        (row.get(0), row.get(1), row.get(2))
    };
    assert_eq!(page_slug, "person:owner@alpha");
    assert_eq!(status, "candidate");
    // Single remark stays candidate -> never reaches the conversation prompt.
    let first_sys = sys(&m.requests()[0]).to_owned();
    assert!(!first_sys.contains(style::HEADING));

    // 2. Seed two additional conversations on a second day for the spoken style line -> adopts.
    //    Also seed a behavioral signal (BriefReplies) in 1 conversation (stays candidate)
    //    vs 3 conversations across 2 days (adopts as fixed core sentence only).
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let alpha = AgentId::new("alpha");
    let ctx_evening = StyleContext {
        goal: GoalContext::NoGoal,
        time: TimeContext::Evening,
        state: StateContext::Any,
    };
    let mut seeded = Vec::new();
    for (idx, ts) in [
        "2026-12-01T12:00:00Z",
        "2026-12-02T12:00:00Z",
        "2026-12-03T12:00:00Z",
    ]
    .into_iter()
    .enumerate()
    {
        let conv = Uuid::new_v4();
        let uid = format!("alpha:seed:{idx}");
        own.execute(
            "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
             VALUES ($1, 'alpha', 'goal', 'sys')",
            &[&conv],
        )
        .await
        .unwrap();
        let turn = Uuid::new_v4();
        own.execute(
            "INSERT INTO talk.turns (turn_id, conversation_id, agent_id, state, model, reasoning_effort)
             VALUES ($1, $2, 'alpha', 'complete', 'm', 'low')",
            &[&turn, &conv],
        )
        .await
        .unwrap();
        let conv_text = conv.to_string();
        own.execute(
            "INSERT INTO talk.messages (uid, source, conversation_id, turn_id, agent_id, role, speaker, grade, scope, content, content_sha256, native, ts)
             VALUES ($1, 'agent', $2, $3, 'alpha', 'user', 'owner', 'owner', 'agent', 'Just give me the answer.', 'sha', $4, $5::text::timestamptz)",
            &[
                &uid,
                &conv_text,
                &turn,
                &json!({"input": {"parts": [{"type": "text", "text": "Just give me the answer."}]}}),
                &ts,
            ],
        )
        .await
        .unwrap();
        seeded.push((conv, uid, ts));
    }
    store
        .scoped(&alpha, async |tx| {
            // Two more conversations on a later day promote the spoken correction.
            for (conv, uid, ts) in &seeded[..2] {
                style::record_said_evidence(
                    tx,
                    "owner",
                    *conv,
                    uid,
                    "Just give me the answer.",
                    StyleContext {
                        goal: GoalContext::GoalRunning,
                        time: TimeContext::Any,
                        state: StateContext::Any,
                    },
                    None,
                    1,
                    Some(&ts[..10]),
                    Some(ts),
                )
                .await?;
            }
            // One BriefReplies signal stays candidate; three across 2+ days adopt as fixed sentence.
            for (idx, (conv, uid, ts)) in seeded.iter().enumerate() {
                let rec = style::record_behavior_evidence(
                    tx,
                    "owner",
                    *conv,
                    uid,
                    BehaviorCode::BriefReplies,
                    ctx_evening,
                    1,
                    Some(&ts[..10]),
                    Some(ts),
                )
                .await?;
                if idx < 2 {
                    assert_eq!(rec.status, style::StyleStatus::Candidate);
                } else {
                    assert_eq!(rec.status, style::StyleStatus::Adopted);
                }
            }
            Ok(())
        })
        .await
        .unwrap();

    // Force stale prompt so the next app conversation turn re-renders the frozen briefing.
    own.execute(
        "UPDATE talk.conversations SET system_prompt = 'stale' WHERE agent_id = 'alpha' AND kind = 'app'",
        &[],
    )
    .await
    .unwrap();
    // Refresh trigger: send a new message after marking a prior briefing line stale? We update last_turn idle.
    own.execute(
        "UPDATE talk.turns SET ended_at = now() - interval '2 hours' WHERE agent_id = 'alpha'",
        &[],
    )
    .await
    .unwrap();

    say_ok(&core, "Hello again.").await;
    let app_sys = sys(&m.requests()[2]).to_owned();
    let rules_pos = app_sys.find(RULES_HEADING).expect("fixed rules present");
    let style_pos = app_sys.find(style::HEADING).expect("style block present");
    let person_pos = app_sys.find(PERSON_HEADING).expect("person card present");
    assert!(rules_pos < style_pos && style_pos < person_pos);

    // Every bullet inside the style block holds only the person's verbatim sentence or a fixed core sentence.
    let style_section = app_sys[style_pos..person_pos].trim_end();
    for bullet in style_section.lines().filter(|l| l.starts_with("- ")) {
        assert!(
            style::is_valid_rendered_bullet(bullet, &["Just give me the answer."]),
            "non-verbatim or model-authored bullet: {bullet}"
        );
    }

    // 3. Goal session gets NO style block, and run brief (Briefing::default) gets NO style block.
    say_ok(&core, "Check report.").await;
    let goal_id: String = db_one(
        &db,
        "SELECT goal_id::text FROM goals.goals WHERE agent = 'alpha'",
    )
    .await;
    done(&reply_to(&core, &goal_id, "Review totals.").await);
    let goal_sys = m
        .requests()
        .iter()
        .find(|req| {
            req.body["tools"]
                .as_array()
                .is_some_and(|t| t.iter().any(|x| x["function"]["name"] == "plan"))
        })
        .map(sys)
        .expect("goal request sent")
        .to_owned();
    assert!(!goal_sys.contains(style::HEADING));
    assert!(!goal_sys.contains("Just give me the answer."));
    // A run brief renders with Briefing::default(), which carries no style block.
    assert!(
        Briefing::default()
            .sections()
            .iter()
            .all(|s| !s.contains(style::HEADING))
    );

    // 4. Forgetting the style line via the forget path removes it from the next turn and spares memory.tastes.
    own.execute(
        "INSERT INTO memory.tastes (agent_id, target_kind, label, label_hash, valence, strength, origin, status, first_seen)
         VALUES ('alpha', 'topic', 'tea', 'h-tea', 'like', 0.5, 'exposure', 'active', '2026-12-01'::date)",
        &[],
    )
    .await
    .unwrap();
    let forget_ref = format!("style:{style_id}");
    // Run forget::run directly under a running owner turn message naming style:<uuid>.
    let turn_conv: Uuid = own
        .query_one(
            "SELECT conversation_id FROM talk.conversations WHERE agent_id = 'alpha' AND kind = 'app' ORDER BY created_at LIMIT 1",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    let order_turn = Uuid::new_v4();
    own.execute(
        "INSERT INTO talk.turns (turn_id, conversation_id, agent_id, state, model, reasoning_effort)
         VALUES ($1, $2, 'alpha', 'running', 'm', 'low')",
        &[&order_turn, &turn_conv],
    )
    .await
    .unwrap();
    let order_text = format!("Forget {forget_ref}");
    let turn_conv_text = turn_conv.to_string();
    own.execute(
        "INSERT INTO talk.messages (uid, source, conversation_id, turn_id, agent_id, role, speaker, grade, scope, content, content_sha256, native, ts)
         VALUES ('alpha:forget_style', 'agent', $1, $2, 'alpha', 'user', 'owner', 'owner', 'agent', $3, 'sha', $4, now())",
        &[
            &turn_conv_text,
            &order_turn,
            &order_text,
            &json!({"input": {"parts": [{"type": "text", "text": order_text}]}}),
        ],
    )
    .await
    .unwrap();
    let outcome = lina_core::memory::forget::run(
        &store,
        None,
        &alpha,
        order_turn,
        &[lina_core::memory::forget::TargetRef::Style(style_id)],
        lina_core::memory::forget::Scope::Item,
    )
    .await
    .unwrap();
    assert_eq!(outcome.forgotten, vec![forget_ref]);
    assert_eq!(
        q1::<String>(
            &db,
            "SELECT status FROM memory.style_lines WHERE style_id = $1",
            &[&style_id],
        )
        .await,
        "forgotten"
    );
    assert_eq!(
        q1::<String>(
            &db,
            "SELECT status::text FROM memory.tastes WHERE agent_id = 'alpha' AND label = 'tea'",
            &[],
        )
        .await,
        "active"
    );
    // Mark the synthetic forget turn complete so the next turn starts cleanly and refreshes the prompt.
    own.execute(
        "UPDATE talk.turns SET state = 'complete', ended_at = now() WHERE turn_id = $1",
        &[&order_turn],
    )
    .await
    .unwrap();
    say_ok(&core, "One more question.").await;
    let after_forget = sys(m.requests().last().unwrap()).to_owned();
    assert!(!after_forget.contains("Just give me the answer."));
    assert!(after_forget.contains(BehaviorCode::BriefReplies.fixed_sentence()));
}

#[tokio::test]
async fn short_owner_reply_to_long_assistant_reply_records_behavior_candidate_automatically() {
    let long = "Here is a very detailed explanation. ".repeat(15);
    let r = rs! {
        says(&long),
        rcall!("call_list", rule {"action": "list"}),
        says("Got it.")
    };
    let (db, m, core) = start_alpha("style_behavior_live", r);
    say_ok(&core, "Explain everything in detail.").await;
    say_ok(&core, "Ok, thanks.").await;
    assert_eq!(
        q1::<String>(
            &db,
            "SELECT behavior_code FROM memory.style_lines WHERE kind = 'behavior'",
            &[],
        )
        .await,
        "brief_replies"
    );
    assert_eq!(
        q1::<String>(
            &db,
            "SELECT status FROM memory.style_lines WHERE kind = 'behavior'",
            &[],
        )
        .await,
        "candidate"
    );
    let listed = result_of(&m.requests()[2].body, "call_list");
    let styles = listed["styles"]
        .as_array()
        .expect("rule list returns styles");
    assert_eq!(styles.len(), 1);
    assert!(
        styles[0]["id"]
            .as_str()
            .is_some_and(|id| id.starts_with("style:"))
    );
    assert_eq!(styles[0]["behavior_code"], "brief_replies");
}

#[tokio::test]
async fn delayed_reply_to_bulleted_list_records_detailed_and_follow_up_signals() {
    let list_reply = "Here are the options:\n- Option A: keep the current schedule.\n- Option B: shift to Tuesday.\nWhich works better?";
    let detailed = "Let's review both carefully: Option A fits my morning meetings on Monday, whereas Option B gives the team another full day to send their draft notes before we decide together.";
    let r = rs! {
        says(list_reply),
        says("Noted.")
    };
    let (db, _m, core) = start_alpha("style_delayed_list_reply", r);
    say_ok(&core, "What are the options?").await;
    let own = owner(&db).await;
    own.execute(
        "UPDATE talk.messages SET ts = now() - interval '2 hours' WHERE agent_id = 'alpha'",
        &[],
    )
    .await
    .unwrap();
    say_ok(&core, detailed).await;
    let codes: Vec<String> = own
        .query(
            "SELECT behavior_code FROM memory.style_lines WHERE kind = 'behavior' ORDER BY behavior_code",
            &[],
        )
        .await
        .unwrap()
        .into_iter()
        .map(|row| row.get(0))
        .collect();
    assert_eq!(codes, vec!["detailed_replies", "follow_up_questions"]);
}
