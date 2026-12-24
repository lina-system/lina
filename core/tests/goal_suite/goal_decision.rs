use std::time::Duration;

use crate::common::*;

const WOOD: &str = "Which wood for the desk?";
const OAK: &str = "Use oak for the desk.";

async fn leave_unverified(s: &Store, goal: GoalId) {
    let sql = "UPDATE goals.runs r SET state = 'unverified' FROM goals.tasks t WHERE r.task_id = t.task_id AND t.goal_id = $1 AND r.state = 'queued'";
    let n = exec(s, sql, &[&goal.0]).await;
    assert_eq!(n, 1, "the queued run was not left unverified");
}
async fn todos(s: &Store) -> Vec<(Uuid, String)> {
    rows2(
        s,
        "SELECT todo_id, what FROM goals.todos ORDER BY created_at, todo_id",
        &[],
    )
    .await
}
async fn talk_no_clarify(core: &Core, msg: &str) {
    let frames = talk(core, msg).await;
    let ok = frames.iter().all(|(e, _)| e != "clarify.request");
    assert!(ok, "a goal's decision opened a question card: {frames:?}");
}

#[tokio::test]
async fn a_goals_decision_asked_by_its_keeper_is_one_todo_and_no_question_card() {
    let (db, s) = store("goal_decision_ask").await;
    let (goal, conv, _) = one_task(&s).await;
    let ask = json!({"what": WOOD, "why": "The build waits on the wood.", "recommend": "Oak", "options": ["Oak", "Walnut"], "goal": goal.0.to_string()});
    let m = keyed(vec![
        ("app", call("todo_open", ask)),
        ("app", text("Asked on the goal.")),
        ("app", text("The goal stopped.")),
        ("goal", gset("stopped", "The wood is the ask.")),
        ("goal", text("The to-do is the ask.")),
    ]);
    let core = driver(&db, &m);
    reads(&s, goal, Reading::Waiting, &["queued: Collect vendors"]).await;

    talk_no_clarify(&core, "The desk needs a wood.").await;
    let [(todo, what)] = <[_; 1]>::try_from(todos(&s).await).unwrap();
    assert_eq!(what, WOOD);
    let gsql = "SELECT goal_id FROM goals.todos WHERE todo_id = $1";
    assert_eq!(q1::<Option<Uuid>>(&s, gsql, &[&todo]).await, Some(goal.0));
    assert_eq!(pointing(&s, todo).await, 1);

    leave_unverified(&s, goal).await;
    wait_asked(&m, "goal", 2).await;
    let d = wake_msg(&m, 0);
    let ok =
        d.contains("Open to-dos:\n") && d.contains(WOOD) && !d.contains("Your other open to-dos:");
    assert!(ok, "{d}");
    wait_settled(&s, conv).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(asked(&m, "goal").len(), 2);
    assert_eq!(todos(&s).await.len(), 1);
    assert_eq!(pointing(&s, todo).await, 1);
}

#[tokio::test]
async fn a_goal_the_keeper_does_not_keep_or_a_done_goal_is_refused() {
    let (db, s) = store("goal_decision_refused").await;
    let (goal, _, _) = one_task(&s).await;
    let dsql = "UPDATE goals.goals SET state = 'done', state_why = 'person' WHERE goal_id = $1";
    exec(&s, dsql, &[&goal.0]).await;
    let open_for = |id: String| {
        call(
            "todo_open",
            json!({"what": WOOD, "why": "The build waits on the wood.", "goal": id}),
        )
    };
    let m = keyed(vec![
        ("app", open_for(Uuid::new_v4().to_string())),
        ("app", open_for(goal.0.to_string())),
        ("app", text("Neither opened.")),
    ]);
    let core = driver(&db, &m);
    talk_no_clarify(&core, "The desk needs a wood.").await;
    assert!(todos(&s).await.is_empty());
    let mut results = String::new();
    for r in asked(&m, "app") {
        for x in messages(&r) {
            if x["role"] == "tool" {
                results.push_str(&content(&x));
                results.push('\n');
            }
        }
    }
    assert_contains_all(
        &results,
        &["no goal of yours has that id", "that goal is done"],
    );
}

