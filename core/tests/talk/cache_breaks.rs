//! Prompt-cache breaks of a conversation on the real engine (lina#20): what each turn's row keeps of the gateway's
//! report, the cause the day's read names for each rewrite, and what an agent reads of them in a turn.

use std::collections::VecDeque;

use super::*;

const NEVER: &str = "2100-01-01T00:00:00Z";
const PAST: &str = "2000-01-01T00:00:00Z";
/// Micro US dollars per million tokens: a rewrite of 8192 tokens then costs 30720 micro US dollars.
const PRICE: u64 = 3_750_000;

/// A usage that reports 8192 reusable tokens, `read` and `write` cache counts, and how much of the writes is new
/// material.
fn usage(read: u64, write: u64, suffix: Option<u64>, provider: &str, expires_at: &str) -> Value {
    let mut cache = json!({"provider": provider, "eligible_prefix_tokens": 8192,
        "write_micro_usd_per_mtok": PRICE, "expires_at": expires_at});
    if let Some(suffix) = suffix {
        cache["new_suffix_write_tokens"] = json!(suffix);
    }
    let prompt = read + write;
    json!({"prompt_tokens": prompt, "completion_tokens": 3, "total_tokens": prompt + 3,
        "prompt_tokens_details": {"cached_tokens": read, "cache_write_tokens": write},
        "prompt_cache": cache})
}

fn reply(read: u64, write: u64, suffix: Option<u64>, provider: &str, expires_at: &str) -> Reply {
    Reply::Stream(
        vec!["Noted.".into()],
        Some(usage(read, write, suffix, provider, expires_at)),
    )
}

/// Makes alpha the person's agent and sets its zone so that now is about noon of the person's local day, which every
/// turn of a test then falls on; returns that day.
async fn at_noon(db: &Database) -> String {
    db.lina_core(&["person", "set", "--lina-agent", "alpha"]);
    q1(
        db,
        "UPDATE world.agents SET timezone = 'Etc/GMT' || to_char(
             extract(hour FROM now() AT TIME ZONE 'UTC')::int - 12, 'FMSG990')
         WHERE agent_id = 'alpha'
         RETURNING to_char(now() AT TIME ZONE timezone, 'YYYY-MM-DD')",
        &[],
    )
    .await
}

/// A core in `home` whose owner device may switch the model.
fn owned_core_at(db: &Database, m: &Magpie, home: &Path) -> Core {
    let args = crate::server::owner_args(home);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    Core::launch(db, m, &[("LINA_HOME", home.to_str().unwrap())], &args)
}

/// The reply of a turn that rewrote the whole reusable prefix.
fn rewritten(provider: &str, expires_at: &str) -> Reply {
    reply(0, 8192, Some(0), provider, expires_at)
}

