use super::{api, gated};
use crate::{TaskOpts, lina_node, protocol, support};
use lina_core::wire::frame::{CommandEnv, Effort, Open, Outcome};
use lina_core::wire::pump::Report;
use lina_core::wire::session::{End, Event};
use lina_core::wire::worker::{Journal, Start, Worker};
use reqwest::{Method, StatusCode};
use std::fs;
use std::path::PathBuf;
use std::time::Duration;
use tokio_postgres::NoTls;
use uuid::Uuid;

#[tokio::test]
async fn verify_actual_database() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../storage/postgres/migrations");
    let mut files: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.ends_with(".sql"))
        .collect();
    files.sort();
    let expected = files.join("\n") + "\n";
    let bin = fs::canonicalize(env!("CARGO_BIN_EXE_lina-core")).unwrap();
    if let Some(path) = std::env::var_os("CORE_BIN") {
        assert_eq!(bin, fs::canonicalize(path).unwrap());
    }
    let out = std::env::var_os("EVIDENCE").map(PathBuf::from);
    if let Some(out) = &out {
        assert_eq!(
            expected,
            fs::read_to_string(out.join("source.names")).unwrap()
        );
    }
    let pg = support::unmigrated();
    let dsn = pg.owner_dsn("lina");
    let migrate = || {
        std::process::Command::new(&bin)
            .arg("migrate")
            .env("LINA_STORE_OWNER_DSN", &dsn)
            .output()
            .unwrap()
    };
    let run = migrate();
    if let Some(out) = &out {
        fs::write(out.join("migrate.stdout"), &run.stdout).unwrap();
        fs::write(out.join("migrate.stderr"), &run.stderr).unwrap();
    }
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    let names = String::from_utf8(run.stdout)
        .unwrap()
        .lines()
        .map(|s| {
            format!(
                "{}\n",
                s.strip_prefix("Applied store migration ")
                    .unwrap()
                    .strip_suffix('.')
                    .unwrap()
            )
        })
        .collect::<String>();
    assert_eq!(names, expected);
    let (db, conn) = tokio_postgres::connect(&dsn, NoTls).await.unwrap();
    tokio::spawn(conn);
    let mut applied = String::new();
    for row in db
        .query(
            "SELECT version, name FROM public.schema_migrations ORDER BY version",
            &[],
        )
        .await
        .unwrap()
    {
        let name: &str = row.get(1);
        assert_eq!(row.get::<_, &str>(0), &name[..4]);
        applied.push_str(name);
        applied.push('\n');
    }
    assert_eq!(applied, expected);
    let mut checks = String::new();
    for row in db.query("SELECT conname::text, pg_get_constraintdef(oid), convalidated FROM pg_constraint WHERE conrelid='public.model_calls'::regclass ORDER BY conname", &[]).await.unwrap() {
        let name: &str = row.get(0);
        let def: &str = row.get(1);
        assert!(row.get::<_, bool>(2));
        checks.push_str(&format!("{name}\t{def}\n"));
    }
    if let Some(out) = &out {
        fs::write(out.join("database.names"), &applied).unwrap();
        fs::write(out.join("constraints.tsv"), &checks).unwrap();
    }
    assert!(checks.contains("model_calls_run_request_key\tUNIQUE (run_id, request_id)\n"));
    assert!(checks.contains("model_calls_request_run_check\tCHECK"));
    assert!(checks.contains("model_calls_texts_check"));
    for name in ["worker", "summary", "subagent"] {
        assert!(checks.contains(&format!("'{name}'")));
    }
    assert!(db.query_one("SELECT EXISTS(SELECT FROM information_schema.columns WHERE table_schema='public' AND table_name='model_calls' AND column_name='request_id' AND data_type='uuid' AND is_nullable='YES')", &[]).await.unwrap().get::<_, bool>(0));
    let rerun = migrate();
    assert!(rerun.status.success() && rerun.stdout.is_empty());
    println!(
        "{} applied once, UUID and constraints verified, second migration empty, binary {}",
        applied.lines().count(),
        bin.display()
    );
}

