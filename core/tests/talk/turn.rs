use crate::server::KEY;

use super::*;

fn sent_ok(m: &Magpie, count: usize, effort: &str) {
    let reqs = m.requests();
    assert!(reqs.len() == count);
    for r in &reqs {
        assert!(
            r.headers["authorization"] == format!("Bearer {KEY}")
                && r.body["reasoning_effort"] == effort
        );
    }
}

#[tokio::test]
async fn turn_stream_replay_bubbles_and_agents() {
    // 1. One posted message streams, updates history, and stores rows.
    {
        let r = rs! { Reply::Stream(vec!["Hello, ".into(), "owner.".into()], Some(usage(4, 3))) };
        let (db, m, core, f) = ask("talk_one_turn", r, "  Hi, Alpha.  ").await;
        assert!(events(&f) == TURN_EVENTS);
        let talk = &f[0].data;
        let content = vs(&f[1].data["user_message"], "content");
        assert!(
            content.starts_with("[LINA app] ") && content.ends_with(" UTC\n\nHi, Alpha."),
            "{content:?}"
        );
        let reply = &f[2].data["message"]["id"];
        let deltas: String = data(&f, "assistant.delta")
            .iter()
            .map(|d| {
                assert!(d["message_id"] == *reply);
                vs(d, "delta")
            })
            .collect();
        assert!(deltas == "Hello, owner.");
        let (comp, run_e) = (f0(&f, "assistant.completed"), f0(&f, "run.completed"));
        assert!(
            comp["message_id"] == *reply
                && comp["content"] == "Hello, owner."
                && run_e["message_id"] == *reply
                && run_e["usage"] == counted(4, 3)
        );
        let reqs = m.requests();
        assert!(
            reqs[0].method == "POST"
                && reqs[0].path == "/v1/chat/completions"
                && reqs[0].headers["authorization"] == format!("Bearer {KEY}")
        );
        assert!(heard(&reqs[0].body["messages"][1], &json!(content)).starts_with("Today is "));
        let h = hist(&core).await;
        assert!(h["agent"] == "alpha" && h["session_id"] == talk["session_id"]);
        assert!(
            said(&h)
                == [
                    (talk["message_id"].clone(), json!("user"), json!(content)),
                    (reply.clone(), json!("assistant"), json!("Hello, owner."))
                ]
        );
        let ts: Vec<String> = db_col(&db, "SELECT state FROM talk.turns").await;
        let rows = db_rows(
            &db,
            "SELECT uid, role, content FROM talk.messages ORDER BY message_id",
        )
        .await;
        let msgs: Vec<(String, String, String)> = rows
            .iter()
            .map(|r| (r.get(0), r.get(1), r.get(2)))
            .collect();
        assert!(
            ts == ["complete"]
                && msgs
                    == [
                        (vs(talk, "message_id").into(), "user".into(), content.into()),
                        (
                            reply.as_str().unwrap().into(),
                            "assistant".into(),
                            "Hello, owner.".into()
                        )
                    ]
        );
    }
    // 2. Each request replays prior turns; failed turn omitted; persona change does not alter system prompt.
    {
        let err_r = Reply::Status(
            400,
            json!({"error": {"message": "upstream down"}}).to_string(),
        );
        let r = rs! { says("First answer."), err_r, says("Third answer.\n[next]\nAnd more."), says("Fourth answer.") };
        let (db, m, core) = start_alpha("talk_replay", r);
        let mut ts: Vec<(Value, Vec<Value>)> = Vec::new();
        let mut rec = |fs: &[Frame]| {
            let bs = data(fs, "assistant.completed")
                .iter()
                .map(|m| json!({"role": "assistant", "content": m["content"]}))
                .collect();
            ts.push((fs[1].data["user_message"].clone(), bs));
        };
        rec(&say(&core, "one").await);
        let failed = say(&core, "two").await;
        ev_is(&failed, "talk.started run.started error done");
        let err = f0(&failed, "error");
        assert!(err["cause"] == "refused" && err.get("message").is_none());
        rec(&failed);
        db.lina_core(&[
            "agent",
            "set",
            "alpha",
            "--persona",
            "Alpha now speaks in verse.",
        ]);
        drop(core);
        let core = Core::start(&db, &m);
        rec(&say(&core, "three").await);
        rec(&say(&core, "four").await);
        let sent = requests(&m);
        assert!(sent.len() == 4 && sent[0].len() == 2);
        heard(&sent[0][1], &ts[0].0["content"]);
        for (i, pair) in sent.windows(2).enumerate() {
            let (carried, opening) = pair[1].split_at(pair[1].len() - 1);
            let bubbles: Vec<_> = ts[i].1.iter().map(|m| vs(m, "content")).collect();
            let mut exp = pair[0].clone();
            if !bubbles.is_empty() {
                exp.push(json!({"role": "assistant", "content": bubbles.join("\n[next]\n")}));
            }
            assert!(carried == exp, "request {}", i + 2);
            heard(&opening[0], &ts[i + 1].0["content"]);
        }
        assert!(
            ts[2].1.len() == 2
                && sent.iter().all(|m| m[0] == sent[0][0])
                && sent[0][0]["role"] == "system"
        );
    }
    // 3. [next] split produces two messages and null usage when gateway omits usage.
    {
        let r = rs! { Reply::Stream(vec!["One.\n[ne".into(), "xt]\nTwo.".into()], None) };
        let (db, _m, core, f) = ask("talk_several", r, "Tell me twice.").await;
        ev_is(
            &f,
            "talk.started run.started message.started assistant.delta message.started assistant.delta assistant.completed assistant.completed run.completed done",
        );
        let ids: Vec<_> = data(&f, "message.started")
            .iter()
            .map(|s| &s["message"]["id"])
            .collect();
        assert!(ids[0] != ids[1]);
        for (id, text) in ids.iter().zip(["One.", "Two."]) {
            let d: String = data(&f, "assistant.delta")
                .iter()
                .filter(|d| d["message_id"] == **id)
                .map(|d| vs(d, "delta"))
                .collect();
            assert!(d == text);
        }
        let comp: Vec<_> = data(&f, "assistant.completed")
            .iter()
            .map(|c| (&c["message_id"], &c["content"]))
            .collect();
        assert!(comp == [(ids[0], &json!("One.")), (ids[1], &json!("Two."))]);
        let run_e = f0(&f, "run.completed");
        assert!(run_e["message_id"] == *ids[1] && run_e["usage"] == Value::Null);
        assert!(
            db_one::<Option<Value>>(&db, "SELECT usage FROM talk.turns")
                .await
                .is_none()
        );
        let s = said(&hist(&core).await);
        assert!(
            s[0].0 == f[0].data["message_id"]
                && s[1..]
                    == [
                        (ids[0].clone(), json!("assistant"), json!("One.")),
                        (ids[1].clone(), json!("assistant"), json!("Two."))
                    ]
        );
    }
    // 4. Second agent has its own session and prompt.
    {
        let (db, m, core) = start_alpha(
            "talk_second_agent",
            rs! { says("Alpha here."), says("Beta here.") },
        );
        say(&core, "Hello, Alpha.").await;
        db.lina_core(&[
            "agent",
            "set",
            "beta",
            "--model",
            "test-model",
            "--display-name",
            "Beta",
            "--specialty",
            "Reviews the plans.",
            "--persona",
            "Beta speaks plainly.",
        ]);
        let f = post(&core, "beta", "Hello, Beta.").await;
        assert!(f[0].data["agent"] == "beta" && reply_text(&f) == "Beta here.");
        let sent = &m.requests()[1].body["messages"];
        assert!(sent.as_array().unwrap().len() == 2);
        let sys_p = vs(&sent[0], "content");
        has! { sys_p; "You are Beta, a LINA agent.\nYour domain: Reviews the plans." };
        assert!(sys_p.ends_with("\n\nBeta speaks plainly."));
        has! { sys_p; "The other LINA agents, with the id the tools take for each:\n- Alpha, id alpha: Keeps the calendar." };
        lacks! { sys_p; "You are Alpha", "Alpha answers warmly." };
        let a_hist = hist(&core).await;
        assert!(a_hist["session_id"] != f[0].data["session_id"]);
        let contents: Vec<_> = said(&a_hist).into_iter().map(|s| s.2).collect();
        assert!(contents.len() == 2 && contents[1] == "Alpha here.");
    }
}

