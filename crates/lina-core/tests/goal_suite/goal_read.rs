use std::fs;
use std::path::PathBuf;

use crate::common::*;
use crate::opening;
use tokio_postgres::NoTls;

const ALPHA: &str = "ALPHAFACTTOKEN";
const BETA: &str = "BETAFACTTOKEN";
const SKILL: &str = "vendors-index";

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
    let e = json!({"title": t, "purpose": p, "done_when": d, "kind": "other", "brief": b, "skills": sk});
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
    let open = json!({"title": "Find the line", "purpose": "What was said", "direction": "Read what was said."});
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
    for absent in ["skills_list", "skill_view", "read_file", "terminal"] {
        assert!(!names.contains(&absent), "{names:?}");
    }
    let prompt = goal[0].body["messages"][0]["content"].as_str().unwrap();
    assert!(prompt.contains("[LINA skills]"), "{prompt}");

    let hits = tool_result(&goal[1], "call_find");
    assert_eq!(hits["hits"][0]["ref"], format!("msg:{alpha}"));
    assert!(hits["hits"][0]["excerpt"].as_str().unwrap().contains(ALPHA));
    let no_emb =
        json!({"hits": [], "vector_leg": "missing: magpie returned HTTP 404: no embeddings"});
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
    assert!(lines.contains(&"- folder-name: A fancy name."), "{listed}");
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
async fn a_goal_turn_refuses_a_program_a_redirect_and_even_cat() {
    let (db, s) = store_agents("goal_bash", &["alpha"]).await;
    let home = temp_dir(&format!("goal-bash-{}", std::process::id()));
    let open = json!({"title": "Check a note", "purpose": "Find a note", "direction": "Check it."});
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
async fn a_goal_turn_is_refused_needs_the_plan_does_not_take() {
    let (_db, s, m, _core) = {
        let task = |who: (&str, &str), needs: Value| json!({"add": [{"title": "Render the clip", "purpose": "A clip to show", "done_when": "RESULT.md names clip.md", "kind": "other", "brief": "Render one.", who.0: who.1, "needs": needs}]});
        let open = json!({"title": "Render a clip", "purpose": "A clip to watch", "direction": "Render it."});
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
    let open = json!({"title": "Look it up", "purpose": "A look-up", "direction": "Look it up."});
    let t = json!({"context": "Check the vendor.", "tasks": [{"task": "Name one vendor.", "solutionSpace": "one vendor, named", "name": "Looker"}]});
    let r = vec![
        ("app", call_id("call_open_goal", "goal_open", open)),
        ("app", text("The goal is open.")),
        ("goal", call_id("call_task", "task", t)),
        ("goal", text("The look-up is under way.")),
        ("sub", text("Vendor One.")),
    ];
    let (_db, _s, m, _core) = boot_talk("goal_task_look_up", r, "Look it up.", "goal", 2).await;
    let started = tool_result_text(&asked(&m, "goal")[1], "call_task");
    assert!(started.contains(r#"status="completed""#), "{started}");
    until("the subagent did not ask the gateway", async || {
        asked(&m, "sub")
            .iter()
            .any(|r| r.body.to_string().contains("Name one vendor."))
    })
    .await;
}

#[tokio::test]
async fn a_subagent_of_a_goal_session_only_reads() {
    let open = json!({"title": "Look it up", "purpose": "A look-up", "direction": "Look it up."});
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
