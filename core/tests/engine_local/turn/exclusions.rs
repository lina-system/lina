//! An excluded detail through the served core (lina#2323): what its own turn may do with it, and what is left after.

use lina_core::memory::exclusion::Change;
use lina_core::memory::forget::{self, Scope, TargetRef};
use lina_core::store::{AgentId, Store};
use lina_core::talk::change_exclusion;

use super::forgotten_reads::{blocks, pid};
use super::*;

const VALUE: &str = "QZ4471";
const FACT: &str = "The person's studio room number is QZ4471.";

async fn post_to(core: &Core, agent: &str, message: &str) {
    let done = client()
        .post(format!("{}/{agent}/talk", core.agents))
        .header("x-lina-token", TOKEN)
        .json(&json!({"parts": [{"type": "text", "text": message}]}))
        .send()
        .await
        .unwrap();
    assert_eq!(done.status(), 200);
    tokio::time::timeout(WAIT, done.text())
        .await
        .expect("the stream ended")
        .unwrap();
}

/// The columns of the whole store and the files under the home that hold `text`.
async fn copies(c: &TurnCtx, text: &str) -> Vec<String> {
    let mut found: Vec<String> = c.col(support::HOLDERS, &[&text]).await;
    let mut folders = vec![c.core.home.clone()];
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(folder).unwrap().map(|e| e.unwrap().path()) {
            if entry.is_dir() {
                folders.push(entry);
            } else if fs::read(&entry).is_ok_and(|b| String::from_utf8_lossy(&b).contains(text)) {
                found.push(entry.display().to_string());
            }
        }
    }
    found
}

fn result(c: &TurnCtx, id: &str) -> Value {
    serde_json::from_str(c.answer(id)["text"].as_str().unwrap()).unwrap()
}

fn step(id: &str, tool: &str, arguments: Value) -> [Value; 2] {
    [
        tool_call(id, tool, arguments),
        json!({"type": "wait", "for": "tool_result"}),
    ]
}

/// The three ways a turn ends, and what the engine sends for each.
fn endings() -> [(&'static str, Vec<Value>); 3] {
    [
        ("complete", vec![answer_frame("t1", Some(2), "Noted.")]),
        (
            "failed",
            vec![
                json!({"type": "settled", "says": 1, "outcome": "failed", "error": {"message": "no key", "model_call": false}}),
            ],
        ),
        (
            "interrupted",
            vec![
                json!({"type": "wait", "for": "stop"}),
                json!({"type": "settled", "says": 1, "outcome": "stopped"}),
            ],
        ),
    ]
}

/// A running turn of alpha in another conversation, with these words of the person.
async fn ask_elsewhere(c: &TurnCtx, words: &str) -> Uuid {
    let asking: Uuid = c
        .scalar(
            "WITH conversation AS (
                INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
                VALUES (gen_random_uuid(), 'alpha', 'agent', '') RETURNING conversation_id)
             INSERT INTO talk.turns (turn_id, conversation_id, agent_id, state, model, reasoning_effort)
             SELECT gen_random_uuid(), conversation_id, 'alpha', 'running', 'test-model', 'medium'
             FROM conversation RETURNING turn_id",
            &[],
        )
        .await;
    c.owner
        .execute(
            "INSERT INTO talk.messages (uid, source, agent_id, turn_id, role, speaker, speaker_ref, scope, content, content_sha256, ts)
             VALUES ('asking', 'agent', 'alpha', $1, 'user', 'owner', 'person:owner', 'agent', $2, md5($2), now())",
            &[&asking, &words],
        )
        .await
        .unwrap();
    asking
}

/// The person excludes the detail in another conversation.
async fn exclude_elsewhere(c: &TurnCtx) -> Value {
    let asking = ask_elsewhere(c, "From now on, don't keep my studio room number.").await;
    let store = Store::connect(&c.database.app_dsn(), 1).await.unwrap();
    let agent = AgentId::new("alpha");
    let detail = "studio room number";
    change_exclusion(
        &store,
        &c.core.home,
        &agent,
        asking,
        Change::Exclude,
        detail,
        &[],
    )
    .await
    .unwrap()
}

/// The conversation of alpha's turn once its engine runs.
async fn running(c: &TurnCtx) -> Uuid {
    wait_until("the turn never ran", async || {
        let sql = "SELECT (SELECT conversation_id FROM talk.turns WHERE state = 'running')";
        c.scalar::<Option<Uuid>>(sql, &[]).await
    })
    .await
}

