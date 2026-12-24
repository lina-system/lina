use super::*;
use chrono::{DateTime, TimeDelta, Utc};
use lina_core::goals::{self, GoalId};
use lina_core::intake::{self, IntakeConfig, IntakeRequest, Source};
use lina_core::memory::forget::{self, Scope, TargetRef};
use lina_core::memory::reads;
use lina_core::scheduler::{RoutineChange, cron};
use std::pin::Pin;
use std::sync::Arc;
use std::time::SystemTime;
use tokio::sync::Barrier;
use uuid::Uuid;

use super::server::GOAL_DRIVER_ON;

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

/// What the start of a turn meets.
type Other = Pin<Box<dyn Future<Output = Result<(), String>> + Send>>;

async fn open_goal(db: &Database, owner: &Client, title: &str) -> (GoalId, Uuid) {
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
            goals::goal_open(tx, &agent, conversation, title, "Five vendors.", None, None).await
        })
        .await
        .unwrap();
    (goal, conversation)
}

/// alpha's open goal with a finished turn, and alpha's chat with a running turn whose message asks to forget the
/// goal's message. Gives the goal, its conversation and the two turns.
pub(super) async fn goal_and_chat(db: &Database, owner: &Client) -> (Uuid, Uuid, Uuid, Uuid) {
    alpha(db);
    let (goal, conversation) = open_goal(db, owner, "Find chair vendors").await;
    owner
        .batch_execute(
            "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
                VALUES (gen_random_uuid(), 'alpha', 'app', 'You are alpha.');
             INSERT INTO talk.turns (turn_id, conversation_id, agent_id, state, model, reasoning_effort)
                SELECT gen_random_uuid(), conversation_id, agent_id,
                    CASE kind WHEN 'app' THEN 'running' ELSE 'complete' END, 'test-model', 'medium'
                FROM talk.conversations;
             INSERT INTO talk.messages (uid, source, agent_id, turn_id, role, speaker, speaker_ref, scope, content, content_sha256, ts)
                SELECT 'alpha:' || state, 'agent', agent_id, turn_id, 'user', 'owner', 'person:owner', 'agent', said, md5(said), now()
                FROM talk.turns, LATERAL (SELECT CASE state WHEN 'running' THEN 'Delete msg:alpha:complete from memory.'
                    ELSE 'I like green tea.' END AS said) AS s;",
        )
        .await
        .unwrap();
    let turn = "SELECT turn_id FROM talk.turns WHERE state = $1";
    let finished = scalar(owner, turn, &[&"complete"]).await;
    let asking = scalar(owner, turn, &[&"running"]).await;
    (goal.0, conversation, finished, asking)
}

/// The owner's message `text` as intake takes it, and the session it runs on.
pub(super) async fn owner_message(
    db: &Database,
    text: String,
) -> (
    i32,
    impl Future<Output = Result<(), String>> + Send + 'static,
) {
    let (store, pid) = one_session(db).await;
    let request = IntakeRequest {
        request_key: Uuid::new_v4().to_string(),
        agent: "alpha".into(),
        source: Source::Owner,
        sender: "owner".into(),
        text,
        outside: None,
        reply_to: None,
        thread_key: None,
        is_bot: false,
        kind: None,
        size: None,
    };
    let received = async move {
        intake::receive(&store, &request, &IntakeConfig::default())
            .await
            .map(drop)
            .map_err(|error| format!("{error:?}"))
    };
    (pid, received)
}

/// How many turns of `conversation` the owner's message `text` queued.
pub(super) async fn queued(owner: &Client, conversation: Uuid, text: &str) -> i64 {
    let sql = "SELECT count(*) FROM talk.turns JOIN talk.messages USING (turn_id)
        WHERE talk.turns.conversation_id = $1 AND state = 'queued' AND speaker = 'owner' AND strpos(content, $2) > 0";
    scalar(owner, sql, &[&conversation, &text]).await
}

