use super::*;

#[tokio::test]
async fn references_file_url_refusals_and_window_limit() {
    let last_msg = |m: &Magpie| -> Value {
        let reqs = m.requests();
        assert!(reqs.len() == 1);
        reqs[0].body["messages"]
            .as_array()
            .unwrap()
            .last()
            .unwrap()
            .clone()
    };
    // 1. Working folder @file attached to stored message.
    {
        let (db, _wd, m, _core, f) = ask_wd(
            "references_file",
            &[("notes.txt", "Buy oat milk.")],
            rs! { says("Noted.") },
            "What do I need (see @file:notes.txt)?",
        )
        .await;
        assert!(events(&f) == TURN_EVENTS);
        let msg = last_msg(&m);
        assert!(text_of(&msg).ends_with(" UTC\n\nWhat do I need (see @file:notes.txt)?\n\n--- Attached Context ---\n\n@file:notes.txt\n```\nBuy oat milk.\n```"));
        let stored_c: String =
            db_one(&db, "SELECT content FROM talk.messages WHERE role = 'user'").await;
        heard(&msg, &json!(stored_c));
    }
    // 2. .env, auth.json, and outside file listed in not-expanded block without leaking contents.
    {
        let db = alpha_db("references_refused");
        let (wd, h) = (
            workdir(&db, "references_refused"),
            scratch("references_refused_home"),
        );
        fs::write(wd.join(".env"), "MARKER=env-file-marker-6113\n").unwrap();
        fs::write(
            h.join("auth.json"),
            r#"{"marker": "auth-store-marker-2087"}"#,
        )
        .unwrap();
        let outside = Path::new(env!("CARGO_TARGET_TMPDIR")).join("references_refused_outside.txt");
        fs::write(&outside, "outside-marker-9450").unwrap();
        let m = Magpie::start(rs! { says("None of them.") });
        let core = core_at(&db, &m, &h);
        let (auth, far) = (
            format!("@file:{}", h.join("auth.json").display()),
            format!("@file:{}", outside.display()),
        );
        assert!(events(&say(&core, &format!("Read @file:.env {auth} {far}")).await) == TURN_EVENTS);
        let content = text_of(&last_msg(&m));
        let (_, missed) = content
            .split_once("\n\n--- References not expanded ---\n")
            .unwrap();
        let lines: Vec<_> = missed.lines().collect();
        assert!(lines.len() == 3);
        let exp = [
            "secret-bearing environment file",
            "LINA credential store",
            "outside the agent's working folder",
        ];
        for ((l, raw), reason) in lines.iter().zip(["@file:.env", &auth, &far]).zip(exp) {
            assert!(
                l.starts_with(&format!("- {raw}: ")) && l.contains(reason),
                "{l:?}"
            );
        }
        lacks! { &m.requests()[0].body.to_string(); "env-file-marker-6113", "auth-store-marker-2087", "outside-marker-9450" };
    }
    // 3. @url attaches fetched text.
    {
        let addr = serve_text("/page.txt", "fetched-page-text-5702").await;
        let (_db, m, _core, f) = ask(
            "references_url",
            rs! { says("Read it.") },
            &format!("Summarize @url:http://{addr}/page.txt."),
        )
        .await;
        assert!(events(&f) == TURN_EVENTS && text_of(&last_msg(&m)).ends_with(&format!("\n\n--- Attached Context ---\n\n@url:http://{addr}/page.txt\n```\nfetched-page-text-5702\n```")));
    }
    // 4. Over half context window returns 413 references_too_large and stores nothing.
    {
        let db = alpha_db("references_too_large");
        fs::write(
            workdir(&db, "references_too_large").join("long.txt"),
            "x".repeat(21),
        )
        .unwrap();
        db_batch(
            &db,
            "UPDATE world.agents SET context_window = 10 WHERE agent_id = 'alpha'",
        )
        .await;
        let (_m, core) = run(&db, vec![]);
        let (st, body) = post_json(
            &core,
            "/agents/alpha/talk",
            &json!({"message": "Read @file:long.txt"}),
        )
        .await;
        assert!(
            st == 413
                && body["error"]["code"] == "references_too_large"
                && vs(&body["error"], "message").contains("context window")
        );
        assert!(
            db_one::<i64>(
                &db,
                "SELECT (SELECT count(*) FROM talk.turns) + (SELECT count(*) FROM talk.messages)"
            )
            .await
                == 0
        );
    }
}
