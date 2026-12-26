use std::sync::mpsc;

use super::*;

async fn post_edit(core: &Core, msg: &str, op: &str, body: Value) -> reqwest::Response {
    client()
        .post(format!(
            "{}/alpha/talk/messages/{msg}/edit/{op}",
            core.agents
        ))
        .header("x-lina-token", TOKEN)
        .json(&body)
        .send()
        .await
        .unwrap()
}

#[tokio::test]
async fn held_front_of_queue_message_blocks_dispatch_until_saved_or_cancelled() {
    let (release_first, gate_first) = mpsc::channel();
    let (release_third, gate_third) = mpsc::channel();
    let replies = rs! {
        Reply::Gated(vec!["First answer.".into()], gate_first),
        says("Edited reply."),
        Reply::Gated(vec!["Third answer.".into()], gate_third),
        says("Original fourth.")
    };
    let (_db, m, core) = start_alpha("talk_queued_edit_live", replies);

    // Turn 1 starts and blocks inside the model.
    let (mut first, mut first_body) = (send(&core, "alpha", "First.").await, String::new());
    read(&mut first, &mut first_body, Some("First answer.")).await;

    // Queue Turn 2 behind Turn 1 and hold it before Turn 1 finishes.
    let (mut second, mut second_body) = (
        talk(&core, "alpha", typed_after("Stale draft")).await,
        String::new(),
    );
    read(&mut second, &mut second_body, Some("event: talk.started")).await;
    let second_id = vs(&frames(&second_body)[0].data, "message_id").to_owned();
    let hold_res: Value = post_edit(&core, &second_id, "hold", json!({"edit_id": "live-hold-1"}))
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(hold_res["state"], "held");

    // Finish Turn 1; Turn 2 must NOT dispatch while held.
    release_first.send(()).unwrap();
    read(&mut first, &mut first_body, None).await;
    done(&frames(&first_body));
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert_eq!(
        m.requests().len(),
        1,
        "held queued message must block dispatch"
    );

    // Save replacement text; Turn 2 dispatches automatically with the new words.
    let save_res: Value = post_edit(
        &core,
        &second_id,
        "save",
        json!({"edit_id": "live-hold-1", "parts": [{"type": "text", "text": "Fresh edited text"}]}),
    )
    .await
    .json()
    .await
    .unwrap();
    assert_eq!(save_res["state"], "saved");
    read(&mut second, &mut second_body, None).await;
    let second_frames = frames(&second_body);
    let run_started = second_frames
        .iter()
        .find(|f| f.event == "run.started")
        .expect("second turn emitted run.started");
    let started_content = run_started.data["user_message"]["content"].to_string();
    assert!(
        started_content.contains("Fresh edited text"),
        "{started_content}"
    );
    assert!(
        !started_content.contains("Stale draft"),
        "{started_content}"
    );
    assert_eq!(reply_text(&second_frames), "Edited reply.");
    let sent_to_model = last_body(&m)["messages"].to_string();
    assert!(
        sent_to_model.contains("Fresh edited text"),
        "{sent_to_model}"
    );
    assert!(!sent_to_model.contains("Stale draft"), "{sent_to_model}");

    // Queue Turn 3 (active) and Turn 4 (held, then cancelled) -> dispatches original text.
    let (mut third, mut third_body) = (send(&core, "alpha", "Third.").await, String::new());
    read(&mut third, &mut third_body, Some("Third answer.")).await;
    let (mut fourth, mut fourth_body) = (
        talk(&core, "alpha", typed_after("Keep original")).await,
        String::new(),
    );
    read(&mut fourth, &mut fourth_body, Some("event: talk.started")).await;
    let fourth_id = vs(&frames(&fourth_body)[0].data, "message_id").to_owned();
    let hold4: Value = post_edit(&core, &fourth_id, "hold", json!({}))
        .await
        .json()
        .await
        .unwrap();
    let edit4 = hold4["edit_id"].as_str().unwrap();
    release_third.send(()).unwrap();
    read(&mut third, &mut third_body, None).await;
    done(&frames(&third_body));
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert_eq!(
        m.requests().len(),
        3,
        "held fourth message must block dispatch"
    );

    let cancel_res: Value = post_edit(&core, &fourth_id, "cancel", json!({"edit_id": edit4}))
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(cancel_res["state"], "cancelled");
    read(&mut fourth, &mut fourth_body, None).await;
    assert_eq!(reply_text(&frames(&fourth_body)), "Original fourth.");
    assert!(
        last_body(&m)["messages"]
            .to_string()
            .contains("Keep original")
    );
}