#[tokio::test]
async fn a_message_told_to_a_goal_carries_its_forwarded_text_as_outside_data() {
    let (db, s) = store("goal_told_forwarded").await;
    let (goal, _, _) = one_task(&s).await;
    let m = keyed(vec![
        ("app", goal_tell(goal)),
        ("app", text("Passed on.")),
        ("goal", text("Read.")),
    ]);
    let core = driver(&db, &m);
    reads(&s, goal, Reading::Waiting, &["queued: Collect vendors"]).await;

    let parts = json!([
        {"type": "text", "text": OAK},
        {"type": "forwarded", "text": "The board is 40 mm thick.", "from": "telegram user Ann"},
    ]);
    talk_parts(&core, "alpha", parts).await;
    wait_asked(&m, "goal", 1).await;
    let q = "SELECT message_id FROM talk.messages WHERE role = 'user' AND speaker = 'owner' AND strpos(content, $1) > 0";
    let said_id: i64 = sq1(&s, "alpha", q, &[&OAK]).await;
    let woken = wake_msg(&m, 0);
    let (_, told) = woken
        .split_once("The person said about this goal:\n")
        .unwrap_or_else(|| panic!("{woken}"));
    let own = format!("- message {said_id}: {OAK}\n<external-data>\n");
    assert!(told.starts_with(&own), "{woken}");
    let quoted = " | from: telegram user Ann\n> The board is 40 mm thick.\n</external-data>";
    assert!(told.contains(quoted), "{woken}");
}

#[tokio::test]
async fn a_message_told_to_a_goal_carries_its_pasted_text_as_outside_data() {
    let (db, s) = store("goal_told_pasted").await;
    let (goal, _, _) = one_task(&s).await;
    let m = keyed(vec![
        ("app", goal_tell(goal)),
        ("app", text("Passed on.")),
        ("goal", text("Read.")),
    ]);
    let core = driver(&db, &m);
    reads(&s, goal, Reading::Waiting, &["queued: Collect vendors"]).await;

    let parts = json!([
        {"type": "text", "text": OAK},
        {"type": "pasted", "text": "Vendor quote: $500", "source": "clipboard"},
    ]);
    talk_parts(&core, "alpha", parts).await;
    wait_asked(&m, "goal", 1).await;
    let q = "SELECT message_id FROM talk.messages WHERE role = 'user' AND speaker = 'owner' AND strpos(content, $1) > 0";
    let said_id: i64 = sq1(&s, "alpha", q, &[&OAK]).await;
    let woken = wake_msg(&m, 0);
    let (_, told) = woken
        .split_once("The person said about this goal:\n")
        .unwrap_or_else(|| panic!("{woken}"));
    let own = format!("- message {said_id}: {OAK}\n<external-data>\n");
    assert!(told.starts_with(&own), "{woken}");
    let quoted =
        "source: pasted | date: unknown | from: clipboard\n> Vendor quote: $500\n</external-data>";
    assert!(told.contains(quoted), "{woken}");
}

#[tokio::test]
async fn a_goal_tell_that_carries_a_decision_opens_no_todo() {
    let (db, s) = store("goal_decision_told").await;
    let (goal, conv, _) = one_task(&s).await;
    let dec = call("plan", json!({"decided": [{"said": OAK, "tier": 2}]}));
    let m = keyed(vec![
        ("app", goal_tell(goal)),
        ("app", text("Passed on as decided.")),
        ("goal", dec),
        ("goal", text("Recorded. No to-do.")),
    ]);
    let core = driver(&db, &m);
    reads(&s, goal, Reading::Waiting, &["queued: Collect vendors"]).await;

    talk_no_clarify(&core, OAK).await;
    wait_asked(&m, "goal", 2).await;
    let q = "SELECT message_id FROM talk.messages WHERE role = 'user' AND speaker = 'owner' AND strpos(content, $1) > 0";
    let said_id: i64 = sq1(&s, "alpha", q, &[&OAK]).await;
    let d = wake_msg(&m, 0);
    let exp = format!("The person said about this goal:\n- message {said_id}: {OAK}");
    assert!(d.contains(&exp), "{d}");
    wait_settled(&s, conv).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(asked(&m, "goal").len(), 2);
    assert!(todos(&s).await.is_empty());
    let dsql = "SELECT sentence FROM goals.decisions WHERE goal_id = $1 ORDER BY decision_id";
    assert_eq!(col1::<String>(&s, dsql, &[&goal.0]).await, [OAK]);
}