async fn stop(c: &TurnCtx) {
    let stop = client()
        .post(format!("{}/alpha/talk/stop", c.core.agents))
        .header("x-lina-token", TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(stop.status(), 204);
}

/// A detached job started with the value outlives the turn whose end erased it, and still asks for calls that hold it.
#[tokio::test]
async fn a_job_that_outlives_the_excluding_turn_stores_no_call_with_the_value() {
    let c = TurnCtx::new("exclusion_detached").await;
    let ended = c.stand_in.home.join("turn-ended");
    let file = std::path::PathBuf::from(format!("/usr/share/{VALUE}.txt"));
    let task = awaiting(&json!([
        {"type": "wait", "file": ended},
        ask("bg-sh", "bash", json!({"command": format!("grep -r {VALUE} .")}), "exec", None),
        ask("bg-read", "read", json!({"file_path": file}), "read", Some(&[file.as_path()])),
        answer_frame("bg-said", None, "Found.")
    ]));
    let mut frames = vec![
        json!({"type": "detach_task", "id": "d", "call": "d", "label": "Look", "task": task, "context": ""}),
        json!({"type": "wait", "for": "detach_accepted"}),
    ];
    frames.extend(step(
        "ex",
        "exclude",
        json!({"action": "exclude", "detail": "studio room number"}),
    ));
    frames.push(answer_frame("said", None, "Started."));
    c.stand_in.next(&frames);
    c.post("My studio room number is QZ4471. Look up the way there, but don't keep it.")
        .await;
    wait_until("the turn's end never reached its job", async || {
        c.scalar::<bool>(
            "SELECT EXISTS (SELECT FROM talk.background_jobs WHERE state = 'stale')",
            &[],
        )
        .await
        .then_some(())
    })
    .await;
    fs::write(&ended, "").unwrap();
    for (call, kept) in [
        ("bg-sh", "blocked bash policy.block.turn_limits"),
        ("bg-read", "blocked read policy.block.excluded"),
    ] {
        let stored = wait_until("the job's verdict was never stored", async || {
            let rows: Vec<String> = c
                .col(
                    "SELECT kind || ' ' || what || ' ' || (evidence ->> 'rule') FROM permissions.decisions
                     WHERE evidence ->> 'call' = $1",
                    &[&call],
                )
                .await;
            (!rows.is_empty()).then_some(rows)
        })
        .await;
        assert_eq!(stored, [kept], "{call}");
    }
    // The job removes its engine's folder when it ends, and the search below reads every folder.
    let engines = c.core.home.join("engine/bg");
    wait_until("the job never ended", async || {
        fs::read_dir(&engines)
            .unwrap()
            .next()
            .is_none()
            .then_some(())
    })
    .await;
    assert_eq!(copies(&c, VALUE).await, Vec::<String>::new());
}

#[tokio::test]
async fn an_excluded_value_serves_its_turn_and_reaches_no_store_file_or_later_context() {
    let mut c = TurnCtx::new("exclusion").await;
    c.core.terminate();
    c.database
        .lina_core(&["agent", "set", "beta", "--model", "test-model"]);
    c.core = c.stand_in.core(&c.database, &c.magpie, &[]);

    // The conversation has its folder from here on.
    c.stand_in.next(&[answer_frame("n0", Some(2), "Hello.")]);
    c.post("Hello.").await;
    let conv: Uuid = c
        .scalar(
            "SELECT conversation_id FROM talk.conversations WHERE agent_id = 'alpha'",
            &[],
        )
        .await;

    // The turn that excludes it may answer and look things up with it, but keep nothing of it. The stand-in saves no long
    // result, so the test puts one where the core saves its own and one where agent-runtime/lina/result-bound.ts does:
    // under the TMPDIR of an app conversation.
    let saved = [
        c.stand_in
            .home
            .join(format!("tool-results/{}-long.txt", conv.simple())),
        c.stand_in
            .home
            .join(format!("scratch/{conv}/tool-results/long.txt")),
    ];
    let mut frames = Vec::new();
    frames.extend(step(
        "ex",
        "exclude",
        json!({"action": "exclude", "detail": "studio room number"}),
    ));
    frames.extend(step("look", "search", json!({"query": "room QZ4471"})));
    frames.extend(step("keep", "remember", json!({"text": FACT})));
    frames.extend(step(
        "rule",
        "rule",
        json!({"action": "add", "text": format!("Always go to {VALUE}.")}),
    ));
    // The fourth is refused for the repeats, before anything looks at what the command holds.
    let commands = ["sh", "sh-2", "sh-3", "sh-4"];
    for id in commands {
        let command = json!({"command": format!("echo {VALUE} > note.txt")});
        frames.push(ask(id, "bash", command, "exec", None));
        frames.push(json!({"type": "wait", "for": "verdict"}));
    }
    frames.push(line_frame(json!({"type": "message", "id": "t1", "message": {"role": "assistant", "timestamp": 1,
        "content": [{"type": "thinking", "thinking": format!("They are in {VALUE}.")},
                    {"type": "toolCall", "id": "look", "name": "search", "arguments": {"query": "room QZ4471"}}]}})));
    frames.push(json!({"type": "line", "line": result_line("t2", "look", "search", false).replace("result\"", "Room QZ4471 is upstairs\"")}));
    frames.push(answer_frame(
        "t3",
        Some(3),
        "Go up to QZ4471. The kiln is blue.",
    ));
    c.stand_in.next(&frames);
    // As if this turn had saved them: a file older than the turn is not its copy.
    let during = std::time::SystemTime::now() + Duration::from_secs(60);
    for saved in saved {
        fs::create_dir_all(saved.parent().unwrap()).unwrap();
        fs::write(&saved, format!("Room {VALUE} is upstairs")).unwrap();
        let file = fs::File::options().write(true).open(&saved).unwrap();
        file.set_modified(during).unwrap();
    }
    let stream = c
        .post("The kiln is blue. My studio room number is QZ4471. Use it for directions but don't keep it.")
        .await;
    assert!(
        stream
            .iter()
            .any(|(_, data)| data.to_string().contains(VALUE)),
        "the turn itself answers with the value"
    );
    assert_eq!(result(&c, "ex")["values_withheld"], 1);
    for refused in ["keep", "rule"] {
        let answer = result(&c, refused);
        assert!(
            answer["error"].as_str().unwrap().contains("not to keep"),
            "{refused}: {answer}"
        );
    }
    for id in commands {
        assert_eq!(c.answer(id)["verdict"], "block", "{id}");
    }
    let refusals: Vec<String> = c
        .col(
            "SELECT what || ' ' || (evidence ->> 'rule') FROM permissions.decisions
             WHERE evidence ->> 'tool' = 'bash' ORDER BY decision_id",
            &[],
        )
        .await;
    let excluded = "bash policy.block.excluded";
    assert_eq!(
        refusals,
        [excluded, excluded, excluded, "bash policy.block.repeated"]
    );
    let history = c.history().await.to_string();
    assert!(
        history.contains("The kiln is blue. [not kept: studio room number]. Use it for directions")
            && history.contains("Go up to [not kept]."),
        "{history}"
    );

    // The same agent's next turn, and another agent who hears the value again and calls no tool.
    let before = c.stand_in.sent_raw().len();
    c.stand_in.next(&[answer_frame("n1", Some(4), "Hello.")]);
    c.post("Hello again.").await;
    assert!(!c.stand_in.sent_raw()[before..].contains(VALUE));
    let opened_on = fs::read_to_string(&c.stand_in.record).unwrap();
    assert!(
        opened_on.contains("The kiln is blue.") && !opened_on.contains(VALUE),
        "{opened_on}"
    );
    assert_eq!(copies(&c, VALUE).await, Vec::<String>::new());

    let mut frames = Vec::new();
    frames.extend(step("keep2", "remember", json!({"text": FACT})));
    frames.push(answer_frame("b1", Some(5), "QZ4471 is upstairs."));
    c.stand_in.next(&frames);
    post_to(
        &c.core,
        "beta",
        "My studio room number is QZ4471, where is it?",
    )
    .await;
    assert!(result(&c, "keep2")["error"].is_string());
    assert_eq!(copies(&c, VALUE).await, Vec::<String>::new());

    // Only the person's release lets it be kept, and it brings nothing back.
    let mut frames = Vec::new();
    frames.extend(step(
        "bad",
        "exclude",
        json!({"action": "release", "detail": "studio room number"}),
    ));
    frames.push(answer_frame("r1", Some(6), "It stays excluded."));
    c.stand_in.next(&frames);
    c.post("Remember that my studio room number is QZ4471.")
        .await;
    assert!(result(&c, "bad")["error"].is_string());
    let mut frames = Vec::new();
    frames.extend(step(
        "free",
        "exclude",
        json!({"action": "release", "detail": "studio room number"}),
    ));
    frames.push(answer_frame("r2", Some(7), "I may keep it again."));
    c.stand_in.next(&frames);
    c.post("You can remember my studio room number again.")
        .await;
    assert_eq!(result(&c, "free")["released"], "studio room number");
    assert_eq!(copies(&c, VALUE).await, Vec::<String>::new());
    let mut frames = Vec::new();
    frames.extend(step("keep3", "remember", json!({"text": FACT})));
    frames.push(answer_frame("r3", Some(8), "Noted."));
    c.stand_in.next(&frames);
    c.post("My studio room number is QZ4471.").await;
    assert!(result(&c, "keep3")["kept"].is_string());
}

#[tokio::test]
async fn a_stopped_turn_leaves_no_copy_of_an_excluded_value() {
    let c = TurnCtx::new("exclusion_stopped").await;
    c.owner
        .execute(
            "INSERT INTO memory.exclusions (holder, scope) VALUES ('owner', 'studio room number')",
            &[],
        )
        .await
        .unwrap();
    c.stand_in.next(&[json!({"type": "wait", "for": "stop"})]);
    c.assert_stopped_after("My studio room number is QZ4471.", Duration::ZERO)
        .await;
    assert_eq!(copies(&c, VALUE).await, Vec::<String>::new());
}

/// The tools take the person's words from the message, not from their arguments, so no check of a call sees the value.
#[tokio::test]
async fn a_correction_and_a_rule_keep_nothing_of_an_excluded_sentence() {
    let c = TurnCtx::new("exclusion_rules").await;
    let mut frames = Vec::new();
    for (id, tool, arguments) in [
        ("add", "rule", json!({"action": "add"})),
        ("correct", "rule", json!({"action": "correct"})),
        ("kind", "kind", json!({"how": "organize", "corrects": true})),
        (
            "ex",
            "exclude",
            json!({"action": "exclude", "detail": "studio room number", "values": [VALUE]}),
        ),
    ] {
        frames.extend(step(id, tool, arguments));
    }
    frames.push(answer_frame("t1", Some(2), "Two lines from now on."));
    c.stand_in.next(&frames);
    c.post("Always answer in two lines. My studio room number is QZ4471. Don't keep it.")
        .await;
    assert_eq!(result(&c, "correct")["corrected"], true);
    assert_eq!(result(&c, "ex")["values_withheld"], 1);
    assert_eq!(copies(&c, VALUE).await, Vec::<String>::new());
    let left = "Always answer in two lines. [not kept: studio room number]. Don't keep it.";
    let said: Vec<String> = c
        .col("SELECT said FROM memory.corrections ORDER BY about", &[])
        .await;
    assert_eq!(said, [left, left]);

    // Ending a rule stores the message as well. A rule that would say nothing else is refused.
    let rule = result(&c, "add")["id"].clone();
    let mut frames = step("end", "rule", json!({"action": "end", "id": rule})).to_vec();
    frames.push(answer_frame("t2", Some(3), "Ended."));
    c.stand_in.next(&frames);
    c.post("Stop the two-line rule. My studio room number is QZ4471, how do I get there?")
        .await;
    assert_eq!(result(&c, "end")["status"], "ended");
    let mut frames = step("only", "rule", json!({"action": "add"})).to_vec();
    frames.push(answer_frame("t3", Some(4), "I do not keep that."));
    c.stand_in.next(&frames);
    c.post("My studio room number is QZ4471.").await;
    let refused = result(&c, "only");
    assert!(
        refused["error"].as_str().unwrap().contains("not to keep"),
        "{refused}"
    );
    assert_eq!(copies(&c, VALUE).await, Vec::<String>::new());
    let rules: Vec<String> = c
        .col(
            "SELECT status || ': ' || statement FROM memory.standing_rules ORDER BY version",
            &[],
        )
        .await;
    assert_eq!(
        rules,
        [
            format!("replaced: {left}"),
            "ended: Stop the two-line rule. [not kept: studio room number]?".to_owned()
        ]
    );
}

/// The answer of a card is stored on the to-do, on the call of the earlier turn that asked and as a decision of its goal.
#[tokio::test]
async fn a_typed_reply_to_a_card_leaves_no_copy_of_an_excluded_sentence() {
    let c = TurnCtx::new("exclusion_card").await;
    let question = |id: &str, what: &str| {
        step(
            id,
            "clarify",
            json!({"question": what, "choices": ["The kiln", "The lift"], "recommend": "The kiln", "reason": "It is near."}),
        )
    };
    let card = async || c.on_person().await[0]["id"].as_str().unwrap().to_owned();
    let mut frames = question("q1", "Which room should I guide you to?").to_vec();
    frames.push(answer_frame("t1", Some(2), "I asked."));
    c.stand_in.next(&frames);
    c.post("Guide me.").await;

    // A reply in the chat. Its turn excludes the detail and asks again.
    let mut frames = step(
        "ex",
        "exclude",
        json!({"action": "exclude", "detail": "studio room number", "values": [VALUE]}),
    )
    .to_vec();
    frames.extend(question("q2", "And after that?"));
    frames.push(answer_frame("t2", Some(3), "Go up."));
    c.stand_in.next(&frames);
    let words = "My studio room number is QZ4471. Don't keep it.";
    let url = format!("{}/goals/items/{}/talk", api(&c.core), card().await);
    let said = client()
        .post(url)
        .header("x-lina-token", TOKEN)
        .json(&json!({"parts": [{"type": "text", "text": words}]}))
        .send()
        .await
        .unwrap();
    assert_eq!(said.status(), 200);
    tokio::time::timeout(WAIT, said.text())
        .await
        .expect("the stream ended")
        .unwrap();
    c.settled(2).await;
    assert_eq!(copies(&c, VALUE).await, Vec::<String>::new());

    // Text typed on the card of a goal, whose turn quotes the question. A done goal starts no turn of its own.
    let second = card().await;
    c.owner
        .execute(
            "WITH work AS (INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
                 VALUES (gen_random_uuid(), 'alpha', 'goal', '') RETURNING conversation_id),
             goal AS (INSERT INTO goals.goals (goal_id, agent, conversation_id, title, direction, state)
                 SELECT gen_random_uuid(), 'alpha', conversation_id, 'Guide', 'Guide them', 'done' FROM work RETURNING goal_id)
             UPDATE goals.todos SET goal_id = goal.goal_id FROM goal WHERE todo_id::text = $1",
            &[&second],
        )
        .await
        .unwrap();
    c.stand_in
        .next(&[answer_frame("t3", Some(4), "Go to QZ4471.")]);
    let answer = async |id: &str| {
        let url = format!("{}/goals/items/{id}/answer", api(&c.core));
        exchange(client().post(url).json(&json!({"text": words})))
            .await
            .0
    };
    assert_eq!(answer(&second).await, 200);
    c.settled(3).await;
    assert_eq!(copies(&c, VALUE).await, Vec::<String>::new());

    // The core's own card starts no turn, so nothing would erase its answer later.
    let own = Uuid::new_v4();
    c.owner
        .execute(
            "INSERT INTO goals.todos (todo_id, keeper, what, opened_by, once_key) VALUES ($1, 'alpha', 'Did it arrive?', 'agent', 'letter:1')",
            &[&own],
        )
        .await
        .unwrap();
    assert_eq!(answer(&own.to_string()).await, 200);
    assert_eq!(copies(&c, VALUE).await, Vec::<String>::new());

    let mark = "[not kept: studio room number]. Don't keep it.";
    let answers: Vec<Option<String>> = c.col("SELECT answer FROM goals.todos", &[]).await;
    assert_eq!(answers, vec![Some(mark.to_owned()); 3]);
    let calls: Vec<Option<String>> = c
        .col(
            "SELECT answer FROM talk.tool_calls WHERE tool_name = 'clarify'",
            &[],
        )
        .await;
    assert_eq!(calls, vec![Some(mark.to_owned()); 2]);
    let decided: Vec<String> = c.col("SELECT sentence FROM goals.decisions", &[]).await;
    assert_eq!(decided, [format!("And after that? -> {mark}")]);
}

