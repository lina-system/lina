//! The refine loop through the talk path (lina#1409): once the turns older than the tail reach the summary refiner's
//! size, the store holds a summary over the oldest whole turns with no manual run, the search finds it beside the
//! message it stands for, and open on it pages back to the original messages. A model answer it cannot use keeps the
//! ends of the input, four leaves become a node a depth up, a killed core repeats only the call in flight, and a call
//! that never returns holds up no turn.

use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::magpie::{Magpie, Reply, Request};
use crate::server::Core;
use crate::support::{self, Database};

use super::{alpha, events, owner, post, results};

/// The sentence the refiner's system prompt keeps verbatim.
const PRESERVE: &str = "Preserve decisions, rationale, constraints, active tasks, file paths, commands, and specific values.";
/// Only the first turn's reply and the summary hold it.
const PHRASE: &str = "청포도사탕";
const SUMMARY: &str =
    "앞의 두 턴: 사람이 긴 이야기를 청했고, 에이전트는 청포도사탕을 기억해 두기로 했어요.";
const PAGE: usize = 25_000;

/// A reply of about 30,000 characters, Korean and ASCII mixed; the first turn's holds PHRASE.
fn long(turn: usize) -> Reply {
    let opening = if turn == 1 {
        format!("{PHRASE}을 기억해 둘게요. ")
    } else {
        String::new()
    };
    let line = format!("{turn}번째 턴의 기록입니다, ok. ");
    let text = opening + &line.repeat(30_000 / line.chars().count());
    Reply::Stream(vec![text], None)
}

/// Asks alpha for these turns, one after another, each answered by the next scripted reply.
async fn tell(core: &Core, turns: impl IntoIterator<Item = usize>) {
    for turn in turns {
        post(
            core,
            "alpha",
            &format!("{turn}번째 이야기를 길게 해 주세요."),
        )
        .await;
    }
}

/// A summary in the store: (id, depth, from_turn, to_turn, text).
type Node = (i64, i32, i64, i64, String);

