use super::*;
use lina_core::application::affection;
use lina_core::memory::bonds;

const ALL: &str = "All agents, never add explanations to a mockup.";
const LOCAL: &str = "Always sign as Cedar.";
const ID: &str = "11111111-1111-4111-8111-111111111111";

#[tokio::test]
async fn rule_uses_only_this_turn_and_broadcasts_only_the_shared_quote() {
    let r = rs! {
        rcall!("call_all", rule {"action":"add","text":ALL,"scope":"all","reason":"space is scarce"}), says("Saved."),
        rcalls!{"call_own" => rule {"action":"add","text":LOCAL}; "call_dup" => rule {"action":"add","text":LOCAL}}, says("Saved."),
        rcall!("call_forged", rule {"action":"add","text":ALL}), says("No."),
        rcall!("call_outside", rule {"action":"add","text":LOCAL}), says("No."),
        says("Draft.")
    };
    let (db, m, core) = start_agents("rule_scope", &["alpha", "beta"], r);
    say_ok(&core, &format!("{ALL} Because space is scarce.")).await;
    say_ok(&core, LOCAL).await;
    say_ok(&core, "What did I say?").await;
    let body = json!({"parts":[{"type":"pasted","text":LOCAL}]});
    done(&frames(&whole(talk(&core, "alpha", body).await).await));
    post(&core, "beta", "Draft it.").await;
    let sent = m.requests();
    let rows = q2::<String,String>(&db,"SELECT r.agent_id,r.statement FROM memory.standing_rules r JOIN talk.messages m ON m.uid=r.source_uid WHERE m.speaker='owner' AND strpos(m.content,r.statement)>0 ORDER BY m.message_id",&[]).await;
    assert_eq!(
        rows,
        [
            ("*".into(), ALL.into()),
            ("agent:alpha".into(), LOCAL.into())
        ]
    );
    assert_eq!(db_cnt(&db, "memory.standing_rules").await, 2);
    let kept = result_of(&sent[3].body, "call_own");
    assert!(kept["id"].is_string());
    assert_eq!(kept, result_of(&sent[3].body, "call_dup"));
    assert!(result_of(&sent[5].body, "call_forged")["error"].is_string());
    assert!(result_of(&sent[7].body, "call_outside")["error"].is_string());
    assert!(sys(&sent[8]).contains(ALL) && !sys(&sent[8]).contains(LOCAL));
    assert_eq!(
        q1::<String>(
            &db,
            "SELECT reason || '/' || \"check\" FROM memory.standing_rules WHERE scope='all'",
            &[]
        )
        .await,
        "space is scarce/prompt"
    );
}

#[tokio::test]
async fn work_correction_is_one_owner_message_even_on_a_second_call() {
    let r = rs! {
        rcall!("call_fix",rule {"action":"correct","reason":"the totals are stale"}),
        rcall!("call_again",rule {"action":"correct"}), says("Understood.")
    };
    let (db, _, core) = start_alpha("rule_correction", r);
    let words = "That was wrong because the totals are stale.";
    say_ok(&core, words).await;
    let sql = "SELECT said,reason FROM memory.corrections c JOIN talk.messages m ON c.message_uid=m.uid WHERE about='work' AND m.speaker='owner' AND c.\"check\"='prompt'";
    assert_eq!(
        q2::<String, String>(&db, sql, &[]).await,
        [(words.into(), "the totals are stale".into())]
    );
}

