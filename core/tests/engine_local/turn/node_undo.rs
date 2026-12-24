use super::*;
use lina_core::{
    nodes,
    store::{AgentId, Store},
};

const NODE_TOKEN: &str = "test-only-node-undo";

#[path = "node_undo/recovery.rs"]
mod recovery;

async fn joined(c: &TurnCtx) -> (std::path::PathBuf, Store, nodes::MachineId) {
    let node = fs::canonicalize(std::env::temp_dir())
        .unwrap()
        .join(format!("lina-node-undo-{}", Uuid::new_v4()));
    fs::create_dir(&node).unwrap();
    let folder = node.join(".lina-node");
    fs::create_dir(&folder).unwrap();
    let store = Store::connect(&c.database.app_dsn(), 2).await.unwrap();
    let token = NODE_TOKEN;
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
    (node, store, machine)
}

fn start_node(node: &std::path::Path, limit: u64) -> tokio::process::Child {
    start_with_days(node, limit, "30")
}

fn start_with_days(node: &Path, limit: u64, days: &str) -> tokio::process::Child {
    let folder = node.join(".lina-node");
    tokio::process::Command::new(crate::support::sibling_bin("lina-node"))
        .arg("run")
        .arg(&folder)
        .arg("--os-only")
        .env("HOME", node)
        .env("LINA_KEEP_DAYS", days)
        .env("PATH", "/usr/bin:/bin")
        .env("LINA_KEEP_MOST_BYTES", "16")
        .env("LINA_KEEP_STORE_BYTES", limit.to_string())
        .kill_on_drop(true)
        .spawn()
        .unwrap()
}

/// Waits until the node's first heartbeat and its shell-proof poll are over. Both lock the node's row, and a retention
/// check that meets the lock answers `retry`.
async fn started(c: &TurnCtx, machine: &nodes::MachineId) {
    wait_until("node started", async || {
        c.scalar::<bool>(
            "SELECT seen_at IS NOT NULL AND (tools ? 'shell' OR failing ? 'shell') FROM public.nodes WHERE node_id=$1",
            &[&machine.0],
        )
        .await
        .then_some(())
    })
    .await;
}

/// Waits until the node itself waits for snapshot requests. Its heartbeat comes from another task and can be earlier.
/// The core keeps one waiting request per node and ends the older one with `null` when the next arrives, so `null` here
/// means that the node's request came after this one. The core also ends a request with `null` after 20 s, hence the
/// shorter limit.
async fn listening(c: &TurnCtx) {
    wait_until("node waits for snapshot requests", async || {
        let request = client()
            .post(format!("{}/node/snapshots/next", api(&c.core)))
            .bearer_auth(NODE_TOKEN)
            .json(&Value::Null);
        let ended = tokio::time::timeout(Duration::from_secs(10), exchange(request)).await;
        ended.ok().map(|got| assert_eq!(got, (200, Value::Null)))
    })
    .await;
}

