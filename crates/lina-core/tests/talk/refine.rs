//! The refine loop through the talk path (lina#1409): once the turns older than the tail reach the summary refiner's
//! size, the store holds a summary over the oldest whole turns with no manual run, the search finds it beside the
//! message it stands for, and open on it pages back to the original messages.

use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::magpie::{Magpie, Reply};
use crate::server::Core;
use crate::support::{self, Database};

use super::{alpha, owner, post, results};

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

/// The summaries in the store once there is one, read as the owner: (id, depth, from_turn, to_turn).
async fn summaries(database: &Database) -> Vec<(i64, i32, i64, i64)> {
    let owner = owner(database).await;
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let rows = owner
            .query(
                "SELECT summary_id, depth, from_turn, to_turn FROM memory.summaries ORDER BY summary_id",
                &[],
            )
            .await
            .unwrap();
        if !rows.is_empty() {
            return rows
                .iter()
                .map(|row| (row.get(0), row.get(1), row.get(2), row.get(3)))
                .collect();
        }
        assert!(Instant::now() < deadline, "no summary was made");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn older_turns_get_a_summary_that_search_finds_and_open_pages_back_to_their_messages() {
    let database = support::database("talk_refine_summary");
    alpha(&database);
    let mut replies: Vec<Reply> = (1..=5).map(long).collect();
    replies.push(Reply::Stream(vec![SUMMARY.into()], None));
    let magpie = Magpie::start(replies);
    let core = Core::start(&database, &magpie);
    for turn in 1..=5 {
        post(
            &core,
            "alpha",
            &format!("{turn}번째 이야기를 길게 해 주세요."),
        )
        .await;
    }

    // After the fifth turn the tail is turns 4 and 5, and turns 1 to 3 older than it reach the refiner's size: the
    // leaf is the oldest whole turns that fit in it, 1 and 2.
    let summaries = summaries(&database).await;
    let owner = owner(&database).await;
    let seqs: Vec<i64> = owner
        .query("SELECT seq FROM memory.turns ORDER BY seq", &[])
        .await
        .unwrap()
        .iter()
        .map(|row| row.get(0))
        .collect();
    let [(id, depth, from, to)] = summaries[..] else {
        panic!("{summaries:?}");
    };
    assert_eq!((depth, from, to), (0, seqs[0], seqs[1]));
    let sent = magpie.requests();
    let refine: Vec<_> = sent
        .iter()
        .filter(|request| {
            request.body["messages"][0]["content"]
                .as_str()
                .is_some_and(|system| system.contains(PRESERVE))
        })
        .collect();
    let [refine] = refine[..] else {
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
