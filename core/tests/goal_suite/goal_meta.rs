use crate::common::*;

const EARLIER: &str = "Find chair vendors";
const LATER: &str = "Five chair vendors";
const PURPOSE: &str = "의자를 살 곳을 고른다";
const DIRECTION: &str = "의자를 산다.";
const ASKED: &str = "Why the person wants the goal, in their terms, apart from the direction";
const SENTENCE: &str = "Purpose is why the person wants it, in their terms, kept apart from the direction you write for its session.";
const FINISH: &str = "Finish report: the shed is painted blue";
const LINE: &str = "The shed is blue now.";
const TOLD: &str = "Your shed is done.";

async fn open(name: &str) -> (Database, Store, Core, Magpie, GoalId) {
    let (db, s) = store(name).await;
    let (goal, _, _) = open_goal(&s, "alpha", EARLIER, "Five office chair vendors.", &[]).await;
    let m = Magpie::start(Vec::new());
    let core = owner_core(&db, &m, &format!("goal-title-{name}"), false);
    (db, s, core, m, goal)
}

async fn kept(s: &Store, goal: GoalId) -> (String, Vec<String>, i64) {
    let t_sql = "SELECT title FROM goals.goals WHERE goal_id = $1";
    let h_sql = "SELECT title FROM goals.goal_titles WHERE goal_id = $1 ORDER BY n";
    let e_sql =
        "SELECT count(*) FROM public.events WHERE source = 'goals' AND kind = 'goal' AND id = $1";
    (
        q1(s, t_sql, &[&goal.0]).await,
        col1(s, h_sql, &[&goal.0]).await,
        q1(s, e_sql, &[&goal.0.to_string()]).await,
    )
}

#[tokio::test]
async fn the_person_renames_a_goal_and_the_earlier_title_stays() {
    let (_db, s, core, _m, goal) = open("goal_title_rename").await;
    let before = kept(&s, goal).await;
    let body = json!({"title": format!("  {LATER}  ")});
    let path = format!("/goals/items/{}/title", goal.0);
    let (status, resp) = post_json(&core, &path, Some(&body), true).await;
    assert_eq!(status, 200, "{resp}");
    assert_eq!(
        (&resp["kind"], &resp["id"], &resp["title"]),
        (&json!("goal"), &json!(goal.0.to_string()), &json!(LATER))
    );
    assert_eq!(
        kept(&s, goal).await,
        (LATER.into(), vec![EARLIER.into()], before.2 + 1)
    );
}

#[tokio::test]
async fn a_new_title_with_a_secret_is_stored_and_returned_masked() {
    let (_db, s, core, _m, goal) = open("goal_title_secret").await;
    let key = "sk-aB3dE5gH7jK9mN1pQaB3dE5gH7jK9m";
    let typed = format!("Pay the vendor with {key}");
    let masked = lina_core::permissions::redact::stored(&typed);
    assert!(masked.starts_with("Pay the vendor with ") && !masked.contains(key));
    let path = format!("/goals/items/{}/title", goal.0);
    let (status, resp) = post_json(&core, &path, Some(&json!({"title": typed})), true).await;
    assert_eq!(status, 200, "{resp}");
    assert_eq!(resp["title"], masked.as_str());
    let (title, history, _) = kept(&s, goal).await;
    assert_eq!((title, history), (masked, vec![EARLIER.into()]));
}

#[tokio::test]
async fn a_title_with_no_known_client_is_refused_and_nothing_is_written() {
    let (_db, s, core, _m, goal) = open("goal_title_client").await;
    let before = kept(&s, goal).await;
    let path = format!("{}/goals/items/{}/title", api(&core), goal.0);
    let bare = lina_core::http_client::builder()
        .no_proxy()
        .build()
        .unwrap();
    for client in [None, Some("toaster")] {
        let mut q = bare
            .post(&path)
            .header("x-lina-token", TOKEN)
            .header("x-forwarded-for", OWNER_ADDRESS)
            .json(&json!({"title": LATER}));
        if let Some(client) = client {
            q = q.header("x-lina-client", client);
        }
        let r = q.send().await.unwrap();
        assert_eq!(r.status().as_u16(), 400, "{client:?}");
        let body: Value = r.json().await.unwrap();
        assert_eq!(body["error"]["code"], "unknown_client", "{client:?} {body}");
    }
    assert_eq!(kept(&s, goal).await, before);
}

