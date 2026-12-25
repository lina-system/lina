use chrono::{DateTime, NaiveDate, Utc};
use lina_core::goals::{
    CheckDirection, CheckOrigin, CheckOutcome, NewDatedCheck, ReviewResult, dated_check_add,
    dated_check_review, dated_checks_due, dated_checks_for_goal, record_from_expected,
};

use crate::common::*;

const PURPOSE: &str = "A place to sit";
const DIRECTION: &str = "Buy one office chair.";
const EXPECTED: &str = "Five chair vendors with prices in one table.";
const CORRECTED: &str = "Five chair vendors in Lisbon, with prices in one table.";
const MEASURABLE: &str = "Signups at least 200 users by 2027-01-15";
const MEASURABLE_NEXT: &str = "Signups at least 350 users by 2027-02-01";
const OFFERED: &str = "The goal's expected line: one concrete example of what done looks like, with the person's figures or names. Set it when you first plan; replace it only when the person corrects what done looks like";
const LINE: &str = "The vendors are being collected.";
const BLANK_PLAN: &str = "plan's expected is one concrete example of what done looks like; leave it out to keep the current line";
const MIXED_READ: &str = "read a task separately from changing the plan";

type Opened = (Database, Store, Magpie, Core, Uuid);

fn gopen_expected(title: &str, purpose: &str, dir: &str, expected: &str) -> Reply {
    call(
        "goal_open",
        json!({
            "title": title,
            "purpose": purpose,
            "direction": dir,
            "expected": expected,
            "how": "proceed",
        }),
    )
}

