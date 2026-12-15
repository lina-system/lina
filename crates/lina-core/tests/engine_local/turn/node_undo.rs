use super::*;
use lina_core::{
    nodes,
    store::{AgentId, Store},
};

#[tokio::test]
async fn joined_node_holds_the_copy_and_refuses_to_replace_a_later_edit() {
    let c = TurnCtx::with_server("node_undo", &[], crate::server::owner_args).await;
    let node = fs::canonicalize(std::env::temp_dir())
        .unwrap()
        .join(format!("lina-node-undo-{}", Uuid::new_v4()));
    fs::create_dir(&node).unwrap();
    let folder = node.join(".lina-node");
    fs::create_dir(&folder).unwrap();
    let store = Store::connect(&c.database.app_dsn(), 2).await.unwrap();
    let token = "test-only-node-undo";
    let machine = store
        .shared(async |tx| {
            nodes::machine_invite(
                tx,
                "files.invalid",
                &AgentId::new("alpha"),
                "join-files",
                Duration::from_secs(600),
            )
            .await?;
            nodes::machine_join(tx, "join-files", token).await
        })
        .await
        .unwrap()
        .unwrap();
    let address = api(&c.core).strip_suffix("/api/lina").unwrap();
    assert!(address.starts_with("http://127.0.0.1:"));
    fs::write(
        folder.join("state.json"),
        json!({"core":address,"token":token,"room":1}).to_string(),
    )
    .unwrap();
    let unauthenticated = client()
        .post(format!("{}/node/snapshots/next", api(&c.core)))
        .json(&Value::Null)
        .send()
        .await
        .unwrap();
    assert_eq!(unauthenticated.status(), 401);
    let mut process = tokio::process::Command::new(env!("CARGO_BIN_EXE_lina-node"))
        .arg("run")
        .arg(&folder)
        .arg("--os-only")
        .env("HOME", &node)
        .env("PATH", "/usr/bin:/bin")
        .env("LINA_KEEP_MOST_BYTES", "16")
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    wait_until("joined node polled", async || {
        c.scalar::<bool>(
            "SELECT seen_at IS NOT NULL FROM public.nodes WHERE node_id=$1",
            &[&machine.0],
        )
        .await
        .then_some(())
    })
    .await;
    for (name, remove) in [("old", true), ("edited", false)] {
        let file = node.join(name);
        fs::write(&file, "original").unwrap();
        let cmd = if remove {
            format!("ssh files.invalid 'rm -rf ~/{name}'")
        } else {
            format!("ssh files.invalid 'echo next > ~/{name}'")
        };
        let done = node.join(format!("done-{name}"));
        c.stand_in.next(&[
            command(name, &cmd),
            json!({"type":"wait","for":"verdict"}),
            json!({"type":"wait","file":done}),
            answer_frame(&format!("answer-{name}"), None, "Done."),
        ]);
        let post = c.post(name);
        tokio::pin!(post);
        wait_talking(
            &mut post,
            || c.of("verdict").iter().any(|v| v["id"] == name),
            name,
        )
        .await;
        {
            let verdict = c.answer(name);
            if verdict["verdict"] == "allow" {
                if remove {
                    fs::remove_file(&file).unwrap();
                } else {
                    fs::write(&file, "next").unwrap();
                }
            }
            fs::write(done, []).unwrap();
            assert_eq!(verdict["verdict"], "allow", "{verdict}");
        }
        post.await;
        let decision: i64 = c.scalar(
            "SELECT decision_id FROM permissions.decisions WHERE what=$1 AND kind='kept' AND undo ? 'after' AND undo->>'ssh_node'=$2",
            &[&cmd, &machine.0.to_string()]
        ).await;
        if !remove {
            fs::write(&file, "later").unwrap();
        }
        let (status, body) = exchange(
            client()
                .post(format!("{}/decisions/{decision}/undo", api(&c.core)))
                .header("x-forwarded-for", crate::server::OWNER_ADDRESS),
        )
        .await;
        assert_eq!(status, if remove { 200 } else { 409 }, "{body}");
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            if remove { "original" } else { "later" }
        );
        if !remove {
            assert!(body.to_string().contains("edited"), "{body}");
        }
    }
    assert!(c.on_person().await.is_empty());
    fs::write(node.join("large"), [1; 32]).unwrap();
    for (name, cmd) in [
        ("large", "ssh files.invalid 'rm -rf ~/large'"),
        ("missing", "ssh missing.invalid 'echo next > ~/edited'"),
        ("away", "ssh files.invalid 'rm -rf ~/edited'"),
    ] {
        if name == "away" {
            process.kill().await.unwrap();
        }
        c.stand_in.next(&[
            command(name, cmd),
            answer_frame(&format!("answer-{name}"), None, "Waiting."),
        ]);
        c.post(name).await;
        assert_card(&c.stand_in, name);
    }
    fs::remove_dir_all(&node).unwrap();
    let cards = c.on_person().await;
    assert_eq!(cards.len(), 3, "{cards:?}");
    assert!(
        cards
            .iter()
            .all(|row| row["todo"]["approval"]["code"] == "unkept")
    );
}
