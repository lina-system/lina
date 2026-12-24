use super::*;
use crate::{
    folder::Folder,
    owner::{LedgerServer, Owner, prepare_run_temp},
    test_support::{TempDir, script},
};
use lina_core::nodes::outbound::Sends;
use serde_json::json;

#[tokio::test]
async fn warm_worker_can_journal_the_answers_path_and_build_output() {
    let temp = TempDir::new("warm-engine");
    let root = temp.path().canonicalize().unwrap();
    let core = Core::new("https://example.invalid", "token".into()).unwrap();
    let mut given:Given=serde_json::from_value(json!({
        "run":Uuid::new_v4(),"goal":Uuid::new_v4(),"claim":Uuid::new_v4(),"task":Uuid::new_v4(),
        "pinned":{"node":"test","setup":"test","engine":"test"},
        "worker":{"system_prompt":"Build","brief":"Build","tools":[],"kit":{"version":"v1","skills":[]}},
        "engine":{"model":"test","models":[],"effort":"medium","tool_limit":0,
            "subagents":{"depth":1,"at_once":1,"answers":1,"turn_requests":1}}
    })).unwrap();
    let owner = Owner::for_run(given.run, given.goal, Duration::from_secs(90)).unwrap();
    let folder = Folder::open(&root, given.task).unwrap();
    fs::create_dir(&folder.work).unwrap();
    let run = prepare_run_temp(&root, &owner).unwrap();
    let answers = answers::Answers::write(&run.root, vec![]).unwrap();
    let prepared = Prepared {
        continued: false,
        checkout: None,
        brief: answers.brief_note(),
        answers_path: answers.path(),
    };
    let ledger = LedgerServer::start(root.clone(), owner.clone())
        .await
        .unwrap();
    let gate = outbound::OutboundGate::start(
        Held {
            run: given.run,
            claim: given.claim,
        },
        Sends::new(core.base_url(), &given.outbound).unwrap(),
        core.clone(),
        run.root.join("ca"),
        root.join("audit"),
        true,
    )
    .await
    .unwrap();
    let cfg = slot::ContainerConfig {
        runtime: Some(root.join("docker")),
        image: "sha256:image".into(),
        cpus: 1.,
        memory_mib: 4096,
    };
    let dirs = RunDirs {
        volume: Some("warm".into()),
        samples: None,
        wall: tokio::time::Instant::now() + Duration::from_secs(90),
        disk: 50,
        node_root: &root,
        folder: &folder,
        temp: &run,
        ledger: &ledger,
        fetch: None,
        outbound: &gate,
        owner: &owner,
        container: Some(&cfg),
        mac_account: None,
        build_cache: None,
        browser: None,
    };
    let line = json!({"brief":prepared.brief,"output":"Built in /lina-cache/target"}).to_string();
    let event = json!({"type":"line","line":line});
    script(
        &root,
        "docker",
        &format!(
            r#"#!/bin/sh
set -eu
case "$*" in
  *--help*) echo --label;;
  'volume inspect '*) echo '{}';;
  'image inspect '*) echo sha256:image;;
  'create '*)
    for arg do case "$arg" in CARGO_TARGET_DIR=*) target=${{arg#*=}};; LINA_FETCH_ROOT=*) root=${{arg#*=}};; esac; done
    test "$target" = /lina-cache/target && test "$root" = "$(dirname "$0")";;
  'start '*)
    echo '{{"type":"hello","version":1,"build":"test"}}'
    read -r open
    read -r say
    printf '%s\n' '{event}'
    echo '{{"type":"settled","says":1,"outcome":"completed"}}'
    read -r close || exit 0;;
esac
"#,
            given.run
        ),
    );
    let mut session = Session::start(
        &core,
        dirs,
        &mut given,
        None,
        Path::new("/usr/bin/lina-agent-runtime"),
        &prepared,
        None,
    )
    .await
    .unwrap();
    let frame = session.worker.next().await.unwrap();
    assert!(matches!(frame,Frame::Event(Event::Line(actual)) if actual==line));
    session.stop().await;
}
