//! Compression through the talk path (lina#1078): once an answer's prompt reaches three quarters of the model's window,
//! or magpie refuses a request as too long, the next request holds a summary block in place of the older turns, and the
//! turn that crossed the line goes on.

use serde_json::{Value, json};

use crate::magpie::{Magpie, Reply, Request};
use crate::server::Core;
use crate::support::{self, Database};

use super::{Frame, alpha, data, events, owner, post, results, stored};

/// The sentence the summary refiner's system prompt keeps verbatim.
const PRESERVE: &str = "Preserve decisions, rationale, constraints, active tasks, file paths, commands, and specific values.";
/// A window whose tail is 3,000 characters and whose trigger is 3,000 prompt tokens.
const WINDOW: i32 = 4_000;
const UNDER: u64 = 500;
const OVER: u64 = 3_500;
/// Only the first turn and its summary hold it.
const PHRASE: &str = "자두맛호떡";
const SUMMARY: &str = "첫 턴: 사람이 자두맛호떡을 기억해 달라고 했고, 에이전트는 그러기로 했어요.";
const BLOCK: &str = "## Earlier in this conversation";
const LEFT_OUT: &str = "[The middle is left out here; open on this summary gives the whole text.]";
const TOO_LONG: &str =
    r#"{"error":{"code":"context_length_exceeded","message":"maximum context length exceeded"}}"#;

/// Alpha with a window of [`WINDOW`] tokens.
async fn small(database: &Database) {
    alpha(database);
    owner(database)
        .await
        .execute(
            "UPDATE memory.agents SET context_window = $1 WHERE agent_id = 'alpha'",
            &[&WINDOW],
        )
        .await
        .unwrap();
}

fn answer(text: &str, prompt_tokens: u64) -> Reply {
    Reply::Stream(
        vec![text.into()],
        Some(json!({"prompt_tokens": prompt_tokens})),
    )
}

/// The first turn's answer: PHRASE, then enough that the turn alone is larger than the tail.
fn old_answer() -> String {
    format!(
        "{PHRASE}을 기억해 둘게요. {}",
        "첫 턴의 긴 기록입니다, ok. ".repeat(250)
    )
}

/// Posts a message the turn completes, and returns the two messages it adds to the next request.
async fn exchange(core: &Core, message: &str) -> [Value; 2] {
    let frames = post(core, "alpha", message).await;
    completed(&frames);
    let said = data(&frames, "assistant.completed");
    [
        frames[1].data["user_message"].clone(),
        json!({"role": "assistant", "content": said[0]["content"]}),
    ]
}

/// The two earlier turns of a conversation, answered by the first two replies.
async fn earlier(core: &Core) -> [[Value; 2]; 2] {
    [
        exchange(core, "자두맛호떡 이야기를 기억해 주세요.").await,
        exchange(core, "두 번째 부탁이에요.").await,
    ]
}

fn completed(frames: &[Frame]) {
    let events = events(frames);
    assert_eq!(
        events[events.len() - 2..],
        ["run.completed", "done"],
        "{frames:?}"
    );
}

fn system(request: &Request) -> &str {
    request.body["messages"][0]["content"].as_str().unwrap()
}

/// The messages of a request after its system message.
fn messages(request: &Request) -> &[Value] {
    &request.body["messages"].as_array().unwrap()[1..]
}

/// The one summary in the store.
async fn summary_id(database: &Database) -> i64 {
    owner(database)
        .await
        .query_one("SELECT summary_id FROM memory.summaries", &[])
        .await
        .unwrap()
        .get(0)
}

/// Two turns, the second over the trigger, then a third whose compression takes `summary` as the model's answer to the
/// summary call. Returns the earlier turns and, of the third, the summary request and the request after it.
async fn crossed(database: &Database, summary: Reply) -> ([[Value; 2]; 2], Request, Request) {
    small(database).await;
    let magpie = Magpie::start(vec![
        answer(&old_answer(), UNDER),
        answer("두 번째 답이에요.", OVER),
        summary,
        answer("세 번째 답이에요.", UNDER),
    ]);
    let core = Core::start(database, &magpie);
    let turns = earlier(&core).await;

    let frames = post(&core, "alpha", "세 번째 부탁이에요.").await;

    completed(&frames);
    let [_, _, refine, request] = &magpie.requests()[..] else {
        panic!("{} requests", magpie.requests().len());
    };
    assert!(system(refine).contains(PRESERVE), "{}", refine.body);
    assert!(system(request).contains(BLOCK), "{}", request.body);
    let [_, second] = &turns;
    assert_eq!(
        messages(request),
        [
            second[0].clone(),
            second[1].clone(),
            frames[1].data["user_message"].clone()
        ]
    );
    (turns, refine.clone(), request.clone())
}