/// The end of a turn erases the excluded value from the turn's messages while it holds the events' lock, and a forget of
/// one of them from another conversation holds that message when it asks for that lock. The forget names the agent's call,
/// because a stop writes the person's message before its end does.
#[tokio::test]
async fn the_end_of_an_excluding_turn_and_a_forget_of_its_message_both_finish() {
    /// The advisory lock the end of a turn waits for before it erases.
    const HOLD: i64 = 7302;
    for (state, last) in endings() {
        let c = TurnCtx::new(&format!("exclusion_end_{state}")).await;
        let holder = owner_client(&c.database).await;
        // Triggers of one event fire in the order of their names, so this one runs before turns_erase_withheld.
        holder
            .batch_execute(&format!(
                "CREATE FUNCTION talk.hold_end() RETURNS trigger LANGUAGE plpgsql AS $$
                    BEGIN PERFORM pg_advisory_xact_lock({HOLD}); RETURN NULL; END $$;
                CREATE CONSTRAINT TRIGGER a_hold_end AFTER UPDATE OF state ON talk.turns
                    DEFERRABLE INITIALLY DEFERRED FOR EACH ROW
                    WHEN (OLD.state = 'running' AND NEW.state <> 'running') EXECUTE FUNCTION talk.hold_end();
                SELECT pg_advisory_lock({HOLD})"
            ))
            .await
            .unwrap();
        let mut frames = vec![
            line_frame(
                json!({"type": "message", "id": "t0", "message": {"role": "assistant", "timestamp": 1, "content": [
                {"type": "toolCall", "id": "look", "name": "search", "arguments": {"query": "room QZ4471"}}]}}),
            ),
            json!({"type": "line", "line": result_line("r0", "look", "search", false)}),
        ];
        frames.extend(step(
            "ex",
            "exclude",
            json!({"action": "exclude", "detail": "studio room number", "values": [VALUE]}),
        ));
        frames.extend(last);
        c.stand_in.next(&frames);

        let store = Store::connect(&c.database.app_dsn(), 1).await.unwrap();
        let alpha = AgentId::new("alpha");
        let person = async {
            wait_until("the value was never withheld", async || {
                let sql = "SELECT EXISTS (SELECT FROM talk.withheld WHERE reach = 'wide')";
                c.scalar::<bool>(sql, &[]).await.then_some(())
            })
            .await;
            if state == "interrupted" {
                stop(&c).await;
            }
            blocks(&c, pid(&holder).await).await;
            let said: String = c
                .scalar(
                    "SELECT uid FROM talk.messages WHERE role = 'assistant' AND strpos(tool_calls::text, $1) > 0",
                    &[&VALUE],
                )
                .await;
            let order: Uuid = c
                .scalar(
                    "WITH conversation AS (
                        INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
                        VALUES (gen_random_uuid(), 'alpha', 'agent', '') RETURNING conversation_id)
                     INSERT INTO talk.turns (turn_id, conversation_id, agent_id, state, model, reasoning_effort)
                     SELECT gen_random_uuid(), conversation_id, 'alpha', 'running', 'test-model', 'medium'
                     FROM conversation RETURNING turn_id",
                    &[],
                )
                .await;
            c.owner
                .execute(
                    "INSERT INTO talk.messages (uid, source, agent_id, turn_id, role, speaker, scope, content, content_sha256, ts)
                     VALUES ('order', 'agent', 'alpha', $1, 'user', 'owner', 'agent', $2, md5($2), now())",
                    &[&order, &format!("Forget msg:{said}.")],
                )
                .await
                .unwrap();
            // The pool has one connection, so the forget runs on this one.
            let forgetting: i32 = store
                .scoped(&alpha, async |tx| {
                    Ok(tx.query_one("SELECT pg_backend_pid()", &[]).await?.get(0))
                })
                .await
                .unwrap();
            let target = [TargetRef::Message(said)];
            let forget = forget::run(&store, None, &alpha, order, &target, Scope::Item);
            let release = async {
                wait_until("the forget never met the end of the turn", async || {
                    let sql = "SELECT cardinality(pg_blocking_pids($1)) > 0";
                    c.scalar::<bool>(sql, &[&forgetting]).await.then_some(())
                })
                .await;
                holder
                    .batch_execute(&format!("SELECT pg_advisory_unlock({HOLD})"))
                    .await
                    .unwrap();
            };
            tokio::join!(forget, release).0.map(|_| ())
        };
        let (_, forgot) = tokio::join!(
            c.post("My studio room number is QZ4471. Don't keep it."),
            person
        );
        let ended: String = c
            .scalar(
                "SELECT state FROM talk.turns WHERE turn_id <> (SELECT turn_id FROM talk.messages WHERE uid = 'order')",
                &[],
            )
            .await;
        assert_eq!(
            (forgot.map_err(|e| format!("{e:?}")), ended.as_str()),
            (Ok(()), state)
        );
        assert_eq!(copies(&c, VALUE).await, Vec::<String>::new(), "{state}");
    }
}

