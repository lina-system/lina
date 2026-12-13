use crate::common::*;
use crate::opening;
use lina_core::goals::{Content, Decision, Origin};

const FINISH: &str = "Finish report: The work stands.";
const TOLD: &str = "It is done.";
const SHED: &str = "The shed is blue.";
const DOOR: &str = "The door faces south.";
const ROOF: &str = "The roof stays tin.";
const PAINT: &str = "Use the cheap paint.";
const FENCE: &str = "The fence stays low.";
const GATE: &str = "The gate stays shut.";
const BECAUSE: &str = "The neighbour's dog runs loose.";

async fn seed_goal(name: &str) -> (Database, Store, GoalId, Vec<(i64, &'static str)>) {
    let (db, s) = store(name).await;
    let (goal, _) = reviewed_goal(&s, "Paint the shed").await;
    let mut ids = Vec::new();
    for (st, tier) in [(SHED, 3i16), (PAINT, 2), (DOOR, 3), (ROOF, 3)] {
        let dec = Decision {
            content: Content::Sentence(st),
            origin: Origin::Agent,
            tier: Some(tier),
            todo: None,
            message: None,
            why: None,
            turn: None,
        };
        shared(&s, async |tx| goals::decision_add(tx, goal, dec).await).await;
        if tier == 3 {
            let sql =
                "SELECT decision_id FROM goals.decisions WHERE goal_id = $1 AND sentence = $2";
            let id: i64 = q1(&s, sql, &[&goal.0, &st]).await;
            ids.push((id, st));
        }
    }
    (db, s, goal, ids)
}

fn joined_msgs(reqs: &[Request]) -> String {
    reqs.iter()
        .flat_map(messages)
        .map(|m| opening::text(&m))
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test]
async fn a_tier_3_decision_rests_on_its_why() {
    let (db, s, goal, _) = seed_goal("goal_ground_why").await;
    let bad = json!({"decided": [{"said": FENCE, "tier": 2}, {"said": GATE, "tier": 3}]});
    let good = json!({"decided": [{"said": GATE, "tier": 3, "why": BECAUSE}]});
    let m = keyed(vec![
        ("goal", call("plan", bad)),
        ("goal", call("plan", good)),
        ("goal", done("The work stands.")),
        ("goal", text(FINISH)),
        ("app", text(TOLD)),
    ]);
    let core = driver(&db, &m);
    wait_app_complete(&s).await;

    let refused = joined_msgs(&asked(&m, "goal")[1..2]);
    assert!(
        refused.contains("a decided entry on the approval floor or on what a thing is needs why"),
        "{refused}"
    );
    let dsql = "SELECT sentence, coalesce(why, '') FROM goals.decisions WHERE goal_id = $1 AND origin = 'agent' ORDER BY decision_id";
    let none = String::new;
    assert_eq!(
        rows2::<String, String>(&s, dsql, &[&goal.0]).await,
        [
            (SHED.into(), none()),
            (PAINT.into(), none()),
            (DOOR.into(), none()),
            (ROOF.into(), none()),
            (GATE.into(), BECAUSE.into())
        ]
    );

    let body = json!({"agent": "alpha", "text": "Buy milk"});
    let (_, added) = post_json(&core, "/goals/items", Some(&body), false).await;
    assert!(added["todo"].get("decision").is_none(), "{added}");
}
