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
    let digest = format!("{:x}", Sha256::digest(&bytes));
    let catalog = format!("{}/node/kept", core.agents.strip_suffix("/agents").unwrap());
    let url = format!("{catalog}/{}", handle.id);
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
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
    let got = reqwest::Client::builder()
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
        let digest = format!("{:x}", Sha256::digest(&bytes));
        assert_eq!(digest, a.digest);
        assert_eq!(bytes.as_ref(), a.bytes);
    }
}
