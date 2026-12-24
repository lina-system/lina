use std::time::Duration;

use crate::common::*;
use lina_core::nodes::{FailingTool, Failure, FailureKind, roster};

const NO_MACHINE: &str = "   run 1: queued; no machine can take it";
const QUEUED: &str = "   run 1: queued";
const REFUSED: &str = "no joined machine offers the tool lina-engine as proven; the proven tools: transcribe. Name one of them, or leave tool out";

fn local_session(req: &Request) -> &'static str {
    if req.body["tools"].as_array().is_none_or(Vec::is_empty) {
        "sentence"
    } else {
        session(req)
    }
}
fn asked_goal(m: &Magpie) -> Vec<Request> {
    m.requests()
        .into_iter()
        .filter(|r| local_session(r) == "goal")
        .collect()
}
fn run_lines(d: &str) -> Vec<&str> {
    d.lines().filter(|l| l.starts_with("   run ")).collect()
}
fn digest_of(m: &Magpie, n: usize) -> String {
    content(&messages(&asked_goal(m)[n])[0])
}
fn add_as(title: &str, tool: Option<&str>) -> Value {
    let mut task = json!({"title": title, "purpose": "Find the vendors", "done_when": "RESULT.md names vendors.md", "proof": [{"kind": "file", "what": "the file the result names"}], "kind": "other", "brief": "Collect five vendors."});
    if let Some(tool) = tool {
        task["tool"] = json!(tool);
    }
    task
}
fn add(tool: &str) -> Value {
    add_as("Collect vendors", Some(tool))
}

#[tokio::test]
async fn a_new_run_has_no_machine_while_only_a_node_of_the_previous_release_fits() {
    let (db, s) = store("goal_behind").await;
    let tasks = [
        new_task("Collect vendors", other()),
        new_task("Collect prices", other()),
    ];
    let (goal, _, tasks) = open_goal(&s, "alpha", "Find chair vendors", "do it well", &tasks).await;
    let replies = vec![
        ("app", goal_tell(goal)),
        ("app", text("I passed that on.")),
        ("goal", text("One waits for an upgrade.")),
    ];
    let m = Magpie::keyed(local_session, replies);
    let core = driver(&db, &m);
    let wait = ["queued: Collect vendors", "queued: Collect prices"];
    reads(&s, goal, Reading::Waiting, &wait).await;

    let previous = crate::releases::previous();
    let started = "UPDATE goals.runs SET started_runtime = jsonb_build_object('node', $2::text) WHERE task_id = $1";
    assert_eq!(exec(&s, started, &[&tasks[1].0, &previous]).await, 1);
    let (_, token) = invite_join(&s, "older").await;
    let facts = json!({"os": "linux", "arch": "x86_64", "cpus": 8, "memory": 32000, "slots": 1, "steady": true, "fast_link": true});
    let poll =
        json!({"build": previous, "room": 0, "tools": ["claude"], "claims": [], "facts": facts});
    let answer = http()
        .post(format!("{}/node/poll", api(&core)))
        .bearer_auth(&token)
        .json(&poll)
        .send()
        .await
        .unwrap();
    assert_eq!(answer.status(), reqwest::StatusCode::OK);

    for (task, no_node) in [(tasks[0], true), (tasks[1], false)] {
        let read = item(&core, task.0).await;
        assert_eq!(read["task"]["runs"][0]["no_node"], json!(no_node), "{read}");
    }
    talk(&core, "Also name each vendor's city.").await;
    until("the goal session was not woken", async || {
        asked_goal(&m).len() == 1
    })
    .await;
    let digest = digest_of(&m, 0);
    assert_eq!(run_lines(&digest), [NO_MACHINE, QUEUED], "{digest}");
}

#[tokio::test]
async fn a_digest_says_each_queued_run_has_no_machine_until_one_can_take_it() {
    let (db, s) = store("goal_no_machine").await;
    let tasks = [
        new_task("Collect vendors", other()),
        new_task("Collect prices", other()),
    ];
    let (goal, conv, _) = open_goal(&s, "alpha", "Find chair vendors", "do it well", &tasks).await;
    let replies = vec![
        ("app", goal_tell(goal)),
        ("app", text("I passed that on.")),
        ("goal", text("Both wait.")),
        ("app", goal_tell(goal)),
        ("app", text("I passed that on too.")),
        ("goal", text("A machine can take them.")),
    ];
    let m = Magpie::keyed(local_session, replies);
    let core = driver(&db, &m);
    let wait = ["queued: Collect vendors", "queued: Collect prices"];
    reads(&s, goal, Reading::Waiting, &wait).await;

    talk(&core, "Also name each vendor's city.").await;
    until("the goal session was not woken", async || {
        asked_goal(&m).len() == 1
    })
    .await;
    let d0 = digest_of(&m, 0);
    assert_eq!(run_lines(&d0), [NO_MACHINE, NO_MACHINE], "{d0}");
    wait_settled(&s, conv).await;

    join_machine(&s, "box", &["claude"], &[]).await;
    talk(&core, "And each vendor's lead time.").await;
    until("the goal session was not woken again", async || {
        asked_goal(&m).len() == 2
    })
    .await;
    let d1 = digest_of(&m, 1);
    assert_eq!(run_lines(&d1), [QUEUED, QUEUED], "{d1}");
}