#[tokio::test]
async fn interrupted_ssh_take_expires_once_and_preserves_shared_bytes() {
    use lina_core::permissions::keep::{
        self, Place,
        remote::{Inventory, Operation, Outcome},
    };
    let c = TurnCtx::with_server("interrupted_take", &[], crate::server::owner_args).await;
    let (node, _store, _) = joined(&c).await;
    let folder = node.join(".lina-node");
    let kept = folder.join(keep::FOLDER);
    let shared = node.join("shared");
    let exclusive = node.join("exclusive");
    fs::write(&shared, "shared").unwrap();
    fs::write(&exclusive, "old").unwrap();
    let Outcome::Kept { id: valid, .. } = (Operation::Take {
        user: None,
        paths: vec![shared.display().to_string()],
        files: 8,
        bytes: 64,
    })
    .run(&folder) else {
        panic!("take failed")
    };
    // Stop at the same manifest boundary as Take, before publishing the remote handle.
    let place = Place {
        workdir: &node,
        home: Some(&node),
        scratch: None,
        kept: &kept,
    };
    let id = keep::files(&[shared.clone(), exclusive], &place)
        .unwrap()
        .unwrap()
        .id;
    let saved = keep::stored(&kept, id);
    fs::remove_file(&shared).unwrap();
    assert!(matches!(
        (Operation::Finish { id: valid }).run(&folder),
        Outcome::Finished { .. }
    ));
    let report = async || {
        exchange(
            client()
                .post(format!("{}/node/snapshots/retention", api(&c.core)))
                .bearer_auth(NODE_TOKEN)
                .json(&Inventory::read(&folder)),
        )
        .await
    };
    assert_eq!(report().await, (200, json!("fit")));
    assert!(saved.exists());
    fs::File::open(&saved)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH)
        .unwrap();
    assert_eq!(report().await, (200, json!({"remove":id})));
    let removed = "SELECT count(*) FROM permissions.decisions WHERE kind='removed' AND evidence->>'snapshot'=$1";
    let key = id.to_string();
    assert_eq!(c.scalar::<i64>(removed, &[&key]).await, 1);
    assert!(saved.exists());
    assert_eq!(keep::store_size(&kept), 9);
    let mut process = start_node(&node, 64);
    wait_until("interrupted copy reclaimed on restart", async || {
        (!saved.exists() && keep::store_size(&kept) == 6).then_some(())
    })
    .await;
    process.kill().await.unwrap();
    assert_eq!(report().await, (200, json!("fit")));
    assert_eq!(c.scalar::<i64>(removed, &[&key]).await, 1);
    let manifest = keep::stored(&kept, valid);
    let contents = fs::read(&manifest).unwrap();
    assert!(matches!(
        (Operation::Undo { id: valid }).run(&folder),
        Outcome::Restored
    ));
    assert_eq!(fs::read(&shared).unwrap(), b"shared");
    assert_eq!(keep::store_size(&kept), 0);
    // A stop after publishing the undo receipt can leave the manifest behind.
    fs::write(&manifest, contents).unwrap();
    let inventory = Inventory::read(&folder);
    assert_eq!(inventory.restored, [valid]);
    assert!(inventory.snapshots.is_empty());
    inventory.acknowledge(&folder).unwrap();
    assert!(!manifest.exists());
    fs::remove_dir_all(node).unwrap();
}

