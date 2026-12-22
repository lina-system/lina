use std::path::Path;
use std::time::Duration;

use crate::common::*;
use lina_core::artifacts;
use lina_core::goals::verify;

const NOTES: &str = "the shed notes";
const RUN_RESULT: &str = "result: done\nstands: It is written.\nnext: Read the files.\nartifacts: notes.md\n\nSee the files.";

async fn proven(s: &Store, home: &Path) -> RunId {
    let spec = NewTask {
        done_when: NOTES_CONDITION.into(),
        brief: "write".into(),
        tool: None,
        ..new_task("Write it", other())
    };
    let (_, _, tasks) = open_goal(s, "alpha", "Paint the shed", "do it well", &[spec]).await;
    let (machine, _) = invite_join(s, "box").await;
    let nr = NewRun {
        brief: "write",
        started_by: StartedBy::Plan,
        tool: None,
    };
    let (run, claim) = shared(s, async |tx| {
        let run = goals::run_queue(tx, tasks[0], nr).await?.unwrap();
        let (tools, dur) = (["claude".into()], Duration::from_secs(600));
        let c = goals::run_claim(tx, machine, &tools, &[], dur)
            .await?
            .unwrap();
        Ok((run, c.claim))
    })
    .await;
    assert!(
        artifacts::keep(s, home, run, claim, "notes.md", NOTES.into())
            .await
            .unwrap()
    );
    assert!(end_run(s, run, claim, Some(RUN_RESULT)).await);
    verify::one_at(
        s,
        home,
        run,
        None,
        std::time::SystemTime::now() + goals::REVIEW_WINDOW,
    )
    .await
    .unwrap();
    run
}

#[tokio::test]
async fn only_the_goals_own_agent_opens_a_file_its_proven_run_handed_in() {
    let (db, s) = store_agents("goal_files", &["alpha", "beta"]).await;
    let home = temp_dir("goal-files");
    let run = proven(&s, &home).await;
    let r = format!("file:{}/notes.md", run.0);
    let open = |id: &str| call_id(id, "open", json!({"ref": r}));
    let m = keyed(vec![
        ("goal", open("open_goal")),
        ("goal", text("I read the notes.")),
        ("app", open("open_alpha")),
        ("app", text("Alpha read the notes.")),
        ("app", open("open_beta")),
        ("app", text("Beta could not read them.")),
    ]);
    let core = driver_home(&db, &m, &home);
    wait_asked(&m, "goal", 2).await;
    let goal = asked(&m, "goal");
    assert!(
        goal[0].body["messages"]
            .to_string()
            .contains(&format!("open {r}"))
    );
    assert_eq!(tool_result(&goal[1], "open_goal")["text"], NOTES);

    talk(&core, "Read the notes.").await;
    assert_eq!(
        tool_result(&asked(&m, "app")[1], "open_alpha")["text"],
        NOTES
    );

    talk_agent(&core, "beta", "Read the notes.").await;
    let refused = tool_result(&asked(&m, "app")[3], "open_beta");
    assert!(
        refused["error"]
            .as_str()
            .unwrap()
            .contains("is not readable"),
        "{refused}"
    );
}

#[tokio::test]
async fn a_digest_names_the_machine_each_run_worked_on() {
    let (db, s) = store_agents("goal_files_machine", &["alpha", "beta"]).await;
    let home = temp_dir("goal-files-machine");
    proven(&s, &home).await;
    let m = keyed(vec![("goal", text("Noted."))]);
    let _core = driver_home(&db, &m, &home);
    wait_asked(&m, "goal", 1).await;
    let body = asked(&m, "goal")[0].body["messages"].to_string();
    assert!(body.contains("run 1: proven on box by "), "{body}");
}

#[tokio::test]
async fn a_past_subagent_run_names_no_node_and_shares_only_its_outputs() {
    let (db, s) = store("goal_past_subagent").await;
    let home = temp_dir("goal-past-subagent");
    let node_run = proven(&s, &home).await;
    let goal = GoalId(
        q1(
            &s,
            "SELECT goal_id FROM goals.tasks JOIN goals.runs USING (task_id) WHERE run_id = $1",
            &[&node_run.0],
        )
        .await,
    );
    let task = NewTask {
        done_when: "The palette is ready".into(),
        tool: Some("subagent".into()),
        ..new_task("Choose colours", other())
    };
    let id = shared(&s, async |tx| {
        goals::plan_change(tx, goal, &[task], &[]).await
    })
    .await[0];
    let run = Uuid::new_v4();
    exec(
        &s,
        "UPDATE goals.tasks SET state = 'done' WHERE task_id = $1",
        &[&id.0],
    )
    .await;
    exec(&s, "INSERT INTO goals.runs (run_id, task_id, attempt, brief, started_by, tool, state, verified_by)
              VALUES ($1, $2, 1, 'choose colours', 'plan', 'subagent', 'proven', 'core')", &[&run, &id.0]).await;
    exec(&s, "INSERT INTO goals.artifacts (run_id, name, sha256, bytes)
              SELECT $1, name, '\\x00', 1 FROM unnest(ARRAY['RESULT.md','docs/RESULT.md','palette.md']) name", &[&run]).await;

    let m = keyed(vec![
        ("goal", done("The palette and notes are ready.")),
        ("goal", text("The work is done.")),
        ("app", text("The palette and notes are ready.")),
    ]);
    let core = driver_home(&db, &m, &home);
    wait_asked(&m, "app", 1).await;
    let item = item(&core, id.0).await;
    let past = &item["task"]["runs"][0];
    assert_eq!(past["node"], Value::Null);
    assert_eq!(past["artifacts"], json!(["docs/RESULT.md", "palette.md"]));
    for facts in [digest(&m, 0), joined(&asked(&m, "app")[0])] {
        assert!(facts.contains("run 1: proven on box"), "{facts}");
        assert!(
            facts.contains("run 1: proven (subagent, no node)"),
            "{facts}"
        );
        assert!(facts.contains(&format!("file:{run}/palette.md")), "{facts}");
        assert!(
            facts.contains(&format!("file:{run}/docs/RESULT.md")),
            "{facts}"
        );
        assert!(
            !facts.replace("docs/RESULT.md", "").contains("RESULT.md"),
            "{facts}"
        );
    }
}