#[tokio::test]
async fn a_goal_digest_names_a_failing_tool_a_planned_task_needs() {
    let (db, s) = store("goal_failing_tool").await;
    let (goal, _, _) = one_task(&s).await;
    shared(&s, async |tx| {
        let machine =
            nodes::machine_invite(tx, "box", &alpha(), "box-code", Duration::from_secs(600))
                .await?
                .unwrap();
        let f = |tool: &str, kind: FailureKind, tail: &str| FailingTool {
            tool: tool.into(),
            failure: Failure {
                kind,
                exit_code: Some(1),
                tail: tail.into(),
            },
        };
        let list = [
            f("claude", FailureKind::NoToken, ""),
            f("codex", FailureKind::Version, ""),
        ];
        nodes::machine_tools(tx, machine, &list).await
    })
    .await;
    let replies = vec![
        ("app", goal_tell(goal)),
        ("app", text("Passed on.")),
        ("goal", text("The tool fails.")),
    ];
    let m = Magpie::keyed(local_session, replies);
    let core = driver(&db, &m);
    reads(&s, goal, Reading::Waiting, &["queued: Collect vendors"]).await;

    talk(&core, "Hello.").await;
    until("the goal session was not woken", async || {
        asked_goal(&m).len() == 1
    })
    .await;
    let d = digest_of(&m, 0);
    let has = d
        .lines()
        .any(|l| l.starts_with("- claude on box: no_token, exit 1, since ") && l.ends_with('Z'));
    assert!(has, "{d}");
    assert!(!d.contains("codex"), "{d}");
}

#[tokio::test]
async fn a_plan_and_a_re_route_name_only_a_tool_a_joined_machine_offers_as_proven() {
    let (db, s) = store("goal_proven_tool").await;
    let (machine, _) = join_machine(&s, "box", &["transcribe"], &[]).await;
    let failure = Failure {
        kind: FailureKind::NoToken,
        exit_code: Some(1),
        tail: "not signed in".into(),
    };
    let failing = [FailingTool {
        tool: "lina-engine".into(),
        failure,
    }];
    shared(&s, async |tx| {
        nodes::machine_tools(tx, machine, &failing).await
    })
    .await;
    let (goal, _, _) = open_goal(&s, "alpha", "Find chair vendors", "do it well", &[]).await;
    let drop_add = json!({"drop": [{"task": 1, "why": "transcribe's runs failed"}], "add": [add("lina-engine")]});
    let m = keyed(vec![
        ("goal", call("plan", json!({"add": [add("lina-engine")]}))),
        ("goal", call("plan", json!({"add": [add("transcribe")]}))),
        ("goal", call("plan", drop_add)),
        ("goal", text("Task 1 stays with transcribe.")),
    ]);
    let _core = driver(&db, &m);
    wait_asked(&m, "goal", 4).await;

    let exp = [
        json!({"error": REFUSED}),
        json!({"tasks": [{"n": 1, "title": "Collect vendors"}]}),
        json!({"error": REFUSED}),
    ];
    assert_eq!(tool_results(&asked(&m, "goal")[3]), exp);
    let tsql = "SELECT n, tool, state FROM goals.tasks WHERE goal_id = $1 ORDER BY n";
    let tasks: Vec<(i32, Option<String>, String)> = query(&s, tsql, &[&goal.0])
        .await
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect();
    assert_eq!(tasks, [(1, Some("transcribe".into()), "planned".into())]);
}

#[tokio::test]
async fn a_part_that_names_no_tool_or_an_outside_coding_app_is_saved_on_the_engine() {
    let (db, s) = store("goal_engine_tool").await;
    join_machine(&s, "box", &["claude"], &[]).await;
    let (goal, _, _) = open_goal(&s, "alpha", "Find chair vendors", "do it well", &[]).await;
    let m = keyed(vec![
        (
            "goal",
            call(
                "plan",
                json!({"add": [add_as("Collect vendors", Some("claude"))]}),
            ),
        ),
        (
            "goal",
            call(
                "plan",
                json!({"add": [add_as("Collect prices", Some("codex"))]}),
            ),
        ),
        (
            "goal",
            call("plan", json!({"add": [add_as("Collect terms", None)]})),
        ),
        ("goal", text("Three parts run on the engine.")),
    ]);
    let _core = driver(&db, &m);
    wait_asked(&m, "goal", 4).await;

    let exp = [
        json!({"tasks": [{"n": 1, "title": "Collect vendors"}]}),
        json!({"tasks": [{"n": 2, "title": "Collect prices"}]}),
        json!({"tasks": [{"n": 3, "title": "Collect terms"}]}),
    ];
    assert_eq!(tool_results(&asked(&m, "goal")[3]), exp);
    let tsql = "SELECT n, tool FROM goals.tasks WHERE goal_id = $1 ORDER BY n";
    let tasks: Vec<(i32, Option<String>)> = query(&s, tsql, &[&goal.0])
        .await
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
    let engine = Some("lina-engine".to_owned());
    assert_eq!(
        tasks,
        [(1, engine.clone()), (2, engine.clone()), (3, engine)]
    );
}

