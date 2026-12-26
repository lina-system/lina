use std::mem;
use std::sync::mpsc;

use super::*;

#[path = "recall.rs"]
mod recall;

const WINDOW: i32 = 4_000;
const UNDER: u64 = 500;
const OVER: u64 = 3_500;
const OLDEST: &str = "plum dumpling";
const SUMMARY: &str = "The person asked the agent to remember a snack, and it agreed.";
const BLOCK: &str = "## Earlier in this conversation";
const SUMMARISING: &str = "You summarise one part of a conversation";
const THIRD: &str = "A third request.";

fn answer(text: &str, prompt_tokens: u64) -> Reply {
    Reply::Stream(vec![text.to_owned()], Some(usage(prompt_tokens, 3)))
}

fn oldest_answer() -> String {
    let words: Vec<String> = (1..700_u64)
        .map(|n| format!("w{:06x}", n * 2_654_435_761 % 0xff_ffff))
        .collect();
    format!("I will remember the {OLDEST}. {}", words.join(" "))
}

fn over_round() -> Reply {
    Reply::Asked(
        vec![call("call_search", "search", json!({"query": "zzqxvk"}))],
        usage(OVER, 3),
    )
}
async fn set_window(db: &Database) {
    db_exec(
        db,
        "UPDATE world.agents SET context_window = $1 WHERE agent_id = 'alpha'",
        &[&WINDOW],
    )
    .await;
}

async fn two_turns(db: &Database, m: &Magpie) -> Core {
    alpha(db);
    set_window(db).await;
    let core = Core::start(db, m);
    for msg in [
        format!("Please remember the {OLDEST}."),
        "A second request.".into(),
    ] {
        ev_end(&say(&core, &msg).await, "run.completed done");
    }
    core
}

fn msgs(r: &Request) -> &[Value] {
    arr(&r.body["messages"])
}
fn sent_text(r: &Request) -> String {
    msgs(r)[1..]
        .iter()
        .filter(|m| !m["content"].is_null())
        .map(text_of)
        .collect::<Vec<_>>()
        .join("\n")
}

fn shortened(r: &Request, asked: &str) {
    let text = sent_text(r);
    has! { &text; BLOCK, SUMMARY, "A second request.", "Second answer." };
    lacks! { &text; OLDEST };
    assert!(text.matches(asked).count() == 1, "{text}");
}

async fn one_chain(db: &Database) -> usize {
    let raw: Vec<String> = db_col(db, "SELECT line FROM talk.session_lines ORDER BY seq").await;
    let lines: Vec<Value> = raw
        .iter()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    let (mut last, mut ids) = (Value::Null, Vec::new());
    for entry in lines.iter().filter(|e| e.get("parentId").is_some()) {
        assert!(entry["parentId"] == last, "{entry} !~ {last}");
        last = entry["id"].clone();
        assert!(!ids.contains(&last));
        ids.push(last.clone());
    }
    lines.iter().filter(|e| e["type"] == "compaction").count()
}

fn steer_answering(with_image: bool) -> Magpie {
    const STEER: &str = "Use the blue folder.";
    let mut chats = 0;
    Magpie::answering(move |req| {
        if sys(req).starts_with(SUMMARISING) {
            return says(SUMMARY);
        }
        chats += 1;
        let hit = if with_image {
            req.body["messages"].to_string().contains(STEER)
        } else {
            sent_text(req).ends_with(STEER)
        };
        match chats {
            1 => answer(&oldest_answer(), UNDER),
            2 => answer("Second answer.", UNDER),
            3 => over_round(),
            _ if hit => answer("Steered.", UNDER),
            _ => answer("Working on it.", UNDER),
        }
    })
}