#[tokio::test]
async fn each_rewrite_of_a_conversations_cached_prefix_is_found_with_its_cause() {
    let db = alpha_db("talk_cache_breaks");
    let day = at_noon(&db).await;
    let mut replies = VecDeque::from([
        reply(0, 8192, Some(0), "provider-one", NEVER),
        reply(8192, 16384, Some(16384), "provider-one", NEVER),
        rewritten("provider-one", NEVER),
        rewritten("provider-two", PAST),
        rewritten("provider-two", NEVER),
        rewritten("provider-two", NEVER),
        rewritten("provider-two", NEVER),
        reply(0, 8192, None, "provider-two", NEVER),
    ]);
    // A turn's request offers tools; a summary a compaction asks for offers none and takes no turn's reply.
    let m = Magpie::answering(move |req| {
        if req.body["tools"].is_array() {
            replies.pop_front().expect("one request for each turn")
        } else {
            says("The person sent short notes and the agent noted them.")
        }
    });
    m.models(["test-model", "model-b"]);
    let h = home("talk_cache_breaks");
    let path = format!("/usage/cache-breaks?date={day}");

    let core = owned_core_at(&db, &m, &h);
    say_ok(&core, "First note.").await;
    say_ok(&core, "A long new note.").await;
    let filled = get_json(&core, &path).await;
    assert_eq!(filled["breaks"], json!([]), "{filled}");
    assert_eq!(filled["knownMicroUsd"], 0, "{filled}");
    assert_eq!(filled["insufficientCalls"], 0, "{filled}");

    let switched = switch_model(&core, "model-b", "medium").await;
    assert_eq!(switched.status(), 200);
    say_ok(&core, "After the model changed.").await;
    say_ok(&core, "After the provider changed.").await;
    say_ok(&core, "After the cache expired.").await;
    drop(core);
    let core = owned_core_at(&db, &m, &h);
    say_ok(&core, "After the restart.").await;
    db_batch(
        &db,
        "UPDATE talk.conversations SET stale = true WHERE kind = 'app'",
    )
    .await;
    say_ok(&core, "After the compaction.").await;
    say_ok(&core, "Without an attribution.").await;

    let rows = db_rows(
        &db,
        "SELECT call_id, turn_id::text, conversation_id::text, model, usage, cache_evidence
         FROM public.model_calls WHERE purpose = 'turn' ORDER BY started_at, call_id",
    )
    .await;
    assert_eq!(rows.len(), 8);
    let conversation: String = db_one(
        &db,
        "SELECT conversation_id::text FROM talk.conversations WHERE kind = 'app'",
    )
    .await;
    let evidence: Vec<Value> = rows.iter().map(|r| r.get("cache_evidence")).collect();
    for row in &rows {
        assert_eq!(
            row.get::<_, Option<String>>("conversation_id"),
            Some(conversation.clone())
        );
    }

    let usage: Value = rows[1].get("usage");
    assert_eq!(
        usage["prompt_tokens_details"],
        json!({"cached_tokens": 8192, "cache_write_tokens": 16384})
    );
    let mut second = evidence[1].clone();
    let instance = second.as_object_mut().unwrap().remove("instance").unwrap();
    assert!(instance.is_string(), "{instance}");
    assert_eq!(
        second,
        json!({"provider": "provider-one", "eligible_prefix_tokens": 8192, "new_suffix_write_tokens": 16384,
            "write_micro_usd_per_mtok": PRICE, "expires_at": "2100-01-01T00:00:00.000Z"})
    );
    assert_eq!(evidence[3]["expires_at"], "2000-01-01T00:00:00.000Z");
    assert!(
        evidence[7].get("new_suffix_write_tokens").is_none(),
        "{}",
        evidence[7]
    );
    let instances: Vec<&Value> = evidence.iter().map(|e| &e["instance"]).collect();
    assert!(
        instances[..5].iter().all(|i| *i == &instance),
        "{instances:?}"
    );
    assert!(
        instances[5..]
            .iter()
            .all(|i| i.is_string() && *i == instances[5]),
        "{instances:?}"
    );
    assert_ne!(instances[5], &instance);

    let report = get_json(&core, &path).await;
    let breaks: Vec<Value> = arr(&report["breaks"])
        .iter()
        .map(|b| {
            json!({"agent": b["agent"], "conversation": b["conversation"], "turn": b["turn"], "calls": b["calls"],
                "cause": b["cause"], "rewriteTokens": b["rewriteTokens"], "rewriteMicroUsd": b["rewriteMicroUsd"]})
        })
        .collect();
    let expected: Vec<Value> = [
        "model_switch",
        "provider_switch",
        "expiry_after_gap",
        "restart",
        "compaction",
    ]
    .iter()
    .zip(&rows[2..7])
    .map(|(cause, row)| {
        json!({"agent": "alpha", "conversation": conversation, "turn": row.get::<_, String>("turn_id"),
            "calls": [row.get::<_, i64>("call_id")], "cause": cause, "rewriteTokens": 8192,
            "rewriteMicroUsd": 30_720})
    })
    .collect();
    assert_eq!(breaks, expected, "{report}");
    assert_eq!(report["knownMicroUsd"], 153_600, "{report}");
    assert_eq!(report["unpricedBreaks"], 0, "{report}");
    assert_eq!(report["insufficientCalls"], 1, "{report}");
}

