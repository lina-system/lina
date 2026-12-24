use super::*;
use lina_core::scheduler::Decision;
use lina_core::scheduler::tick::tick;
use std::time::SystemTime;

async fn fixture(name: &str) -> (Database, Client, StandIn, Magpie) {
    let db = support::database(name);
    alpha(&db);
    let owner = owner_client(&db).await;
    let engine = StandIn::new("check", name);
    fs::create_dir(engine.home.join("routine-checks")).unwrap();
    (db, owner, engine, Magpie::start(Vec::new()))
}

async fn due(db: &Database, owner: &Client, name: &str, script: Option<&str>) {
    let mut args = vec![
        "routine",
        "set",
        "alpha",
        name,
        "--cron",
        "0 0 * * *",
        "--zone",
        "UTC",
        "--prompt",
        "Check for news.",
    ];
    if let Some(file) = script {
        args.extend(["--check-script", file]);
    }
    db.lina_core(&args);
    owner
        .execute(
            "UPDATE public.routines SET next_due = date_trunc('day', now()) WHERE name = $1",
            &[&name],
        )
        .await
        .unwrap();
}

fn executable(engine: &StandIn, body: &str) {
    let path = engine.home.join("routine-checks/test");
    fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

async fn history(core: &Core) -> Value {
    client()
        .get(format!("{}/alpha/automations", core.agents))
        .header("x-lina-token", TOKEN)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap()
}

#[tokio::test]
async fn skip_records_one_fire_without_opening_a_session() {
    let (db, owner, engine, model) = fixture("check_skip").await;
    executable(
        &engine,
        r#"echo 'untrusted'; echo '{"wakeAgent":false}'; echo '  '"#,
    );
    due(&db, &owner, "watch", Some("test")).await;
    let core = engine.core(&db, &model, &[]);
    let fire = wait_until("skip", async || {
        let list = history(&core).await;
        let fire = &list["automations"][0]["fires"][0];
        (fire["outcome"] == "skipped_by_check").then(|| fire.clone())
    })
    .await;
    assert!(fire.get("turn").is_none() && fire.get("reason").is_none());
    for table in [
        "talk.turns",
        "talk.messages",
        "talk.notices",
        "public.pushes",
        "public.outgoing",
    ] {
        assert_eq!(
            scalar::<i64>(&owner, &format!("SELECT count(*) FROM {table}"), &[]).await,
            0,
            "{table}"
        );
    }
    assert!(engine.sent().is_empty());
    assert!(model.requests().is_empty());
}

#[tokio::test]
async fn restart_delivers_an_unstarted_scheduled_turn() {
    let (db, owner, engine, model) = fixture("check_restart").await;
    due(&db, &owner, "watch", None).await;
    let store = Store::connect(&db.app_dsn(), 2).await.unwrap();
    assert_eq!(tick(&store, SystemTime::now().into()).await.turns.len(), 1);
    engine.every(&[
        answer_frame("reply", Some(1), "News"),
        json!({"type":"settled", "says":1, "outcome":"completed"}),
    ]);
    let _core = engine.core(&db, &model, &[]);
    let state = wait_until("turn ended", async || {
        let state: String = scalar(&owner, "SELECT state FROM talk.turns", &[]).await;
        (!matches!(state.as_str(), "queued" | "running")).then_some(state)
    })
    .await;
    assert_eq!(state, "complete");
    assert_eq!(engine.of("say").len(), 1);
}

async fn claim(store: &Store) -> lina_core::scheduler::Check {
    let pass = tick(store, SystemTime::now().into()).await;
    assert!(pass.turns.is_empty());
    assert_eq!(pass.checks.len(), 1);
    pass.checks.into_iter().next().unwrap()
}

async fn wait_state(owner: &Client, expected: &str) {
    wait_until(expected, async || {
        let states: Vec<String> = col(owner, "SELECT state FROM talk.turns", &[]).await;
        (states == [expected]).then_some(())
    })
    .await;
}

#[tokio::test]
async fn an_interrupted_check_keeps_its_original_deadline_and_two_recoveries_queue_once() {
    use lina_core::scheduler::recover;
    let (db, owner, engine, model) = fixture("check_race").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    executable(&engine, "echo started >> starts; exec sleep 120");
    due(&db, &owner, "watch", Some("test")).await;
    let check = claim(&store).await;
    let script = check.run(
        &store,
        &engine.home,
        Path::new(env!("CARGO_BIN_EXE_lina-core")),
    );
    let starts = engine.home.join("routine-checks/starts");
    tokio::select! {
        _ = script => panic!("check finished before interruption"),
        () = wait_until("script started", async || starts.exists().then_some(())) => ()
    }
    let identity = "SELECT check_id::text || check_deadline::text FROM public.fires";
    let original: String = scalar(&owner, identity, &[]).await;
    let core = engine.core(&db, &model, &[]);
    let list = history(&core).await;
    assert!(list["automations"][0]["fires"][0].get("turn").is_none());
    assert!(recover(&store).await.unwrap().is_empty());
    assert_eq!(scalar::<String>(&owner, identity, &[]).await, original);
    assert_eq!(
        scalar::<i64>(&owner, "SELECT count(*) FROM talk.turns", &[]).await,
        0
    );
    assert!(engine.sent().is_empty());
    drop(core);
    let wait: f64 = scalar(
        &owner,
        "SELECT extract(epoch FROM check_deadline - clock_timestamp())::float8 FROM public.fires",
        &[],
    )
    .await;
    assert!(wait > 0. && wait <= 60.);
    tokio::time::sleep(Duration::from_secs_f64(wait)).await;
    let (a, b) = tokio::join!(recover(&store), recover(&store));
    assert_eq!(a.unwrap().len() + b.unwrap().len(), 1);
    assert!(
        check
            .finish(&store, Decision::Skip)
            .await
            .unwrap()
            .is_none()
    );
    engine.every(&[
        answer_frame("answer", Some(1), "News"),
        json!({"type":"settled", "says":1, "outcome":"completed"}),
    ]);
    let core = engine.core(&db, &model, &[]);
    wait_state(&owner, "complete").await;
    assert_eq!(engine.of("say").len(), 1);
    assert_eq!(fs::read_to_string(starts).unwrap(), "started\n");
    let list = history(&core).await;
    let fires = list["automations"][0]["fires"].as_array().unwrap();
    assert_eq!(fires.len(), 1);
    assert!(fires[0]["turn"].is_string() && fires[0].get("outcome").is_none());
}

#[tokio::test]
async fn a_late_skip_cannot_erase_a_failed_turn_after_a_queue_commit_and_restart() {
    let (db, owner, engine, model) = fixture("check_failed").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    due(&db, &owner, "watch", Some("absent")).await;
    let check = claim(&store).await;
    let skip = check
        .run(
            &store,
            &engine.home,
            Path::new(env!("CARGO_BIN_EXE_lina-core")),
        )
        .await
        .unwrap();
    assert_eq!(skip, Decision::Wake);
    let turn = check.finish(&store, skip).await.unwrap().unwrap();
    let cursor = store.last_event().await.unwrap();
    engine.every(&[json!({"type":"settled", "says":1, "outcome":"failed", "error":{"message":"test failure", "model_call":false}})]);
    let core = engine.core(&db, &model, &[]);
    let duplicate = tick(&store, SystemTime::now().into()).await;
    assert!(duplicate.turns.is_empty() && duplicate.checks.is_empty());
    wait_state(&owner, "failed").await;
    let failed = history(&core).await;
    let events = store.events_after(cursor).await.unwrap();
    assert!(
        events
            .iter()
            .any(|event| event.kind == "routine" && event.id == failed["automations"][0]["id"])
    );
    let fires = failed["automations"][0]["fires"].as_array().unwrap();
    assert_eq!(fires.len(), 1);
    assert_eq!(fires[0]["outcome"], "failed");
    assert_eq!(fires[0]["turn"], turn.id.to_string());
    assert!(
        check
            .finish(&store, Decision::Skip)
            .await
            .unwrap()
            .is_none()
    );
    drop(core);
    let core = engine.core(&db, &model, &[]);
    assert_eq!(history(&core).await, failed);
    assert_eq!(engine.of("open").len(), 1);
    assert_eq!(engine.of("say").len(), 1);
}

#[tokio::test]
async fn edits_and_moves_invalidate_checks_even_if_the_routine_is_back_on() {
    use lina_core::scheduler::{Move, RoutineId, recover, routine_move};
    let (db, owner, engine, model) = fixture("check_cancel").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    for name in ["edit", "pause", "remove"] {
        due(&db, &owner, name, Some("test")).await;
        let check = claim(&store).await;
        let sql = "SELECT routine_id FROM public.routines WHERE name = $1";
        let id = RoutineId(scalar(&owner, sql, &[&name]).await);
        if name == "edit" {
            db.lina_core(&["routine", "set", "alpha", name, "--prompt", "Revised"]);
            assert_eq!(
                scalar::<String>(
                    &owner,
                    "SELECT check_script FROM public.routines WHERE name = $1",
                    &[&name]
                )
                .await,
                "test"
            );
        } else {
            let moves = if name == "pause" {
                &[Move::Pause, Move::Resume][..]
            } else {
                &[Move::Remove][..]
            };
            for action in moves {
                assert!(
                    store
                        .shared(async |tx| routine_move(
                            tx,
                            &AgentId::new("alpha"),
                            id,
                            *action,
                            SystemTime::now().into()
                        )
                        .await)
                        .await
                        .unwrap()
                );
            }
        }
        assert!(
            check
                .finish(&store, Decision::Wake)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            check
                .finish(&store, Decision::Skip)
                .await
                .unwrap()
                .is_none()
        );
    }
    owner
        .execute("UPDATE public.fires SET check_deadline = now()", &[])
        .await
        .unwrap();
    assert!(recover(&store).await.unwrap().is_empty());
    let _core = engine.core(&db, &model, &[]);
    assert_eq!(
        scalar::<i64>(
            &owner,
            "SELECT count(*) FROM public.fires WHERE dispatch = 'cancelled' AND turn_id IS NULL",
            &[]
        )
        .await,
        3
    );
    assert_eq!(
        scalar::<i64>(&owner, "SELECT count(*) FROM talk.turns", &[]).await,
        0
    );
}

#[tokio::test]
async fn a_slow_check_neither_blocks_another_routine_nor_stacks_and_an_edit_stops_it() {
    let (db, owner, engine, model) = fixture("check_parallel").await;
    executable(&engine, "echo $$ >> pid; exec sleep 120");
    let pid_file = engine.home.join("routine-checks/pid");
    due(&db, &owner, "slow", Some("test")).await;
    due(&db, &owner, "other", None).await;
    owner
        .execute(
            "UPDATE public.routines SET next_due = next_due - interval '1 day' WHERE name = 'slow'",
            &[],
        )
        .await
        .unwrap();
    engine.every(&[
        answer_frame("answer", Some(1), "News"),
        json!({"type":"settled", "says":1, "outcome":"completed"}),
    ]);
    let _core = engine.core(&db, &model, &[]);
    let pid = wait_until("slow check", async || {
        fs::read_to_string(&pid_file)
            .ok()?
            .trim()
            .parse::<i32>()
            .ok()
    })
    .await;
    wait_state(&owner, "complete").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    owner
        .batch_execute(
            "UPDATE public.routines SET state = 'off' WHERE name = 'other';
             UPDATE public.routines SET next_due = now(), cron = '* * * * *' WHERE name = 'slow'",
        )
        .await
        .unwrap();
    let later = SystemTime::now() + Duration::from_secs(901);
    let batch = tick(&store, later.into()).await;
    assert!(batch.checks.is_empty() && batch.turns.is_empty());
    assert_eq!(
        scalar::<i64>(
            &owner,
            "SELECT count(*) FROM public.fires WHERE dispatch = 'checking'",
            &[]
        )
        .await,
        1
    );
    db.lina_core(&[
        "routine",
        "set",
        "alpha",
        "slow",
        "--prompt",
        "Edited",
        "--check-script",
        "",
    ]);
    let gone = async || {
        (rustix::process::test_kill_process(rustix::process::Pid::from_raw(pid).unwrap())
            == Err(rustix::io::Errno::SRCH))
        .then_some(())
    };
    tokio::time::timeout(Duration::from_secs(5), wait_until("cancelled check", gone))
        .await
        .unwrap();
    assert_eq!(engine.of("say").len(), 1);
    assert!(
        scalar::<bool>(
            &owner,
            "SELECT check_script IS NULL FROM public.routines WHERE name = 'slow'",
            &[]
        )
        .await
    );
}

#[tokio::test]
async fn manual_run_bypasses_the_script_and_invalid_output_only_queues_the_original_prompt() {
    let (db, owner, engine, model) = fixture("check_manual").await;
    executable(&engine, "echo marker >> starts; echo UNTRUSTED_OUTPUT");
    due(&db, &owner, "scheduled", Some("test")).await;
    db.lina_core(&[
        "routine",
        "set",
        "alpha",
        "manual",
        "--cron",
        "0 0 * * *",
        "--zone",
        "UTC",
        "--prompt",
        "Run now.",
        "--state",
        "off",
        "--check-script",
        "test",
    ]);
    let args = server::owner_args(&engine.home);
    engine.every(&[
        answer_frame("answer", Some(1), "News"),
        json!({"type":"settled", "says":1, "outcome":"completed"}),
    ]);
    let core = engine.core(
        &db,
        &model,
        &args.iter().map(String::as_str).collect::<Vec<_>>(),
    );
    wait_state(&owner, "complete").await;
    let id: String = scalar(
        &owner,
        "SELECT routine_id::text FROM public.routines WHERE name = 'manual'",
        &[],
    )
    .await;
    let resp = client()
        .post(format!("{}/alpha/automations/{id}/run", core.agents))
        .header("x-lina-token", TOKEN)
        .header("x-forwarded-for", server::OWNER_ADDRESS)
        .send()
        .await
        .unwrap();
    assert!(resp.status().is_success(), "{resp:?}");
    wait_until("manual and scheduled runs", async || {
        (engine.of("say").len() == 2).then_some(())
    })
    .await;
    assert_eq!(
        fs::read_to_string(engine.home.join("routine-checks/starts")).unwrap(),
        "marker\n"
    );
    let sent = engine.sent_raw();
    assert!(sent.contains("Check for news.") && sent.contains("Run now."));
    assert!(!sent.contains("UNTRUSTED_OUTPUT"));
    assert!(
        !history(&core)
            .await
            .to_string()
            .contains("UNTRUSTED_OUTPUT")
    );
}

#[tokio::test]
async fn restart_never_replays_started_stopped_or_unrelated_turns() {
    let (db, owner, engine, model) = fixture("check_no_replay").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    for name in ["running", "stopped", "started", "unrelated"] {
        due(&db, &owner, name, Some("test")).await;
        let turn = claim(&store)
            .await
            .finish(&store, Decision::Wake)
            .await
            .unwrap()
            .unwrap();
        let sql = match name {
            "running" => "UPDATE talk.turns SET state = 'running' WHERE turn_id = $1",
            "stopped" => {
                "UPDATE talk.turns SET state = 'interrupted', ended_at = now() WHERE turn_id = $1"
            }
            "started" => "UPDATE public.fires SET dispatch = 'started' WHERE turn_id = $1",
            "unrelated" => "UPDATE public.fires SET turn_id = gen_random_uuid() WHERE turn_id = $1",
            _ => unreachable!(),
        };
        owner.execute(sql, &[&turn.id]).await.unwrap();
    }
    let core = engine.core(&db, &model, &[]);
    history(&core).await;
    let states: Vec<String> = col(&owner, "SELECT state FROM talk.turns", &[]).await;
    assert_eq!(states, ["interrupted"; 4]);
    assert!(engine.sent().is_empty());
}

#[tokio::test]
async fn two_wakes_for_one_queue_entry_start_only_one_engine() {
    use lina_core::store::{CoreLock, OwnerStore};
    let (db, mut owner, engine, model) = fixture("check_wakes").await;
    let store = Store::connect(&db.app_dsn(), 8).await.unwrap();
    due(&db, &owner, "watch", Some("test")).await;
    let check = claim(&store).await;
    let turn = check.finish(&store, Decision::Wake).await.unwrap().unwrap();
    let _lock = CoreLock::take(&db.app_dsn()).await.unwrap();
    let tx = owner.transaction().await.unwrap();
    tx.query_one(
        "SELECT turn_id FROM talk.turns WHERE turn_id = $1 FOR UPDATE",
        &[&turn.id],
    )
    .await
    .unwrap();
    engine.every(&[
        answer_frame("answer", Some(1), "News"),
        json!({"type":"settled", "says":1, "outcome":"completed"}),
    ]);
    for n in 0..2 {
        let home = engine.home.join(n.to_string());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let core = lina_core::serve::Core {
            app: None,
            cors: None,
            engine: engine.script.clone(),
            forge: None,
            forge_sync: None,
            goal_driver: false,
            hold: WAIT,
            large_files: lina_core::large_files::LargeFiles::built_in(home.join("large-files")),
            home,
            lease: WAIT,
            model: lina_core::model::Magpie::new(&model.base_url(), server::KEY).unwrap(),
            owner: lina_core::serve::Owner::local(),
            owner_store: OwnerStore::connect(db.owner_dsn().parse().unwrap(), 2)
                .await
                .unwrap(),
            secrets: None,
            spool: None,
            stall: lina_core::goals::STALL,
            store: store.clone(),
            preview_life: WAIT,
            public_url: None,
            screen_summaries: None,
            ticket_life: WAIT,
            engine_limit: lina_core::serve::DEFAULT_ENGINE_LIMIT,
            tool_limit: WAIT,
            token: TOKEN.into(),
        };
        tokio::spawn(lina_core::serve::serve(listener, core));
    }
    wait_until("both starts blocked on the turn", async || {
        let sql = "SELECT count(*) FROM pg_locks WHERE NOT granted AND pid IN (SELECT pid FROM pg_stat_activity WHERE datname = current_database())";
        tx.execute("SELECT pg_stat_clear_snapshot()", &[]).await.unwrap();
        let blocked: i64 = tx.query_one(sql, &[]).await.unwrap().get(0);
        (blocked == 2).then_some(())
    }).await;
    tx.commit().await.unwrap();
    wait_state(&owner, "complete").await;
    assert_eq!(engine.of("open").len(), 1);
    assert_eq!(engine.of("say").len(), 1);
}

#[tokio::test]
async fn routine_set_accepts_only_a_filename_and_keeps_the_previous_value_on_refusal() {
    let (db, owner, engine, model) = fixture("check_tool").await;
    let core = engine.core(&db, &model, &[]);
    let mut calls = Vec::new();
    for (id, file) in [
        ("valid", json!("test")),
        ("path", json!("../test")),
        ("args", json!("test now")),
        ("type", json!(false)),
    ] {
        let args = json!({"name":"watch", "cron":"0 0 * * *", "zone":"UTC", "prompt":"Check for news.", "state":"off", "check_script":file});
        calls.push(
            json!({"type":"tool_call", "id":id, "call":id, "tool":"routine_set", "arguments":args}),
        );
    }
    let words = format!("await:{}", Value::Array(calls));
    let response = client()
        .post(format!("{}/alpha/talk", core.agents))
        .header("x-lina-token", TOKEN)
        .json(&json!({"parts":[{"type":"text", "text":words}]}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    response.text().await.unwrap();
    assert_eq!(engine.answer("valid")["is_error"], false);
    for id in ["path", "args", "type"] {
        assert_eq!(engine.answer(id)["is_error"], true);
    }
    assert_eq!(
        scalar::<String>(
            &owner,
            "SELECT check_script FROM public.routines WHERE name = 'watch'",
            &[]
        )
        .await,
        "test"
    );
}

#[tokio::test]
async fn routine_set_refuses_an_unknown_state_or_a_blank_name_and_changes_nothing() {
    let (db, owner, engine, model) = fixture("check_state").await;
    let core = engine.core(&db, &model, &[]);
    let set = |id: &str, args: Value| json!({"type":"tool_call", "id":id, "call":id, "tool":"routine_set", "arguments":args});
    let named = |name: &str| json!({"name":name, "cron":"0 0 * * *", "zone":"UTC", "prompt":"Check for news."});
    let refused = [
        (
            "active",
            json!({"name":"watch", "state":"active", "prompt":"Changed."}),
        ),
        (
            "upper",
            json!({"name":"watch", "state":"ON", "prompt":"Changed."}),
        ),
        (
            "paused",
            json!({"name":"watch", "state":"paused", "prompt":"Changed."}),
        ),
        (
            "type",
            json!({"name":"watch", "state":false, "prompt":"Changed."}),
        ),
        ("empty", named("")),
        ("blank", named(" \t")),
    ];
    let mut calls = vec![set("create", named("watch"))];
    calls.extend(refused.iter().map(|(id, args)| set(id, args.clone())));
    // Each turn replies: the core runs a turn once more for a message no reply followed (lina#599).
    calls.push(answer_frame("tried", None, "Done."));
    let words = format!("await:{}", Value::Array(calls));
    let say = async |words: String| {
        client()
            .post(format!("{}/alpha/talk", core.agents))
            .header("x-lina-token", TOKEN)
            .json(&json!({"parts":[{"type":"text", "text":words}]}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .text()
            .await
            .unwrap();
    };
    say(words).await;
    assert_eq!(engine.answer("create")["is_error"], false);
    for (id, _) in &refused {
        assert_eq!(engine.answer(id)["is_error"], true, "{id}");
    }
    let stored = async || {
        scalar::<String>(
            &owner,
            "SELECT string_agg(name || '|' || state || '|' || prompt, ',') FROM public.routines",
            &[],
        )
        .await
    };
    assert_eq!(stored().await, "watch|on|Check for news.");

    // An update that leaves the state out keeps a paused routine paused.
    // The core runs the calls of one turn at the same time, so each of these has its own.
    for call in [
        set("pause", json!({"name":"watch", "state":"off"})),
        set("reword", json!({"name":"watch", "prompt":"Check again."})),
    ] {
        let reply = answer_frame(call["id"].as_str().unwrap(), None, "Done.");
        say(format!("await:{}", json!([call, reply]))).await;
    }
    assert_eq!(engine.answer("reword")["is_error"], false);
    assert_eq!(stored().await, "watch|off|Check again.");
}

#[tokio::test]
async fn killing_the_core_stops_the_check_group_without_restarting_the_script() {
    use rustix::process::{Pid, test_kill_process};
    let (db, owner, engine, model) = fixture("check_kill").await;
    executable(&engine, "sleep 12 & echo $$ $! >> pids; wait");
    due(&db, &owner, "watch", Some("test")).await;
    let core = engine.core(&db, &model, &[]);
    let file = engine.home.join("routine-checks/pids");
    let pids = wait_until("script and child started", async || {
        let text = fs::read_to_string(&file).ok()?;
        (text.split_whitespace().count() == 2).then_some(text)
    })
    .await;
    drop(core);
    let core = engine.core(&db, &model, &[]);
    let exited = async || {
        pids.split_whitespace()
            .all(|pid| {
                test_kill_process(Pid::from_raw(pid.parse().unwrap()).unwrap())
                    == Err(rustix::io::Errno::SRCH)
            })
            .then_some(())
    };
    tokio::time::timeout(
        Duration::from_secs(5),
        wait_until("check group exited", exited),
    )
    .await
    .expect("a check survived the core");
    assert_eq!(fs::read_to_string(file).unwrap(), pids);
    assert_eq!(
        history(&core).await["automations"][0]["fires"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(engine.sent().is_empty());
}

#[tokio::test]
async fn custom_check_script_output_is_never_passed_to_the_person_when_the_model_fails() {
    let (db, owner, engine, model) = fixture("check_no_leak").await;
    executable(&engine, "echo 'SCRIPT_SECRET_TEXT_9876'; exit 1");
    due(&db, &owner, "watch", Some("test")).await;
    engine.every(&[json!({
        "type": "settled",
        "says": 1,
        "outcome": "failed",
        "error": {"message": "connection refused", "model_call": false}
    })]);
    let core = engine.core(&db, &model, &[]);
    let fire = wait_until("failed fire with cause", async || {
        let list = history(&core).await;
        let fire = &list["automations"][0]["fires"][0];
        (fire["outcome"] == "failed").then(|| fire.clone())
    })
    .await;
    let reason = fire["reason"].as_str().unwrap();
    assert!(
        reason.contains("model gateway unavailable"),
        "unexpected reason: {reason}"
    );
    assert!(!reason.contains("SCRIPT_SECRET_TEXT_9876"), "{reason}");

    let notices: Vec<String> = owner
        .query("SELECT sentence FROM talk.notices", &[])
        .await
        .unwrap()
        .into_iter()
        .map(|r| r.get(0))
        .collect();
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(
        notices[0].contains("Missed routine 'watch'")
            && notices[0].contains("model gateway unavailable"),
        "{notices:?}"
    );
    for table in ["talk.notices", "public.outgoing", "talk.messages"] {
        let hits = scalar::<i64>(
            &owner,
            &format!(
                "SELECT count(*) FROM {table} AS r WHERE to_jsonb(r)::text LIKE '%SCRIPT_SECRET_TEXT_9876%'"
            ),
            &[],
        )
        .await;
        assert_eq!(hits, 0, "script output leaked into {table}");
    }
    let outgoing_count = scalar::<i64>(
        &owner,
        "SELECT count(*) FROM public.outgoing WHERE kind = 'notice' AND class = 'later'",
        &[],
    )
    .await;
    assert_eq!(outgoing_count, 1);
    assert!(model.requests().is_empty());
}

#[tokio::test]
async fn builtin_check_reports_once_across_restart_and_respects_off() {
    let (db, owner, engine, model) = fixture("check_builtin_restart").await;
    db.lina_core(&[
        "routine",
        "set",
        "alpha",
        "open-count",
        "--cron",
        "0 0 * * *",
        "--zone",
        "UTC",
        "--builtin-check",
        "count",
    ]);
    db.lina_core(&[
        "routine",
        "set",
        "alpha",
        "paused-count",
        "--cron",
        "0 0 * * *",
        "--zone",
        "UTC",
        "--builtin-check",
        "count",
        "--state",
        "off",
    ]);
    owner
        .execute(
            "UPDATE public.routines SET next_due = date_trunc('day', now()) WHERE name IN ('open-count', 'paused-count')",
            &[],
        )
        .await
        .unwrap();
    let core = engine.core(&db, &model, &[]);
    let fire = wait_until("builtin reported", async || {
        let list = history(&core).await;
        let auto = list["automations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["name"] == "open-count")?;
        let fire = auto["fires"].get(0)?;
        (fire["outcome"] == "reported").then(|| fire.clone())
    })
    .await;
    assert!(fire.get("turn").is_none() && fire.get("reason").is_none());

    // Restart core: the same scheduled slot must never report twice, and paused stays silent.
    drop(core);
    let core = engine.core(&db, &model, &[]);
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(
        scalar::<i64>(&owner, "SELECT count(*) FROM public.fires", &[]).await,
        1
    );
    assert_eq!(
        scalar::<i64>(&owner, "SELECT count(*) FROM talk.notices", &[]).await,
        1
    );
    assert_eq!(
        scalar::<i64>(
            &owner,
            "SELECT count(*) FROM public.outgoing WHERE kind = 'report' AND purpose = 'answer' AND class = 'later'",
            &[]
        )
        .await,
        1
    );
    assert_eq!(
        scalar::<i64>(
            &owner,
            "SELECT count(*) FROM talk.messages WHERE source = 'core' AND role = 'assistant' AND turn_id IS NULL",
            &[]
        )
        .await,
        1
    );
    let notices: Value = client()
        .get(format!(
            "{}/notices",
            core.agents.strip_suffix("/agents").unwrap()
        ))
        .header("x-lina-token", TOKEN)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        notices["notices"][0]["sentence"],
        "open-count: 0 open to-dos."
    );
    assert!(engine.sent().is_empty());
    assert!(model.requests().is_empty());
    assert_eq!(
        scalar::<i64>(&owner, "SELECT count(*) FROM goals.acts", &[]).await,
        0
    );
}