/// alpha forgets the goal's message for the chat's running turn, and the session it runs on.
async fn forgetting(
    db: &Database,
    asking: Uuid,
) -> (
    i32,
    impl Future<Output = Result<Vec<String>, String>> + Send + 'static,
) {
    let (store, pid) = one_session(db).await;
    let forgotten = async move {
        let said = [TargetRef::Message("alpha:complete".into())];
        forget::run(
            &store,
            None,
            &AgentId::new("alpha"),
            asking,
            &said,
            Scope::Item,
        )
        .await
        .map(|out| out.forgotten)
        .map_err(|error| format!("{error:?}"))
    };
    (pid, forgotten)
}

#[tokio::test]
async fn a_message_to_a_goal_and_a_forgotten_message_of_it_both_go_through() {
    for (name, message_first) in [("forget_second", true), ("forget_first", false)] {
        let db = support::database(name);
        let owner = owner_client(&db).await;
        let (goal, conversation, finished, asking) = goal_and_chat(&db, &owner).await;
        owner
            .execute(
                "WITH said AS (SELECT message_id, turn_id, seq FROM talk.messages JOIN talk.turns USING (turn_id) WHERE turn_id = $1),
                    source AS (INSERT INTO memory.sources (agent_id, turn_id, message_id, kind, origin, sha256, bytes, body)
                        SELECT 'alpha', turn_id, message_id, 'pasted_text', 'pasted', encode(sha256('tea'), 'hex'), 3, 'tea' FROM said)
                 INSERT INTO memory.summaries (agent_id, conversation_id, depth, from_turn, to_turn, text)
                    SELECT 'alpha', $2, 0, seq, seq, 'The person likes green tea.' FROM said",
                &[&finished, &conversation],
            )
            .await
            .unwrap();

        let text = format!("Please update goal:{goal} with the new draft");
        let message = owner_message(&db, text.clone()).await;
        let forget = forgetting(&db, asking).await;
        let (message, forgotten) = if message_first {
            meet(&owner, message, forget).await
        } else {
            let (forgotten, message) = meet(&owner, forget, message).await;
            (message, forgotten)
        };

        assert_eq!(message, Ok(()), "{name}");
        assert_eq!(
            forgotten,
            Ok(vec!["msg:alpha:complete".to_owned()]),
            "{name}"
        );
        assert_eq!(queued(&owner, conversation, &text).await, 1, "{name}");
        let left = "SELECT (SELECT count(*) FROM talk.messages WHERE uid = 'alpha:complete' AND (forgotten_at IS NULL OR content <> ''))
            + (SELECT count(*) FROM memory.sources) + (SELECT count(*) FROM memory.summaries)";
        assert_eq!(scalar::<i64>(&owner, left, &[]).await, 0, "{name}");
    }
}