#[tokio::test]
async fn compaction_triggers_and_refusals() {
    // 1. Reply with no usage does not hide last reported prompt from trigger.
    {
        let db = alpha_db("talk_compact_no_usage");
        set_window(&db).await;
        let r = rs! { answer("First answer.", OVER), says(&oldest_answer()), says(SUMMARY), answer("Third answer.", UNDER) };
        let (m, core) = run(&db, r);
        ev_end(&say(&core, "A first request.").await, "run.completed done");
        ev_end(
            &say(&core, &format!("Please remember the {OLDEST}.")).await,
            "run.completed done",
        );
        assert!(m.requests().len() == 2);
        ev_end(&say(&core, THIRD).await, "run.completed done");
        let sent = m.requests();
        let [_, _, refine, after] = &sent[..] else {
            panic!("{} reqs", sent.len())
        };
        assert!(sys(refine).starts_with(SUMMARISING));
        has! { &sent_text(after); BLOCK, SUMMARY };
    }
    // 2. Round crossing trigger compacts mid-turn while preserving prompt and tool state.
    {
        let db = database("talk_compact_round");
        let m = Magpie::start(
            rs! { answer(&oldest_answer(), UNDER), answer("Second answer.", UNDER), over_round(), says(SUMMARY), answer("I looked.", UNDER) },
        );
        let core = two_turns(&db, &m).await;
        let f = say(&core, THIRD).await;
        ev_is(
            &f,
            "talk.started run.started tool.started tool.completed message.started assistant.delta assistant.completed run.completed done",
        );
        let asked = &f[1].data["user_message"]["content"];
        let sent = m.requests();
        let [_, _, before, refine, after] = &sent[..] else {
            panic!("{} reqs", sent.len())
        };
        assert!(sys(refine).starts_with(SUMMARISING) && !sent_text(before).contains(BLOCK));
        shortened(after, THIRD);
        let prompt: String = db_one(&db, "SELECT system_prompt FROM talk.conversations").await;
        assert!(sys(after) == prompt && sys(before) == sys(&sent[1]));
        let [.., said_now, call, result] = msgs(after) else {
            panic!()
        };
        assert!(
            heard(said_now, asked).starts_with("Today is ")
                && call["tool_calls"][0]["id"] == "call_search"
                && result["tool_call_id"] == "call_search"
        );
        let (ts, rows) = stored(&db).await;
        assert!(
            ts == ["complete", "complete", "complete"]
                && rows
                    .iter()
                    .filter(|(r, c, ..)| r == "assistant" && c == "I looked.")
                    .count()
                    == 1
        );
        let reply = f0(&f, "assistant.completed");
        assert!(
            said(&hist(&core).await).last().unwrap()
                == &(
                    reply["message_id"].clone(),
                    json!("assistant"),
                    json!("I looked.")
                )
                && one_chain(&db).await == 1
        );
    }
    // 3. Refused once -> shortened & retried; refused twice -> fails turn without 3rd try.
    for (db_name, has_second) in [
        ("talk_compact_refused", true),
        ("talk_compact_refused_twice", false),
    ] {
        let db = database(db_name);
        let tail = if has_second {
            answer("Third answer.", UNDER)
        } else {
            too_long_reply()
        };
        let m = Magpie::start(
            rs! { answer(&oldest_answer(), UNDER), answer("Second answer.", UNDER), too_long_reply(), says(SUMMARY), tail },
        );
        let core = two_turns(&db, &m).await;
        let f = say(&core, THIRD).await;
        let sent = m.requests();
        if has_second {
            assert!(events(&f) == TURN_EVENTS);
            let [_, _, refused, refine, again] = &sent[..] else {
                panic!("{} reqs", sent.len())
            };
            assert!(sys(refine).starts_with(SUMMARISING) && !sent_text(refused).contains(BLOCK));
            shortened(again, THIRD);
            assert!(
                sys(again)
                    == db_one::<String>(&db, "SELECT system_prompt FROM talk.conversations").await
            );
            heard(
                msgs(again).last().unwrap(),
                &f[1].data["user_message"]["content"],
            );
            assert!(
                stored(&db).await.0 == ["complete", "complete", "complete"]
                    && one_chain(&db).await == 1
            );
        } else {
            ev_is(&f, "talk.started run.started error done");
            assert!(f0(&f, "error")["cause"] == "refused" && sent.len() == 5);
            shortened(&sent[4], THIRD);
            assert!(stored(&db).await.0 == ["complete", "complete", "failed"]);
        }
    }
    // 4. Nothing older to summarise: fails and leaves conversation untouched.
    {
        let db = alpha_db("talk_compact_stuck");
        set_window(&db).await;
        let (m, core) = run(&db, rs! { too_long_reply() });
        let f = say(&core, "A first request.").await;
        ev_is(&f, "talk.started run.started error done");
        assert!(f0(&f, "error")["cause"] == "refused");
        has! { &db_one::<String>(&db, "SELECT error FROM talk.turns").await; "HTTP 400: the provider refused the request as too long" };
        assert!(m.requests().len() == 1 && stored(&db).await.0 == ["failed"]);
        let row = db_row(
            &db,
            "SELECT summary, after_turn, stale FROM talk.conversations",
        )
        .await;
        assert!(
            row.get::<_, Option<String>>(0).is_none()
                && row.get::<_, Option<i64>>(1).is_none()
                && !row.get::<_, bool>(2)
        );
    }
}

