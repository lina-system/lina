use crate::common::*;

const PURPOSE: &str = "A place to sit";
const DIRECTION: &str = "Buy one office chair.";
const EXPECTED: &str = "Five chair vendors with prices in one table.";
const CORRECTED: &str = "Five chair vendors in Lisbon, with prices in one table.";
const OFFERED: &str = "The goal's expected line: one concrete example of what done looks like, with the person's figures or names. Set it when you first plan; replace it only when the person corrects what done looks like";
const LINE: &str = "The vendors are being collected.";
const BLANK_PLAN: &str = "plan's expected is one concrete example of what done looks like; leave it out to keep the current line";
const MIXED_READ: &str = "read a task separately from changing the plan";

type Opened = (Database, Store, Magpie, Core, Uuid);

async fn opened(name: &str, goal_replies: Vec<Reply>, wakes: usize) -> Opened {
    let mut replies = vec![
        ("app", gopen("Buy chairs", PURPOSE, DIRECTION)),
        ("app", text("The goal is open.")),
    ];
    replies.extend(goal_replies.into_iter().map(|r| ("goal", r)));
    let (db, s, m, core) = boot_talk(name, replies, "Buy a chair.", "goal", wakes).await;
    let sql = "SELECT goal_id FROM goals.goals WHERE title = 'Buy chairs'";
    let id: Uuid = q1(&s, sql, &[]).await;
    (db, s, m, core, id)
}

async fn stored(s: &Store, goal: Uuid) -> (Option<String>, Vec<String>) {
    let now = "SELECT expected FROM goals.goals WHERE goal_id = $1";
    let kept = "SELECT expected FROM goals.goal_expected WHERE goal_id = $1 ORDER BY n";
    (q1(s, now, &[&goal]).await, col1(s, kept, &[&goal]).await)
}

/// Answers a fresh question of the goal, which wakes its session once more.
async fn wake_again(s: &Store, core: &Core, m: &Magpie, goal: Uuid, key: &str, asked_total: usize) {
    let conv: Uuid = q1(
        s,
        "SELECT conversation_id FROM goals.goals WHERE goal_id = $1",
        &[&goal],
    )
    .await;
    wait_settled(s, conv).await;
    let ask = NewTodo {
        once_key: Some(key),
        ..new_todo(Some(GoalId(goal)), "Which city?")
    };
    let todo = open_todo(s, "alpha", ask).await;
    answer_item(core, todo.0, "Lisbon").await;
    wait_asked(m, "goal", asked_total).await;
}

async fn goal_events(s: &Store, goal: GoalId) -> i64 {
    let sql =
        "SELECT count(*) FROM public.events WHERE source = 'goals' AND kind = 'goal' AND id = $1";
    q1(s, sql, &[&goal.0.to_string()]).await
}

async fn expect(s: &Store, goal: GoalId, line: &str) -> bool {
    shared(s, async |tx| {
        lina_core::goals::goal_expect(tx, goal, line).await
    })
    .await
}

fn plan(args: Value) -> Reply {
    call("plan", args)
}

#[tokio::test]
async fn a_goal_opens_with_no_expected_line_and_its_digest_shows_none() {
    let replies = vec![text("Nothing to plan yet.")];
    let (_db, s, m, core, id) = opened("goal_expected_none", replies, 1).await;

    assert!(item(&core, id).await["goal"]["expected"].is_null());
    assert_eq!(stored(&s, id).await, (None, Vec::new()));
    let first = digest(&m, 0);
    assert!(!first.contains("Expected:"), "{first}");
    let offered = tool(&asked(&m, "goal")[0], "plan");
    assert_eq!(
        offered["parameters"]["properties"]["expected"]["description"],
        OFFERED
    );
}

