use lina_core::memory::inner::{self, InnerSource, NewInnerNote};
use lina_core::memory::reads::{self, InnerNote};
use lina_core::skills;
use uuid::Uuid;

use super::*;

#[tokio::test]
async fn talk_turn_records_receipts_survives_restart_keeps_rule_words_and_hides_inner_from_api() {
    let db = alpha_db("talk_reads");
    let h = home("talk_reads");
    let skill_dir = h.join("skills/notes/meeting-notes");
    write_skill(
        &skill_dir,
        "name: meeting-notes\ndescription: Writes meeting notes.",
        "# Meeting notes\n\nKeep actions clear.\n",
    );
    let expected_skill_version = skills::version(&skill_dir);

    let seed_msg = "Use tables.";
    let own = owner(&db).await;
    let seed_msg_id: i64 = own
        .query_one(
            "INSERT INTO talk.messages (uid, source, agent_id, session_id, role, speaker, grade, scope, content, content_sha256, ts)
             VALUES ('alpha:seed', 'agent', 'alpha', 's', 'user', 'owner', 'owner', 'agent', $1, 'x', now())
             RETURNING message_id",
            &[&seed_msg],
        )
        .await
        .unwrap()
        .get(0);
    let rule_id = Uuid::new_v4();
    let app_store = store(&db).await;
    let alpha_id = AgentId::new("alpha");
    app_store
        .scoped(&alpha_id, async |tx| {
            tx.execute(
                "SELECT memory.record_standing_rule($1, 'alpha:seed', 'conduct', 'all', '*', NULL, 'Use tables.')",
                &[&rule_id],
            )
            .await?;
            Ok(())
        })
        .await
        .unwrap();

    own.execute(
        "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth, person)
         VALUES ('person:owner', '*', 'person', 'owner', '', 'owner')",
        &[],
    )
    .await
    .unwrap();
    let briefing_line: i64 = own
        .query_one(
            "INSERT INTO memory.lines (agent_id, page_slug, at, grade, text)
             VALUES ('*', 'person:owner', '2026-11-20', 'agent', 'Rowan reviews on Mondays.')
             RETURNING line_id",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    own.execute(
        "INSERT INTO memory.line_sources (line_id, message_id, agent_id) VALUES ($1, $2, 'alpha')",
        &[&briefing_line, &seed_msg_id],
    )
    .await
    .unwrap();

    let search_line: i64 = own
        .query_one(
            "INSERT INTO memory.lines (agent_id, page_slug, at, grade, text)
             VALUES ('*', 'person:owner', '2026-11-21', 'agent', 'The marmot colony lives on the east slope.')
             RETURNING line_id",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    own.execute(
        "INSERT INTO memory.line_sources (line_id, message_id, agent_id) VALUES ($1, $2, 'alpha')",
        &[&search_line, &seed_msg_id],
    )
    .await
    .unwrap();

    // Seed a prior turn and source/span so `open("span:<id>")` has a readable span.
    let prior_conv = Uuid::new_v4();
    let prior_turn = Uuid::new_v4();
    own.execute(
        "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
         VALUES ($1, 'alpha', 'goal', 'Seed')",
        &[&prior_conv],
    )
    .await
    .unwrap();
    own.execute(
        "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
         VALUES ($1, 'alpha', $2, 'complete', 'test-model', 'medium')",
        &[&prior_turn, &prior_conv],
    )
    .await
    .unwrap();
    let body = "Marmot survey: eleven marmots.";
    let source_id: i64 = own
        .query_one(
            "INSERT INTO memory.sources (agent_id, turn_id, message_id, kind, origin, sha256, bytes, body)
             VALUES ('alpha', $1, $2, 'file', 'survey.txt', encode(sha256(convert_to($3, 'UTF8')), 'hex'), octet_length($3), $3)
             RETURNING source_id",
            &[&prior_turn, &seed_msg_id, &body],
        )
        .await
        .unwrap()
        .get(0);
    let span_id: i64 = app_store
        .scoped(&alpha_id, async |tx| {
            Ok(tx
                .query_one("SELECT memory.add_span($1, 0, 13)", &[&source_id])
                .await?
                .get(0))
        })
        .await
        .unwrap();

    let replies = rs! {
        rcalls! {
            "c_search" => search {"query": "marmot"};
            "c_open_line" => open {"ref": format!("line:{search_line}")};
            "c_open_span" => open {"ref": format!("span:{span_id}")};
            "c_skill" => skill_view {"name": "meeting-notes"};
        },
        says("Checked everything.")
    };
    let m = Magpie::start(replies);
    let core = core_at(&db, &m, &h);
    done(&say(&core, "Check marmot notes.").await);

    let turn_id: Uuid = own
        .query_one(
            "SELECT t.turn_id FROM talk.turns t JOIN talk.conversations c USING (conversation_id)
             WHERE c.kind = 'app' ORDER BY t.seq DESC LIMIT 1",
            &[],
        )
        .await
        .unwrap()
        .get(0);

    // Record an inner note on this talk turn, then restart core and verify persistence and API isolation.
    let sentinel = "inner-sentinel-never-in-api";
    app_store
        .scoped(&alpha_id, async |tx| {
            reads::record_inner(
                tx,
                turn_id,
                &[InnerNote {
                    id: "inner-1".to_owned(),
                    words: sentinel.to_owned(),
                    source_message: Some(seed_msg_id),
                }],
            )
            .await
        })
        .await
        .unwrap();

    // Update the standing rule to version 2; the earlier turn must keep version 1's words.
    app_store
        .scoped(&alpha_id, async |tx| {
            tx.execute(
                "SELECT memory.record_standing_rule($1, 'alpha:seed', 'conduct', 'all', '*', NULL, 'Use lists.')",
                &[&rule_id],
            )
            .await?;
            Ok(())
        })
        .await
        .unwrap();

    drop(core);
    let m2 = Magpie::start(Vec::new());
    let core2 = core_at(&db, &m2, &h);

    let rows = own
        .query(
            "SELECT via, line_id, span_id, skill, skill_version, rule_version, words, inner_id
             FROM memory.reads WHERE turn_id = $1 ORDER BY via, line_id NULLS LAST, span_id NULLS LAST",
            &[&turn_id],
        )
        .await
        .unwrap();
    assert!(
        rows.iter().any(|r| r.get::<_, &str>(0) == "briefing"
            && r.get::<_, Option<i64>>(1) == Some(briefing_line))
    );
    assert!(rows.iter().any(
        |r| r.get::<_, &str>(0) == "search" && r.get::<_, Option<i64>>(1) == Some(search_line)
    ));
    assert!(
        rows.iter()
            .any(|r| r.get::<_, &str>(0) == "open"
                && r.get::<_, Option<i64>>(1) == Some(search_line))
    );
    assert!(
        rows.iter()
            .any(|r| r.get::<_, &str>(0) == "open" && r.get::<_, Option<i64>>(2) == Some(span_id))
    );
    assert!(rows.iter().any(|r| {
        r.get::<_, &str>(0) == "skill"
            && r.get::<_, Option<&str>>(3) == Some("meeting-notes")
            && r.get::<_, Option<&str>>(4) == Some(expected_skill_version.as_str())
    }));
    assert!(rows.iter().any(|r| {
        r.get::<_, &str>(0) == "rule"
            && r.get::<_, Option<i32>>(5) == Some(1)
            && r.get::<_, Option<&str>>(6) == Some("Use tables.")
    }));
    assert!(rows.iter().any(|r| {
        r.get::<_, &str>(0) == "inner"
            && r.get::<_, Option<&str>>(7) == Some("inner-1")
            && r.get::<_, Option<&str>>(6) == Some(sentinel)
    }));

    // No read of the API returns a stored inner note, its receipt or memory.reads.
    let (felt, held) = ("quietly sentinelfelt", "a sentinelheld evening");
    app_store
        .scoped(&alpha_id, async |tx| {
            let note = NewInnerNote {
                person_id: "owner".to_owned(),
                source: InnerSource::Timer("api-scan".to_owned()),
                felt: felt.to_owned(),
                plain_unsaid: "I sentinelunsaid it".to_owned(),
                held: held.to_owned(),
                written_at: None,
            };
            inner::record(tx, &note).await.unwrap();
            Ok(())
        })
        .await
        .unwrap();
    let history_json = hist(&core2).await.to_string();
    lacks! { &history_json; sentinel, "inner-1", "memory.reads" };
    let mut read = 0;
    for contract in [
        include_str!("../../../contracts/openapi/goals.yaml"),
        include_str!("../../../contracts/openapi/permissions.yaml"),
        include_str!("../../../contracts/openapi/platform.yaml"),
        include_str!("../../../contracts/openapi/talk.yaml"),
        include_str!("../../../contracts/openapi/world.yaml"),
    ] {
        let contract: Value = serde_norway::from_str(contract).unwrap();
        for (path, item) in contract["paths"].as_object().unwrap() {
            let path = path.replace("{agent}", "alpha");
            // Reads of one other named record need that record's id, and none of them is keyed by a note.
            if item["get"]["responses"]["200"]["content"]["application/json"].is_null()
                || path.contains('{')
            {
                continue;
            }
            let response = go(client().get(format!("{}{path}", api(&core2)))).await;
            let body = response.text().await.unwrap();
            lacks! { &body; sentinel, "inner-1", "memory.reads", "sentinelfelt", "sentinelheld", "sentinelunsaid" };
            read += 1;
        }
    }
    assert!(read > 30, "the contracts list {read} reads");

    // Forgetting the source message removes line, span, rule, and inner rows resting on it, keeping skill rows.
    own.execute(
        "UPDATE talk.messages SET forgotten_at = now() WHERE message_id = $1",
        &[&seed_msg_id],
    )
    .await
    .unwrap();
    let remaining: Vec<String> = own
        .query(
            "SELECT via FROM memory.reads WHERE turn_id = $1 ORDER BY via",
            &[&turn_id],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert_eq!(remaining, vec!["skill"]);
}

#[tokio::test]
async fn retained_frozen_rules_and_startup_compaction_record_delivered_receipts() {
    let db = alpha_db("talk_reads_frozen_and_compact");
    let h = home("talk_reads_frozen_and_compact");
    let own = owner(&db).await;
    let seed_msg_id: i64 = own
        .query_one(
            "INSERT INTO talk.messages (uid, source, agent_id, session_id, role, speaker, grade, scope, content, content_sha256, ts)
             VALUES ('alpha:seed2', 'agent', 'alpha', 's', 'user', 'owner', 'owner', 'agent', 'Use tables.', 'x', now())
             RETURNING message_id",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    let rule_id = Uuid::new_v4();
    let app_store = store(&db).await;
    let alpha_id = AgentId::new("alpha");
    app_store
        .scoped(&alpha_id, async |tx| {
            tx.execute(
                "SELECT memory.record_standing_rule($1, 'alpha:seed2', 'conduct', 'all', '*', NULL, 'Use tables.')",
                &[&rule_id],
            )
            .await?;
            Ok(())
        })
        .await
        .unwrap();

    own.execute(
        "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth, person)
         VALUES ('person:owner', '*', 'person', 'owner', '', 'owner')",
        &[],
    )
    .await
    .unwrap();
    let line_1: i64 = own
        .query_one(
            "INSERT INTO memory.lines (agent_id, page_slug, at, grade, text)
             VALUES ('*', 'person:owner', '2026-11-20', 'agent', 'Rowan reviews on Mondays.')
             RETURNING line_id",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    own.execute(
        "INSERT INTO memory.line_sources (line_id, message_id, agent_id) VALUES ($1, $2, 'alpha')",
        &[&line_1, &seed_msg_id],
    )
    .await
    .unwrap();

    let m = Magpie::start(rs! {
        says("First reply."),
        says("Second reply."),
        says("Third reply.")
    });
    let core = core_at(&db, &m, &h);

    // Turn 1 freezes the prompt with rule v1 and line_1.
    done(&say(&core, "First turn.").await);

    // Update the standing rule to v2 and add line_2 while the conversation is still warm.
    // line_1 stays current until Turn 3 so Turn 2 exercises frozen-prompt retention under lina#95
    // (where ending a rendered card line must invalidate the cached briefing immediately).
    app_store
        .scoped(&alpha_id, async |tx| {
            tx.execute(
                "SELECT memory.record_standing_rule($1, 'alpha:seed2', 'conduct', 'all', '*', NULL, 'Use lists.')",
                &[&rule_id],
            )
            .await?;
            Ok(())
        })
        .await
        .unwrap();
    let line_2: i64 = own
        .query_one(
            "INSERT INTO memory.lines (agent_id, page_slug, at, grade, text)
             VALUES ('*', 'person:owner', '2026-11-22', 'agent', 'Rowan prefers tea.')
             RETURNING line_id",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    own.execute(
        "INSERT INTO memory.line_sources (line_id, message_id, agent_id) VALUES ($1, $2, 'alpha')",
        &[&line_2, &seed_msg_id],
    )
    .await
    .unwrap();

    // Turn 2 retains the frozen prompt, so it must still record rule v1 ("Use tables.") and line_1.
    done(&say(&core, "Second turn.").await);

    // End line_1 and mark the conversation stale so Turn 3 triggers startup compaction and re-renders the briefing.
    own.execute(
        "UPDATE memory.lines SET state = 'ended', ended_at = now(), end_reason = 'changed' WHERE line_id = $1",
        &[&line_1],
    )
    .await
    .unwrap();
    own.execute(
        "UPDATE talk.conversations SET stale = true WHERE kind = 'app'",
        &[],
    )
    .await
    .unwrap();
    done(&say(&core, "Third turn.").await);

    let turn_ids: Vec<Uuid> = own
        .query(
            "SELECT t.turn_id FROM talk.turns t JOIN talk.conversations c USING (conversation_id)
             WHERE c.kind = 'app' ORDER BY t.seq",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert_eq!(turn_ids.len(), 3);

    // Turn 2 (retained frozen prompt): rule v1 and line_1.
    let t2_rules: Vec<(i32, String)> = own
        .query(
            "SELECT rule_version, words FROM memory.reads WHERE turn_id = $1 AND via = 'rule'",
            &[&turn_ids[1]],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
    assert_eq!(t2_rules, vec![(1, "Use tables.".to_owned())]);
    let t2_briefing: Vec<i64> = own
        .query(
            "SELECT line_id FROM memory.reads WHERE turn_id = $1 AND via = 'briefing'",
            &[&turn_ids[1]],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert_eq!(t2_briefing, vec![line_1]);

    // Turn 3 (post-compaction briefing): rule v2 and line_2 only.
    let t3_rules: Vec<(i32, String)> = own
        .query(
            "SELECT rule_version, words FROM memory.reads WHERE turn_id = $1 AND via = 'rule'",
            &[&turn_ids[2]],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
    assert_eq!(t3_rules, vec![(2, "Use lists.".to_owned())]);
    let t3_briefing: Vec<i64> = own
        .query(
            "SELECT line_id FROM memory.reads WHERE turn_id = $1 AND via = 'briefing'",
            &[&turn_ids[2]],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert_eq!(t3_briefing, vec![line_2]);
}

#[tokio::test]
async fn mid_turn_compaction_records_new_briefing_and_rule_receipts_while_retaining_prior() {
    let db = alpha_db("talk_reads_mid_turn_compact");
    let h = home("talk_reads_mid_turn_compact");
    let window: i32 = 4_000;
    db_exec(
        &db,
        "UPDATE world.agents SET context_window = $1 WHERE agent_id = 'alpha'",
        &[&window],
    )
    .await;
    let own = owner(&db).await;
    let seed_msg_id: i64 = own
        .query_one(
            "INSERT INTO talk.messages (uid, source, agent_id, session_id, role, speaker, grade, scope, content, content_sha256, ts)
             VALUES ('alpha:seed3', 'agent', 'alpha', 's', 'user', 'owner', 'owner', 'agent', 'Use tables.', 'x', now())
             RETURNING message_id",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    let rule_id = Uuid::new_v4();
    let app_store = store(&db).await;
    let alpha_id = AgentId::new("alpha");
    app_store
        .scoped(&alpha_id, async |tx| {
            tx.execute(
                "SELECT memory.record_standing_rule($1, 'alpha:seed3', 'conduct', 'all', '*', NULL, 'Use tables.')",
                &[&rule_id],
            )
            .await?;
            Ok(())
        })
        .await
        .unwrap();

    own.execute(
        "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth, person)
         VALUES ('person:owner', '*', 'person', 'owner', '', 'owner')",
        &[],
    )
    .await
    .unwrap();
    let line_1: i64 = own
        .query_one(
            "INSERT INTO memory.lines (agent_id, page_slug, at, grade, text)
             VALUES ('*', 'person:owner', '2026-11-20', 'agent', 'Rowan reviews on Mondays.')
             RETURNING line_id",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    own.execute(
        "INSERT INTO memory.line_sources (line_id, message_id, agent_id) VALUES ($1, $2, 'alpha')",
        &[&line_1, &seed_msg_id],
    )
    .await
    .unwrap();

    let words: Vec<String> = (1..700_u64)
        .map(|n| format!("w{:06x}", n * 2_654_435_761 % 0xff_ffff))
        .collect();
    let oldest = format!("I will remember the plum dumpling. {}", words.join(" "));
    let (tx_compact, rx_compact) = tokio::sync::oneshot::channel::<()>();
    let (tx_updated, rx_updated) = std::sync::mpsc::channel::<()>();
    let mut tx_compact = Some(tx_compact);
    let mut step = 0usize;
    let m = Magpie::answering(move |_req| {
        step += 1;
        match step {
            1 => Reply::Stream(vec![oldest.clone()], Some(usage(500, 3))),
            2 => Reply::Stream(vec!["Second answer.".to_owned()], Some(usage(500, 3))),
            3 => Reply::Asked(
                vec![call("call_search", "search", json!({"query": "zzqxvk"}))],
                usage(3_500, 3),
            ),
            4 => {
                if let Some(tx) = tx_compact.take() {
                    let _ = tx.send(());
                    rx_updated.recv().unwrap();
                }
                says("The person asked the agent to remember a snack, and it agreed.")
            }
            _ => Reply::Stream(vec!["I looked.".to_owned()], Some(usage(500, 3))),
        }
    });
    let core = core_at(&db, &m, &h);

    done(&say(&core, "Please remember the plum dumpling.").await);
    done(&say(&core, "A second request.").await);

    // Update the standing rule to v2, end line_1, and add line_2 mid-turn while Turn 3 compacts
    // (after Turn 3 has already dispatched with rule v1 and line_1).
    let updater_dsn = db.owner_dsn();
    let updater = tokio::spawn(async move {
        rx_compact.await.unwrap();
        let (own_bg, conn) = tokio_postgres::connect(&updater_dsn, tokio_postgres::NoTls)
            .await
            .unwrap();
        tokio::spawn(conn);
        app_store
            .scoped(&alpha_id, async |tx| {
                tx.execute(
                    "SELECT memory.record_standing_rule($1, 'alpha:seed3', 'conduct', 'all', '*', NULL, 'Use lists.')",
                    &[&rule_id],
                )
                .await?;
                Ok(())
            })
            .await
            .unwrap();
        own_bg
            .execute(
                "UPDATE memory.lines SET state = 'ended', ended_at = now(), end_reason = 'changed' WHERE line_id = $1",
                &[&line_1],
            )
            .await
            .unwrap();
        let line_2: i64 = own_bg
            .query_one(
                "INSERT INTO memory.lines (agent_id, page_slug, at, grade, text)
                 VALUES ('*', 'person:owner', '2026-11-22', 'agent', 'Rowan prefers tea.')
                 RETURNING line_id",
                &[],
            )
            .await
            .unwrap()
            .get(0);
        own_bg
            .execute(
                "INSERT INTO memory.line_sources (line_id, message_id, agent_id) VALUES ($1, $2, 'alpha')",
                &[&line_2, &seed_msg_id],
            )
            .await
            .unwrap();
        tx_updated.send(()).unwrap();
        line_2
    });

    // Turn 3 starts with the frozen prompt (rule v1, line_1), then compacts mid-turn to rule v2 and line_2.
    done(&say(&core, "A third request.").await);
    let line_2 = updater.await.unwrap();

    let turn_ids: Vec<Uuid> = own
        .query(
            "SELECT t.turn_id FROM talk.turns t JOIN talk.conversations c USING (conversation_id)
             WHERE c.kind = 'app' ORDER BY t.seq",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert_eq!(turn_ids.len(), 3);

    let t3_rules: Vec<(i32, String)> = own
        .query(
            "SELECT rule_version, words FROM memory.reads
             WHERE turn_id = $1 AND via = 'rule' ORDER BY rule_version",
            &[&turn_ids[2]],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
    assert_eq!(
        t3_rules,
        vec![(1, "Use tables.".to_owned()), (2, "Use lists.".to_owned())]
    );

    let t3_briefing: Vec<i64> = own
        .query(
            "SELECT line_id FROM memory.reads
             WHERE turn_id = $1 AND via = 'briefing' ORDER BY line_id",
            &[&turn_ids[2]],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert_eq!(t3_briefing, vec![line_1, line_2]);
}

#[tokio::test]
async fn pre_0276_app_conversation_initializes_prompt_rules_on_warm_turn() {
    let db = alpha_db("talk_reads_pre_0276_app");
    let h = home("talk_reads_pre_0276_app");
    let own = owner(&db).await;
    let app_store = store(&db).await;
    let alpha_id = AgentId::new("alpha");
    let m = Magpie::start(rs! {
        says("First."),
        says("Second."),
        says("Third."),
        says("Fourth."),
        says("Fifth.")
    });
    let core = core_at(&db, &m, &h);

    // Turn 1 freezes the prompt with genuinely zero standing rules.
    done(&say(&core, "First turn with no rules.").await);

    own.execute(
        "INSERT INTO talk.messages (uid, source, agent_id, session_id, role, speaker, grade, scope, content, content_sha256, ts)
         VALUES ('alpha:seed4', 'agent', 'alpha', 's', 'user', 'owner', 'owner', 'agent', 'Use tables.', 'x', now())",
        &[],
    )
    .await
    .unwrap();
    let rule_id = Uuid::new_v4();
    app_store
        .scoped(&alpha_id, async |tx| {
            tx.execute(
                "SELECT memory.record_standing_rule($1, 'alpha:seed4', 'conduct', 'all', '*', NULL, 'Use tables.')",
                &[&rule_id],
            )
            .await?;
            Ok(())
        })
        .await
        .unwrap();

    // Turn 2 is warm and its frozen prompt has no rules section, so prompt_rules must stay empty.
    done(&say(&core, "Second turn without rules in prompt.").await);
    let prompt_rules_after_t2: Value = own
        .query_one(
            "SELECT prompt_rules FROM talk.conversations WHERE kind = 'app'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(prompt_rules_after_t2, json!([]));

    // Turn 3 compacts and renders the standing rule into system_prompt.
    own.execute(
        "UPDATE talk.conversations SET stale = true WHERE kind = 'app'",
        &[],
    )
    .await
    .unwrap();
    done(&say(&core, "Third turn renders rule.").await);

    // Simulate a pre-0276 conversation row whose system_prompt has standing rules while prompt_rules defaults to [].
    own.execute(
        "UPDATE talk.conversations SET prompt_rules = '[]'::jsonb WHERE kind = 'app'",
        &[],
    )
    .await
    .unwrap();

    // Turn 4 is warm; it must initialize prompt_rules from system_prompt and record the rule receipt.
    done(&say(&core, "Fourth turn initializes legacy prompt_rules.").await);

    // End the rule on the same calendar day with the same statement (creating ended v2 and marking v1 replaced),
    // then simulate a legacy warm row whose prompt still holds v1. Recovery must select v1, never ended v2.
    app_store
        .scoped(&alpha_id, async |tx| {
            tx.execute(
                "SELECT memory.record_standing_rule($1, 'alpha:seed4', 'conduct', 'all', '*', NULL, 'Use tables.', 'ended')",
                &[&rule_id],
            )
            .await?;
            Ok(())
        })
        .await
        .unwrap();
    own.execute(
        "UPDATE talk.conversations SET prompt_rules = '[]'::jsonb WHERE kind = 'app'",
        &[],
    )
    .await
    .unwrap();
    done(&say(&core, "Fifth turn recovers v1 after same-day end.").await);

    let turn_ids: Vec<Uuid> = own
        .query(
            "SELECT t.turn_id FROM talk.turns t JOIN talk.conversations c USING (conversation_id)
             WHERE c.kind = 'app' ORDER BY t.seq",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert_eq!(turn_ids.len(), 5);

    let t2_rule_count: i64 = own
        .query_one(
            "SELECT count(*) FROM memory.reads WHERE turn_id = $1 AND via = 'rule'",
            &[&turn_ids[1]],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(t2_rule_count, 0);

    let t4_rules: Vec<(Uuid, i32, String)> = own
        .query(
            "SELECT rule_id, rule_version, words FROM memory.reads
             WHERE turn_id = $1 AND via = 'rule'",
            &[&turn_ids[3]],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect();
    assert_eq!(t4_rules, vec![(rule_id, 1, "Use tables.".to_owned())]);

    let t5_rules: Vec<(Uuid, i32, String)> = own
        .query(
            "SELECT rule_id, rule_version, words FROM memory.reads
             WHERE turn_id = $1 AND via = 'rule'",
            &[&turn_ids[4]],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect();
    assert_eq!(t5_rules, vec![(rule_id, 1, "Use tables.".to_owned())]);

    let persisted_rules: Value = own
        .query_one(
            "SELECT prompt_rules FROM talk.conversations WHERE kind = 'app'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(
        persisted_rules,
        json!([{"rule_id": rule_id, "version": 1, "words": "Use tables."}])
    );
}

#[tokio::test]
async fn pre_0276_ambiguous_same_day_revision_is_not_misattributed() {
    let db = alpha_db("talk_reads_pre_0276_ambiguous");
    let h = home("talk_reads_pre_0276_ambiguous");
    let own = owner(&db).await;
    let app_store = store(&db).await;
    let alpha_id = AgentId::new("alpha");

    own.execute(
        "INSERT INTO talk.messages (uid, source, agent_id, session_id, role, speaker, grade, scope, content, content_sha256, ts)
         VALUES ('alpha:seed5', 'agent', 'alpha', 's', 'user', 'owner', 'owner', 'agent', 'Use tables.', 'x', now())",
        &[],
    )
    .await
    .unwrap();
    let rule_id = Uuid::new_v4();
    app_store
        .scoped(&alpha_id, async |tx| {
            tx.execute(
                "SELECT memory.record_standing_rule($1, 'alpha:seed5', 'conduct', 'all', '*', NULL, 'Use tables.')",
                &[&rule_id],
            )
            .await?;
            Ok(())
        })
        .await
        .unwrap();

    let m = Magpie::start(rs! { says("First."), says("Second.") });
    let core = core_at(&db, &m, &h);

    // Turn 1 freezes the prompt with rule v1.
    done(&say(&core, "First turn.").await);

    // Record an active v2 on the same calendar day with whitespace-only differences so v1 and v2 render identically.
    app_store
        .scoped(&alpha_id, async |tx| {
            tx.execute(
                "SELECT memory.record_standing_rule($1, 'alpha:seed5', 'conduct', 'all', '*', NULL, 'Use  tables.')",
                &[&rule_id],
            )
            .await?;
            Ok(())
        })
        .await
        .unwrap();

    // Simulate a pre-0276 warm row whose frozen prompt holds v1 while prompt_rules defaults to [].
    own.execute(
        "UPDATE talk.conversations SET prompt_rules = '[]'::jsonb WHERE kind = 'app'",
        &[],
    )
    .await
    .unwrap();

    // Turn 2 must not misattribute the frozen prompt to undelivered v2.
    done(&say(&core, "Second turn.").await);

    let turn_ids: Vec<Uuid> = own
        .query(
            "SELECT t.turn_id FROM talk.turns t JOIN talk.conversations c USING (conversation_id)
             WHERE c.kind = 'app' ORDER BY t.seq",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert_eq!(turn_ids.len(), 2);

    let t2_rule_count: i64 = own
        .query_one(
            "SELECT count(*) FROM memory.reads WHERE turn_id = $1 AND via = 'rule'",
            &[&turn_ids[1]],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(t2_rule_count, 0);

    let persisted_rules: Value = own
        .query_one(
            "SELECT prompt_rules FROM talk.conversations WHERE kind = 'app'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(persisted_rules, json!([]));
}

#[tokio::test]
async fn compacting_turn_goal_wake_fixture_and_open_sum_record_summary_receipts_until_forgotten() {
    let db = alpha_db("talk_reads_summaries");
    let h = home("talk_reads_summaries");
    let window: i32 = 4_000;
    db_exec(
        &db,
        "UPDATE world.agents SET context_window = $1 WHERE agent_id = 'alpha'",
        &[&window],
    )
    .await;
    db_exec(
        &db,
        "INSERT INTO world.agents (agent_id, model) VALUES ('beta', 'test-model')",
        &[],
    )
    .await;
    let own = owner(&db).await;
    let app_store = store(&db).await;
    let alpha_id = AgentId::new("alpha");

    let words: Vec<String> = (1..700_u64)
        .map(|n| format!("s{:06x}", n * 2_654_435_761 % 0xff_ffff))
        .collect();
    let oldest = format!("I noted the apricot jam. {}", words.join(" "));
    let mut step = 0usize;
    let m = Magpie::answering(move |_req| {
        step += 1;
        match step {
            1 => Reply::Stream(vec![oldest.clone()], Some(usage(500, 3))),
            2 => Reply::Stream(vec!["Second answer.".to_owned()], Some(usage(3_500, 3))),
            3 => says("The person mentioned apricot jam and the agent noted it."),
            _ => Reply::Stream(vec!["After compaction.".to_owned()], Some(usage(500, 3))),
        }
    });
    let core = core_at(&db, &m, &h);
    done(&say(&core, "Remember the apricot jam.").await);
    done(&say(&core, "Second turn.").await);
    // Turn 3 starts at prompt_tokens >= 3/4 * window, triggers compaction, and places the leaf summary.
    done(&say(&core, "Third turn.").await);
    drop(core);

    let (summary_id, turn1_msg_id, compact_turn): (i64, i64, Uuid) = {
        let sid: i64 = own
            .query_one("SELECT summary_id FROM memory.summaries", &[])
            .await
            .unwrap()
            .get(0);
        let turns: Vec<Uuid> = own
            .query(
                "SELECT t.turn_id FROM talk.turns t JOIN talk.conversations c USING (conversation_id)
                 WHERE c.kind = 'app' ORDER BY t.seq",
                &[],
            )
            .await
            .unwrap()
            .iter()
            .map(|r| r.get(0))
            .collect();
        assert_eq!(turns.len(), 3);
        let mid: i64 = own
            .query_one(
                "SELECT message_id FROM talk.messages WHERE turn_id = $1 AND role = 'user' LIMIT 1",
                &[&turns[0]],
            )
            .await
            .unwrap()
            .get(0);
        (sid, mid, turns[2])
    };

    // Compacting turn recorded exactly one summary receipt.
    let compact_receipts: Vec<i64> = own
        .query(
            "SELECT summary_id FROM memory.reads WHERE turn_id = $1 AND via = 'summary'",
            &[&compact_turn],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert_eq!(compact_receipts, vec![summary_id]);

    // Keep an unrelated skill receipt on the compacting turn to ensure forget leaves it intact.
    app_store
        .scoped(&alpha_id, async |tx| {
            reads::record_skill(tx, reads::Target::Turn(compact_turn), "notes", "v1").await
        })
        .await
        .unwrap();

    // Seed a second agent's summary so record_summaries proves cross-agent rows are skipped.
    let beta_conv = Uuid::new_v4();
    let beta_turn = Uuid::new_v4();
    own.execute(
        "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
         VALUES ($1, 'beta', 'app', 'Beta')",
        &[&beta_conv],
    )
    .await
    .unwrap();
    let beta_seq: i64 = own
        .query_one(
            "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
             VALUES ($1, 'beta', $2, 'complete', 'test-model', 'medium') RETURNING seq",
            &[&beta_turn, &beta_conv],
        )
        .await
        .unwrap()
        .get(0);
    own.execute(
        "INSERT INTO talk.messages (uid, source, agent_id, session_id, role, speaker, grade, scope, content, content_sha256, ts, turn_id)
         VALUES ('beta:m1', 'agent', 'beta', 's', 'user', 'owner', 'owner', 'agent', 'Beta secret.', 'bx', now(), $1)",
        &[&beta_turn],
    )
    .await
    .unwrap();
    let beta_summary: i64 = own
        .query_one(
            "INSERT INTO memory.summaries (agent_id, conversation_id, depth, from_turn, to_turn, text)
             VALUES ('beta', $1, 0, $2, $2, 'Beta summary.') RETURNING summary_id",
            &[&beta_conv, &beta_seq],
        )
        .await
        .unwrap()
        .get(0);

    // Goal-wake fixture (until #1931 adds summaries to the goal digest).
    let goal_conv = Uuid::new_v4();
    let goal_turn = Uuid::new_v4();
    own.execute(
        "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
         VALUES ($1, 'alpha', 'goal', 'Goal')",
        &[&goal_conv],
    )
    .await
    .unwrap();
    own.execute(
        "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
         VALUES ($1, 'alpha', $2, 'complete', 'test-model', 'medium')",
        &[&goal_turn, &goal_conv],
    )
    .await
    .unwrap();
    app_store
        .scoped(&alpha_id, async |tx| {
            reads::record_summaries(
                tx,
                reads::Target::Turn(goal_turn),
                &[summary_id, summary_id, beta_summary],
            )
            .await
        })
        .await
        .unwrap();
    let goal_receipts: Vec<i64> = own
        .query(
            "SELECT summary_id FROM memory.reads WHERE turn_id = $1 AND via = 'summary'",
            &[&goal_turn],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert_eq!(goal_receipts, vec![summary_id]);

    // Opening sum:<id> twice leaves one summary receipt; opening another agent's sum leaves none.
    let m2 = Magpie::start(rs! {
        rcalls! {
            "c_open_1" => open {"ref": format!("sum:{summary_id}")};
            "c_open_2" => open {"ref": format!("sum:{summary_id}")};
            "c_open_other" => open {"ref": format!("sum:{beta_summary}")};
        },
        says("Opened the summary.")
    });
    let core2 = core_at(&db, &m2, &h);
    done(&say(&core2, "Open that summary.").await);
    let open_turn: Uuid = own
        .query_one(
            "SELECT t.turn_id FROM talk.turns t JOIN talk.conversations c USING (conversation_id)
             WHERE c.kind = 'app' AND c.agent_id = 'alpha' ORDER BY t.seq DESC LIMIT 1",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    let open_receipts: Vec<i64> = own
        .query(
            "SELECT summary_id FROM memory.reads WHERE turn_id = $1 AND via = 'summary'",
            &[&open_turn],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert_eq!(open_receipts, vec![summary_id]);

    // Forgetting turn 1's message withdraws the summary and removes all three turns' summary receipts.
    own.execute(
        "UPDATE talk.messages SET forgotten_at = now() WHERE message_id = $1",
        &[&turn1_msg_id],
    )
    .await
    .unwrap();
    let remaining_summaries: i64 = own
        .query_one(
            "SELECT count(*) FROM memory.reads WHERE summary_id = $1",
            &[&summary_id],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(remaining_summaries, 0);
    let remaining_compact: Vec<String> = own
        .query(
            "SELECT via FROM memory.reads WHERE turn_id = $1 ORDER BY via",
            &[&compact_turn],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert_eq!(remaining_compact, vec!["skill"]);
}

#[tokio::test]
async fn stored_inner_notes_never_leak_to_api_settings_notebook_search_or_live_turn_prompts() {
    let db = alpha_db("inner_notes_api_privacy");
    let h = home("inner_notes_api_privacy");
    let own = owner(&db).await;
    let app_store = store(&db).await;
    let alpha_id = AgentId::new("alpha");
    let sentinel_felt = "inner-felt-quartz-sentinel";
    let sentinel_unsaid = "inner-unsaid-basalt-sentinel";
    let sentinel_held = "inner-held-slate-sentinel";

    let conv_id = Uuid::new_v4();
    let turn_id = Uuid::new_v4();
    own.execute(
        "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
         VALUES ($1, 'alpha', 'app', 'Prompt')",
        &[&conv_id],
    )
    .await
    .unwrap();
    own.execute(
        "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
         VALUES ($1, 'alpha', $2, 'complete', 'test-model', 'medium')",
        &[&turn_id, &conv_id],
    )
    .await
    .unwrap();
    let row = own
        .query_one(
            "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id,
                 role, speaker, grade, scope, content, content_sha256, ts, native)
             VALUES ('alpha:priv-1', 'agent', 'alpha', $1, $1, $2, 'user', 'owner', 'owner', 'agent',
                 'Check the status.', 'p1', now(), '{}'::jsonb)
             RETURNING message_id, message_id::text || ':' || xmin::text",
            &[&conv_id.to_string(), &turn_id],
        )
        .await
        .unwrap();
    let (msg_id, msg_rev): (i64, String) = (row.get(0), row.get(1));

    let note_id = app_store
        .scoped(&alpha_id, async |tx| {
            lina_core::memory::inner::record(
                tx,
                &lina_core::memory::inner::NewInnerNote {
                    person_id: lina_core::memory::inner::OWNER_PERSON_ID.to_owned(),
                    source: lina_core::memory::inner::InnerSource::Message {
                        message_id: msg_id,
                        revision: msg_rev,
                    },
                    felt: sentinel_felt.to_owned(),
                    plain_unsaid: sentinel_unsaid.to_owned(),
                    held: sentinel_held.to_owned(),
                    written_at: None,
                },
            )
            .await
            .map_err(|e| match e {
                lina_core::memory::inner::InnerError::Store(err) => err,
                other => panic!("unexpected validation error: {other}"),
            })
        })
        .await
        .unwrap();

    let owner_dir = h.join("owner-gate");
    std::fs::create_dir_all(&owner_dir).unwrap();
    let owner_args = crate::server::owner_args(&owner_dir);
    let owner_refs: Vec<&str> = owner_args.iter().map(String::as_str).collect();
    let m = Magpie::start(rs! { says("All quiet.") });
    let core = crate::server::Core::launch(&db, &m, &[("LINA_HOME", h.to_str().unwrap())], &owner_refs);
    done(&say(&core, "Hello there.").await);

    // Production serve.rs leaves world_state and presend Disabled: zero inner text reaches the model.
    let reqs: Vec<Value> = m.requests().into_iter().map(|r| r.body).collect();
    assert!(!reqs.is_empty());
    let req_dump = serde_json::to_string(&reqs).unwrap();
    let note_str = note_id.to_string();
    lacks! { &req_dump; sentinel_felt, sentinel_unsaid, sentinel_held, note_str.as_str(), "inner_notes" };

    // Owner-device agent settings view returns 200 and stays free of inner notes.
    let owner_resp = client()
        .get(format!("{}/agents/alpha", api(&core)))
        .header("x-lina-token", crate::server::TOKEN)
        .header("x-forwarded-for", crate::server::OWNER_ADDRESS)
        .send()
        .await
        .unwrap();
    assert_eq!(owner_resp.status(), 200, "/agents/alpha");
    let owner_body = owner_resp.text().await.unwrap();
    lacks! { &owner_body; sentinel_felt, sentinel_unsaid, sentinel_held, note_str.as_str(), "inner_notes" };

    // Every read/settings/diary/search/notice/export surface stays free of inner notes and the gap.
    for path in [
        "/agents",
        "/agents/alpha/talk",
        "/agents/alpha/talk/sources",
        "/agents/alpha/talk/references",
        "/agents/alpha/notebook",
        "/settings",
        "/goals/items",
        "/reports",
        "/notices",
        "/outgoing/released",
        "/usage/agents",
        "/usage/world",
    ] {
        let body = get_json(&core, path).await.to_string();
        lacks! { &body; sentinel_felt, sentinel_unsaid, sentinel_held, note_str.as_str(), "inner_notes" };
    }
    for (path, query) in [
        ("/goals/search", "sentinel"),
        ("/talk/search", "sentinel"),
        ("/goals/search", sentinel_felt),
        ("/talk/search", sentinel_unsaid),
    ] {
        let (status, body) = post_json(&core, path, &json!({ "query": query })).await;
        assert_eq!(status, 200, "{path} returned {status}: {body}");
        let body_str = body.to_string();
        lacks! { &body_str; sentinel_felt, sentinel_unsaid, sentinel_held, note_str.as_str(), "inner_notes" };
    }
}
