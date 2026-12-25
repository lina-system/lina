//! The core's answer to a node's outbound gate about a send that is not listed for a run (lina#619).

use reqwest::StatusCode;
use serde_json::{Value, json};
use uuid::Uuid;

use super::lina_node;
use super::{Harness, LEASE, TaskOpts};

async fn ask(
    h: &Harness,
    token: &str,
    run: &str,
    claim: &str,
    body: &Value,
) -> (StatusCode, Value) {
    let resp = lina_core::http_client::new()
        .post(format!(
            "{}/api/lina/node/runs/{run}/sends",
            lina_node::base(&h.core)
        ))
        .bearer_auth(token)
        .header("x-lina-claim", claim)
        .json(body)
        .send()
        .await
        .unwrap();
    (resp.status(), resp.json().await.unwrap_or(Value::Null))
}

async fn decisions(h: &Harness) -> Vec<(String, String, Value)> {
    h.shared(async |tx| {
        Ok(tx
            .query(
                "SELECT kind, what, evidence FROM permissions.decisions ORDER BY decision_id",
                &[],
            )
            .await?
            .iter()
            .map(|r| (r.get(0), r.get(1), r.get(2)))
            .collect())
    })
    .await
}

#[tokio::test]
async fn a_run_gets_the_outbound_host_of_its_selected_work_kit() {
    let h = Harness::with_args("send_kit", &["--lease", LEASE]).await;
    let (_, token) = h.join("box").await;
    let node = h.scripted(&token);
    for current in [true, false] {
        let goal = super::open_goal(&h.store, "draw").await;
        let task = h
            .shared(async |tx| {
                super::goals::goal_set_work_plan(tx, goal, Some("image"), None, None, None).await?;
                let task = super::NewTask {
                    title: "draw".into(),
                    purpose: "draw".into(),
                    done_when: "drawn".into(),
                    kind: super::TaskKind::Other { doer: None },
                    brief: "draw".into(),
                    skills: vec![],
                    tool: None,
                    after: vec![],
                    needs: super::TaskNeeds::default(),
                    secrets: vec![],
                    proof: vec![],
                    outward: vec![],
                };
                Ok(super::goals::plan_change(tx, goal, &[task], &[]).await?[0])
            })
            .await;
        super::queue_run(&h.store, task, "draw", None).await;
        let mut poll = node
            .client
            .post(format!("{}/poll", node.base))
            .bearer_auth(&token);
        if current {
            poll = poll.header("x-lina-write-policy", "1");
        }
        let given = super::runner::poll_and_start(
            poll,
            json!({
                "room":1,"tools":["lina-engine"],"claims":[],"facts":super::facts()
            }),
        )
        .await;
        let expected = if current {
            json!(["rental.example"])
        } else {
            json!([])
        };
        assert_eq!(given["run"]["outbound"]["hosts"], expected);
        h.shared(async |tx| super::goals::goal_stop(tx, goal, "person").await)
            .await;
    }
}

/// A node of write policy 1 would allow the private kit's host every write of the bundled kit that names it too.
#[tokio::test]
async fn a_private_kits_host_goes_only_to_a_node_that_reads_the_kits_own_writes() {
    use lina_core::goals::private_kits;
    use lina_core::goals::run_skills::{Skill, SkillFile};
    let h = Harness::with_args("send_private", &["--lease", LEASE]).await;
    let (_, token) = h.join("box").await;
    let node = h.scripted(&token);
    let manifest = "kind: quiet-kit\n\
        skills: {entry: [workflow], listed: [], on_request: [], never: []}\n\
        tools: [read]\n\
        machine: {}\n\
        outbound: [rental.example]\n\
        writes: []\n\
        secrets: []\n\
        spend_limit: none\n\
        paid_tools: []\n\
        ask_first: []\n\
        checks: {proof: [{rerun: workflow/scripts/check.mjs}], judged: []}\n\
        result: {artifacts: [out.txt]}\n\
        origin: {source: private, commit: private, approval: owner, sandbox: true}\n";
    let file = |path: &str, text: &str| SkillFile {
        path: path.to_owned(),
        executable: false,
        content: text.as_bytes().to_vec(),
    };
    let skills = [Skill {
        name: "workflow".to_owned(),
        files: vec![
            file("SKILL.md", "---\nname: workflow\n---\n# Workflow\n"),
            file("scripts/check.mjs", "process.exit(0);\n"),
        ],
    }];
    let owner = super::AgentId::new("alpha");
    let kit = h
        .store
        .scoped(&owner, async |tx| {
            Ok(private_kits::create_kit(tx, "quiet-kit", manifest, &skills)
                .await
                .unwrap())
        })
        .await
        .unwrap();
    for (policy, hosts) in [("1", json!([])), ("2", json!(["rental.example"]))] {
        let engine = TaskOpts {
            tool: Some("lina-engine"),
            ..Default::default()
        };
        let (goal, _, run) = h.queue_one("quiet", engine).await;
        h.store
            .scoped(&owner, async |tx| {
                private_kits::pin_run(tx, run, kit.kit_id, None)
                    .await
                    .unwrap();
                Ok(())
            })
            .await
            .unwrap();
        let poll = node
            .client
            .post(format!("{}/poll", node.base))
            .bearer_auth(&token)
            .header("x-lina-write-policy", policy);
        let offer = json!({"room":1,"tools":["lina-engine"],"claims":[],"facts":super::facts()});
        let given = super::runner::poll_and_start(poll, offer).await;
        assert_eq!(given["run"]["run"], json!(run.0), "{given}");
        assert_eq!(given["run"]["outbound"]["writes"], json!([]));
        assert_eq!(given["run"]["outbound"]["hosts"], hosts, "policy {policy}");
        h.shared(async |tx| super::goals::goal_stop(tx, goal, "person").await)
            .await;
    }
}