#[tokio::test]
async fn joined_node_holds_the_copy_and_refuses_to_replace_a_later_edit() {
    let c = TurnCtx::with_server("node_undo", &[], crate::server::owner_args).await;
    let (node, store, machine) = joined(&c).await;
    let folder = node.join(".lina-node");
    let unauthenticated = client()
        .post(format!("{}/node/snapshots/next", api(&c.core)))
        .json(&Value::Null)
        .send()
        .await
        .unwrap();
    assert_eq!(unauthenticated.status(), 401);
    let start = || start_node(&node, 8);
    let mut process = start();
    listening(&c).await;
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
        let verdict: (String, String) = c
            .owner
            .query_one(
                "SELECT evidence->>'rule', evidence->>'call' FROM permissions.decisions WHERE decision_id=$1 AND evidence ? 'turn'",
                &[&decision],
            )
            .await
            .map(|row| (row.get(0), row.get(1)))
            .unwrap();
        assert_eq!(verdict, ("policy.kept.node".to_owned(), name.to_owned()));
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
    fs::write(node.join("over-store"), [2; 12]).unwrap();
    for (name, cmd) in [
        ("large", "ssh files.invalid 'rm -rf ~/large'"),
        ("over-store", "ssh files.invalid 'rm -rf ~/over-store'"),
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
    use lina_core::permissions::{decision, keep};
    let snapshot: Uuid = c.scalar("SELECT (undo->>'snapshot')::uuid FROM permissions.decisions WHERE undo ? 'ssh_node' AND spent_by IS NULL", &[]).await;
    let saved = keep::stored(&folder.join(keep::FOLDER), snapshot);
    assert!(saved.exists());
    let expired = i64::MAX / 2;
    for _ in 0..2 {
        decision::sweep(&store, &c.core.home.join(keep::FOLDER), expired).await;
    }
    let removals = "SELECT count(*) FROM permissions.decisions k JOIN permissions.decisions r ON r.decision_id=k.spent_by WHERE k.undo->>'snapshot'=$1 AND r.kind='removed'";
    assert_eq!(c.scalar::<i64>(removals, &[&snapshot.to_string()]).await, 1);
    assert!(saved.exists());
    let mut restarted = start();
    wait_until("idle node collected its expired copy", async || {
        (!saved.exists()).then_some(())
    })
    .await;
    restarted.kill().await.unwrap();
    assert_eq!(fs::read_to_string(node.join("edited")).unwrap(), "later");
    assert_eq!(c.scalar::<i64>(removals, &[&snapshot.to_string()]).await, 1);
    fs::remove_dir_all(&node).unwrap();
    let cards = c.on_person().await;
    assert_eq!(cards.len(), 4, "{cards:?}");
    assert!(
        cards
            .iter()
            .all(|row| row["todo"]["approval"]["code"] == "unkept")
    );
}

#[tokio::test]
async fn ssh_retention_rechecks_the_store_and_waits_for_a_committed_removal() {
    use lina_core::permissions::keep::{
        self,
        remote::{Inventory, Operation, Outcome},
    };
    let c = TurnCtx::with_env(
        "ssh_retention",
        &[],
        crate::server::owner_args,
        &[("LINA_KEEP_DAYS", "1")],
    )
    .await;
    let (node, _store, machine) = joined(&c).await;
    let folder = node.join(".lina-node");
    let kept = folder.join(keep::FOLDER);
    let url = format!("{}/node/snapshots/retention", api(&c.core));
    let check = async |inventory: &Inventory| {
        exchange(client().post(&url).bearer_auth(NODE_TOKEN).json(inventory)).await
    };
    let mut copies = Vec::new();
    for (name, text) in [
        ("first", "shared"),
        ("second", "unique"),
        ("third", "shared"),
        ("last", "fourth"),
    ] {
        let file = node.join(name);
        fs::write(&file, text).unwrap();
        let Outcome::Kept { id, .. } = (Operation::Take {
            user: None,
            paths: vec![file.display().to_string()],
            files: 8,
            bytes: 64,
        })
        .run(&folder) else {
            panic!("take {name}")
        };
        fs::remove_file(&file).unwrap();
        let Outcome::Finished { after } = (Operation::Finish { id }).run(&folder) else {
            panic!("finish {name}")
        };
        let undo = json!({"ssh_node":machine.0,"snapshot":id,"after":after});
        if name == "first" {
            fs::File::open(keep::stored(&kept, id))
                .unwrap()
                .set_modified(std::time::SystemTime::now() - Duration::from_secs(2 * 86_400))
                .unwrap();
            c.owner.batch_execute("BEGIN").await.unwrap();
            c.owner
                .query_one(
                    "SELECT node_id FROM public.nodes WHERE node_id=$1 FOR SHARE",
                    &[&machine.0],
                )
                .await
                .unwrap();
        }
        let decision: i64 = c.scalar("INSERT INTO permissions.decisions(agent_id,kind,what,choice,undo) VALUES('alpha','kept',$1,'kept',$2) RETURNING decision_id", &[&name,&undo]).await;
        if name == "first" {
            let pending = Inventory::read(&folder);
            assert_eq!(check(&pending).await, (200, json!("retry")));
            c.owner.batch_execute("COMMIT").await.unwrap();
            assert_eq!(check(&pending).await, (200, json!("fit")));
        }
        copies.push((id, decision));
    }
    let undo = async |decision: i64| {
        exchange(
            client()
                .post(format!("{}/decisions/{decision}/undo", api(&c.core)))
                .header("x-forwarded-for", crate::server::OWNER_ADDRESS),
        )
        .await
        .0
    };
    let mut before = Inventory::read(&folder);
    assert_eq!(before.bytes, 18);
    before.limit = 12;
    let mut process = start_node(&node, 64);
    started(&c, &machine).await;
    listening(&c).await;
    c.owner.batch_execute("BEGIN").await.unwrap();
    c.owner
        .query_one(
            "SELECT decision_id FROM permissions.decisions WHERE decision_id=$1 FOR UPDATE",
            &[&copies[3].1],
        )
        .await
        .unwrap();
    let restoring = undo(copies[3].1);
    tokio::pin!(restoring);
    let race = async {
        wait_until("undo waits for its copy",async || c.scalar::<bool>("SELECT EXISTS (SELECT FROM pg_locks WHERE NOT granted AND pg_backend_pid() = ANY(pg_blocking_pids(pid)))", &[]).await.then_some(())).await;
        assert_eq!(check(&before).await, (200, json!("retry")));
        let mut same = Inventory::read(&folder);
        same.expired.push(copies[3].0);
        assert_eq!(check(&same).await, (200, json!("retry")));
        c.owner.batch_execute("COMMIT").await.unwrap();
    };
    let (status, ()) = tokio::join!(restoring, race);
    assert_eq!(status, 200);
    assert_eq!(check(&before).await, (200, json!("retry")));
    let mut fresh = Inventory::read(&folder);
    assert_eq!(fresh.bytes, 12);
    fresh.limit = 12;
    assert_eq!(check(&fresh).await, (200, json!("fit")));
    fresh.limit = 6;
    c.owner.batch_execute("CREATE FUNCTION reject_removal() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'synthetic failure'; END $$; CREATE CONSTRAINT TRIGGER reject_removal AFTER INSERT ON permissions.decisions DEFERRABLE INITIALLY DEFERRED FOR EACH ROW WHEN (NEW.kind='removed') EXECUTE FUNCTION reject_removal()").await.unwrap();
    assert_eq!(check(&fresh).await.0, 500);
    assert!(keep::stored(&kept, copies[0].0).exists());
    let removed = "SELECT count(*) FROM permissions.decisions WHERE kind='removed'";
    assert_eq!(c.scalar::<i64>(removed, &[]).await, 0);
    c.owner
        .batch_execute("DROP TRIGGER reject_removal ON permissions.decisions")
        .await
        .unwrap();
    for (id, decision) in &copies[..2] {
        let reply = (200, json!({"remove":id}));
        assert_eq!(check(&fresh).await, reply);
        assert_eq!(check(&fresh).await, reply);
        assert!(keep::stored(&kept, *id).exists());
        assert_eq!(undo(*decision).await, 409);
        assert!(keep::remote::remove(&folder, *id));
        fresh = Inventory::read(&folder);
        fresh.limit = 6;
    }
    assert_eq!(fresh.bytes, 6);
    assert_eq!(check(&fresh).await, (200, json!("fit")));
    assert_eq!(c.scalar::<i64>(removed, &[]).await, 2);
    assert_eq!(undo(copies[2].1).await, 200);
    assert_eq!(fs::read_to_string(node.join("third")).unwrap(), "shared");
    process.kill().await.unwrap();
    fs::remove_dir_all(node).unwrap();
}

#[tokio::test]
async fn idle_cleanup_retries_object_deletion_after_restart() {
    use lina_core::permissions::keep::{
        self,
        remote::{Operation, Outcome},
    };
    use std::os::unix::fs::PermissionsExt;

    let c = TurnCtx::with_server("retry_object", &[], crate::server::owner_args).await;
    let (node, _store, _) = joined(&c).await;
    let folder = node.join(".lina-node");
    let kept = folder.join(keep::FOLDER);
    let file = node.join("original");
    fs::write(&file, "old").unwrap();
    let Outcome::Kept { id, .. } = (Operation::Take {
        user: None,
        paths: vec![file.display().to_string()],
        files: 8,
        bytes: 64,
    })
    .run(&folder) else {
        panic!("take failed")
    };
    let saved = keep::stored(&kept, id);
    fs::File::open(&saved)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH)
        .unwrap();
    let bucket = fs::read_dir(kept.join("objects"))
        .unwrap()
        .map(Result::unwrap)
        .find(|d| d.file_name() != "tmp")
        .unwrap()
        .path();
    let mode = fs::metadata(&bucket).unwrap().permissions();
    fs::set_permissions(&bucket, fs::Permissions::from_mode(0o500)).unwrap();
    let mut process = start_node(&node, 64);
    wait_until("expired manifest removed", async || {
        (!saved.exists()).then_some(())
    })
    .await;
    process.kill().await.unwrap();
    fs::set_permissions(&bucket, mode).unwrap();
    assert_eq!(keep::store_size(&kept), 3);
    let mut restarted = start_node(&node, 64);
    wait_until("unreferenced bytes reclaimed", async || {
        (keep::store_size(&kept) == 0).then_some(())
    })
    .await;
    restarted.kill().await.unwrap();
    let removed = "SELECT count(*) FROM permissions.decisions WHERE kind='removed' AND evidence->>'snapshot'=$1";
    assert_eq!(c.scalar::<i64>(removed, &[&id.to_string()]).await, 1);
    fs::remove_dir_all(node).unwrap();
}

