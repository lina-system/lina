use super::*;
use chrono::{DateTime, TimeDelta, Utc};
use lina_core::scheduler::{RoutineChange, cron};
use std::sync::Arc;
use std::time::SystemTime;
use tokio::sync::Barrier;
use uuid::Uuid;

const GROUP: usize = 10;
const RECALL_RECORDS: usize = 6;
const MOCK_INPUT_TOKENS: u64 = 100;
const MOCK_OUTPUT_TOKENS: u64 = 20;

async fn status_engines(core: &Core) -> (usize, usize) {
    let url = format!("{}/status/checks", api(core));
    let status: Value = client()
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
    (
        status["engines"]["running"].as_u64().unwrap() as usize,
        status["engines"]["waiting"].as_u64().unwrap() as usize,
    )
}

async fn counts(core: &Core, running: usize, waiting: usize) {
    wait_until(
        &format!("{running} running, {waiting} waiting"),
        async || (status_engines(core).await == (running, waiting)).then_some(()),
    )
    .await;
}

fn write_admission_engine(stand: &StandIn) -> PathBuf {
    let dir = stand.script.parent().unwrap().to_path_buf();
    fs::write(
        &stand.script,
        format!(
            r#"#!/bin/sh
d='{}'
echo '{{"type":"hello","version":1}}'
say=''
while IFS= read -r line; do
    case "$line" in
        *'"say"'*)
            say="$line"
            printf '%s\n' "$line" > "$d/$$.say.tmp"
            mv "$d/$$.say.tmp" "$d/$$.say"
            echo $$ >> "$d/pids"
            break;;
    esac
done
word=$(printf '%s' "$say" | sed -n 's/.*\[q:\(plot[0-9]*\)\].*/\1/p')
case "$say" in
    *'[gate]'*)
        while [ ! -f "$d/$$.go" ] && [ ! -f "$d/open" ]; do sleep 0.02; done
        ;;
esac
printf '{{"type":"line","line":"{{\\"type\\":\\"message\\",\\"id\\":\\"tc-%s\\",\\"message\\":{{\\"role\\":\\"assistant\\",\\"timestamp\\":1,\\"content\\":[{{\\"type\\":\\"toolCall\\",\\"id\\":\\"c-%s\\",\\"name\\":\\"search\\",\\"arguments\\":{{\\"query\\":\\"%s\\"}}}}]}}}}"}}\n' "$$" "$$" "$word"
printf '{{"type":"tool_call","id":"c-%s","call":"call_%s","tool":"search","arguments":{{"query":"%s"}}}}\n' "$$" "$$" "$word"
while IFS= read -r line; do
    case "$line" in
        *'"tool_result"'*)
            printf '%s\n' "$line" > "$d/$$.tool_result.tmp"
            mv "$d/$$.tool_result.tmp" "$d/$$.tool_result"
            break;;
    esac
done
printf '{{"type":"line","line":"{{\\"type\\":\\"message\\",\\"id\\":\\"tr-%s\\",\\"message\\":{{\\"role\\":\\"toolResult\\",\\"toolCallId\\":\\"c-%s\\",\\"toolName\\":\\"search\\",\\"content\\":[{{\\"type\\":\\"text\\",\\"text\\":\\"ok\\"}}],\\"isError\\":false}}}}"}}\n' "$$" "$$"
printf '{{"type":"line","line":"{{\\"type\\":\\"message\\",\\"id\\":\\"a-%s\\",\\"message\\":{{\\"role\\":\\"assistant\\",\\"content\\":[{{\\"type\\":\\"text\\",\\"text\\":\\"Done for %s.\\"}}]}}}}"}}\n' "$$" "$word"
printf '{{"type":"usage","model":"test-model","measured":true,"provided":["input","output","cache_read","cache_write"],"prompt_tokens":{MOCK_INPUT_TOKENS},"input":{MOCK_INPUT_TOKENS},"output":{MOCK_OUTPUT_TOKENS},"cache_read":0,"cache_write":0,"started_at":1,"duration_ms":5,"failed":false}}\n'
printf '{{"type":"settled","says":1,"outcome":"completed"}}\n'
while IFS= read -r line; do :; done
touch "$d/$$.closed"
if [ -f "$d/hold_exit" ]; then
    while [ ! -f "$d/$$.exit" ] && [ ! -f "$d/exit_all" ]; do sleep 0.01; done
