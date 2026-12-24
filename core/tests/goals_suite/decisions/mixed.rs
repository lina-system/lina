use super::*;
use lina_core::nodes;
use sha2::{Digest, Sha256};

struct Archive {
    id: i64,
    url: String,
    saved: PathBuf,
    bytes: Vec<u8>,
    digest: String,
}

async fn upload(core: &Core, s: &Store, name: &str) -> Archive {
    let machine = s
        .shared(async |tx| {
            nodes::machine_invite(
                tx,
                name,
                &AgentId::new("alpha"),
                name,
                Duration::from_secs(600),
            )
            .await?
            .unwrap();
            nodes::machine_join(tx, name, name).await
        })
        .await
        .unwrap()
        .unwrap()
        .0;
    let root = work(&format!("{name}_work"));
    let local = tmp_dir(&format!("{name}_local")).join(keep::FOLDER);
    fs::write(root.join("notes"), b"old node bytes").unwrap();
    let mut handle = keep::command(
        "echo new > notes",
        &Place {
            workdir: &root,
            home: None,
            scratch: None,
            kept: &local,
        },
    )
    .unwrap()
    .unwrap();
    fs::write(root.join("notes"), b"new").unwrap();
    handle.after = Some(keep::prints(&local, &handle));
    let bytes = keep::archive::pack(&local, &handle).unwrap();
    let digest = base16ct::lower::encode_string(&Sha256::digest(&bytes));
    let catalog = format!("{}/node/kept", core.agents.strip_suffix("/agents").unwrap());
    let url = format!("{catalog}/{}", handle.id);
    let client = lina_core::http_client::builder()
        .no_proxy()
        .build()
        .unwrap();
    let put = client
        .put(&url)
        .bearer_auth(name)
        .header("x-lina-sha256", &digest)
        .body(bytes.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(put.status(), 204);
    let list = client
        .get(&catalog)
        .bearer_auth(name)
        .send()
        .await
        .unwrap()
        .json::<Vec<Value>>()
        .await
        .unwrap();
    let id = list[0]["decision"].as_i64().unwrap();
    let saved = core
        .home
        .join(keep::FOLDER)
        .join("nodes")
        .join(machine.to_string())
        .join(handle.id.to_string());
    assert_eq!(fs::metadata(&saved).unwrap().len(), bytes.len() as u64);
    Archive {
        id,
        url,
        saved,
        bytes,
        digest,
    }
}

#[tokio::test]
async fn a_node_copy_stays_downloadable_when_local_undo_frees_enough_space() {
    mixed("mixed_fits", false).await;
}

#[tokio::test]
async fn only_the_oldest_node_copy_is_removed_when_the_combined_store_is_still_over() {
    mixed("mixed_over", true).await;
}

#[tokio::test]
async fn retry_pruning_after_unlink_failure() {
    retry_pruning("unlink_failure", true).await;
}

#[tokio::test]
async fn retry_pruning_after_stop_at_removal_commit() {
    retry_pruning("stop_at_commit", false).await;
}

async fn retry_pruning(name: &str, fail: bool) {
    use std::os::unix::fs::PermissionsExt;
    let db = db_init(name, &["alpha"]);
    let magpie = Magpie::start(Vec::new());
    let (core, _) = start_gated(&db, &magpie, name);
    let dir = core.home.join(keep::FOLDER);
    let s = store(&db, 4).await;
    let old = upload(&core, &s, name).await;
    let token = format!("{name}_live");
    let live = upload(&core, &s, &token).await;
    let cap = live.bytes.len() as u64;
    let age = Duration::from_secs(3600);
    let total = || {
        files(&dir.join("nodes"))
            .values()
            .map(|bytes| bytes.len() as u64)
            .sum::<u64>()
    };
    if fail {
        let parent = old.saved.parent().unwrap();
        let mode = fs::metadata(parent).unwrap().permissions();
        fs::set_permissions(parent, fs::Permissions::from_mode(0o500)).unwrap();
        decision::sweep_within(&s, &dir, 0, age, cap).await;
        fs::set_permissions(parent, mode).unwrap();
    } else {
        // Leave exactly the committed journal and untouched file a stopped server leaves.
        s.shared(async |tx| {
            tx.execute(
                "WITH removal AS (
                    INSERT INTO permissions.decisions(agent_id,kind,what,choice,evidence)
                    SELECT agent_id,'removed',what,'expired',jsonb_build_object('decision',decision_id,'bytes',undo->'bytes')
                    FROM permissions.decisions WHERE decision_id=$1 RETURNING decision_id)
                 UPDATE permissions.decisions SET spent_by=removal.decision_id FROM removal
                 WHERE permissions.decisions.decision_id=$1",
                &[&old.id],
            )
            .await?;
            Ok(())
        })
        .await
        .unwrap();
    }
    assert_eq!(removed(&s).await, [old.id]);
    assert_eq!(total(), cap + old.bytes.len() as u64);
    drop(s);
    for _ in 0..2 {
        let restarted = store(&db, 2).await;
        decision::sweep_within(&restarted, &dir, 0, age, cap).await;
        assert_eq!(total(), cap);
        assert!(!old.saved.exists());
        assert_eq!(removed(&restarted).await, [old.id]);
        let response = lina_core::http_client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .get(&live.url)
            .bearer_auth(&token)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(response.bytes().await.unwrap().as_ref(), live.bytes);
    }
}

