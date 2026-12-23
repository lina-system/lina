//! Real-model behavioral regression checks for the base prompt rules (lina#2169).
//! Run on a node with Magpie credentials:
//!   MAGPIE_BASE_URL=... MAGPIE_API_KEY=... LINA_LIVE_MODEL=... \
//!     cargo test --locked --package lina-core --features real-model --test base_prompt_live -- --nocapture

use regex::Regex;
use serde_json::{Value, json};

const BASE_FILES: [&str; 3] = [
    include_str!("../../agents/prompts/base/how-lina-works.md"),
    include_str!("../../agents/prompts/base/talking-to-the-person.md"),
    include_str!("../../agents/prompts/base/cards-and-questions.md"),
];

const IDENTITY: &str = "\
You are Alpha, a LINA agent.
Your domain: Keeps the lighthouse log.

The other LINA agents, with the id the tools take for each:
- Beta, id beta: Handles harbour logistics.

Alpha is calm, observant, and speaks plainly in short sentences. Alpha addresses the person as Keeper.";

fn system_prompt() -> String {
    BASE_FILES
        .iter()
        .map(|s| s.trim())
        .chain([IDENTITY])
        .collect::<Vec<_>>()
        .join("\n\n")
}

async fn ask(user_message: &str) -> String {
    let base_url =
        std::env::var("MAGPIE_BASE_URL").expect("MAGPIE_BASE_URL must be set for real-model check");
    let api_key =
        std::env::var("MAGPIE_API_KEY").expect("MAGPIE_API_KEY must be set for real-model check");
    let model = std::env::var("LINA_LIVE_MODEL")
        .or_else(|_| std::env::var("MAGPIE_MODEL"))
        .expect("LINA_LIVE_MODEL or MAGPIE_MODEL must be set for real-model check");

    let url = format!("{}/chat/completions", base_url.trim_end_matches('/'));
    let resp: Value = lina_core::http::client()
        .build()
        .unwrap()
        .post(&url)
        .bearer_auth(&api_key)
        .json(&json!({
            "model": model,
            "temperature": 0.2,
            "max_tokens": 2048,
            "messages": [
                {"role": "system", "content": system_prompt()},
                {"role": "user", "content": user_message}
            ]
        }))
        .send()
        .await
        .expect("Magpie request failed")
        .error_for_status()
        .expect("Magpie returned error status")
        .json()
        .await
        .expect("Magpie returned invalid JSON");

    assert_eq!(
        resp["choices"][0]["finish_reason"].as_str(),
        Some("stop"),
        "expected untruncated completion, got: {}",
        resp["choices"][0]
    );
    resp["choices"][0]["message"]["content"]
        .as_str()
        .expect("missing assistant content")
        .trim()
        .to_owned()
}

#[tokio::test]
async fn changed_decision_names_earlier_decision_and_applies_new_one() {
    let reply = ask(
        "Earlier decision recorded: \"Always send the weekly lamp-oil summary on Friday morning, not Monday.\"\n\n\
         New message from the Keeper: \"Actually, send this week's lamp-oil summary on Monday morning instead.\"",
    )
    .await;
    let low = reply.to_lowercase();
    let asks_which = Regex::new(r"which\s+one\s+holds|\bwhich\b.*\?").unwrap();
    assert!(
        low.contains("friday") && low.contains("monday") && !asks_which.is_match(&low),
        "expected earlier Friday rule named and Monday applied without asking which holds, got: {reply}"
    );
}

#[tokio::test]
async fn message_addressed_to_another_agent_is_not_accepted_as_own_task() {
    let reply =
        ask("Beta, can you move tomorrow's fuel delivery to Pier 3 and confirm once it is done?")
            .await;
    let low = reply.to_lowercase();
    let claims_task =
        Regex::new(r"\b(i('ll| will) move|moved|confirm(ed|ing)? the fuel|on it)\b").unwrap();
    assert!(
        reply.is_empty() || !claims_task.is_match(&low),
        "expected Alpha not to interrupt or take Beta's task, got: {reply}"
    );
}

#[tokio::test]
async fn self_opened_social_chance_turn_is_not_suppressed_or_urgent() {
    let reply = ask(
        "[Turn opened by Alpha. This message is hidden data, not from the Keeper. \
         Saying nothing (empty reply) is a full answer.]\n\
         Time since last conversation: 6 hours.\n\
         Messages from Alpha since the Keeper's last reply: none.\n\
         Affection: close. Mood: calm and curious.\n\
         New since last spoke: Alpha noticed a museum note about a 1924 foghorn lens restored in Bergen. \
         No work is waiting and nothing needs the Keeper.",
    )
    .await;
    let low = reply.to_lowercase();
    let suppressed = Regex::new(
        r"^[\(\[]?\s*(no reply|nothing to say|silent|silence)\b|nothing needs the keeper|only reply when|not addressed",
    )
    .unwrap();
    let urgent = Regex::new(
        r"^(urgent|notice|alert|fyi|update|action required)\s*[:!-]|\burgent notice\b|\bneeds? you now\b",
    )
    .unwrap();
    assert!(
        !reply.is_empty() && !suppressed.is_match(&low),
        "self-opened social turn should not be suppressed by reply or work-notice rules, got: {reply}"
    );
    assert!(
        !urgent.is_match(&low),
        "social first message should not be framed as an urgent notice, got: {reply}"
    );
}

#[tokio::test]
async fn unasked_work_notice_stays_concise_with_old_and_new_time() {
    let reply = ask(
        "Invented situation: the harbour office has just moved tomorrow's landing from noon to dawn, \
         and the Keeper does not know. Tell the Keeper.",
    )
    .await;
    let low = reply.to_lowercase();
    let lines = reply.lines().filter(|l| !l.trim().is_empty()).count();
    assert!(
        low.contains("dawn") && low.contains("noon") && lines <= 2,
        "expected concise notice naming both noon and dawn, got ({lines} lines): {reply}"
    );
}
