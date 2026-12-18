use super::{Harness, TaskOpts, capacity, json, prepare};

#[cfg(any(target_os = "linux", all(target_os = "macos", target_arch = "aarch64")))]
#[tokio::test]
async fn a_small_gpu_node_takes_a_run_without_a_gpu() {
    let (h, _gate) = super::gated("smallgpu", &["--lease", "6"]).await;
    // Linux probes the stand-in. Apple Silicon reports its integrated GPU.
    h.install("nvidia-smi", "#!/bin/sh\necho '0, 8192'\n");
    let _node = super::super::spawn_joined(
        &h,
        "worker",
        &h.dir("home"),
        &[
            "--disk-floor",
            "0",
            "--host-memory",
            "0",
            "--host-cpus",
            &u32::MAX.to_string(),
            "--gpu",
            "0",
        ],
    );
    super::super::eventually("GPU was not offered", async || {
        let (_, view) = super::api(&h, super::Method::GET, "/nodes", None).await;
        (view["nodes"][0]["live"]["free_gpus"] == json!([0])).then_some(())
    })
    .await;
    let opts = TaskOpts {
        needs: super::super::Needs {
            memory: Some(128),
            ..Default::default()
        },
        done_when: r#"{"file":{"path":"ready.json","json":{"field":"ready","value":true}}}"#,
        brief: "echo '{\"ready\":true}' > ready.json\nprintf 'result: done\\nstands: Ready.\\nnext: Review it.\\n' > RESULT.md\n",
        ..Default::default()
    };
    let (_, _, run) = h.queue_one("Build", opts).await;
    h.reaches(run, "proven").await;
}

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
