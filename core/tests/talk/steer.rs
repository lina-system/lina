use std::sync::mpsc;

use super::*;

async fn steer(core: &Core, message: &str) -> (reqwest::Response, String) {
    let mut stream = send(core, "alpha", message).await;
    let mut body = String::new();
    read(&mut stream, &mut body, Some("event: talk.started")).await;
    (stream, body)
}

fn content(h: &Value, id: &Value) -> Value {
    said(h).into_iter().find(|(s, ..)| s == id).unwrap().2
}

#[tokio::test]
async fn steering_during_rounds_streaming_and_unstarted_calls() {
    // 1. Steer during tool round joins turn at next step.
    {
        let cmd = r#"touch "$TMPDIR/running"; until [ -e "$TMPDIR/release" ]; do sleep 0.05; done; echo released"#;
        let (db, m, core) = start_alpha(
            "talk_steer_round",
            rs! { bash("call_wait", cmd), says("Changed course.") },
        );
        let mut first = send(&core, "alpha", "Start the long job.").await;
        let running = written(&core.home, "running").await;
        let (mut s2, mut b2) = steer(&core, "Do the short one instead.").await;
        read(&mut s2, &mut b2, None).await;
        fs::write(running.with_file_name("release"), "").unwrap();
        let mut b1 = String::new();
        read(&mut first, &mut b1, None).await;
        let (first, second) = (frames(&b1), frames(&b2));
        ev_is(
            &first,
            "talk.started run.started tool.started tool.completed message.started assistant.delta assistant.completed run.completed done",
        );
        ev_is(&second, "talk.started done");
        assert!(second[0].data["delivery"] == "steered" && stored(&db).await.0 == ["complete"]);
        let steering = content(&hist(&core).await, &second[0].data["message_id"]);
        assert!(
            steering
                .as_str()
                .unwrap()
                .ends_with("\n\nDo the short one instead.")
        );
        let sent = requests(&m);
        assert!(sent.len() == 2 && roles(&sent[1][1..]) == ["user", "assistant", "tool", "user"]);
        assert!(
            sent[1][..sent[0].len()] == sent[0][..]
                && sent[1][3]["tool_call_id"] == "call_wait"
                && vs(&sent[1][3], "content").lines().next() == Some("released")
        );
        assert!(
            json!(text_of(&sent[1][4])) == steering
                && sent[1][4]["role"] == "user"
                && reply_text(&first) == "Changed course."
        );
    }
    // 2. Steer while final answer streams runs as next step in same turn.
    {
        let (release, gate) = mpsc::channel();
        let (db, m, core) = start_alpha(
            "talk_steer_answer",
            rs! { Reply::Gated(vec!["First ".into(), "answer.".into()], gate), says("Second answer.") },
        );
        let (mut first, mut b1) = (send(&core, "alpha", "First.").await, String::new());
        read(&mut first, &mut b1, Some("event: assistant.delta")).await;
        let (mut s2, mut b2) = steer(&core, "Second.").await;
        read(&mut s2, &mut b2, None).await;
        release.send(()).unwrap();
        read(&mut first, &mut b1, None).await;
        let (first, second) = (frames(&b1), frames(&b2));
        ev_is(
            &first,
            "talk.started run.started message.started assistant.delta message.started assistant.delta assistant.completed assistant.completed run.completed done",
        );
        ev_is(&second, "talk.started done");
        assert!(second[0].data["delivery"] == "steered");
        let ans: Vec<_> = data(&first, "assistant.completed")
            .into_iter()
            .map(|a| &a["content"])
            .collect();
        assert!(ans == ["First answer.", "Second answer."] && stored(&db).await.0 == ["complete"]);
        let steering = content(&hist(&core).await, &second[0].data["message_id"]);
        let sent = requests(&m);
        assert!(
            sent.len() == 2
                && sent[1].len() == sent[0].len() + 2
                && sent[1][..sent[0].len()] == sent[0]
        );
        assert!(sent[1][sent[0].len()] == json!({"role": "assistant", "content": "First answer."}));
        let last = sent[1].last().unwrap();
        assert!(json!(text_of(last)) == steering && last["role"] == "user");
    }
    // 3. Steer prevents unstarted queued calls from running (lina#283).
    {
        let db = alpha_db("talk_steer_calls");
        let marker = workdir(&db, "talk_steer_calls").join("marker");
        let _ = fs::remove_file(&marker);
        let cmd = r#"touch "$TMPDIR/running"; until [ -e "$TMPDIR/release" ]; do sleep 0.05; done; printf '%s%s\n' rel eased"#;
        let cs = rcalls! { "call_wait" => bash {"command": cmd}; "call_next" => write {"path": marker.to_str().unwrap(), "content": "ran"}; };
        let (m, core) = run(&db, rs! { cs, says("Reading your message.") });
        let mut first = send(&core, "alpha", "Run both.").await;
        let running = written(&core.home, "running").await;
        let (mut s2, mut b2) = steer(&core, "Skip the second.").await;
        read(&mut s2, &mut b2, None).await;
        fs::write(running.with_file_name("release"), "").unwrap();
        read(&mut first, &mut String::new(), None).await;
        assert!(!marker.exists());
        let second = frames(&b2);
        let steering = content(&hist(&core).await, &second[0].data["message_id"]);
        let sent = requests(&m);
        assert!(
            sent.len() == 2
                && roles(&sent[1][1..]) == ["user", "assistant", "tool", "tool", "user"]
        );
        let answered = results(&m.requests()[1].body);
        assert!(
            answered[1].0 == "call_next"
                && answered[1]
                    .1
                    .starts_with("Skipped due to queued user message")
        );
        assert!(json!(text_of(&sent[1][5])) == steering);
    }
}

