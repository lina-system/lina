use std::fs;
use std::path::PathBuf;

use crate::common::*;
use crate::opening;
use tokio_postgres::NoTls;

const ALPHA: &str = "ALPHAFACTTOKEN";
const BETA: &str = "BETAFACTTOKEN";
const SKILL: &str = "swarm";

#[tokio::test]
async fn goal_prompt_names_only_available_tools() {
    let open = json!({"title": "Look it up", "purpose": "A look-up", "direction": "Look it up.", "expected": "One vendor name.", "how": "investigate"});
    let replies = vec![
        ("app", call_id("call_open_goal", "goal_open", open)),
        ("app", text("The goal is open.")),
        ("goal", text("Looking.")),
    ];
    let (_db, _s, m, _core) =
        boot_talk("goal_prompt_tools", replies, "Look it up.", "goal", 1).await;
    let app = &asked(&m, "app")[0];
    let goal = &asked(&m, "goal")[0];
    let chat = app.body["messages"][0]["content"].as_str().unwrap();
    for rule in ["report-16", "know-6"] {
        assert!(
            chat.lines()
                .any(|line| line.starts_with(&format!("- {rule}:")) && line.contains("`remember`"))
        );
    }
    assert_eq!(tool(app, "remember")["name"], "remember");

    let catalog = tool(goal, "tool_search");
    let discoverable = catalog["description"].as_str().unwrap();
    let offered = |name: &str| {
        goal.body["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["function"]["name"] == name)
            || discoverable
                .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .any(|word| word == name)
    };
    let prompt = goal.body["messages"][0]["content"].as_str().unwrap();
    assert!(!offered("remember"));
    assert!(
        !prompt.to_ascii_lowercase().contains("remember"),
        "goal prompt mentions remember"
    );
    // The goal instructions also name tools in plain text. Inline code includes
    // a skill link and fields of the task handoff, which are not invocations.
    for name in [
        "open",
        "plan",
        "report",
        "search",
        "task",
        "todo_open",
        "verify",
    ] {
        assert!(offered(name), "missing goal tool {name}");
    }
    let plan = tool(goal, "plan");
    let fields = &plan["parameters"]["properties"]["add"]["items"]["properties"];
    for name in prompt.split('`').skip(1).step_by(2) {
        if !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            || fields.get(name).is_some()
            || matches!(
                name,
                "unslop" | "timeout_secs" | "argv" | "then" | "test" | "branch" | "nonempty_files"
            )
        {
            continue;
        }
        assert!(offered(name), "goal prompt names unavailable tool {name}");
    }
}

async fn said(db: &Database, words: &str) -> String {
    let (owner, conn) = tokio_postgres::connect(&db.owner_dsn(), NoTls)
        .await
        .unwrap();
    tokio::spawn(conn);
    let sql = "SELECT uid::text FROM talk.messages WHERE role = 'user' AND strpos(content, $1) > 0";
    owner.query_one(sql, &[&words]).await.unwrap().get(0)
}
fn home_with_skill() -> PathBuf {
    let home = temp_dir(&format!("goal-read-{}", std::process::id()));
    let s0 = format!("skills/{SKILL}");
    let b0 = format!("---\nname: {SKILL}\ndescription: Name the vendors.\n---\nName them.\n");
    let b1 = "---\nname: fancy-name\ndescription: A fancy name.\n---\nRename.\n";
    let b2 = "---\nname: profile-only\ndescription: A profile skill.\n---\nProfile.\n";
    let rows = [
        (s0.as_str(), b0.as_str()),
        ("skills/folder-name", b1),
        ("agents/alpha/skills/profile-only", b2),
    ];
    for (sub, body) in rows {
        let dir = home.join(sub);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("SKILL.md"), body).unwrap();
    }
    home
}
fn plan_with(t: &str, p: &str, d: &str, b: &str, sk: &[&str]) -> Value {
    let e = json!({"title": t, "purpose": p, "done_when": d, "proof": [{"kind": "file", "what": "the file the result names"}], "kind": "other", "brief": b, "skills": sk});
    json!({"add": [e]})
}