#[tokio::test]
async fn an_empty_title_is_refused_and_nothing_is_written() {
    let (_db, s, core, _m, goal) = open("goal_title_empty").await;
    let before = kept(&s, goal).await;
    let path = format!("/goals/items/{}/title", goal.0);
    for body in [json!({"title": ""}), json!({"title": "   "}), json!({})] {
        post_err(&core, &path, body, 400, "empty_title").await;
    }
    assert_eq!(kept(&s, goal).await, before);
}

#[tokio::test]
async fn an_unknown_goal_is_refused_and_nothing_is_written() {
    let (_db, s, core, _m, goal) = open("goal_title_unknown").await;
    let before = kept(&s, goal).await;
    let nt = NewTodo {
        why: "",
        opened_by: OpenedBy::Person,
        ..new_todo(None, "Buy stamps")
    };
    let todo = open_todo(&s, "alpha", nt).await;
    let title = json!({"title": "A title"});
    let missing = "00000000-0000-4000-8000-000000000000";
    for p in [
        format!("/goals/items/{missing}/title"),
        format!("/goals/items/{}/title", todo.0),
        "/goals/items/not-a-uuid/title".into(),
    ] {
        post_err(&core, &p, title.clone(), 404, "unknown_item").await;
    }
    assert_eq!(kept(&s, goal).await, before);
    let wsql = "SELECT what FROM goals.todos WHERE todo_id = $1";
    assert_eq!(q1::<String>(&s, wsql, &[&todo.0]).await, "Buy stamps");
}

#[tokio::test]
async fn a_new_title_renames_the_goal_and_keeps_the_earlier_one() {
    const REPLY: &str = "Five vendors are the goal.";
    let (db, s) = store("goal_rename").await;
    let open = gopen(
        EARLIER,
        "Vendors to choose from",
        "Five office chair vendors.",
    );
    let replies = vec![
        ("app", open),
        ("app", text("The goal is open.")),
        ("goal", call("goal_set", json!({"title": LATER}))),
        ("goal", text(REPLY)),
    ];
    let m = keyed(replies);
    let core = driver(&db, &m);
    talk(&core, "Find me five office chair vendors.").await;

    let goal: Uuid = q1(
        &s,
        "SELECT goal_id FROM goals.goals WHERE agent = 'alpha'",
        &[],
    )
    .await;
    until("the goal was not renamed", async || {
        item(&core, goal).await["title"] == LATER
            && item_talk(&core, goal)
                .await
                .iter()
                .any(|m| content(m) == REPLY)
    })
    .await;

    assert_eq!(item(&core, goal).await["title"], LATER);
    assert_eq!(
        q1::<String>(
            &s,
            "SELECT title FROM goals.goals WHERE goal_id = $1",
            &[&goal]
        )
        .await,
        LATER
    );
    assert_eq!(
        col1::<String>(
            &s,
            "SELECT title FROM goals.goal_titles WHERE goal_id = $1 ORDER BY n",
            &[&goal]
        )
        .await,
        [EARLIER]
    );
    let talked = item_talk(&core, goal).await;
    assert!(talked.iter().any(|m| content(m) == REPLY), "{talked:?}");
    assert!(
        talked.iter().all(|m| !content(m).contains("[LINA goal]")),
        "{talked:?}"
    );
}