#[tokio::test]
async fn turn_prompts_session_header_and_retries() {
    // 1. Base texts & calendar notes; same system prompt across turns.
    {
        let (_db, m, _core, _) = ask("talk_base_texts", rs! { says("Hi.") }, "Hello.").await;
        let reqs = m.requests();
        let s = sys(&reqs[0]);
        assert!(
            s.strip_prefix(&base()).unwrap()
                == "\n\nYou are Alpha, a LINA agent.\nYour domain: Keeps the calendar.\n\nAlpha answers warmly."
        );
        has! { &text_of(&reqs[0].body["messages"][1]); "\nThe next 14 days: " };
        has! { s; "[next]" };
    }
    {
        let (db, m, core) = start_alpha("talk_same_day", rs! { says("Hi."), says("Again.") });
        db.lina_core(&["person", "set", "--name", "Mira"]);
        say(&core, "Hello.").await;
        say(&core, "Hello again.").await;
        let reqs = m.requests();
        assert!(sys(&reqs[0]) == sys(&reqs[1]));
        lacks! { sys(&reqs[0]); "Today is " };
        for (req, idx) in [(&reqs[0], 1), (&reqs[1], 3)] {
            let cal = text_of(&req.body["messages"][idx])
                .split_once("\n\n")
                .unwrap()
                .0
                .to_owned();
            assert!(
                cal.starts_with("Today is ")
                    && cal.contains(".\nThe next 14 days: ")
                    && cal.ends_with(".\nThe person: Mira.")
            );
        }
    }
    // 2. Session-id header sent on every request including retries.
    {
        let (db, m, core) = start_alpha(
            "talk_session_header",
            rs! { Reply::Busy(0), says("Here."), says("Still here.") },
        );
        let (first, second) = (say(&core, "Hello.").await, say(&core, "And now?").await);
        let conv = &first[0].data["session_id"];
        assert!(
            turns(&db).await == ["complete", "complete"] && second[0].data["session_id"] == *conv
        );
        let reqs = m.requests();
        assert!(reqs.len() == 3);
        for r in &reqs {
            assert!(r.headers["session-id"] == *conv && !r.headers.contains_key("x-session-id"));
        }
    }
    // 3. Busy / Cut retry once and succeed; 3x Busy fails with configured effort.
    let busy_r = Reply::Status(
        503,
        json!({"error": {"message": "magpie is busy"}}).to_string(),
    );
    for (db_name, first) in [("talk_retry_busy", busy_r), ("talk_retry_cut", Reply::Cut)] {
        let (db, m, _core, f) = ask(db_name, rs! { first, says("Here.") }, "Hello.").await;
        ev_end(&f, "assistant.completed run.completed done");
        assert!(turns(&db).await == ["complete"]);
        sent_ok(&m, 2, "medium");
    }
    {
        let db = database("talk_retry_spent");
        db.lina_core(&[
            "agent",
            "set",
            "alpha",
            "--model",
            "test-model",
            "--reasoning-effort",
            "high",
        ]);
        let (m, core) = run(&db, rs! { Reply::Busy(0), Reply::Busy(0), Reply::Busy(0) });
        let f = say(&core, "Hello.").await;
        ev_is(&f, "talk.started run.started error done");
        assert!(turns(&db).await == ["failed"]);
        sent_ok(&m, 3, "high");
    }
}

/// The person is not shown which model answers, so the agent is not told either (lina#2293). The turn records it.
#[tokio::test]
async fn the_first_text_names_neither_the_model_nor_the_effort() {
    let (db, m, core) = start_alpha("talk_unnamed_model", rs! { says("Hi."), says("Again.") });
    say(&core, "Hello.").await;
    say(&core, "Hello again.").await;
    let reqs = m.requests();
    assert_eq!(reqs.len(), 2);
    for req in &reqs {
        let (model, effort) = (vs(&req.body, "model"), vs(&req.body, "reasoning_effort"));
        let sent = req.body["messages"].to_string();
        has! { &sent; "Today is " };
        lacks! { &sent; model, "Model: ", "Reasoning effort" };
        lacks! { &text_of(&req.body["messages"][1]); effort };
        let kept: i64 = db_one(
            &db,
            &format!("SELECT count(*) FROM talk.turns WHERE model = '{model}' AND reasoning_effort = '{effort}'"),
        )
        .await;
        assert_eq!(kept, 2);
    }
}
