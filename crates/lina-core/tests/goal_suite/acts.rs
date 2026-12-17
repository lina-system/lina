use std::time::Duration;

use lina_core::goals::{AGAIN, Begun, NewAct, Standing};

use crate::common::*;

#[tokio::test]
async fn the_driver_asks_about_a_floor_act_cut_off_and_the_answer_wakes_the_goal() {
    let (db, s) = store("goal_act_cut_off").await;
    let (_, _, task) = one_task(&s).await;
    let (node, _) = join_machine(&s, "box", &["fixture"], &[]).await;
    let run = shared(&s, async |tx| {
        let new = NewRun {
            brief: "go",
            started_by: StartedBy::Plan,
            tool: None,
        };
        goals::run_queue(tx, task, new).await?;
        let lease = Duration::from_secs(600);
        goals::run_claim(tx, node, &["fixture".to_owned()], &[], lease).await
    })
    .await
    .unwrap();
    let content = json!({"to": "vendors@example.com", "text": "What does one chair cost?"});
    let new = NewAct {
        kind: "mail",
        summary: "Mail the vendors the price question",
        content: &content,
    };
    let begun = shared(&s, async |tx| {
        let approved = async |_: &Transaction<'_>, _: &str| Ok(Standing::Go { floor: true });
        goals::act_begin(tx, run.run, run.claim, new, approved).await
    })
    .await;
    assert_eq!(begun.unwrap().1, Begun::Go);
    let lapse = "UPDATE goals.runs SET lease_until = now() - interval '2 hours' WHERE run_id = $1";
    exec(&s, lapse, &[&run.run.0]).await;
    assert!(shared(&s, async |tx| goals::run_lost(tx, run.run).await).await);

    let m = keyed(vec![("goal", text("Noted.")), ("goal", text("Noted."))]);
    let core = driver(&db, &m);
    let asked =
        "SELECT w.todo_id FROM goals.todos w JOIN goals.acts a ON starts_with(w.once_key, 'act:' || a.act_id || ':')
        WHERE a.task_id = $1 AND w.state = 'open'";
    let todo = wait_id(&s, "the driver did not ask about the act", asked, task.0).await;
    item(&core, todo).await;
    assert_eq!(pointing(&s, todo).await, 1);
    passes().await;
    let todos = "SELECT count(*) FROM goals.todos WHERE task_id = $1";
    assert_eq!(q1::<i64>(&s, todos, &[&task.0]).await, 1);
    assert_eq!(asked_of(&m, "goal"), 0);

    let path = format!("/goals/items/{todo}/answer");
    let (status, answer) = post_json(&core, &path, Some(&json!({"option": AGAIN})), true).await;
    assert_eq!(status, 200, "{answer}");
    let state = "SELECT state FROM goals.acts WHERE task_id = $1";
    assert_eq!(q1::<String>(&s, state, &[&task.0]).await, "failed");
    wait_asked(&m, "goal", 1).await;
    let exp = [
        "-> do it again (person)",
        "Why you are woken: a to-do of this goal was answered",
    ];
    assert_contains_all(&wake_msg(&m, 0), &exp);
}

fn asked_of(m: &Magpie, of: &str) -> usize {
    asked(m, of).len()
}