#[tokio::test]
async fn a_digest_says_which_proven_tool_reads_the_web_on_which_machine() {
    let (db, s) = store("goal_web").await;
    for (name, tools, web) in [
        ("desk", &["claude"][..], &[][..]),
        ("open", &["cursor"][..], &["cursor"][..]),
        ("shut", &["cursor"][..], &[][..]),
        ("side", &["transcribe"][..], &["transcribe"][..]),
    ] {
        join_machine(&s, name, tools, web).await;
    }
    // A machine that only reports takes no run, so the plan must not count on its tool.
    join_machine(&s, "phone", &["codex"], &[]).await;
    shared(&s, async |tx| {
        let now = roster::current(tx).await?;
        let mut machines = json!(now.machines);
        for entry in machines.as_array_mut().unwrap() {
            if entry["name"] == "phone" {
                entry["roles"] = json!(["user_computer"]);
            }
        }
        let (edit, by) = (roster::Edit::Replace(&machines), json!({"kind": "cli"}));
        let written = roster::edit(tx, now.rev, edit, &by, "It only reports").await?;
        assert!(
            matches!(written, roster::Written::Written(_)),
            "{written:?}"
        );
        Ok(())
    })
    .await;
    open_goal(&s, "alpha", "Find chair vendors", "do it well", &[]).await;
    let m = keyed(vec![("goal", text("I see which tools read the web."))]);
    let _core = driver(&db, &m);
    wait_asked(&m, "goal", 1).await;

    let body = digest(&m, 0);
    let tools = body
        .split_once("Proven tools:\n")
        .map(|(_, rest)| {
            rest.lines()
                .take_while(|l| l.starts_with("- "))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let exp = [
        "- claude on desk, reads the web",
        "- cursor on open, reads the web",
        "- cursor on shut",
        "- transcribe on side",
    ];
    assert_eq!(tools, exp, "{body}");
}

#[tokio::test]
async fn plan_refuses_an_account_without_a_browser_profile_and_makes_one_where_a_browser_host_is() {
    let (db, s) = store("goal_browser_profile").await;
    join_machine(&s, "box", &["claude"], &[]).await;
    let (host, _) = join_machine(&s, "host", &["claude"], &[]).await;
    let sql = "UPDATE public.nodes SET facts = facts || '{\"browser\": true}' WHERE node_id = $1";
    exec(&s, sql, &[&host.0]).await;
    let (goal, _, _) = open_goal(&s, "alpha", "Read the orders", "do it well", &[]).await;

    let mut task = add("claude");
    task["profile"] = json!({"site": "https://shop.example", "item": "shop login"});
    let profile = json!({"name": "Shop", "site": "https://Shop.example/", "item": "shop login"});
    let m = keyed(vec![
        ("goal", call("plan", json!({"add": [task.clone()]}))),
        (
            "goal",
            call("plan", json!({"profiles": [profile], "add": [task]})),
        ),
        ("goal", text("The orders are being read.")),
    ]);
    let vault = temp_dir("goal_browser_profile").join("vault.json");
    std::fs::write(
        &vault,
        r#"{"shop login": {"password": "synthetic-password"}}"#,
    )
    .unwrap();
    let args = [GOAL_DRIVER_ON, &["--secrets", "test-vault"]].concat();
    let env = [("LINA_CORE_STAND_IN", vault.to_str().unwrap())];
    let _core = Core::launch(&db, &m, &env, &args);
    wait_asked(&m, "goal", 3).await;

    let results = tool_results(&asked(&m, "goal")[2]);
    let refused = results[0]["error"].as_str().unwrap_or_default();
    assert!(refused.contains("shop login"), "{results:?}");
    assert!(results[1].get("error").is_none(), "{results:?}");
    let profiles: Vec<Uuid> = col1(
        &s,
        "SELECT profile_id FROM goals.browser_profiles WHERE node_id = $1
            AND site = 'https://shop.example' AND item = 'shop login' AND run_id IS NULL",
        &[&host.0],
    )
    .await;
    assert_eq!(profiles.len(), 1);
    let sql = "SELECT needs->'browser' FROM goals.tasks WHERE goal_id = $1";
    let needs: Vec<Value> = col1(&s, sql, &[&goal.0]).await;
    assert_eq!(needs, [json!({"profile": profiles[0], "node": host.0})]);
}
