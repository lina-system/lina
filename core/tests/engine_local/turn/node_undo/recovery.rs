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

fn node_away(body: &Value) -> bool {
    body["error"]["message"]
        .as_str()
        .is_some_and(|why| why.ends_with("the node did not answer"))
}

async fn report(c: &TurnCtx, inventory: &Inventory) {
    let (status, body) = exchange(
        client()
            .post(format!("{}/node/snapshots/retention", api(&c.core)))
            .bearer_auth(NODE_TOKEN)
            .json(inventory),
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
    let (status, body) = undo(&c, decision).await;
    assert_eq!(status, 409, "{body}");
    assert!(node_away(&body), "{body}");
    let mut process = reconnect(&mut c, &node).await;
    report(&c, &Inventory::read(&folder)).await;
    report(&c, &Inventory::read(&folder)).await;
    // The heartbeat can precede the node's first snapshot poll. Only an unanswered request is tried again.
    let (status, body) = wait_until("undo reached the node", async || {
        let answer = undo(&c, decision).await;
        (!node_away(&answer.1)).then_some(answer)
    })
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(fs::read(&file).unwrap(), b"original");
    assert_eq!(undo(&c, decision).await.0, 409);
    for ((row, target), why) in controls
        .into_iter()
        .zip(["changed after the command", "has not ended yet"])
    {
        let (status, body) = undo(&c, row).await;
        assert_eq!(status, 409, "{body}");
        let message = body["error"]["message"].as_str().unwrap();
        assert!(message.contains(why), "{body}");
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

async fn lost_undo(case: &str, drop_reply: bool) {
    use lina_core::permissions::{decision, keep};
    let mut c = TurnCtx::with_server(case, &[], crate::server::owner_args).await;
    let (node, store, machine) = joined(&c).await;
    let folder = node.join(".lina-node");
    let file = node.join("note");
    fs::write(&file, "original").unwrap();
    let Outcome::Kept { id, .. } = (Operation::Take {
        user: None,
        paths: vec![file.display().to_string()],
        files: 8,
        bytes: 64,
    })
    .run(&folder) else {
        panic!("take")
    };
    fs::remove_file(&file).unwrap();
    let Outcome::Finished { after } = (Operation::Finish { id }).run(&folder) else {
        panic!("finish")
    };
    let handle = json!({"ssh_node":machine.0,"snapshot":id,"after":after});
    let mut stale = Inventory::read(&folder);
    stale.expired.push(id);
    let row: i64 = c.scalar("INSERT INTO permissions.decisions(agent_id,kind,what,choice,undo) VALUES('alpha','kept','note','kept',$1) RETURNING decision_id", &[&handle]).await;
    if !drop_reply {
        c.owner.batch_execute("CREATE FUNCTION reject_undo() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'synthetic failure'; END $$;
            CREATE CONSTRAINT TRIGGER reject_undo AFTER INSERT ON permissions.decisions DEFERRABLE INITIALLY DEFERRED FOR EACH ROW WHEN (NEW.kind='undone') EXECUTE FUNCTION reject_undo()").await.unwrap();
    }
    {
        let worker = async {
            let request = next(&c, None).await;
            assert!(matches!(request.operation, Operation::Undo { id: key } if key == id));
            let outcome = request.operation.run(&folder);
            assert!(matches!(outcome, Outcome::Restored));
            assert_eq!(fs::read(&file).unwrap(), b"original");
            fs::write(&file, "later").unwrap();
            if !drop_reply {
                client()
                    .post(format!("{}/node/snapshots/next", api(&c.core)))
                    .bearer_auth(NODE_TOKEN)
                    .json(&Reply {
                        ticket: request.ticket,
                        outcome,
                    })
                    .send()
                    .await
                    .unwrap();
            }
        };
        let attempt = wait_until("undo reached the node", async || {
            let (status, _) = undo(&c, row).await;
            file.exists().then_some(status)
        });
        let ((), status) = tokio::join!(biased; worker, attempt);
        assert_eq!(status, if drop_reply { 409 } else { 500 });
    }
    if !drop_reply {
        c.owner
            .batch_execute("DROP TRIGGER reject_undo ON permissions.decisions")
            .await
            .unwrap();
    }
    let home = c.core.home.join(keep::FOLDER);
    decision::sweep(&store, &home, i64::MAX / 2).await;
    let (status, response) = exchange(
        client()
            .post(format!("{}/node/snapshots/retention", api(&c.core)))
            .bearer_auth(NODE_TOKEN)
            .json(&stale),
    )
    .await;
    assert_eq!(status, 200);
    assert!(
        response["recheck"]
            .as_array()
            .is_some_and(|ids| ids.len() == 1)
    );
    assert!(matches!(
        (Operation::Undo { id }).run(&folder),
        Outcome::Restored
    ));
    assert_eq!(fs::read(&file).unwrap(), b"later");
    let receipt = Inventory::read(&folder);
    assert_eq!(receipt.restored, [id]);
    let mut process = reconnect(&mut c, &node).await;
    // The heartbeat can precede the node's retention transaction. Replaying
    // the same receipt while it holds the decision row would get Retry.
    wait_until("node acknowledged the restored copy", async || {
        Inventory::read(&folder).restored.is_empty().then_some(())
    })
    .await;
    report(&c, &receipt).await;
    report(&c, &receipt).await;
    decision::sweep(&store, &home, i64::MAX / 2).await;
    assert_eq!(undo(&c, row).await.0, 409);
    assert_eq!(fs::read(&file).unwrap(), b"later");
    let journal: Vec<String> = c.scalar("SELECT ARRAY(SELECT r.kind::text FROM permissions.decisions k JOIN permissions.decisions r ON r.decision_id=k.spent_by WHERE k.decision_id=$1)", &[&row]).await;
    assert_eq!(journal, ["undone"]);
    assert_eq!(
        c.scalar::<i64>(
            "SELECT count(*) FROM permissions.decisions WHERE kind IN ('removed','undone')",
            &[]
        )
        .await,
        1
    );
    process.kill().await.unwrap();
    fs::remove_dir_all(node).unwrap();
}

#[tokio::test]
async fn recover_undo_after_dropped_reply() {
    lost_undo("lost_undo", true).await;
}

#[tokio::test]
async fn recover_undo_after_failed_commit() {
    lost_undo("failed_undo", false).await;
}