#[tokio::test]
async fn a_goal_keeps_why_the_person_wants_it_apart_from_its_direction() {
    let replies = vec![
        ("app", gopen("Buy chairs", PURPOSE, DIRECTION)),
        ("app", text("The goal is open.")),
        ("goal", text("Nothing to plan yet.")),
    ];
    let (_db, s, m, core) = boot_talk("goal_purpose_kept", replies, "Buy a chair.", "app", 2).await;
    wait_asked(&m, "goal", 1).await;

    let offered = tool(&asked(&m, "app")[0], "goal_open");
    let req = offered["parameters"]["required"].as_array().unwrap();
    assert!(req.iter().any(|n| n == "purpose"));
    assert_eq!(
        offered["parameters"]["properties"]["purpose"]["description"],
        ASKED
    );
    assert!(offered["description"].as_str().unwrap().contains(SENTENCE));

    let id: Uuid = q1(
        &s,
        "SELECT goal_id FROM goals.goals WHERE title = 'Buy chairs'",
        &[],
    )
    .await;
    let it = item(&core, id).await;
    assert_eq!(
        (&it["goal"]["purpose"], &it["goal"]["direction"]),
        (&json!(PURPOSE), &json!(DIRECTION))
    );
}

#[tokio::test]
async fn goal_open_names_the_done_goal_it_follows_and_refuses_one_that_is_not_done() {
    let (db, s) = store("goal_open_follows").await;
    let (old, _, _) = open_goal(&s, "alpha", EARLIER, DIRECTION, &[]).await;
    let (running, _, _) = open_goal(&s, "alpha", "Sort the photos", DIRECTION, &[]).await;
    assert!(
        shared(&s, async |tx| goals::goal_done(tx, old, None, &[], &[])
            .await)
        .await
    );
    let follows = |goal: GoalId, title: &str| json!({"title": title, "purpose": PURPOSE, "direction": DIRECTION, "expected": DIRECTION, "how": "proceed", "follows": goal.0});
    let m = keyed(vec![
        ("app", call_id("open", "goal_open", follows(running, LATER))),
        ("app", call_id("done", "goal_open", follows(old, LATER))),
        ("app", text("The goal is open.")),
    ]);
    // With the goal driver on, the end of `old` opens a turn of its own in this conversation, which takes the replies
    // above and the person's message.
    let core = Core::start(&db, &m);
    talk(&core, "Buy chairs again.").await;
    wait_asked(&m, "app", 3).await;

    let app = asked(&m, "app");
    let refused = tool_result(&app[1], "open");
    assert!(
        refused["error"]
            .as_str()
            .unwrap()
            .contains("is not a done goal"),
        "{refused}"
    );
    let opened = tool_result(&app[2], "done");
    let new: Uuid = opened["goal"].as_str().unwrap().parse().unwrap();
    assert_eq!(item(&core, new).await["goal"]["follows"], json!(old.0));
    assert_eq!(
        item(&core, old.0).await["goal"]["followed_by"],
        json!([new])
    );
    let count = "SELECT count(*) FROM goals.goals";
    assert_eq!(q1::<i64>(&s, count, &[]).await, 3);
}

#[tokio::test]
async fn goal_open_refuses_a_goal_with_no_purpose() {
    let omit = json!({"title": "Buy chairs", "direction": DIRECTION, "expected": DIRECTION, "how": "proceed"});
    let blank = json!({"title": "Buy chairs", "purpose": "   ", "direction": DIRECTION, "expected": DIRECTION, "how": "proceed"});
    let replies = vec![
        ("app", call_id("call_omit", "goal_open", omit)),
        ("app", call_id("call_blank", "goal_open", blank)),
        ("app", text("Nothing was opened.")),
    ];
    let (_db, s, m, core) =
        boot_talk("goal_purpose_refused", replies, "Buy a chair.", "app", 3).await;

    let app = asked(&m, "app");
    let omitted = tool_result_text(&app[1], "call_omit");
    let head = "Validation failed for tool \"goal_open\":\n  - purpose: is required\n";
    assert!(omitted.starts_with(head), "{omitted}");
    let blanks = tool_result(&app[2], "call_blank");
    assert_eq!(
        blanks["error"], "goal_open needs a purpose: why the person wants it",
        "{blanks}"
    );
    drop(core);
    assert_eq!(
        q1::<i64>(&s, "SELECT count(*) FROM goals.goals", &[]).await,
        0
    );
}