async fn opened_with(name: &str, expected: &str, goal_replies: Vec<Reply>, wakes: usize) -> Opened {
    let mut replies = vec![
        (
            "app",
            gopen_expected("Buy chairs", PURPOSE, DIRECTION, expected),
        ),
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

fn day(y: i32, m: u32, d: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(y, m, d).unwrap()
}

async fn insert_source(
    db: &Database,
    agent: &str,
    published_on: Option<NaiveDate>,
    period_end: Option<NaiveDate>,
    read_at: &str,
) -> i64 {
    let (owner, conn) = tokio_postgres::connect(&db.owner_dsn(), tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(conn);
    let read_at = DateTime::parse_from_rfc3339(read_at)
        .unwrap()
        .with_timezone(&Utc);
    let read_sys = std::time::SystemTime::from(read_at);
    let published_s = published_on.map(|d| d.to_string());
    let period_s = period_end.map(|d| d.to_string());
    let row = owner
        .query_one(
            "WITH c AS (
                 INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
                 VALUES (gen_random_uuid(), $1, 'goal', 'x') RETURNING conversation_id
             ),
             t AS (
                 INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
                 SELECT gen_random_uuid(), $1, conversation_id, 'complete', 'm', 'medium' FROM c
                 RETURNING turn_id
             ),
             m AS (
                 INSERT INTO talk.messages (uid, source, agent_id, role, content, content_sha256, turn_id)
                 SELECT 'agent:' || $1 || ':' || gen_random_uuid()::text, 'agent', $1, 'tool', 'result', 'x', turn_id
                 FROM t RETURNING turn_id, message_id
             )
             INSERT INTO memory.sources (
                 agent_id, turn_id, message_id, kind, origin, sha256, bytes, body,
                 published_on, period_start, period_end, read_at
             )
             SELECT $1, turn_id, message_id, 'web_page', 'https://example.org/report',
                    encode(sha256(convert_to('body', 'UTF8')), 'hex'), 4, 'body',
                    $2::text::date, $3::text::date, $3::text::date, $4
             FROM m
             RETURNING source_id",
            &[&agent, &published_s, &period_s, &read_sys],
        )
        .await
        .unwrap();
    row.get(0)
}

#[tokio::test]
async fn goal_open_refuses_missing_or_blank_expected_and_keeps_one_in_digest() {
    let omit = json!({"title": "Buy chairs", "purpose": PURPOSE, "direction": DIRECTION, "how": "proceed"});
    let blank = json!({"title": "Buy chairs", "purpose": PURPOSE, "direction": DIRECTION, "how": "proceed", "expected": "   "});
    let replies = vec![
        ("app", call_id("call_omit", "goal_open", omit)),
        ("app", call_id("call_blank", "goal_open", blank)),
        ("app", text("Nothing was opened.")),
    ];
    let (_db, s, m, core) =
        boot_talk("goal_expected_refused", replies, "Buy a chair.", "app", 3).await;

    let app = asked(&m, "app");
    let omitted = tool_result_text(&app[1], "call_omit");
    let head = "Validation failed for tool \"goal_open\":\n  - expected: is required\n";
    assert!(omitted.starts_with(head), "{omitted}");
    let blanks = tool_result(&app[2], "call_blank");
    assert_eq!(
        blanks["error"],
        "goal_open needs an expected: one concrete example of what done looks like",
        "{blanks}"
    );
    drop(core);
    assert_eq!(
        q1::<i64>(&s, "SELECT count(*) FROM goals.goals", &[]).await,
        0
    );
}

#[tokio::test]
async fn goal_open_keeps_expected_on_item_and_first_digest_under_direction() {
    let replies = vec![text("Nothing to plan yet.")];
    let (_db, s, m, core, id) =
        opened_with("goal_expected_open", &format!("  {EXPECTED}  "), replies, 1).await;

    assert_eq!(item(&core, id).await["goal"]["expected"], EXPECTED);
    assert_eq!(stored(&s, id).await, (Some(EXPECTED.into()), Vec::new()));
    // Opening writes one goal event and each wake one more; expected adds none. The core may wake the goal again at any
    // time after its first turn, so both are read in one statement.
    let sql = "SELECT (SELECT count(*) FROM public.events
                       WHERE source = 'goals' AND kind = 'goal' AND id = goal_id::text), wakes::bigint
               FROM goals.goals WHERE goal_id = $1";
    let row = shared(&s, async |tx| Ok(tx.query_one(sql, &[&id]).await?)).await;
    let (events, wakes): (i64, i64) = (row.get(0), row.get(1));
    assert!(wakes >= 1);
    assert_eq!(events, 1 + wakes);

    let first = digest(&m, 0);
    let lines: Vec<&str> = first.lines().collect();
    let at = lines
        .iter()
        .position(|l| l.starts_with("Direction"))
        .unwrap_or_else(|| panic!("{first}"));
    assert!(lines[at].ends_with(DIRECTION), "{first}");
    assert_eq!(lines[at + 1], format!("Expected: {EXPECTED}"), "{first}");
    assert!(lines[at + 2].starts_with("Stand:"), "{first}");

    let offered = tool(&asked(&m, "goal")[0], "plan");
    assert_eq!(
        offered["parameters"]["properties"]["expected"]["description"],
        OFFERED
    );
}

#[tokio::test]
async fn plan_replaces_expected_keeps_history_and_finish_report_shows_current() {
    let replies = vec![
        plan(json!({"expected": CORRECTED})),
        text("The line is corrected."),
        text("Noted the answer."),
    ];
    let (db, s, m, core, id) = opened_with("goal_expected_set", EXPECTED, replies, 2).await;
    assert_eq!(item(&core, id).await["goal"]["expected"], CORRECTED);
    assert_eq!(
        stored(&s, id).await,
        (Some(CORRECTED.into()), vec![EXPECTED.to_owned()])
    );

    wake_again(&s, &core, &m, id, "street", 3).await;
    let second = digest(&m, 2);
    let lines: Vec<&str> = second.lines().collect();
    let at = lines
        .iter()
        .position(|l| l.starts_with("Direction"))
        .unwrap_or_else(|| panic!("{second}"));
    assert!(lines[at].ends_with(DIRECTION), "{second}");
    assert_eq!(lines[at + 1], format!("Expected: {CORRECTED}"), "{second}");
    assert!(lines[at + 2].starts_with("Stand:"), "{second}");
    assert!(!second.contains(EXPECTED), "{second}");

    let conv: Uuid = q1(
        &s,
        "SELECT conversation_id FROM goals.goals WHERE goal_id = $1",
        &[&id],
    )
    .await;
    wait_settled(&s, conv).await;
    // Stop the background driver so it cannot consume the finish report before `goals::ends`.
    drop(core);
    let owner_msg: i64 = scoped(&s, "alpha", async |tx| {
        Ok::<_, lina_core::store::StoreError>(
            tx.query_one(
                "SELECT message_id FROM talk.messages WHERE role = 'user' ORDER BY message_id LIMIT 1",
                &[],
            )
            .await?
            .get(0),
        )
    })
    .await;
    let open_reqs: Vec<String> = col1(
        &s,
        "SELECT req_key FROM goals.goal_requests WHERE goal_id = $1 AND status = 'open'",
        &[&id],
    )
    .await;
    scoped(&s, "alpha", async |tx| {
        for req_key in &open_reqs {
            goals::ledger::withdraw_request(tx, GoalId(id), req_key, owner_msg, "test finish")
                .await?;
        }
        Ok::<(), lina_core::store::StoreError>(())
    })
    .await;
    assert!(
        shared(&s, async |tx| {
            goals::goal_done(
                tx,
                GoalId(id),
                Some("Collected five vendors in Lisbon."),
                &[],
                &[],
            )
            .await
        })
        .await
    );
    let reader = owner_core(&db, &m, "goal-expected-set-read", false);
    let finished = item(&reader, id).await;
    assert_eq!(finished["goal"]["expected"], CORRECTED);
    assert_eq!(finished["goal"]["finish"]["expected"], CORRECTED);
    assert_eq!(
        stored(&s, id).await,
        (Some(CORRECTED.into()), vec![EXPECTED.to_owned()])
    );

    let report_turns = goals::ends(&s, false).await;
    assert!(
        report_turns
            .iter()
            .any(|t| t.content.contains(&format!("Expected: {CORRECTED}"))
                && !t.content.contains(EXPECTED)),
        "{:?}",
        report_turns.iter().map(|t| &t.content).collect::<Vec<_>>()
    );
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
    let (_db, s, m, _core, id) =
        opened_with("goal_expected_plan_refused", EXPECTED, replies, 5).await;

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
    let (_db, s, m, _core, id) = opened_with("goal_expected_same", EXPECTED, replies, 2).await;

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

    let first_check = scoped(&s, "alpha", async |tx| {
        record_from_expected(tx, goal, MEASURABLE, CheckOrigin::Agent, None).await
    })
    .await;
    assert!(first_check.is_some());
    assert_eq!(goal_events(&s, goal).await, before + 3);
    let same_check = scoped(&s, "alpha", async |tx| {
        record_from_expected(
            tx,
            goal,
            &format!("  {MEASURABLE}  "),
            CheckOrigin::Agent,
            None,
        )
        .await
    })
    .await;
    assert_eq!(same_check, first_check);
    assert_eq!(goal_events(&s, goal).await, before + 3);
}

#[tokio::test]
async fn expected_measurable_outcome_and_decision_checks_keep_their_origin() {
    let prose_replies = vec![text("Planned prose.")];
    let (_db, s, _m, _core, prose_id) =
        opened_with("goal_check_prose", EXPECTED, prose_replies, 1).await;
    let prose_checks = scoped(&s, "alpha", async |tx| {
        dated_checks_for_goal(tx, GoalId(prose_id)).await
    })
    .await;
    assert!(prose_checks.is_empty(), "{prose_checks:?}");

    let replies = vec![
        plan(json!({"expected": MEASURABLE_NEXT})),
        text("Updated measurable expected line."),
    ];
    let (_db2, s2, _m2, _core2, id) =
        opened_with("goal_check_measured", MEASURABLE, replies, 2).await;
    let decision_id: i64 = q1(
        &s2,
        "INSERT INTO goals.decisions (goal_id, agent, sentence, origin, tier)
         VALUES ($1, 'alpha', 'Keep CAC below 40 dollars', 'person', 3)
         RETURNING decision_id",
        &[&id],
    )
    .await;
    scoped(&s2, "alpha", async |tx| {
        dated_check_add(
            tx,
            NewDatedCheck {
                goal: GoalId(id),
                decision: Some(decision_id),
                what: "CAC",
                direction: CheckDirection::Below,
                threshold: "40",
                unit: "dollars",
                due_date: day(2027, 2, 15),
                origin: CheckOrigin::Person,
                source_message_id: None,
                source_expected: None,
                on_person_ground: false,
            },
        )
        .await?;
        dated_check_add(
            tx,
            NewDatedCheck {
                goal: GoalId(id),
                decision: Some(decision_id),
                what: "Refund rate",
                direction: CheckDirection::AtMost,
                threshold: "2.5",
                unit: "%",
                due_date: day(2027, 2, 20),
                origin: CheckOrigin::Agent,
                source_message_id: None,
                source_expected: None,
                on_person_ground: true,
            },
        )
        .await
    })
    .await;

    let checks = scoped(&s2, "alpha", async |tx| {
        dated_checks_for_goal(tx, GoalId(id)).await
    })
    .await;
    assert_eq!(checks.len(), 4, "{checks:?}");
    assert_eq!(
        (
            checks[0].decision_id,
            checks[0].what.as_str(),
            checks[0].direction,
            checks[0].threshold.as_str(),
            checks[0].unit.as_str(),
            checks[0].due_date,
            checks[0].origin,
            checks[0].source_expected.as_deref(),
        ),
        (
            None,
            "Signups",
            CheckDirection::AtLeast,
            "200",
            "users",
            day(2027, 1, 15),
            CheckOrigin::Agent,
            Some(MEASURABLE),
        )
    );
    assert_eq!(checks[1].threshold, "350");
    assert_eq!(checks[1].due_date, day(2027, 2, 1));
    assert_eq!(
        (
            checks[2].decision_id,
            checks[2].origin,
            checks[2].on_person_ground
        ),
        (Some(decision_id), CheckOrigin::Person, false)
    );
    assert_eq!(
        (
            checks[3].decision_id,
            checks[3].origin,
            checks[3].on_person_ground
        ),
        (Some(decision_id), CheckOrigin::Agent, true)
    );
}

#[tokio::test]
async fn due_check_enters_agent_session_once_with_fake_clock() {
    let (_db, s) = store("dated_check_due_once").await;
    let (open_g, _, _) = open_goal(&s, "alpha", "Grow signups", "Hit 200 users.", &[]).await;
    let (done_g, _, _) = open_goal(&s, "alpha", "Ship onboarding", "Finish flow.", &[]).await;
    assert!(
        shared(&s, async |tx| goals::goal_done(
            tx,
            done_g,
            Some("Shipped."),
            &[],
            &[]
        )
        .await)
        .await
    );

    let open_chk = scoped(&s, "alpha", async |tx| {
        dated_check_add(
            tx,
            NewDatedCheck {
                goal: open_g,
                decision: None,
                what: "Signups",
                direction: CheckDirection::AtLeast,
                threshold: "200",
                unit: "users",
                due_date: day(2027, 1, 15),
                origin: CheckOrigin::Agent,
                source_message_id: None,
                source_expected: None,
                on_person_ground: false,
            },
        )
        .await
    })
    .await;
    let done_chk = scoped(&s, "alpha", async |tx| {
        dated_check_add(
            tx,
            NewDatedCheck {
                goal: done_g,
                decision: None,
                what: "Activation",
                direction: CheckDirection::Above,
                threshold: "40",
                unit: "%",
                due_date: day(2027, 1, 15),
                origin: CheckOrigin::Person,
                source_message_id: None,
                source_expected: None,
                on_person_ground: false,
            },
        )
        .await
    })
    .await;

    assert!(dated_checks_due(&s, day(2027, 1, 14)).await.is_empty());

    let first = dated_checks_due(&s, day(2027, 1, 15)).await;
    assert_eq!(
        first.len(),
        2,
        "{:?}",
        first.iter().map(|t| &t.content).collect::<Vec<_>>()
    );
    assert!(
        first
            .iter()
            .any(|t| t.content.contains(&open_chk.to_string()))
    );
    assert!(
        first
            .iter()
            .any(|t| t.content.contains(&done_chk.to_string()))
    );

    assert!(dated_checks_due(&s, day(2027, 1, 15)).await.is_empty());
    assert!(dated_checks_due(&s, day(2027, 2, 1)).await.is_empty());

    let open_rows = scoped(&s, "alpha", async |tx| {
        dated_checks_for_goal(tx, open_g).await
    })
    .await;
    let done_rows = scoped(&s, "alpha", async |tx| {
        dated_checks_for_goal(tx, done_g).await
    })
    .await;
    assert!(open_rows[0].entered && open_rows[0].entered_turn_id.is_some());
    assert!(done_rows[0].entered && done_rows[0].entered_turn_id.is_some());
}

/// The check of an ended goal opens its turn in the chat. It counts as entered, so only the restart can run it.
#[tokio::test]
async fn a_due_check_whose_turn_had_not_begun_runs_after_a_restart() {
    let (db, s) = store("dated_check_restart").await;
    let (goal, _, _) = open_goal(&s, "alpha", "Ship onboarding", "Finish flow.", &[]).await;
    assert!(
        shared(&s, async |tx| goals::goal_done(tx, goal, None, &[], &[])
            .await)
        .await
    );
    // The end is told in a turn of its own, queued before the check.
    assert_eq!(goals::ends(&s, false).await.len(), 1);
    let check = scoped(&s, "alpha", async |tx| {
        dated_check_add(
            tx,
            NewDatedCheck {
                goal,
                decision: None,
                what: "Activation",
                direction: CheckDirection::Above,
                threshold: "40",
                unit: "%",
                due_date: day(2027, 1, 15),
                origin: CheckOrigin::Agent,
                source_message_id: None,
                source_expected: None,
                on_person_ground: false,
            },
        )
        .await
    })
    .await;
    assert_eq!(dated_checks_due(&s, day(2027, 1, 15)).await.len(), 1);
    assert_eq!(app_turns(&s).await, ["queued", "queued"]);

    let m = keyed(vec![
        ("app", text("Onboarding is shipped.")),
        ("app", text("Activation is reviewed.")),
    ]);
    let _core = driver(&db, &m);
    let due = format!("Dated check {check} is due");
    until("the due check did not run after the restart", async || {
        asked(&m, "app").iter().any(|r| joined(r).contains(&due))
    })
    .await;
    until("both turns did not complete", async || {
        app_turns(&s).await == ["complete", "complete"]
    })
    .await;
    assert_eq!(asked(&m, "app").len(), 2);
}

#[tokio::test]
async fn dated_check_review_rejects_early_evidence_and_records_outcome_once() {
    let (db, s) = store_agents("dated_check_review", &["alpha", "beta"]).await;
    let (goal, _, _) = open_goal(&s, "alpha", "Grow signups", "Hit targets.", &[]).await;
    let due = day(2027, 1, 15);

    let add = async |what: &str| {
        scoped(&s, "alpha", async |tx| {
            dated_check_add(
                tx,
                NewDatedCheck {
                    goal,
                    decision: None,
                    what,
                    direction: CheckDirection::AtLeast,
                    threshold: "100",
                    unit: "users",
                    due_date: due,
                    origin: CheckOrigin::Agent,
                    source_message_id: None,
                    source_expected: None,
                    on_person_ground: false,
                },
            )
            .await
        })
        .await
    };
    let c_true = add("Signups").await;
    let c_false = add("Renewals").await;
    let c_unclear = add("Referrals").await;

    let early_pub = insert_source(
        &db,
        "alpha",
        Some(day(2027, 1, 14)),
        None,
        "2027-01-20T09:00:00Z",
    )
    .await;
    let early_period = insert_source(
        &db,
        "alpha",
        Some(day(2027, 1, 20)),
        Some(day(2027, 1, 14)),
        "2027-01-20T09:00:00Z",
    )
    .await;
    let beta_src = insert_source(
        &db,
        "beta",
        Some(day(2027, 1, 16)),
        None,
        "2027-01-16T09:00:00Z",
    )
    .await;
    let on_due = insert_source(
        &db,
        "alpha",
        Some(day(2027, 1, 15)),
        None,
        "2027-01-15T12:00:00Z",
    )
    .await;
    let after_due = insert_source(
        &db,
        "alpha",
        Some(day(2027, 1, 18)),
        None,
        "2027-01-18T12:00:00Z",
    )
    .await;

    for bad in [early_pub, early_period] {
        let got = scoped(&s, "alpha", async |tx| {
            dated_check_review(tx, c_true, CheckOutcome::CameTrue, bad, Some("too early")).await
        })
        .await;
        assert_eq!(
            got,
            ReviewResult::EvidenceTooEarly {
                evidence_date: day(2027, 1, 14),
                due_date: due,
            }
        );
    }
    assert_eq!(
        scoped(&s, "alpha", async |tx| {
            dated_check_review(tx, c_true, CheckOutcome::CameTrue, beta_src, None).await
        })
        .await,
        ReviewResult::SourceUnavailable
    );
    assert_eq!(
        scoped(&s, "alpha", async |tx| {
            dated_check_review(tx, c_true, CheckOutcome::CameTrue, 999_999, None).await
        })
        .await,
        ReviewResult::SourceUnavailable
    );

    assert_eq!(
        scoped(&s, "alpha", async |tx| {
            dated_check_review(tx, c_true, CheckOutcome::CameTrue, on_due, Some("met")).await
        })
        .await,
        ReviewResult::Recorded {
            evidence_date: day(2027, 1, 15)
        }
    );
    assert_eq!(
        scoped(&s, "alpha", async |tx| {
            dated_check_review(tx, c_true, CheckOutcome::DidNot, after_due, Some("second")).await
        })
        .await,
        ReviewResult::AlreadyReviewed
    );
    assert_eq!(
        scoped(&s, "alpha", async |tx| {
            dated_check_review(tx, c_false, CheckOutcome::DidNot, after_due, None).await
        })
        .await,
        ReviewResult::Recorded {
            evidence_date: day(2027, 1, 18)
        }
    );
    assert_eq!(
        scoped(&s, "alpha", async |tx| {
            dated_check_review(tx, c_unclear, CheckOutcome::Unclear, after_due, None).await
        })
        .await,
        ReviewResult::Recorded {
            evidence_date: day(2027, 1, 18)
        }
    );

    let rows = scoped(&s, "alpha", async |tx| {
        dated_checks_for_goal(tx, goal).await
    })
    .await;
    let by_id = |id: Uuid| rows.iter().find(|r| r.check_id == id).unwrap();
    assert_eq!(by_id(c_true).outcome, Some(CheckOutcome::CameTrue));
    assert_eq!(by_id(c_true).evidence_source_id, Some(on_due));
    assert_eq!(by_id(c_true).review_note.as_deref(), Some("met"));
    assert_eq!(by_id(c_false).outcome, Some(CheckOutcome::DidNot));
    assert_eq!(by_id(c_unclear).outcome, Some(CheckOutcome::Unclear));
}

#[tokio::test]
async fn due_check_on_person_ground_opens_one_judgement_without_recommend_or_default() {
    let (db, s) = store("dated_check_ground").await;
    let m = Magpie::start(Vec::new());
    let core = owner_core(&db, &m, "dated-check-ground", false);
    let (goal, _, _) = open_goal(&s, "alpha", "Check pricing", "Watch spend.", &[]).await;
    let due = day(2027, 1, 15);

    let ground = scoped(&s, "alpha", async |tx| {
        dated_check_add(
            tx,
            NewDatedCheck {
                goal,
                decision: None,
                what: "Monthly spend",
                direction: CheckDirection::Above,
                threshold: "500",
                unit: "dollars",
                due_date: due,
                origin: CheckOrigin::Person,
                source_message_id: None,
                source_expected: None,
                on_person_ground: true,
            },
        )
        .await
    })
    .await;
    let plain = scoped(&s, "alpha", async |tx| {
        dated_check_add(
            tx,
            NewDatedCheck {
                goal,
                decision: None,
                what: "Draft count",
                direction: CheckDirection::AtLeast,
                threshold: "3",
                unit: "drafts",
                due_date: due,
                origin: CheckOrigin::Agent,
                source_message_id: None,
                source_expected: None,
                on_person_ground: false,
            },
        )
        .await
    })
    .await;

    let turns = dated_checks_due(&s, due).await;
    assert_eq!(
        turns.len(),
        2,
        "{:?}",
        turns.iter().map(|t| &t.content).collect::<Vec<_>>()
    );
    assert!(dated_checks_due(&s, due).await.is_empty());

    let checks = scoped(&s, "alpha", async |tx| {
        dated_checks_for_goal(tx, goal).await
    })
    .await;
    let ground_row = checks.iter().find(|c| c.check_id == ground).unwrap();
    let plain_row = checks.iter().find(|c| c.check_id == plain).unwrap();
    assert!(plain_row.question_todo_id.is_none());
    let todo_id = ground_row
        .question_todo_id
        .expect("person-ground check opens one question");

    assert_eq!(
        q1::<i64>(
            &s,
            "SELECT count(*) FROM goals.todos WHERE goal_id = $1",
            &[&goal.0]
        )
        .await,
        1
    );
    let todo = item(&core, todo_id.0).await;
    assert_eq!(todo["on_person"], true, "{todo}");
    assert_eq!(todo["todo"]["judgement"], true, "{todo}");
    assert_eq!(todo["todo"]["options"], json!([]), "{todo}");
    assert!(todo["todo"].get("recommend").is_none(), "{todo}");
    assert_eq!(todo["todo"]["went_ahead"], false, "{todo}");
    let auto_at: Option<std::time::SystemTime> = q1(
        &s,
        "SELECT auto_at FROM goals.todos WHERE todo_id = $1",
        &[&todo_id.0],
    )
    .await;
    assert!(auto_at.is_none());

    let far_future = DateTime::parse_from_rfc3339("2030-01-01T00:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    assert!(goals::go_ahead(&s, far_future).await.is_empty());
    assert_eq!(todo_state(&s, todo_id.0).await, "open");
}

#[tokio::test]
async fn plan_decided_creates_person_ground_check_and_check_review_tool_enforces_rules() {
    let (db, s, _m, core, id) =
        opened_with("goal_check_tools", EXPECTED, vec![text("Initial.")], 1).await;
    let conv: Uuid = q1(
        &s,
        "SELECT conversation_id FROM goals.goals WHERE goal_id = $1",
        &[&id],
    )
    .await;
    wait_settled(&s, conv).await;
    let owner_msg: i64 = scoped(&s, "alpha", async |tx| {
        Ok::<_, lina_core::store::StoreError>(
            tx.query_one(
                "SELECT message_id FROM talk.messages WHERE role = 'user' ORDER BY message_id LIMIT 1",
                &[],
            )
            .await?
            .get(0),
        )
    })
    .await;
    drop(core);

    let m_plan = Magpie::start(vec![
        plan(json!({
            "decided": [
                {
                    "said": "Keep monthly spend below 500 dollars by 2027-01-15",
                    "tier": 3,
                    "by": "person",
                    "message": owner_msg,
                    "check": {
                        "what": "Monthly spend",
                        "direction": "below",
                        "threshold": "500",
                        "unit": "dollars",
                        "due_date": "2027-01-15"
                    }
                },
                {
                    "said": "Signups at least 200 users by 2027-01-15",
                    "tier": 2,
                    "by": "agent"
                }
            ]
        })),
        text("Decisions and checks recorded."),
    ]);
    let core_plan = owner_core(&db, &m_plan, "goal-check-plan", true);
    let plan_todo = open_todo(&s, "alpha", new_todo(Some(GoalId(id)), "Record decisions")).await;
    answer_item(&core_plan, plan_todo.0, "go").await;
    wait_asked(&m_plan, "goal", 2).await;
    let plan_res = tool_results(&asked(&m_plan, "goal")[1]);
    assert!(plan_res[0].get("error").is_none(), "{plan_res:?}");

    let checks = scoped(&s, "alpha", async |tx| {
        dated_checks_for_goal(tx, GoalId(id)).await
    })
    .await;
    assert_eq!(checks.len(), 2, "{checks:?}");
    let ground = checks
        .iter()
        .find(|c| c.on_person_ground)
        .expect("tier 3 decision sets on_person_ground");
    let plain = checks
        .iter()
        .find(|c| !c.on_person_ground)
        .expect("tier 2 decision stays off person ground");
    assert_eq!(ground.origin, CheckOrigin::Person);
    assert!(ground.decision_id.is_some());
    assert_eq!(ground.source_message_id, Some(owner_msg));
    assert_eq!(plain.origin, CheckOrigin::Agent);
    assert!(plain.decision_id.is_some());

    wait_settled(&s, conv).await;
    drop(core_plan);

    let due = day(2027, 1, 15);
    let turns = dated_checks_due(&s, due).await;
    assert_eq!(turns.len(), 2);
    assert!(
        turns.iter().all(|t| t.content.contains("check_review")),
        "{:?}",
        turns.iter().map(|t| &t.content).collect::<Vec<_>>()
    );
    let checks_after_due = scoped(&s, "alpha", async |tx| {
        dated_checks_for_goal(tx, GoalId(id)).await
    })
    .await;
    let ground_due = checks_after_due
        .iter()
        .find(|c| c.check_id == ground.check_id)
        .unwrap();
    let plain_due = checks_after_due
        .iter()
        .find(|c| c.check_id == plain.check_id)
        .unwrap();
    assert!(plain_due.question_todo_id.is_none());
    let todo_id = ground_due
        .question_todo_id
        .expect("due person-ground decision check opens one judgement");
    let reader = owner_core(&db, &_m, "goal-check-read", false);
    let todo = item(&reader, todo_id.0).await;
    assert_eq!(todo["on_person"], true, "{todo}");
    assert_eq!(todo["todo"]["judgement"], true, "{todo}");
    assert_eq!(todo["todo"]["options"], json!([]), "{todo}");
    assert!(todo["todo"].get("recommend").is_none(), "{todo}");
    drop(reader);

    // Exercise the real `check_review` tool on the wake queued by `dated_checks_due`.
    let early_src = insert_source(
        &db,
        "alpha",
        Some(day(2027, 1, 14)),
        None,
        "2027-01-20T09:00:00Z",
    )
    .await;
    let ok_src = insert_source(
        &db,
        "alpha",
        Some(day(2027, 1, 15)),
        None,
        "2027-01-15T12:00:00Z",
    )
    .await;
    let m2 = Magpie::start(vec![
        call_id(
            "chk_early",
            "check_review",
            json!({
                "check": plain.check_id.to_string(),
                "outcome": "came_true",
                "evidence_source": early_src,
                "note": "too early"
            }),
        ),
        call_id(
            "chk_ok",
            "check_review",
            json!({
                "check": plain.check_id.to_string(),
                "outcome": "came_true",
                "evidence_source": ok_src,
                "note": "met on due date"
            }),
        ),
        call_id(
            "chk_dup",
            "check_review",
            json!({
                "check": plain.check_id.to_string(),
                "outcome": "did_not",
                "evidence_source": ok_src
            }),
        ),
        text("Reviewed."),
        text("Noted."),
    ]);
    let _core2 = owner_core(&db, &m2, "goal-check-review", true);
    let review_todo = open_todo(
        &s,
        "alpha",
        new_todo(Some(GoalId(id)), "Trigger review wake"),
    )
    .await;
    answer_item(&_core2, review_todo.0, "ok").await;
    wait_asked(&m2, "goal", 4).await;

    let goal_reqs = asked(&m2, "goal");
    let early_res = tool_result(&goal_reqs[1], "chk_early");
    assert!(
        early_res["error"]
            .as_str()
            .is_some_and(|e| e.contains("before the check's due date")),
        "{early_res}"
    );
    let ok_res = tool_result(&goal_reqs[2], "chk_ok");
    assert_eq!(ok_res["outcome"], "came_true", "{ok_res}");
    assert_eq!(ok_res["evidence_date"], "2027-01-15", "{ok_res}");
    let dup_res = tool_result(&goal_reqs[3], "chk_dup");
    assert!(
        dup_res["error"]
            .as_str()
            .is_some_and(|e| e.contains("already has a recorded outcome")),
        "{dup_res}"
    );
}