/// A stopped core left the rows of a turn that had ended. The start erases them, and a failure of that keeps no core down.
#[tokio::test]
async fn a_core_that_starts_erases_what_an_ended_turn_withholds() {
    let mut c = TurnCtx::new("exclusion_start").await;
    c.stand_in
        .next(&[answer_frame("n0", Some(2), "QZ4471, noted.")]);
    c.post("My studio room number is QZ4471.").await;
    c.core.terminate();
    c.owner
        .batch_execute(
            "INSERT INTO talk.withheld (turn_id, scope, reach, value)
                SELECT turn_id, 'studio room number', 'wide', 'QZ4471' FROM talk.turns;
            CREATE FUNCTION talk.refuse_erase() RETURNS trigger LANGUAGE plpgsql AS $$
                BEGIN RAISE EXCEPTION 'refused'; END $$;
            CREATE TRIGGER refuse_erase BEFORE DELETE ON talk.withheld
                FOR EACH ROW EXECUTE FUNCTION talk.refuse_erase()",
        )
        .await
        .unwrap();
    c.core = c.stand_in.core(&c.database, &c.magpie, &[]);
    let rows: i64 = c.scalar("SELECT count(*) FROM talk.withheld", &[]).await;
    assert_eq!(rows, 1, "a refused erasure keeps the row");

    c.core.terminate();
    c.owner
        .batch_execute("DROP TRIGGER refuse_erase ON talk.withheld")
        .await
        .unwrap();
    c.core = c.stand_in.core(&c.database, &c.magpie, &[]);
    assert_eq!(copies(&c, VALUE).await, Vec::<String>::new());
}