#[tokio::test]
async fn a_goal_turn_reads_what_its_agent_may_and_names_skills_from_the_index() {
    let (db, s) = store_agents("goal_read", &["alpha", "beta"]).await;
    let noted = Magpie::start(vec![text("noted"), text("noted")]);
    let core = Core::start(&db, &noted);
    talk_agent(&core, "beta", &format!("The private word is {BETA}.")).await;
    talk(&core, &format!("The line to find later is {ALPHA}.")).await;
    let (alpha, beta) = (said(&db, ALPHA).await, said(&db, BETA).await);
    drop(core);

    let home = home_with_skill();
    let p_ok = plan_with(
        "Collect vendors",
        "Find the vendors",
        "RESULT.md names vendors.md",
        "Collect five vendors.",
        &[SKILL],
    );
    let p_bad = plan_with(
        "Invent a method",
        "Find a method",
        "RESULT.md names method.md",
        "Invent one.",
        &["fancy-name"],
    );
    let open = json!({"title": "Find the line", "purpose": "What was said", "direction": "Read what was said.", "expected": "The quoted line.", "how": "proceed"});
    let calls = vec![
        ("call_find".into(), "search".into(), json!({"query": ALPHA})),
        ("call_hide".into(), "search".into(), json!({"query": BETA})),
        (
            "call_read".into(),
            "open".into(),
            json!({"ref": format!("msg:{alpha}")}),
        ),
        (
            "call_shut".into(),
            "open".into(),
            json!({"ref": format!("msg:{beta}")}),
        ),
    ];
    let m = keyed(vec![
        ("app", call_id("call_open_goal", "goal_open", open)),
        ("app", text("The goal is open.")),
        ("goal", Reply::Calls(calls)),
        ("goal", call_id("call_plan", "plan", p_ok)),
        ("goal", call_id("call_bad", "plan", p_bad)),
        ("goal", text("The known skill is planned.")),
    ]);
    let core = driver_home(&db, &m, &home);
    talk(&core, "Find the line and plan from it.").await;
    wait_asked(&m, "goal", 4).await;

    let goal = asked(&m, "goal");
    let tools = goal[0].body["tools"].as_array().unwrap();
    let names: Vec<_> = tools
        .iter()
        .map(|t| t["function"]["name"].as_str().unwrap())
        .collect();
    for offered in ["search", "open"] {
        assert!(names.contains(&offered), "{names:?}");
    }
    for absent in ["skills_list", "skill_view", "read_file", "terminal", "kind"] {
        assert!(!names.contains(&absent), "{names:?}");
    }
    let prompt = goal[0].body["messages"][0]["content"].as_str().unwrap();
    assert!(prompt.contains("[LINA skills]"), "{prompt}");

    let hits = tool_result(&goal[1], "call_find");
    assert_eq!(hits["hits"][0]["ref"], format!("msg:{alpha}"));
    assert!(hits["hits"][0]["excerpt"].as_str().unwrap().contains(ALPHA));
    let no_emb = json!({"hits": [], "vector_leg": "missing: HTTP 404: the provider refused the request; its message of 13 characters is not kept. Embedding is degraded: these results match words alone, not meaning, until it answers again"});
    assert_eq!(tool_result(&goal[1], "call_hide"), no_emb);
    assert!(
        tool_result(&goal[1], "call_read")["text"]
            .as_str()
            .unwrap()
            .contains(ALPHA)
    );
    let shut = tool_result(&goal[1], "call_shut");
    assert!(
        shut["error"].as_str().unwrap().contains("not readable") && shut.get("text").is_none(),
        "{shut}"
    );

    let heard = opening::text(&goal[0].body["messages"][1]);
    let listed = heard
        .split_once("[LINA skills]")
        .and_then(|(_, r)| r.split_once("\n\n[LINA goal] "))
        .unwrap_or_else(|| panic!("no skills note in {heard}"))
        .0;
    let lines: Vec<_> = listed.lines().collect();
    assert!(lines.contains(&format!("- {SKILL}: Name the vendors.").as_str()));
    assert!(!listed.contains("folder-name"), "{listed}");
    assert!(
        !listed.contains("fancy-name") && !listed.contains("profile-only"),
        "{listed}"
    );

    assert_eq!(
        tool_result(&goal[2], "call_plan")["tasks"][0]["title"],
        "Collect vendors"
    );
    let err = tool_result(&goal[3], "call_bad")["error"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        err.contains("fancy-name") && err.contains("not in the index"),
        "{err}"
    );

    let gsql = "SELECT goal_id FROM goals.goals WHERE agent = 'alpha'";
    let goal_id = GoalId(sq1(&s, "alpha", gsql, &[]).await);
    until("the run was not queued", async || {
        !goal_runs(&s, goal_id).await.is_empty()
    })
    .await;
    let runs = goal_runs(&s, goal_id).await;
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert!(
        runs[0].brief.contains(&format!("Skills: {SKILL}")),
        "{}",
        runs[0].brief
    );
    let tsql = "SELECT title, skills FROM goals.tasks WHERE goal_id = $1 ORDER BY n";
    let tasks: Vec<(String, Vec<String>)> = rows2(&s, tsql, &[&goal_id.0]).await;
    assert_eq!(tasks, [("Collect vendors".into(), vec![SKILL.into()])]);
}

