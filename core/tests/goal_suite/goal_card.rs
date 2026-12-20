use crate::common::*;

const EXACT: &[&str] = &["plan", "decide what is next"];
const PREFIX: &[&str] = &[
    "verify: ",
    "to start: ",
    "run on ",
    "running: ",
    "queued: ",
    "checks: ",
];

fn core_line(line: &str) -> bool {
    EXACT.contains(&line) || PREFIX.iter().any(|w| line.starts_with(w))
}

async fn check_stuck(s: &Store, goal: GoalId, exp_stand: &[&str]) {
    let usql = "UPDATE goals.goals SET wake_tries = $2 WHERE goal_id = $1";
    exec(s, usql, &[&goal.0, &3_i32]).await;
    let dsql = "SELECT detail FROM goals.goal_stand WHERE goal_id = $1";
    assert_eq!(q1::<Vec<String>>(s, dsql, &[&goal.0]).await, exp_stand);
    let isql = "SELECT state, line, detail FROM goals.items WHERE item_id = $1";
    let (st, ln, det): (String, String, Vec<String>) = shared(s, async |tx| {
        let r = tx.query_one(isql, &[&goal.0]).await?;
        Ok((r.get(0), r.get(1), r.get(2)))
    })
    .await;
    assert_eq!((st.as_str(), ln.as_str()), ("stuck", ""), "{det:?}");
    assert!(
        det.iter().all(|l| !core_line(l)),
        "the item shows a core line: {det:?}"
    );
    assert_eq!(
        q1::<Value>(
            s,
            "SELECT waits FROM goals.items WHERE item_id = $1",
            &[&goal.0]
        )
        .await,
        json!([])
    );
}

async fn waits(s: &Store, goal: GoalId) -> Value {
    q1(
        s,
        "SELECT waits FROM goals.items WHERE item_id = $1",
        &[&goal.0],
    )
    .await
}

#[tokio::test]
async fn a_stuck_goal_with_no_line_shows_none_of_the_core_s_lines() {
    let (_db, s) = store("goal_card").await;

    let (unplanned, _, _) = open_goal(&s, "alpha", "Name the cafe", "do it", &[]).await;
    check_stuck(&s, unplanned, &["plan"]).await;

    let vendors = [new_task("Collect vendors", other())];
    let (goal, _, tasks) = open_goal(&s, "alpha", "Find chair vendors", "do it", &vendors).await;
    let drops = [(tasks[0], "not needed")];
    let dropped = shared(&s, async |tx| {
        goals::plan_change(tx, goal, &[], &drops).await
    })
    .await;
    assert!(dropped.is_empty());
    check_stuck(&s, goal, &["decide what is next"]).await;

    let train = [new_task("Book the train", other())];
    let (ready, _, _) = open_goal(&s, "alpha", "Book the trip", "do it", &train).await;
    assert_eq!(
        waits(&s, ready).await,
        json!([{"kind": "to_start", "task": "Book the train"}])
    );

    let (asked_g, _, _) = open_goal(&s, "alpha", "Pick a day", "do it", &[]).await;
    let nt = NewTodo {
        why: "",
        ..new_todo(Some(asked_g), "Which day suits you?")
    };
    open_todo(&s, "alpha", nt).await;
    assert_eq!(
        waits(&s, asked_g).await,
        json!([{"kind": "todo", "todo": "Which day suits you?"}])
    );
}