#[tokio::test]
async fn a_saved_edit_runs_when_the_client_disconnects_before_the_answer() {
    let (release_first, gate_first) = mpsc::channel();
    let replies = rs! {
        Reply::Gated(vec!["First answer.".into()], gate_first),
        says("Edited reply."),
        says("Third answer.")
    };
    let (db, m, core) = start_alpha("talk_queued_edit_disconnect", replies);
    let own = owner(&db).await;
    hold(&own, "NEW.content LIKE '%Slow admission%'").await;

    let (mut first, mut first_body) = (send(&core, "alpha", "First.").await, String::new());
    read(&mut first, &mut first_body, Some("First answer.")).await;
    let (mut second, mut second_body) = (
        talk(&core, "alpha", typed_after("Stale draft")).await,
        String::new(),
    );
    read(&mut second, &mut second_body, Some("event: talk.started")).await;
    let second_id = vs(&frames(&second_body)[0].data, "message_id").to_owned();
    let edit = post_edit(&core, &second_id, "hold", json!({"edit_id": "lost-answer"})).await;
    assert_eq!(edit.status(), 200);
    release_first.send(()).unwrap();
    read(&mut first, &mut first_body, None).await;

    // Another message is being admitted, so the save commits and then waits for the queue.
    let request = |path: &str, body: &Value| {
        client()
            .post(format!("{}/alpha/talk{path}", core.agents))
            .header("x-lina-token", TOKEN)
            .json(body)
    };
    let third = tokio::spawn(request("", &typed_after("Slow admission")).send());
    held(&own).await;
    let body =
        json!({"edit_id": "lost-answer", "parts": [{"type": "text", "text": "Fresh edited text"}]});
    let path = format!("/messages/{second_id}/edit/save");
    let save = tokio::spawn(request(&path, &body).send());
    until("the save to commit", || async {
        let q = "SELECT EXISTS (SELECT FROM talk.queued_edits WHERE state = 'saved')";
        db_one::<bool>(&db, q).await.then_some(())
    })
    .await;
    save.abort();
    assert!(save.await.unwrap_err().is_cancelled());
    // One more round trip, so the core has seen the first connection close.
    let refused = post_edit(
        &core,
        &second_id,
        "cancel",
        json!({"edit_id": "lost-answer"}),
    )
    .await;
    assert_eq!(refused.status(), 409);
    own.batch_execute("SELECT pg_advisory_unlock(1089)")
        .await
        .unwrap();
    assert_eq!(third.await.unwrap().unwrap().status(), 200);

    // Nobody repeats the save: the first one wakes the queue although its client is gone.
    read(&mut second, &mut second_body, None).await;
    assert_eq!(reply_text(&frames(&second_body)), "Edited reply.");
    let again: Value = post_edit(&core, &second_id, "save", body)
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(
        (&again["state"], &again["replayed"]),
        (&json!("saved"), &json!(true))
    );
    let sent = m.requests()[1].body["messages"].to_string();
    assert!(sent.contains("Fresh edited text"), "{sent}");
    assert!(!sent.contains("Stale draft"), "{sent}");
}

/// Waits until `n` requests wait for the table lock on the edits.
async fn waiting_for_edits(db: &Database, n: i64) {
    until("requests to wait for the edits", || async {
        let q = "SELECT count(*) FROM pg_locks JOIN pg_database ON pg_database.oid = pg_locks.database WHERE datname = current_database() AND relation = 'talk.queued_edits'::regclass AND NOT granted";
        (db_one::<i64>(db, q).await == n).then_some(())
    })
    .await;
}