#[tokio::test]
async fn a_goal_plans_an_engine_task_that_names_a_skill_its_kit_gives_on_request() {
    let (db, s) = store("goal_kit_skill").await;
    let (goal, _, _) = open_goal(&s, "alpha", "Review a change", "Review it.", &[]).await;
    let home = temp_dir(&format!("goal-kit-skill-{}", std::process::id()));
    for (name, marked) in [
        ("follow-playbook", ""),
        ("arena", "disable-model-invocation: true\n"),
    ] {
        let dir = home.join("skills").join(name);
        fs::create_dir_all(&dir).unwrap();
        let text = format!("---\nname: {name}\ndescription: A skill.\n{marked}---\nDo it.\n");
        fs::write(dir.join("SKILL.md"), text).unwrap();
    }
    let task = json!({"title": "Review with arena", "purpose": "A reviewed change",
        "done_when": r#"{"command":{"argv":["make","test"],"timeout_secs":30}}"#, "proof": [{"kind": "test", "what": "the change's tests"}],
        "kind": "code", "repo": "https://example.com/o/n.git", "brief": "Review the change.", "skills": ["arena"]});
    let m = keyed(vec![
        ("goal", call_id("call_plan", "plan", json!({"add": [task]}))),
        ("goal", text("Planned.")),
    ]);
    let _core = driver_home(&db, &m, &home);
    wait_asked(&m, "goal", 2).await;

    let planned = tool_result(&asked(&m, "goal")[1], "call_plan");
    assert_eq!(
        planned["tasks"][0]["title"], "Review with arena",
        "{planned}"
    );
    let tsql = "SELECT title, skills FROM goals.tasks WHERE goal_id = $1 ORDER BY n";
    let tasks: Vec<(String, Vec<String>)> = rows2(&s, tsql, &[&goal.0]).await;
    assert_eq!(tasks, [("Review with arena".into(), vec!["arena".into()])]);
}

#[tokio::test]
async fn a_goal_turn_refuses_a_program_a_redirect_and_even_cat() {
    let (db, s) = store_agents("goal_bash", &["alpha"]).await;
    let home = temp_dir(&format!("goal-bash-{}", std::process::id()));
    let open = json!({"title": "Check a note", "purpose": "Find a note", "direction": "Check it.", "expected": "Checked note.", "how": "verify"});
    let m = keyed(vec![
        ("app", call_id("call_open_goal", "goal_open", open)),
        ("app", text("The goal is open.")),
        (
            "goal",
            call_id("program", "bash", json!({"command": "uname"})),
        ),
        (
            "goal",
            call_id(
                "redirect",
                "bash",
                json!({"command": "echo MADE-UP > local://goal-note.txt"}),
            ),
        ),
        (
            "goal",
            call_id("cat", "bash", json!({"command": "cat /dev/null"})),
        ),
        ("goal", text("No command ran.")),
    ]);
    let core = driver_home(&db, &m, &home);
    talk(&core, "Check the note.").await;
    wait_asked(&m, "goal", 4).await;
    let goal = asked(&m, "goal");
    for (request, id) in goal[1..].iter().zip(["program", "redirect", "cat"]) {
        let result = tool_result_text(request, id);
        assert!(
            result.contains("a goal session never does the work itself"),
            "{result}"
        );
    }
    let sql = "SELECT conversation_id::text FROM goals.goals WHERE agent = 'alpha'";
    let conversation: String = sq1(&s, "alpha", sql, &[]).await;
    let folder = home.join("engine/sessions").join(conversation);
    assert!(!folder.join("local/goal-note.txt").exists());
}