fi
"#,
            dir.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&stand.script, fs::Permissions::from_mode(0o755)).unwrap();
    dir
}

async fn seed_agent(db: &Database, agent: &str, rounds: usize) {
    db.lina_core(&["agent", "set", agent, "--model", "test-model"]);
    let grouped = GROUP * rounds;
    let lines = grouped.max(20);
    let owner = owner_client(db).await;
    owner
        .batch_execute(&format!(
            "INSERT INTO memory.lines (agent_id, who, at, grade, text)
             SELECT '{agent}', 'survey', DATE '2026-01-01' + (i % 300), 'agent',
                    'Survey note ' || i || ': a ' || (ARRAY['marmot', 'heron', 'otter', 'lynx', 'ibex'])[1 + i % 5]
                    || CASE WHEN i <= {grouped} THEN ' was seen on plot' || lpad(((i - 1) / {GROUP})::text, 4, '0')
                            ELSE ' was seen near the ridge' END || '.'
             FROM generate_series(1, {lines}) AS i"
        ))
        .await
        .unwrap();
}

async fn talk_body(core: &Core, agent: &str, text: &str, after_this: bool) -> String {
    let body = if after_this {
        json!({"parts":[{"type":"text","text":text}],"after_this":true})
    } else {
        json!({"parts":[{"type":"text","text":text}]})
    };
    let resp = client()
        .post(format!("{}/{agent}/talk", core.agents))
        .header("x-lina-token", TOKEN)
        .json(&body)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    tokio::time::timeout(WAIT, resp.text())
        .await
        .unwrap()
        .unwrap()
}

fn has_event(body: &str, event: &str) -> bool {
    body.lines()
        .any(|line| line.strip_prefix("event: ") == Some(event))
}

fn pids_in(dir: &Path) -> Vec<String> {
    fs::read_to_string(dir.join("pids"))
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

fn verify_tool_result_for(dir: &Path, word: &str) {
    let mut found = false;
    for entry in fs::read_dir(dir).unwrap().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.ends_with(".tool_result") {
            continue;
        }
        let pid = name.strip_suffix(".tool_result").unwrap();
        let say = fs::read_to_string(dir.join(format!("{pid}.say"))).unwrap_or_default();
        if !say.contains(&format!("[q:{word}]")) {
            continue;
        }
        let frame: Value =
            serde_json::from_str(&fs::read_to_string(entry.path()).unwrap()).unwrap();
        let result_text = frame["text"].as_str().unwrap();
        let parsed: Value = serde_json::from_str(result_text).unwrap();
        let hits = parsed["hits"].as_array().unwrap();
        assert_eq!(hits.len(), RECALL_RECORDS, "hits for {word}: {result_text}");
        assert!(
            hits.iter()
                .all(|h| h["excerpt"].as_str().is_some_and(|e| e.contains(word))),
            "missing {word} in hits: {result_text}"
        );
        found = true;
        break;
    }
    assert!(found, "no tool_result recorded for {word}");
}

async fn verify_turn_row(store: &Store, agent: &str, want_state: &str, expect_usage: bool) {
    let rows = wait_until(&format!("{agent} turn row {want_state}"), async || {
        let rows: Vec<(i64, String, Option<Value>)> = store
            .scoped(&AgentId::new(agent), async |tx| {
                Ok(tx
                    .query("SELECT seq, state, usage FROM talk.turns ORDER BY seq", &[])
                    .await?
                    .into_iter()
                    .map(|r| (r.get(0), r.get(1), r.get(2)))
                    .collect())
            })
            .await
            .unwrap();
        rows.last()
            .is_some_and(|(_, state, _)| state == want_state)
            .then_some(rows)
    })
    .await;
    let (_, state, usage) = rows.last().unwrap();
    assert_eq!(state, want_state, "{agent} rows: {rows:?}");
    if expect_usage {
        let usage = usage
            .clone()
            .unwrap_or_else(|| panic!("{agent} missing persisted usage; rows: {rows:?}"));
        assert_eq!(
            usage["prompt_tokens"],
            json!(MOCK_INPUT_TOKENS),
            "{agent}: {usage}"
        );
        assert_eq!(
            usage["completion_tokens"],
            json!(MOCK_OUTPUT_TOKENS),
            "{agent}: {usage}"
        );
        assert_eq!(
            usage["total_tokens"],
            json!(MOCK_INPUT_TOKENS + MOCK_OUTPUT_TOKENS),
            "{agent}: {usage}"
        );
    }
}