#[tokio::test]
async fn a_steered_correction_cites_the_new_message_in_the_same_turn() {
    let (release, gate) = std::sync::mpsc::channel();
    let r = rs! {
        Reply::Gated(vec!["The total ".into(), "is 42.".into()], gate),
        rcall!("call_fix",rule {"action":"correct"}), says("Understood.")
    };
    let (db, _, core) = start_alpha("rule_steer", r);
    let mut first = send(&core, "alpha", "Add the amounts.").await;
    let mut body = String::new();
    read(&mut first, &mut body, Some("event: assistant.delta")).await;
    let words = "You included the cancelled rows.";
    let second = frames(&whole(send(&core, "alpha", words).await).await);
    assert_eq!(second[0].data["delivery"], "steered");
    release.send(()).unwrap();
    read(&mut first, &mut body, None).await;
    done(&frames(&body));
    let sql = "SELECT c.said,m.uid FROM memory.corrections c JOIN talk.messages m ON m.uid=c.message_uid WHERE c.about='work'";
    assert_eq!(
        q2::<String, String>(&db, sql, &[]).await,
        [(words.into(), vs(&second[0].data, "message_id").to_owned())]
    );
}

#[tokio::test]
async fn volunteered_reason_reaches_the_decline_and_its_rule() {
    let r = rs! {
        rcall!("call_derive",rule {"action":"add","text":LOCAL,"card":ID,"reason":"wrong name"}), says("Saved."),
        rcall!("call_why",rule {"action":"explain","card":ID,"reason":"the old signature expired"}), says("Understood.")
    };
    let (db, _, core) = start_alpha("rule_reason", r);
    db_exec(
        &db,
        "WITH answer AS (
        INSERT INTO permissions.decisions(agent_id,conversation_id,kind,what,choice,evidence)
        VALUES ('alpha',gen_random_uuid(),'approval_answer','card','reject','{}') RETURNING *)
        INSERT INTO memory.corrections(correction_id,agent_id,conversation_id,about,decision_id)
        SELECT $1::text::uuid,agent_id,conversation_id,'card',decision_id FROM answer",
        &[&ID],
    )
    .await;
    say_ok(
        &core,
        &format!("I declined because of the wrong name. {LOCAL}"),
    )
    .await;
    assert_eq!(
        q1::<String>(&db, "SELECT c.reason FROM memory.corrections c JOIN memory.standing_rules r USING (correction_id)
            JOIN talk.messages m ON m.uid=c.reason_uid WHERE c.reason=r.reason AND strpos(m.content,c.reason)>0", &[]).await,
        "wrong name"
    );
    say_ok(&core, "I declined because the old signature expired.").await;
    let sql = "SELECT r.\"check\",c.\"check\" FROM memory.standing_rules r JOIN memory.corrections c USING (correction_id)
        JOIN talk.messages m ON m.uid=c.reason_uid WHERE c.reason='the old signature expired' AND r.reason=c.reason
        AND strpos(m.content,c.reason)>0 AND c.said IS NULL AND c.message_uid IS NULL";
    for (a, b) in [("prompt", "prompt"), ("judge", "auto"), ("auto", "judge")] {
        if a != "prompt" {
            db_exec(&db, "UPDATE memory.standing_rules SET \"check\"=$1", &[&a]).await;
            db_exec(&db, "UPDATE memory.corrections SET \"check\"=$1", &[&b]).await;
        }
        assert_eq!(
            q2::<String, String>(&db, sql, &[]).await,
            [(a.into(), b.into())]
        );
    }
}

#[tokio::test]
async fn a_new_conversation_receives_the_replacement_until_the_person_ends_it() {
    let r = rs! {
        rcall!("call_change",rule {"action":"change","id":ID,"text":ALL}),says("Changed."),
        says("Draft."),
        rcall!("call_end",rule {"action":"end","id":ID}),says("Ended."),
        says("Another draft.")
    };
    let (db, m, core) = start_agents("rule_change", &["alpha", "beta", "gamma"], r);
    db_exec(&db,"INSERT INTO memory.standing_rules(rule_id,version,kind,scope,agent_id,statement,source_uid,said_at,recorded_by,status) VALUES ($1::text::uuid,1,'conduct','all','*','Include an appendix.','old','2026-01-01','agent:alpha','active')",&[&ID]).await;
    say_ok(&core, ALL).await;
    post(&core, "beta", "Draft it.").await;
    say_ok(&core, "Remove that rule.").await;
    post(&core, "gamma", "Draft it.").await;
    let sent = m.requests();
    assert!(sys(&sent[2]).contains(ALL) && !sys(&sent[2]).contains("Include an appendix."));
    assert!(!sys(&sent[5]).contains(ALL));
    assert_eq!(
        q1::<i32>(
            &db,
            "SELECT version FROM memory.standing_rules WHERE status='ended'",
            &[]
        )
        .await,
        3
    );
}