#[tokio::test]
async fn a_plan_refuses_duplicate_open_titles_without_changing_the_goal() {
    let (db, s) = store("goal_duplicate_titles").await;
    let (goal, _, _) = open_goal(&s, "alpha", "Find vendors", "Compare offers.", &[]).await;
    let task = |title: &str| {
        json!({"title": title, "purpose": "Compare offers", "done_when": "Report saved",
            "proof": [{"kind": "file", "what": "the saved report"}], "kind": "other", "brief": "Write a report."})
    };
    let first = json!({"add": [task("Find vendors"), task("Check rates")], "line": "Started"});
    let batch = json!({
        "add": [task("Read terms"), task(" READ TERMS ")],
        "line": "Reading terms"
    });
    let repeat = json!({
        "add": [task("Call vendors"), task(" find VENDORS ")],
        "drop": [{"task": 2, "why": "No rates needed"}],
        "decided": [{"said": "Call the vendors", "tier": 3, "why": "They have the prices"}],
        "line": "Calling vendors"
    });
    let replace = json!({
        "add": [task("Find vendors")],
        "drop": [{"task": 1, "why": "Search again"}]
    });
    let m = keyed(vec![
        ("goal", call("plan", first)),
        ("goal", call("plan", batch)),
        ("goal", call("plan", repeat)),
        ("goal", call("plan", replace)),
        ("goal", text("The search was replaced.")),
    ]);
    let _core = driver(&db, &m);
    wait_asked(&m, "goal", 5).await;

    let sql = "SELECT title, state FROM goals.tasks WHERE goal_id = $1 ORDER BY n";
    let tasks: Vec<(String, String)> = rows2(&s, sql, &[&goal.0]).await;
    assert_eq!(
        tasks,
        [
            ("Find vendors".into(), "dropped".into()),
            ("Check rates".into(), "planned".into()),
            ("Find vendors".into(), "planned".into()),
        ]
    );
    let line = "SELECT line FROM goals.goals WHERE goal_id = $1";
    assert_eq!(q1::<String>(&s, line, &[&goal.0]).await, "Started");
    let changes = "SELECT EXISTS (SELECT FROM goals.decisions WHERE goal_id = $1)
                   OR EXISTS (SELECT FROM goals.todos WHERE goal_id = $1 AND once_key LIKE 'decision:%')";
    assert!(!q1::<bool>(&s, changes, &[&goal.0]).await);
    let results = tool_results(&asked(&m, "goal")[4]);
    for (result, title) in [(&results[1], "read terms"), (&results[2], "find vendors")] {
        let error = result["error"].as_str().unwrap().to_lowercase();
        assert!(error.contains(title), "{result}");
    }
    assert_eq!(results[3]["tasks"][0]["n"], 3);
}

#[tokio::test]
async fn recall_73_starts_fresh_on_the_next_goal_wake() {
    let (db, s) = store("goal_recall_wake").await;
    let noted = Magpie::start(vec![text("Noted.")]);
    let core = Core::start(&db, &noted);
    talk(&core, &format!("The reference is {ALPHA}.")).await;
    let reference = format!("msg:{}", said(&db, ALPHA).await);
    drop(core);

    let (goal, conv, _) = open_goal(&s, "alpha", "Find vendors", "Compare offers.", &[]).await;
    let search = |id| call_id(id, "search", json!({"query": ALPHA}));
    let plan = plan_with(
        "Find vendors",
        "Compare offers",
        "Report saved",
        "List vendors.",
        &[],
    );
    let m = keyed(vec![
        ("goal", search("first")),
        ("goal", search("same_wake")),
        ("goal", call("plan", plan)),
        ("goal", text("The search is planned.")),
        ("goal", search("next_wake")),
        ("goal", text("I checked the reference again.")),
    ]);
    let core = driver(&db, &m);
    wait_asked(&m, "goal", 4).await;
    wait_settled(&s, conv).await;
    talk_item(&core, goal.0, "Check the reference again.").await;
    let requests = asked(&m, "goal");
    let first = tool_result(&requests[1], "first");
    assert_eq!(first["hits"][0]["ref"], reference);
    assert_eq!(tool_result(&requests[2], "same_wake")["hits"], json!([]));
    assert!(tool_results(&requests[4]).is_empty());
    assert_eq!(
        tool_result(&requests[5], "next_wake")["hits"],
        first["hits"]
    );
}

