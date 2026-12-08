//! A row of `memory.model_calls` for every request sent to the gateway (lina#1930): a turn of three rounds has three,
//! and a stream that fails before its first token has a failed row and one for the call sent again.

use serde_json::{Value, json};

use crate::magpie::{Magpie, Reply};
use crate::server::Core;
use crate::support;

use super::{alpha, counted, owner, post, turns, usage};

/// The tokens of a usage object, as the usage read counts them.
fn tokens(usage: &Value) -> i64 {
    usage["total_tokens"].as_i64().unwrap()
}

#[tokio::test]
async fn a_turn_of_three_rounds_has_three_rows_that_sum_to_its_spend() {
    let database = support::database("talk_calls_rounds");
    alpha(&database);
    let (first, second, third) = (usage(90, 10), usage(200, 20), usage(300, 30));
    let ask = |id: &str, usage: &Value| {
        Reply::Asked(
            vec![(id.into(), "search".into(), json!({"query": "없는말"}))],
            usage.clone(),
        )
    };
    let magpie = Magpie::start(vec![
        ask("call_one", &first),
        ask("call_two", &second),
        Reply::Stream(vec!["찾아봤어요.".into()], Some(third.clone())),
    ]);
    let core = Core::start(&database, &magpie);

    post(&core, "alpha", "찾아봐 주세요.").await;

    let owner = owner(&database).await;
    let turn = owner
        .query_one("SELECT turn_id, usage FROM memory.turns", &[])
        .await
        .unwrap();
    let (turn_id, stored): (uuid::Uuid, Value) = (turn.get(0), turn.get(1));
    let rows = owner
        .query(
            "SELECT purpose, agent_id, turn_id, run_id, usage, failed, model
             FROM memory.model_calls ORDER BY call_id",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(rows.len(), 3);
    for row in &rows {
        assert_eq!(row.get::<_, String>(0), "turn");
        assert_eq!(row.get::<_, Option<String>>(1).as_deref(), Some("alpha"));
        assert_eq!(row.get::<_, Option<uuid::Uuid>>(2), Some(turn_id));
        assert_eq!(row.get::<_, Option<uuid::Uuid>>(3), None);
        assert!(!row.get::<_, bool>(5));
        assert_eq!(row.get::<_, String>(6), "test-model");
    }
    let usages: Vec<Value> = rows.iter().map(|row| row.get(4)).collect();
    assert_eq!(
        usages,
        [counted(90, 10), counted(200, 20), counted(300, 30)]
    );
    assert_eq!(usages.iter().map(tokens).sum::<i64>(), 650);
    assert_eq!(usages[2], stored, "the turn keeps its last call's usage");
}

#[tokio::test]
async fn a_stream_that_fails_before_its_first_token_has_a_failed_row_and_the_call_sent_again_its_own()
 {
    let database = support::database("talk_calls_failed");
    alpha(&database);
    let magpie = Magpie::start(vec![
        Reply::Cut,
        Reply::Stream(vec!["다시 왔어요.".into()], Some(usage(6, 3))),
    ]);
    let core = Core::start(&database, &magpie);

    post(&core, "alpha", "안녕하세요.").await;

    assert_eq!(turns(&database).await, ["complete"]);
    let rows = owner(&database)
        .await
        .query(
            "SELECT failed, first_token_ms, usage, duration_ms >= coalesce(first_token_ms, 0)
             FROM memory.model_calls ORDER BY call_id",
            &[],
        )
        .await
        .unwrap();
    let shown: Vec<(bool, Option<i32>, Option<Value>, bool)> = rows
        .iter()
        .map(|row| (row.get(0), row.get(1), row.get(2), row.get(3)))
        .collect();
    assert_eq!(
        shown,
        [
            (true, None, Some(counted(0, 0)), true),
            (false, shown[1].1, Some(counted(6, 3)), true),
        ]
    );
    assert!(
        shown[1].1.is_some(),
        "a reply with text has a time to its first token"
    );
}