#[tokio::test]
async fn plan_sets_the_expected_line_then_replaces_it_and_the_earlier_line_stays_in_history() {
    let replies = vec![
        plan(json!({"expected": format!("  {EXPECTED}  ")})),
        text("The line is set."),
        plan(json!({"expected": CORRECTED})),
        text("The line is corrected."),
        text("Noted the answer."),
    ];
    let (_db, s, m, core, id) = opened("goal_expected_set", replies, 2).await;
    assert_eq!(item(&core, id).await["goal"]["expected"], EXPECTED);
    assert_eq!(stored(&s, id).await, (Some(EXPECTED.into()), Vec::new()));

    wake_again(&s, &core, &m, id, "city", 4).await;
    let second = digest(&m, 1);
    let lines: Vec<&str> = second.lines().collect();
    let at = lines
        .iter()
        .position(|l| l.starts_with("Direction"))
        .unwrap_or_else(|| panic!("{second}"));
    assert!(lines[at].ends_with(DIRECTION), "{second}");
    assert_eq!(lines[at + 1], format!("Expected: {EXPECTED}"), "{second}");
    assert!(lines[at + 2].starts_with("Stand:"), "{second}");
    assert_eq!(item(&core, id).await["goal"]["expected"], CORRECTED);
    assert_eq!(
        stored(&s, id).await,
        (Some(CORRECTED.into()), vec![EXPECTED.to_owned()])
    );

    wake_again(&s, &core, &m, id, "street", 5).await;
    let third = digest(&m, 2);
    assert!(third.contains(&format!("Expected: {CORRECTED}")), "{third}");
    assert!(!third.contains(EXPECTED), "{third}");
}

#[tokio::test]
async fn a_plan_that_is_refused_leaves_the_expected_line_and_its_history_as_they_were() {
    let drop = json!([{"task": 9, "why": "there is no such task"}]);
    let missing = json!({"drop": drop, "expected": CORRECTED});
    let blank = json!({"expected": "   ", "line": LINE});
    let task = json!({"title": "Ask vendors", "purpose": "prices", "done_when": "RESULT.md lists five", "kind": "other", "brief": "Ask five vendors.", "proof": [{"kind": "file", "what": "the file the result names"}], "tool": "no-such-tool"});
    let unproven = json!({"add": [task], "expected": CORRECTED});
    let mixed = json!({"read": 1, "expected": CORRECTED});
    let replies = vec![
        call_id("call_missing", "plan", missing),
        call_id("call_blank", "plan", blank),
        call_id("call_unproven", "plan", unproven),
        call_id("call_mixed", "plan", mixed),
        text("All were refused."),
    ];
    let (_db, s, m, _core, id) = opened("goal_expected_plan_refused", replies, 5).await;

    let goal = asked(&m, "goal");
    let missed = tool_result(&goal[1], "call_missing");
    assert!(missed.get("error").is_some(), "{missed}");
    let blanks = tool_result(&goal[2], "call_blank");
    assert_eq!(blanks["error"], BLANK_PLAN, "{blanks}");
    let unproven = tool_result(&goal[3], "call_unproven");
    assert!(unproven.get("error").is_some(), "{unproven}");
    let mixed = tool_result(&goal[4], "call_mixed");
    assert_eq!(mixed["error"], MIXED_READ, "{mixed}");
    let tasks = "SELECT count(*) FROM goals.tasks WHERE goal_id = $1";
    assert_eq!(q1::<i64>(&s, tasks, &[&id]).await, 0);
    assert_eq!(stored(&s, id).await, (None, Vec::new()));
    let sql = "SELECT line FROM goals.goals WHERE goal_id = $1";
    let line: Option<String> = q1(&s, sql, &[&id]).await;
    assert_ne!(line.as_deref(), Some(LINE));
}

#[tokio::test]
async fn a_plan_with_the_expected_line_it_already_has_writes_no_history() {
    let replies = vec![
        plan(json!({"expected": EXPECTED})),
        plan(json!({"expected": format!("  {EXPECTED}  ")})),
        text("The line stands."),
    ];
    let (_db, s, m, _core, id) = opened("goal_expected_same", replies, 3).await;

    let result = tool_results(&asked(&m, "goal")[2]);
    assert!(result[0].get("error").is_none(), "{result:?}");
    assert_eq!(stored(&s, id).await, (Some(EXPECTED.into()), Vec::new()));
}

#[tokio::test]
async fn a_replaced_expected_line_is_one_goal_event_and_the_same_line_is_none() {
    let (_db, s) = store("goal_expected_event").await;
    let (goal, _, _) = open_goal(&s, "alpha", "Buy chairs", DIRECTION, &[]).await;
    let before = goal_events(&s, goal).await;

    assert!(expect(&s, goal, EXPECTED).await);
    assert_eq!(goal_events(&s, goal).await, before + 1);
    assert!(expect(&s, goal, CORRECTED).await);
    assert_eq!(goal_events(&s, goal).await, before + 2);
    assert!(!expect(&s, goal, CORRECTED).await);
    assert_eq!(goal_events(&s, goal).await, before + 2);
    assert_eq!(
        stored(&s, goal.0).await,
        (Some(CORRECTED.into()), vec![EXPECTED.to_owned()])
    );
}
