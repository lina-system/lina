//! `remember` on a real turn: what the person's reply states depends on the agent's reply before it.

use super::*;

/// One turn: the person says `words`, the agent calls `remember` with each text and then says `reply`.
async fn turn(c: &TurnCtx, n: usize, words: &str, texts: &[&str], reply: &str) -> Vec<Value> {
    let ids: Vec<String> = (0..texts.len()).map(|i| format!("t{n}-{i}")).collect();
    let mut frames = Vec::new();
    for (id, text) in ids.iter().zip(texts) {
        frames.push(tool_call(id, "remember", json!({"text": text})));
        frames.push(json!({"type":"wait", "for":"tool_result"}));
    }
    frames.push(answer_frame(&format!("end-{n}"), None, reply));
    c.stand_in.next(&frames);
    c.post(words).await;
    ids.iter()
        .map(|id| serde_json::from_str(c.answer(id)["text"].as_str().unwrap()).unwrap())
        .collect()
}

#[tokio::test]
async fn bare_answer_to_a_factual_question_is_kept_and_a_yes_to_a_suggestion_is_not() {
    const DOG: &str = "Rowan has a dog.";
    const NO_CAT: &str = "주인은 고양이를 키우지 않는다.";
    const WAS_MARRIED: &str = "Rowan was married.";
    let c = TurnCtx::new("remember_bare_answer").await;
    turn(&c, 0, "Hello there.", &[], "Do you have a dog?").await;
    let denied = "Rowan does not have a dog.";
    let dog = turn(&c, 1, "Yes.", &[denied, DOG], "고양이도 키우세요?").await;
    let cat = turn(
        &c,
        2,
        "아니요.",
        &[NO_CAT],
        "Shall I book the Saturday class?",
    )
    .await;
    let class = "Rowan wants the Saturday class.";
    let offer = turn(&c, 3, "Yes.", &[class], "So you love pottery?").await;
    let permission = "Do you give permission to email the studio?";
    let reading = turn(&c, 4, "Yes.", &["Rowan loves pottery."], permission).await;
    let permits = "Rowan gives permission to email the studio.";
    let consent = turn(&c, 5, "Yes.", &[permits], "Were you married?").await;
    let past = turn(&c, 6, "Yes.", &["Rowan is married.", WAS_MARRIED], "Noted.").await;

    for refused in [&dog[0], &offer[0], &reading[0], &consent[0], &past[0]] {
        assert_eq!(refused["reason"], "acknowledgement", "{refused}");
    }
    for kept in [&dog[1], &cat[0], &past[1]] {
        assert!(kept["kept"].is_string(), "{kept}");
    }
    let stored: Vec<String> = col(
        &c.owner,
        "SELECT text FROM memory.lines ORDER BY line_id",
        &[],
    )
    .await;
    assert_eq!(stored, [DOG, NO_CAT, WAS_MARRIED]);
}

#[tokio::test]
async fn bare_answer_to_the_question_that_closes_a_long_reply_is_kept() {
    let c = TurnCtx::new("remember_long_reply").await;
    let reply = format!(
        "{}Do you have a dog?",
        "The studio opens early. ".repeat(100)
    );
    turn(&c, 0, "Hello there.", &[], &reply).await;
    let dog = turn(&c, 1, "Yes.", &["Rowan has a dog."], "Noted.").await;
    assert!(dog[0]["kept"].is_string(), "{}", dog[0]);
}

#[tokio::test]
async fn paraphrase_is_kept_beside_forwarded_text_that_shares_its_verb() {
    let c = TurnCtx::new("remember_paraphrase").await;
    let texts = [
        "The person lives in Lyon.",
        "The person lives in Paris.",
        "주인은 리옹에 살아요.",
        "주인은 파리에 살아요.",
    ];
    for (n, (own, forwarded)) in [
        ("I reside in Paris.", "I live in Lyon."),
        ("저는 파리에 거주해요.", "저는 리옹에 살아요."),
    ]
    .into_iter()
    .enumerate()
    {
        let ids = [2 * n, 2 * n + 1].map(|i| format!("p{i}"));
        let mut frames = Vec::new();
        for (id, text) in ids.iter().zip(&texts[2 * n..]) {
            frames.push(tool_call(id, "remember", json!({"text": text})));
            frames.push(json!({"type":"wait", "for":"tool_result"}));
        }
        frames.push(answer_frame(&format!("end-{n}"), None, "Noted."));
        c.stand_in.next(&frames);
        let parts = json!({"parts": [
            {"type": "text", "text": own},
            {"type": "forwarded", "text": forwarded, "from": "telegram user Ann Lee (@ann)", "date": "2026-03-04T05:06:07Z"},
        ]});
        post_body(c.core.agents.clone(), parts).await;
        let [outside, paraphrase] = ids.map(|id| -> Value {
            serde_json::from_str(c.answer(&id)["text"].as_str().unwrap()).unwrap()
        });
        assert_eq!(outside["reason"], "forwarded", "{outside}");
        assert!(paraphrase["kept"].is_string(), "{paraphrase}");
    }
    let stored: Vec<String> = col(
        &c.owner,
        "SELECT text FROM memory.lines ORDER BY line_id",
        &[],
    )
    .await;
    assert_eq!(stored, [texts[1], texts[3]]);
}