#[tokio::test]
async fn goal_open_flags_a_catch_all_title_and_opens_nothing() {
    let bucket = json!({"title": "Misc tasks", "purpose": PURPOSE, "direction": DIRECTION, "expected": DIRECTION, "how": "organize"});
    let replies = vec![
        ("app", call_id("call_bucket", "goal_open", bucket)),
        ("app", text("Nothing was opened.")),
    ];
    let (_db, s, m, core) =
        boot_talk("goal_catch_all_flagged", replies, "Buy a chair.", "app", 2).await;

    let app = asked(&m, "app");
    let flagged = tool_result(&app[1], "call_bucket");
    assert_eq!(
        flagged["error"],
        "'Misc tasks' names a bucket for work, not one piece of work: open a goal for each item, titled by what it does",
        "{flagged}"
    );
    drop(core);
    assert_eq!(
        q1::<i64>(&s, "SELECT count(*) FROM goals.goals", &[]).await,
        0
    );
}

#[tokio::test]
async fn a_goal_its_session_ends_is_told_once_in_the_keepers_conversation() {
    let (db, s) = store("goal_end_told").await;
    reviewed_goal(&s, "Paint the shed").await;
    let m = keyed(vec![
        (
            "goal",
            call("goal_set", json!({"state": "done", "line": LINE})),
        ),
        ("goal", text(FINISH)),
        ("app", text(TOLD)),
    ]);
    let core = driver(&db, &m);
    wait_app_complete(&s).await;

    let requests = asked(&m, "app");
    assert_eq!(requests.len(), 1);
    let body = requests[0].body["messages"].to_string();
    assert_contains_all(&body, &[FINISH, &format!("Line: {LINE}")]);
    let hist = history(&core, "/agents/alpha/talk").await;
    let shown: Vec<String> = hist.iter().map(content).collect();
    assert_eq!(shown, [TOLD], "{hist:?}");
    let told = "SELECT agent || ' ' || kind FROM public.outgoing";
    assert_eq!(q1::<String>(&s, told, &[]).await, "alpha goal_end");

    drop(core);
    let core = driver(&db, &m);
    passes().await;
    assert_eq!(app_turns(&s).await, ["complete"]);
    drop(core);
}

#[tokio::test]
async fn a_goal_the_person_marks_done_is_not_told() {
    let (db, s) = store("goal_end_person").await;
    let (goal, _, _) = open_goal(&s, "alpha", "Paint the shed", "do it well", &[]).await;
    let m = keyed(vec![("goal", text("Waiting."))]);
    let core = owner_core(&db, &m, "goal-end-owner", true);
    wait_asked(&m, "goal", 1).await;
    let (status, _) = post_json(&core, &format!("/goals/items/{}/done", goal.0), None, true).await;
    assert_eq!(status, 200);
    passes().await;
    assert!(app_turns(&s).await.is_empty() && asked(&m, "app").is_empty());
}

