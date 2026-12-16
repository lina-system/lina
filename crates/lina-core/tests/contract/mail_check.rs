use super::*;
use chrono::Utc;
use lina_core::{
    scheduler::{Decision, RoutineChange, cron, tick::tick},
    store::AgentId,
};
use std::{fs, os::unix::fs::PermissionsExt, path::Path};

fn slot() -> DateTime<Utc> {
    "2096-04-02T00:00:00Z".parse().unwrap()
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

async fn skip_first(f: &Fixture, store: &Store, folder: &Path, at: DateTime<Utc>) -> uuid::Uuid {
    let checks = folder.join("routine-checks");
    fs::create_dir_all(&checks).unwrap();
    let file = checks.join("decision");
    fs::write(&file, "#!/bin/sh\necho '{\"wakeAgent\":false}'\n").unwrap();
    fs::set_permissions(file, fs::Permissions::from_mode(0o700)).unwrap();
    let id = cron::set(
        store,
        &AgentId::new("alpha"),
        "daily",
        RoutineChange {
            cron: Some("0 0 * * *"),
            zone: Some("UTC"),
            prompt: Some("Read the original instruction"),
            check_script: Some("decision"),
            ..Default::default()
        },
        at - chrono::Duration::hours(1),
    )
    .await
    .unwrap()
    .unwrap()
    .0;
    period_restart::declare(f, id).await;
    let mut batch = tick(store, at).await;
    assert!(batch.turns.is_empty());
    assert_eq!(batch.checks.len(), 1);
    let check = batch.checks.pop().unwrap();
    let decision = check
        .run(store, folder, Path::new(env!("CARGO_BIN_EXE_lina-core")))
        .await
        .unwrap();
    assert_eq!(decision, Decision::Skip);
    assert!(check.finish(store, decision).await.unwrap().is_none());
    id
}

#[test]
fn a_skipped_check_keeps_the_due_count_without_waking_the_agent() {
    let db = support::database("skipped_mail");
    let folder = home();

    let first = async {
        let f = launch(&db, folder.clone(), "period@example.test", true).await;
        let store = Store::connect(&db.app_dsn(), 3).await.unwrap();
        let id = skip_first(&f, &store, &folder, slot()).await;
        let c = f.store.client().await.unwrap();
        let fire=c.query_one("SELECT dispatch, outcome, turn_id IS NULL, (SELECT count(*) FROM talk.turns) FROM public.fires WHERE routine_id=$1 AND slot=$2", &[&id,&SystemTime::from(slot())]).await.unwrap();
        assert_eq!(fire.get::<_, String>(0), "skipped");
        assert_eq!(fire.get::<_, String>(1), "skipped_by_check");
        assert!(fire.get::<_, bool>(2));
        assert_eq!(fire.get::<_, i64>(3), 0);
        assert!(f._model.requests().is_empty());
        let counts = period_restart::counts(&f).await;
        println!(
            "SKIP slot={} turns=0 model=0 periods={} records={}",
            slot(),
            counts[0],
            counts[1]
        );
        assert_eq!(counts, [1, 0, 0, 0]);
        let gap = c
            .query_one(
                "SELECT starts_at,ends_at,gap FROM memory.routine_periods",
                &[],
            )
            .await
            .unwrap();
        assert_eq!(
            gap.get::<_, SystemTime>(0),
            SystemTime::from(slot() - chrono::Duration::days(1))
        );
        assert_eq!(gap.get::<_, SystemTime>(1), SystemTime::from(slot()));
        assert_eq!(gap.get::<_, String>(2), "missing_value");
        for _ in 0..2 {
            period_restart::pass(&f).await;
            assert_eq!(period_restart::counts(&f).await, [1, 1, 0, 1]);
        }
        assert!(f._model.requests().is_empty());
        id
    };
    let id = runtime().block_on(first);
    runtime().block_on(async {
        let f = launch(&db, folder, "period@example.test", false).await;
        period_restart::declare(&f, id).await;
        period_restart::pass(&f).await;
        assert_eq!(period_restart::counts(&f).await, [1, 1, 0, 1]);
        let c=f.store.client().await.unwrap();
        let calls=c.query_one("SELECT count(*) FILTER (WHERE purpose='turn'), count(*) FILTER (WHERE purpose='extraction'), (SELECT count(*) FROM talk.turns) FROM public.model_calls",&[]).await.unwrap();
        assert_eq!(calls.get::<_,i64>(0),0);
        assert_eq!(calls.get::<_,i64>(2),1);
        println!("SKIP gap=missing_value backfill=1 repeated=0 restart=0 turn_model=0 extraction={}",calls.get::<_,i64>(1));
    });
}

async fn daily(store: &Store, f: &Fixture) -> uuid::Uuid {
    let start = DateTime::<Utc>::from(SystemTime::now())
        .date_naive()
        .and_hms_opt(0, 0, 0)
        .unwrap()
        .and_utc()
        - chrono::Duration::hours(1);
    let id = cron::set(
        store,
        &AgentId::new("alpha"),
        "daily",
        RoutineChange {
            cron: Some("0 0 * * *"),
            zone: Some("UTC"),
            prompt: Some("Read the original instruction"),
            ..Default::default()
        },
        start,
    )
    .await
    .unwrap()
    .unwrap()
    .0;
    period_restart::declare(f, id).await;
    id
}

async fn ended(f: &Fixture, id: uuid::Uuid, n: i64) {
    let c = f.store.client().await.unwrap();
    tokio::time::timeout(Duration::from_secs(24), async {
        while c
            .query_one(
                "SELECT count(*) FROM public.fires WHERE routine_id=$1 AND dispatch='ended'",
                &[&id],
            )
            .await
            .unwrap()
            .get::<_, i64>(0)
            != n
        {
            tokio::time::sleep(Duration::from_millis(80)).await;
        }
    })
    .await
    .unwrap();
}

async fn unreadable_profile(name: &str, after: usize) {
    let db = support::database(name);
    let f = launch(&db, home(), "period@example.test", true).await;
    let store = Store::connect(&db.app_dsn(), 3).await.unwrap();
    let id = daily(&store, &f).await;
    f.source.lock().unwrap().fail_profile_after = Some(after);
    ended(&f, id, 1).await;
    let c = f.store.client().await.unwrap();
    let gap=c.query_one("SELECT p.gap, r.value, p.id, p.starts_at FROM public.fires f LEFT JOIN public.mail_period_origin o ON o.turn_id=f.turn_id LEFT JOIN memory.routine_periods p ON p.id=o.period_id AND p.ends_at=f.slot LEFT JOIN memory.routine_records r ON r.period_id=p.id WHERE f.routine_id=$1", &[&id]).await.unwrap();
    let reason = gap.get::<_, Option<String>>(0);
    let value = gap.get::<_, Option<i64>>(1);
    let ranges = f.source.lock().unwrap().range_calls.len();
    println!("PROFILE {name} ranges={ranges} reason={reason:?} value={value:?}");
    assert_eq!(ranges, after);
    assert!(f.source.lock().unwrap().fail_profile_after.is_none());
    assert_eq!(reason.as_deref(), Some("read_failed"));
    assert_eq!(value, None);
    let period = gap.get::<_, i64>(2);
    f.source.lock().unwrap().account = "other-period@example.test";
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(605)).await;
    tokio::time::resume();
    tokio::time::timeout(Duration::from_secs(5), async {
        while !c.query_one("SELECT EXISTS(SELECT FROM memory.channel_passes WHERE node='core' AND channel='mail' AND failed_code='bad_response')", &[]).await.unwrap().get::<_,bool>(0) {
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    }).await.unwrap();
    assert_eq!(period_restart::counts(&f).await, [1, 0, 0, 0]);
    f.source.lock().unwrap().account = "period@example.test";
    for _ in 0..2 {
        period_restart::pass(&f).await;
    }
    let record=c.query_one("SELECT period_id,value,backfilled,memory.source_is_live(source_id) FROM memory.routine_records",&[]).await.unwrap();
    assert_eq!(record.get::<_, i64>(0), period);
    assert_eq!(record.get::<_, i64>(1), 1);
    assert!(record.get::<_, bool>(2) && record.get::<_, bool>(3));
    let start = DateTime::<Utc>::from(gap.get::<_, SystemTime>(3)).timestamp() - 1;
    let query = format!("after%3A{start}+");
    let calls = f.source.lock().unwrap().range_calls.clone();
    assert_eq!(
        calls.iter().filter(|q| q.contains(&query)).count(),
        after + 1,
        "{calls:?}"
    );
    assert_eq!(
        c.query_one(
            "SELECT count(*) FROM public.model_calls WHERE purpose='turn'",
            &[]
        )
        .await
        .unwrap()
        .get::<_, i64>(0),
        1
    );
    println!("PROFILE {name} other=0 backfill=1 repeated=0 original_calls=1");
}

#[tokio::test]
async fn profile_failure_before_listing() {
    unreadable_profile("initial_profile", 0).await;
}

#[tokio::test]
async fn profile_failure_after_listing() {
    unreadable_profile("final_profile", 1).await;
}

async fn patch_settings(store: &Store, patch: serde_json::Value) {
    use lina_core::settings::{SettingsEdit, SettingsWrite, settings_revision, settings_write};
    let result = store
        .shared(async |tx| {
            let etag = settings_revision(tx, None)
                .await?
                .unwrap()
                .etag_with(&lina_core::goals::person(tx).await?, false);
            settings_write(
                tx,
                &etag,
                SettingsEdit::Patch(&patch),
                &json!({"kind":"owner"}),
                false,
            )
            .await
        })
        .await
        .unwrap();
    assert!(matches!(result, SettingsWrite::Written{changes,..} if !changes.is_empty()));
}
async fn changed_settings(name: &str, patches: Vec<serde_json::Value>, valid: bool) {
    let db = support::database(name);
    let folder = home();
    let f = launch(&db, folder.clone(), "period@example.test", true).await;
    let store = Store::connect(&db.app_dsn(), 3).await.unwrap();
    let at = DateTime::<Utc>::from(SystemTime::now())
        .date_naive()
        .and_hms_opt(0, 0, 0)
        .unwrap()
        .and_utc()
        - chrono::Duration::days(1);
    let id = skip_first(&f, &store, &folder, at).await;
    // A missing check wakes the next slot with the same routine revision.
    fs::remove_file(folder.join("routine-checks/decision")).unwrap();
    assert_eq!(period_restart::counts(&f).await, [1, 0, 0, 0]);
    if patches.is_empty() {
        cron::set(
            &store,
            &AgentId::new("alpha"),
            "daily",
            RoutineChange {
                prompt: Some("Updated instruction"),
                ..Default::default()
            },
            at,
        )
        .await
        .unwrap()
        .unwrap();
    }
    for patch in patches {
        patch_settings(&store, patch).await;
    }
    period_restart::pass(&f).await;
    ended(&f, id, 1).await;
    period_restart::pass(&f).await;
    let c = f.store.client().await.unwrap();
    let row=c.query_one("SELECT count(*) FILTER(WHERE backfilled AND p.ends_at=$1),count(*) FILTER(WHERE NOT backfilled AND p.starts_at=$1),count(*),(SELECT count(*) FROM public.model_calls WHERE purpose='turn') FROM memory.routine_periods p JOIN memory.routine_records r ON r.period_id=p.id",&[&SystemTime::from(at)]).await.unwrap();
    let actual = [0, 1, 2, 3].map(|i| row.get::<_, i64>(i));
    println!("SETTINGS {name} [backfill,new,total,turn]={actual:?}");
    assert_eq!(actual, if valid { [1, 1, 2, 1] } else { [0, 0, 0, 1] });
}
#[tokio::test]
async fn settings_cache_alert() {
    changed_settings(
        "cache_alert",
        vec![json!({"cache_break_alert":{"enabled":true,"threshold_micro_usd":16000}})],
        true,
    )
    .await;
}
#[tokio::test]
async fn settings_mail_changed() {
    changed_settings(
        "mail_changed",
        vec![
            json!({"channel_readers":{"mail":{"item":"Other Reader"}}}),
            json!({"channel_readers":{"mail":{"item":"Mail Reader"}}}),
        ],
        false,
    )
    .await;
}
#[tokio::test]
async fn settings_mail_disabled() {
    changed_settings(
        "mail_disabled",
        vec![
            json!({"channels":{"mail":false}}),
            json!({"channels":{"mail":true}}),
        ],
        false,
    )
    .await;
}
#[tokio::test]
async fn settings_routine_changed() {
    changed_settings("routine_changed", vec![], false).await;
}

#[tokio::test]
async fn settings_disabled_during_count() {
    let db = support::database("disabled_during_count");
    let f = launch(&db, home(), "period@example.test", true).await;
    let store = Store::connect(&db.app_dsn(), 3).await.unwrap();
    let gate = Arc::new(tokio::sync::Barrier::new(2));
    f.source.lock().unwrap().gate = Some(gate.clone());
    let id = daily(&store, &f).await;
    tokio::time::timeout(Duration::from_secs(20), gate.wait())
        .await
        .unwrap();
    patch_settings(&store, json!({"channels":{"mail":false}})).await;
    gate.wait().await;
    ended(&f, id, 1).await;
    assert_eq!(period_restart::counts(&f).await, [0; 4]);
}

fn pending_check(name: &str, wake: bool, pause: bool) {
    use lina_core::scheduler::{Move, RoutineId, routine_move};
    let db = support::database(name);
    let folder = home();

    let run = wake && !pause;
    let first = async {
        let f = launch(&db, folder.clone(), "period@example.test", true).await;
        let store = Store::connect(&db.app_dsn(), 3).await.unwrap();
        let prior = slot() - chrono::Duration::days(1);
        let id = skip_first(&f, &store, &folder, prior).await;
        let core = Path::new(env!("CARGO_BIN_EXE_lina-core"));
        period_restart::pass(&f).await;
        assert_eq!(period_restart::counts(&f).await, [1, 1, 0, 1]);
        let dir = folder.join("routine-checks");
        fs::write(dir.join("decision"),format!("#!/bin/sh\ntouch started\nwhile [ ! -f continue ]; do sleep 0.02; done\necho '{{\"wakeAgent\":{wake}}}'\n")).unwrap();
        let check = tick(&store, slot()).await.checks.pop().unwrap();
        let change = async {
            tokio::time::timeout(Duration::from_secs(5), async {
                while !dir.join("started").exists() {
                    tokio::time::sleep(Duration::from_millis(15)).await;
                }
            })
            .await
            .unwrap();
            if pause {
                assert!(
                    store
                        .shared(async |tx| routine_move(
                            tx,
                            &AgentId::new("alpha"),
                            RoutineId(id),
                            Move::Pause,
                            slot()
                        )
                        .await)
                        .await
                        .unwrap()
                );
            } else {
                let body = json!({"revision":f.revision(id).await,"account":"period@example.test"});
                assert_eq!(
                    f.declaration("alpha", id, true, Method::DELETE, body).await,
                    204
                );
            }
            fs::write(dir.join("continue"), "").unwrap();
        };
        let (decision, ()) = tokio::join!(check.run(&store, &folder, core), change);
        let decision = decision.unwrap();
        let queued = check.finish(&store, decision).await.unwrap().is_some();
        let c = f.store.client().await.unwrap();
        let row=c.query_one("SELECT dispatch,next_due FROM public.fires JOIN public.routines USING(routine_id) WHERE routine_id=$1 AND slot=$2",&[&id,&SystemTime::from(slot())]).await.unwrap();
        let dispatch = row.get::<_, String>(0);
        println!("RELEASE {name} decision={decision:?} queued={queued} dispatch={dispatch}");
        assert_eq!(
            dispatch,
            if pause {
                "cancelled"
            } else if wake {
                "queued"
            } else {
                "skipped"
            }
        );
        assert_eq!(queued, run);
        if !pause {
            assert_eq!(
                row.get::<_, SystemTime>(1),
                SystemTime::from(slot() + chrono::Duration::days(1))
            );
        }
        assert!(check.finish(&store, decision).await.unwrap().is_none());
        let repeated = tick(&store, slot()).await;
        assert!(repeated.checks.is_empty() && repeated.turns.is_empty());
        assert_eq!(period_restart::counts(&f).await, [1, 1, 0, 1]);
        id
    };
    let id = runtime().block_on(first);
    for attempt in 0..2 {
        runtime().block_on(async {
            let f = launch(&db, folder.clone(), "period@example.test", false).await;
            if run {
                ended(&f, id, 1).await;
            }
            period_restart::pass(&f).await;
            assert_eq!(period_restart::counts(&f).await, [1, 1, 0, 1]);
            let c = f.store.client().await.unwrap();
            let calls = c
                .query_one(
                    "SELECT count(*) FROM public.model_calls WHERE purpose='turn'",
                    &[],
                )
                .await
                .unwrap()
                .get::<_, i64>(0);
            assert_eq!(calls, i64::from(run));
            if run && attempt == 0 {
                assert!(
                    f._model
                        .requests()
                        .iter()
                        .any(|r| r.body.to_string().contains("Read the original instruction"))
                );
            }
            println!("RELEASE {name} restart={attempt} total_turns={calls} prior=1 new=0");
        });
    }
}
#[test]
fn held_check_release_wake() {
    pending_check("release_wake", true, false);
}
#[test]
fn held_check_release_skip() {
    pending_check("release_skip", false, false);
}
#[test]
fn held_check_pause() {
    pending_check("pause_check", true, true);
}

#[tokio::test]
async fn release_does_not_wait_for_backfill_read() {
    let db = support::database("release_during_backfill");
    let folder = home();
    let f = launch(&db, folder.clone(), "period@example.test", true).await;
    let store = Store::connect(&db.app_dsn(), 3).await.unwrap();
    let id = skip_first(&f, &store, &folder, slot()).await;
    let body = json!({"revision":f.revision(id).await,"account":"period@example.test"});
    let gate = Arc::new(tokio::sync::Barrier::new(2));
    {
        let mut source = f.source.lock().unwrap();
        source.gate_query = format!(
            "after%3A{}+",
            (slot() - chrono::Duration::days(1)).timestamp() - 1
        );
        source.gate = Some(gate.clone());
    }
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(605)).await;
    tokio::time::resume();
    tokio::time::timeout(Duration::from_secs(5), gate.wait())
        .await
        .unwrap();
    let release = f.declaration("alpha", id, true, Method::DELETE, body);
    let status = tokio::time::timeout(Duration::from_secs(1), release)
        .await
        .expect("release blocked on the pending mailbox read");
    assert_eq!(status, 204);
    let profiles = f.source.lock().unwrap().profiles;
    gate.wait().await;
    tokio::time::timeout(Duration::from_secs(5), async {
        while f.source.lock().unwrap().profiles == profiles {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
    period_restart::pass(&f).await;
    assert_eq!(period_restart::counts(&f).await, [1, 0, 0, 0]);
    assert!(f._model.requests().is_empty());
}
