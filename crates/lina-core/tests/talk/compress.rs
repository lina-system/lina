use super::*;

const PRESERVE: &str = "Preserve decisions, rationale, constraints, active tasks, file paths, commands, and specific values.";
const WINDOW: i32 = 4_000;
const UNDER: u64 = 500;
const OVER: u64 = 3_500;
const PHRASE: &str = "자두맛호떡";
const SUMMARY: &str = "첫 턴: 사람이 자두맛호떡을 기억해 달라고 했고, 에이전트는 그러기로 했어요.";
const BLOCK: &str = "## Earlier in this conversation";
const LEFT_OUT: &str = "[The middle is left out here; open on this summary gives the whole text.]";
const BLOCK_OPENING: &str = "Prior model work/tool state available.\nMUST build on prior work; NEVER duplicate prior work.\n\n<summary>\n## Earlier in this conversation\n\n";

fn ans(text: &str, prompt_tokens: u64) -> Reply {
    Reply::Stream(
        vec![text.into()],
        Some(json!({"prompt_tokens": prompt_tokens})),
    )
}

fn old_answer() -> String {
    format!(
        "{PHRASE}을 기억해 둘게요. {}",
        "첫 턴의 긴 기록입니다, ok. ".repeat(250)
    )
}

fn as_written(first: &[Value; 2]) -> Vec<Value> {
    assert!(first[1]["content"] == old_answer().trim_end());
    vec![
        first[0].clone(),
        json!({"role": "assistant", "content": old_answer()}),
    ]
}

async fn exchange(core: &Core, msg: &str) -> [Value; 2] {
    let f = say(core, msg).await;
    ev_end(&f, "run.completed done");
    [
        f[1].data["user_message"].clone(),
        json!({"role": "assistant", "content": reply_text(&f)}),
    ]
}

async fn earlier(core: &Core) -> [[Value; 2]; 2] {
    [
        exchange(core, "자두맛호떡 이야기를 기억해 주세요.").await,
        exchange(core, "두 번째 부탁이에요.").await,
    ]
}

fn msgs(r: &Request) -> &[Value] {
    &r.body["messages"].as_array().unwrap()[1..]
}
fn rows(sent: &[Value]) -> Vec<Value> {
    sent.iter().map(as_stored).collect()
}
fn is_refine(r: &Request) -> bool {
    sys(r).contains(PRESERVE)
}

async fn small(db: &Database) {
    alpha(db);
    db_exec(
        db,
        "UPDATE world.agents SET context_window = $1 WHERE agent_id = 'alpha'",
        &[&WINDOW],
    )
    .await;
}

#[tokio::test]
async fn forget_rebuilds_a_compacted_journal_before_the_first_request_after_restart() {
    let db = database("talk_forget_old_summary");
    small(&db).await;
    let (m, core) = run(
        &db,
        rs! {
            ans(&format!("surviving-rosemary {}", old_answer()), UNDER),
            ans("Second answer.", OVER),
            says("withdrawn-lavender and surviving-rosemary"),
            ans("Third answer.", UNDER)
        },
    );
    say_ok(&core, "withdrawn-lavender").await;
    say_ok(&core, "Second request.").await;
    say_ok(&core, "Third request.").await;
    assert!(is_refine(&m.requests()[2]));
    let compacted = text_of(&msgs(&m.requests()[3])[0]);
    has! { &compacted; BLOCK, "withdrawn-lavender", "surviving-rosemary" };
    drop(core);

    let c = owner(&db).await;
    c.batch_execute("CREATE TEMP TABLE old_journal AS SELECT * FROM talk.session_lines")
        .await
        .unwrap();
    let uid: String = db_one(
        &db,
        "SELECT uid FROM talk.messages WHERE role='user' AND content LIKE '%withdrawn-lavender%'",
    )
    .await;
    let reference = format!("msg:{uid}");
    let (deletion, core) = run(
        &db,
        rs! {
            rcall!("remove", forget {"refs": [&reference]}), says("Done.")
        },
    );
    say_ok(&core, &format!("Forget {reference}.")).await;
    assert_eq!(
        result_of(&deletion.requests()[1].body, "remove")["forgotten"],
        json!([reference])
    );
    lacks! { &deletion.requests()[1].body.to_string(); "withdrawn-lavender" };
    drop(core);
    c.batch_execute(
        "DELETE FROM talk.session_lines;
        INSERT INTO talk.session_lines SELECT * FROM old_journal;
        UPDATE world.agents SET context_window=100000 WHERE agent_id='alpha'",
    )
    .await
    .unwrap();
    let (after, core) = run(&db, rs! { says("Ready.") });
    say_ok(&core, "Resume.").await;
    let request = after.requests()[0].body.to_string();
    lacks! { &request; "withdrawn-lavender" };
    has! { &request; "surviving-rosemary" };
}