/// A turn that compacts and then fails leaves no successful request to carry the compaction, and a restart may follow;
/// the next turn starts on the placed prefix without compacting again, and its rewrite still names the compaction.
#[tokio::test]
async fn a_compaction_of_a_failed_turn_still_explains_the_next_turns_rewrite() {
    let db = alpha_db("talk_cache_failed_compaction");
    let day = at_noon(&db).await;
    let refused = || Reply::Status(400, "the request is refused".into());
    let mut replies = VecDeque::from([
        reply(0, 8192, Some(0), "provider-one", NEVER),
        refused(),
        rewritten("provider-one", NEVER),
        refused(),
        rewritten("provider-one", NEVER),
    ]);
    let m = Magpie::answering(move |req| {
        if req.body["tools"].is_array() {
            replies.pop_front().expect("one request for each turn")
        } else {
            says("The person sent short notes and the agent noted them.")
        }
    });
    let h = home("talk_cache_failed_compaction");
    let stale = "UPDATE talk.conversations SET stale = true WHERE kind = 'app'";

    let core = owned_core_at(&db, &m, &h);
    say_ok(&core, "First note.").await;
    db_batch(&db, stale).await;
    say(&core, "A note whose turn fails.").await;
    say_ok(&core, "After the failed turn.").await;
    db_batch(&db, stale).await;
    say(&core, "Another note whose turn fails.").await;
    drop(core);
    let core = owned_core_at(&db, &m, &h);
    say_ok(&core, "After the failed turn and a restart.").await;

    let states: Vec<String> = db_rows(&db, "SELECT state FROM talk.turns ORDER BY seq")
        .await
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert_eq!(
        states,
        ["complete", "failed", "complete", "failed", "complete"]
    );
    let rewrites: Vec<i64> = db_rows(
        &db,
        "SELECT call_id FROM public.model_calls WHERE purpose = 'turn' AND NOT failed ORDER BY started_at, call_id",
    )
    .await
    .iter()
    .skip(1)
    .map(|r| r.get(0))
    .collect();
    let report = get_json(&core, &format!("/usage/cache-breaks?date={day}")).await;
    let found: Vec<Value> = arr(&report["breaks"])
        .iter()
        .map(|b| json!([b["calls"], b["cause"], b["detail"]]))
        .collect();
    assert_eq!(
        found,
        rewrites
            .iter()
            .map(|id| json!([[id], "compaction", null]))
            .collect::<Vec<_>>(),
        "{report}"
    );
}

/// Another agent's conversation, which fills its cache and then rewrites it, written as the owner ten and twenty minutes
/// ago.
const BETA_BREAK: &str = r#"INSERT INTO public.model_calls (agent_id, purpose, turn_id, model, usage, started_at,
        duration_ms, failed, conversation_id, cache_evidence)
    SELECT 'beta', 'turn', gen_random_uuid(), 'test-model',
        '{"prompt_tokens": 8192, "completion_tokens": 3, "total_tokens": 8195,
          "prompt_tokens_details": {"cached_tokens": 0, "cache_write_tokens": 8192}}',
        now() - make_interval(mins => m), 10, false, '6f1c3c2e-2d0b-4d43-9a49-7d8f3f1e2a10',
        '{"provider": "provider-one", "eligible_prefix_tokens": 8192, "new_suffix_write_tokens": 0,
          "write_micro_usd_per_mtok": 3750000, "instance": "5b0d8a52-7c2e-4a6e-9d55-0f4f2b5a9c01"}'
    FROM unnest(ARRAY[20, 10]) AS m"#;