#[tokio::test]
async fn a_new_instruction_can_repeat_a_title_only_once_in_its_turn() {
    let (db, s) = store("goal_repeat_title").await;
    let (goal, conv, _) = open_goal(&s, "alpha", "Find vendors", "Compare offers.", &[]).await;
    let plan = |title, brief| plan_with(title, "Compare offers", "Report saved", brief, &[]);
    let m = keyed(vec![
        ("goal", call("plan", plan("Find vendors", "List vendors."))),
        ("goal", text("The search is planned.")),
        (
            "goal",
            call_id("again", "plan", plan("Find vendors", "List local vendors.")),
        ),
        (
            "goal",
            call_id(
                "twice",
                "plan",
                plan(" FIND VENDORS ", "Repeat the local search."),
            ),
        ),
        ("goal", text("The local search is planned.")),
    ]);
    let core = driver(&db, &m);
    wait_asked(&m, "goal", 2).await;
    wait_settled(&s, conv).await;
    talk_item(&core, goal.0, "Run the search again for local vendors.").await;
    let requests = asked(&m, "goal");
    assert_eq!(tool_result(&requests[3], "again")["tasks"][0]["n"], 2);
    assert!(tool_result(&requests[4], "twice")["error"].is_string());
    let sql = "SELECT brief FROM goals.tasks WHERE goal_id = $1 ORDER BY n";
    assert_eq!(
        col1::<String>(&s, sql, &[&goal.0]).await,
        ["List vendors.", "List local vendors."]
    );
}

#[tokio::test]
async fn a_wake_without_a_new_instruction_cannot_repeat_an_open_task() {
    let (db, s) = store("goal_rewake_title").await;
    let (_, token) = invite_join(&s, "box").await;
    let (goal, conv, _) = open_goal(&s, "alpha", "Find vendors", "Compare offers.", &[]).await;
    let plan = plan_with(
        "Find vendors",
        "Compare offers",
        "Report saved",
        "List vendors.",
        &[],
    );
    let m = keyed(vec![
        ("goal", call("plan", plan.clone())),
        ("goal", text("The search is planned.")),
        ("goal", call_id("repeat", "plan", plan)),
        ("goal", text("The search needs review.")),
    ]);
    let core = driver(&db, &m);
    wait_asked(&m, "goal", 2).await;
    wait_settled(&s, conv).await;
    Runner::engine(&core, &token)
        .take_exit("result: blocked\nstands: No prices.\nnext: Review.")
        .await;
    wait_asked(&m, "goal", 4).await;
    let refusal = tool_result(&asked(&m, "goal")[3], "repeat");
    assert!(
        refusal["error"].as_str().unwrap().contains("find vendors"),
        "{refusal}"
    );
    let sql = "SELECT title FROM goals.tasks WHERE goal_id = $1";
    assert_eq!(col1::<String>(&s, sql, &[&goal.0]).await, ["Find vendors"]);
}