#[tokio::test]
async fn goal_open_and_goal_set_refuse_unspoken_internal_refs_until_rewritten() {
    let bad_open = json!({
        "title": "Fix run 2 in /Users/jun/work/repo/draft.md on feat/1768-refs",
        "purpose": PURPOSE,
        "direction": DIRECTION,
        "expected": DIRECTION,
        "how": "work-on",
    });
    let good_open = json!({
        "title": EARLIER,
        "purpose": PURPOSE,
        "direction": DIRECTION,
        "expected": DIRECTION,
        "how": "work-on",
    });
    let bad_rename = json!({
        "title": "Check task 3 for 550e8400-e29b-41d4-a716-446655440000",
        "state": "stopped",
        "why": "waiting",
    });
    let good_rename = json!({"title": LATER});
    let replies = vec![
        ("app", call_id("open_bad", "goal_open", bad_open)),
        ("app", call_id("open_good", "goal_open", good_open)),
        ("app", text("Opened after rewrite.")),
        ("goal", call_id("rename_bad", "goal_set", bad_rename)),
        ("goal", call_id("rename_good", "goal_set", good_rename)),
        ("goal", text("Renamed after rewrite.")),
    ];
    let (_db, s, m, core) = boot_talk(
        "goal_internal_refs_rewrite",
        replies,
        "Find me office chair vendors.",
        "goal",
        3,
    )
    .await;

    wait_asked(&m, "app", 3).await;
    let app = asked(&m, "app");
    let open_err = tool_result(&app[1], "open_bad");
    assert_contains_all(
        open_err["error"].as_str().unwrap(),
        &["run 2", "/Users/jun/work/repo/draft.md", "feat/1768-refs"],
    );
    let open_ok = tool_result(&app[2], "open_good");
    assert!(open_ok["error"].is_null(), "{open_ok}");
    let goal_id: Uuid = q1(
        &s,
        "SELECT goal_id FROM goals.goals WHERE agent = 'alpha'",
        &[],
    )
    .await;
    let goals_count: i64 = q1(&s, "SELECT count(*) FROM goals.goals", &[]).await;
    assert_eq!(goals_count, 1);

    let goal_reqs = asked(&m, "goal");
    let rename_err = tool_result(&goal_reqs[1], "rename_bad");
    assert_contains_all(
        rename_err["error"].as_str().unwrap(),
        &["task 3", "550e8400-e29b-41d4-a716-446655440000"],
    );
    let rename_ok = tool_result(&goal_reqs[2], "rename_good");
    assert!(rename_ok["error"].is_null(), "{rename_ok}");
    let (state, title): (String, String) = row2(
        &s,
        "SELECT state, title FROM goals.goals WHERE goal_id = $1",
        &[&goal_id],
    )
    .await;
    assert_eq!((state.as_str(), title.as_str()), ("open", LATER));
    assert_eq!(
        col1::<String>(
            &s,
            "SELECT title FROM goals.goal_titles WHERE goal_id = $1 ORDER BY n",
            &[&goal_id]
        )
        .await,
        vec![EARLIER.to_owned()]
    );
    drop(core);
}

#[tokio::test]
async fn todo_open_refuses_unspoken_internal_refs_in_what_or_why_until_rewritten() {
    let bad = json!({
        "what": "Review task 3 output",
        "why": "Run 2 wrote /tmp/work/out.txt for 550e8400-e29b-41d4-a716-446655440000",
    });
    let good = json!({
        "what": "Review the vendor quote draft",
        "why": "The order waits on your approval.",
    });
    let replies = vec![
        ("app", call_id("todo_bad", "todo_open", bad)),
        ("app", call_id("todo_good", "todo_open", good)),
        ("app", text("Added after rewrite.")),
    ];
    let (_db, s, m, core) = boot_talk(
        "todo_internal_refs_rewrite",
        replies,
        "Check the vendor quote draft.",
        "app",
        3,
    )
    .await;

    let app = asked(&m, "app");
    let refused = tool_result(&app[1], "todo_bad");
    assert_contains_all(
        refused["error"].as_str().unwrap(),
        &[
            "what",
            "task 3",
            "why",
            "Run 2",
            "/tmp/work/out.txt",
            "550e8400-e29b-41d4-a716-446655440000",
        ],
    );
    assert!(tool_result(&app[2], "todo_good")["error"].is_null());
    let rows: Vec<(String, String)> = rows2(&s, "SELECT what, why FROM goals.todos", &[]).await;
    assert_eq!(
        rows,
        vec![(
            "Review the vendor quote draft".to_owned(),
            "The order waits on your approval.".to_owned(),
        )]
    );
    drop(core);
}