#[tokio::test]
async fn a_goals_turn_out_of_rounds_ends_beside_a_forgotten_message_the_goal_read() {
    let name = "rounds_beside_forget";
    let db = support::database(name);
    let owner = owner_client(&db).await;
    let (goal, conversation, finished, asking) = goal_and_chat(&db, &owner).await;
    let source: i64 = scalar(
        &owner,
        "INSERT INTO memory.sources (agent_id, turn_id, message_id, kind, origin, sha256, bytes, body)
            SELECT 'alpha', turn_id, message_id, 'pasted_text', 'pasted', encode(sha256('green tea'), 'hex'), 9, 'green tea'
            FROM talk.messages WHERE uid = 'alpha:complete' RETURNING source_id",
        &[],
    )
    .await;
    let (store, _) = one_session(&db).await;
    store
        .scoped(&AgentId::new("alpha"), async |tx| {
            let span = tx
                .query_one("SELECT memory.add_span($1, 0, 9)", &[&source])
                .await?
                .get(0);
            reads::record_span(tx, reads::Target::Turn(finished), "open", span).await
        })
        .await
        .unwrap();
    // The core ends what runs when it starts. The end of the goal's turn waits until the forget is in the queue.
    owner
        .batch_execute(
            "UPDATE talk.turns SET state = 'complete' WHERE state = 'running';
             CREATE FUNCTION memory.hold() RETURNS trigger LANGUAGE plpgsql AS $$
                BEGIN PERFORM pg_advisory_xact_lock(1089); RETURN NEW; END $$;
             CREATE TRIGGER hold BEFORE UPDATE OF state ON talk.turns FOR EACH ROW
                WHEN (NEW.state = 'complete') EXECUTE FUNCTION memory.hold();
             SELECT pg_advisory_lock(1089);",
        )
        .await
        .unwrap();
    let stand = StandIn::new("admission", name);
    stand.every(&[
        answer_frame("a1", Some(1), "Looked at two vendors."),
        json!({"type": "settled", "says": 1, "outcome": "round_limit"}),
    ]);
    let magpie = Magpie::start(vec![]);
    let _core = stand.core(&db, &magpie, GOAL_DRIVER_ON);
    let waits = "SELECT EXISTS (SELECT FROM pg_locks AS waiting JOIN pg_locks AS turns USING (pid)
            JOIN pg_database ON pg_database.oid = turns.database
        WHERE datname = current_database() AND NOT waiting.granted
            AND turns.relation = 'talk.turns'::regclass AND turns.mode = 'RowExclusiveLock'";
    let ending = async |sql: String| {
        wait_until("the turn's end never waited", async || {
            scalar::<bool>(&owner, &sql, &[]).await.then_some(())
        })
        .await;
    };
    ending(format!("{waits} AND waiting.objid = 1089)")).await;
    owner
        .execute(
            "UPDATE talk.turns SET state = 'running' WHERE turn_id = $1",
            &[&asking],
        )
        .await
        .unwrap();

    // The driver's pass takes the forget's lock and then the events' lock. So the forget waits for its message, with its
    // own lock taken, before the events' lock is held here: a pass in between would keep the forget from coming this far.
    let holder = owner_client(&db).await;
    holder
        .batch_execute("BEGIN; SELECT FROM talk.messages WHERE uid = 'alpha:complete' FOR UPDATE")
        .await
        .unwrap();
    let (pid, forget) = forgetting(&db, asking).await;
    let forget = tokio::spawn(forget);
    let at_message = "SELECT EXISTS (SELECT FROM pg_locks WHERE pid = $1 AND NOT granted AND locktype <> 'advisory')";
    wait_until("the forget never waited for its message", async || {
        scalar::<bool>(&owner, at_message, &[&pid])
            .await
            .then_some(())
    })
    .await;
    owner
        .batch_execute(&format!("BEGIN; {EVENTS_LOCK}"))
        .await
        .unwrap();
    holder.batch_execute("COMMIT").await.unwrap();
    waits_for_events(&owner, pid).await;
    owner
        .batch_execute("SELECT pg_advisory_unlock(1089)")
        .await
        .unwrap();
    ending(format!(
        "{waits} AND pid <> {pid} AND waiting.objid IS DISTINCT FROM 1089)"
    ))
    .await;
    owner.batch_execute("COMMIT").await.unwrap();

    assert_eq!(
        forget.await.unwrap(),
        Ok(vec!["msg:alpha:complete".to_owned()])
    );
    // The goal's next turn may be queued by then, so only the first turn after the finished one counts.
    let ended = "SELECT state FROM (SELECT state FROM talk.turns WHERE conversation_id = $1 AND turn_id <> $2
        ORDER BY seq LIMIT 1) AS first WHERE state <> 'running'";
    let state = wait_until("the goal's turn never ended", async || {
        col::<String>(&owner, ended, &[&conversation, &finished])
            .await
            .pop()
    })
    .await;
    assert_eq!(state, "complete");
    let reason = "SELECT limit_reason FROM goals.goals WHERE goal_id = $1";
    assert_eq!(
        scalar::<Option<String>>(&owner, reason, &[&goal])
            .await
            .as_deref(),
        Some("rounds")
    );
}

