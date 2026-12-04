use serde_json::json;

use super::server::Core;
use super::{
    AgentId, Duration, Magpie, NewRun, StartedBy, agents, goal, item, plan, store, support, task,
    work,
};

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