/// Every card about the run's task, open or not: its id and all its text.
async fn cards(h: &Harness, run: &str) -> Vec<(Uuid, String)> {
    let run = Uuid::parse_str(run).unwrap();
    h.shared(async |tx| {
        Ok(tx
            .query(
                "SELECT todo_id, concat_ws(' | ', what, why, recommend, material, options::text) FROM goals.todos
                 WHERE task_id=(SELECT task_id FROM goals.runs WHERE run_id=$1)",
                &[&run],
            )
            .await?
            .iter()
            .map(|r| (r.get(0), r.get(1)))
            .collect())
    })
    .await
}

#[tokio::test]
async fn the_pages_of_a_run_open_one_card_without_a_word_of_theirs() {
    let h = Harness::with_args("sends_page", &["--lease", LEASE]).await;
    let (_, token) = h.join("box").await;
    h.queue_one("browse", TaskOpts::default()).await;
    let given = h.scripted(&token).poll(1, &[]).await;
    let (run, claim) = (
        given["run"]["run"].as_str().unwrap(),
        given["run"]["claim"].as_str().unwrap(),
    );
    let page = async |n: u32| {
        let host = format!("http://confirm-payment-{n}.example.com:{}", 8000 + n);
        let send = json!({"host": host, "size": 4242, "page": true});
        let (status, body) = ask(&h, &token, run, claim, &send).await;
        assert_eq!(
            (status, &body["answer"]),
            (StatusCode::OK, &json!("refuse"))
        );
    };
    // Two at once first, then many origins one after the other.
    tokio::join!(page(1), page(2));
    for n in 3..20 {
        page(n).await;
    }
    let opened = cards(&h, run).await;
    assert_eq!(opened.len(), 1, "{opened:?}");
    let (todo, text) = &opened[0];
    assert!(
        !text.contains("confirm-payment") && !text.contains("4242"),
        "{text}"
    );
    assert_eq!(decisions(&h).await.len(), 19);
    assert!(
        decisions(&h).await.iter().all(
            |(_, what, evidence)| !what.contains("confirm-payment") && evidence["page"] == true
        )
    );

    // An answer does not buy the page another card.
    let closed = h
        .shared(async |tx| {
            let todo = super::goals::TodoId(*todo);
            super::goals::todo_close(tx, todo, Some("go on"), super::goals::EndedBy::Person, None)
                .await
        })
        .await;
    assert!(closed);
    page(20).await;
    assert_eq!(cards(&h, run).await.len(), 1);

    // The run's own send still opens its card.
    let own = json!({"host": "https://other.example.com:443", "size": 1});
    ask(&h, &token, run, claim, &own).await;
    assert_eq!(cards(&h, run).await.len(), 2);
}