#[tokio::test]
async fn a_goal_turn_is_refused_needs_the_plan_does_not_take() {
    let (_db, s, m, _core) = {
        let task = |who: (&str, &str), needs: Value| json!({"add": [{"title": "Render the clip", "purpose": "A clip to show", "done_when": "RESULT.md names clip.md", "proof": [{"kind": "file", "what": "the file the result names"}], "kind": "other", "brief": "Render one.", who.0: who.1, "needs": needs}]});
        let open = json!({"title": "Render a clip", "purpose": "A clip to watch", "direction": "Render it.", "expected": "clip.md exists.", "how": "proceed"});
        let r = vec![
            ("app", call_id("call_open_goal", "goal_open", open)),
            ("app", text("The goal is open.")),
            (
                "goal",
                call_id(
                    "call_unknown",
                    "plan",
                    task(("tool", "claude"), json!({"cpus": 8})),
                ),
            ),
            (
                "goal",
                call_id(
                    "call_part",
                    "plan",
                    task(("agent", "beta"), json!({"os": "linux"})),
                ),
            ),
            ("goal", text("Nothing is planned.")),
        ];
        boot_talk("goal_needs", r, "Render a clip.", "goal", 3).await
    };
    let goal = asked(&m, "goal");
    let unknown = tool_result_text(&goal[1], "call_unknown");
    let exp = "Validation failed for tool \"plan\":\n  - add/0/needs/cpus: must not be present";
    assert_eq!(
        unknown.split_once("\n\nReceived arguments:").unwrap().0,
        exp,
        "{unknown}"
    );
    let part_err = tool_result(&goal[2], "call_part")["error"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(part_err.contains("takes no needs"));
    assert_eq!(
        q1::<i64>(&s, "SELECT count(*) FROM goals.tasks", &[]).await,
        0
    );
}

#[tokio::test]
async fn a_goal_session_starts_a_subagent_with_task_for_a_short_look_up() {
    let open = json!({"title": "Look it up", "purpose": "A look-up", "direction": "Look it up.", "expected": "One vendor name.", "how": "investigate"});
    let t = json!({"context": "Check the vendor.", "tasks": [{"task": "Name one vendor.", "solutionSpace": "one vendor, named", "name": "Looker"}]});
    let r = vec![
        ("app", call_id("call_open_goal", "goal_open", open)),
        ("app", text("The goal is open.")),
        ("goal", call_id("call_task", "task", t)),
        ("goal", text("The look-up is under way.")),
        ("sub", text("Vendor One.")),
    ];
    let (_db, s, m, _core) = boot_talk("goal_task_look_up", r, "Look it up.", "goal", 2).await;
    let started = tool_result_text(&asked(&m, "goal")[1], "call_task");
    assert!(started.contains(r#"status="completed""#), "{started}");
    let sql = "SELECT purpose, digest IS NULL FROM public.model_calls WHERE purpose IN ('goal_turn', 'subagent') ORDER BY call_id";
    let mut calls: Vec<(String, bool)> = Vec::new();
    until(
        "the goal's two requests and its subagent's are recorded",
        async || {
            let rows = squery(&s, "alpha", sql, &[]).await;
            calls = rows.iter().map(|r| (r.get(0), r.get(1))).collect();
            calls.len() == 3
        },
    )
    .await;
    let expected = [
        ("goal_turn", false),
        ("subagent", true),
        ("goal_turn", false),
    ];
    assert_eq!(calls, expected.map(|(p, d)| (p.to_owned(), d)), "{calls:?}");
    until("the subagent did not ask the gateway", async || {
        asked(&m, "sub")
            .iter()
            .any(|r| r.body.to_string().contains("Name one vendor."))
    })
    .await;
}

#[tokio::test]
async fn a_subagent_of_a_goal_session_only_reads() {
    let open = json!({"title": "Look it up", "purpose": "A look-up", "direction": "Look it up.", "expected": "One vendor name.", "how": "investigate"});
    let t = json!({"context": "Check the vendor.", "tasks": [{"task": "Name one vendor.", "solutionSpace": "one vendor, named", "name": "Looker"}]});
    let r = vec![
        ("app", call_id("call_open_goal", "goal_open", open)),
        ("app", text("The goal is open.")),
        ("goal", call_id("call_task", "task", t)),
        ("goal", text("The look-up is done.")),
        (
            "sub",
            call_id(
                "call_write",
                "write",
                json!({"path": "vendors.md", "content": "Vendor One.\n"}),
            ),
        ),
        (
            "sub",
            call_id("call_read", "read", json!({"path": "vendors.md"})),
        ),
        ("sub", text("Vendor One.")),
    ];
    let (_db, _s, m, _core) = boot_talk("goal_subagent_reads", r, "Look it up.", "goal", 2).await;
    let sub = asked(&m, "sub");
    assert_eq!(sub.len(), 3, "one request after each call, then the answer");
    let wrote = tool_result_text(&sub[1], "call_write");
    assert!(
        wrote.contains("a subagent of a goal session only reads"),
        "{wrote}"
    );
    let read = tool_result_text(&sub[2], "call_read");
    assert!(
        !read.contains("did not run") && !read.contains("only reads"),
        "{read}"
    );
}