#[tokio::test]
async fn person_words_edits_and_business_identifiers_pass_internal_ref_check() {
    let person_path = "/srv/app/config.toml";
    let person_id = "550e8400-e29b-41d4-a716-446655440000";
    let person_msg = format!(
        "Fix {person_path} for task 4 and {person_id}, issue #1768, SKU-2026-0412, ISRC US-RC1-76-07839, UPC 036000291452, shipped to 123 Main St, Austin, TX 78701, see https://github.com/lina-system/lina/issues/1768"
    );
    let echo_goal = json!({
        "title": format!("Fix {person_path} for task 4 (#1768)"),
        "purpose": PURPOSE,
        "direction": DIRECTION,
        "expected": DIRECTION,
        "how": "work-on",
    });
    let codes_todo = json!({
        "what": "Verify SKU-2026-0412, ISRC US-RC1-76-07839, UPC 036000291452",
        "why": "Issue #1768 at https://github.com/lina-system/lina/issues/1768 ships to 123 Main St, Austin, TX 78701 (billing@example.com)",
    });
    let own_todo = json!({
        "what": "Check run 99 in /Users/jun/private/notes.md",
        "own": true,
    });
    let replies = vec![
        ("app", call_id("echo_goal", "goal_open", echo_goal)),
        ("app", call_id("codes_todo", "todo_open", codes_todo)),
        ("app", call_id("own_todo", "todo_open", own_todo)),
        ("app", text("All saved.")),
        ("goal", text("Waiting.")),
    ];
    let (db, s) = store("internal_refs_person_and_codes").await;
    let m = keyed(replies);
    let core = owner_core(&db, &m, "internal-refs-owner", true);
    talk(&core, &person_msg).await;
    wait_asked(&m, "app", 4).await;
    let app = asked(&m, "app");
    for (req_idx, call) in [(1, "echo_goal"), (2, "codes_todo"), (3, "own_todo")] {
        let res = tool_result(&app[req_idx], call);
        assert!(res["error"].is_null(), "{call}: {res}");
    }
    let goal_id: Uuid = q1(
        &s,
        "SELECT goal_id FROM goals.goals WHERE agent = 'alpha'",
        &[],
    )
    .await;

    let person_title = "Rename with run 77, task 8, /Users/jun/work/repo, feat/99-test";
    let (status, renamed) = post_json(
        &core,
        &format!("/goals/items/{goal_id}/title"),
        Some(&json!({"title": person_title})),
        true,
    )
    .await;
    assert_eq!(status, 200, "{renamed}");
    assert_eq!(renamed["title"], person_title);

    let (status, added) = post_json(
        &core,
        "/goals/items",
        Some(&json!({
            "agent": "alpha",
            "text": "Check 550e8400-e29b-41d4-a716-446655440000 in /tmp/work/raw.txt"
        })),
        true,
    )
    .await;
    assert_eq!(status, 201, "{added}");
    assert_eq!(
        added["title"],
        "Check 550e8400-e29b-41d4-a716-446655440000 in /tmp/work/raw.txt"
    );
}

#[tokio::test]
async fn approval_target_is_shown_unchanged_by_internal_ref_check() {
    let (db, s) = store("internal_refs_approval_target").await;
    let (goal, conv, _task) = one_task(&s).await;
    let (_node, token) = invite_join(&s, "build-box").await;
    let target = "/var/tmp/work/output.txt";
    let blocked = format!(
        "result: blocked\nstands: The outside write was refused.\nnext: Ask for approval.\n\nProposal: write {target} on build-box."
    );
    let ask = json!({
        "task": 1,
        "what": format!("Write {target} for task 1"),
        "why": format!("Task 1 needs to write {target} after run 2"),
        "write": {"node": "build-box", "target": target},
    });
    let m = keyed(vec![
        ("goal", call_id("ask_write", "todo_open", ask)),
        ("goal", text("Waiting for approval.")),
    ]);
    let core = owner_core(&db, &m, "internal-refs-approval", true);
    Runner::new(&core, &token).take_exit(&blocked).await;
    wait_asked(&m, "goal", 2).await;
    wait_settled(&s, conv).await;

    let goal_reqs = asked(&m, "goal");
    let res = tool_result(&goal_reqs[1], "ask_write");
    assert!(res["error"].is_null(), "{res}");
    let expected = format!("Write {target} on build-box in the next run of task 1");
    let (what, approval): (String, Value) = row2(
        &s,
        "SELECT what, approval FROM goals.todos WHERE goal_id = $1",
        &[&goal.0],
    )
    .await;
    assert_eq!(what, expected);
    assert_eq!(approval["target"], expected);
    assert_eq!(
        approval["data"]["write"],
        json!({"node": "build-box", "target": target, "task": 1})
    );
}