/// The person asks in conversation whether the cache broke today. The agent finds the tool and calls it, and its next
/// request carries the day's breaks of the agent's own conversations as the record holds them: never another agent's,
/// which the owner's usage page does show.
#[tokio::test]
async fn an_agent_reads_the_days_breaks_of_its_own_conversations_in_a_turn() {
    let db = alpha_db("talk_cache_breaks_tool");
    let day = at_noon(&db).await;
    db.lina_core(&["agent", "set", "beta", "--model", "test-model"]);
    db_batch(&db, BETA_BREAK).await;
    // The asking turn's own requests read the whole cached prefix, so they are neither breaks nor undecided.
    let asked = |calls: &[(&str, &str, Value)]| {
        Reply::Asked(
            calls
                .iter()
                .map(|(id, name, args)| ((*id).into(), (*name).into(), args.clone()))
                .collect(),
            usage(8192, 0, Some(0), "provider-one", NEVER),
        )
    };
    let mut replies = VecDeque::from([
        reply(0, 8192, Some(0), "provider-one", NEVER),
        rewritten("provider-one", NEVER),
        reply(0, 8192, None, "provider-one", NEVER),
        asked(&[("call_find", "tool_search", json!({"query": "cache_breaks"}))]),
        asked(&[
            ("call_today", "cache_breaks", json!({})),
            ("call_bad", "cache_breaks", json!({"date": "15/12/2026"})),
        ]),
        Reply::Stream(
            vec!["One conversation rewrote its cache today.".into()],
            Some(usage(8192, 0, Some(0), "provider-one", NEVER)),
        ),
    ]);
    let m = Magpie::answering(move |req| {
        if req.body["tools"].is_array() {
            replies.pop_front().expect("one request for each step")
        } else {
            says("The person sent short notes and the agent noted them.")
        }
    });
    m.models(["test-model", "model-b"]);
    let h = home("talk_cache_breaks_tool");

    let core = owned_core_at(&db, &m, &h);
    say_ok(&core, "First note.").await;
    let switched = switch_model(&core, "model-b", "medium").await;
    assert_eq!(switched.status(), 200);
    say_ok(&core, "After the model changed.").await;
    say_ok(&core, "Without an attribution.").await;
    say_ok(&core, "Were there cache breaks today?").await;

    let sent = m.requests();
    assert!(tool_desc(&sent[0].body, "tool_search").contains("cache_breaks"));
    let found: Value = serde_json::from_str(&str_in(&sent, "call_find")).unwrap();
    assert_eq!(found["name"], "cache_breaks", "{found}");

    let (conversation, zone): (String, String) = (
        db_one(
            &db,
            "SELECT conversation_id::text FROM talk.conversations WHERE kind = 'app'",
        )
        .await,
        db_one(
            &db,
            "SELECT timezone FROM world.agents WHERE agent_id = 'alpha'",
        )
        .await,
    );
    let broke = db_row(
        &db,
        "SELECT (extract(epoch FROM c.started_at) * 1000)::bigint,
             extract(epoch FROM (c.started_at AT TIME ZONE a.timezone) - (c.started_at AT TIME ZONE 'UTC'))::int
         FROM public.model_calls AS c JOIN world.agents AS a USING (agent_id)
         WHERE c.agent_id = 'alpha' AND c.purpose = 'turn' ORDER BY c.started_at, c.call_id OFFSET 1 LIMIT 1",
    )
    .await;
    let (at, offset): (i64, i32) = (broke.get(0), broke.get(1));

    let mut today = res_in(&sent, "call_today");
    let said = today["breaks"][0]["at"].take();
    let said =
        chrono::DateTime::parse_from_rfc3339(said.as_str().unwrap_or_else(|| panic!("{today}")))
            .unwrap();
    // The person's own clock: the instant of the rewrite, told at the offset of their zone.
    assert_eq!(
        (said.timestamp_millis(), said.offset().local_minus_utc()),
        (at, offset)
    );
    let note = today
        .as_object_mut()
        .unwrap()
        .remove("note")
        .unwrap_or_else(|| panic!("an undecided call is noted"));
    assert!(note.is_string(), "{note}");
    assert_eq!(
        today,
        json!({"date": day, "zone": zone, "breaks": [{"conversation": conversation, "session": "conversation",
            "at": null, "cause": "model_switch", "rewrite_tokens": 8192, "rewrite_usd": 0.03072}],
            "known_rewrite_usd": 0.03072, "unpriced_breaks": 0, "insufficient_calls": 1})
    );
    let bad = res_in(&sent, "call_bad");
    assert!(
        bad["error"]
            .as_str()
            .is_some_and(|e| e.contains("YYYY-MM-DD")),
        "{bad}"
    );

    let owner = get_json(&core, &format!("/usage/cache-breaks?date={day}")).await;
    let everyone: Vec<Value> = arr(&owner["breaks"])
        .iter()
        .map(|b| json!([b["agent"], b["cause"]]))
        .collect();
    assert_eq!(
        everyone,
        [json!(["beta", "other"]), json!(["alpha", "model_switch"])],
        "{owner}"
    );
}