/// The summaries in the store once there are at least `count`, read as the owner, oldest first.
async fn summaries(database: &Database, count: usize) -> Vec<Node> {
    let owner = owner(database).await;
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let rows = owner
            .query(
                "SELECT summary_id, depth, from_turn, to_turn, text FROM memory.summaries ORDER BY summary_id",
                &[],
            )
            .await
            .unwrap();
        if rows.len() >= count {
            return rows
                .iter()
                .map(|row| (row.get(0), row.get(1), row.get(2), row.get(3), row.get(4)))
                .collect();
        }
        assert!(Instant::now() < deadline, "no summary was made");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The refine requests the mock recorded: those whose system message holds PRESERVE.
fn refines(magpie: &Magpie) -> Vec<Request> {
    magpie
        .requests()
        .into_iter()
        .filter(|request| {
            request.body["messages"][0]["content"]
                .as_str()
                .is_some_and(|system| system.contains(PRESERVE))
        })
        .collect()
}

/// Returns once the mock has recorded a refine request.
async fn refining(magpie: &Magpie) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while refines(magpie).is_empty() {
        assert!(Instant::now() < deadline, "no refine request was made");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The text a refine request asks to summarise: its one user message.
fn input(refine: &Request) -> &str {
    refine.body["messages"][1]["content"].as_str().unwrap()
}

#[tokio::test]
async fn a_summary_call_has_one_row_with_its_purpose_and_no_turn() {
    let database = support::database("talk_refine_summary_row");
    alpha(&database);
    let mut replies: Vec<Reply> = (1..=5).map(long).collect();
    replies.push(Reply::Stream(
        vec![SUMMARY.into()],
        Some(json!({"total_tokens": 41})),
    ));
    let magpie = Magpie::start(replies);
    let core = Core::start(&database, &magpie);
    tell(&core, 1..=5).await;
    summaries(&database, 1).await;

    let rows = owner(&database)
        .await
        .query(
            "SELECT agent_id, turn_id, run_id, usage, failed FROM memory.model_calls WHERE purpose = 'summary'",
            &[],
        )
        .await
        .unwrap();
    let [row] = &rows[..] else {
        panic!("{} summary rows", rows.len());
    };
    assert_eq!(row.get::<_, Option<String>>(0).as_deref(), Some("alpha"));
    assert_eq!(row.get::<_, Option<uuid::Uuid>>(1), None);
    assert_eq!(row.get::<_, Option<uuid::Uuid>>(2), None);
    assert_eq!(
        row.get::<_, Option<Value>>(3),
        Some(json!({"total_tokens": 41}))
    );
    assert!(!row.get::<_, bool>(4));
}

#[tokio::test]
async fn older_turns_get_a_summary_that_search_finds_and_open_pages_back_to_their_messages() {
    let database = support::database("talk_refine_summary");
    alpha(&database);
    let mut replies: Vec<Reply> = (1..=5).map(long).collect();
    replies.push(Reply::Stream(vec![SUMMARY.into()], None));
    let magpie = Magpie::start(replies);
    let core = Core::start(&database, &magpie);
    tell(&core, 1..=5).await;

    // After the fifth turn the tail is turns 4 and 5, and turns 1 to 3 older than it reach the refiner's size: the
    // leaf is the oldest whole turns that fit in it, 1 and 2.
    let summaries = summaries(&database, 1).await;
    let owner = owner(&database).await;
    let seqs: Vec<i64> = owner
        .query("SELECT seq FROM memory.turns ORDER BY seq", &[])
        .await
        .unwrap()
        .iter()
        .map(|row| row.get(0))
        .collect();
    let [(id, depth, from, to, _)] = summaries[..] else {
        panic!("{summaries:?}");
    };
    assert_eq!((depth, from, to), (0, seqs[0], seqs[1]));
    let refine = refines(&magpie);
    let [refine] = &refine[..] else {
        panic!("{} refine requests", refine.len());
    };
    assert!(refine.body.get("tools").is_none(), "{}", refine.body);
    drop(core);

    let under: Vec<(String, String, String)> = owner
        .query(
            "SELECT m.uid, m.role, m.content FROM memory.messages AS m JOIN memory.turns AS t ON t.turn_id = m.turn_id
            WHERE t.seq BETWEEN $1 AND $2 ORDER BY t.seq, m.message_id",
            &[&from, &to],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| (row.get(0), row.get(1), row.get(2)))
        .collect();
    let (said, _, _) = under
        .iter()
        .find(|(_, _, content)| content.contains(PHRASE))
        .unwrap();
    let reference = format!("sum:{id}");
    // The two turns render to more than two pages.
    let starts = [0, PAGE, 2 * PAGE];
    let mut replies = vec![Reply::Calls(vec![(
        "call_search".into(),
        "search".into(),
        json!({"query": PHRASE}),
    )])];
    replies.extend(starts.iter().enumerate().map(|(n, at)| {
        Reply::Calls(vec![(
            format!("call_page_{n}"),
            "open".into(),
            json!({"ref": reference, "at": at}),
        )])
    }));
    replies.push(Reply::Stream(vec!["다 읽었어요.".into()], None));
    let magpie = Magpie::start(replies);
    let core = Core::start(&database, &magpie);
    post(&core, "alpha", "예전 이야기를 찾아서 끝까지 열어 주세요.").await;

    let results: Vec<(String, Value)> = results(&magpie.requests()[starts.len() + 1].body)
        .into_iter()
        .map(|(call, content)| (call, serde_json::from_str(&content).unwrap()))
        .collect();
    let [(_, found), pages @ ..] = &results[..] else {
        panic!("{results:?}");
    };
    let refs: Vec<&str> = found["hits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|hit| hit["ref"].as_str().unwrap())
        .collect();
    assert!(refs.contains(&format!("msg:{said}").as_str()), "{refs:?}");
    assert!(refs.contains(&reference.as_str()), "{refs:?}");
    assert_eq!(pages.len(), starts.len());
    let mut joined = String::new();
    for (n, (_, page)) in pages.iter().enumerate() {
        let text = page["text"].as_str().unwrap();
        assert!(text.chars().count() <= PAGE, "page {n}");
        joined.push_str(text);
        let next = starts.get(n + 1).map_or(Value::Null, |next| json!(next));
        assert_eq!(page["next"], next, "page {n}");
    }
    for (uid, role, content) in &under {
        assert!(
            joined.contains(&format!("[msg:{uid}] {role}\n{content}")),
            "{uid} is not whole behind its line"
        );
    }
}

#[tokio::test]
async fn a_failed_or_longer_answer_keeps_the_first_and_last_characters_of_the_input() {
    let database = support::database("talk_refine_edges");
    alpha(&database);
    let mut replies: Vec<Reply> = (1..=5).map(long).collect();
    replies.push(Reply::Status(
        500,
        r#"{"error":{"message":"magpie fell over"}}"#.into(),
    ));
    replies.extend((6..=7).map(long));
    // Twice the two turns it stands for.
    replies.push(Reply::Stream(
        vec!["두 턴을 길게 되풀이합니다. ".repeat(8_000)],
        None,
    ));
    let magpie = Magpie::start(replies);
    let core = Core::start(&database, &magpie);
    tell(&core, 1..=5).await;
    // The failed call is answered before turn 6 takes the next reply; turn 7 makes turns 3 and 4 the next leaf.
    summaries(&database, 1).await;
    tell(&core, 6..=7).await;

    let stored = summaries(&database, 2).await;
    let refines = refines(&magpie);
    assert_eq!((stored.len(), refines.len()), (2, 2));
    for ((.., text), refine) in stored.iter().zip(&refines) {
        let input: Vec<char> = input(refine).chars().collect();
        let first: String = input[..1_500].iter().collect();
        let last: String = input[input.len() - 1_500..].iter().collect();
        let rest = text
            .strip_prefix(&first)
            .unwrap_or_else(|| panic!("{text:.100} does not start with the input"));
        assert!(rest.contains(&last), "{text:.100} lacks the input's end");
        assert!(rest.replace(&last, "").contains("open"), "{rest:.3200}");
        assert!(text.chars().count() < input.len());
    }
}

#[tokio::test]
async fn four_leaves_become_a_node_made_without_a_model_call_that_opens_to_them() {
    let database = support::database("talk_refine_node");
    alpha(&database);
    let said: Vec<String> = (1..=4)
        .map(|leaf| format!("{leaf}번째 요약: 두 턴의 긴 기록."))
        .collect();
    let mut replies: Vec<Reply> = (1..=5).map(long).collect();
    replies.push(Reply::Stream(vec![said[0].clone()], None));
    for (leaf, turns) in [6..=7, 8..=9, 10..=11].into_iter().enumerate() {
        replies.extend(turns.map(long));
        replies.push(Reply::Stream(vec![said[leaf + 1].clone()], None));
    }
    let magpie = Magpie::start(replies);
    let core = Core::start(&database, &magpie);
    // Turns 5, 7, 9 and 11 each make the oldest two turns no leaf covers a leaf; each waits for its leaf, so the refine
    // call takes its reply before the next turn does.
    tell(&core, 1..=5).await;
    summaries(&database, 1).await;
    for (leaf, turns) in [6..=7, 8..=9, 10..=11].into_iter().enumerate() {
        tell(&core, turns).await;
        summaries(&database, leaf + 2).await;
    }

    let stored = summaries(&database, 5).await;
    let [leaves @ .., (node, depth, from, to, text)] = &stored[..] else {
        panic!("{stored:?}");
    };
    assert_eq!(leaves.len(), 4);
    assert!(leaves.iter().all(|(_, depth, ..)| *depth == 0));
    assert_eq!((*depth, *from, *to), (1, leaves[0].2, leaves[3].3));
    let texts: Vec<&str> = leaves.iter().map(|(.., text)| text.as_str()).collect();
    assert_eq!(texts, said);
    assert_eq!(*text, said.join("\n\n"));
    assert_eq!(refines(&magpie).len(), 4);
    drop(core);

    let magpie = Magpie::start(vec![
        Reply::Calls(vec![(
            "call_open".into(),
            "open".into(),
            json!({"ref": format!("sum:{node}")}),
        )]),
        Reply::Stream(vec!["네 요약을 읽었어요.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);
    post(&core, "alpha", "가장 위의 요약을 열어 주세요.").await;
    let [(_, opened)] = &results(&magpie.requests()[1].body)[..] else {
        panic!("{:?}", magpie.requests()[1].body);
    };
    let opened: Value = serde_json::from_str(opened).unwrap();
    let opened = opened["text"].as_str().unwrap();
    for (id, .., text) in leaves {
        assert!(opened.contains(&format!("[sum:{id}]\n{text}")), "{opened}");
    }
}

#[tokio::test]
async fn a_core_killed_between_refine_and_store_repeats_one_call_and_stores_one_summary() {
    let database = support::database("talk_refine_killed");
    alpha(&database);
    let mut replies: Vec<Reply> = (1..=5).map(long).collect();
    replies.push(Reply::Hold(vec![]));
    let magpie = Magpie::start(replies);
    let core = Core::start(&database, &magpie);
    tell(&core, 1..=5).await;
    refining(&magpie).await;
    drop(core);

    let magpie = Magpie::start(vec![Reply::Stream(vec![SUMMARY.into()], None)]);
    let _core = Core::start(&database, &magpie);
    let stored = summaries(&database, 1).await;
    assert_eq!(stored.len(), 1, "{stored:?}");
    assert_eq!(magpie.requests().len(), 1);
}

#[tokio::test]
async fn a_refine_call_that_never_returns_delays_no_answer() {
    let database = support::database("talk_refine_held");
    alpha(&database);
    let mut replies: Vec<Reply> = (1..=5).map(long).collect();
    replies.push(Reply::Hold(vec![]));
    replies.push(Reply::Stream(vec!["여섯 번째 답이에요.".into()], None));
    let magpie = Magpie::start(replies);
    let core = Core::start(&database, &magpie);
    tell(&core, 1..=5).await;
    refining(&magpie).await;

    let frames = post(&core, "alpha", "6번째 이야기를 해 주세요.").await;
    let events = events(&frames);
    assert_eq!(events[events.len() - 2..], ["run.completed", "done"]);
    let owner = owner(&database).await;
    let count: i64 = owner
        .query_one("SELECT count(*) FROM memory.summaries", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(count, 0);
}