#[tokio::test]
async fn the_watching_agents_turn_starts_beside_a_message_and_a_goals_end() {
    for (name, end, other_first) in [
        ("watch_after_message", false, true),
        ("watch_before_message", false, false),
        ("watch_after_end", true, true),
        ("watch_before_end", true, false),
    ] {
        let db = support::database(name);
        let owner = owner_client(&db).await;
        // The check for drift, which needs the events' lock, runs only when there is a goal to watch.
        goal_and_chat(&db, &owner).await;
        owner
            .batch_execute("UPDATE talk.turns SET state = 'complete' WHERE state = 'running'")
            .await
            .unwrap();
        db.lina_core(&["person", "set", "--watch-agent", "alpha"]);
        owner
            .batch_execute(
                "CREATE FUNCTION memory.hold() RETURNS trigger LANGUAGE plpgsql AS $$
                    BEGIN PERFORM pg_advisory_xact_lock(1089); RETURN NEW; END $$;
                 CREATE TRIGGER hold BEFORE UPDATE OF state ON talk.turns FOR EACH ROW
                    WHEN (NEW.state = 'running') EXECUTE FUNCTION memory.hold();
                 SELECT pg_advisory_lock(1089);",
            )
            .await
            .unwrap();
        let stand = StandIn::new("admission", name);
        stand.every(&[answer_frame("a1", Some(1), "Done.")]);
        let magpie = Magpie::start(vec![]);
        let core = stand.core(&db, &magpie, &[]);
        let answer = client()
            .post(format!("{}/agents/alpha/talk", api(&core)))
            .header("x-lina-token", TOKEN)
            .json(&json!({"parts": [{"type": "text", "text": "What is left to do?"}]}))
            .send()
            .await
            .unwrap();
        // An old prompt, so that the start of the turn writes the conversation.
        owner
            .batch_execute("UPDATE talk.conversations SET system_prompt = 'old'")
            .await
            .unwrap();
        let chat: Uuid = scalar(
            &owner,
            "SELECT conversation_id FROM talk.conversations WHERE kind = 'app'",
            &[],
        )
        .await;

        let text = "I moved the meeting to Friday.";
        let (pid, other): (i32, Other) = if end {
            let (goal, _) = open_goal(&db, &owner, "Paint the shed").await;
            let (store, pid) = one_session(&db).await;
            let done = store
                .shared(async |tx| goals::goal_done(tx, goal, None, &[], &[]).await)
                .await;
            assert!(done.unwrap(), "{name}");
            let told = async move {
                match goals::ends(&store, false).await.len() {
                    1 => Ok(()),
                    n => Err(format!("{n} ends told")),
                }
            };
            (pid, Box::pin(told))
        } else {
            let (pid, message) = owner_message(&db, text.into()).await;
            (pid, Box::pin(message))
        };
        // The turn's own session: it has written the turn when it waits.
        let starting = async || {
            wait_until("the turn's start never waited", async || {
                let sql = format!(
                    "SELECT EXISTS (SELECT FROM pg_locks WHERE granted AND mode = 'RowExclusiveLock'
                        AND relation = 'talk.turns'::regclass AND pid IN ({EVENTS_WAITERS}))"
                );
                scalar::<bool>(&owner, &sql, &[]).await.then_some(())
            })
            .await;
        };
        let start = "SELECT pg_advisory_unlock(1089)";
        owner
            .batch_execute(&format!("BEGIN; {EVENTS_LOCK}"))
            .await
            .unwrap();
        let other = if other_first {
            let other = tokio::spawn(other);
            waits_for_events(&owner, pid).await;
            owner.batch_execute(start).await.unwrap();
            starting().await;
            other
        } else {
            owner.batch_execute(start).await.unwrap();
            starting().await;
            let other = tokio::spawn(other);
            waits_for_events(&owner, pid).await;
            other
        };
        owner.batch_execute("COMMIT").await.unwrap();

        assert_eq!(other.await.unwrap(), Ok(()), "{name}");
        let body = answer.text().await.unwrap();
        assert!(has_event(&body, "run.completed"), "{name}: {body}");
        let stored = if end {
            let told = "SELECT count(*) FROM talk.turns JOIN talk.messages USING (turn_id)
                WHERE talk.turns.conversation_id = $1 AND state = 'queued' AND native ? 'ended'";
            scalar(&owner, told, &[&chat]).await
        } else {
            queued(&owner, chat, text).await
        };
        assert_eq!(stored, 1, "{name}");
    }
}