#[tokio::test]
async fn recover_then_retry_and_reject_after_stop() {
    let (h, _gate) = gated("ledger_restore", &["--lease", "90"]).await;
    let (_, token) = h.join("box").await;
    let (_, _, run) = h
        .queue_one(
            "Check one row",
            TaskOpts {
                tool: Some("lina-engine"),
                ..TaskOpts::default()
            },
        )
        .await;
    let client = protocol::Core::new(lina_node::base(&h.core), token).unwrap();
    let facts = serde_json::from_value(crate::facts()).unwrap();
    let prepare = client
        .poll(
            &facts,
            1,
            (&[], None),
            (&["lina-engine"], &[]),
            (&[], &[], &[], &[]),
        )
        .await
        .unwrap()
        .prepare
        .unwrap();
    let held = protocol::Held {
        run: prepare.run,
        claim: prepare.claim,
    };
    let observed = lina_core::goals::runtime::Runtime {
        node: lina_core::VERSION.to_owned(),
        engine: Some("ledger-engine".to_owned()),
        protocol: Some(lina_core::wire::frame::VERSION),
        kit: prepare.kit,
        checkout: None,
        setup: prepare.setup.unwrap(),
        image: None,
        tool_version: None,
    };
    let given = client.accept(held, &observed).await.unwrap().unwrap();
    assert_eq!(given.run, run.0);
    let root = h.dir("worker");
    fs::create_dir_all(root.join("work")).unwrap();
    let file = "ledger-engine";
    lina_node::install(
        &root,
        file,
        r#"#!/bin/sh
set -eu
echo '{"type":"hello","version":1,"build":"ledger-engine"}'
read -r open
read -r say
echo start >> starts
printf '%s\n' '{"type":"line","line":"{\"id\":\"done\"}"}'
for i in 1 2; do
  echo '{"type":"usage","model":"scripted","measured":true,"provided":["input"],"prompt_tokens":0,"input":0,"output":0,"cache_read":0,"cache_write":0,"started_at":1000,"duration_ms":3,"failed":false}'
done
echo '{"type":"settled","says":1,"outcome":"completed"}'
read -r closing || exit 0
"#,
    );
    let spec = Open {
        system_prompt: "Check".into(),
        subagent_prompt: None,
        tools: vec![],
        models: vec![],
        model: "scripted".into(),
        effort: Effort::None,
        session: given.run.to_string(),
        mcp_servers: vec![],
        tool_limit: 0,
        round_limit: None,
        result_max: lina_core::RESULT_MAX,
        env: CommandEnv::default(),
        write: None,
        subagents: lina_core::talk::subagent::LIMITS,
        agents: vec![],
        edit: Default::default(),
        compaction: false,
        worker_activity: false,
        worker_commands: false,
        browser: None,
        request_ids: false,
        async_jobs: false,
        code_kernel: None,
        takes_over: false,
    };
    let mut worker =
        Worker::start(&root.join(file), &root, spec.clone(), Start::First("Check")).unwrap();
    let mut completed = false;
    loop {
        match tokio::time::timeout(Duration::from_secs(10), worker.next())
            .await
            .unwrap()
            .unwrap()
        {
            Report::Event(Event::Settled {
                outcome: Outcome::Completed,
                ..
            }) => completed = true,
            Report::End(end) => {
                assert_eq!(end, End::Closed);
                break;
            }
            _ => {}
        }
    }
    assert!(completed);
    let first = worker.journal.pending().unwrap().clone();
    drop(worker);
    assert_eq!(
        Worker::start(&root.join(file), &root, spec, Start::Resume)
            .err()
            .map(|e| e.kind()),
        Some(std::io::ErrorKind::InvalidData)
    );
    let recovered = Journal::recover_usage(&root, given.run).unwrap();
    assert_eq!(recovered.pending(), Some(&first));
    client
        .usage(held, recovered.pending().unwrap())
        .await
        .unwrap();
    drop(recovered);
    let mut retry = Journal::recover_usage(&root, given.run).unwrap();
    assert_eq!(retry.pending(), Some(&first));
    client.usage(held, retry.pending().unwrap()).await.unwrap();
    retry.recorded(first.request_id).unwrap();
    let second = retry.pending().unwrap().clone();
    assert_ne!(first.request_id, second.request_id);
    assert_eq!(first.usage, second.usage);
    let (db, conn) = tokio_postgres::connect(&h.db.owner_dsn(), NoTls)
        .await
        .unwrap();
    tokio::spawn(conn);
    let rows = async || {
        db.query("SELECT request_id,usage,turn_id IS NULL, purpose FROM public.model_calls WHERE run_id=$1 ORDER BY call_id", &[&given.run]).await.unwrap()
    };
    let stored = rows().await;
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].get::<_, Uuid>(0), first.request_id);
    let usage = stored[0].get::<_, serde_json::Value>(1);
    assert_eq!(usage["prompt_tokens"], 0);
    assert_eq!(usage["total_tokens"], 0);
    assert!(stored[0].get::<_, bool>(2));
    assert_eq!(stored[0].get::<_, &str>(3), "worker");
    assert_eq!(
        api(
            &h,
            Method::POST,
            &format!("/runs/{}/cancel", given.run),
            None
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );
    for pending in [&first, &second] {
        assert!(matches!(
            client.usage(held, pending).await,
            Err(protocol::CallError::Status(StatusCode::CONFLICT))
        ));
    }
    drop(retry);
    assert_eq!(
        Journal::recover_usage(&root, given.run).unwrap().pending(),
        Some(&second)
    );
    assert_eq!(rows().await.len(), 1);
    assert_eq!(
        fs::read_to_string(root.join("work/starts")).unwrap(),
        "start\n"
    );
    println!(
        "completed session: one start, same request after two reopens, 204 twice, one row, measured zero, cancelled replay and new request both 409, unacknowledged request preserved"
    );
}