#[tokio::test]
async fn plan_refuses_unspoken_internal_refs_in_tier_3_todo_and_stores_nothing() {
    let (db, s) = store("plan_internal_refs_tier3").await;
    let (goal, conv, _) = open_goal(&s, "alpha", EARLIER, "Buy chairs.", &[]).await;
    let bad = json!({
        "decided": [{
            "said": "Approve task 3 before shipping",
            "tier": 3,
            "why": "Depends on run 2 in /Users/jun/work/acme",
        }],
        "add": [{
            "title": "Order chairs",
            "purpose": "Order chairs",
            "done_when": "Order confirmed",
            "proof": [{"kind": "file", "what": "receipt.md"}],
            "kind": "other",
            "brief": "Order chairs.",
        }],
    });
    let good = json!({
        "decided": [{
            "said": "Approve the chair order before shipping",
            "tier": 3,
            "why": "Spending money waits on your word.",
        }],
        "add": [{
            "title": "Order chairs",
            "purpose": "Order chairs",
            "done_when": "Order confirmed",
            "proof": [{"kind": "file", "what": "receipt.md"}],
            "kind": "other",
            "brief": "Order chairs.",
        }],
    });
    let m = keyed(vec![
        ("goal", call_id("plan_bad", "plan", bad)),
        ("goal", call_id("plan_good", "plan", good)),
        ("goal", text("Planned after rewrite.")),
    ]);
    let _core = driver(&db, &m);
    wait_asked(&m, "goal", 3).await;
    wait_settled(&s, conv).await;

    let reqs = asked(&m, "goal");
    let refused = tool_result(&reqs[1], "plan_bad");
    assert_contains_all(
        refused["error"].as_str().unwrap(),
        &["what", "task 3", "why", "run 2", "/Users/jun/work/acme"],
    );
    let ok = tool_result(&reqs[2], "plan_good");
    assert!(ok["error"].is_null(), "{ok}");
    assert_eq!(
        q1::<i64>(
            &s,
            "SELECT count(*) FROM goals.tasks WHERE goal_id = $1",
            &[&goal.0]
        )
        .await,
        1
    );
    assert_eq!(
        q1::<i64>(
            &s,
            "SELECT count(*) FROM goals.decisions WHERE goal_id = $1",
            &[&goal.0]
        )
        .await,
        1
    );
    assert_eq!(
        q1::<i64>(
            &s,
            "SELECT count(*) FROM goals.todos WHERE goal_id = $1",
            &[&goal.0]
        )
        .await,
        1
    );
}