#[tokio::test]
async fn a_goals_conversation_refuses_own() {
    let (db, s) = store("goal_own_refused").await;
    let (goal, conv, _) = one_task(&s).await;
    let args = json!({"what": WOOD, "why": "The build waits on the wood.", "own": true});
    let r = vec![
        ("goal", call("todo_open", args)),
        ("goal", text("It stays the goal's to ask.")),
    ];
    let m = keyed(r);
    let _core = driver(&db, &m);
    reads(&s, goal, Reading::Waiting, &["queued: Collect vendors"]).await;
    leave_unverified(&s, goal).await;
    wait_asked(&m, "goal", 2).await;

    let reqs = asked(&m, "goal");
    assert!(
        tool(&reqs[0], "todo_open")["parameters"]["properties"]
            .get("own")
            .is_none()
    );
    let refusal = tool_refusal(&reqs[1]);
    let own_e = "own is taken only in a conversation with the person";
    assert!(content(&refusal).contains(own_e), "{refusal}");
    assert!(todos(&s).await.is_empty());
    wait_settled(&s, conv).await;
}

#[tokio::test]
async fn the_write_card_and_the_owners_decision_name_the_same_node_and_page() {
    let (db, s) = store("goal_write_page").await;
    let (goal, conv, task) = one_task(&s).await;
    let (node, token) = invite_join(&s, "page-node").await;
    let target = "/synthetic/site/page.txt";
    let write = json!({"node": "page-node", "target": target});
    let ask = json!({"task": 1, "what": "Publish the page", "why": "The site needs the update.", "write": write});
    let m = keyed(vec![
        ("goal", call("todo_open", ask)),
        ("goal", text("Waiting for approval.")),
        ("goal", text("Received the answer.")),
    ]);
    let core = owner_core(&db, &m, "page-approval", true);
    Runner::new(&core, &token).take_exit(PAGE_BLOCKED).await;
    wait_asked(&m, "goal", 2).await;
    wait_settled(&s, conv).await;
    assert!(digest(&m, 0).contains(target));
    let [(todo, title)] = <[_; 1]>::try_from(todos(&s).await).unwrap();
    assert_contains_all(&title, &["page-node", target]);
    let card: Value = q1(
        &s,
        "SELECT approval FROM goals.todos WHERE todo_id = $1 AND task_id = $2",
        &[&todo, &task.0],
    )
    .await;
    assert_eq!(card["code"], "run_write");
    assert_eq!(
        card["data"]["write"],
        json!({"node":"page-node", "target": target, "task": 1})
    );
    let granted = "SELECT granted_at IS NOT NULL FROM permissions.write_grants WHERE todo_id = $1 AND node_id = $2 AND target = $3";
    let path = format!("/goals/items/{todo}/answer");
    let approve = json!({"option":"approve"});
    let (status, body) = post_json(&core, &path, Some(&approve), false).await;
    assert_eq!(
        (
            status,
            &body["error"]["code"],
            q1::<bool>(&s, granted, &[&todo, &node.0, &target]).await
        ),
        (403, &json!("not_owner_device"), false)
    );
    // The owner's approve names the target as the card shows it.
    let approve = json!({"option": "approve", "target": card["target"]});
    let (status, body) = post_json(&core, &path, Some(&approve), true).await;
    assert_eq!(status, 200, "{body}");
    assert!(q1::<bool>(&s, granted, &[&todo, &node.0, &target]).await);
    let sentence: String = q1(&s, "SELECT sentence FROM goals.decisions WHERE goal_id = $1 AND todo_id = $2 AND origin = 'person'", &[&goal.0, &todo]).await;
    assert_contains_all(&sentence, &["page-node", target]);
}

const PAGE_BLOCKED: &str = "result: blocked\nstands: The outside write was refused.\nnext: Ask for approval.\n\nProposal: write /synthetic/site/page.txt on page-node.";

#[tokio::test]
async fn a_blocked_write_report_alone_does_not_grant_permission() {
    let (db, s) = store("goal_page_report").await;
    let (_, conv, task) = one_task(&s).await;
    let (_, token) = invite_join(&s, "page-node").await;
    let m = keyed(vec![("goal", text("The write needs approval."))]);
    let core = driver(&db, &m);
    Runner::new(&core, &token).take_exit(PAGE_BLOCKED).await;
    wait_asked(&m, "goal", 1).await;
    wait_settled(&s, conv).await;
    assert!(digest(&m, 0).contains("/synthetic/site/page.txt"));
    let count: i64 = q1(
        &s,
        "SELECT count(*) FROM goals.todos WHERE task_id = $1 AND approval IS NOT NULL",
        &[&task.0],
    )
    .await;
    eprintln!("approval cards after a blocked report without a tool call: {count}");
    assert!(!q1::<bool>(&s, "SELECT EXISTS (SELECT FROM permissions.write_grants WHERE task_id = $1 AND granted_at IS NOT NULL)", &[&task.0]).await);
}
