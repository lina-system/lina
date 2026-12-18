use super::*;
use lina_core::nodes::copies::{Reply, Request};
use lina_core::permissions::keep::remote::{Inventory, Operation, Outcome};

async fn next(c: &TurnCtx, reply: Option<Reply>) -> Request {
    let (status, body) = exchange(
        client()
            .post(format!("{}/node/snapshots/next", api(&c.core)))
            .bearer_auth(NODE_TOKEN)
            .json(&reply),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    serde_json::from_value(body).unwrap()
}

async fn reconnect(c: &mut TurnCtx, node: &Path) -> tokio::process::Child {
    c.core.terminate();
    let args = crate::server::owner_args(&c.stand_in.home);
    c.core = c.stand_in.core(
        &c.database,
        &c.magpie,
        &args.iter().map(String::as_str).collect::<Vec<_>>(),
    );
    let folder = node.join(".lina-node");
    let address = api(&c.core).strip_suffix("/api/lina").unwrap();
    fs::write(
        folder.join("state.json"),
        json!({"core":address,"token":NODE_TOKEN,"room":1}).to_string(),
    )
    .unwrap();
    let process = start_node(node, 1024);
    wait_until("node reconnected", async || {
        c.scalar::<bool>("SELECT seen_at IS NOT NULL FROM public.nodes", &[])
            .await
            .then_some(())
    })
    .await;
    process
}

async fn undo(c: &TurnCtx, decision: i64) -> (u16, Value) {
    exchange(
        client()
            .post(format!("{}/decisions/{decision}/undo", api(&c.core)))
            .header("x-forwarded-for", crate::server::OWNER_ADDRESS),
    )
    .await
}

async fn report(c: &TurnCtx, folder: &Path) {
    let (status, body) = exchange(
        client()
            .post(format!("{}/node/snapshots/retention", api(&c.core)))
            .bearer_auth(NODE_TOKEN)
            .json(&Inventory::read(folder)),
    )
    .await;
    assert_eq!((status, body), (200, json!("fit")));
}

async fn lost_finish(case: &str, drop_reply: bool) {
    let mut c = TurnCtx::with_server(case, &[], crate::server::owner_args).await;
    let (node, _store, machine) = joined(&c).await;
    let folder = node.join(".lina-node");
    let file = node.join("note");
    fs::write(&file, "original").unwrap();
    if !drop_reply {
        c.owner
            .batch_execute(
                "CREATE SEQUENCE failures; GRANT USAGE ON SEQUENCE failures TO lina_app;
            CREATE FUNCTION fail_settle() RETURNS trigger LANGUAGE plpgsql AS $$
            BEGIN PERFORM nextval('failures'); RAISE EXCEPTION 'synthetic failure'; END $$;
            CREATE CONSTRAINT TRIGGER fail_settle AFTER UPDATE ON permissions.decisions
            DEFERRABLE INITIALLY DEFERRED FOR EACH ROW WHEN (NEW.undo ? 'after')
            EXECUTE FUNCTION fail_settle()",
            )
            .await
            .unwrap();
    }
    let cmd = format!("ssh files.invalid 'rm -rf {}'", file.display());
    c.stand_in.next(&[
        command("remove", &cmd),
        answer_frame("answer", None, "Done."),
    ]);
    let worker = async {
        let take = next(&c, None).await;
        let outcome = take.operation.run(&folder);
        assert!(matches!(outcome, Outcome::Kept { .. }));
        let finish = next(
            &c,
            Some(Reply {
                ticket: take.ticket,
                outcome,
            }),
        )
        .await;
        assert!(matches!(finish.operation, Operation::Finish { .. }));
        fs::remove_file(&file).unwrap();
        let outcome = finish.operation.run(&folder);
        assert!(matches!(outcome, Outcome::Finished { .. }));
        if !drop_reply {
            let reply = Reply {
                ticket: finish.ticket,
                outcome,
            };
            client()
                .post(format!("{}/node/snapshots/next", api(&c.core)))
                .bearer_auth(NODE_TOKEN)
                .json(&reply)
                .send()
                .await
                .unwrap();
        }
    };
    tokio::join!(biased; worker, c.post("Remove the note."));
    if !drop_reply {
        assert!(
            c.scalar::<bool>("SELECT is_called FROM failures", &[])
                .await
        );
        c.owner
            .batch_execute("DROP TRIGGER fail_settle ON permissions.decisions")
            .await
            .unwrap();
    }
    let decision: i64 = c.scalar("SELECT decision_id FROM permissions.decisions WHERE kind='kept' AND NOT undo ? 'after'", &[]).await;
    let mut controls = Vec::new();
    for name in ["edited", "unfinished"] {
        let target = node.join(name);
        fs::write(&target, "before").unwrap();
        let Outcome::Kept { id, .. } = (Operation::Take {
            user: None,
            paths: vec![target.display().to_string()],
            files: 8,
            bytes: 64,
        })
        .run(&folder) else {
            panic!("take")
        };
        fs::remove_file(&target).unwrap();
        if name == "edited" {
            assert!(matches!(
                (Operation::Finish { id }).run(&folder),
                Outcome::Finished { .. }
            ));
        }
        fs::write(&target, "later").unwrap();
        let handle = json!({"ssh_node":machine.0,"snapshot":id});
        let row: i64 = c.scalar("INSERT INTO permissions.decisions(agent_id,kind,what,choice,undo) VALUES('alpha','kept',$1,'kept',$2) RETURNING decision_id", &[&name,&handle]).await;
        controls.push((row, target));
    }
    let mut process = reconnect(&mut c, &node).await;
    report(&c, &folder).await;
    report(&c, &folder).await;
    let (status, body) = undo(&c, decision).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(fs::read(&file).unwrap(), b"original");
    assert_eq!(undo(&c, decision).await.0, 409);
    for (row, target) in controls {
        assert_eq!(undo(&c, row).await.0, 409);
        assert_eq!(fs::read(target).unwrap(), b"later");
    }
    process.kill().await.unwrap();
    fs::remove_dir_all(node).unwrap();
}

#[tokio::test]
async fn recover_finish_after_dropped_reply() {
    lost_finish("lost_finish", true).await;
}

#[tokio::test]
async fn recover_finish_after_failed_commit() {
    lost_finish("failed_settle", false).await;
}