/// The turn after the trigger sends the summary in place of the old turn, which search still finds and open on the
/// summary gives back whole.
#[tokio::test]
async fn a_turn_over_the_trigger_answers_from_a_summary_that_opens_to_the_old_messages() {
    let database = support::database("talk_compress_trigger");
    let (turns, _, request) = crossed(&database, Reply::Stream(vec![SUMMARY.into()], None)).await;
    let reference = format!("sum:{}", summary_id(&database).await);
    let block = &system(&request)[system(&request).find(BLOCK).unwrap()..];
    assert!(block.contains(&format!("[{reference}] depth 0")), "{block}");
    assert!(block.contains(SUMMARY), "{block}");

    let magpie = Magpie::start(vec![
        Reply::Calls(vec![(
            "call_search".into(),
            "search".into(),
            json!({"query": PHRASE}),
        )]),
        Reply::Calls(vec![(
            "call_open".into(),
            "open".into(),
            json!({"ref": reference}),
        )]),
        Reply::Stream(vec!["다시 읽었어요.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);
    completed(&post(&core, "alpha", "처음에 부탁한 것을 찾아 주세요.").await);

    let results: Vec<Value> = results(&magpie.requests()[2].body)
        .iter()
        .map(|(_, content)| serde_json::from_str(content).unwrap())
        .collect();
    let [found, opened] = &results[..] else {
        panic!("{results:?}");
    };
    assert!(
        found["hits"]
            .as_array()
            .unwrap()
            .iter()
            .any(|hit| hit["ref"] == reference.as_str()),
        "{found}"
    );
    let text = opened["text"].as_str().unwrap();
    for message in &turns[0] {
        let role = message["role"].as_str().unwrap();
        let content = message["content"].as_str().unwrap();
        assert!(text.contains(&format!("] {role}\n{content}")), "{text}");
    }
    assert_eq!(opened["next"], Value::Null);
}

/// A failed summary call holds up no turn: the block keeps the ends of the old turn's text.
#[tokio::test]
async fn a_failed_summary_call_still_answers_with_the_clipped_text_in_the_block() {
    let database = support::database("talk_compress_clipped");
    let failed = Reply::Status(500, r#"{"error":{"message":"magpie fell over"}}"#.into());

    let (turns, refine, request) = crossed(&database, failed).await;

    let input: Vec<char> = messages(&refine)[0]["content"]
        .as_str()
        .unwrap()
        .chars()
        .collect();
    assert!(input.len() > 3_000, "{}", input.len());
    let head: String = input[..1_500].iter().collect();
    let tail: String = input[input.len() - 1_500..].iter().collect();
    let asked = turns[0][0]["content"].as_str().unwrap();
    assert!(head.starts_with(&format!("user: {asked}")), "{head}");
    assert!(
        system(&request).contains(&format!("{head}\n\n{LEFT_OUT}\n\n{tail}")),
        "{}",
        system(&request)
    );
}

/// The trigger is read between tool rounds too, and the turn that crosses it stays one turn.
#[tokio::test]
async fn a_turn_that_crosses_the_trigger_between_tool_rounds_compresses_and_goes_on() {
    let database = support::database("talk_compress_round");
    small(&database).await;
    let magpie = Magpie::start(vec![
        answer(&old_answer(), UNDER),
        answer("두 번째 답이에요.", UNDER),
        Reply::Asked(
            vec![(
                "call_search".into(),
                "search".into(),
                json!({"query": "없는말"}),
            )],
            json!({"prompt_tokens": OVER}),
        ),
        Reply::Stream(vec![SUMMARY.into()], None),
        answer("찾아봤어요.", UNDER),
    ]);
    let core = Core::start(&database, &magpie);
    let [first, second] = earlier(&core).await;

    let frames = post(&core, "alpha", "세 번째 부탁이에요.").await;

    completed(&frames);
    assert_eq!(data(&frames, "run.completed").len(), 1);
    let sent = magpie.requests();
    let [_, _, before, refine, after] = &sent[..] else {
        panic!("{} requests", sent.len());
    };
    assert!(system(refine).contains(PRESERVE), "{}", refine.body);
    let asked = frames[1].data["user_message"].clone();
    assert!(!system(before).contains(BLOCK), "{}", before.body);
    assert_eq!(
        messages(before),
        [&first[..], &second[..], std::slice::from_ref(&asked)].concat()
    );
    assert!(system(after).contains(BLOCK), "{}", after.body);
    let [kept @ .., call, result] = messages(after) else {
        panic!("{}", after.body);
    };
    assert_eq!(kept, [&second[..], &[asked]].concat());
    assert_eq!(call["tool_calls"][0]["id"], "call_search");
    assert_eq!(result["tool_call_id"], "call_search");
    assert_eq!(
        stored(&database).await.0,
        ["complete", "complete", "complete"]
    );
}

/// With nothing older to summarise, a request refused as too long fails the turn: it is not sent again and the
/// conversation's row keeps no block and no cut.
#[tokio::test]
async fn a_too_long_refusal_with_nothing_to_compress_fails_the_turn_and_changes_nothing() {
    let database = support::database("talk_compress_stuck");
    small(&database).await;
    let magpie = Magpie::start(vec![Reply::Status(400, TOO_LONG.into())]);
    let core = Core::start(&database, &magpie);

    let frames = post(&core, "alpha", "첫 부탁이에요.").await;

    assert_eq!(
        events(&frames),
        ["talk.started", "run.started", "error", "done"]
    );
    assert_eq!(data(&frames, "error")[0]["cause"], "refused");
    let text: String = owner(&database)
        .await
        .query_one("SELECT error FROM memory.turns", &[])
        .await
        .unwrap()
        .get(0);
    assert!(text.contains("maximum context length exceeded"), "{text}");
    assert_eq!(magpie.requests().len(), 1);
    assert_eq!(stored(&database).await.0, ["failed"]);
    let row = owner(&database)
        .await
        .query_one(
            "SELECT summary, after_turn, stale FROM memory.conversations",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(
        (
            row.get::<_, Option<String>>(0),
            row.get::<_, Option<i64>>(1),
            row.get::<_, bool>(2)
        ),
        (None, None, false)
    );
}

/// A request refused as too long is compressed and sent once more, whatever the last answer used.
#[tokio::test]
async fn a_too_long_refusal_compresses_and_sends_the_request_once_more() {
    let database = support::database("talk_compress_refused");
    small(&database).await;
    let magpie = Magpie::start(vec![
        answer(&old_answer(), UNDER),
        answer("두 번째 답이에요.", UNDER),
        Reply::Status(400, TOO_LONG.into()),
        Reply::Stream(vec![SUMMARY.into()], None),
        answer("세 번째 답이에요.", UNDER),
    ]);
    let core = Core::start(&database, &magpie);
    let [first, second] = earlier(&core).await;

    let frames = post(&core, "alpha", "세 번째 부탁이에요.").await;

    completed(&frames);
    let sent = magpie.requests();
    let [_, _, refused, refine, again] = &sent[..] else {
        panic!("{} requests", sent.len());
    };
    assert!(system(refine).contains(PRESERVE), "{}", refine.body);
    let asked = frames[1].data["user_message"].clone();
    assert!(!system(refused).contains(BLOCK), "{}", refused.body);
    assert_eq!(
        messages(refused),
        [&first[..], &second[..], std::slice::from_ref(&asked)].concat()
    );
    assert!(system(again).contains(SUMMARY), "{}", again.body);
    assert_eq!(messages(again), [&second[..], &[asked]].concat());
    assert_eq!(
        stored(&database).await.0,
        ["complete", "complete", "complete"]
    );
}