#[tokio::test]
async fn attachment_contents_do_not_excuse_unspoken_internal_refs() {
    use base64::Engine as _;

    let (db, s) = store("internal_refs_attachment_not_excused").await;
    let attached_text = "Internal log: run 9 failed at /tmp/work/secret.txt";
    let bad_todo = json!({
        "what": "Check run 9 output",
        "why": "See /tmp/work/secret.txt",
    });
    let m = keyed(vec![
        ("app", call_id("todo_bad", "todo_open", bad_todo)),
        ("app", text("Rewriting without internal refs.")),
    ]);
    let core = owner_core(&db, &m, "internal-refs-attach", false);
    let parts = json!([
        {"type": "text", "text": "Please check this attached note."},
        {
            "type": "file",
            "name": "note.txt",
            "media_type": "text/plain",
            "data": base64::engine::general_purpose::STANDARD.encode(attached_text),
        }
    ]);
    talk_parts(&core, "alpha", parts).await;
    wait_asked(&m, "app", 2).await;

    let app = asked(&m, "app");
    let refused = tool_result(&app[1], "todo_bad");
    assert_contains_all(
        refused["error"].as_str().unwrap(),
        &["run 9", "/tmp/work/secret.txt"],
    );
    assert_eq!(
        q1::<i64>(&s, "SELECT count(*) FROM goals.todos", &[]).await,
        0
    );
}

#[tokio::test]
async fn a_cards_question_does_not_excuse_unspoken_internal_refs() {
    let ask = json!({"question": "Shall I check run 9?", "choices": ["Yes", "No"], "recommend": "Yes", "reason": "It failed."});
    let bad = json!({"what": "Check run 9 output", "why": "It failed."});
    let (_db, s, m, core) = boot_talk(
        "internal_refs_card_question",
        vec![
            ("app", call_id("ask", "clarify", ask)),
            ("app", text("I asked.")),
            ("app", call_id("todo_bad", "todo_open", bad)),
            ("app", text("Rewriting without internal refs.")),
        ],
        "Look into the failure.",
        "app",
        2,
    )
    .await;
    let card: Uuid = q1(&s, "SELECT todo_id FROM goals.todos", &[]).await;
    answer_item(&core, card, "Yes").await;
    wait_asked(&m, "app", 4).await;
    let refused = tool_result(&asked(&m, "app")[3], "todo_bad");
    assert_contains_all(refused["error"].as_str().unwrap(), &["run 9"]);
}

#[tokio::test]
async fn goal_session_keeps_internal_ref_exemption_from_earlier_app_message() {
    let path = "/srv/app/config.toml";
    let (db, s) = store("internal_refs_app_to_goal").await;
    let open = json!({
        "title": format!("Fix {path}"),
        "purpose": PURPOSE,
        "direction": DIRECTION,
        "expected": DIRECTION,
        "how": "work-on",
    });
    let rename = json!({"title": format!("Update {path}")});
    let ask = json!({
        "what": format!("Confirm edits to {path}"),
        "why": format!("Waiting before editing {path}"),
    });
    let m = keyed(vec![
        ("app", text("Shall I open a goal?")),
        ("app", call_id("open_goal", "goal_open", open)),
        ("app", text("Opened.")),
        ("goal", call_id("rename_goal", "goal_set", rename)),
        ("goal", call_id("ask_todo", "todo_open", ask)),
        ("goal", text("Asked.")),
    ]);
    let core = owner_core(&db, &m, "internal-refs-carry", true);
    talk(&core, &format!("We need to fix {path} soon.")).await;
    talk(&core, "yes, proceed").await;
    wait_asked(&m, "goal", 3).await;
    let (goal_id, conv): (Uuid, Uuid) = row2(
        &s,
        "SELECT goal_id, conversation_id FROM goals.goals WHERE agent = 'alpha'",
        &[],
    )
    .await;
    wait_settled(&s, conv).await;

    let goal_reqs = asked(&m, "goal");
    assert!(tool_result(&goal_reqs[1], "rename_goal")["error"].is_null());
    assert!(tool_result(&goal_reqs[2], "ask_todo")["error"].is_null());
    let title: String = q1(
        &s,
        "SELECT title FROM goals.goals WHERE goal_id = $1",
        &[&goal_id],
    )
    .await;
    assert_eq!(title, format!("Update {path}"));
    assert_eq!(
        q1::<i64>(
            &s,
            "SELECT count(*) FROM goals.todos WHERE goal_id = $1",
            &[&goal_id]
        )
        .await,
        1
    );
}
