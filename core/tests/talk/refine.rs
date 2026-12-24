use super::*;

const PRESERVE: &str = "Preserve decisions, rationale, constraints, active tasks, file paths, commands, and specific values.";
const PHRASE: &str = "청포도사탕";
const SUMMARY: &str =
    "앞의 두 턴: 사람이 긴 이야기를 청했고, 에이전트는 청포도사탕을 기억해 두기로 했어요.";
const PAGE: usize = 8_000;

fn long(turn: usize) -> Reply {
    let open = if turn == 1 {
        format!("{PHRASE}을 기억해 둘게요. ")
    } else {
        String::new()
    };
    let line = format!("{turn}번째 턴의 기록입니다, ok. ");
    says(&(open + &line.repeat(30_000 / line.chars().count())))
}

async fn tell(core: &Core, turns: impl IntoIterator<Item = usize>) {
    for t in turns {
        say(core, &format!("{t}번째 이야기를 길게 해 주세요.")).await;
    }
}

type Node = (i64, i32, i64, i64, String);

async fn summaries(db: &Database, count: usize) -> Vec<Node> {
    let q = "SELECT summary_id, depth, from_turn, to_turn, text FROM memory.summaries ORDER BY summary_id";
    until("summaries", || async {
        let rows = db_rows(db, q).await;
        (rows.len() >= count).then(|| {
            rows.iter()
                .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4)))
                .collect()
        })
    })
    .await
}

fn refines(m: &Magpie) -> Vec<Request> {
    m.requests()
        .into_iter()
        .filter(|r| sys(r).contains(PRESERVE))
        .collect()
}

async fn refining(m: &Magpie) {
    until("refine request", || async {
        (!refines(m).is_empty()).then_some(())
    })
    .await;
}

#[tokio::test]
async fn summary_creation_search_open_paging_and_model_call_row() {
    // 1. Model call row recorded with purpose='summary', no turn/run id.
    {
        let mut replies: Vec<Reply> = (1..=5).map(long).collect();
        replies.push(Reply::Stream(
            vec![SUMMARY.into()],
            Some(json!({"total_tokens": 41})),
        ));
        let (db, _m, core) = start_alpha("talk_refine_summary_row", replies);
        tell(&core, 1..=5).await;
        summaries(&db, 1).await;
        let rows = db_rows(&db, "SELECT agent_id, turn_id, run_id, usage, failed FROM public.model_calls WHERE purpose = 'summary'").await;
        let [r] = &rows[..] else {
            panic!("{} rows", rows.len())
        };
        assert!(
            r.get::<_, Option<String>>(0).as_deref() == Some("alpha")
                && r.get::<_, Option<uuid::Uuid>>(1).is_none()
                && r.get::<_, Option<uuid::Uuid>>(2).is_none()
        );
        assert!(
            r.get::<_, Option<Value>>(3) == Some(json!({"total_tokens": 41}))
                && !r.get::<_, bool>(4)
        );
    }
    // 2. Leaf summary covers oldest whole turns, search finds it, open pages back to messages.
    {
        let mut replies: Vec<Reply> = (1..=5).map(long).collect();
        replies.push(says(SUMMARY));
        let (db, m, core) = start_alpha("talk_refine_summary", replies);
        tell(&core, 1..=5).await;
        let sums = summaries(&db, 1).await;
        let seqs: Vec<i64> = db_col(&db, "SELECT seq FROM talk.turns ORDER BY seq").await;
        let [(id, depth, from, to, _)] = sums[..] else {
            panic!()
        };
        assert!((depth, from, to) == (0, seqs[0], seqs[1]));
        let refs = refines(&m);
        assert!(refs.len() == 1 && refs[0].body.get("tools").is_none());
        drop(core);
        let q = "SELECT m.uid, m.role, m.content FROM talk.messages AS m JOIN talk.turns AS t ON t.turn_id = m.turn_id WHERE t.seq BETWEEN $1 AND $2 ORDER BY t.seq, m.message_id";
        let under: Vec<(String, String, String)> = qrows(&db, q, &[&from, &to])
            .await
            .iter()
            .map(|r| (r.get(0), r.get(1), r.get(2)))
            .collect();
        let (said, _, _) = under.iter().find(|(_, _, c)| c.contains(PHRASE)).unwrap();
        let reference = format!("sum:{id}");
        let whole: Vec<_> = under
            .iter()
            .map(|(uid, role, content)| format!("[msg:{uid}] {role}\n{content}"))
            .collect();
        let starts: Vec<usize> = (0..whole.join("\n\n").chars().count())
            .step_by(PAGE)
            .collect();
        let mut rs = rs! { rcall!("call_search", search {"query": PHRASE}) };
        rs.extend(starts.iter().enumerate().map(|(n, at)| {
            call1(
                &format!("call_page_{n}"),
                "open",
                json!({"ref": reference, "at": at}),
            )
        }));
        rs.push(says("다 읽었어요."));
        let (m2, core) = run(&db, rs);
        say(&core, "예전 이야기를 찾아서 끝까지 열어 주세요.").await;
        let res = results_parsed(&m2.requests()[starts.len() + 1].body);
        let [(_, found), pages @ ..] = &res[..] else {
            panic!()
        };
        let refs_found: Vec<_> = found["hits"]
            .as_array()
            .unwrap()
            .iter()
            .map(|h| vs(h, "ref"))
            .collect();
        assert!(
            refs_found.contains(&format!("msg:{said}").as_str())
                && refs_found.contains(&reference.as_str())
                && pages.len() == starts.len()
        );
        let mut joined = String::new();
        for (n, (_, pg)) in pages.iter().enumerate() {
            let txt = vs(pg, "text");
            assert!(
                txt.chars().count() <= PAGE
                    && pg["next"] == starts.get(n + 1).map_or(Value::Null, |x| json!(x))
            );
            joined.push_str(txt);
        }
        for (uid, role, content) in &under {
            has! { &joined; &format!("[msg:{uid}] {role}\n{content}") };
        }
    }
}