#[tokio::test]
async fn compaction_steers_stops_and_image_refusal() {
    // 1. Steer after compaction joins turn.
    {
        let db = database("talk_compact_steer");
        let (release, gate) = mpsc::channel();
        let r = rs! { answer(&oldest_answer(), UNDER), answer("Second answer.", UNDER), over_round(), says(SUMMARY), Reply::Gated(vec!["Working on it.".into()], gate), answer("Steered.", UNDER) };
        let m = Magpie::start(r);
        let core = two_turns(&db, &m).await;
        let (mut first, mut body) = (send(&core, "alpha", THIRD).await, String::new());
        until_requests(&m, 5).await;
        let steered = say(&core, "Use the blue folder.").await;
        release.send(()).unwrap();
        read(&mut first, &mut body, None).await;
        let first = frames(&body);
        ev_is(&steered, "talk.started done");
        assert!(steered[0].data["delivery"] == "steered");
        ev_end(&first, "run.completed done");
        assert!(data(&first, "run.completed").len() == 1);
        let answers: Vec<_> = data(&first, "assistant.completed")
            .iter()
            .map(|m| &m["content"])
            .collect();
        assert!(answers == ["Working on it.", "Steered."]);
        let sent = m.requests();
        assert!(sent.len() == 6);
        shortened(&sent[5], THIRD);
        assert!(text_of(msgs(&sent[5]).last().unwrap()).ends_with("Use the blue folder."));
        assert!(
            stored(&db).await.0 == ["complete", "complete", "complete"]
                && one_chain(&db).await == 1
        );
    }
    // 2. Steers dropped by held engine reach next engine once (plain and with image).
    for (db_name, with_image) in [
        ("talk_compact_steer_dropped", false),
        ("talk_compact_steer_image", true),
    ] {
        const STEER: &str = "Use the blue folder.";
        let db = database(db_name);
        let m = steer_answering(with_image);
        let core = two_turns(&db, &m).await;
        let own = owner(&db).await;
        hold(&own, "NEW.role = 'tool'").await;
        let (mut first, mut body) = (send(&core, "alpha", THIRD).await, String::new());
        held(&own).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        let req = if with_image {
            typed_with(STEER, &[url()])
        } else {
            typed(STEER)
        };
        let steered = frames(&whole(talk(&core, "alpha", req).await).await);
        own.batch_execute("SELECT pg_advisory_unlock(1089)")
            .await
            .unwrap();
        read(&mut first, &mut body, None).await;
        let first = frames(&body);
        assert!(steered[0].data["delivery"] == "steered");
        ev_end(&first, "run.completed done");
        let reqs = m.requests();
        let last = reqs.last().unwrap();
        if !with_image {
            let answers: Vec<_> = data(&first, "assistant.completed")
                .iter()
                .map(|m| &m["content"])
                .collect();
            assert!(answers.last() == Some(&&json!("Steered.")), "{answers:?}");
            shortened(last, THIRD);
            assert!(
                msgs(last)
                    .iter()
                    .filter(|m| m["role"] == "user" && text_of(m).ends_with(STEER))
                    .count()
                    == 1
                    && stored(&db).await.0 == ["complete", "complete", "complete"]
            );
        } else {
            assert!(
                msgs(last)
                    .iter()
                    .filter(|m| m["role"] == "user" && m.to_string().contains(STEER))
                    .count()
                    == 1
                    && images(msgs(last)) == [url()]
            );
        }
        assert!(one_chain(&db).await == 1);
    }
    // 3. Stop while refused request is shortened (under conversation row lock).
    {
        let db = alpha_db("talk_compact_refused_stop");
        let (release, gate) = mpsc::channel::<()>();
        let m = Magpie::answering(move |_| {
            let _ = gate.recv();
            too_long_reply()
        });
        let core = Core::start(&db, &m);
        let (mut first, mut body) = (
            send(&core, "alpha", "A first request.").await,
            String::new(),
        );
        until_requests(&m, 1).await;
        let own = owner(&db).await;
        own.batch_execute("BEGIN; SELECT 1 FROM talk.conversations FOR NO KEY UPDATE")
            .await
            .unwrap();
        release.send(()).unwrap();
        let lock_q = "SELECT EXISTS (SELECT FROM pg_locks JOIN pg_stat_activity USING (pid) WHERE NOT granted AND datname = current_database())";
        until("lock wait", || async {
            db_one::<bool>(&db, lock_q).await.then_some(())
        })
        .await;
        assert!(
            stop(&core, "alpha", Some(TOKEN))
                .await
                .status()
                .is_success()
        );
        read_within(&mut first, &mut body, None, Duration::from_secs(5)).await;
        own.batch_execute("COMMIT").await.unwrap();
        ev_is(
            &frames(&body),
            "talk.started run.started run.cancelled done",
        );
        assert!(m.requests().len() == 1 && stored(&db).await.0 == ["interrupted"]);
    }
    // 4. Stop after turn was shortened ends as interrupted.
    {
        let db = database("talk_compact_stop");
        let r = rs! { answer(&oldest_answer(), UNDER), answer("Second answer.", UNDER), over_round(), says(SUMMARY), Reply::Hold(vec!["Working".into()]) };
        let m = Magpie::start(r);
        let core = two_turns(&db, &m).await;
        let (mut first, mut body) = (send(&core, "alpha", THIRD).await, String::new());
        read(&mut first, &mut body, Some("event: assistant.delta")).await;
        assert!(
            stop(&core, "alpha", Some(TOKEN))
                .await
                .status()
                .is_success()
        );
        read(&mut first, &mut body, None).await;
        ev_end(&frames(&body), "run.cancelled done");
        assert!(
            m.requests().len() == 5
                && stored(&db).await.0 == ["complete", "complete", "interrupted"]
        );
    }
    // 5. Turn shortened after image refusal goes on without image.
    {
        let db = database("talk_compact_image_refused");
        let (mut chats, mut searched) = (0, false);
        let m = Magpie::answering(move |req| {
            if sys(req).starts_with(SUMMARISING) {
                return says(SUMMARY);
            }
            chats += 1;
            match chats {
                1 => answer(&oldest_answer(), UNDER),
                2 => answer("Second answer.", UNDER),
                _ if !images(msgs(req)).is_empty() => Reply::Status(
                    400,
                    json!({"error": {"message": "image input is not supported"}}).to_string(),
                ),
                _ if !mem::replace(&mut searched, true) => over_round(),
                _ => answer("I looked.", UNDER),
            }
        });
        let core = two_turns(&db, &m).await;
        let resp = talk(&core, "alpha", typed_with(THIRD, &[url()])).await;
        ev_end(&frames(&whole(resp).await), "run.completed done");
        let reqs = m.requests();
        let chats: Vec<_> = reqs
            .iter()
            .filter(|r| !sys(r).starts_with(SUMMARISING))
            .collect();
        let [_, _, refused, round, after] = &chats[..] else {
            panic!("{} chats", chats.len())
        };
        assert!(
            !sent_text(refused).contains(BLOCK)
                && images(msgs(refused)) == [url()]
                && images(msgs(round)).is_empty()
        );
        shortened(after, THIRD);
        assert!(
            images(msgs(after)).is_empty()
                && stored(&db).await.0 == ["complete", "complete", "complete"]
        );
    }
}