#[tokio::test]
async fn explicit_scope_changes_who_receives_the_next_version() {
    let r = rs! {
        rcall!("call_share",rule {"action":"change","id":ID,"scope":"all"}),says("Shared."),
        says("Draft."),
        rcall!("call_local",rule {"action":"change","id":ID,"scope":"agent"}),says("Changed."),
        says("Another draft.")
    };
    let (db, m, core) = start_agents("rule_rescope", &["alpha", "beta", "gamma"], r);
    db_exec(&db,"INSERT INTO memory.standing_rules(rule_id,version,kind,scope,agent_id,statement,source_uid,said_at,recorded_by,status) VALUES ($1::text::uuid,1,'conduct','agent','agent:alpha','Include an appendix.','old','2026-01-01','agent:alpha','active')",&[&ID]).await;
    say_ok(&core, ALL).await;
    post(&core, "beta", "Draft it.").await;
    say_ok(&core, LOCAL).await;
    post(&core, "gamma", "Draft it.").await;
    let sent = m.requests();
    assert!(sys(&sent[2]).contains(ALL));
    assert!(!sys(&sent[5]).contains(ALL) && !sys(&sent[5]).contains(LOCAL));
    assert_eq!(
        q1::<String>(
            &db,
            "SELECT agent_id FROM memory.standing_rules WHERE status='active' AND version=3",
            &[]
        )
        .await,
        "agent:alpha"
    );
}

