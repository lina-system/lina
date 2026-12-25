use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

use lina_core::goals::{self, Claim, End, GoalId, RunId, TaskId};
use lina_core::judge::{By, Case, Point};
use lina_core::permissions::floor::POST_PUBLISH;
use lina_core::store::AgentId;
use lina_core::{artifacts, forge, nodes};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{Desk, OWNER_ADDRESS, TOKEN, api_req, furl, new_task, ok_json, open_goal, queue};
use crate::model_free::Hostile;
use crate::push::until;
use crate::{api_json, new_todo, open_todo};

const PATH: &str = "private/sample-note.txt";
const FIRST: &str = "Exclude amber. Mark: springstone";

async fn selection(d: &Desk) -> Value {
    let shown = d.get(&format!("/desk/access?repo=inbox&path={PATH}")).await;
    json!({"goal": d.goal.0, "file": {"repo":"inbox", "path":PATH}, "identity": shown["file"],
        "version": d.blob("inbox", PATH).trim_matches('"')})
}

async fn grant(d: &Desk, agent: &str, source: &Value) {
    let body = json!({"repo":"inbox", "path":PATH, "file":source["identity"], "agent":agent, "can":"read"});
    let (status, _) = api_json(
        &d.core,
        Method::POST,
        "/desk/access/allow",
        Some(OWNER_ADDRESS),
        Some(&body),
    )
    .await;
    assert_eq!(status, 200);
}

async fn revoke(d: &Desk) {
    let body = json!({"repo":"inbox", "path":PATH, "agent":"alpha"});
    let (_, result) = api_json(
        &d.core,
        Method::POST,
        "/desk/access/revoke",
        Some(OWNER_ADDRESS),
        Some(&body),
    )
    .await;
    assert_eq!(result["revoked"], true);
}

async fn send(d: &Desk, goal: GoalId, id: Uuid, selection: &Value) -> StatusCode {
    let body = json!({"id":id, "parts":[{"type":"text", "text":"Review the list using the selected source."}], "goal_source":selection});
    api_req(
        Method::POST,
        &d.core,
        &format!("/goals/items/{}/talk", goal.0),
        Some(TOKEN),
        Some(OWNER_ADDRESS),
    )
    .json(&body)
    .send()
    .await
    .unwrap()
    .status()
}

async fn links(d: &Desk, goal: GoalId, instruction: Option<Uuid>) -> Value {
    let suffix = instruction
        .map(|i| format!("?instruction={i}"))
        .unwrap_or_default();
    let path = format!("/goals/items/{}/sources{suffix}", goal.0);
    ok_json(d.raw(Method::GET, &path, vec![]).await).await["sources"].clone()
}

async fn work(d: &Desk, instruction: Uuid, worker: &str) -> (TaskId, RunId, Claim, String) {
    let mut review = new_task("Write the review", &[]);
    review.done_when = json!({"nonempty_files":["notes.md", "other.md"]}).to_string();
    let tasks = [review];
    let task = sh! { &d.s, |tx| goals::plan_change_in(tx, d.goal, &tasks, &[], Some(instruction), &[]).await.map_err(|e| match e { goals::DeadlineError::Store(s) => s, other => panic!("{other}") }) }
        [0];
    let run = queue(&d.s, task, None).await.unwrap();
    sc! { &d.s, worker, |tx| {
        nodes::machine_invite(tx, "sample", &AgentId::new(worker), "box", Duration::from_secs(600)).await?;
        nodes::machine_join(tx, "box", "synthetic-box-token").await?.unwrap();
        Ok(())
    } };
    let facts = json!({"os":"linux", "arch":"x86_64", "cpus":1, "memory":1, "slots":1, "steady":true, "fast_link":true});
    let response = api_req(Method::POST, &d.core, "/node/poll", None, None)
        .bearer_auth("synthetic-box-token")
        .json(&json!({"build":lina_core::VERSION,"room":1, "tools":["codex"], "claims":[], "facts":facts}))
        .send()
        .await
        .unwrap();
    let reservation = ok_json(response).await;
    let prepare = &reservation["prepare"];
    assert!(reservation["run"].is_null());
    assert_eq!(prepare["run"], json!(run.0));
    let response = api_req(Method::POST, &d.core, "/node/poll", None, None)
        .bearer_auth("synthetic-box-token")
        .json(&json!({"start": {"run":run.0, "claim":prepare["claim"],
            "observed":{"node":lina_core::VERSION,"setup":prepare["setup"],"kit":prepare["kit"]}}}))
        .send()
        .await
        .unwrap();
    let given = &ok_json(response).await["run"];
    assert_eq!(given["run"], json!(run.0));
    (
        task,
        run,
        Claim(serde_json::from_value(given["claim"].clone()).unwrap()),
        given["brief"].as_str().unwrap().to_owned(),
    )
}