#[tokio::test]
async fn precover_after_lower_threshold_skips_compaction_model_call() {
    let db = alpha_db("talk_precover_threshold");
    set_window(&db).await;
    let m = Magpie::keyed(
        |r| {
            if sys(r).starts_with(SUMMARISING) {
                "summary"
            } else {
                "chat"
            }
        },
        vec![
            ("chat", answer(&oldest_answer(), 1_000)),
            ("chat", answer("Second answer.", 2_600)),
            ("chat", answer("Third answer.", 2_700)),
            ("chat", answer("Fourth answer.", 3_200)),
            ("chat", answer("Fifth answer.", UNDER)),
            ("summary", says(SUMMARY)),
        ],
    );
    let core = Core::start(&db, &m);
    ev_end(
        &say(&core, &format!("Please remember the {OLDEST}.")).await,
        "run.completed done",
    );
    ev_end(&say(&core, "Second request.").await, "run.completed done");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(db_cnt(&db, "memory.summaries").await, 0);
    assert_eq!(
        db_cnt(&db, "public.model_calls WHERE purpose = 'summary'").await,
        0
    );

    // 2,700 / 4,000 crosses the 2/3 pre-cover threshold while staying under the 3/4 compaction threshold.
    ev_end(&say(&core, "Third request.").await, "run.completed done");
    let call_ids = until("background summary after lower threshold", || async {
        let rows: Vec<i64> = db_col(
            &db,
            "SELECT call_id FROM public.model_calls WHERE purpose = 'summary' ORDER BY call_id",
        )
        .await;
        (db_cnt(&db, "memory.summaries").await == 1 && rows.len() == 1).then_some(rows)
    })
    .await;

    // Turn 4 reports >= 3/4 usage; Turn 5 compacts and places the background summary without a model call.
    ev_end(&say(&core, "Fourth request.").await, "run.completed done");
    ev_end(&say(&core, "Fifth request.").await, "run.completed done");

    let after_ids: Vec<i64> = db_col(
        &db,
        "SELECT call_id FROM public.model_calls WHERE purpose = 'summary' ORDER BY call_id",
    )
    .await;
    assert_eq!(after_ids, call_ids);
    let chats: Vec<Request> = m
        .requests()
        .into_iter()
        .filter(|r| !sys(r).starts_with(SUMMARISING))
        .collect();
    let fifth = chats.last().unwrap();
    let text = sent_text(fifth);
    has! { &text; BLOCK, SUMMARY, "Second request.", "Fourth request." };
    lacks! { &text; OLDEST };
}

