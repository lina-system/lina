use super::*;

const VAULT: &str = "test-vault";
const SECRET: &str = "a-password-of-some-length";
const PUSH: &str = "git push --force origin main";

async fn card_id(core: &Core) -> String {
    let items = on_person(core).await;
    assert!(items.len() == 1, "{items:?}");
    vs(&items[0], "id").to_owned()
}

async fn answer_wait(db: &Database, core: &Core, id: &str, body: Value, m: &Magpie, reqs: usize) {
    ans_ok(core, id, body).await;
    settled(db, m, reqs).await;
}

fn questions(history: &Value) -> Vec<Value> {
    history["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| matches!(m["role"].as_str(), Some("clarify" | "approval")))
        .cloned()
        .collect()
}

async fn call_rows(db: &Database) -> Vec<Value> {
    let q = "SELECT jsonb_build_object('call', c.call_id, 'agent', c.agent_id, 'tool', c.tool_name,
        'state', c.state, 'writes', c.writes, 'asked', c.question IS NOT NULL, 'answer', c.answer,
        'turn', t.seq - min(t.seq) OVER ())
     FROM talk.tool_calls c JOIN talk.turns t USING (turn_id) ORDER BY t.seq, c.call_id";
    db_col(db, q).await
}

fn row(
    call: &str,
    tool: &str,
    turn: i64,
    writes: bool,
    asked: bool,
    answer: Option<&str>,
) -> Value {
    json!({"call": call, "agent": "alpha", "tool": tool, "state": "done", "writes": writes, "asked": asked, "answer": answer, "turn": turn})
}

