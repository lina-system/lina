use lina_core::store::Store;
use serde_json::json;

use super::server::Core;
use super::{
    AgentId, Duration, Magpie, NewRun, NewTask, StartedBy, agents, goal, item, plan, store,
    support, task, work,
};

const GPU_TOOL: &str = "gpu-stand-in";

#[tokio::test]
async fn a_queued_run_reads_no_machine_until_a_machine_that_can_take_it_joins() {
    let database = support::database("contract_no_machine");
    agents(&database);
    let store = store(&database).await;
    let (goal, _) = goal(&store, "alpha", "Ship it").await;
    let [first] = plan(&store, goal, &[task("Write it", None)])
        .await
        .try_into()
        .unwrap();
    store
        .shared(async |transaction| {
            let new = NewRun {
                brief: "go",
                started_by: StartedBy::Plan,
                tool: None,
            };
            work::run_queue(transaction, first, new).await?;
            Ok(())
        })
        .await
        .unwrap();
    let magpie = Magpie::start(Vec::new());
    let core = Core::start(&database, &magpie);

    let read = item(&core, first.0).await;
    let runs = &read["task"]["runs"];
    assert_eq!(runs.as_array().map(Vec::len), Some(1), "{runs}");
    assert_eq!(runs[0]["state"], json!("queued"));
    assert_eq!(runs[0]["no_machine"], json!(true));

    store
        .shared(async |transaction| {
            let machine = work::machine_invite(
                transaction,
                "box",
                &AgentId::new("alpha"),
                "code-1",
                Duration::from_secs(600),
            )
            .await?;
            work::machine_join(transaction, "code-1", "token-1")
                .await?
                .unwrap();
            let tools = vec!["codex".to_owned()];
            let facts = work::Facts {
                os: work::Os::Linux,
                arch: "x86_64".to_owned(),
                cpus: 32,
                memory: 128_000,
                gpus: Vec::new(),
                permissions: work::Permissions::default(),
                unconfined: Vec::new(),
                user_setup: Vec::new(),
                slots: 1,
                gpu_slots: 1,
                steady: true,
                fast_link: true,
            };
            work::machine_seen(transaction, machine, &tools, &facts).await?;
            Ok(())
        })
        .await
        .unwrap();

    let read = item(&core, first.0).await;
    let runs = &read["task"]["runs"];
    assert_eq!(runs[0]["state"], json!("queued"));
    assert_eq!(runs[0]["no_machine"], json!(false));
}

#[tokio::test]
async fn a_run_waits_for_a_machine_that_has_what_its_task_needs() {
    let database = support::database("contract_task_needs");
    agents(&database);
    let store = store(&database).await;
    let (goal, _) = goal(&store, "alpha", "Ship it").await;
    let needs = work::Needs {
        os: Some(work::Os::Macos),
        ..Default::default()
    };
    let new = NewTask {
        needs: work::TaskNeeds::own(needs),
        ..task("Build the app", None)
    };
    let [first] = plan(&store, goal, &[new]).await.try_into().unwrap();
    store
        .shared(async |transaction| {
            let new = NewRun {
                brief: "go",
                started_by: StartedBy::Plan,
                tool: None,
            };
            work::run_queue(transaction, first, new).await?;
            Ok(())
        })
        .await
        .unwrap();
    let magpie = Magpie::start(Vec::new());
    let core = Core::start(&database, &magpie);
    let tools = vec!["codex".to_owned()];
    // A machine joins, says what it is in a poll, and asks for a run.
    let poll = async |name: &str, os: work::Os| {
        store
            .shared(async |transaction| {
                let code = format!("code-{name}");
                let lease = Duration::from_secs(600);
                let machine =
                    work::machine_invite(transaction, name, &AgentId::new("alpha"), &code, lease)
                        .await?;
                work::machine_join(transaction, &code, &format!("token-{name}"))
                    .await?
                    .unwrap();
                let facts = work::Facts {
                    os,
                    arch: "x86_64".to_owned(),
                    cpus: 32,
                    memory: 128_000,
                    gpus: Vec::new(),
                    permissions: work::Permissions::default(),
                    unconfined: Vec::new(),
                    user_setup: Vec::new(),
                    slots: 1,
                    gpu_slots: 1,
                    steady: true,
                    fast_link: true,
                };
                work::machine_seen(transaction, machine, &tools, &facts).await?;
                Ok(machine)
            })
            .await
            .unwrap()
    };
    let claim = async |machine| {
        store
            .shared(async |transaction| {
                work::run_claim(transaction, machine, &tools, &[], Duration::from_secs(600)).await
            })
            .await
            .unwrap()
    };

    let linux = poll("box", work::Os::Linux).await;
    let read = item(&core, first.0).await;
    assert_eq!(read["task"]["runs"][0]["no_machine"], json!(true));
    assert_eq!(claim(linux).await, None);

    let mac = poll("mac", work::Os::Macos).await;
    let read = item(&core, first.0).await;
    assert_eq!(read["task"]["runs"][0]["no_machine"], json!(false));
    assert_eq!(claim(mac).await.map(|claimed| claimed.task), Some(first));
}