#[tokio::test]
async fn code_outputs_stay_visible_without_a_desk_commit_in_items_and_outcomes() {
    let d = Desk::open("goal_source_code", &["inbox", "spring"], Some("spring")).await;
    d.s1("inbox", PATH, FIRST.as_bytes(), "Saved source");
    let source = selection(&d).await;
    grant(&d, "alpha", &source).await;
    let instruction = Uuid::new_v4();
    assert_eq!(send(&d, d.goal, instruction, &source).await, StatusCode::OK);
    let mut code = new_task("Check the change", &[]);
    code.kind = goals::TaskKind::Code {
        repo: "spring".into(),
        base: None,
    };
    let tasks = [code, new_task("Write the notes", &[])];
    let ids = sh! { &d.s, |tx| goals::plan_change_in(tx, d.goal, &tasks, &[], Some(instruction), &[]).await.map_err(|e| match e { goals::DeadlineError::Store(s) => s, other => panic!("{other}") }) };
    for &task in &ids {
        let run = queue(&d.s, task, None).await.unwrap();
        ex! { &d.s, "INSERT INTO goals.artifacts (run_id, name, sha256, bytes)
        SELECT $1, name, '\\x00', 1 FROM unnest(ARRAY['RESULT.md', 'checks.txt']) name", run.0 };
        d.verified(task, run).await;
    }
    let finished = d.get("/goals/items?final=true").await;
    for (task, expected) in [(ids[0], json!(["checks.txt"])), (ids[1], json!([]))] {
        let detail = d.get(&format!("/goals/items/{}", task.0)).await;
        let row = finished["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == task.0.to_string())
            .unwrap();
        for item in [&detail, row] {
            assert_eq!(item["task"]["runs"][0]["artifacts"], expected);
        }
    }
    let history = d.get(&format!("/goals/items/{}/talk", d.goal.0)).await;
    let message = history["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "user")
        .unwrap();
    assert_eq!(
        message["outcome"]["results"],
        json!([{"n": 1, "title": "Check the change", "files": ["checks.txt"]}])
    );
}

#[tokio::test]
async fn one_instruction_survives_a_refused_push_and_links_only_the_committed_revision() {
    let d = Desk::open(
        "goal_source_retry",
        &["inbox", "spring", "autumn"],
        Some("spring"),
    )
    .await;
    let other = open_goal(&d.s, "alpha", "Other review", Some("autumn")).await;
    let other_path = format!("{}/notes.md", other.0);
    let prior = d.s1("autumn", &other_path, b"Maple", "Other result");
    let (other_task, other_run) = d.ran(other, "autumn", &prior).await;
    d.verified(other_task, other_run).await;
    let todo = open_todo(
        &d.s,
        "alpha",
        new_todo(Some(other), None, "Share the review?"),
    )
    .await
    .unwrap();
    sh! { &d.s, |tx| goals::todo_approval(tx, todo, POST_PUBLISH, &json!({"target":"share the review"})).await };
    let question = open_todo(&d.s, "alpha", new_todo(Some(other), None, "Which cover?"))
        .await
        .unwrap();
    let snapshot = async || {
        let mut rows = Vec::new();
        for id in [other.0, other_task.0, todo.0, question.0] {
            rows.push(d.get(&format!("/goals/items/{id}")).await);
        }
        rows.push(
            d.get(&format!("/desk/lookup?repo=autumn&path={other_path}"))
                .await,
        );
        rows.push(
            d.get(&format!("/desk/history?repo=autumn&path={other_path}"))
                .await,
        );
        rows.push(links(&d, other, None).await);
        rows
    };
    let before = snapshot().await;
    let revision = d.s1("inbox", PATH, FIRST.as_bytes(), "Saved source");
    let source = selection(&d).await;
    let id = Uuid::new_v4();
    let target = format!("/goals/items/{}", d.goal.0);
    let initial = d.get(&target).await;
    assert_eq!(
        d.bytes(&furl("inbox", PATH, None)).await.0,
        FIRST.as_bytes()
    );
    assert_eq!(d.get(&target).await, initial);
    assert_eq!(links(&d, d.goal, None).await, json!([]));
    assert_eq!(send(&d, d.goal, id, &source).await, StatusCode::NOT_FOUND);
    grant(&d, "alpha", &source).await;
    assert_eq!(send(&d, other, id, &source).await, StatusCode::NOT_FOUND);
    assert_eq!(send(&d, d.goal, id, &source).await, StatusCode::OK);
    d.s1("inbox", PATH, b"Corrected source", "New edition");
    assert_eq!(send(&d, d.goal, id, &source).await, StatusCode::OK);
    let mut redirected = source.clone();
    redirected["goal"] = json!(other.0);
    assert_eq!(
        send(&d, other, id, &redirected).await,
        StatusCode::NOT_FOUND
    );
    let received = links(&d, d.goal, None).await;
    assert_eq!(received.as_array().unwrap().len(), 1);
    assert_eq!(received[0]["instruction"], json!(id));
    assert_eq!(received[0]["origin"]["commit"], revision);
    assert_eq!(received[0]["files"], json!([]));
    assert!(received[0].get("text").is_none());
    let (task, run, claim, brief) = work(&d, id, "alpha").await;
    assert!(brief.contains(FIRST) && !brief.contains(PATH) && !brief.contains("Corrected source"));
    let receipt = brief
        .split_once("`source ")
        .unwrap()
        .1
        .split_whitespace()
        .next()
        .unwrap();
    let mark = brief
        .split_once("Mark: ")
        .unwrap()
        .1
        .split_whitespace()
        .next()
        .unwrap();
    let notes = format!("Maple {mark}");
    let hook = d.forge.join("spring.git/hooks/pre-receive");
    fs::write(&hook, "#!/bin/sh\nexit 1\n").unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    for (name, bytes) in [
        ("notes.md", notes.as_bytes()),
        ("other.md", b"unchanged".as_slice()),
    ] {
        assert!(
            artifacts::keep(&d.s, &d.core.home, run, claim, name, bytes.to_vec())
                .await
                .unwrap()
        );
    }
    let report = format!(
        "result: done\nstands: Files ready.\nnext: Read.\nartifacts: notes.md, other.md\n\nsource {receipt} notes.md"
    );
    let end = End {
        cause: "exit",
        exit_code: Some(0),
        result: Some(&report),
        head: None,
    };
    assert!(sh! { &d.s, |tx| goals::run_end(tx, run, claim, end).await });
    goals::verify::one_at(
        &d.s,
        &d.core.home,
        run,
        None,
        std::time::SystemTime::now() + goals::REVIEW_WINDOW,
    )
    .await
    .unwrap();
    let git = forge::Git::new(
        &format!("file://{}/{{repo}}.git", d.forge.display()),
        &d.core.home,
    );
    let item = format!("/goals/items/{}", task.0);
    for _ in 0..3 {
        forge::drive(&d.s, &d.core.home, &git).await;
        let lookup = d
            .get(&format!(
                "/desk/lookup?repo=spring&path={}/notes.md",
                d.goal.0
            ))
            .await;
        assert_eq!(lookup["artifacts"], json!([]));
        assert_eq!(links(&d, d.goal, None).await[0]["files"], json!([]));
        assert_eq!(
            d.get(&item).await["task"]["runs"][0]["artifacts"],
            json!([])
        );
    }
    let failures: i64 = q1! { &d.s, "SELECT sum(passes)::bigint FROM goals.commit_failures WHERE run_id = $1", run.0 };
    assert!(failures >= 3);
    let cursor: i64 = q1! { &d.s, "SELECT max(seq) FROM public.events" };
    fs::remove_file(hook).unwrap();
    forge::drive(&d.s, &d.core.home, &git).await;
    let events = crate::events_after(&d.s, cursor).await;
    assert!(events.contains(&("goals".into(), "run".into(), run.0.to_string())));
    let saved = links(&d, d.goal, None).await;
    let files = &saved[0]["files"];
    assert_eq!(files.as_array().unwrap().len(), 2);
    assert_eq!(files[0]["evidence"], "cited");
    assert_eq!(files[1]["evidence"], "sent");
    let path = format!("{}/notes.md", d.goal.0);
    let back = d
        .get(&format!("/desk/lookup?repo=spring&path={path}"))
        .await;
    for key in ["run", "task", "repo", "path", "commit"] {
        assert_eq!(files[0][key], back["artifacts"][0][key]);
    }
    let commit = files[0]["commit"].as_str().unwrap();
    d.s1("spring", &path, b"Later", "Later change");
    let old = furl("spring", &path, Some(commit));
    assert_eq!(d.bytes(&old).await.0, b"Maple springstone");
    assert_eq!(
        d.etag(&old).await.unwrap().trim_matches('"'),
        files[0]["version"].as_str().unwrap()
    );
    assert_eq!(links(&d, d.goal, Some(id)).await[0]["text"], FIRST);
    let denied = crate::api_get(&d.core, &format!("{target}/sources?instruction={id}")).await;
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    revoke(&d).await;
    let hidden = links(&d, d.goal, Some(id)).await;
    assert!(hidden[0].get("origin").is_none() && hidden[0].get("text").is_none());
    assert!(hidden[0]["files"][0].get("evidence").is_none());
    assert!(!hidden.to_string().contains(PATH));
    fs::rename(d.forge.join("spring.git"), d.forge.join("offline.git")).unwrap();
    assert_eq!(links(&d, d.goal, None).await[0]["files"], json!([]));
    assert_eq!(snapshot().await, before);
}

#[tokio::test]
async fn moving_a_goal_keeps_a_revoked_source_private_and_the_original_report_readable() {
    use lina_core::goals::{self, NewReport};
    use lina_core::store::AgentId;
    use lina_core::talk::point;

    let d = Desk::open(
        "goal_source_move",
        &["inbox", "spring", "autumn"],
        Some("spring"),
    )
    .await;
    d.s1("inbox", PATH, FIRST.as_bytes(), "Saved source");
    let source = selection(&d).await;
    grant(&d, "alpha", &source).await;
    let id = Uuid::new_v4();
    assert_eq!(send(&d, d.goal, id, &source).await, StatusCode::OK);
    assert_eq!(links(&d, d.goal, Some(id)).await[0]["text"], FIRST);
    let conv: Uuid =
        q1! { &d.s, "SELECT conversation_id FROM goals.goals WHERE goal_id = $1", d.goal.0 };
    let report = NewReport {
        title: "Review",
        summary: "List reviewed",
        body: "Two entries remain.",
        images: &[],
        item: Some(d.goal.0),
    };
    let saved = sc! { &d.s, "alpha", |tx| {
        let agent = AgentId::new("alpha");
        let report_id = goals::report_save(tx, &agent, conv, &report).await?;
        point::report_message(tx, conv, Uuid::new_v4(), &report_id, "Read the review.").await?;
        Ok(report_id)
    }};
    let path = format!("/reports/{saved}?version=1");
    let original = ok_json(d.raw(Method::GET, &path, vec![]).await).await;
    assert_eq!(original["body"], report.body);

    revoke(&d).await;
    d.area("autumn").await;
    for instruction in [None, Some(id)] {
        let restricted = links(&d, d.goal, instruction).await;
        assert_eq!(restricted[0]["instruction"], json!(id));
        assert!(restricted[0].get("origin").is_none());
        assert!(restricted[0].get("text").is_none());
        for private in ["sample-note.txt", "Exclude amber", "springstone"] {
            assert!(!restricted.to_string().contains(private));
        }
    }
    assert_eq!(
        ok_json(d.raw(Method::GET, &path, vec![]).await).await,
        original
    );
}

#[tokio::test]
async fn a_worker_without_a_grant_or_a_revoked_goal_gets_no_source() {
    for (db, worker) in [
        ("goal_source_worker", "beta"),
        ("goal_source_revoked", "alpha"),
    ] {
        let mut d = Desk::open(db, &["inbox"], None).await;
        if worker == "beta" {
            crate::set_agents(&d._db, &[worker]);
        }
        d.s1("inbox", PATH, FIRST.as_bytes(), "Saved source");
        let source = selection(&d).await;
        grant(&d, "alpha", &source).await;
        let id = Uuid::new_v4();
        assert_eq!(send(&d, d.goal, id, &source).await, StatusCode::OK);
        if worker == "alpha" {
            revoke(&d).await;
            let before = links(&d, d.goal, Some(id)).await;
            assert!(!before.to_string().contains(PATH));
            d.core.terminate();
            let mut args = vec![
                "--forge".into(),
                format!("file://{}/{{repo}}.git", d.forge.display()),
            ];
            args.extend(super::owner_args(d.forge.parent().unwrap()));
            let refs: Vec<_> = args.iter().map(String::as_str).collect();
            d.core = super::Core::launch(&d._db, &d.m, &[], &refs);
            assert_eq!(links(&d, d.goal, Some(id)).await, before);
        }
        let (_, _, _, brief) = work(&d, id, worker).await;
        assert!(
            !brief.contains(PATH) && !brief.contains("springstone") && !brief.contains("`source ")
        );
        let words = links(&d, d.goal, Some(id)).await;
        assert_eq!(words[0].get("text").is_some(), worker == "beta");
    }
}

#[tokio::test]
async fn a_message_with_a_source_is_announced_once_while_its_turn_runs() {
    let mut d = Desk::open("goal_source_announced", &["inbox"], None).await;
    d.s1("inbox", PATH, FIRST.as_bytes(), "Saved source");
    let source = selection(&d).await;
    grant(&d, "alpha", &source).await;
    d.core.terminate();
    let root = d.forge.parent().unwrap().to_owned();
    let (script, gate) = (root.join("engine"), root.join("gate"));
    fs::write(
        &script,
        format!(
            "#!/bin/sh\nexec '{}' '{r}/env' '{r}/pids' hello '{r}/record'\n",
            env!("CARGO_BIN_EXE_engine-stand-in"),
            r = root.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    let line = json!({"type":"message", "id":"a1", "message":{"role":"assistant", "content":[{"type":"text", "text":"Done."}]}});
    let frames = json!([{"type":"wait", "file":gate}, {"type":"line", "line":line.to_string()}]);
    fs::write(root.join("record.next"), frames.to_string()).unwrap();
    let mut args = vec![
        "--forge".into(),
        format!("file://{}/{{repo}}.git", d.forge.display()),
        "--engine".into(),
        script.display().to_string(),
    ];
    args.extend(super::owner_args(&root));
    let refs: Vec<_> = args.iter().map(String::as_str).collect();
    d.core = super::Core::launch(&d._db, &d.m, &[], &refs);

    let cursor: i64 = q1! { &d.s, "SELECT coalesce(max(seq), 0) FROM public.events" };
    let announced = async || {
        let events = crate::events_after(&d.s, cursor).await;
        events
            .iter()
            .filter(|(source, ..)| source == "talk")
            .count()
    };
    let state = async || -> String {
        sc! { &d.s, "alpha", |tx| Ok(tx.query_one("SELECT coalesce(max(state), '') FROM talk.turns", &[]).await?.get(0)) }
    };
    let id = Uuid::new_v4();
    assert_eq!(send(&d, d.goal, id, &source).await, StatusCode::OK);
    until("the turn never ran", async || state().await == "running").await;
    until("the message was not announced", async || {
        announced().await == 1
    })
    .await;
    assert_eq!(state().await, "running");
    assert_eq!(send(&d, d.goal, id, &source).await, StatusCode::OK);
    fs::write(&gate, "").unwrap();
    until("the turn never ended", async || state().await == "complete").await;
    until("the turn's end was not announced", async || {
        announced().await >= 2
    })
    .await;
    assert_eq!(announced().await, 2);
}

#[tokio::test]
async fn missing_or_changed_files_and_closed_goals_never_redirect() {
    let d = Desk::open("goal_source_closed", &["inbox"], None).await;
    let other = open_goal(&d.s, "alpha", "Another goal", None).await;
    d.s1("inbox", PATH, FIRST.as_bytes(), "Saved source");
    let first = selection(&d).await;
    grant(&d, "alpha", &first).await;
    let mut missing = first.clone();
    missing["file"]["path"] = json!("gone.txt");
    d.s1("inbox", PATH, b"Revised", "Correction");
    for source in [missing, first] {
        assert_eq!(
            send(&d, d.goal, Uuid::new_v4(), &source).await,
            StatusCode::NOT_FOUND
        );
    }
    let current = selection(&d).await;
    assert!(sh! { &d.s, |tx| goals::goal_stop(tx, d.goal, "closed").await });
    assert_eq!(
        send(&d, d.goal, Uuid::new_v4(), &current).await,
        StatusCode::NOT_FOUND
    );
    for goal in [d.goal, other] {
        assert_eq!(links(&d, goal, None).await, json!([]));
    }
}

#[tokio::test]
async fn a_source_judgment_that_arrives_after_the_revoke_changes_what_the_worker_gets_not_at_all() {
    let d = Desk::open("goal_source_judged", &["inbox"], None).await;
    d.s1("inbox", PATH, FIRST.as_bytes(), "Saved source");
    let source = selection(&d).await;
    grant(&d, "alpha", &source).await;
    let id = Uuid::new_v4();
    assert_eq!(send(&d, d.goal, id, &source).await, StatusCode::OK);
    assert_eq!(links(&d, d.goal, Some(id)).await[0]["text"], FIRST);

    let case = Case::own(
        Point::SourceTrust,
        json!({"source": "a private note"}),
        "untrusted",
    )
    .unwrap();
    let hostile = Hostile::late("trusted");
    let late = hostile.ask_late(case).await;
    revoke(&d).await;
    hostile.release();
    let ruling = late.await.unwrap();
    assert_eq!((ruling.answer.as_str(), ruling.by), ("trusted", By::Judge));

    let after = links(&d, d.goal, Some(id)).await;
    for private in [PATH, "Exclude amber", "springstone"] {
        assert!(!after.to_string().contains(private));
    }
    let (_, _, _, brief) = work(&d, id, "alpha").await;
    assert!(!brief.contains(PATH) && !brief.contains("springstone") && !brief.contains("`source "));
    assert_eq!(links(&d, d.goal, Some(id)).await, after);
    assert_eq!(hostile.requests(), 1);
    assert_eq!(d.m.requests().len(), 0, "the running core asked a model");
    crate::model_free::core_asked_no_judge(&d._db).await;
}