#[tokio::test]
async fn expired_ssh_copy_after_take_timeout_releases_space() {
    abandoned_copy("late_take", true, "30", "30").await;
    abandoned_copy("late_node", true, "30", "1").await;
    abandoned_copy("late_core", true, "1", "30").await;
}

#[tokio::test]
async fn expired_ssh_copy_after_decision_rollback_releases_space() {
    abandoned_copy("failed_keep", false, "30", "30").await;
    abandoned_copy("failed_node", false, "30", "1").await;
    abandoned_copy("failed_core", false, "1", "30").await;
}

async fn abandoned_copy(case: &str, timeout: bool, core_days: &str, node_days: &str) {
    use lina_core::permissions::keep::{self, remote::Inventory};
    let args = |folder: &Path| {
        let mut args = crate::server::owner_args(folder);
        // Legacy polls update public.nodes.seen_at every lease / 3 (30s by default),
        // colliding with late_take's 30s take timeout and making try_lock_snapshot_cleanup
        // (FOR UPDATE SKIP LOCKED) return "retry" right after ROLLBACK.
        args.extend(["--lease".into(), "600".into()]);
        args
    };
    let c = TurnCtx::with_env(case, &[], args, &[("LINA_KEEP_DAYS", core_days)]).await;
    let (node, _store, machine) = joined(&c).await;
    let folder = node.join(".lina-node");
    let kept = folder.join(keep::FOLDER);
    fs::create_dir_all(&kept).unwrap();
    let lock = fs::File::create(kept.join("lock")).unwrap();
    if timeout {
        lock.lock().unwrap();
    } else {
        c.owner.batch_execute("CREATE FUNCTION fail_keep() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'synthetic failure'; END $$;
            CREATE CONSTRAINT TRIGGER fail_keep AFTER INSERT ON permissions.decisions DEFERRABLE INITIALLY DEFERRED FOR EACH ROW WHEN (NEW.kind='kept') EXECUTE FUNCTION fail_keep()").await.unwrap();
    }
    let start_node = || start_with_days(&node, 8, node_days);
    let mut process = start_node();
    started(&c, &machine).await;
    listening(&c).await;
    let ask = async |name: &str, text: &str| {
        fs::write(node.join(name), text).unwrap();
        c.stand_in.next(&[
            command(name, &format!("ssh files.invalid 'rm -rf ~/{name}'")),
            answer_frame(&format!("answer-{name}"), None, "Done."),
        ]);
        c.post(name).await;
    };
    let start = Instant::now();
    ask("abandoned", "original").await;
    assert_card(&c.stand_in, "abandoned");
    if timeout {
        assert!(start.elapsed() >= Duration::from_secs(30));
        drop(lock);
    } else {
        c.owner
            .batch_execute("DROP TRIGGER fail_keep ON permissions.decisions")
            .await
            .unwrap();
    }
    let id = wait_until("node completed its copy", async || {
        Inventory::read(&folder).snapshots.first().copied()
    })
    .await;
    let saved = keep::stored(&kept, id);
    assert_eq!(
        c.scalar::<i64>(
            "SELECT count(*) FROM permissions.decisions WHERE kind='kept'",
            &[]
        )
        .await,
        0
    );
    assert_eq!(keep::store_size(&kept), 8);
    let report = async |inventory: &Inventory| {
        exchange(
            client()
                .post(format!("{}/node/snapshots/retention", api(&c.core)))
                .bearer_auth(NODE_TOKEN)
                .json(inventory),
        )
        .await
    };
    assert_eq!(report(&Inventory::read(&folder)).await, (200, json!("fit")));
    if core_days != node_days {
        process.kill().await.unwrap();
        fs::File::open(&saved)
            .unwrap()
            .set_modified(std::time::SystemTime::now() - Duration::from_secs(2 * 86_400))
            .unwrap();
        let removed = "SELECT count(*) FROM permissions.decisions WHERE kind='removed' AND evidence->>'snapshot'=$1 AND evidence->>'abandoned'='true'";
        let key = id.to_string();
        if core_days == "1" {
            let inventory = Inventory::read(&folder);
            assert!(inventory.expired.is_empty());
            c.owner.batch_execute("BEGIN").await.unwrap();
            c.owner
                .query_one(
                    "SELECT node_id FROM public.nodes WHERE node_id=$1 FOR SHARE",
                    &[&machine.0],
                )
                .await
                .unwrap();
            assert_eq!(report(&inventory).await, (200, json!("retry")), "{case}");
            c.owner.batch_execute("ROLLBACK").await.unwrap();
            assert_eq!(report(&inventory).await, (200, json!({"remove":id})));
            assert_eq!(c.scalar::<i64>(removed, &[&key]).await, 1);
            assert_eq!(keep::store_size(&kept), 8);
        }
        let mut restarted = start_node();
        wait_until("idle cleanup after reconnect", async || {
            (!saved.exists() && keep::store_size(&kept) == 0).then_some(())
        })
        .await;
        assert_eq!(c.scalar::<i64>(removed, &[&key]).await, 1);
        restarted.kill().await.unwrap();
        fs::remove_dir_all(node).unwrap();
        return;
    }
    fs::File::open(&saved)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH)
        .unwrap();
    let inventory = Inventory::read(&folder);
    assert_eq!(inventory.expired, vec![id]);
    c.owner.batch_execute("BEGIN").await.unwrap();
    c.owner
        .query_one(
            "SELECT node_id FROM public.nodes WHERE node_id=$1 FOR SHARE",
            &[&machine.0],
        )
        .await
        .unwrap();
    let pending = report(&inventory).await;
    c.owner.batch_execute("ROLLBACK").await.unwrap();
    let first = report(&inventory).await;
    let replay = report(&inventory).await;
    assert!(saved.exists());
    ask("replacement", "new-data").await;
    let verdict = c.answer("replacement");
    assert_eq!(
        (first, replay, saved.exists(), verdict["verdict"].clone()),
        (
            (200, json!({"remove":id})),
            (200, json!({"remove":id})),
            false,
            json!("allow")
        ),
        "{case}"
    );
    assert_eq!(pending, (200, json!("retry")));
    assert_eq!(c.scalar::<i64>("SELECT count(*) FROM permissions.decisions WHERE kind='removed' AND evidence->>'snapshot'=$1", &[&id.to_string()]).await,1);
    assert_eq!(keep::store_size(&kept), 8);
    assert_eq!(
        fs::read_to_string(node.join("abandoned")).unwrap(),
        "original"
    );
    process.kill().await.unwrap();
    fs::remove_dir_all(node).unwrap();
}
