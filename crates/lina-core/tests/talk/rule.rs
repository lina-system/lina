use super::*;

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