#[tokio::test]
async fn a_batch_run_waits_in_its_place_for_a_free_gpu_that_fits_and_takes_the_smallest() {
    let database = support::database("contract_batch_gpu");
    agents(&database);
    let store = store(&database).await;
    let (goal, _) = goal(&store, "alpha", "Transcribe it").await;
    let gpu = |memory| NewTask {
        needs: work::TaskNeeds::own(work::Needs {
            gpu_memory: Some(memory),
            ..Default::default()
        }),
        ..task("Transcribe", None)
    };
    let [batch, plain, huge] = plan(
        &store,
        goal,
        &[gpu(16_000), task("Write it", None), gpu(64_000)],
    )
    .await
    .try_into()
    .unwrap();
    // One transaction each, so the runs queue in this order.
    for queued in [batch, plain, huge] {
        store
            .shared(async |transaction| {
                let new = NewRun {
                    brief: "go",
                    started_by: StartedBy::Plan,
                    tool: None,
                };
                work::run_queue(transaction, queued, new).await?;
                Ok(())
            })
            .await
            .unwrap();
    }
    let tools = vec!["codex".to_owned()];
    let machine = store
        .shared(async |transaction| {
            let lease = Duration::from_secs(600);
            let machine =
                work::machine_invite(transaction, "box", &AgentId::new("alpha"), "code-1", lease)
                    .await?;
            work::machine_join(transaction, "code-1", "token-1")
                .await?
                .unwrap();
            let facts = work::Facts {
                os: work::Os::Linux,
                arch: "x86_64".to_owned(),
                cpus: 32,
                memory: 128_000,
                gpus: [(0, 48_000), (1, 24_000), (2, 8_000)]
                    .map(|(index, memory)| work::Gpu { index, memory })
                    .to_vec(),
                permissions: work::Permissions::default(),
                unconfined: Vec::new(),
                user_setup: Vec::new(),
                slots: 4,
                gpu_slots: 2,
                steady: true,
                fast_link: true,
            };
            work::machine_seen(transaction, machine, &tools, &facts).await?;
            Ok(machine)
        })
        .await
        .unwrap();
    let magpie = Magpie::start(Vec::new());
    let core = Core::start(&database, &magpie);
    let claim = async |free: &[u32]| {
        store
            .shared(async |transaction| {
                work::run_claim(transaction, machine, &tools, free, Duration::from_secs(600)).await
            })
            .await
            .unwrap()
            .map(|claimed| (claimed.task, claimed.gpu))
    };

    // Only a GPU too small is free: the batch run keeps its place and the ordinary run behind it goes.
    let read = item(&core, batch.0).await;
    assert_eq!(read["task"]["runs"][0]["no_machine"], json!(false));
    assert_eq!(claim(&[2]).await, Some((plain, None)));
    assert_eq!(claim(&[2]).await, None);
    assert_eq!(claim(&[0, 1]).await, Some((batch, Some(1))));
    // No machine offers a GPU that large, busy or not.
    let read = item(&core, huge.0).await;
    assert_eq!(read["task"]["runs"][0]["no_machine"], json!(true));
    assert_eq!(claim(&[0, 1, 2]).await, None);
}

