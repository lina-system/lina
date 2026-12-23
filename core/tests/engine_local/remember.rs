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
    let reading = turn(&c, 4, "Yes.", &["Rowan loves pottery."], "Noted.").await;

    for refused in [&dog[0], &offer[0], &reading[0]] {
        assert_eq!(refused["reason"], "acknowledgement", "{refused}");
    }
    for kept in [&dog[1], &cat[0]] {
        assert!(kept["kept"].is_string(), "{kept}");
    }
    let stored: Vec<String> = col(
        &c.owner,
        "SELECT text FROM memory.lines ORDER BY line_id",
        &[],
    )
    .await;
    assert_eq!(stored, [DOG, NO_CAT]);
}
