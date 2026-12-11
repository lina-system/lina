use super::*;

#[tokio::test]
async fn read_and_grep_refusals_and_redaction() {
    // 1. Denied paths (.env, auth.json, /dev/zero) and redacted read output.
    {
        let db = alpha_db("talk_tool_refusals");
        let (wd, h) = (
            workdir(&db, "talk_tool_refusals"),
            scratch("talk_tool_refusals_home"),
        );
        fs::write(wd.join(".env"), "ENV_MARKER=env-file-marker-4121\n").unwrap();
        let store_p = h.join("auth.json");
        fs::write(&store_p, r#"{"marker": "auth-store-marker-7730"}"#).unwrap();
        let github = ["ghp", "_", "QwErTyUiOpAsDfGhJkLzXcVbNmQwErTyUiOp"].concat();
        let (key, pw, bearer) = (
            "c3ludGhldGljIGtleSBib2R5IG9ubHk",
            "synthetic-db-pass-5519",
            "synthetic-bearer-value-2264",
        );
        let notes = [
            "Plain line before.".into(),
            format!("github {github}"),
            ["-----BEGIN ", "PRIVATE KEY-----"].concat(),
            key.into(),
            ["-----END ", "PRIVATE KEY-----"].concat(),
            format!("db postgres://reader:{pw}@db.example:5432/app"),
            format!("Authorization: Bearer {bearer}"),
            "Plain line after.".into(),
        ]
        .join("\n");
        fs::write(wd.join("notes.txt"), notes).unwrap();
        let cs = rcalls! { "call_env" => read {"path": ".env"}; "call_store" => read {"path": store_p}; "call_device" => read {"path": "/dev/zero"}; "call_notes" => read {"path": "notes.txt"}; };
        let m = Magpie::start(rs! { cs, says("Three refused, one read.") });
        let core = core_at(&db, &m, &h);
        let frames = say(&core, "Read these.").await;
        let mut ended: Vec<_> = frames
            .iter()
            .filter(|f| ["tool.failed", "tool.completed"].contains(&f.event.as_str()))
            .map(|f| (vs(&f.data, "call_id"), f.event.as_str()))
            .collect();
        ended.sort_unstable();
        assert!(
            ended
                == [
                    ("call_device", "tool.failed"),
                    ("call_env", "tool.failed"),
                    ("call_notes", "tool.completed"),
                    ("call_store", "tool.failed")
                ]
        );
        ev_end(
            &frames,
            "message.started assistant.delta assistant.completed run.completed done",
        );
        let sent = m.requests();
        assert!(sent.len() == 2);
        let res = results(&sent[1].body);
        assert!(res_ids(&sent[1].body) == ["call_env", "call_store", "call_device", "call_notes"]);
        assert!(
            res[0].1
                == format!(
                    "Access denied: {} is a secret-bearing environment file and cannot be read to prevent credential leakage. If you need to check the file structure, read .env.example instead.",
                    wd.join(".env").display()
                )
        );
        assert!(
            res[1].1
                == format!(
                    "Access denied: {} is a LINA credential store and cannot be read directly.",
                    store_p.display()
                )
        );
        has! { &res[2].1; "device file" };
        for (_, r) in &res {
            lacks! { r; "env-file-marker-4121", "auth-store-marker-7730" };
        }
        has! { &res[3].1; "Plain line before.", "Plain line after.", "github «redacted:ghp_…»", "[REDACTED PRIVATE KEY]", "db postgres://reader:***@db.example:5432/app", "Authorization: Bearer «redacted-secret»" };
        lacks! { &res[3].1; &github, pw, key, bearer };
    }
    // 2. Grep round and denied paths (.env, vault, .bashrc).
    {
        let db = alpha_db("talk_search_round");
        fs::write(
            workdir(&db, "talk_search_round").join("notes.txt"),
            "the text of the notes\n",
        )
        .unwrap();
        let (m, core) = run(
            &db,
            rs! { rcall!("call_search", grep {"pattern": "text"}), says("The file says second.") },
        );
        let frames = say(&core, "Search the notes.").await;
        ev_is(
            &frames,
            "talk.started run.started tool.started tool.completed message.started assistant.delta assistant.completed run.completed done",
        );
        for ev in ["tool.started", "tool.completed"] {
            let t = f0(&frames, ev);
            assert!(
                t["call_id"] == "call_search" && t["tool_name"] == "grep" && t["preview"] == "text"
            );
        }
        let sent = m.requests();
        assert!(tool_names(&sent[0].body).contains(&"grep"));
        let res = results(&sent[1].body);
        assert!(res[0].0 == "call_search");
        let (head, rows) = res[0].1.split_once('\n').unwrap();
        assert!(
            head.starts_with("# notes.txt#")
                && rows == "*1:the text of the notes"
                && reply_text(&frames) == "The file says second."
        );
    }
    {
        let db = alpha_db("talk_search_refusals");
        let (wd, h) = (
            workdir(&db, "talk_search_refusals"),
            scratch("talk_search_refusals_home"),
        );
        fs::create_dir_all(h.join("vault")).unwrap();
        fs::write(wd.join(".env"), "ENV_MARKER=env-file-marker-5180\n").unwrap();
        fs::write(h.join("vault/token.txt"), "vault-marker-6403\n").unwrap();
        let key = ["synthetic", "-service-", "key-6620"].concat();
        fs::write(
            wd.join(".bashrc"),
            format!("alias ll='ls -l'\nexport SERVICE_API_KEY={key}\n"),
        )
        .unwrap();
        let cs = rcalls! { "call_env" => grep {"pattern": "ENV_MARKER", "path": ".env"}; "call_vault" => grep {"pattern": "vault-marker", "path": h.join("vault")}; "call_rc" => grep {"pattern": "SERVICE_API_KEY", "path": ".bashrc"}; };
        let m = Magpie::start(rs! { cs, says("Three refused.") });
        let core = core_at(&db, &m, &h);
        let frames = say(&core, "Search these.").await;
        assert!(
            data(&frames, "tool.failed").len() == 3 && data(&frames, "tool.completed").is_empty()
        );
        let res = results(&m.requests()[1].body);
        assert!(
            res[0].1
                == format!(
                    "Access denied: {} is a secret-bearing environment file and cannot be read to prevent credential leakage. If you need to check the file structure, read .env.example instead.",
                    wd.join(".env").display()
                )
        );
        assert!(
            res[1].1
                == format!(
                    "Access denied: {}/ is a LINA credential store and cannot be read directly.",
                    h.join("vault").display()
                )
        );
        assert!(
            res[2].1
                == format!(
                    "Access denied: {} holds secrets in its assignments, and their values are not shown here.",
                    wd.join(".bashrc").display()
                )
        );
        for (_, r) in &res {
            lacks! { r; "env-file-marker-5180", "vault-marker-6403", &key };
        }
    }
}

#[tokio::test]
async fn write_and_edit_files_and_approvals() {
    // 1. A write to an instruction file the core cannot keep a copy of asks (a kept one runs, lina#613, talk/kept.rs);
    // approve writes, reject leaves old file and asks again; plain file writes unasked.
    for (db_name, decision) in [
        ("talk_write_approve", "approve"),
        ("talk_write_reject", "reject"),
    ] {
        let db = alpha_db(db_name);
        let (wd, h) = folders(&db, db_name);
        let file = wd.join("AGENTS.md");
        fs::write(&file, "old\n").unwrap();
        let wr = || rcall!("call_write", write {"path": "AGENTS.md", "content": "new\n"});
        let m = Magpie::start(rs! { wr(), says("I asked."), wr(), says("Answered.") });
        let home = h.to_str().unwrap();
        let core = Core::start_with(
            &db,
            &m,
            &[("LINA_HOME", home), ("LINA_KEEP_MOST_FILES", "0")],
        );
        let f = say(&core, "Rewrite the rules.").await;
        assert!(data(&f, "approval.request").is_empty());
        assert!(
            results(&m.requests()[1].body).pop().unwrap().1 == CARD_FULL
                && fs::read_to_string(&file).unwrap() == "old\n"
        );
        let cards = on_person(&core).await;
        assert!(
            cards.len() == 1 && cards[0]["title"] == format!("write: overwrite {}", file.display())
        );
        ans_ok(&core, vs(&cards[0], "id"), json!({"option": decision})).await;
        assert!(ended_turns(&db, 2).await == ["complete", "complete"]);
        let sent = m.requests();
        assert!(sent.len() == 4);
        let second = results(&sent[3].body).pop().unwrap().1;
        if decision == "approve" {
            assert!(
                fs::read_to_string(&file).unwrap() == "new\n"
                    && second.starts_with("[AGENTS.md#")
                    && second.ends_with("]\nSuccessfully wrote 4 bytes to AGENTS.md")
            );
        } else {
            assert!(fs::read_to_string(&file).unwrap() == "old\n" && second == CARD_FULL);
            has! { &last_said(&sent[2]); &format!("My answer to \"write: overwrite {}\": reject", file.display()) };
        }
    }
    {
        let db = alpha_db("talk_write_plain");
        let (wd, h) = folders(&db, "talk_write_plain");
        let m = Magpie::start(
            rs! { rcall!("call_write", write {"path": "notes.txt", "content": "hello\n"}), says("Written.") },
        );
        let core = core_at(&db, &m, &h);
        let f = say(&core, "Write the notes.").await;
        assert!(data(&f, "approval.request").is_empty() && on_person(&core).await.is_empty());
        assert!(
            fs::read_to_string(wd.join("notes.txt")).unwrap() == "hello\n"
                && result(&m, "call_write").ends_with("]\nSuccessfully wrote 6 bytes to notes.txt")
        );
    }
    // 2. Edit with read tag changes file; edit naming denied path changes nothing.
    fn tag_of(read: &str) -> &str {
        &read.split_once('#').unwrap().1[..4]
    }
    let reads_edits = |path: &'static str, build: Box<dyn Fn(&str) -> String + Send + Sync>| {
        Magpie::answering(move |req| match results(&req.body).len() {
            0 => call1("call_read", "read", json!({"path": path})),
            1 => call1(
                "call_edit",
                "edit",
                json!({"input": build(tag_of(&results(&req.body)[0].1))}),
            ),
            _ => says("Edited."),
        })
    };
    {
        let db = alpha_db("talk_patch_replace");
        let (wd, h) = folders(&db, "talk_patch_replace");
        let file = wd.join("notes.txt");
        fs::write(&file, "one\ntwo\nthree\n").unwrap();
        let m = reads_edits(
            "notes.txt",
            Box::new(|t| format!("[notes.txt#{t}]\nPUT 2.=2:\n+2\n")),
        );
        let core = core_at(&db, &m, &h);
        let f = say(&core, "Edit the notes.").await;
        ev_is(
            &f,
            "talk.started run.started tool.started tool.completed tool.started tool.completed message.started assistant.delta assistant.completed run.completed done",
        );
        assert!(fs::read_to_string(&file).unwrap() == "one\n2\nthree\n");
        let sent = m.requests();
        assert!(
            sent.len() == 3
                && results(&sent[2].body)[1]
                    .1
                    .ends_with("]\n1:one\n2:2\n3:three")
        );
    }
    {
        let db = alpha_db("talk_patch_denied");
        let (wd, h) = folders(&db, "talk_patch_denied");
        fs::write(wd.join("a.txt"), "alpha\n").unwrap();
        let denied = h.join(".env");
        fs::write(&denied, "KEPT=1\n").unwrap();
        let shown = denied.display().to_string();
        let m = reads_edits(
            "a.txt",
            Box::new(move |t| {
                format!("[a.txt#{t}]\nPUT 1.=1:\n+changed\n[{shown}#{t}]\nPUT 1.=1:\n+SECRET=1\n")
            }),
        );
        let core = core_at(&db, &m, &h);
        say(&core, "Edit both.").await;
        assert!(
            fs::read_to_string(wd.join("a.txt")).unwrap() == "alpha\n"
                && fs::read_to_string(&denied).unwrap() == "KEPT=1\n"
        );
        let sent = m.requests();
        assert!(
            sent.len() == 3
                && results(&sent[2].body)[1].1
                    == format!(
                        "Write denied: '{}' is a protected system/credential file.",
                        denied.display()
                    )
        );
    }
}