#[tokio::test]
async fn live_claim_wait_and_takeover_timing() {
    let long = |turn: usize, u: Option<Value>| {
        let line = format!("{turn}번째 턴의 긴 기록입니다, ok. ");
        Reply::Stream(vec![line.repeat(30_000 / line.chars().count())], u)
    };
    let key = |r: &Request| {
        if sys(r).starts_with(SUMMARISING) {
            "summary"
        } else {
            "chat"
        }
    };
    let summary_count = |m: &Magpie| {
        m.requests()
            .into_iter()
            .filter(|r| key(r) == "summary")
            .count()
    };
    let chat_count = |m: &Magpie| {
        m.requests()
            .into_iter()
            .filter(|r| key(r) == "chat")
            .count()
    };

    for (db_name, release_early) in [
        ("talk_claim_wait_released", true),
        ("talk_claim_wait_expired", false),
    ] {
        let db = alpha_db(db_name);
        set_window(&db).await;
        let (release, gate) = mpsc::channel();
        let mut replies = vec![
            ("chat", long(1, None)),
            ("chat", long(2, None)),
            ("chat", long(3, Some(usage(OVER, 3)))),
            (
                "summary",
                Reply::Gated(vec!["앞의 두 턴 요약.".into()], gate),
            ),
            ("summary", says("세 번째 턴 요약.")),
            ("chat", says("네 번째 답이에요.")),
        ];
        if !release_early {
            replies.push(("summary", says("다시 덮은 앞의 두 턴 요약.")));
        }
        let m = Magpie::keyed(key, replies);
        let core = Core::start(&db, &m);
        for t in 1..=3 {
            ev_end(
                &say(&core, &format!("{t}번째 이야기를 길게 해 주세요.")).await,
                "run.completed done",
            );
        }
        until("background summary claim request", || async {
            (summary_count(&m) == 1).then_some(())
        })
        .await;

        let started = Instant::now();
        let mut resp = send(&core, "alpha", "4번째 이야기를 해 주세요.").await;
        let mut body = String::new();
        if release_early {
            tokio::time::sleep(Duration::from_millis(400)).await;
            assert_eq!(summary_count(&m), 1);
            release.send(()).unwrap();
        }
        until("runtime first chat request on compacting turn", || async {
            (chat_count(&m) == 4).then_some(())
        })
        .await;
        let elapsed = started.elapsed();
        if !release_early {
            release.send(()).unwrap();
        }
        read(&mut resp, &mut body, None).await;
        ev_end(&frames(&body), "run.completed done");

        let fourth = m
            .requests()
            .into_iter()
            .rfind(|r| key(r) == "chat")
            .unwrap();
        has! { &sent_text(&fourth); BLOCK };
        if release_early {
            assert_eq!(summary_count(&m), 2);
            assert!(
                elapsed < Duration::from_secs(4),
                "expected < 4s when claim released early, got {elapsed:?}"
            );
            has! { &sent_text(&fourth); "앞의 두 턴 요약." };
            eprintln!("timing_claim_released_ms={}", elapsed.as_millis());
        } else {
            assert_eq!(summary_count(&m), 3);
            assert!(
                elapsed >= Duration::from_secs(4),
                "expected >= 4s when claim held past bound, got {elapsed:?}"
            );
            eprintln!("timing_claim_held_ms={}", elapsed.as_millis());
        }
    }
}

