use super::*;

const TERM_ID: &str = "22222222-2222-4222-8222-222222222222";

#[tokio::test]
async fn rule_records_lists_and_withdraws_scoped_korean_terms() {
    let r = rs! {
        rcalls! {
            "t_add" => rule {"action":"correct","term":{"avoid":"슬롯","use":"시간대","subject":"결제 일정"}};
            "t_dup" => rule {"action":"correct","term":{"avoid":"슬롯","use":"시간대","subject":"결제 일정"}}
        },
        says("시간대로 부를게요."),
        rcall!("t_list", rule {"action":"list"}),
        says("목록."),
        rcall!("t_end", rule {"action":"end","id":TERM_ID}),
        says("철회했습니다."),
        rcall!("t_after", rule {"action":"list"}),
        says("비어 있습니다."),
        rcall!("t_replace", rule {"action":"correct","term":{"avoid":"시간대","use":"구간","subject":"결제 일정"}}),
        says("구간으로 부를게요.")
    };
    let db = alpha_db("rule_korean_terms");
    let own = owner(&db).await;
    let m = Magpie::start_with_background(r, |req| {
        sys(req)
            .contains("explicit atomic facts")
            .then(|| says(r#"{"conclusions":[]}"#))
    });
    let core = Core::start(&db, &m);

    // Seed an existing active term owned by default owner so we can test real `rule(action="end", id=TERM_ID)`.
    let seeded_conv: uuid::Uuid = own
        .query_one(
            "WITH c AS (
                  INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
                  VALUES (gen_random_uuid(), 'alpha', 'app', 'BASE')
                  ON CONFLICT (agent_id, holder) WHERE kind = 'app'
                  DO UPDATE SET system_prompt = EXCLUDED.system_prompt
                  RETURNING conversation_id
              ),
                  t AS (INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
                        SELECT gen_random_uuid(), 'alpha', conversation_id, 'complete', 'test-model', 'low' FROM c RETURNING conversation_id, turn_id),
                  m AS (INSERT INTO talk.messages (uid, source, agent_id, conversation_id, turn_id, role, speaker, grade, scope, content, content_sha256, native, ts)
                        SELECT 'seed:term', 'agent', 'alpha', conversation_id::text, turn_id, 'user', 'owner', 'owner', 'agent', '운항 점검에서는 대시보드 대신 현황판으로 불러 줘.', 'sha-seed',
                               jsonb_build_object('input', jsonb_build_object('parts', jsonb_build_array(jsonb_build_object('type','text','text','운항 점검에서는 대시보드 대신 현황판으로 불러 줘.')))), now()
                        FROM t)
             SELECT conversation_id FROM t",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    own.execute(
        "INSERT INTO memory.corrections (correction_id, agent_id, conversation_id, message_uid, said, about, detail)
         VALUES (gen_random_uuid(), 'alpha', $1, 'seed:term', '운항 점검에서는 대시보드 대신 현황판으로 불러 줘.', 'work', $2)",
        &[
            &seeded_conv,
            &json!({"terms": [{"id": TERM_ID, "avoid": "대시보드", "use": "현황판", "subject": "운항 점검", "person": "owner", "status": "active", "source_uid": "seed:term"}]}),
        ],
    )
    .await
    .unwrap();

    let words = "결제 일정 얘기에서는 '슬롯' 대신 '시간대'라고 불러 줘.";
    say_ok(&core, words).await;
    say_ok(&core, "용어 목록 보여 줘.").await;
    say_ok(&core, "운항 점검 용어 철회해 줘.").await;
    say_ok(&core, "남은 용어 알려 줘.").await;
    say_ok(
        &core,
        "결제 일정 얘기에서는 '시간대' 대신 '구간'이라고 불러 줘.",
    )
    .await;

    let sent = m.requests();
    assert_eq!(result_of(&sent[1].body, "t_add")["scope"], "person+subject");
    assert_eq!(result_of(&sent[1].body, "t_dup")["scope"], "person+subject");
    assert_eq!(
        result_of(&sent[1].body, "t_add")["term_id"],
        result_of(&sent[1].body, "t_dup")["term_id"]
    );
    let listed = result_of(&sent[3].body, "t_list");
    assert_eq!(listed["terms"].as_array().unwrap().len(), 2);
    assert!(sys(&sent[4]).contains("현황판"));
    assert!(!sys(&sent[5]).contains("현황판"));
    assert_eq!(result_of(&sent[5].body, "t_end")["status"], "ended");
    let after = result_of(&sent[7].body, "t_after");
    assert_eq!(after["terms"].as_array().unwrap().len(), 1);
    assert!(sys(&sent[8]).contains(r#"use "시간대" instead of "슬롯""#));
    assert!(sys(&sent[9]).contains(r#"use "구간" instead of "시간대""#));
    assert!(!sys(&sent[9]).contains(r#"use "시간대""#));
    assert_eq!(
        result_of(&sent[9].body, "t_replace")["scope"],
        "person+subject"
    );
    assert_eq!(
        q1::<i64>(&db, "SELECT count(*) FROM memory.standing_rules", &[]).await,
        0
    );
}

#[tokio::test]
async fn quotation_relay_summary_and_invented_names_cannot_create_term_corrections() {
    let r = rs! {
        rcall!("q_blockquote", rule {"action":"correct","term":{"avoid":"슬롯","use":"시간대","subject":"결제 일정"}}), says("거절."),
        rcall!("q_relay", rule {"action":"correct","term":{"avoid":"슬롯","use":"시간대","subject":"결제 일정"}}), says("거절."),
        rcall!("q_summary", rule {"action":"correct","term":{"avoid":"슬롯","use":"시간대","subject":"결제 일정"}}), says("거절."),
        rcall!("q_pasted", rule {"action":"correct","term":{"avoid":"슬롯","use":"시간대","subject":"결제 일정"}}), says("거절."),
        rcall!("q_forwarded", rule {"action":"correct","term":{"avoid":"슬롯","use":"시간대","subject":"결제 일정"}}), says("거절."),
        rcall!("q_invented", rule {"action":"correct","term":{"avoid":"슬롯","use":"예약구간","subject":"결제 일정"}}), says("거절."),
        rcall!("q_add", rule {"action":"add","term":{"avoid":"슬롯","use":"시간대","subject":"결제 일정"}}), says("거절.")
    };
    let db = alpha_db("rule_korean_terms_guards");
    let m = Magpie::start_with_background(r, |req| {
        sys(req)
            .contains("explicit atomic facts")
            .then(|| says(r#"{"conclusions":[]}"#))
    });
    let core = Core::start(&db, &m);

    say_ok(&core, "> 결제 일정에서는 '슬롯' 대신 '시간대'라고 불러 줘.").await;
    say_ok(&core, "민수님이 결제 일정에서는 슬롯 대신 시간대라고 쓰래.").await;
    say_ok(&core, "자동 요약: 결제 일정에서는 슬롯 대신 시간대를 사용.").await;
    let pasted =
        json!({"parts":[{"type":"pasted","text":"결제 일정에서는 슬롯 대신 시간대라고 해 줘."}]});
    done(&frames(&whole(talk(&core, "alpha", pasted).await).await));
    let forwarded = json!({"parts":[{"type":"forwarded","from":"mail","text":"결제 일정에서는 슬롯 대신 시간대라고 해 줘."}]});
    done(&frames(&whole(talk(&core, "alpha", forwarded).await).await));
    say_ok(&core, "결제 일정에서는 슬롯 말고 그냥 쉽게 풀어 써 줘.").await;
    say_ok(&core, "결제 일정에서는 '슬롯' 대신 '시간대'라고 불러 줘.").await;

    let sent = m.requests();
    for (idx, call_id) in [
        (1, "q_blockquote"),
        (3, "q_relay"),
        (5, "q_summary"),
        (7, "q_pasted"),
        (9, "q_forwarded"),
        (11, "q_invented"),
        (13, "q_add"),
    ] {
        let res: Value = result_of(&sent[idx].body, call_id);
        assert!(res["error"].is_string(), "{call_id} should fail: {res}");
    }
    assert_eq!(
        q1::<i64>(&db, "SELECT count(*) FROM memory.corrections", &[]).await,
        0
    );
    assert_eq!(
        q1::<i64>(&db, "SELECT count(*) FROM memory.standing_rules", &[]).await,
        0
    );
}