#[tokio::test]
async fn summary_fallbacks_rollup_kill_recovery_and_nonblocking() {
    // 1. Failed or oversized summary answer preserves first/last 1500 chars of input.
    {
        let mut rs: Vec<Reply> = (1..=5).map(long).collect();
        rs.push(Reply::Status(
            500,
            r#"{"error":{"message":"magpie fell over"}}"#.into(),
        ));
        rs.extend((6..=7).map(long));
        rs.push(says(&"두 턴을 길게 되풀이합니다. ".repeat(8_000)));
        let (db, m, core) = start_alpha("talk_refine_edges", rs);
        tell(&core, 1..=5).await;
        summaries(&db, 1).await;
        tell(&core, 6..=7).await;
        let stored = summaries(&db, 2).await;
        let refs = refines(&m);
        assert!((stored.len(), refs.len()) == (2, 2));
        for ((.., txt), r) in stored.iter().zip(&refs) {
            let inp: Vec<char> = vs(&r.body["messages"][1], "content").chars().collect();
            let (first, last): (String, String) = (
                inp[..1_500].iter().collect(),
                inp[inp.len() - 1_500..].iter().collect(),
            );
            let rest = txt.strip_prefix(&first).unwrap();
            assert!(
                rest.contains(&last)
                    && rest.replace(&last, "").contains("open")
                    && txt.chars().count() < inp.len()
            );
        }
    }
    // 2. Four leaves roll up to depth-1 node without extra model call, open shows leaves.
    {
        let said: Vec<String> = (1..=4)
            .map(|l| format!("{l}번째 요약: 두 턴의 긴 기록."))
            .collect();
        let mut rs: Vec<Reply> = (1..=5).map(long).collect();
        rs.push(says(&said[0]));
        for (l, ts) in [6..=7, 8..=9, 10..=11].into_iter().enumerate() {
            rs.extend(ts.map(long));
            rs.push(says(&said[l + 1]));
        }
        let (db, m, core) = start_alpha("talk_refine_node", rs);
        tell(&core, 1..=5).await;
        summaries(&db, 1).await;
        for (l, ts) in [6..=7, 8..=9, 10..=11].into_iter().enumerate() {
            tell(&core, ts).await;
            summaries(&db, l + 2).await;
        }
        let stored = summaries(&db, 5).await;
        let [leaves @ .., (node, depth, from, to, txt)] = &stored[..] else {
            panic!()
        };
        assert!(
            leaves.len() == 4
                && leaves.iter().all(|(_, d, ..)| *d == 0)
                && (*depth, *from, *to) == (1, leaves[0].2, leaves[3].3)
        );
        assert!(
            leaves.iter().map(|(.., t)| t.as_str()).collect::<Vec<_>>() == said
                && *txt == said.join("\n\n")
                && refines(&m).len() == 4
        );
        drop(core);
        let (m2, core) = run(
            &db,
            rs! { rcall!("call_open", open {"ref": format!("sum:{node}")}), says("네 요약을 읽었어요.") },
        );
        say(&core, "가장 위의 요약을 열어 주세요.").await;
        let opened = vs(&parsed(&m2, "call_open"), "text").to_owned();
        for (id, .., t) in leaves {
            has! { &opened; &format!("[sum:{id}]\n{t}") };
        }
    }
    // 3. Killed during refine retries once; held refine does not delay user turn.
    {
        let mut rs: Vec<Reply> = (1..=5).map(long).collect();
        rs.push(Reply::Hold(vec![]));
        let (db, m, core) = start_alpha("talk_refine_killed", rs);
        tell(&core, 1..=5).await;
        refining(&m).await;
        drop(core);
        let (m2, _core) = run(&db, rs! { says(SUMMARY) });
        assert!(summaries(&db, 1).await.len() == 1 && m2.requests().len() == 1);
    }
    {
        let mut rs: Vec<Reply> = (1..=5).map(long).collect();
        rs.push(Reply::Hold(vec![]));
        rs.push(says("여섯 번째 답이에요."));
        let (db, m, core) = start_alpha("talk_refine_held", rs);
        tell(&core, 1..=5).await;
        refining(&m).await;
        ev_end(
            &say(&core, "6번째 이야기를 해 주세요.").await,
            "run.completed done",
        );
        assert!(db_cnt(&db, "memory.summaries").await == 0);
    }
}