#[tokio::test]
async fn forget_in_middle_of_covered_turns_keeps_gap_raw() {
    let db = alpha_db("talk_forget_middle_leaf");
    let m = Magpie::start(rs! {
        says("Answer 1."),
        says("Answer 2."),
        says("Answer 3."),
        says("Answer 4.")
    });
    let core = Core::start(&db, &m);
    for t in 1..=4 {
        ev_end(
            &say(&core, &format!("marker-t{t}")).await,
            "run.completed done",
        );
    }
    let rows = db_rows(
        &db,
        "SELECT t.seq, m.uid FROM talk.turns AS t JOIN talk.messages AS m USING (turn_id) WHERE m.role = 'user' ORDER BY t.seq",
    )
    .await;
    let seqs: Vec<i64> = rows.iter().map(|r| r.get(0)).collect();
    let uid_t2: String = rows[1].get(1);
    let conv: uuid::Uuid = db_one(&db, "SELECT conversation_id FROM talk.conversations").await;
    let own = owner(&db).await;
    for (from, to, text) in [
        (seqs[0], seqs[0], "summary-of-t1"),
        (seqs[1], seqs[2], "summary-of-t2-t3"),
        (seqs[3], seqs[3], "summary-of-t4"),
    ] {
        own.execute(
            "INSERT INTO memory.summaries (agent_id, conversation_id, depth, from_turn, to_turn, text) VALUES ('alpha', $1, 0, $2, $3, $4)",
            &[&conv, &from, &to, &text],
        )
        .await
        .unwrap();
    }
    own.execute(
        "UPDATE talk.conversations SET after_turn = $1, stale = false, summary = 'placed' WHERE conversation_id = $2",
        &[&seqs[3], &conv],
    )
    .await
    .unwrap();
    drop(core);

    // Forget turn 2 through the real forget tool so the trigger withdraws the middle leaf (turns 2..=3).
    let reference = format!("msg:{uid_t2}");
    let m2 = Magpie::start(rs! {
        rcall!("forget_t2", forget {"refs": [&reference]}),
        says("Forgot it."),
        says("Answer 6.")
    });
    let core = Core::start(&db, &m2);
    ev_end(
        &say(&core, &format!("Forget {reference}.")).await,
        "run.completed done",
    );
    assert_eq!(db_cnt(&db, "memory.summaries").await, 2);

    ev_end(
        &say(&core, "What do you remember?").await,
        "run.completed done",
    );
    let row = db_row(
        &db,
        "SELECT after_turn, summary, stale FROM talk.conversations",
    )
    .await;
    let (after_turn, summary, stale): (Option<i64>, Option<String>, bool) =
        (row.get(0), row.get(1), row.get(2));
    assert_eq!(after_turn, Some(seqs[0]));
    assert!(!stale);
    let summary = summary.unwrap();
    has! { &summary; "summary-of-t1" };
    lacks! { &summary; "summary-of-t4" };

    let last = m2.requests().last().unwrap().clone();
    let text = sent_text(&last);
    has! { &text; "summary-of-t1", "marker-t3", "marker-t4" };
    lacks! { &text; "marker-t2" };
}