#[tokio::test]
async fn compress_trigger_clipped_round_and_refusal() {
    let crossed = async |db: &Database, summary: Reply| -> ([[Value; 2]; 2], Request, Request) {
        small(db).await;
        let r = rs! { ans(&old_answer(), UNDER), ans("두 번째 답이에요.", OVER), summary, ans("세 번째 답이에요.", UNDER) };
        let (m, core) = run(db, r);
        let ts = earlier(&core).await;
        let f = say_ok(&core, "세 번째 부탁이에요.").await;
        let [_, _, refine, req] = &m.requests()[..] else {
            panic!()
        };
        assert!(is_refine(refine) && text_of(&msgs(req)[0]).contains(BLOCK));
        assert!(
            rows(&msgs(req)[1..])
                == [
                    ts[1][0].clone(),
                    ts[1][1].clone(),
                    f[1].data["user_message"].clone()
                ]
        );
        (ts, refine.clone(), req.clone())
    };
    // 1. Trigger summary opens back to old messages via search + open.
    {
        let db = database("talk_compress_trigger");
        let (ts, _, req) = crossed(&db, says(SUMMARY)).await;
        let sid: i64 = db_one(&db, "SELECT summary_id FROM memory.summaries").await;
        let reference = format!("sum:{sid}");
        let txt = text_of(&msgs(&req)[0]);
        let blk = &txt[txt.find(BLOCK).unwrap()..];
        has! { blk; &format!("[{reference}] depth 0"), SUMMARY };
        let r = rs! { rcall!("call_search", search {"query": PHRASE}), rcall!("call_open", open {"ref": reference}), says("다시 읽었어요.") };
        let (m, core) = run(&db, r);
        say(&core, "처음에 부탁한 것을 찾아 주세요.").await;
        let res: Vec<Value> = results(&m.requests()[2].body)
            .iter()
            .map(|(_, c)| serde_json::from_str(c).unwrap())
            .collect();
        let [found, opened] = &res[..] else { panic!() };
        assert!(
            found["hits"]
                .as_array()
                .unwrap()
                .iter()
                .any(|h| h["ref"] == reference.as_str())
        );
        let opened_txt = vs(opened, "text");
        for m in &ts[0] {
            has! { opened_txt; &format!("] {}\n{}", vs(m, "role"), vs(m, "content")) };
        }
        assert!(opened["next"] == Value::Null);
    }
    // 2. Failed summary call preserves clipped head/tail in block.
    {
        let db = database("talk_compress_clipped");
        let (ts, refine, req) = crossed(
            &db,
            Reply::Status(500, r#"{"error":{"message":"magpie fell over"}}"#.into()),
        )
        .await;
        let inp: Vec<char> = vs(&msgs(&refine)[0], "content").chars().collect();
        assert!(inp.len() > 3_000);
        let (head, tail): (String, String) = (
            inp[..1_500].iter().collect(),
            inp[inp.len() - 1_500..].iter().collect(),
        );
        assert!(head.starts_with(&format!("user: {}", vs(&ts[0][0], "content"))));
        has! { &text_of(&msgs(&req)[0]); &format!("{head}\n\n{LEFT_OUT}\n\n{tail}") };
    }
    // 3. Tool round trigger & too-long refusal compress and continue in same turn.
    let asked_r = Reply::Asked(
        vec![call("call_search", "search", json!({"query": "없는말"}))],
        json!({"prompt_tokens": OVER}),
    );
    for (db_name, mid_reply, is_round) in [
        ("talk_compress_round", asked_r, true),
        ("talk_compress_refused", too_long_reply(), false),
    ] {
        let db = database(db_name);
        small(&db).await;
        let r = rs! { ans(&old_answer(), UNDER), ans("두 번째 답이에요.", UNDER), mid_reply, says(SUMMARY), ans("끝.", UNDER) };
        let (m, core) = run(&db, r);
        let [first, second] = earlier(&core).await;
        let f = say(&core, "세 번째 부탁이에요.").await;
        ev_end(&f, "run.completed done");
        assert!(data(&f, "run.completed").len() == 1);
        let sent = m.requests();
        let [_, _, before, refine, after] = &sent[..] else {
            panic!()
        };
        assert!(is_refine(refine) && !before.body.to_string().contains(BLOCK));
        let asked = f[1].data["user_message"].clone();
        assert!(
            rows(msgs(before))
                == [
                    &as_written(&first)[..],
                    &second[..],
                    std::slice::from_ref(&asked)
                ]
                .concat()
        );
        let blk = text_of(&msgs(after)[0]);
        assert!(blk.contains(if is_round { BLOCK } else { SUMMARY }));
        if is_round {
            let [_, kept @ .., call, res] = msgs(after) else {
                panic!()
            };
            assert!(rows(kept) == [&second[..], &[asked]].concat());
            assert!(
                call["tool_calls"][0]["id"] == "call_search"
                    && res["tool_call_id"] == "call_search"
            );
        } else {
            assert!(rows(&msgs(after)[1..]) == [&second[..], &[asked]].concat());
        }
        assert!(stored(&db).await.0 == ["complete", "complete", "complete"]);
    }
}

#[tokio::test]
async fn compress_order_old_prompt_and_kill_recovery() {
    let t_ans = |turn: usize, toks: i64| {
        Reply::Stream(
            vec![format!("Answer {turn}: {}", "ok".repeat(520))],
            Some(json!({"prompt_tokens": toks})),
        )
    };
    let conv_row = async |db: &Database| -> (String, Option<String>, Option<i64>, bool) {
        let r = db_row(
            db,
            "SELECT system_prompt, summary, after_turn, stale FROM talk.conversations",
        )
        .await;
        (r.get(0), r.get(1), r.get(2), r.get(3))
    };
    // 1. Only compression changes request prefix; refiner never sees persona or prompt.
    {
        let db = database("talk_compress_order");
        small(&db).await;
        let up = Reply::Status(
            400,
            json!({"error": {"message": "upstream down"}}).to_string(),
        );
        let bef = rs! { t_ans(1, 100), t_ans(2, 100), up, t_ans(4, 100), t_ans(5, 3_500), says("The first two turns were small talk."), t_ans(6, 100), t_ans(7, 100) };
        let aft = rs! { t_ans(8, 100), t_ans(9, 100) };
        let (before, after) = (Magpie::start(bef), Magpie::start(aft));
        let (mut turns, mut core) = (Vec::new(), Core::start(&db, &before));
        for t in 1..=9 {
            if t == 8 {
                core.terminate();
                core = Core::start(&db, &after);
            }
            let f = say(&core, &format!("turn {t}")).await;
            assert!(events(&f).contains(&if t == 3 { "error" } else { "run.completed" }));
            let comp: Vec<_> = data(&f, "assistant.completed")
                .iter()
                .map(|m| json!({"role": "assistant", "content": m["content"]}))
                .collect();
            turns.push((f[1].data["user_message"].clone(), comp));
        }
        let (refines, reqs): (Vec<_>, Vec<_>) = before
            .requests()
            .into_iter()
            .chain(after.requests())
            .partition(is_refine);
        let sent: Vec<&Vec<Value>> = reqs
            .iter()
            .map(|r| r.body["messages"].as_array().unwrap())
            .collect();
        assert!(sent.len() == turns.len() && rows(&sent[0][1..]) == [turns[0].0.clone()]);
        let mut changed = Vec::new();
        for (i, pair) in sent.windows(2).enumerate() {
            let mut exp = rows(pair[0]);
            exp.extend(turns[i].1.iter().cloned());
            exp.push(turns[i + 1].0.clone());
            if pair[1].starts_with(pair[0]) {
                assert!(rows(pair[1]) == exp);
            } else {
                changed.push(i + 2);
                assert!(rows(&pair[1][2..]) == exp[5..]);
            }
        }
        assert!(changed == [6]);
        let first = vs(&sent[0][0], "content");
        assert!(first.ends_with("\n\nAlpha answers warmly.") && sent[5][0]["content"] == first);
        let blk = text_of(&sent[5][1]);
        assert!(
            blk.starts_with(BLOCK_OPENING)
                && blk.contains("[sum:")
                && blk.contains("The first two turns were small talk.")
        );
        assert!(refines.len() == 1);
        for m in refines[0].body["messages"].as_array().unwrap() {
            lacks! { vs(m, "content"); "Alpha answers warmly.", first };
        }
    }
    // 2. Old prompt kept until next compression, which upgrades it to base+who+persona.
    {
        const OLD: &str = "You are Alpha, a LINA agent, from an older build.";
        let db = database("talk_compress_old_prompt");
        small(&db).await;
        let r = rs! { t_ans(1, 100), t_ans(2, 100), t_ans(3, 100), t_ans(4, 3_500), says("Summary."), t_ans(5, 100) };
        let (m, core) = run(&db, r);
        say(&core, "turn 1").await;
        db_exec(
            &db,
            "UPDATE talk.conversations SET system_prompt = $1",
            &[&OLD],
        )
        .await;
        for t in 2..=5 {
            assert!(events(&say(&core, &format!("turn {t}")).await).contains(&"run.completed"));
        }
        let reqs: Vec<_> = m.requests().into_iter().filter(|r| !is_refine(r)).collect();
        let sys_p: Vec<_> = reqs.iter().map(sys).collect();
        assert!(sys_p.len() == 5 && sys_p[1..4] == [OLD; 3]);
        let (stored, ..) = conv_row(&db).await;
        assert!(
            stored
                .strip_prefix(&base())
                .unwrap()
                .starts_with("\n\nYou are Alpha, a LINA agent.")
        );
        assert!(
            sys_p[4] == stored && text_of(&reqs[4].body["messages"][1]).starts_with(BLOCK_OPENING)
        );
    }
    // 3. Killed while compressing leaves row intact; next start completes compression cleanly.
    {
        let db = database("talk_compress_killed");
        small(&db).await;
        let r = rs! { t_ans(1, 100), t_ans(2, 100), t_ans(3, 100), t_ans(4, 3_500), Reply::Hold(vec![]) };
        let (m, core) = run(&db, r);
        for t in 1..=4 {
            say(&core, &format!("turn {t}")).await;
        }
        let before = conv_row(&db).await;
        assert!(before.1.is_none() && before.2.is_none() && !before.3);
        let _s = send(&core, "alpha", "turn 5").await;
        until("refine req", || async {
            m.requests().iter().any(is_refine).then_some(())
        })
        .await;
        drop(core);
        assert!(conv_row(&db).await == before);
        let r2 = rs! { says("Summary."), t_ans(6, 100) };
        let (_m2, core) = run(&db, r2);
        ev_end(&say(&core, "turn 6").await, "run.completed done");
        let (sys_p, summary, after_turn, stale) = conv_row(&db).await;
        let sum = summary.unwrap();
        assert!(sys_p == before.0 && sum.contains("[sum:") && sum.contains("Summary."));
        let second: i64 = db_one(
            &db,
            "SELECT seq FROM talk.turns ORDER BY seq OFFSET 1 LIMIT 1",
        )
        .await;
        assert!(after_turn == Some(second) && !stale && db_cnt(&db, "memory.summaries").await == 1);
    }
}
