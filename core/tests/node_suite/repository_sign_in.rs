//! A stored task whose repository address carries a sign-in (lina#2733). Every sign-in here is made up.

use super::*;

const SIGN_IN: &str = "made-up-sign-in";

/// Git takes the query for a part of the folder's name, so the clone works and needs no network.
fn signed_in_origin(h: &Harness) -> String {
    let named = h.scratch.0.join(format!("origin.git?token={SIGN_IN}"));
    fs::rename(lina_node::origin(&h.scratch.0), &named).unwrap();
    format!("file://{}", named.display())
}

fn code(repo: String, brief: &str) -> TaskOpts<'_> {
    TaskOpts {
        kind: TaskKind::Code { repo, base: None },
        brief,
        ..Default::default()
    }
}

/// The files at and below `at` that hold the sign-in.
fn holding(at: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in fs::read_dir(at).unwrap().map(Result::unwrap) {
        let (path, kind) = (entry.path(), entry.file_type().unwrap());
        if kind.is_dir() {
            found.extend(holding(&path));
        } else if kind.is_file()
            && fs::read(&path)
                .unwrap()
                .windows(SIGN_IN.len())
                .any(|part| part == SIGN_IN.as_bytes())
        {
            found.push(path);
        }
    }
    found.sort();
    found
}

#[tokio::test]
async fn a_stored_task_with_a_sign_in_in_its_address_ends_and_leaves_none_of_it_on_the_node() {
    let mut h = Harness::with_args("signed_in", &["--lease", LEASE]).await;
    let (machine, token) = h.join("worker").await;
    let brief = "printf 'result: done\\nstands: It ran.\\nnext: Read it.\\n' > RESULT.md";
    let (_, task, run) = h.queue_one("work", code(signed_in_origin(&h), brief)).await;
    let mut node = h.runner("node", &token, 1, &[]);
    let (state, cause) = eventually("the run did not end", async || {
        let (state, cause, ..) = run_info(&h.store, run).await;
        let ended = !["queued", "running", "checking"].contains(&state.as_str());
        ended.then_some((state, cause))
    })
    .await;
    h.polls(machine, 2).await;
    let said = node.stopped().await.join("\n");

    assert_eq!(
        holding(&h.dir("node")),
        Vec::<PathBuf>::new(),
        "the node wrote the sign-in down"
    );
    assert_eq!(state, "unverified", "{cause}");
    assert!(cause.contains("sign the node in to Git"), "{cause}");
    let folder = h.task_dir("node", task);
    assert!(!folder.join("brief.md").exists() && !folder.join("work").exists());
    let log = fs::read_to_string(folder.join("log.txt")).unwrap();
    assert!(log.contains("sign the node in to Git"), "{log}");
    let offered: (i64, i64) = h
        .shared(async |tx| {
            let sql =
                "SELECT count(*), max(claim_generation)::bigint FROM goals.runs WHERE task_id = $1";
            let row = tx.query_one(sql, &[&task.0]).await?;
            Ok((row.get(0), row.get(1)))
        })
        .await;
    assert_eq!(offered, (1, 1), "the run was offered again");
    let core = h.core.stop_reading().join("\n");
    for (whose, text) in [("cause", &cause), ("node", &said), ("core", &core)] {
        assert!(!text.contains(SIGN_IN), "{whose}: {text}");
    }
}

/// The node refuses the address of a run that waited at a usage limit since before the change as well.
#[tokio::test]
async fn a_run_that_started_before_ends_too_once_its_node_refuses_the_address() {
    let h = Harness::new("signed_in_again").await;
    let (_, token) = h.join("worker").await;
    let node = h.scripted(&token);
    let address = format!("https://someone:{SIGN_IN}@example.invalid/owner/name.git");
    let (_, _, run) = h.queue_one("work", code(address, "work")).await;
    let poll = async |body: Value| -> Value {
        let sent = node.client.post(format!("{}/poll", node.base));
        let answer = sent.bearer_auth(&node.token).json(&body).send().await;
        answer
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap()
    };
    let offer = poll(
        json!({"build": lina_core::VERSION, "room": 1, "tools": ["claude"],
        "claims": [], "facts": facts()}),
    )
    .await;
    let given = &offer["prepare"];
    assert_eq!(given["run"], json!(run.0), "set-up: {offer}");
    h.shared(async |tx| {
        let sql = "UPDATE goals.runs SET started_runtime = '{}' WHERE run_id = $1";
        Ok(tx.execute(sql, &[&run.0]).await?)
    })
    .await;

    poll(json!({"checkout_failed": {"run": given["run"], "claim": given["claim"]}})).await;

    let (state, cause, ..) = run_info(&h.store, run).await;
    assert_eq!(state, "unverified", "the node's answer did not end the run");
    assert!(cause.contains("sign the node in to Git"), "{cause}");
    assert!(!cause.contains(SIGN_IN), "{cause}");
}