#[tokio::test]
async fn typed_words_during_cards_queuing_and_kill_recovery() {
    // 1. Typed words answer clarify question, or close approval card without running call.
    let cmd = r#"chmod 777 no-such-file; echo run >> "$TMPDIR/ran""#;
    for (db_name, call_item, after, text, is_clarify) in [
        (
            "talk_steer_clarify",
            (
                "call_ask",
                "clarify",
                json!({"question": "Anything to bring?", "choices": ["Nothing", "The slides."], "recommend": "Nothing", "reason": "The slides are already there."}),
            ),
            rs! { says("Understood.") },
            "The slides.",
            true,
        ),
        (
            "talk_steer_approval",
            ("call_send", "bash", json!({"command": cmd})),
            rs! { bash("call_send", cmd), says("I asked again.") },
            "Send it on Friday instead.",
            false,
        ),
    ] {
        let mut r = rs! { calls(&[call_item]), says("I asked.") };
        r.extend(after);
        let count = r.len();
        let (db, m, core) = start_alpha(db_name, r);
        say_ok(&core, "Book the room.").await;
        let cards = on_person(&core).await;
        assert!(cards.len() == 1);
        let card = &cards[0];
        let answer = say(&core, text).await;
        ev_end(&answer, "run.completed done");
        assert!(stored(&db).await.0 == ["complete", "complete"]);
        let sent = requests(&m);
        assert!(sent.len() == count);
        heard(
            &sent[2][sent[1].len() + 1],
            &answer[1].data["user_message"]["content"],
        );
        let old = item_json(&core, vs(card, "id")).await;
        if is_clarify {
            assert!(
                old["state"] == "done"
                    && old["todo"]["answer"] == text
                    && old["todo"]["answered_by"] == "person"
            );
            assert!(
                card["title"] == "Anything to bring?"
                    && sent[2][2]["tool_calls"][0]["id"] == "call_ask"
                    && sent[2][3]["tool_call_id"] == "call_ask"
                    && on_person(&core).await.is_empty()
            );
        } else {
            // A message does not answer an approval card (lina#772): it stays open, and the call asked again shows the
            // same card.
            assert!(old["state"] != "done" && old["todo"]["answer"].is_null());
            let (_, last) = results(&json!({"messages": sent[3]})).pop().unwrap();
            assert!(
                last.contains(CARD)
                    && !in_scratch(&core.home, "ran").is_some_and(|p| p.exists())
                    && on_person(&core).await[0]["id"] == card["id"]
            );
        }
    }
    // 2. after_this queues turn behind running turn.
    {
        let (release, gate) = mpsc::channel();
        let (_db, m, core) = start_alpha(
            "talk_queue",
            rs! { Reply::Gated(vec!["First ".into(), "answer.".into()], gate), says("Second answer.") },
        );
        let (mut first, mut b1) = (send(&core, "alpha", "First.").await, String::new());
        read(&mut first, &mut b1, Some("event: assistant.delta")).await;
        let (mut second, mut b2) = (
            talk(&core, "alpha", typed_after("Second.")).await,
            String::new(),
        );
        read(&mut second, &mut b2, Some("event: talk.started")).await;
        assert!(m.requests().len() == 1);
        release.send(()).unwrap();
        read(&mut first, &mut b1, None).await;
        read(&mut second, &mut b2, None).await;
        let (first, second) = (frames(&b1), frames(&b2));
        assert!(
            events(&first) == TURN_EVENTS
                && events(&second) == TURN_EVENTS
                && first[0].data.get("delivery").is_none()
                && second[0].data["delivery"] == "queued"
        );
        let (h, u1, u2) = (
            hist(&core).await,
            first[1].data["user_message"]["content"].clone(),
            second[1].data["user_message"]["content"].clone(),
        );
        let exp = [
            (
                first[0].data["message_id"].clone(),
                json!("user"),
                u1.clone(),
            ),
            (
                f0(&first, "assistant.completed")["message_id"].clone(),
                json!("assistant"),
                json!("First answer."),
            ),
            (
                second[0].data["message_id"].clone(),
                json!("user"),
                u2.clone(),
            ),
            (
                f0(&second, "assistant.completed")["message_id"].clone(),
                json!("assistant"),
                json!("Second answer."),
            ),
        ];
        assert!(said(&h) == exp);
        let sent = m.requests();
        assert!(sent.len() == 2);
        let msgs = sent[1].body["messages"].as_array().unwrap();
        assert!(
            msgs[0]["role"] == "system"
                && msgs.len() == 4
                && msgs[2] == json!({"role": "assistant", "content": "First answer."})
        );
        heard(&msgs[1], &u1);
        heard(&msgs[3], &u2);
    }
    // 3. Killed core's turn is marked interrupted on restart.
    {
        let r = rs! { Reply::Hold(vec!["Half of ".into(), "an answer".into()]), says("A whole answer.") };
        let (db, m, core) = start_alpha("talk_recovery", r);
        let mut held = send(&core, "alpha", "First.").await;
        read(
            &mut held,
            &mut String::new(),
            Some("event: assistant.delta"),
        )
        .await;
        drop(core);
        let core = Core::start(&db, &m);
        let f = say(&core, "Second.").await;
        assert!(reply_text(&f) == "A whole answer.");
        let (ts, msgs) = stored(&db).await;
        assert!(
            ts == ["interrupted", "complete"]
                && msgs.iter().map(|m| m.0.as_str()).collect::<Vec<_>>()
                    == ["user", "user", "assistant"]
        );
        let sent = requests(&m);
        assert!(sent[1].len() == 3);
        for (s, msg) in sent[1][1..].iter().zip(&msgs) {
            heard(s, &json!(msg.1));
        }
    }
}