/// The queue reads that the second message is held. Then the edit ends without waking it, as when the request ended
/// right after its commit, and the client repeats the request.
async fn repeat_wakes(name: &str, op: &str, ended: &str, again: Value) {
    let (release_first, gate_first) = mpsc::channel();
    let replies = rs! {
        Reply::Gated(vec!["First answer.".into()], gate_first),
        says("Second reply.")
    };
    let (db, m, core) = start_alpha(name, replies);

    let (mut first, mut first_body) = (send(&core, "alpha", "First.").await, String::new());
    read(&mut first, &mut first_body, Some("First answer.")).await;
    let (mut second, mut second_body) = (
        talk(&core, "alpha", typed_after("Second message")).await,
        String::new(),
    );
    read(&mut second, &mut second_body, Some("event: talk.started")).await;
    let second_id = vs(&frames(&second_body)[0].data, "message_id").to_owned();
    let held = post_edit(&core, &second_id, "hold", json!({"edit_id": "lost-answer"})).await;
    assert_eq!(held.status(), 200);

    // The queue reads the edits twice: for the turn that ended, then for the held message. Each lock waits behind one
    // read, so the last one is granted only after the queue has read the hold.
    let lock = "BEGIN; LOCK TABLE talk.queued_edits IN ACCESS EXCLUSIVE MODE";
    let (a, b) = (owner(&db).await, owner(&db).await);
    a.batch_execute(lock).await.unwrap();
    release_first.send(()).unwrap();
    waiting_for_edits(&db, 1).await;
    let ((), ()) = tokio::join!(async { b.batch_execute(lock).await.unwrap() }, async {
        waiting_for_edits(&db, 2).await;
        a.batch_execute("COMMIT").await.unwrap();
    });
    waiting_for_edits(&db, 1).await;
    let ((), ()) = tokio::join!(async { a.batch_execute(lock).await.unwrap() }, async {
        waiting_for_edits(&db, 2).await;
        b.batch_execute("COMMIT").await.unwrap();
    });
    let end = format!(
        "UPDATE talk.queued_edits SET state = '{ended}', finished_at = clock_timestamp(); COMMIT"
    );
    a.batch_execute(&end).await.unwrap();
    read(&mut first, &mut first_body, None).await;
    assert_eq!(m.requests().len(), 1);

    let again: Value = post_edit(&core, &second_id, op, again)
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(
        (&again["state"], &again["replayed"]),
        (&json!(ended), &json!(true))
    );
    read(&mut second, &mut second_body, None).await;
    assert_eq!(reply_text(&frames(&second_body)), "Second reply.");
}

#[tokio::test]
async fn a_repeated_cancel_runs_a_message_whose_first_cancel_woke_nothing() {
    let again = json!({"edit_id": "lost-answer"});
    repeat_wakes(
        "talk_queued_edit_cancel_again",
        "cancel",
        "cancelled",
        again,
    )
    .await;
}

#[tokio::test]
async fn a_repeated_save_runs_a_message_whose_first_save_woke_nothing() {
    let again =
        json!({"edit_id": "lost-answer", "parts": [{"type": "text", "text": "Second message"}]});
    repeat_wakes("talk_queued_edit_save_again", "save", "saved", again).await;
}

#[tokio::test]
async fn stopping_a_held_message_marks_it_carried_so_the_next_turn_ignores_it() {
    let (release_first, gate_first) = mpsc::channel();
    let replies = rs! {
        Reply::Gated(vec!["First answer.".into()], gate_first),
        says("Fresh answer.")
    };
    let (_db, m, core) = start_alpha("talk_queued_edit_stop_carried", replies);

    let (mut first, mut first_body) = (send(&core, "alpha", "First.").await, String::new());
    read(&mut first, &mut first_body, Some("First answer.")).await;

    let (mut held, mut held_body) = (
        talk(&core, "alpha", typed_after("Abandoned draft")).await,
        String::new(),
    );
    read(&mut held, &mut held_body, Some("event: talk.started")).await;
    let held_id = vs(&frames(&held_body)[0].data, "message_id").to_owned();
    let hold_res: Value = post_edit(&core, &held_id, "hold", json!({}))
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(hold_res["state"], "held");

    release_first.send(()).unwrap();
    read(&mut first, &mut first_body, None).await;
    done(&frames(&first_body));
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert_eq!(m.requests().len(), 1);

    let stopped = client()
        .post(format!(
            "{}/alpha/talk/stop?message_id={held_id}",
            core.agents
        ))
        .header("x-lina-token", TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(stopped.status(), 204);
    read(&mut held, &mut held_body, None).await;

    let (mut next, mut next_body) = (send(&core, "alpha", "Fresh message.").await, String::new());
    read(&mut next, &mut next_body, None).await;
    assert_eq!(reply_text(&frames(&next_body)), "Fresh answer.");
    let sent = last_body(&m)["messages"].to_string();
    assert!(sent.contains("Fresh message."), "{sent}");
    assert!(!sent.contains("Abandoned draft"), "{sent}");
}