#[tokio::test]
async fn one_expand_call_reads_a_summary_down_to_its_messages_without_a_model_call_or_a_copy() {
    let (db, m, core) = start_alpha(
        "talk_expand_sources",
        rs! { says("The first answer."), says("The second answer.") },
    );
    for msg in ["The first question.", "The second question."] {
        done(&say(&core, msg).await);
    }
    settled(&db, &m, 2).await;
    drop(core);
    // Two leaves of one turn each under a parent, and a summary whose only turn holds no message.
    db_batch(
        &db,
        "INSERT INTO memory.summaries (agent_id, holder, conversation_id, depth, from_turn, to_turn, text)
             SELECT agent_id, 'owner', conversation_id, 0, seq, seq, 'Leaf.' FROM talk.turns ORDER BY seq;
         INSERT INTO memory.summaries (agent_id, holder, conversation_id, depth, from_turn, to_turn, text)
             SELECT min(agent_id), 'owner', conversation_id, 1, min(seq), max(seq), 'Parent.'
             FROM talk.turns GROUP BY conversation_id;
         INSERT INTO memory.summaries (agent_id, holder, conversation_id, depth, from_turn, to_turn, text)
             SELECT min(agent_id), 'owner', conversation_id, 0, max(seq) + 1000, max(seq) + 1000, 'Empty.'
             FROM talk.turns GROUP BY conversation_id;
         INSERT INTO memory.summary_inputs (summary_id, ordinal, agent_id, holder, source_kind, source_id, revision)
             SELECT s.summary_id, row_number() OVER (PARTITION BY s.summary_id ORDER BY i.message_id) - 1,
                 s.agent_id, s.holder, 'message', i.message_id::text, i.revision
             FROM memory.summaries AS s, talk.summary_inputs(s.conversation_id, s.from_turn, s.to_turn) AS i
             WHERE s.depth = 0;
         INSERT INTO memory.summary_inputs (summary_id, ordinal, agent_id, holder, source_kind, source_id, revision)
             SELECT p.summary_id, row_number() OVER (ORDER BY c.from_turn) - 1,
                 p.agent_id, p.holder, 'summary', c.summary_id::text, c.summary_id::text || ':' || c.xmin::text
             FROM memory.summaries AS p JOIN memory.summaries AS c ON c.depth = 0 AND c.to_turn <= p.to_turn
             WHERE p.depth = 1;",
    )
    .await;
    let id = "SELECT summary_id FROM memory.summaries WHERE text = ";
    let parent: i64 = db_one(&db, &format!("{id}'Parent.'")).await;
    let empty: i64 = db_one(&db, &format!("{id}'Empty.'")).await;
    let said: Vec<(String, String)> = db_rows(
        &db,
        "SELECT 'msg:' || m.uid, m.content FROM talk.messages AS m JOIN talk.turns AS t USING (turn_id)
         ORDER BY t.seq, m.message_id",
    )
    .await
    .iter()
    .map(|r| (r.get(0), r.get(1)))
    .collect();
    assert_eq!(said.len(), 4);
    let copies = "memory.summaries AS s FULL JOIN memory.sources AS o ON false";
    // Each start of the core checks the embedding model once, which is no call of a turn.
    let calls = "public.model_calls WHERE purpose <> 'probe'";
    let (before, calls_before) = (db_cnt(&db, copies).await, db_cnt(&db, calls).await);

    let (m2, core) = run(
        &db,
        rs! {
            rcalls! {
                "call_expand" => expand {"ref": format!("sum:{parent}")};
                "call_open" => open {"ref": format!("sum:{empty}")};
            },
            says("I read them."),
        },
    );
    done(&say(&core, "What exactly did we say?").await);
    settled(&db, &m2, 2).await;

    let read = parsed(&m2, "call_expand");
    assert_eq!(read["status"], "complete", "{read}");
    let blocks: Vec<(String, String)> = arr(&read["blocks"])
        .iter()
        .map(|b| (vs(b, "ref").to_owned(), vs(b, "text").to_owned()))
        .collect();
    assert_eq!(blocks, said);
    for block in arr(&read["blocks"]) {
        let path = vs(block, "path");
        assert!(
            path.starts_with(&format!("sum:{parent} > sum:")) && path.ends_with(vs(block, "ref"))
        );
    }
    let nothing = parsed(&m2, "call_open");
    assert_eq!(
        nothing["note"],
        json!(lina_core::memory::expand::NO_SOURCE),
        "{nothing}"
    );
    // The turn itself asks the model twice: once for the calls and once for the answer.
    assert_eq!(m2.requests().len(), 2);
    assert_eq!(db_cnt(&db, calls).await, calls_before + 2);
    assert_eq!(db_cnt(&db, copies).await, before);
}