/// The engine has settled and the core stores the end of the turn when the message comes. The turn no longer takes it, so
/// it opens the next one and is answered there, once.
#[tokio::test]
async fn a_message_sent_while_a_settled_turn_is_stored_is_answered_once_by_the_next() {
    let (db, m, core) = start_alpha("steer_settled", rs! { says("Green."), says("Done too.") });
    db_batch(
        &db,
        "CREATE FUNCTION public.wait_at_the_end() RETURNS trigger LANGUAGE plpgsql AS
             'BEGIN PERFORM pg_advisory_xact_lock(1955); RETURN NEW; END';
         CREATE TRIGGER wait_at_the_end BEFORE UPDATE ON talk.turns FOR EACH ROW
             WHEN (NEW.state = 'complete') EXECUTE FUNCTION public.wait_at_the_end();",
    )
    .await;
    let gate = owner(&db).await;
    gate.batch_execute("SELECT pg_advisory_lock(1955)")
        .await
        .unwrap();
    let mut first = send(&core, "alpha", "Is the build green?").await;
    let waits = "SELECT EXISTS (SELECT FROM pg_locks WHERE locktype = 'advisory' AND NOT granted AND objid = 1955
        AND database = (SELECT oid FROM pg_database WHERE datname = current_database()))";
    until("the end of the turn", async || {
        db_one::<bool>(&db, waits).await.then_some(())
    })
    .await;
    // The answer's head comes once the message waits for the running turn.
    let mut second = send(&core, "alpha", "And that item?").await;
    gate.batch_execute("SELECT pg_advisory_unlock(1955)")
        .await
        .unwrap();
    let (mut b1, mut b2) = (String::new(), String::new());
    read(&mut first, &mut b1, None).await;
    read(&mut second, &mut b2, None).await;
    let (first, second) = (frames(&b1), frames(&b2));
    done(&first);
    done(&second);
    assert_eq!(reply_text(&first), "Green.");
    assert_eq!(reply_text(&second), "Done too.");
    assert_eq!(ended_turns(&db, 2).await, ["complete", "complete"]);
    assert_eq!(m.requests().len(), 2);
}