#[tokio::test]
async fn default_limit_four_handles_1_4_8_bursts_and_mixed_priority() {
    let db = support::database("admission_bursts");
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let agents = ["p0", "p1", "p2", "p3", "p4", "p5", "p6", "p7"];
    for agent in agents {
        seed_agent(&db, agent, 4).await;
    }
    let stand = StandIn::new("admission", "bursts");
    let dir = write_admission_engine(&stand);
    let magpie = Magpie::start(vec![]);
    // No --engine-limit passed: exercises DEFAULT_ENGINE_LIMIT (4) and its default store pool (17).
    let core = stand.core(&db, &magpie, &[]);

    for (count, round, gated) in [(1usize, 0usize, false), (4, 1, true), (8, 2, true)] {
        let _ = fs::remove_file(dir.join("open"));
        let barrier = Arc::new(Barrier::new(count));
        let mut tasks = Vec::new();
        for (i, agent) in agents.iter().take(count).enumerate() {
            let word = format!("plot{round:04}");
            let msg = if gated {
                format!("[gate] [q:{word}] burst-{count}-{i}")
            } else {
                format!("[q:{word}] burst-{count}-{i}")
            };
            let agents_url = core.agents.clone();
            let agent = (*agent).to_owned();
            let barrier = Arc::clone(&barrier);
            tasks.push(tokio::spawn(async move {
                barrier.wait().await;
                let resp = client()
                    .post(format!("{agents_url}/{agent}/talk"))
                    .header("x-lina-token", TOKEN)
                    .json(&json!({"parts":[{"type":"text","text":msg}]}))
                    .send()
                    .await
                    .unwrap()
                    .error_for_status()
                    .unwrap();
                let body = tokio::time::timeout(WAIT, resp.text())
                    .await
                    .unwrap()
                    .unwrap();
                (agent, word, body)
            }));
        }
        if gated {
            let want_wait = count.saturating_sub(4);
            counts(&core, 4, want_wait).await;
            fs::write(dir.join("open"), "").unwrap();
        }
        for task in tasks {
            let (agent, word, body) = task.await.unwrap();
            assert!(has_event(&body, "tool.started"), "{agent}: {body}");
            assert!(has_event(&body, "tool.completed"), "{agent}: {body}");
            assert!(has_event(&body, "run.completed"), "{agent}: {body}");
            assert!(
                body.contains(&format!("Done for {word}.")),
                "{agent}: {body}"
            );
            verify_tool_result_for(&dir, &word);
            verify_turn_row(&store, &agent, "complete", true).await;
        }
        counts(&core, 0, 0).await;
    }

    // Separate DB & core for mixed priority: 4 occupying routines, 1 queued routine, 1 arriving person.
    let mixed_db = support::database("admission_mixed");
    let mixed_store = Store::connect(&mixed_db.app_dsn(), 4).await.unwrap();
    let routines = ["r0", "r1", "r2", "r3", "r4"];
    let past = DateTime::<Utc>::from(SystemTime::now()) - TimeDelta::days(800);
    for (i, name) in routines.iter().enumerate() {
        seed_agent(&mixed_db, name, 2).await;
        let prompt = format!("[gate] [q:plot0000] routine-{i}");
        let routine = RoutineChange {
            cron: Some("0 0 1 1 *"),
            zone: Some("UTC"),
            prompt: Some(&prompt),
            check_script: None,
            condition: None,
            on: None,
            ..Default::default()
        };
        cron::set(&mixed_store, &AgentId::new(*name), "bench", routine, past)
            .await
            .unwrap()
            .unwrap();
    }
    seed_agent(&mixed_db, "pmix", 2).await;
    let mstand = StandIn::new("admission", "mixed");
    let mdir = write_admission_engine(&mstand);
    fs::write(mdir.join("hold_exit"), "").unwrap();
    let mcore = mstand.core(&mixed_db, &magpie, &[]);

    counts(&mcore, 4, 1).await;
    let person = client()
        .post(format!("{}/pmix/talk", mcore.agents))
        .header("x-lina-token", TOKEN)
        .json(&json!({"parts":[{"type":"text","text":"[gate] [q:plot0001] person-mixed"}]}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    counts(&mcore, 4, 2).await;
    let first = wait_until("first four engines", async || {
        let started = pids_in(&mdir);
        (started.len() == 4).then(|| started[0].clone())
    })
    .await;
    fs::write(mdir.join(format!("{first}.go")), "").unwrap();
    wait_until("released engine closed input", async || {
        mdir.join(format!("{first}.closed")).exists().then_some(())
    })
    .await;
    // Still occupied until the child is reaped.
    counts(&mcore, 4, 2).await;
    assert_eq!(pids_in(&mdir).len(), 4);
    fs::write(mdir.join(format!("{first}.exit")), "").unwrap();
    let fifth = wait_until("fifth engine", async || pids_in(&mdir).get(4).cloned()).await;
    let fifth_say = fs::read_to_string(mdir.join(format!("{fifth}.say"))).unwrap();
    assert!(
        fifth_say.contains("person-mixed"),
        "expected person ahead of queued routine, got {fifth_say}"
    );
    fs::write(mdir.join("open"), "").unwrap();
    fs::write(mdir.join("exit_all"), "").unwrap();
    let person_body = tokio::time::timeout(WAIT, person.text())
        .await
        .unwrap()
        .unwrap();
    assert!(has_event(&person_body, "run.completed"), "{person_body}");
    assert!(person_body.contains("Done for plot0001."), "{person_body}");
    counts(&mcore, 0, 0).await;
    assert_eq!(pids_in(&mdir).len(), 6);
    verify_tool_result_for(&mdir, "plot0000");
    verify_tool_result_for(&mdir, "plot0001");
    for name in routines {
        verify_turn_row(&mixed_store, name, "complete", true).await;
    }
    verify_turn_row(&mixed_store, "pmix", "complete", true).await;
}

#[tokio::test]
async fn one_conversation_serializes_and_cancel_or_failed_start_return_places() {
    let db = support::database("admission_release");
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    for agent in ["alpha", "f1", "f2", "f3", "f4"] {
        seed_agent(&db, agent, 4).await;
    }
    let stand = StandIn::new("admission", "release");
    let dir = write_admission_engine(&stand);
    let magpie = Magpie::start(vec![]);
    let core = stand.core(&db, &magpie, &[]);

    // 1. One conversation serializes two after_this turns and holds only one engine place.
    let first_req = client()
        .post(format!("{}/alpha/talk", core.agents))
        .header("x-lina-token", TOKEN)
        .json(&json!({"parts":[{"type":"text","text":"[gate] [q:plot0000] first"}],"after_this":true}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let first_pid = wait_until("first conversation engine", async || {
        let p = pids_in(&dir);
        (p.len() == 1).then(|| p[0].clone())
    })
    .await;
    let second_req = client()
        .post(format!("{}/alpha/talk", core.agents))
        .header("x-lina-token", TOKEN)
        .json(&json!({"parts":[{"type":"text","text":"[q:plot0001] second"}],"after_this":true}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    counts(&core, 1, 0).await;
    assert_eq!(pids_in(&dir).len(), 1);
    fs::write(dir.join(format!("{first_pid}.go")), "").unwrap();
    let first_body = tokio::time::timeout(WAIT, first_req.text())
        .await
        .unwrap()
        .unwrap();
    let second_body = tokio::time::timeout(WAIT, second_req.text())
        .await
        .unwrap()
        .unwrap();
    assert!(has_event(&first_body, "run.completed"), "{first_body}");
    assert!(
        second_body.contains(r#""delivery":"queued""#),
        "{second_body}"
    );
    assert!(has_event(&second_body, "run.completed"), "{second_body}");
    assert_eq!(pids_in(&dir).len(), 2);
    verify_tool_result_for(&dir, "plot0000");
    verify_tool_result_for(&dir, "plot0001");
    verify_turn_row(&store, "alpha", "complete", true).await;
    counts(&core, 0, 0).await;

    // 2. Cancelling a queued turn while all 4 default places are full returns the waiter cleanly.
    let mut holders = Vec::new();
    for agent in ["f1", "f2", "f3", "f4"] {
        holders.push(
            client()
                .post(format!("{}/{agent}/talk", core.agents))
                .header("x-lina-token", TOKEN)
                .json(&json!({"parts":[{"type":"text","text":"[gate] [q:plot0002] hold"}]}))
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap(),
        );
    }
    counts(&core, 4, 0).await;
    let queued = client()
        .post(format!("{}/alpha/talk", core.agents))
        .header("x-lina-token", TOKEN)
        .json(&json!({"parts":[{"type":"text","text":"[q:plot0003] cancel-me"}]}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    counts(&core, 4, 1).await;
    let stop = client()
        .post(format!("{}/alpha/talk/stop", core.agents))
        .header("x-lina-token", TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(stop.status(), 204);
    let q_body = tokio::time::timeout(WAIT, queued.text())
        .await
        .unwrap()
        .unwrap();
    assert!(has_event(&q_body, "run.cancelled"), "{q_body}");
    counts(&core, 4, 0).await;
    fs::write(dir.join("open"), "").unwrap();
    for holder in holders {
        let body = tokio::time::timeout(WAIT, holder.text())
            .await
            .unwrap()
            .unwrap();
        assert!(has_event(&body, "run.completed"), "{body}");
    }
    counts(&core, 0, 0).await;

    // 3. Invalid and missing engine starts return their places, then a valid turn recovers cleanly.
    let saved = fs::read(&stand.script).unwrap();
    fs::write(&stand.script, "#!/bin/sh\necho invalid\n").unwrap();
    let bad = talk_body(&core, "alpha", "[q:plot0003] bad-start", false).await;
    assert!(has_event(&bad, "error"), "{bad}");
    counts(&core, 0, 0).await;
    fs::remove_file(&stand.script).unwrap();
    let missing = talk_body(&core, "alpha", "[q:plot0003] missing-start", false).await;
    assert!(has_event(&missing, "error"), "{missing}");
    counts(&core, 0, 0).await;
    fs::write(&stand.script, saved).unwrap();
    fs::set_permissions(&stand.script, fs::Permissions::from_mode(0o755)).unwrap();
    let recovered = talk_body(&core, "alpha", "[q:plot0003] recovered", false).await;
    assert!(has_event(&recovered, "run.completed"), "{recovered}");
    assert!(recovered.contains("Done for plot0003."), "{recovered}");
    verify_tool_result_for(&dir, "plot0003");
    verify_turn_row(&store, "alpha", "complete", true).await;
    counts(&core, 0, 0).await;
}

async fn say(core: &Core, path: &str, message: &Value) -> reqwest::Response {
    client()
        .post(format!("{}{path}", api(core)))
        .header("x-lina-token", TOKEN)
        .json(message)
        .send()
        .await
        .unwrap()
}

fn message(text: &str) -> Value {
    json!({"id": Uuid::new_v4(), "parts": [{"type": "text", "text": text}]})
}

async fn announced(owner: &Client) -> i64 {
    let talk = "SELECT count(*) FROM public.events WHERE source = 'talk' AND kind = 'message' AND id = 'alpha'";
    scalar(owner, talk, &[]).await
}

async fn announced_times(owner: &Client, times: i64) {
    wait_until(&format!("not announced {times} times"), async || {
        (announced(owner).await == times).then_some(())
    })
    .await;
}

async fn all_turns_ended(owner: &Client) {
    const PENDING: &str = "SELECT count(*) FROM talk.turns WHERE state IN ('queued', 'running')";
    wait_until("a turn never ended", async || {
        (scalar::<i64>(owner, PENDING, &[]).await == 0).then_some(())
    })
    .await;
}

/// The talk paths of alpha's own conversation and of an open goal's.
async fn both_talks(db: &Database, owner: &Client) -> [String; 2] {
    alpha(db);
    let conversation: Uuid = scalar(
        owner,
        "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
         VALUES (gen_random_uuid(), 'alpha', 'goal', 'You drive one goal of alpha.') RETURNING conversation_id",
        &[],
    )
    .await;
    let goal = Store::connect(&db.app_dsn(), 1)
        .await
        .unwrap()
        .shared(async |tx| {
            let agent = AgentId::new("alpha");
            let (title, done_when) = ("Find chair vendors", "Five vendors.");
            lina_core::goals::goal_open(tx, &agent, conversation, title, done_when, None, None)
                .await
        })
        .await
        .unwrap();
    [
        "/agents/alpha/talk".to_owned(),
        format!("/goals/items/{}/talk", goal.0),
    ]
}

#[tokio::test]
async fn a_message_is_announced_once_while_its_turn_runs() {
    let db = support::database("admission_announced");
    let owner = owner_client(&db).await;
    let [chat, goal] = both_talks(&db, &owner).await;
    let id = goal.split('/').nth(3).unwrap();
    let through_intake = format!("Please update goal:{id} with the new draft");
    let stand = StandIn::new("admission", "announced");
    let magpie = Magpie::start(vec![]);
    let core = stand.core(&db, &magpie, &[]);

    let mut seen = announced(&owner).await;
    for (n, (path, text)) in [
        (&chat, "What is left to do?"),
        (&goal, "What is left to do?"),
        (&chat, through_intake.as_str()),
    ]
    .into_iter()
    .enumerate()
    {
        let gate = stand.home.join(format!("gate-{n}"));
        stand.next(&[
            json!({"type": "wait", "file": gate}),
            answer_frame(&format!("a{n}"), Some(1), "Done."),
        ]);
        let message = message(text);
        let first = say(&core, path, &message).await;
        assert_eq!(first.status(), 200, "{path}: {text}");
        wait_until("the engine never heard the message", async || {
            (stand.of("say").len() == n + 1).then_some(())
        })
        .await;
        announced_times(&owner, seen + 1).await;
        let running = "SELECT count(*) FROM talk.turns WHERE state = 'running'";
        assert_eq!(scalar::<i64>(&owner, running, &[]).await, 1, "{text}");

        let again = say(&core, path, &message).await.text().await.unwrap();
        assert!(again.contains(r#""delivery":"duplicate""#), "{again}");
        fs::write(&gate, "").unwrap();
        all_turns_ended(&owner).await;
        announced_times(&owner, seen + 2).await;
        seen += 2;
    }
}

#[tokio::test]
async fn a_refused_message_and_an_agents_note_are_not_announced() {
    let db = support::database("admission_refused");
    let owner = owner_client(&db).await;
    let paths = both_talks(&db, &owner).await;
    owner
        .batch_execute(
            "CREATE FUNCTION memory.refuse() RETURNS trigger LANGUAGE plpgsql AS $$
                BEGIN RAISE EXCEPTION 'refused by the test'; END $$;
             CREATE TRIGGER refuse BEFORE INSERT ON talk.messages FOR EACH ROW
                WHEN (NEW.speaker = 'owner') EXECUTE FUNCTION memory.refuse();",
        )
        .await
        .unwrap();
    let stand = StandIn::new("admission", "refused");
    stand.every(&[answer_frame("a1", Some(1), "Done.")]);
    let magpie = Magpie::start(vec![]);
    let core = stand.core(&db, &magpie, &[]);
    for path in &paths {
        let refused = say(&core, path, &message("What is left to do?")).await;
        assert!(refused.status().is_server_error(), "{path}");
    }

    owner
        .batch_execute("DROP TRIGGER refuse ON talk.messages")
        .await
        .unwrap();
    let mut retry = message("What is left to do?");
    retry["retry_of"] = json!(Uuid::new_v4());
    let unknown = say(&core, &paths[0], &retry).await;
    assert!(unknown.status().is_client_error(), "{}", unknown.status());

    let note = json!({"request_key": "note", "source": "agent", "agent": "alpha", "sender": "beta",
        "text": "Which date does the menu specify?"});
    let noted = say(&core, "/intake", &note).await;
    assert_eq!(noted.status(), 200);
    wait_until("the note's turn never ended", async || {
        let ended = "SELECT count(*) FROM talk.turns WHERE state = 'complete'";
        (scalar::<i64>(&owner, ended, &[]).await == 1).then_some(())
    })
    .await;

    // Announcements keep their order, so any wrong one is there before the next message's two events.
    // An answer of its own id: one that repeats an id is not kept, and the core opens another turn for the reply.
    stand.every(&[answer_frame("a2", Some(1), "Done.")]);
    let taken = say(&core, &paths[0], &message("What is left to do?")).await;
    let body = taken.text().await.unwrap();
    assert!(has_event(&body, "run.completed"), "{body}");
    // The end of the note's turn, the message, and the end of its turn.
    announced_times(&owner, 3).await;
}

#[tokio::test]
async fn announcements_that_wait_leave_the_store_its_connections() {
    // More than the 17 connections of a core with the default engine limit.
    const MESSAGES: i64 = 20;
    let db = support::database("admission_connections");
    let owner = owner_client(&db).await;
    let [chat, _] = both_talks(&db, &owner).await;
    let stand = StandIn::new("admission", "connections");
    let gate = stand.home.join("gate");
    stand.every(&[
        json!({"type": "wait", "file": gate}),
        answer_frame("a1", Some(1), "Done."),
    ]);
    let magpie = Magpie::start(vec![]);
    let core = stand.core(&db, &magpie, &[]);

    owner
        .batch_execute("SELECT pg_advisory_lock(hashtextextended('public.events', 0))")
        .await
        .unwrap();
    let mut answers = Vec::new();
    for n in 0..MESSAGES {
        // Forwarded text goes past intake, whose own decision event waits for the same lock.
        let forwarding = json!({"after_this": true, "parts": [{"type": "text", "text": "Does this fit?"},
            {"type": "forwarded", "from": "Neighbour", "date": "2026-01-02T03:04:05Z", "text": "Tuesday at ten."}]});
        let answer = tokio::time::timeout(WAIT, say(&core, &chat, &forwarding))
            .await
            .unwrap_or_else(|_| panic!("message {n} got no connection"));
        assert_eq!(answer.status(), 200, "message {n}");
        answers.push(answer);
    }
    owner
        .batch_execute("SELECT pg_advisory_unlock(hashtextextended('public.events', 0))")
        .await
        .unwrap();

    // A turn's end commits its state and its event together, so the events beyond the ended turns are the announcements,
    // however many turns the core opens itself.
    let early = async || {
        let sql =
            "SELECT (SELECT count(*) FROM public.events WHERE source = 'talk' AND kind = 'message')
            - (SELECT count(*) FROM talk.turns WHERE state NOT IN ('queued', 'running'))";
        scalar::<i64>(&owner, sql, &[]).await
    };
    wait_until("not every message was announced", async || {
        (early().await >= MESSAGES).then_some(())
    })
    .await;
    let ended = "SELECT count(*) FROM talk.turns WHERE state NOT IN ('queued', 'running')";
    assert_eq!(scalar::<i64>(&owner, ended, &[]).await, 0);
    fs::write(&gate, "").unwrap();
    all_turns_ended(&owner).await;
    assert_eq!(early().await, MESSAGES);
}

#[tokio::test]
async fn a_message_whose_announcement_fails_still_gets_its_turn() {
    let db = support::database("admission_unannounced");
    let owner = owner_client(&db).await;
    let paths = both_talks(&db, &owner).await;
    // A sequence keeps the count of refusals that the refused transactions roll back.
    owner
        .batch_execute(
            "CREATE SEQUENCE memory.refusals;
             CREATE FUNCTION memory.refuse() RETURNS trigger LANGUAGE plpgsql SECURITY DEFINER AS $$
                BEGIN PERFORM nextval('memory.refusals'); RAISE EXCEPTION 'refused by the test'; END $$;",
        )
        .await
        .unwrap();
    let stand = StandIn::new("admission", "unannounced");
    let magpie = Magpie::start(vec![]);
    let core = stand.core(&db, &magpie, &[]);

    for (n, path) in paths.iter().enumerate() {
        owner
            .batch_execute(
                "ALTER SEQUENCE memory.refusals RESTART;
                 CREATE TRIGGER refuse BEFORE INSERT ON public.events FOR EACH ROW
                    WHEN (NEW.source = 'talk') EXECUTE FUNCTION memory.refuse();",
            )
            .await
            .unwrap();
        let gate = stand.home.join(format!("gate-{n}"));
        stand.next(&[
            json!({"type": "wait", "file": gate}),
            answer_frame(&format!("a{n}"), Some(1), "Done."),
        ]);
        let answer = say(&core, path, &message("What is left to do?")).await;
        assert_eq!(answer.status(), 200, "{path}");
        wait_until("the announcement was never tried", async || {
            let tried = "SELECT is_called FROM memory.refusals";
            scalar::<bool>(&owner, tried, &[]).await.then_some(())
        })
        .await;
        owner
            .batch_execute("DROP TRIGGER refuse ON public.events")
            .await
            .unwrap();
        fs::write(&gate, "").unwrap();
        let body = answer.text().await.unwrap();
        assert!(has_event(&body, "run.completed"), "{path}: {body}");
        announced_times(&owner, i64::try_from(n).unwrap() + 1).await;
    }
}

#[tokio::test]
async fn an_announcement_that_waits_does_not_hold_up_the_turn() {
    let db = support::database("admission_waits");
    let owner = owner_client(&db).await;
    let paths = both_talks(&db, &owner).await;
    // Only the event's insert waits: a goal's admission takes the events' lock itself before it stores the message.
    owner
        .batch_execute(
            "CREATE FUNCTION memory.hold() RETURNS trigger LANGUAGE plpgsql AS $$
                BEGIN PERFORM pg_advisory_xact_lock(1089); RETURN NEW; END $$;
             CREATE TRIGGER hold BEFORE INSERT ON public.events FOR EACH ROW
                WHEN (NEW.source = 'talk') EXECUTE FUNCTION memory.hold();",
        )
        .await
        .unwrap();
    let stand = StandIn::new("admission", "waits");
    let magpie = Magpie::start(vec![]);
    let core = stand.core(&db, &magpie, &[]);

    for (n, path) in paths.iter().enumerate() {
        owner
            .batch_execute("SELECT pg_advisory_lock(1089)")
            .await
            .unwrap();
        stand.every(&[answer_frame(&format!("a{n}"), Some(1), "Done.")]);
        // Forwarded text goes past intake, whose own decision event waits for the same lock.
        let forwarding = json!({"parts": [{"type": "text", "text": "Does this fit?"},
            {"type": "forwarded", "from": "Neighbour", "date": "2026-01-02T03:04:05Z", "text": "Tuesday at ten."}]});
        let answer = tokio::time::timeout(WAIT, say(&core, path, &forwarding))
            .await
            .unwrap_or_else(|_| panic!("{path}: the answer waited for the announcement"));
        wait_until("the announcement never waited", async || {
            let waits = "SELECT EXISTS (SELECT FROM pg_locks WHERE NOT granted
                AND locktype = 'advisory' AND pg_backend_pid() = ANY(pg_blocking_pids(pid)))";
            scalar::<bool>(&owner, waits, &[]).await.then_some(())
        })
        .await;
        wait_until("the turn waited for the announcement", async || {
            (stand.of("say").len() == n + 1).then_some(())
        })
        .await;
        owner
            .batch_execute("SELECT pg_advisory_unlock(1089)")
            .await
            .unwrap();
        let body = answer.text().await.unwrap();
        assert!(has_event(&body, "run.completed"), "{path}: {body}");
        announced_times(&owner, 2 * (i64::try_from(n).unwrap() + 1)).await;
    }
}