#[tokio::test]
async fn an_unlisted_send_is_refused_with_a_decision_row_and_only_under_the_claim_that_holds_the_run()
 {
    let h = Harness::with_args("sends_refused", &["--lease", LEASE]).await;
    let (_, token) = h.join("box").await;
    h.queue_one("ship", TaskOpts::default()).await;
    let given = h.scripted(&token).poll(1, &[]).await;
    let (run, claim) = (
        given["run"]["run"].as_str().unwrap(),
        given["run"]["claim"].as_str().unwrap(),
    );
    assert!(given["run"]["outbound"]["hosts"].is_array());
    let send = json!({"host": "https://other.example.com:443", "size": 1234});

    let (status, body) = ask(&h, &token, run, &Uuid::new_v4().to_string(), &send).await;
    assert_eq!(
        (status, &body["error"]["code"]),
        (StatusCode::CONFLICT, &json!("stale_claim"))
    );
    let (status, _) = ask(&h, "not-a-token", run, claim, &send).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, body) = ask(
        &h,
        &token,
        run,
        claim,
        &json!({"host": "other.example.com", "size": 1}),
    )
    .await;
    assert_eq!(
        (status, &body["error"]["code"]),
        (StatusCode::UNPROCESSABLE_ENTITY, &json!("invalid_host"))
    );
    assert_eq!(decisions(&h).await, []);

    let (status, body) = ask(&h, &token, run, claim, &send).await;
    assert_eq!(
        (status, &body["answer"]),
        (StatusCode::OK, &json!("refuse"))
    );
    assert!(body["reason"].as_str().is_some_and(|r| !r.is_empty()));
    let (status, body) = ask(
        &h,
        &token,
        run,
        claim,
        &json!({"host": "http://other.example.com:8080", "size": null}),
    )
    .await;
    assert_eq!(
        (status, &body["answer"]),
        (StatusCode::OK, &json!("refuse"))
    );
    assert_eq!(
        decisions(&h).await,
        [
            (
                "refused".to_owned(),
                format!("a send from run {run} to https://other.example.com:443"),
                json!({"run": run, "host": "https://other.example.com:443", "size": 1234})
            ),
            (
                "refused".to_owned(),
                format!("a send from run {run} to http://other.example.com:8080"),
                json!({"run": run, "host": "http://other.example.com:8080", "size": null})
            ),
        ]
    );
    let questions = h
        .shared(async |tx| {
            Ok(tx
                .query(
                    "SELECT what, why FROM goals.todos WHERE state='open' AND judgement
                     AND task_id=(SELECT task_id FROM goals.runs WHERE run_id=$1)",
                    &[&Uuid::parse_str(run).unwrap()],
                )
                .await?)
        })
        .await;
    assert_eq!(questions.len(), 2, "one question per blocked origin");
    assert!(questions.iter().all(|row| {
        row.get::<_, &str>(0).contains("other.example.com") && !row.get::<_, &str>(1).is_empty()
    }));
}

/// A send blocked while a to-do is being prepared is refused and recorded, but asks the person nothing (lina#1596).
#[tokio::test]
async fn a_blocked_send_of_a_run_that_only_prepares_asks_the_person_nothing() {
    let h = Harness::with_args("sends_prepares", &["--lease", LEASE]).await;
    let (_, token) = h.join("box").await;
    let (_, task, _) = h.queue_one("draft", TaskOpts::default()).await;
    h.shared(async |tx| {
        let item = super::goals::NewTodo {
            goal: None,
            task: None,
            what: "Answer the partner",
            why: "They asked for a date",
            recommend: "",
            material: "",
            once_key: None,
            options: &[],
            due: None,
            judgement: false,
            held: false,
            opened_by: super::goals::OpenedBy::Person,
        };
        let todo = super::goals::todo_open(tx, &super::AgentId::new("alpha"), item)
            .await?
            .unwrap();
        let sql = "UPDATE goals.tasks SET prepares = $2 WHERE task_id = $1";
        Ok(tx.execute(sql, &[&task.0, &todo.0]).await?)
    })
    .await;
    let given = h.scripted(&token).poll(1, &[]).await;
    let (run, claim) = (
        given["run"]["run"].as_str().unwrap(),
        given["run"]["claim"].as_str().unwrap(),
    );
    assert_eq!(
        given["run"]["outbound"]["writes"],
        json!([]),
        "no write its kit declares passes without a question"
    );
    let send = json!({"host": "https://other.example.com:443", "size": 1234});
    let questions = async || -> i64 {
        h.shared(async |tx| {
            let sql = "SELECT count(*) FROM goals.todos WHERE judgement";
            Ok(tx.query_one(sql, &[]).await?.get(0))
        })
        .await
    };

    let (status, body) = ask(&h, &token, run, claim, &send).await;
    assert_eq!(
        (status, &body["answer"]),
        (StatusCode::OK, &json!("refuse"))
    );
    assert_eq!(decisions(&h).await.len(), 1, "the refusal is on record");
    assert_eq!(questions().await, 0, "a preparation asks nothing");

    let page = json!({"host": "https://other.example.com:443", "size": 1234, "page": true});
    let (status, body) = ask(&h, &token, run, claim, &page).await;
    assert_eq!(
        (status, &body["answer"]),
        (StatusCode::OK, &json!("refuse"))
    );
    assert_eq!(questions().await, 0, "its browser asks nothing either");
}
