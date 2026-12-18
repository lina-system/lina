use super::{Harness, TaskOpts, capacity, json, prepare};

#[tokio::test]
async fn smallest_gpu_that_also_fits_host_memory_is_granted() {
    let h = Harness::new("livecards").await;
    let node = h.scripted(&h.join("mixed").await.1);
    let mut body = capacity(0);
    body["live"]["avail_cpus"] = json!(0);
    body["facts"]["gpus"] = json!([
        {"index":0,"memory":24576,"vendor":"amd"},
        {"index":1,"memory":8192,"vendor":"amd"}
    ]);
    let train = || TaskOpts {
        needs: super::super::Needs {
            memory: Some(16384),
            gpu_memory: Some(8192),
            ..Default::default()
        },
        ..Default::default()
    };
    let (_, _, first) = h.queue_one("Train", train()).await;
    body["live"]["free_gpus"] = json!([1]);
    assert!(prepare(&node, &body).await.is_null());
    body["live"]["free_gpus"] = json!([0, 1]);
    let grant = prepare(&node, &body).await;
    assert_eq!(grant["gpu"], 0);
    assert_eq!(grant["run"], json!(first.0));
    assert!(
        h.shared(async |tx| super::super::goals::run_cancel(tx, first).await)
            .await
    );
    let (_, _, second) = h.queue_one("Train again", train()).await;
    body["live"]["avail_memory_mib"] = json!(8192);
    let grant = prepare(&node, &body).await;
    assert_eq!(grant["gpu"], 1);
    assert_eq!(grant["run"], json!(second.0));
}
