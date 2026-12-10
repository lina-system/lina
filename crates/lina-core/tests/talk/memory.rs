use super::*;

const FACT: &str = "제가 제일 좋아하는 간식은 복숭아통조림이에요.";

async fn msg(db: &Database, role: &str, text: &str) -> (String, String, String, String) {
    let r = qrow(db, "SELECT uid::text, to_char(ts AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"'), grade, content FROM memory.messages WHERE role = $1 AND strpos(content, $2) > 0", &[&role, &text]).await;
    (r.get(0), r.get(1), r.get(2), r.get(3))
}

#[tokio::test]
async fn search_open_isolation_and_paging() {
    // 1. Two-character Korean search finds fact across restart.
    {
        let r = rs! { says("네, 기억해 둘게요."), rcall!("call_find", search {"query": "숭아"}), says("그건 찾았어요.") };
        let (db, m, core) = start_alpha("talk_memory_find", r);
        say(&core, FACT).await;
        say(&core, "그 간식이 뭐였죠?").await;
        let (uid, date, grade, content) = msg(&db, "user", FACT).await;
        let hit = json!({"ref": format!("msg:{uid}"), "kind": "msg", "date": date, "grade": "owner", "excerpt": content.split_whitespace().collect::<Vec<_>>().join(" ")});
        assert!(
            grade == "owner"
                && results_parsed(&m.requests()[2].body)
                    == [(
                        "call_find".into(),
                        json!({"hits": [hit], "vector_leg": NO_EMBEDDINGS})
                    )]
        );
        drop(core);
        let (m2, core) = run(
            &db,
            rs! { rcall!("call_again", search {"query": "숭아"}), says("그대로예요.") },
        );
        say(&core, "다시 한번 찾아 주세요.").await;
        assert!(
            results_parsed(&m2.requests()[1].body).pop()
                == Some((
                    "call_again".into(),
                    json!({"hits": [hit], "vector_leg": NO_EMBEDDINGS})
                ))
        );
    }
    // 2. Another agent cannot search or open private messages.
    {
        let (db, _m, core) = start_agents(
            "talk_memory_private",
            &["alpha", "beta"],
            rs! { says("네, 기억해 둘게요.") },
        );
        say(&core, FACT).await;
        let (uid, ..) = msg(&db, "user", FACT).await;
        drop(core);
        let cs = rcalls! { "call_search" => search {"query": "숭아"}; "call_open" => open {"ref": format!("msg:{uid}")}; };
        let (m, core) = run(&db, rs! { cs, says("아무것도 찾지 못했어요.") });
        post(&core, "beta", "알파가 들은 간식을 찾아 주세요.").await;
        let res = results_parsed(&m.requests()[1].body);
        assert!(
            res[0].1 == json!({"hits": [], "vector_leg": NO_EMBEDDINGS})
                && vs(&res[1].1, "error").contains("not readable")
                && res[1].1.get("text").is_none()
        );
    }
    // 3. Long message opens in 25,000-char pages joining to whole text.
    {
        const PAGE: usize = 25_000;
        let long: String = (0..3_000)
            .map(|n| format!("{n} 오늘은 날씨가 좋아요, ok. "))
            .collect();
        let (db, _m, core, _) = ask(
            "talk_memory_pages",
            rs! { says(&long) },
            "긴 글을 써 주세요.",
        )
        .await;
        let (uid, _, _, content) = msg(&db, "assistant", "2999 오늘은").await;
        drop(core);
        let len = content.chars().count();
        assert!(len > 2 * PAGE);
        let starts: Vec<_> = (0..len).step_by(PAGE).collect();
        let mut rs: Vec<_> = starts
            .iter()
            .enumerate()
            .map(|(n, at)| {
                call1(
                    &format!("call_page_{n}"),
                    "open",
                    json!({"ref": format!("msg:{uid}"), "at": at}),
                )
            })
            .collect();
        rs.push(says("끝까지 읽었어요."));
        let (m, core) = run(&db, rs);
        say(&core, "그 긴 글을 끝까지 열어 주세요.").await;
        let sent = m.requests();
        assert!(sent.len() == starts.len() + 1);
        let pages = results_parsed(&sent[starts.len()].body);
        assert!(pages.len() == starts.len());
        let mut joined = String::new();
        for (n, (_, pg)) in pages.iter().enumerate() {
            let txt = vs(pg, "text");
            assert!(
                txt.chars().count() <= PAGE
                    && pg["next"] == starts.get(n + 1).map_or(Value::Null, |x| json!(x))
            );
            joined.push_str(txt);
        }
        assert!(joined == content);
    }
    // 4. Search + open in one round calls no extra model and ends done.
    {
        let (db, _m, core, _) = ask(
            "talk_memory_round",
            rs! { says("네, 기억해 둘게요.") },
            FACT,
        )
        .await;
        let (uid, _, _, content) = msg(&db, "user", FACT).await;
        drop(core);
        let cs = rcalls! { "call_search" => search {"query": "복숭아"}; "call_open" => open {"ref": format!("msg:{uid}")}; };
        let (m, core) = run(&db, rs! { cs, says("찾아서 열어 봤어요.") });
        say(&core, "그 간식을 찾아서 열어 주세요.").await;
        let sent = m.requests();
        assert!(
            sent.len() == 2
                && states(&db).await
                    == [
                        ("call_open".into(), "done".into()),
                        ("call_search".into(), "done".into())
                    ]
        );
        let res = results_parsed(&sent[1].body);
        assert!(
            res[0].0 == "call_search"
                && res[1].0 == "call_open"
                && res[0].1["hits"][0]["ref"] == format!("msg:{uid}")
                && res[1].1["text"] == content
                && res[1].1["next"].is_null()
        );
    }
}
