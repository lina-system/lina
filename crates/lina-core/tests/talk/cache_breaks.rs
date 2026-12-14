//! Prompt-cache breaks of a conversation on the real engine (lina#20): what each turn's row keeps of the gateway's
//! report, and the cause the day's read names for each rewrite.

use std::collections::VecDeque;

use super::*;

const NEVER: &str = "2100-01-01T00:00:00Z";
const PAST: &str = "2000-01-01T00:00:00Z";
/// Micro US dollars per million tokens: a rewrite of 8192 tokens then costs 30720 micro US dollars.
const PRICE: u64 = 3_750_000;

/// A reply whose usage reports 8192 reusable tokens, `read` and `write` cache counts, and how much of the writes is
/// new material.
fn reply(read: u64, write: u64, suffix: Option<u64>, provider: &str, expires_at: &str) -> Reply {
    let mut cache = json!({"provider": provider, "eligible_prefix_tokens": 8192,
        "write_micro_usd_per_mtok": PRICE, "expires_at": expires_at});
    if let Some(suffix) = suffix {
        cache["new_suffix_write_tokens"] = json!(suffix);
    }
    let prompt = read + write;
    Reply::Stream(
        vec!["Noted.".into()],
        Some(
            json!({"prompt_tokens": prompt, "completion_tokens": 3, "total_tokens": prompt + 3,
            "prompt_tokens_details": {"cached_tokens": read, "cache_write_tokens": write},
            "prompt_cache": cache}),
        ),
    )
}

/// The reply of a turn that rewrote the whole reusable prefix.
fn rewritten(provider: &str, expires_at: &str) -> Reply {
    reply(0, 8192, Some(0), provider, expires_at)
}

#[tokio::test]
async fn each_rewrite_of_a_conversations_cached_prefix_is_found_with_its_cause() {
    let db = alpha_db("talk_cache_breaks");
    // The person is at about noon of their local day, so every turn of this test falls on one day.
    db.lina_core(&["person", "set", "--lina-agent", "alpha"]);
    let day: String = q1(
        &db,
        "UPDATE world.agents SET timezone = 'Etc/GMT' || to_char(
             extract(hour FROM now() AT TIME ZONE 'UTC')::int - 12, 'FMSG990')
         WHERE agent_id = 'alpha'
         RETURNING to_char(now() AT TIME ZONE timezone, 'YYYY-MM-DD')",
        &[],
    )
    .await;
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

    let core = core_at(&db, &m, &h);
    say_ok(&core, "First note.").await;
    say_ok(&core, "A long new note.").await;
    let filled = get_json(&core, &path).await;
    assert_eq!(filled["breaks"], json!([]), "{filled}");
    assert_eq!(filled["knownMicroUsd"], 0, "{filled}");
    assert_eq!(filled["insufficientCalls"], 0, "{filled}");

    db.lina_core(&["agent", "set", "alpha", "--model", "model-b"]);
    say_ok(&core, "After the model changed.").await;
    say_ok(&core, "After the provider changed.").await;
    say_ok(&core, "After the cache expired.").await;
    drop(core);
    let core = core_at(&db, &m, &h);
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
    let events: Vec<Vec<&str>> = evidence
        .iter()
        .map(|e| {
            e["events"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|event| vs(event, "kind"))
                .collect()
        })
        .collect();
    let mut expected = vec![Vec::<&str>::new(); 8];
    expected[6] = vec!["compaction_committed"];
    assert_eq!(events, expected);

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
    db.lina_core(&["person", "set", "--lina-agent", "alpha"]);
    let day: String = q1(
        &db,
        "UPDATE world.agents SET timezone = 'Etc/GMT' || to_char(
             extract(hour FROM now() AT TIME ZONE 'UTC')::int - 12, 'FMSG990')
         WHERE agent_id = 'alpha'
         RETURNING to_char(now() AT TIME ZONE timezone, 'YYYY-MM-DD')",
        &[],
    )
    .await;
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

    let core = core_at(&db, &m, &h);
    say_ok(&core, "First note.").await;
    db_batch(&db, stale).await;
    say(&core, "A note whose turn fails.").await;
    say_ok(&core, "After the failed turn.").await;
    db_batch(&db, stale).await;
    say(&core, "Another note whose turn fails.").await;
    drop(core);
    let core = core_at(&db, &m, &h);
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