/// The end of the turn has searched its files and found nothing to look for when the detail is excluded elsewhere.
#[tokio::test]
async fn a_turn_past_its_files_when_the_detail_is_excluded_removes_them() {
    /// The advisory lock the end of a turn waits for before it locks the turn's row.
    const HOLD: i64 = 7304;
    // The store refuses to complete the last one, so it fails instead.
    let refused = ("refused", endings()[0].1.clone());
    for (state, last) in endings().into_iter().chain([refused]) {
        let c = TurnCtx::new(&format!("exclusion_files_{state}")).await;
        let holder = owner_client(&c.database).await;
        holder
            .batch_execute(&format!(
                "CREATE FUNCTION talk.hold_settle() RETURNS trigger LANGUAGE plpgsql AS $$
                    BEGIN
                        IF current_query() ~ 'SET state = ''(complete|failed|interrupted)''' THEN
                            PERFORM pg_advisory_xact_lock({HOLD});
                        END IF;
                        IF '{state}' = 'refused' AND current_query() ~ 'SET state = .complete' THEN
                            RAISE EXCEPTION 'refused';
                        END IF;
                        RETURN NULL;
                    END $$;
                CREATE TRIGGER hold_settle BEFORE UPDATE OF state ON talk.turns
                    FOR EACH STATEMENT EXECUTE FUNCTION talk.hold_settle();
                SELECT pg_advisory_lock({HOLD})"
            ))
            .await
            .unwrap();
        c.stand_in.next(&last);
        let person = async {
            let conversation = running(&c).await;
            if state == "interrupted" {
                stop(&c).await;
            }
            blocks(&c, pid(&holder).await).await;
            let folder = c.core.home.join("tool-results");
            fs::create_dir_all(&folder).unwrap();
            let file = folder.join(format!("{}-long.txt", conversation.simple()));
            fs::write(&file, format!("Room {VALUE} is upstairs")).unwrap();
            let done = exclude_elsewhere(&c).await;
            holder
                .batch_execute(&format!("SELECT pg_advisory_unlock({HOLD})"))
                .await
                .unwrap();
            done
        };
        let (_, done) = tokio::join!(c.post("My studio room number is QZ4471."), person);
        assert!(done["not_finished"].is_null(), "{done}");
        assert_eq!(copies(&c, VALUE).await, Vec::<String>::new(), "{state}");
    }
}

