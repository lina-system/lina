//! A standing duty's shell check on a real node (lina#2115): the core's own tick sends it, and what the script prints
//! comes back as the answer.

use std::time::SystemTime;

use lina_core::goals::{self, DutyChange};
use lina_core::store::AgentId;
use serde_json::{Value, json};

use crate::server::GOAL_DRIVER_ON;
use crate::{Harness, eventually};

#[tokio::test]
async fn a_node_runs_a_duty_check_and_its_last_printed_line_is_the_answer() {
    let h = Harness::with_args("duty_node", GOAL_DRIVER_ON).await;
    let (_, token) = h.join("box").await;
    let _node = h.runner("machine", &token, 1, &[]);
    let script = r#"echo reading; echo noise >&2; echo '{"result":"violation","kind":"failed","evidence":"Run 9 failed."}'"#;
    let change: DutyChange = serde_json::from_value(json!({
        "title": "Nightly run stays green", "target": "the default branch", "criteria": "The last nightly run passed.",
        "check": {"script": script}, "cron": "0 9 * * *", "zone": "UTC"
    }))
    .unwrap();
    let agent = AgentId::new("alpha");
    let id = h
        .store
        .scoped(&agent, async |tx| {
            let set = goals::duty_set(tx, &agent, None, change, SystemTime::now().into()).await?;
            tx.execute(
                "UPDATE goals.duties SET next_due = now() - interval '1 minute'",
                &[],
            )
            .await?;
            Ok(set.unwrap())
        })
        .await
        .unwrap();

    let duty = eventually("the check did not settle", async || {
        let duty: Value = h
            .shared(async |tx| goals::duties(tx, None, Some(id)).await)
            .await
            .remove(0);
        (duty["checks"] != json!([])).then_some(duty)
    })
    .await;
    assert_eq!(duty["checks"][0]["result"], "violation", "{duty}");
    assert_eq!(duty["last_good"]["evidence"], "Run 9 failed.");
    assert_eq!(duty["incidents"][0]["kind"], "failed");
    // The goal that carried the check is no item; the goal of the incident is the only one.
    let items: Vec<String> = h
        .shared(async |tx| {
            let sql = "SELECT item_id::text FROM goals.items WHERE kind = 'goal'";
            Ok(tx.query(sql, &[]).await?.iter().map(|r| r.get(0)).collect())
        })
        .await;
    assert_eq!(json!(items), json!([duty["incidents"][0]["goal_id"]]));
}
