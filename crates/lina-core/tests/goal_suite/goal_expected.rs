use crate::common::*;

const PURPOSE: &str = "A place to sit";
const DIRECTION: &str = "Buy one office chair.";
const CORRECTED: &str = "Five chair vendors in Lisbon, with prices in one table.";
const ASKED: &str =
    "One concrete example of what done looks like, with real figures or names from the request";
const REPLACED: &str = "The goal's expected line, replaced: only when the person corrected what done looks like. One concrete example, with their figures or names";
const LINE: &str = "The vendors are being collected.";
const BLANK_PLAN: &str = "plan's expected is one concrete example of what done looks like; leave it out to keep the current line";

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

async fn assert_nothing_opened(s: &Store) {
    for sql in [
        "SELECT count(*) FROM goals.goals",
        "SELECT count(*) FROM goals.goal_expected",
        "SELECT count(*) FROM public.events WHERE source = 'goals'",
    ] {
        assert_eq!(q1::<i64>(s, sql, &[]).await, 0, "{sql}");
    }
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
async fn goal_open_refuses_a_goal_with_no_expected_line() {
    let omit = json!({"title": "Buy chairs", "purpose": PURPOSE, "direction": DIRECTION});
    let blank = json!({"title": "Buy chairs", "purpose": PURPOSE, "direction": DIRECTION, "expected": "   "});
    let both = json!({"title": "Buy chairs", "purpose": PURPOSE, "direction": DIRECTION, "expected": "   ", "area": "nowhere"});
    let replies = vec![
        ("app", call_id("call_omit", "goal_open", omit)),
        ("app", call_id("call_blank", "goal_open", blank)),
        ("app", call_id("call_both", "goal_open", both)),
        ("app", text("Nothing was opened.")),
    ];
    let (_db, s, m, core) =
        boot_talk("goal_expected_refused", replies, "Buy a chair.", "app", 4).await;

    let app = asked(&m, "app");
    let offered = tool(&app[0], "goal_open");
    let required = offered["parameters"]["required"].as_array().unwrap();
    assert!(required.iter().any(|n| n == "expected"));
    assert_eq!(
        offered["parameters"]["properties"]["expected"]["description"],
        ASKED
    );
    let omitted = tool_result_text(&app[1], "call_omit");
    let head = "Validation failed for tool \"goal_open\":\n  - expected: is required\n";
    assert!(omitted.starts_with(head), "{omitted}");
    let blanks = tool_result(&app[2], "call_blank");
    let refusal = "goal_open needs an expected: one concrete example of what done looks like";
    assert_eq!(blanks["error"], refusal, "{blanks}");
    let both = tool_result(&app[3], "call_both");
    assert_eq!(both["error"], refusal, "{both}");
    drop(core);
    assert_nothing_opened(&s).await;
}

#[tokio::test]
async fn goal_open_refused_for_its_area_writes_no_goal_and_no_expected_line() {
    let area = json!({"title": "Buy chairs", "purpose": PURPOSE, "direction": DIRECTION, "expected": EXPECTED, "area": "nowhere"});
    let replies = vec![
        ("app", call_id("call_area", "goal_open", area)),
        ("app", text("Nothing was opened.")),
    ];
    let (_db, s, m, core) =
        boot_talk("goal_expected_area", replies, "Buy a chair.", "app", 2).await;

    let refused = tool_result(&asked(&m, "app")[1], "call_area");
    assert!(refused.get("error").is_some(), "{refused}");
    drop(core);
    assert_nothing_opened(&s).await;
}

#[tokio::test]
async fn a_goal_keeps_its_expected_line_and_its_session_reads_it_under_the_direction() {
    let replies = vec![text("Nothing to plan yet.")];
    let (_db, s, m, core, id) = opened("goal_expected_kept", replies, 1).await;

    assert_eq!(item(&core, id).await["goal"]["expected"], EXPECTED);
    assert_eq!(stored(&s, id).await, (Some(EXPECTED.into()), Vec::new()));
    let digest = digest(&m, 0);
    let lines: Vec<&str> = digest.lines().collect();
    let at = lines
        .iter()
        .position(|l| l.starts_with("Direction"))
        .unwrap_or_else(|| panic!("{digest}"));
    assert!(lines[at].ends_with(DIRECTION), "{digest}");
    assert_eq!(lines[at + 1], format!("Expected: {EXPECTED}"), "{digest}");
    assert!(lines[at + 2].starts_with("Stand:"), "{digest}");
}

#[tokio::test]
async fn plan_replaces_the_expected_line_and_the_earlier_line_stays_in_history() {
    let replies = vec![
        plan(json!({"expected": format!("  {CORRECTED}  ")})),
        text("The line is corrected."),
        text("Noted the answer."),
    ];
    let (_db, s, m, core, id) = opened("goal_expected_replaced", replies, 2).await;
    let conv: Uuid = q1(
        &s,
        "SELECT conversation_id FROM goals.goals WHERE goal_id = $1",
        &[&id],
    )
    .await;
    wait_settled(&s, conv).await;

    let offered = tool(&asked(&m, "goal")[0], "plan");
    assert_eq!(
        offered["parameters"]["properties"]["expected"]["description"],
        REPLACED
    );
    assert_eq!(item(&core, id).await["goal"]["expected"], CORRECTED);
    assert_eq!(
        stored(&s, id).await,
        (Some(CORRECTED.into()), vec![EXPECTED.to_owned()])
    );

    let ask = NewTodo {
        once_key: Some("city"),
        ..new_todo(Some(GoalId(id)), "Which city?")
    };
    let todo = open_todo(&s, "alpha", ask).await;
    answer_item(&core, todo.0, "Lisbon").await;
    wait_asked(&m, "goal", 3).await;
    let next = digest(&m, 2);
    assert!(next.contains(&format!("Expected: {CORRECTED}")), "{next}");
    assert!(!next.contains(EXPECTED), "{next}");
    assert!(digest(&m, 0).contains(&format!("Expected: {EXPECTED}")));
}

#[tokio::test]
async fn a_plan_that_is_refused_leaves_the_expected_line_and_its_history_as_they_were() {
    let drop = json!([{"task": 9, "why": "there is no such task"}]);
    let missing = json!({"drop": drop, "expected": CORRECTED});
    let blank = json!({"expected": "   ", "line": LINE});
    let task = json!({"title": "Ask vendors", "purpose": "prices", "done_when": "RESULT.md lists five", "kind": "other", "brief": "Ask five vendors.", "proof": [{"kind": "file", "what": "the file the result names"}], "tool": "no-such-tool"});
    let unproven = json!({"add": [task], "expected": CORRECTED});
    let replies = vec![
        call_id("call_missing", "plan", missing),
        call_id("call_blank", "plan", blank),
        call_id("call_unproven", "plan", unproven),
        text("All were refused."),
    ];
    let (_db, s, m, _core, id) = opened("goal_expected_plan_refused", replies, 4).await;

    let goal = asked(&m, "goal");
    let missed = tool_result(&goal[1], "call_missing");
    assert!(missed.get("error").is_some(), "{missed}");
    let blanks = tool_result(&goal[2], "call_blank");
    assert_eq!(blanks["error"], BLANK_PLAN, "{blanks}");
    let unproven = tool_result(&goal[3], "call_unproven");
    assert!(unproven.get("error").is_some(), "{unproven}");
    let tasks = "SELECT count(*) FROM goals.tasks WHERE goal_id = $1";
    assert_eq!(q1::<i64>(&s, tasks, &[&id]).await, 0);
    assert_eq!(stored(&s, id).await, (Some(EXPECTED.into()), Vec::new()));
    let sql = "SELECT line FROM goals.goals WHERE goal_id = $1";
    let line: Option<String> = q1(&s, sql, &[&id]).await;
    assert_ne!(line.as_deref(), Some(LINE));
}

#[tokio::test]
async fn a_plan_with_the_expected_line_it_already_has_writes_no_history() {
    let replies = vec![
        plan(json!({"expected": format!("  {EXPECTED}  ")})),
        text("The line stands."),
    ];
    let (_db, s, m, _core, id) = opened("goal_expected_same", replies, 2).await;

    let result = tool_results(&asked(&m, "goal")[1]);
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