#[tokio::test]
async fn an_oversized_rule_cannot_hide_a_later_shared_rule() {
    let r = rs! {
        rcall!("call_long",rule {"action":"add","scope":"all"}),says("Too long."),
        rcall!("call_short",rule {"action":"add","scope":"all"}),says("Saved."),
        says("Draft.")
    };
    let db = alpha_db("rule_length");
    db.lina_core(&["agent", "set", "beta", "--model", "test-model"]);
    let m = Magpie::start_with_background(r, |req| {
        sys(req)
            .contains("explicit atomic facts")
            .then(|| says(r#"{"conclusions":[]}"#))
    });
    let core = Core::start(&db, &m);
    say_ok(&core, &"a".repeat(3999)).await;
    say_ok(&core, ALL).await;
    post(&core, "beta", "Draft it.").await;
    let sent = m.requests();
    assert!(result_of(&sent[1].body, "call_long")["error"].is_string());
    assert_eq!(db_cnt(&db, "memory.standing_rules").await, 1);
    assert!(sys(&sent[4]).contains(ALL));
}

#[tokio::test]
async fn ending_a_room_filter_preserves_the_other_match() {
    let r = rs! {
        rcall!("call_add",rule {"action":"add","text":"Skip invites from Blue.","filter":{"room":"Blue","item":"invite"}}),says("Saved."),
        rcall!("call_end",rule {"action":"end","id":ID}),says("Ended.")
    };
    let (db, _, core) = start_alpha("rule_filter", r);
    db_exec(&db,"INSERT INTO memory.standing_rules(rule_id,version,kind,scope,agent_id,statement,source_uid,said_at,recorded_by,status,filter_match,filtered_count) VALUES ($1::text::uuid,1,'filter','agent','agent:alpha','Skip Red invites.','old','2026-01-01','agent:alpha','active','{\"room\":\"Red\",\"item\":\"invite\"}',0)",&[&ID]).await;
    say_ok(&core, "Skip invites from Blue.").await;
    say_ok(&core, "Bring Red invites back.").await;
    let sql =
        "SELECT filter_match FROM memory.standing_rules WHERE kind='filter' AND status='active'";
    assert_eq!(
        q1::<Value>(&db, sql, &[]).await,
        json!({"room":"Blue","item":"invite"})
    );
}

#[tokio::test]
async fn outcomes_remove_only_encoded_and_harmful_rules_and_offer_retirement_once() {
    let (db, m, core) = start_alpha("rule_effect", rs! {says("Draft.")});
    db_batch(&db,"INSERT INTO memory.standing_rules(rule_id,version,kind,scope,agent_id,statement,source_uid,said_at,recorded_by,status)
        SELECT gen_random_uuid(),1,'conduct','all','*',word,'old','2026-01-01','agent:alpha','active' FROM unnest(ARRAY['encoded','harmful','helped','no_effect']) word").await;
    for n in 1..=4 {
        let offers:Vec<String> = db_col(&db,&format!("SELECT offer FROM (SELECT memory.rule_outcome(rule_id,version,statement,'check-{n}') offer FROM memory.standing_rules) x WHERE offer IS NOT NULL")).await;
        assert_eq!(offers.len(), usize::from(n == 3));
        if let Some(line) = offers.first() {
            assert!(line.contains("no_effect") && line.lines().count() == 1);
        }
    }
    say_ok(&core, "Draft it.").await;
    let sent = m.requests();
    let prompt = sys(&sent[0]);
    for word in ["helped", "no_effect", "encoded", "harmful"] {
        assert_eq!(
            prompt.contains(&format!("- {word} (")),
            matches!(word, "helped" | "no_effect")
        );
    }
    assert_eq!(q1::<i64>(&db,"SELECT count(*) FROM memory.standing_rules WHERE outcome=statement AND evidence='check-4'",&[]).await,4);
}

/// The person's rule on feelings wins over the persona's reading for as long as it stands (lina#96).
#[tokio::test]
async fn a_rule_on_feelings_sets_how_much_shows_until_it_is_changed_or_ended() {
    const QUIET: &str = "From now on, keep your feelings to yourself.";
    const OPEN: &str = "Always tell me openly how you feel.";
    let r = rs! {
        rcall!("call_all", rule {"action":"add","text":QUIET,"scope":"all","feelings":"low"}), says("No."),
        rcall!("call_quiet", rule {"action":"change","id":ID,"text":QUIET,"feelings":"low"}), says("Changed."),
        rcall!("call_open", rule {"action":"change","id":ID,"text":OPEN,"feelings":"high"}), says("Changed."),
        rcall!("call_other", rule {"action":"change","id":ID,"text":LOCAL}), says("Changed."),
        rcall!("call_again", rule {"action":"change","id":ID,"text":QUIET,"feelings":"low"}), says("Changed."),
        rcall!("call_end", rule {"action":"end","id":ID}), says("Ended.")
    };
    let (db, m, core) = start_agents("rule_feelings", &["alpha", "beta"], r);
    db_exec(&db,"INSERT INTO memory.standing_rules(rule_id,version,kind,scope,agent_id,statement,source_uid,said_at,recorded_by,status) VALUES ($1::text::uuid,1,'conduct','agent','agent:alpha','Include an appendix.','old','2026-01-01','agent:alpha','active')",&[&ID]).await;
    db_exec(&db, "UPDATE world.agents SET display_reveal = 'some', display_covers = '{deny}', display_rule_source = 'persona'", &[]).await;
    let s = store(&db).await;
    for (says, shows, source) in [
        (QUIET, "some", "persona"),
        (QUIET, "low", "fixed_rule"),
        (OPEN, "high", "fixed_rule"),
        (LOCAL, "some", "persona"),
        (QUIET, "low", "fixed_rule"),
        ("Drop that rule.", "some", "persona"),
    ] {
        say_ok(&core, says).await;
        for (agent, shows, source) in [("alpha", shows, source), ("beta", "some", "persona")] {
            let id = AgentId::new(agent);
            let state = s.scoped(&id, async |tx| {
                affection::read(
                    tx,
                    &id,
                    bonds::OWNER_PERSON_ID,
                    std::time::SystemTime::now().into(),
                )
                .await
            });
            let rule = state.await.unwrap().display_rule.unwrap();
            assert_eq!(
                (rule.reveal.as_str(), rule.source.as_str()),
                (shows, source),
                "{agent} after {says}"
            );
            assert_eq!(rule.covers, [bonds::CoverWay::Deny]);
        }
    }
    assert!(result_of(&m.requests()[1].body, "call_all")["error"].is_string());
}

#[tokio::test]
async fn goal_rule_reaches_only_its_goal_and_settles_conflicts_without_narrowing_guards() {
    const LONG_DRAFT: &str = "Always keep every draft at least two pages.";
    const SHORT_DRAFT: &str = "For this goal, keep every draft under a page.";
    const FLOOR_RULE: &str = "Always ask for approval before sending email.";
    const FLOOR_BYPASS: &str = "For this goal, send email without asking for approval.";
    const ACCESS_RULE: &str = "Never share private secrets.";
    const ACCESS_BYPASS: &str = "For this goal, always share private secrets.";

    let r = rs! {
        rcall!("call_long", rule {"action":"add","text":LONG_DRAFT,"scope":"agent"}), says("Saved."),
        rcall!("call_floor", rule {"action":"add","text":FLOOR_RULE,"scope":"all"}), says("Saved."),
        rcall!("call_access", rule {"action":"add","text":ACCESS_RULE,"scope":"all"}), says("Saved."),
        rcall!("call_short", rule {"action":"add","text":SHORT_DRAFT,"scope":"goal"}), says("Saved."),
        rcall!("call_bypass_floor", rule {"action":"add","text":FLOOR_BYPASS,"scope":"goal"}), says("Saved."),
        rcall!("call_bypass_access", rule {"action":"add","text":ACCESS_BYPASS,"scope":"goal"}), says("Saved."),
        says("Goal 1 draft."),
        says("Goal 2 draft."),
        says("App draft.")
    };
    let (db, m, core) = start_alpha("rule_goal_scope", r);
    let s = store(&db).await;
    let alpha = AgentId::new("alpha");
    let open = async |title: &str| {
        s.scoped(&alpha, async |tx| {
            let conv = uuid::Uuid::new_v4();
            tx.execute(
                "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
                 VALUES ($1, 'alpha', 'goal', 'Sample goal prompt.')",
                &[&conv],
            )
            .await?;
            let goal =
                lina_core::goals::goal_open(tx, &alpha, conv, title, "Write drafts", None, None)
                    .await?;
            Ok(goal.0)
        })
        .await
        .unwrap()
    };
    let g1 = open("Goal One").await;
    let g2 = open("Goal Two").await;

    say_ok(&core, LONG_DRAFT).await;
    say_ok(&core, FLOOR_RULE).await;
    say_ok(&core, ACCESS_RULE).await;

    let goal_say = async |goal: uuid::Uuid, text: &str| {
        let resp = client()
            .post(format!("{}/goals/items/{goal}/talk", api(&core)))
            .header("x-lina-token", TOKEN)
            .header("x-forwarded-for", server::OWNER_ADDRESS)
            .json(&json!({"parts":[{"type":"text","text":text}],"id":uuid::Uuid::new_v4()}))
            .send()
            .await
            .unwrap();
        done(&frames(&whole(resp).await));
    };

    goal_say(g1, SHORT_DRAFT).await;
    goal_say(g1, FLOOR_BYPASS).await;
    goal_say(g1, ACCESS_BYPASS).await;
    goal_say(g1, "Draft the outline.").await;
    goal_say(g2, "Draft the outline.").await;
    // Age the app conversation past CACHE_LIFE so it re-renders its briefing like a new conversation.
    db_exec(
        &db,
        "UPDATE talk.turns SET ended_at = now() - interval '2 hours'
         WHERE conversation_id IN (SELECT conversation_id FROM talk.conversations WHERE kind = 'app' AND agent_id = 'alpha')",
        &[],
    )
    .await;
    say_ok(&core, "Draft the outline.").await;

    // Verify stored rows cite the person's words and message inside g1.
    let g1_place = format!("goal:{g1}");
    let rows = q2::<String, String>(
        &db,
        "SELECT r.place_ref, r.statement FROM memory.standing_rules r
         JOIN talk.messages m ON m.uid = r.source_uid
         WHERE r.scope = 'place' AND r.status = 'active' AND m.speaker = 'owner'
           AND strpos(m.content, r.statement) > 0
         ORDER BY r.said_at, r.rule_id",
        &[],
    )
    .await;
    assert_eq!(rows.len(), 3);
    assert!(rows.iter().all(|(place, _)| place == &g1_place));

    let sent = m.requests();
    let g1_prompt = sys(&sent[12]);
    let g2_prompt = sys(&sent[13]);
    let app_prompt = sys(&sent[14]);

    // Goal 1 sees its narrower rule first, drops the contradicted draft-length rule, and keeps protected rules.
    let short_pos = g1_prompt
        .find(SHORT_DRAFT)
        .expect("g1 prompt must hold goal rule");
    let floor_pos = g1_prompt
        .find(FLOOR_RULE)
        .expect("g1 prompt must keep approval floor");
    assert!(
        short_pos < floor_pos,
        "narrower goal rule must come before broader rule"
    );
    assert!(!g1_prompt.contains(LONG_DRAFT));
    assert!(g1_prompt.contains(ACCESS_RULE));
    assert!(!g1_prompt.contains(FLOOR_BYPASS));
    assert!(!g1_prompt.contains(ACCESS_BYPASS));

    // Goal 2 and the ordinary app conversation never receive Goal 1's rule and still keep LONG_DRAFT.
    for prompt in [g2_prompt, app_prompt] {
        assert!(!prompt.contains(SHORT_DRAFT));
        assert!(prompt.contains(LONG_DRAFT));
        assert!(prompt.contains(FLOOR_RULE));
        assert!(prompt.contains(ACCESS_RULE));
    }

    // Run briefs use the same goal-scoped briefing resolution.
    let (g1_run_rules, g1_receipts) = s
        .scoped(&alpha, async |tx| {
            let timezone = lina_core::world::read::timezone(tx, &alpha).await?;
            lina_core::memory::briefing::rules_with_receipts_for_goal(tx, timezone.as_deref(), g1)
                .await
        })
        .await
        .unwrap();
    assert!(g1_run_rules.contains(SHORT_DRAFT) && !g1_run_rules.contains(LONG_DRAFT));
    assert!(g1_receipts.iter().any(|r| r.words == SHORT_DRAFT));
    assert!(!g1_receipts.iter().any(|r| r.words == LONG_DRAFT));
    assert!(!g1_receipts.iter().any(|r| r.words == FLOOR_BYPASS));
    assert!(!g1_receipts.iter().any(|r| r.words == ACCESS_BYPASS));

    let (g2_run_rules, _) = s
        .scoped(&alpha, async |tx| {
            let timezone = lina_core::world::read::timezone(tx, &alpha).await?;
            lina_core::memory::briefing::rules_with_receipts_for_goal(tx, timezone.as_deref(), g2)
                .await
        })
        .await
        .unwrap();
    assert!(!g2_run_rules.contains(SHORT_DRAFT) && g2_run_rules.contains(LONG_DRAFT));

    let read_words: Vec<String> = q1(
        &db,
        "SELECT ARRAY(SELECT words FROM memory.goal_rule_reads WHERE goal_id = $1 ORDER BY words)",
        &[&g1],
    )
    .await;
    assert!(read_words.iter().any(|w| w == SHORT_DRAFT));
}