async fn mixed(name: &str, over: bool) {
    let db = db_init(name, &["alpha"]);
    let magpie = Magpie::start(vec![]);
    let (core, _) = start_gated(&db, &magpie, name);
    let s = store(&db, 4).await;
    let dir = core.home.join(keep::FOLDER);
    let a = upload(&core, &s, name).await;
    let cap = a.bytes.len() as u64;
    let save = async |text: &str| {
        let root = work(&format!("{name}_{text}"));
        let path = root.join("notes");
        fs::write(&path, text).unwrap();
        let (id, h) = kept(&s, &core, &root, "echo new > notes", "overwrite").await;
        fs::write(&path, b"new").unwrap();
        settle(&s, &core, id, &h).await;
        (id, path)
    };
    let (b, path) = save("local").await;
    assert!(a.id < b && keep::store_size(&dir) <= cap);
    let c = if over {
        Some(save("extra").await)
    } else {
        None
    };
    let before = cap + keep::store_size(&dir);
    assert!(before > cap);
    let sweep = s.shared(async |tx| {
        let lock = "SELECT decision_id FROM permissions.decisions WHERE decision_id=$1 FOR UPDATE";
        tx.query_one(lock, &[&a.id]).await?;
        let sweep = tokio::spawn({
            let s = s.clone();
            let dir = dir.clone();
            async move { decision::sweep_within(&s, &dir, 0, Duration::from_secs(3600), cap).await }
        });
        let waiting = "SELECT EXISTS (SELECT FROM pg_locks WHERE NOT granted AND pg_backend_pid()=ANY(pg_blocking_pids(pid)))";
        let deadline = std::time::Instant::now() + Duration::from_secs(8);
        while !tx.query_one(waiting, &[]).await?.get::<_, bool>(0) {
            assert!(std::time::Instant::now() < deadline, "sweep never waited for the node copy");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        decision::undo(&s, &dir, b).await?.unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"local");
        let after = fs::metadata(&a.saved).unwrap().len() + keep::store_size(&dir);
        assert_eq!(after > cap, over);
        Ok(sweep)
    }).await.unwrap();
    sweep.await.unwrap();
    decision::sweep_within(&s, &dir, 0, Duration::from_secs(3600), cap).await;
    let rows = removed(&s).await;
    let got = lina_core::http_client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .get(&a.url)
        .bearer_auth(name)
        .send()
        .await
        .unwrap();
    assert_eq!(rows, Vec::from_iter(over.then_some(a.id)));
    if let Some((id, path)) = c {
        assert!(!a.saved.exists());
        assert_eq!(got.status(), 404);
        assert!(keep::store_size(&dir) <= cap);
        decision::undo(&s, &dir, id).await.unwrap().unwrap();
        assert_eq!(fs::read(path).unwrap(), b"extra");
    } else {
        assert_eq!(got.status(), 200);
        let bytes = got.bytes().await.unwrap();
        let digest = base16ct::lower::encode_string(&Sha256::digest(&bytes));
        assert_eq!(digest, a.digest);
        assert_eq!(bytes.as_ref(), a.bytes);
    }
}
