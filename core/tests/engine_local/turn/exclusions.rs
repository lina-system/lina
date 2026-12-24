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

/// The tables of the whole store and the files under the home that hold `text`.
async fn copies(c: &TurnCtx, text: &str) -> Vec<String> {
    let mut found: Vec<String> = c
        .col(
            "SELECT table_schema || '.' || table_name FROM information_schema.tables
             WHERE table_type = 'BASE TABLE' AND table_schema NOT IN ('pg_catalog', 'information_schema')
                 AND (xpath('/row/n/text()', query_to_xml(format(
                     'SELECT count(*) AS n FROM %I.%I AS x WHERE strpos(x::text, %L) > 0', table_schema, table_name,
                     $1::text), false, true, '')))[1]::text <> '0'",
            &[&text],
        )
        .await;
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
    frames.push(ask(
        "sh",
        "bash",
        json!({"command": format!("echo {VALUE} > note.txt")}),
        "exec",
        None,
    ));
    frames.push(json!({"type": "wait", "for": "verdict"}));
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
    assert_eq!(c.answer("sh")["verdict"], "block");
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