#[tokio::test]
async fn a_run_that_names_no_tool_reads_no_machine_while_only_a_gpu_tool_is_joined() {
    let database = support::database("contract_plain_vs_gpu");
    agents(&database);
    let store = store(&database).await;
    let (goal, _) = goal(&store, "alpha", "Ship it").await;
    let [first] = plan(&store, goal, &[task("Write it", None)])
        .await
        .try_into()
        .unwrap();
    queue(&store, first, None).await;
    let magpie = Magpie::start(Vec::new());
    let core = Core::start(&database, &magpie);

    let renderer = join(&store, "render", &[GPU_TOOL], &[(0, 16_000)]).await;
    let read = item(&core, first.0).await;
    assert_eq!(read["task"]["runs"][0]["state"], json!("queued"));
    assert_eq!(read["task"]["runs"][0]["no_machine"], json!(true));
    assert_eq!(claimed(&store, renderer, &[GPU_TOOL]).await, None);

    join(&store, "coder", &["codex"], &[]).await;
    let read = item(&core, first.0).await;
    assert_eq!(read["task"]["runs"][0]["state"], json!("queued"));
    assert_eq!(read["task"]["runs"][0]["no_machine"], json!(false));
}

#[tokio::test]
async fn a_run_that_names_a_gpu_tool_reads_no_machine_while_no_joined_gpu_fits_its_row() {
    let database = support::database("contract_named_gpu_small");
    agents(&database);
    let store = store(&database).await;
    let (goal, _) = goal(&store, "alpha", "Transcribe it").await;
    let [first] = plan(&store, goal, &[task("Transcribe", None)])
        .await
        .try_into()
        .unwrap();
    queue(&store, first, Some(GPU_TOOL)).await;
    let magpie = Magpie::start(Vec::new());
    let core = Core::start(&database, &magpie);
    let tools = [GPU_TOOL];

    let small = join(&store, "small", &tools, &[(0, 4_000)]).await;
    let read = item(&core, first.0).await;
    assert_eq!(read["task"]["runs"][0]["state"], json!("queued"));
    assert_eq!(read["task"]["runs"][0]["no_machine"], json!(true));
    assert_eq!(claimed(&store, small, &tools).await, None);

    join(&store, "fit", &tools, &[(0, 16_000)]).await;
    let read = item(&core, first.0).await;
    assert_eq!(read["task"]["runs"][0]["state"], json!("queued"));
    assert_eq!(read["task"]["runs"][0]["no_machine"], json!(false));
}

async fn queue(store: &Store, task_id: work::TaskId, tool: Option<&str>) {
    store
        .shared(async |transaction| {
            let new = NewRun {
                brief: "go",
                started_by: StartedBy::Plan,
                tool,
            };
            work::run_queue(transaction, task_id, new).await?;
            Ok(())
        })
        .await
        .unwrap();
}

/// A joined machine that has polled with `tools` and these GPUs. Steady, so a row that asks for it can match.
async fn join(store: &Store, name: &str, tools: &[&str], gpus: &[(u32, u64)]) -> work::MachineId {
    let tools: Vec<String> = tools.iter().map(|tool| (*tool).to_owned()).collect();
    let gpus = gpus
        .iter()
        .map(|&(index, memory)| work::Gpu { index, memory })
        .collect();
    store
        .shared(async |transaction| {
            let code = format!("code-{name}");
            let machine = work::machine_invite(
                transaction,
                name,
                &AgentId::new("alpha"),
                &code,
                Duration::from_secs(600),
            )
            .await?;
            work::machine_join(transaction, &code, &format!("token-{name}"))
                .await?
                .unwrap();
            let facts = work::Facts {
                os: work::Os::Linux,
                arch: "x86_64".to_owned(),
                cpus: 32,
                memory: 128_000,
                gpus,
                permissions: work::Permissions::default(),
                unconfined: Vec::new(),
                user_setup: Vec::new(),
                slots: 1,
                gpu_slots: 1,
                steady: true,
                fast_link: true,
            };
            work::machine_seen(transaction, machine, &tools, &facts).await?;
            Ok(machine)
        })
        .await
        .unwrap()
}

async fn claimed(store: &Store, machine: work::MachineId, tools: &[&str]) -> Option<work::TaskId> {
    let tools: Vec<String> = tools.iter().map(|tool| (*tool).to_owned()).collect();
    store
        .shared(async |transaction| {
            work::run_claim(transaction, machine, &tools, &[0], Duration::from_secs(600)).await
        })
        .await
        .unwrap()
        .map(|claimed| claimed.task)
}
