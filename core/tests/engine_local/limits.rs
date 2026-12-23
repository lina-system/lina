use super::*;
use chrono::{DateTime, TimeDelta, Utc};
use lina_core::scheduler::{RoutineChange, cron};
use std::time::SystemTime;

async fn counts(core: &Core, running: usize, waiting: usize) {
    let http = client();
    let url = format!("{}/status/checks", api(core));
    wait_until(
        &format!("{running} running, {waiting} waiting"),
        async || {
            let status: Value = http
                .get(&url)
                .header("x-lina-token", TOKEN)
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json()
                .await
                .unwrap();
            (status["engines"] == json!({"running":running,"waiting":waiting})).then_some(())
        },
    )
    .await;
}

async fn say(core: &Core, agent: &str) -> reqwest::Response {
    client()
        .post(format!("{}/{agent}/talk", core.agents))
        .header("x-lina-token", TOKEN)
        .json(&json!({"parts":[{"type":"text","text":"person-five"}]}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
}

async fn expect_event(response: reqwest::Response, event: &str) {
    let body = tokio::time::timeout(WAIT, response.text())
        .await
        .unwrap()
        .unwrap();
    assert!(
        body.lines()
            .any(|line| line.strip_prefix("event: ") == Some(event)),
        "{body}"
    );
}

#[tokio::test]
async fn person_gets_the_next_reaped_place_ahead_of_queued_routines() {
    let db = support::database("engine_priority");
    alpha(&db);
    let store = Store::connect(&db.app_dsn(), 2).await.unwrap();
    let past = DateTime::<Utc>::from(SystemTime::now()) - TimeDelta::days(800);
    for name in ["bravo", "charlie", "delta", "echo"] {
        db.lina_core(&["agent", "set", name, "--model", "test-model"]);
        let routine = RoutineChange {
            cron: Some("0 0 1 1 *"),
            zone: Some("UTC"),
            prompt: Some("weekly review"),
            check_script: None,
            condition: None,
            on: None,
            ..Default::default()
        };
        cron::set(&store, &AgentId::new(name), "weekly", routine, past)
            .await
            .unwrap()
            .unwrap();
    }
    let stand = StandIn::new("limits", "priority");
    let dir = stand.script.parent().unwrap();
    fs::write(
        &stand.script,
        format!(
            r#"#!/bin/sh
d='{}'
echo '{{"type":"hello","version":1}}'
while IFS= read -r line; do
    case "$line" in
        *'"say"'*) printf '%s\n' "$line" > "$d/$$.say"; echo $$ >> "$d/pids"; break;;
    esac
done
while [ ! -f "$d/$$.go" ] && [ ! -f "$d/all" ]; do sleep 0.02; done
printf '%s\n' '{}' '{{"type":"settled","says":1,"outcome":"completed"}}'
while IFS= read -r line; do :; done
touch "$d/$$.closed"
while [ ! -f "$d/$$.exit" ] && [ ! -f "$d/all" ]; do sleep 0.01; done
"#,
            dir.display(),
            answer_frame("a", None, "Done.")
        ),
    )
    .unwrap();
    let magpie = Magpie::start(vec![]);
    let core = stand.core(&db, &magpie, &["--engine-limit", "2", "--store-pool", "16"]);
    let pids = || {
        fs::read_to_string(dir.join("pids"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    counts(&core, 2, 2).await;
    let person = say(&core, "alpha").await;
    counts(&core, 2, 3).await;
    let first = wait_until("first two engines", async || {
        let started = pids();
        (started.len() == 2).then(|| started[0].clone())
    })
    .await;
    fs::write(dir.join(format!("{first}.go")), "").unwrap();
    wait_until("input closed", async || {
        dir.join(format!("{first}.closed")).exists().then_some(())
    })
    .await;
    counts(&core, 2, 3).await;
    assert_eq!(pids().len(), 2);
    fs::write(dir.join(format!("{first}.exit")), "").unwrap();
    let third = wait_until("third engine", async || pids().get(2).cloned()).await;
    assert!(
        fs::read_to_string(dir.join(format!("{third}.say")))
            .unwrap()
            .contains("person-five")
    );
    #[cfg(target_os = "linux")]
    assert!(!Path::new(&format!("/proc/{first}")).exists());
    counts(&core, 2, 2).await;
    fs::write(dir.join("all"), "").unwrap();
    expect_event(person, "run.completed").await;
    counts(&core, 0, 0).await;
    assert_eq!(pids().len(), 5);
}

#[tokio::test]
async fn a_small_pool_is_refused_and_cancelled_or_failed_starts_leave_the_place_free() {
    let db = support::database("engine_cancel");
    alpha(&db);
    db.lina_core(&["agent", "set", "bravo", "--model", "test-model"]);
    let m = Magpie::start(vec![]);
    let refused = server::command(&db, &m)
        .args(["--engine-limit", "2", "--store-pool", "15"])
        .env_remove("LINA_STORE_DSN")
        .output()
        .unwrap();
    assert!(!refused.status.success());
    assert!(
        String::from_utf8_lossy(&refused.stderr)
            .contains("--store-pool 15 is below the required 16")
    );
    let stand = StandIn::new("limits", "cancel");
    let core = stand.core(&db, &m, &["--engine-limit", "1"]);
    let gate = stand.home.join("release");
    stand.next(&[
        json!({"type":"wait","file":gate}),
        answer_frame("a", None, "Done."),
    ]);
    let running = say(&core, "alpha").await;
    counts(&core, 1, 0).await;
    let waiting = say(&core, "bravo").await;
    counts(&core, 1, 1).await;
    let stop = client()
        .post(format!("{}/bravo/talk/stop", core.agents))
        .header("x-lina-token", TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(stop.status(), 204);
    expect_event(waiting, "run.cancelled").await;
    counts(&core, 1, 0).await;
    fs::write(gate, "").unwrap();
    expect_event(running, "run.completed").await;
    counts(&core, 0, 0).await;
    let script = fs::read(&stand.script).unwrap();
    fs::write(&stand.script, "#!/bin/sh\necho invalid\n").unwrap();
    expect_event(say(&core, "alpha").await, "error").await;
    counts(&core, 0, 0).await;
    fs::remove_file(&stand.script).unwrap();
    expect_event(say(&core, "alpha").await, "error").await;
    counts(&core, 0, 0).await;
    fs::write(&stand.script, script).unwrap();
    fs::set_permissions(&stand.script, fs::Permissions::from_mode(0o755)).unwrap();
    stand.next(&[answer_frame("b", None, "Recovered.")]);
    expect_event(say(&core, "alpha").await, "run.completed").await;
    counts(&core, 0, 0).await;
}
