use super::{Core, retain_snapshots, test_support::TempDir};
use axum::{Json, Router, routing::post};
use lina_core::permissions::keep::{
    self,
    remote::{Inventory, Operation, Outcome, Retention},
};
use std::{fs, os::unix::fs::PermissionsExt, path::Path, time::UNIX_EPOCH};
use uuid::Uuid;

fn take(folder: &Path, paths: &[&Path]) -> Uuid {
    let op = Operation::Take {
        user: None,
        paths: paths.iter().map(|p| p.display().to_string()).collect(),
        files: 8,
        bytes: 64,
    };
    let Outcome::Kept { id, .. } = op.run(folder) else {
        panic!("take failed")
    };
    id
}

#[tokio::test]
async fn idle_cleanup_retries_the_last_object_after_unlink_fails() {
    let dir = TempDir::new("retry-object");
    let folder = dir.path().join("node");
    let kept = folder.join(keep::FOLDER);
    let path = dir.path().join("file");
    let (send, mut removed) = tokio::sync::mpsc::unbounded_channel();
    let server = Router::new().route(
        "/api/lina/node/snapshots/retention",
        post(async move |Json(report): Json<Inventory>| {
            Json(match report.expired.first() {
                Some(&id) => {
                    send.send(id).unwrap();
                    Retention::Remove(id)
                }
                None => Retention::Fit,
            })
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let serving = tokio::spawn(async move { axum::serve(listener, server).await.unwrap() });
    let core = Core::new(&url, "fixture".into()).unwrap();
    for shared in [false, true] {
        fs::write(&path, "old").unwrap();
        let other = dir.path().join("other");
        let (id, valid) = if shared {
            fs::write(&other, "shared").unwrap();
            let id = take(&folder, &[&path, &other]);
            let valid = take(&folder, &[&other]);
            fs::remove_file(&other).unwrap();
            assert!(matches!(
                (Operation::Finish { id: valid }).run(&folder),
                Outcome::Finished { .. }
            ));
            (id, Some(valid))
        } else {
            (take(&folder, &[&path]), None)
        };
        let saved = keep::stored(&kept, id);
        fs::File::open(&saved)
            .unwrap()
            .set_modified(UNIX_EPOCH)
            .unwrap();
        let object = fs::read_dir(kept.join("objects"))
            .unwrap()
            .map(Result::unwrap)
            .filter(|d| d.file_name() != "tmp")
            .flat_map(|d| fs::read_dir(d.path()).unwrap())
            .map(Result::unwrap)
            .find(|e| e.metadata().unwrap().len() == 3)
            .unwrap()
            .path();
        let bucket = object.parent().unwrap();
        let mode = fs::metadata(bucket).unwrap().permissions();
        fs::set_permissions(bucket, fs::Permissions::from_mode(0o500)).unwrap();
        assert!(retain_snapshots(&core, &folder).await);
        fs::set_permissions(bucket, mode).unwrap();
        assert!(!saved.exists());
        assert_eq!(fs::read(&object).unwrap(), b"old");
        assert_eq!(keep::store_size(&kept), if shared { 9 } else { 3 });
        assert!(retain_snapshots(&core, &folder).await);
        if let Some(id) = valid {
            assert_eq!(keep::store_size(&kept), 6);
            assert!(matches!(
                (Operation::Undo { id }).run(&folder),
                Outcome::Restored
            ));
            assert_eq!(fs::read(&other).unwrap(), b"shared");
        }
        assert_eq!(keep::store_size(&kept), 0);
        assert!(!object.exists());
        assert_eq!(removed.try_recv().unwrap(), id);
        assert!(removed.try_recv().is_err());
    }
    serving.abort();
}
