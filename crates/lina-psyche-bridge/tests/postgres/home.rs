// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! A home folder that has everything in it: LINA's conversation, the real `psyche-worker` and the
//! owner's own files.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use lina_api::json::Json;
use lina_psyche_bridge::PSYCHE_VERSION;
use psyche_system::icarus::{EventKind, How, Icarus, Parts};
use psyche_system::kit::hands;
use psyche_system::outlets::store::StoreError;
use psyche_system::outlets::thinking::Protocol;
use psyche_system::permission::{Gate, Rules};
use psyche_system::rhea::{Connection, Gateway};
use psyche_system::session_journal::Sessions;
use psyche_system::tools::Access;
use psyche_system::types::{
    At, Call, ChildGrant, Delivery, Lane, Limits, Opening, Owner, SessionKey,
};

use crate::model::{self, Answer, KEY, Model};
use crate::runtime::{conversation, host, open};
use crate::support::TestDb;

/// The `psyche-worker` of the locked Psyche, in the target directory of the tests of `lina-core`.
fn real_worker() -> PathBuf {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let target = crates.join("target/core-apps-integration");
    let mut build = Command::new(env!("CARGO"));
    // Not `--frozen`: Cargo wants the packages of the whole workspace for it, and the build of this
    // test downloads only its own.
    build.args(["build", "--locked", "-p", "psys-tools", "--manifest-path"]);
    build.arg(crates.join("Cargo.toml"));
    let built = build.arg("--target-dir").arg(&target).status().unwrap();
    assert!(built.success());
    target.join("debug/psyche-worker")
}

struct Allow;

impl Rules for Allow {
    fn may(&self, _: &SessionKey, _: &Call, _: bool) -> Option<bool> {
        Some(true)
    }
}

struct Now;

impl psyche_system::rhea::Clock for Now {
    fn now(&self) -> At {
        At(1_800_000_000_000)
    }
}

/// LINA gives its own conversation no file tools. A session of the same Psyche that has them works
/// in the home folder around LINA, and reaches neither the conversation nor the worker.
#[test]
fn a_home_folder_is_open_to_work_and_only_psyches_own_files_are_closed() {
    let (test, model) = (TestDb::new(), Model::start());
    let folder = tempfile::tempdir().unwrap();
    let home = folder.path().canonicalize().unwrap();
    let database = test.open();
    let runtime = open(database.clone(), &home, &model);
    let lina = host(database, runtime.messages(), runtime);
    model.answers(Answer::Text("Hello.".into()));
    let (_, talk) = lina.say("good morning");
    assert_eq!(talk.answer.as_deref(), Some("Hello."));

    let worker = home.join("psyche-worker");
    let mut copy = Command::new("/bin/cp");
    copy.arg(real_worker()).arg(&worker);
    assert!(copy.status().unwrap().success());
    let program = fs::read(&worker).unwrap();
    let sessions = home.join("psyche/sessions");
    let owner = fs::read_dir(&sessions).unwrap().next().unwrap().unwrap();
    let journal = fs::read_dir(owner.path()).unwrap().next().unwrap().unwrap();
    let journal = journal.path().display().to_string();
    fs::write(home.join("notes.txt"), "milk and bread").unwrap();

    let path = |path: &str| ("path", path.into());
    let write = |to: &str| Json::object([path(to), ("content", "eggs".into())]);
    let calls = [
        ("read", Json::object([path("notes.txt")])),
        ("write", write("list.txt")),
        (
            "shell",
            Json::object([("command", "cat list.txt > copy.txt".into())]),
        ),
        ("read", Json::object([path(&journal)])),
        ("write", write("psyche/sessions/new")),
        ("write", write("psyche-worker")),
    ];
    for (tool, args) in calls {
        model.answers(Answer::Tool("I try.".into(), tool, args));
    }
    model.answers(Answer::Text("Done.".into()));

    let key = SessionKey {
        owner: Owner::new("home-test", "owner", "coder").unwrap(),
        name: "work".into(),
    };
    let tools = hands::tools(Access::Session);
    let opening = Opening {
        affinity: key.clone(),
        format: Protocol::parse("openai-chat").unwrap().format(),
        model: "test-model".into(),
        effort: "none".into(),
        thinking: None,
        max_output: 1_000,
        lane: Lane("chat".into()),
        fixed: "Work in the home folder.".into(),
        tail: String::new(),
        shape: None,
        grant: ChildGrant {
            folder: home.display().to_string(),
            tools: tools.iter().map(|tool| tool.name.clone()).collect(),
            limits: Limits {
                turns: 10,
                retries: 1,
                deaths: 1,
                all_deaths: 1,
                ms: 60_000,
            },
        },
        tools,
        parent: None,
    };
    let connection = Connection {
        protocol: Protocol::parse("openai-chat").unwrap(),
        url: model.url.clone(),
        key: KEY.into(),
        account: "home-test".into(),
    };
    let gateway =
        Gateway::open_connection(&connection, "home-test".into(), Arc::new(Now), |_| {}).unwrap();
    // The journals of the coding session lie elsewhere, so that only LINA's are at stake.
    let own = tempfile::tempdir().unwrap();
    let records = Sessions::at(own.path());
    let mut parts = Parts::new(Arc::new(gateway), Gate::new(Box::new(Allow)), move |key| {
        let created = records.create(key);
        created.map_err(|error| StoreError::Unsure(error.to_string()))
    });
    parts.classify = hands::classify;
    let bound = hands::hands(
        key.clone(),
        &opening.grant.folder,
        &sessions,
        &worker,
        &[],
        Access::Session,
    );
    parts.hands = Some(bound.unwrap());

    let runtime = tokio::runtime::Runtime::new().unwrap();
    let answer = runtime.block_on(async {
        let first = Some(("tidy up".to_owned(), Delivery::Immediate));
        let live = Icarus::new(parts)
            .open(key, opening, How::Create, first)
            .await
            .unwrap();
        let mut events = live.events_after(0);
        let ended = async {
            loop {
                match events.recv().await.unwrap().kind {
                    EventKind::Ended { answer, .. } => break answer,
                    EventKind::Failure(why) => panic!("{why}"),
                    _ => {}
                }
            }
        };
        let answer = tokio::time::timeout(Duration::from_secs(40), ended).await;
        live.close().await.unwrap();
        answer.unwrap()
    });
    assert_eq!(answer.as_deref(), Some("Done."));

    let asked = model.talk().pop().unwrap();
    assert!(asked.contains("milk and bread"), "{asked}");
    for made in ["list.txt", "copy.txt"] {
        let text = fs::read_to_string(home.join(made)).unwrap();
        assert_eq!(text, "eggs", "{made}");
    }
    assert!(conversation(&home).contains("good morning"));
    assert!(!asked.contains("good morning"), "{asked}");
    assert!(!sessions.join("new").exists());
    assert_eq!(fs::read(&worker).unwrap(), program);

    // LINA goes on in the same folder.
    model::worker(&worker, PSYCHE_VERSION);
    model.answers(Answer::Text("Still here.".into()));
    let (_, talk) = lina.say("are you there?");
    assert_eq!(talk.answer.as_deref(), Some("Still here."));
}