#[tokio::test]
async fn call_records_clarify_bash_and_secrets() {
    // 1. Clarify card in history before and after answer.
    {
        let args = json!({"question": "Which day?", "choices": ["Monday", "Friday"], "recommend": "Friday", "reason": "The room is free on Friday."});
        let r = rs! { call1("call_clarify", "clarify", args), says("I will wait."), says("Friday it is.") };
        let (db, m, core) = start_alpha("engine_records_clarify", r);
        say(&core, "Book the meeting.").await;
        let before = hist(&core).await;
        let entry = questions(&before);
        assert!(
            entry.len() == 1
                && entry[0]["id"] == "call_clarify"
                && entry[0]["role"] == "clarify"
                && entry[0]["content"] == "Which day?"
        );
        assert!(
            entry[0]["question"]
                == json!({"options": ["Monday", "Friday"], "recommend": "Friday", "state": "unanswered", "answer": null, "answered_by": null, "answered_at": null})
        );
        let msgs = before["messages"].as_array().unwrap();
        let at = |w: &str| {
            msgs.iter()
                .position(|m| vs(m, "content").ends_with(w))
                .unwrap()
        };
        assert!(
            at("Book the meeting.") < at("Which day?") && at("Which day?") < at("I will wait.")
        );
        let id = card_id(&core).await;
        answer_wait(&db, &core, &id, json!({"rest": "as_recommended"}), &m, 3).await;
        let q = &questions(&hist(&core).await)[0]["question"];
        assert!(
            q["state"] == "answered"
                && q["answer"] == "Friday"
                && q["answered_by"] == "person"
                && q["answered_at"].is_number()
        );
        assert!(
            call_rows(&db).await
                == [row(
                    "call_clarify",
                    "clarify",
                    0,
                    true,
                    true,
                    Some("Friday")
                )]
        );
    }
    // 2. Bash approval card with reject; a chat message leaves the next approval card unanswered (lina#772).
    {
        let r = rs! { rcall!("call_kind", kind {"how": "proceed", "what": "operations"}), bash("call_ls", "true"), bash("call_push", PUSH), says("I will wait."), says("Left alone."), rcall!("call_kind_other", kind {"how": "proceed", "what": "operations"}), bash("call_other", "git push --force origin release"), says("I will wait."), says("As you say.") };
        let (db, m, core) = start_alpha("engine_records_ask", r);
        say(&core, "Push it.").await;
        let entry = questions(&hist(&core).await);
        assert!(
            entry.len() == 1
                && entry[0]["id"] == "call_push"
                && entry[0]["role"] == "approval"
                && entry[0]["target"] == PUSH
        );
        assert!(
            entry[0]["code"].is_string()
                && !vs(&entry[0], "content").is_empty()
                && entry[0]["question"]["options"] == json!(["approve", "reject"])
                && entry[0]["question"]["state"] == "unanswered"
        );
        let id = card_id(&core).await;
        answer_wait(&db, &core, &id, json!({"option": "reject"}), &m, 5).await;
        assert!(on_person(&core).await.is_empty());
        let feedback: Value = q1(&db,"SELECT c.detail FROM memory.corrections c JOIN permissions.decisions d ON c.decision_id=d.decision_id
            WHERE c.about='card' AND c.message_uid IS NULL AND c.said IS NULL AND c.reason='' AND d.choice='reject'
            AND d.evidence->>'card'=$1 AND NOT EXISTS (SELECT FROM permissions.call_grants WHERE answer_id=d.decision_id)",&[&id]).await;
        assert_eq!(feedback["action"], entry[0]["code"]);
        assert_eq!(feedback["target"], PUSH);
        say(&core, "Push the release branch.").await;
        say(&core, "No, leave the branch.").await;
        let hist = hist(&core).await;
        let ans: Vec<_> = questions(&hist)
            .iter()
            .map(|e| {
                (
                    e["id"].clone(),
                    e["question"]["state"].clone(),
                    e["question"]["answer"].clone(),
                )
            })
            .collect();
        assert!(
            ans == [
                (json!("call_push"), json!("answered"), json!("reject")),
                (json!("call_other"), json!("unanswered"), Value::Null)
            ]
        );
        let recorded: Vec<String> = call_rows(&db)
            .await
            .iter()
            .map(|r| vs(r, "call").into())
            .collect();
        assert!(recorded == ["call_kind", "call_push", "call_kind_other", "call_other"]);
    }
    // 3. Secret uses recorded before and after approval card without leaking value.
    {
        let del = json!({"action": "delete", "title": "mail"});
        let r = rs! {
            rcall!("call_add", secrets {"action": "add", "title": "chat", "fields": [{"label": "password", "source": "generate"}]}),
            rcall!("call_change", secrets {"action": "change", "title": "chat", "field": {"label": "password", "source": "generate"}}),
            rcall!("call_kind", kind {"how": "proceed", "what": "operations"}),
            call1("call_delete", "secrets", del.clone()), says("I will wait."),
            call1("call_again", "secrets", del), says("Deleted."),
        };
        let (db, m, core) = core_with_vault(
            "engine_records_secrets",
            json!({"mail": {"password": SECRET}}),
            r,
            &["--secrets", VAULT],
        );
        say(&core, "Store a chat login and delete the mail one.").await;
        let entry = questions(&hist(&core).await);
        assert!(
            entry.len() == 1
                && entry[0]["id"] == "call_delete"
                && entry[0]["code"] == "secret_delete"
                && entry[0]["data"] == json!({"title": "mail", "vault": VAULT})
        );
        let id = card_id(&core).await;
        answer_wait(&db, &core, &id, json!({"option": "approve"}), &m, 7).await;
        let sent = m.requests();
        assert!(
            result_of(&sent[2].body, "call_add")
                == json!({"action": "add", "title": "chat", "fields": ["password"], "vault": VAULT})
        );
        assert!(
            result_of(&sent[2].body, "call_change")
                == json!({"action": "change", "title": "chat", "fields": ["password"], "vault": VAULT})
        );
        assert!(
            result_of(&sent[6].body, "call_again")
                == json!({"action": "delete", "title": "mail", "vault": VAULT})
        );
        let rows = db_rows(
            &db,
            "SELECT agent, action, call_id FROM permissions.secret_uses ORDER BY use_id",
        )
        .await;
        let uses: Vec<(String, String, String)> = rows
            .iter()
            .map(|r| (r.get(0), r.get(1), r.get(2)))
            .collect();
        assert!(
            uses == [
                ("alpha".into(), "add".into(), "call_add".into()),
                ("alpha".into(), "change".into(), "call_change".into()),
                ("alpha".into(), "delete".into(), "call_again".into())
            ]
        );
        assert!(
            call_rows(&db).await
                == [
                    row("call_add", "secrets", 0, true, false, None),
                    row("call_change", "secrets", 0, true, false, None),
                    row("call_delete", "secrets", 0, true, true, Some("approve")),
                    row("call_kind", "kind", 0, true, false, None),
                    row("call_again", "secrets", 1, true, false, None)
                ]
        );
        lacks! { &db_one::<String>(&db, "SELECT string_agg(c::text, ' ') FROM talk.tool_calls c").await; SECRET };
        lacks! { &hist(&core).await.to_string(); SECRET };
    }
}

#[tokio::test]
async fn call_records_cut_off_and_repeated_ids() {
    // 1. Cut off by stop or dead core -> unknown, single result.
    {
        let add = |id: &str| {
            call1(
                id,
                "secrets",
                json!({"action": "add", "title": id, "fields": [{"label": "password", "source": "generate"}]}),
            )
        };
        let r = rs! { add("call_stopped"), add("call_died"), says("Noted.") };
        let (db, m, core) = core_with_vault(
            "engine_records_cut",
            json!({"mail": {"password": SECRET}}),
            r,
            &["--secrets", VAULT],
        );
        let hold_conn = owner(&db).await;
        hold_conn.batch_execute("CREATE FUNCTION goals.hold() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN PERFORM pg_advisory_xact_lock(249); RETURN NEW; END $$; CREATE TRIGGER hold BEFORE INSERT ON permissions.secret_uses FOR EACH ROW EXECUTE FUNCTION goals.hold(); SELECT pg_advisory_lock(249);").await.unwrap();
        let running = async |call: &str| {
            let q = "SELECT EXISTS (SELECT FROM pg_locks JOIN pg_database ON pg_database.oid = pg_locks.database WHERE datname = current_database() AND locktype = 'advisory' AND NOT granted) AND EXISTS (SELECT FROM talk.tool_calls WHERE call_id = $1 AND state = 'staged')";
            until(&format!("{call} staged"), || async {
                q1::<bool>(&db, q, &[&call]).await.then_some(())
            })
            .await;
        };
        let state = async |call: &str| -> String {
            q1(
                &db,
                "SELECT state FROM talk.tool_calls WHERE call_id = $1",
                &[&call],
            )
            .await
        };
        let mut stream = send(&core, "alpha", "Store a login.").await;
        running("call_stopped").await;
        assert!(stop(&core, "alpha", Some(TOKEN)).await.status() == 204);
        read(&mut stream, &mut String::new(), None).await;
        assert!(state("call_stopped").await == "unknown");
        db_batch(&db, "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = current_database() AND wait_event = 'advisory';").await;
        let _stream = send(&core, "alpha", "Store another.").await;
        running("call_died").await;
        drop(core);
        let (vault, home) = (
            scratch("engine_records_cut-vault").join("vault.json"),
            scratch("engine_records_cut-vault"),
        );
        fs::write(&vault, json!({"mail": {"password": SECRET}}).to_string()).unwrap();
        let env = [
            ("LINA_HOME", home.to_str().unwrap()),
            ("LINA_CORE_STAND_IN", vault.to_str().unwrap()),
        ];
        let core = Core::launch(&db, &m, &env, &["--secrets", VAULT]);
        assert!(state("call_died").await == "unknown");
        hold_conn
            .batch_execute("SELECT pg_advisory_unlock(249);")
            .await
            .unwrap();
        say(&core, "Are you there?").await;
        let last = m.requests().pop().unwrap();
        assert!(res_ids(&last.body) == ["call_stopped", "call_died"]);
        assert!(
            db_cnt(
                &db,
                "talk.messages WHERE role = 'tool' AND tool_call_id = 'call_died'"
            )
            .await
                == 1
        );
    }
    // 2. Repeated host call id renamed in turn and replay while keeping first row.
    {
        let list = || rcall!("call_list", work_list {});
        let r = rs! { list(), list(), says("Listed."), list(), says("Again.") };
        let (db, m, core) = start_alpha("engine_records_repeat", r);
        let f = say(&core, "List my work.").await;
        let started: Vec<_> = data(&f, "tool.started")
            .iter()
            .map(|d| &d["call_id"])
            .collect();
        assert!(started == [&json!("call_list"), &json!("call_list_dup1")]);
        assert!(res_ids(&m.requests()[2].body) == ["call_list", "call_list_dup1"]);
        assert!(
            call_rows(&db).await
                == [
                    row("call_list", "work_list", 0, false, false, None),
                    row("call_list_dup1", "work_list", 0, false, false, None)
                ]
        );
        let f2 = say(&core, "List it again.").await;
        let started2: Vec<_> = data(&f2, "tool.started")
            .iter()
            .map(|d| &d["call_id"])
            .collect();
        assert!(
            started2 == [&json!("call_list")]
                && events(&f2)
                    .iter()
                    .filter(|e| **e == "tool.completed")
                    .count()
                    == 1
        );
        assert!(
            res_ids(&m.requests()[4].body) == ["call_list", "call_list_dup1", "call_list_dup2"]
        );
        assert!(
            call_rows(&db).await
                == [
                    row("call_list", "work_list", 0, false, false, None),
                    row("call_list_dup1", "work_list", 0, false, false, None)
                ]
        );
    }
}

#[tokio::test]
async fn call_records_cutoff_result_replaced_for_provider_replay() {
    let add = call1(
        "c_cut",
        "secrets",
        json!({"action": "add", "title": "c_cut", "fields": [{"label": "password", "source": "generate"}]}),
    );
    let r = rs! { add, says("Stored."), says("Checked.") };
    let (db, m, core) = core_with_vault(
        "engine_records_cutoff_replace",
        json!({"mail": {"password": SECRET}}),
        r,
        &["--secrets", VAULT],
    );
    say(&core, "Store a login.").await;
    drop(core);

    let owner = owner(&db).await;
    let res_row = owner
        .query_one(
            "SELECT conversation_id, seq, line FROM talk.session_lines WHERE line::jsonb->'message'->>'role' = 'toolResult' AND line::jsonb->'message'->>'toolCallId' = 'c_cut'",
            &[],
        )
        .await
        .unwrap();
    let conv: uuid::Uuid = res_row.get(0);
    let cut_seq: i64 = res_row.get(1);
    let mut entry: Value = serde_json::from_str(&res_row.get::<_, String>(2)).unwrap();
    let cut_id = entry["id"].as_str().unwrap().to_owned();
    let cut_parent = entry["parentId"].as_str().unwrap().to_owned();
    entry["message"]["content"] = json!([{"type": "text", "text": "aborted"}]);
    entry["message"]["details"] = json!({
        "__synthetic": true,
        "source": "assistant_stop_error",
        "executed": false
    });
    entry["message"]["isError"] = json!(true);
    owner
        .execute(
            "UPDATE talk.session_lines SET line = $1 WHERE conversation_id = $2 AND seq = $3",
            &[&entry.to_string(), &conv, &cut_seq],
        )
        .await
        .unwrap();
    owner
        .execute(
            "DELETE FROM talk.session_lines WHERE conversation_id = $1 AND seq > $2",
            &[&conv, &cut_seq],
        )
        .await
        .unwrap();
    owner
        .execute(
            "UPDATE talk.tool_calls SET state = 'staged', writes = true, dispatch = 'sent', request_ref = 'req-cut' WHERE call_id = 'c_cut'",
            &[],
        )
        .await
        .unwrap();
    owner
        .execute(
            "UPDATE talk.messages SET native = '{\"source\":\"cutoff\",\"__synthetic\":true}'::jsonb WHERE role = 'tool' AND tool_call_id = 'c_cut'",
            &[],
        )
        .await
        .unwrap();
    owner
        .execute(
            "UPDATE talk.turns SET state = 'running', ended_at = NULL WHERE conversation_id = $1",
            &[&conv],
        )
        .await
        .unwrap();

    let home = scratch("engine_records_cutoff_replace-vault");
    let vault = home.join("vault.json");
    fs::write(&vault, json!({"mail": {"password": SECRET}}).to_string()).unwrap();
    let env = [
        ("LINA_HOME", home.to_str().unwrap()),
        ("LINA_CORE_STAND_IN", vault.to_str().unwrap()),
    ];
    let core = Core::launch(&db, &m, &env, &["--secrets", VAULT]);

    assert_eq!(
        q1::<String>(
            &db,
            "SELECT state FROM talk.tool_calls WHERE call_id = 'c_cut'",
            &[]
        )
        .await,
        "unknown"
    );
    let stored = owner
        .query(
            "SELECT seq, line::jsonb->>'id', line::jsonb->>'parentId', line::jsonb->'message'->'details'->>'source'
             FROM talk.session_lines
             WHERE conversation_id = $1 AND line::jsonb->'message'->>'role' = 'toolResult' AND line::jsonb->'message'->>'toolCallId' = 'c_cut'",
            &[&conv],
        )
        .await
        .unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].get::<_, i64>(0), cut_seq);
    assert_eq!(stored[0].get::<_, String>(1), cut_id);
    assert_eq!(stored[0].get::<_, String>(2), cut_parent);
    assert_eq!(stored[0].get::<_, String>(3), "core_outcome_unknown");

    say(&core, "What happened?").await;
    let last = m.requests().pop().unwrap();
    let replayed = result_of(&last.body, "c_cut").to_string();
    assert!(
        replayed.contains("outcome_unknown"),
        "provider-facing replay must show outcome_unknown, got: {replayed}"
    );
    assert!(
        !replayed.contains("aborted") && !replayed.contains("not executed"),
        "provider-facing replay must not keep cutoff text, got: {replayed}"
    );
}
