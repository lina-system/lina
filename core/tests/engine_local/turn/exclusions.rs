//! An excluded detail through the served core (lina#2323): what its own turn may do with it, and what is left after.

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
    let mut folders = vec![c.stand_in.home.clone()];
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
    let engines = c.stand_in.home.join("engine/bg");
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