/// What the person adds to a running turn is being stored at the moment the detail is excluded elsewhere.
#[tokio::test]
async fn a_message_added_to_a_running_turn_beside_an_exclusion_loses_the_value() {
    let c = TurnCtx::new("exclusion_added").await;
    let adding = owner_client(&c.database).await;
    c.stand_in.next(&endings()[2].1);
    let person = async {
        running(&c).await;
        adding.batch_execute("BEGIN").await.unwrap();
        adding
            .execute(
                "INSERT INTO talk.messages (uid, source, agent_id, conversation_id, turn_id, role, speaker, speaker_ref, scope, content, content_sha256, ts)
                 SELECT 'added', 'agent', 'alpha', conversation_id::text, turn_id, 'user', 'owner', 'person:owner', 'agent', $1, md5($1), now()
                 FROM talk.turns WHERE state = 'running'",
                &[&"My studio room number is QZ4471."],
            )
            .await
            .unwrap();
        exclude_elsewhere(&c).await;
        adding.batch_execute("COMMIT").await.unwrap();
        stop(&c).await;
    };
    tokio::join!(c.post("Hello."), person);
    assert_eq!(copies(&c, VALUE).await, Vec::<String>::new());
}

/// Marks alpha's one message of the person as one that waits for the model limit to reset, and gives its address.
async fn awaits_reset(by: &Client) -> String {
    let sql = "UPDATE talk.messages SET native = native || '{\"await_reset\": true}', speaker_ref = 'person:owner'
         WHERE role = 'user' AND speaker = 'owner' RETURNING uid";
    scalar(by, sql, &[]).await
}

