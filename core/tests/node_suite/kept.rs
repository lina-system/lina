use super::*;
use lina_core::permissions::keep;
use sha2::{Digest, Sha256};

#[tokio::test]
async fn first_upload_creates_a_private_store() {
    upload_twice("first_node_copy", false).await;
}

#[tokio::test]
async fn upload_secures_an_existing_store() {
    upload_twice("open_node_store", true).await;
}

async fn upload_twice(name: &str, existing: bool) {
    let h = Harness::new(name).await;
    let (machine, token) = h.join("north").await;
    let node = h.scripted(&token);
    let local = h.dir("local").join(keep::FOLDER);
    let work = h.dir("work");
    fs::create_dir(&work).unwrap();
    lina_node::git(&work, &["init", "-q"]);
    let note = work.join("note");
    fs::write(&note, b"sample").unwrap();
    let mut handle = keep::files(
        &[note],
        &keep::Place {
            workdir: &work,
            home: None,
            scratch: None,
            kept: &local,
        },
    )
    .unwrap()
    .unwrap();
    handle.after = Some(keep::prints(&local, &handle));
    let bytes = keep::archive::pack(&local, &handle).unwrap();
    let digest = base16ct::lower::encode_string(&Sha256::digest(&bytes));
    let root = h.core.home.join(keep::FOLDER);
    assert!(!root.exists());
    if existing {
        fs::create_dir(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let saved = root
        .join("nodes")
        .join(machine.0.to_string())
        .join(handle.id.to_string());
    let catalog = format!("{}/kept", node.base);
    let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
    let mut observed = Vec::new();
    for _ in 0..2 {
        let result = node
            .client
            .put(format!("{catalog}/{}", handle.id))
            .bearer_auth(&token)
            .header("x-lina-sha256", &digest)
            .body(bytes.clone())
            .send()
            .await
            .unwrap();
        assert_eq!(result.status(), StatusCode::NO_CONTENT);
        let receipts = node
            .client
            .get(&catalog)
            .bearer_auth(&token)
            .send()
            .await
            .unwrap()
            .json::<Vec<Value>>()
            .await
            .unwrap();
        assert_eq!(receipts[0]["snapshot"], handle.id.to_string());
        observed.push((mode(&root), mode(&saved), receipts.len()));
    }
    assert_eq!(
        observed,
        [(0o700, 0o600, 1); 2],
        "root {:o}, archive {:o}, receipts {}",
        observed[0].0,
        observed[0].1,
        observed[0].2
    );
}