/// A goal's wake quotes what the person said to the goal elsewhere, and marks that message. A forget removes the message
/// at the same moment.
#[tokio::test]
async fn a_goals_wake_and_a_forget_of_the_message_it_takes_both_go_through() {
    let db = support::database("wake_beside_forget");
    alpha(&db);
    let owner = owner_client(&db).await;
    let stand = StandIn::new("admission", "wake_beside_forget");
    stand.every(&[answer_frame("a1", Some(1), "Noted.")]);
    let magpie = Magpie::start(vec![]);
    let core = stand.core(&db, &magpie, GOAL_DRIVER_ON);
    let conversation =
        "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
        VALUES (gen_random_uuid(), 'alpha', $1, 'You are alpha.') RETURNING conversation_id";
    let session: Uuid = scalar(&owner, conversation, &[&"goal"]).await;
    let chat: Uuid = scalar(&owner, conversation, &[&"app"]).await;
    // Stops the wake when it queues its turn: it holds the events' lock and has yet to mark the message.
    owner
        .batch_execute(&format!(
            "CREATE FUNCTION memory.hold() RETURNS trigger LANGUAGE plpgsql AS $$
                BEGIN PERFORM pg_advisory_xact_lock(1089); RETURN NEW; END $$;
             CREATE TRIGGER hold BEFORE INSERT ON talk.turns FOR EACH ROW
                WHEN (NEW.conversation_id = '{session}') EXECUTE FUNCTION memory.hold();
             SELECT pg_advisory_lock(1089);"
        ))
        .await
        .unwrap();
    let agent = AgentId::new("alpha");
    let asking = Uuid::new_v4();
    let (store, pid) = one_session(&db).await;
    store
        .scoped(&agent, async |tx| {
            let goal = goals::goal_open(tx, &agent, session, "Buy tea", "Green tea.", None, None).await?;
            for (turn, state, uid, said, native) in [
                (Uuid::new_v4(), "complete", "alpha:told", "Buy cobalt tea.", json!({"ref": {"kind": "goal", "id": goal.0}})),
                (asking, "running", "alpha:order", "Delete msg:alpha:told from memory.", json!({})),
            ] {
                tx.execute(
                    "INSERT INTO talk.turns (turn_id, conversation_id, agent_id, state, model, reasoning_effort)
                     VALUES ($1, $2, 'alpha', $3, 'test-model', 'medium')",
                    &[&turn, &chat, &state],
                )
                .await?;
                tx.execute(
                    "INSERT INTO talk.messages (uid, source, agent_id, turn_id, conversation_id, role, speaker, speaker_ref, scope, content, content_sha256, ts, native)
                     VALUES ($1, 'agent', 'alpha', $2, $3, 'user', 'owner', 'person:owner', 'agent', $4, md5($4), now(), $5)",
                    &[&uid, &turn, &chat.to_string(), &said, &native],
                )
                .await?;
            }
            Ok(())
        })
        .await
        .unwrap();
    wait_until("the wake never queued its turn", async || {
        let held = "SELECT EXISTS (SELECT FROM pg_stat_activity WHERE pg_backend_pid() = ANY(pg_blocking_pids(pid)))";
        scalar::<bool>(&owner, held, &[]).await.then_some(())
    })
    .await;
    let forgetting = tokio::spawn(async move {
        let target = [TargetRef::Message("alpha:told".into())];
        forget::run(&store, None, &agent, asking, &target, Scope::Item)
            .await
            .map(|out| out.forgotten.len())
            .map_err(|error| format!("{error:?}"))
    });
    wait_until("the forget never waited", async || {
        let waits = "SELECT cardinality(pg_blocking_pids($1)) > 0";
        scalar::<bool>(&owner, waits, &[&pid]).await.then_some(())
    })
    .await;
    owner
        .batch_execute("SELECT pg_advisory_unlock(1089)")
        .await
        .unwrap();
    assert_eq!(forgetting.await.unwrap(), Ok(1));
    wait_until("the goal's turn never ended", async || {
        let ended = "SELECT EXISTS (SELECT FROM talk.turns WHERE conversation_id = $1 AND state = 'complete')";
        scalar::<bool>(&owner, ended, &[&session]).await.then_some(())
    })
    .await;
    let errors = core.stderr().join("\n");
    assert!(!errors.contains("deadlock detected"), "{errors}");
    let left =
        "SELECT count(*) FROM talk.messages WHERE uid = 'alpha:told' AND content LIKE '%cobalt%'";
    assert_eq!(scalar::<i64>(&owner, left, &[]).await, 0);
}