async fn stop_message(c: &TurnCtx, uid: &str) -> u16 {
    let stop = client()
        .post(format!("{}/alpha/talk/stop", c.core.agents))
        .query(&[("message_id", uid)])
        .header("x-lina-token", TOKEN)
        .send();
    stop.await.unwrap().status().as_u16()
}

/// Whoever erases an ended turn holds the events' lock when it asks for the turn's message. So does a stop.
#[tokio::test]
async fn a_stop_takes_the_events_lock_before_the_message_it_cancels() {
    let c = TurnCtx::new("exclusion_stop_order").await;
    c.stand_in.next(&[answer_frame("t1", Some(2), "Hello.")]);
    c.post("Hello.").await;
    let holder = owner_client(&c.database).await;
    let uid = awaits_reset(&holder).await;
    holder
        .batch_execute("BEGIN; SELECT FROM talk.messages WHERE role = 'user' FOR UPDATE")
        .await
        .unwrap();
    let person = async {
        let holder_pid = pid(&holder).await;
        blocks(&c, holder_pid).await;
        let sql = "SELECT EXISTS (SELECT FROM pg_locks AS l WHERE l.locktype = 'advisory' AND l.granted
                AND (l.classid::bigint << 32) | l.objid::bigint = hashtextextended('public.events', 0)
                AND $1 = ANY (pg_blocking_pids(l.pid)))";
        let holds: bool = c.scalar(sql, &[&holder_pid]).await;
        holder.batch_execute("COMMIT").await.unwrap();
        holds
    };
    let (stopped, holds) = tokio::join!(stop_message(&c, &uid), person);
    assert_eq!(stopped, 204);
    assert!(
        holds,
        "the stop asked for the message without the events' lock"
    );
}

/// A forget has its message when it asks for the events' lock, so the two may not take them in opposite orders.
#[tokio::test]
async fn a_stop_and_a_forget_of_the_message_it_cancels_both_finish() {
    let c = TurnCtx::new("exclusion_stop_forget").await;
    c.stand_in.next(&[answer_frame("t1", Some(2), "Hello.")]);
    c.post("Hello.").await;
    let holder = owner_client(&c.database).await;
    let uid = awaits_reset(&holder).await;
    let order = ask_elsewhere(&c, &format!("Forget msg:{uid}.")).await;
    holder
        .batch_execute("BEGIN; SELECT FROM talk.messages WHERE uid <> 'asking' FOR UPDATE")
        .await
        .unwrap();
    let store = Store::connect(&c.database.app_dsn(), 1).await.unwrap();
    let alpha = AgentId::new("alpha");
    let target = [TargetRef::Message(uid.clone())];
    let waiting = async |sessions: i64| {
        wait_until("the two never met", async || {
            let sql = "SELECT count(*) FROM pg_stat_activity
                WHERE datname = current_database() AND cardinality(pg_blocking_pids(pid)) > 0";
            (c.scalar::<i64>(sql, &[]).await >= sessions).then_some(())
        })
        .await;
    };
    let stop = async {
        waiting(1).await;
        stop_message(&c, &uid).await
    };
    let release = async {
        waiting(2).await;
        holder.batch_execute("COMMIT").await.unwrap();
    };
    let forget = forget::run(&store, None, &alpha, order, &target, Scope::Item);
    let (forgot, stopped, ()) = tokio::join!(forget, stop, release);
    assert!(forgot.is_ok(), "{:?}", forgot.err());
    assert_eq!(stopped, 204);
}

/// A stop of the whole agent keeps forgets out twice, once for the message it cancels and once for the turns still queued.
/// Two such stops may not each hold what the other waits for.
#[tokio::test]
async fn two_stops_that_cancel_a_waiting_message_both_finish() {
    let c = TurnCtx::new("exclusion_two_stops").await;
    c.stand_in.next(&[answer_frame("t1", Some(2), "Hello.")]);
    c.post("Hello.").await;
    let holder = owner_client(&c.database).await;
    awaits_reset(&holder).await;
    // A turn still queued behind the reply, opened by the core. Both stops have to mark its message.
    let turn = Uuid::new_v4();
    holder
        .execute(
            "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
             SELECT $1, 'alpha', conversation_id, 'queued', 'test-model', 'medium' FROM talk.turns",
            &[&turn],
        )
        .await
        .unwrap();
    holder
        .execute(
            "INSERT INTO talk.messages (uid, source, agent_id, conversation_id, turn_id, role, speaker, scope, content, content_sha256, ts)
             SELECT 'queued', 'agent', 'alpha', conversation_id::text, turn_id, 'user', 'gateway', 'agent', $2, md5($2), now()
             FROM talk.turns WHERE turn_id = $1",
            &[&turn, &"A note from the core."],
        )
        .await
        .unwrap();
    holder
        .batch_execute("BEGIN; SELECT FROM talk.messages WHERE uid = 'queued' FOR UPDATE")
        .await
        .unwrap();
    let stop_agent = async || {
        let stop = client()
            .post(format!("{}/alpha/talk/stop", c.core.agents))
            .header("x-lina-token", TOKEN)
            .send();
        stop.await.unwrap().status().as_u16()
    };
    let release = async {
        wait_until("the two stops never met", async || {
            let sql = "SELECT count(*) FROM pg_stat_activity
                WHERE datname = current_database() AND cardinality(pg_blocking_pids(pid)) > 0";
            (c.scalar::<i64>(sql, &[]).await >= 2).then_some(())
        })
        .await;
        holder.batch_execute("COMMIT").await.unwrap();
    };
    let (one, two, ()) = tokio::join!(stop_agent(), stop_agent(), release);
    assert_eq!((one, two), (204, 204));
    let sql = "SELECT count(*) FROM talk.messages WHERE native ? 'reset_stopped'";
    assert_eq!(c.scalar::<i64>(sql, &[]).await, 1);
}

/// A queued message held for an edit is stopped before its turn begins. Neither saw the exclusion stored beside it.
#[tokio::test]
async fn a_held_message_stored_beside_an_exclusion_loses_the_value_when_it_is_stopped() {
    let c = TurnCtx::new("exclusion_held").await;
    c.stand_in.next(&endings()[2].1);
    let person = async {
        running(&c).await;
        let queued = post_body(
            c.core.agents.clone(),
            json!({"parts": [{"type": "text", "text": "My studio room number is QZ4471."}], "after_this": true}),
        );
        let hold = async {
            let uid = wait_until("the message was never queued", async || {
                let sql = "SELECT (SELECT m.uid FROM talk.messages AS m JOIN talk.turns AS t USING (turn_id)
                    WHERE t.state = 'queued' AND m.role = 'user')";
                c.scalar::<Option<String>>(sql, &[]).await
            })
            .await;
            let held = client()
                .post(format!(
                    "{}/alpha/talk/messages/{uid}/edit/hold",
                    c.core.agents
                ))
                .header("x-lina-token", TOKEN)
                .json(&json!({"edit_id": "edit-1"}))
                .send()
                .await
                .unwrap();
            assert_eq!(held.status(), 200);
            // As the exclusion leaves it when the message is not stored yet: the scope, and nothing withheld for the turn.
            let sql = "INSERT INTO memory.exclusions (holder, scope) VALUES ('owner', 'studio room number')";
            c.owner.execute(sql, &[]).await.unwrap();
            // It stops the running turn, and the held one as soon as that is over.
            stop(&c).await;
        };
        tokio::join!(queued, hold);
    };
    tokio::join!(c.post("Hello."), person);
    wait_until("the held turn never ended", async || {
        let sql = "SELECT count(*) FROM talk.turns WHERE state = 'interrupted'";
        (c.scalar::<i64>(sql, &[]).await == 2).then_some(())
    })
    .await;
    assert_eq!(copies(&c, VALUE).await, Vec::<String>::new());
}
