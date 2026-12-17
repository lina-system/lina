use std::sync::mpsc;
use std::time::{Duration, SystemTime};

use lina_core::memory::learn::{
    self, COOLDOWN, EvidenceInput, MAX_INPUT_CHARS, ROLLING_DAY, ReviewStatus, StepOutcome,
};
use lina_core::store::AgentId;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::magpie::{Magpie, Reply};
use crate::{db_init, open_conv, owner, store};

fn reply(outcome: &str, reason_code: &str, rationale: &str, finding: Option<Value>) -> Reply {
    let body = json!({
        "outcome": outcome,
        "reason_code": reason_code,
        "rationale": rationale,
        "finding": finding,
    })
    .to_string();
    let usage = json!({"prompt_tokens": 50, "completion_tokens": 20, "total_tokens": 70});
    Reply::Stream(vec![body], Some(usage))
}

fn user_prompt(body: &Value) -> String {
    body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "user")
        .unwrap()["content"]
        .as_str()
        .unwrap()
        .to_owned()
}

async fn add_evidence(
    s: &lina_core::store::Store,
    agent: &str,
    event_key: &str,
    session_id: &str,
    sources: &[&str],
    subjects: &[&str],
    summary: &str,
) -> bool {
    let srcs: Vec<String> = sources.iter().map(|v| (*v).to_owned()).collect();
    let subjs: Vec<String> = subjects.iter().map(|v| (*v).to_owned()).collect();
    sc! { s, agent, |tx| {
        learn::record_evidence(tx, &EvidenceInput {
            kind: "page_change",
            event_key,
            session_id,
            sources: &srcs,
            subjects: &subjs,
            summary,
            goal_id: None,
            page_slug: None,
            line_id: None,
        }).await
    }}
}

#[tokio::test]
async fn one_session_queues_nothing_two_independent_sessions_settle_once_and_dedup_evidence() {
    let db = db_init("learn_gate_and_dedup", &["alpha", "beta"]);
    let o = owner(&db).await;
    let s = store(&db, 2).await;
    let agent = AgentId::new("alpha");

    let magpie = Magpie::start(vec![
        reply(
            "kept",
            "pattern_kept",
            "Two independent sessions showed the same check.",
            Some(
                json!({"title": "Verify totals", "summary": "Cross-check line totals before reporting."}),
            ),
        ),
        reply(
            "deferred",
            "no_reusable_pattern",
            "Second batch had no reusable pattern.",
            None,
        ),
    ]);
    let gateway = lina_core::model::Magpie::new(&magpie.base_url(), "synthetic-magpie-key")
        .unwrap()
        .recording(s.clone());
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_770_000_000);

    // One session: no review queued.
    let queued = add_evidence(
        &s,
        "alpha",
        "ev-1",
        "sess-1",
        &["source:file:111"],
        &["org:acme"],
        "Session 1 check on Acme.",
    )
    .await;
    assert!(!queued);
    eq!(cnt!(o, "learning.review_queue"), 0);
    eq!(
        learn::step_at(&s, &gateway, &agent, t0).await.unwrap(),
        StepOutcome::Idle
    );
    eq!(magpie.requests().len(), 0);

    // Second session on overlapping subject ('org:acme'): still no review queued on alpha.
    assert!(
        !add_evidence(
            &s,
            "alpha",
            "ev-overlap-subj",
            "sess-2",
            &["source:file:222"],
            &["org:acme"],
            "Overlapping subject."
        )
        .await
    );
    eq!(cnt!(o, "learning.review_queue WHERE agent_id = 'alpha'"), 0);

    // Two sessions on non-overlapping subjects citing the exact same source: still no review queued on beta.
    assert!(
        !add_evidence(
            &s,
            "beta",
            "ev-beta-1",
            "beta-sess-1",
            &["source:file:111"],
            &["org:acme"],
            "Beta session 1."
        )
        .await
    );
    assert!(
        !add_evidence(
            &s,
            "beta",
            "ev-beta-2",
            "beta-sess-2",
            &["source:file:111"],
            &["org:beta"],
            "Beta session 2 sharing source."
        )
        .await
    );
    eq!(cnt!(o, "learning.review_queue WHERE agent_id = 'beta'"), 0);

    // Independent second session on a non-overlapping subject with a distinct source: queues!
    assert!(
        add_evidence(
            &s,
            "alpha",
            "ev-2",
            "sess-4",
            &["source:file:333"],
            &["org:gamma"],
            "Session 4 check on Gamma."
        )
        .await
    );
    eq!(cnt!(o, "learning.review_queue WHERE settled_at IS NULL"), 1);

    let StepOutcome::Settled(rec) = learn::step_at(&s, &gateway, &agent, t0).await.unwrap() else {
        panic!("expected first review to settle");
    };
    eq!(rec.status, ReviewStatus::Kept);
    eq!(rec.reason_code, "pattern_kept");
    assert!(rec.reached_model);
    assert!(rec.evidence_ids.len() >= 2);
    eq!(magpie.requests().len(), 1);

    // Recorded in public.model_calls under purpose 'learning_review'.
    let calls: i64 = q1!(
        o,
        "SELECT count(*) FROM public.model_calls WHERE purpose = 'learning_review' AND agent_id = 'alpha'"
    );
    eq!(calls, 1);

    // Evidence shown to review 1 is marked shown and cannot be reused with a single new session.
    assert!(
        !add_evidence(
            &s,
            "alpha",
            "ev-5",
            "sess-5",
            &["source:file:555"],
            &["org:delta"],
            "Fresh delta evidence."
        )
        .await
    );
    eq!(cnt!(o, "learning.review_queue WHERE settled_at IS NULL"), 0);

    // Adding a second fresh independent session queues review 2, which sees ONLY fresh evidence.
    assert!(
        add_evidence(
            &s,
            "alpha",
            "ev-6",
            "sess-6",
            &["source:file:666"],
            &["org:epsilon"],
            "Fresh epsilon evidence."
        )
        .await
    );
    let t1 = t0 + COOLDOWN;
    let StepOutcome::Settled(rec2) = learn::step_at(&s, &gateway, &agent, t1).await.unwrap() else {
        panic!("expected second review to settle after cooldown");
    };
    eq!(rec2.status, ReviewStatus::Deferred);
    eq!(rec2.reason_code, "no_reusable_pattern");
    assert!(rec2.reached_model);

    let second_prompt = user_prompt(&magpie.requests()[1].body);
    assert!(second_prompt.contains("Fresh delta evidence."));
    assert!(second_prompt.contains("Fresh epsilon evidence."));
    assert!(!second_prompt.contains("Session 1 check on Acme."));
    assert!(!second_prompt.contains("Session 4 check on Gamma."));
}

#[tokio::test]
async fn rate_limits_enforce_six_hour_cooldown_and_four_per_rolling_day_for_model_calls_only() {
    let db = db_init("learn_rate_limits", &["alpha"]);
    let o = owner(&db).await;
    let s = store(&db, 2).await;
    let agent = AgentId::new("alpha");

    let magpie = Magpie::start(vec![
        reply("deferred", "no_reusable_pattern", "first", None),
        reply("refined", "pattern_refined", "second", None),
        reply("kept", "pattern_kept", "fifth after window", None),
    ]);
    let gateway = lina_core::model::Magpie::new(&magpie.base_url(), "synthetic-magpie-key")
        .unwrap()
        .recording(s.clone());
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_771_000_000);

    // First review at t0.
    add_evidence(&s, "alpha", "r1-a", "s1", &["src:1"], &["sub:1"], "E1").await;
    assert!(add_evidence(&s, "alpha", "r1-b", "s2", &["src:2"], &["sub:2"], "E2").await);
    let StepOutcome::Settled(r1) = learn::step_at(&s, &gateway, &agent, t0).await.unwrap() else {
        panic!("expected review 1");
    };
    assert!(r1.reached_model);

    // Queue second review; within 6 hours it must wait.
    add_evidence(&s, "alpha", "r2-a", "s3", &["src:3"], &["sub:3"], "E3").await;
    assert!(add_evidence(&s, "alpha", "r2-b", "s4", &["src:4"], &["sub:4"], "E4").await);
    let before_cooldown = t0 + COOLDOWN - Duration::from_secs(60);
    eq!(
        learn::step_at(&s, &gateway, &agent, before_cooldown)
            .await
            .unwrap(),
        StepOutcome::Waiting {
            next_due: t0 + COOLDOWN
        }
    );
    eq!(magpie.requests().len(), 1);

    // Non-model reviews (reached_model = false) do not extend cooldown or count toward the daily cap.
    let non_model_at = t0 + Duration::from_secs(5 * 3600);
    ex!(
        o,
        "INSERT INTO learning.reviews (agent_id, status, reason_code, evidence, rationale, reached_model, started_at, finished_at)
         VALUES ('alpha', 'deferred', 'insufficient_sessions', '[]'::jsonb, 'no pair', false, $1, $1)",
        non_model_at
    );

    // At exactly t0 + 6h, review 2 runs despite the non-model review at t0 + 5h.
    let StepOutcome::Settled(r2) = learn::step_at(&s, &gateway, &agent, t0 + COOLDOWN)
        .await
        .unwrap()
    else {
        panic!("expected review 2 at +6h");
    };
    eq!(r2.status, ReviewStatus::Refined);
    eq!(magpie.requests().len(), 2);

    // Now test the 4-per-rolling-day cap independently of the 6h cooldown:
    // Seed 4 model-reaching reviews at t_day + 0h, +5h, +10h, +15h (and 2 non-model reviews at +16h, +17h).
    let t_day = t0 + Duration::from_secs(48 * 3600);
    for h in [0u64, 5, 10, 15] {
        let ts = t_day + Duration::from_secs(h * 3600);
        ex!(
            o,
            "INSERT INTO learning.reviews (agent_id, status, reason_code, evidence, rationale, reached_model, started_at, finished_at)
             VALUES ('alpha', 'deferred', 'no_reusable_pattern', '[]'::jsonb, 'seeded', true, $1, $1)",
            ts
        );
    }
    for h in [16u64, 17] {
        let ts = t_day + Duration::from_secs(h * 3600);
        ex!(
            o,
            "INSERT INTO learning.reviews (agent_id, status, reason_code, evidence, rationale, reached_model, started_at, finished_at)
             VALUES ('alpha', 'deferred', 'insufficient_sessions', '[]'::jsonb, 'non-model', false, $1, $1)",
            ts
        );
    }

    add_evidence(&s, "alpha", "r5-a", "s5", &["src:5"], &["sub:5"], "E5").await;
    assert!(add_evidence(&s, "alpha", "r5-b", "s6", &["src:6"], &["sub:6"], "E6").await);

    // At t_day + 22h (7h after the 4th review, so past 6h cooldown), 4 model reviews are still in the
    // rolling 24h window -> must wait until t_day + 24h.
    let at_22h = t_day + Duration::from_secs(22 * 3600);
    eq!(
        learn::step_at(&s, &gateway, &agent, at_22h).await.unwrap(),
        StepOutcome::Waiting {
            next_due: t_day + ROLLING_DAY
        }
    );
    eq!(magpie.requests().len(), 2);

    // At t_day + 24h, the oldest review rolls out of the 24h window -> 5th review runs.
    let StepOutcome::Settled(r5) = learn::step_at(&s, &gateway, &agent, t_day + ROLLING_DAY)
        .await
        .unwrap()
    else {
        panic!("expected 5th review once rolling day window opens");
    };
    eq!(r5.status, ReviewStatus::Kept);
    eq!(magpie.requests().len(), 3);
}

#[tokio::test]
async fn input_is_bounded_with_fixed_rules_first_and_rules_changed_or_bad_json_are_recorded() {
    let db = db_init("learn_input_and_outcomes", &["alpha"]);
    let o = owner(&db).await;
    let s = store(&db, 2).await;
    let agent = AgentId::new("alpha");

    // Seed an active fixed conduct rule owned by the person.
    let conv = open_conv(&o, "alpha", "app").await;
    let turn = Uuid::new_v4();
    ex!(
        o,
        "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
         VALUES ($1, 'alpha', $2, 'complete', 'test-model', 'medium')",
        turn,
        conv
    );
    ex!(
        o,
        "INSERT INTO talk.messages (uid, source, agent_id, session_id, role, content, content_sha256, speaker, grade, ts, turn_id)
         VALUES ('owner-rule-1', 'agent', 'alpha', 's1', 'user', 'Always verify totals.', 'x', 'owner', 'owner', now(), $1),
                ('owner-rule-2', 'agent', 'alpha', 's1', 'user', 'Always verify totals twice.', 'y', 'owner', 'owner', now(), $1)",
        turn
    );
    let rule_id = Uuid::new_v4();
    sc! { &s, "alpha", |tx| {
        tx.execute(
            "SELECT memory.record_standing_rule($1::uuid, 'owner-rule-1', 'conduct', 'all', '*', NULL, 'Always verify totals.')",
            &[&rule_id],
        ).await?;
        Ok(())
    }};

    let (release, gate) = mpsc::channel();
    let magpie = Magpie::start(vec![
        Reply::Stream(vec!["not json at all".to_owned()], None),
        Reply::Gated(
            vec![
                json!({
                    "outcome": "kept",
                    "reason_code": "pattern_kept",
                    "rationale": "would keep",
                    "finding": null
                })
                .to_string(),
            ],
            gate,
        ),
    ]);
    let gateway = lina_core::model::Magpie::new(&magpie.base_url(), "synthetic-magpie-key")
        .unwrap()
        .recording(s.clone());
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_772_000_000);

    // 1. Oversized evidence summaries still stay within 12,000 chars with fixed rules first.
    let long_a = "A".repeat(9_000);
    let long_b = "B".repeat(9_000);
    add_evidence(&s, "alpha", "big-1", "s1", &["src:a"], &["sub:a"], &long_a).await;
    assert!(add_evidence(&s, "alpha", "big-2", "s2", &["src:b"], &["sub:b"], &long_b).await);

    let StepOutcome::Settled(bad) = learn::step_at(&s, &gateway, &agent, t0).await.unwrap() else {
        panic!("expected failed review for invalid JSON");
    };
    eq!(bad.status, ReviewStatus::Failed);
    eq!(bad.reason_code, "invalid_response");

    let prompt = user_prompt(&magpie.requests()[0].body);
    assert!(prompt.starts_with("## The person's fixed rules"));
    assert!(prompt.contains("Always verify totals."));
    assert!(
        prompt.chars().count() <= MAX_INPUT_CHARS,
        "input was {} chars, max is {MAX_INPUT_CHARS}",
        prompt.chars().count()
    );

    // 2. Fixed rules changing mid-review records deferred / rules_changed.
    add_evidence(&s, "alpha", "rc-1", "s3", &["src:c"], &["sub:c"], "Check C").await;
    assert!(add_evidence(&s, "alpha", "rc-2", "s4", &["src:d"], &["sub:d"], "Check D").await);

    let s_bg = s.clone();
    let agent_bg = agent.clone();
    let t1 = t0 + COOLDOWN;
    let task = tokio::spawn(async move { learn::step_at(&s_bg, &gateway, &agent_bg, t1).await });

    // Wait until the gated request has arrived at mock Magpie.
    tokio::time::timeout(Duration::from_secs(10), async {
        while magpie.requests().len() < 2 {
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .expect("second review request arrived");

    // Change the person's fixed rule while the review call is in flight.
    sc! { &s, "alpha", |tx| {
        tx.execute(
            "SELECT memory.record_standing_rule($1::uuid, 'owner-rule-2', 'conduct', 'all', '*', NULL, 'Always verify totals twice.')",
            &[&rule_id],
        ).await?;
        Ok(())
    }};
    release.send(()).unwrap();

    let StepOutcome::Settled(changed) = task.await.unwrap().unwrap() else {
        panic!("expected rules_changed review to settle");
    };
    eq!(changed.status, ReviewStatus::Deferred);
    eq!(changed.reason_code, "rules_changed");
    assert!(changed.reached_model);
}

#[tokio::test]
async fn forgetting_before_claim_keeps_only_independent_live_evidence() {
    review("learn_before", ForgetAt::Queued, Intake::Source).await;
}

#[tokio::test]
async fn forgetting_during_review_discards_the_late_answer() {
    review("learn_during", ForgetAt::InFlight, Intake::Source).await;
}

#[tokio::test]
async fn forgetting_after_review_removes_the_snapshot_and_finding() {
    review("learn_after", ForgetAt::Settled, Intake::Source).await;
}

#[derive(PartialEq)]
enum ForgetAt {
    Queued,
    InFlight,
    Settled,
}

#[tokio::test]
async fn channel_forget_before_claim_excludes_the_fact_from_input() {
    review("chan_before", ForgetAt::Queued, Intake::Channel).await;
}

#[tokio::test]
async fn channel_forget_during_review_discards_the_late_answer() {
    review("chan_during", ForgetAt::InFlight, Intake::Channel).await;
}

#[tokio::test]
async fn channel_forget_after_review_removes_the_snapshot_and_finding() {
    review("chan_after", ForgetAt::Settled, Intake::Channel).await;
}

#[tokio::test]
async fn span_forget_before_claim_excludes_the_fact_from_input() {
    review("span_before", ForgetAt::Queued, Intake::Span).await;
}

#[tokio::test]
async fn span_forget_during_review_discards_the_late_answer() {
    review("span_during", ForgetAt::InFlight, Intake::Span).await;
}

#[tokio::test]
async fn span_forget_after_review_removes_the_snapshot_and_finding() {
    review("span_after", ForgetAt::Settled, Intake::Span).await;
}

#[tokio::test]
async fn line_forget_withdraws_the_extracted_fact() {
    review("learn_line", ForgetAt::Queued, Intake::Line).await;
}

#[tokio::test]
async fn page_forget_withdraws_the_extracted_fact() {
    review("learn_page", ForgetAt::Queued, Intake::Page).await;
}

#[tokio::test]
async fn message_forget_withdraws_the_extracted_fact() {
    review("learn_message", ForgetAt::Queued, Intake::Message).await;
}

#[derive(PartialEq)]
enum Intake {
    Message,
    Source,
    Channel,
    Span,
    Line,
    Page,
}

async fn review(name: &str, when: ForgetAt, intake: Intake) {
    use lina_core::memory::forget::{self, Scope, TargetRef};
    let db = db_init(name, &["a"]);
    let mut o = owner(&db).await;
    let s = store(&db, 2).await;
    let agent = AgentId::new("a");
    batch!(o, "SET lina.agent_id = 'a';
        SELECT memory.set_compiled(memory.page_for('organization', 'Other', '{}', false, true), 'Independent summary');");
    let kind = if intake != Intake::Channel {
        "organization"
    } else {
        "person"
    };
    ex!(
        o,
        "SELECT memory.set_compiled(memory.page_for($1, 'Acme', '{}', false, true), 'Earlier summary')",
        kind
    );
    let target = {
        let (target, _model, _core) = match intake {
            Intake::Message | Intake::Source | Intake::Span | Intake::Line | Intake::Page => {
                let (id, model, core) = crate::turn_extraction::extract_report(&db, &o).await;
                (TargetRef::Source(id), model, core)
            }
            Intake::Channel => {
                open_conv(&o, "a", "app").await;
                let id = channel_report(&mut o).await;
                let model = Magpie::start(vec![Reply::Stream(
                    vec![channel_fact(id, "Acme sent 72 crates")],
                    None,
                )]);
                let core = crate::server::Core::start(&db, &model);
                (TargetRef::Channel(id), model, core)
            }
        };
        crate::turn_extraction::wait_for(&o, "SELECT EXISTS (SELECT FROM learning.evidence WHERE summary LIKE '%Acme sent 72 crates%')").await;
        match intake {
            Intake::Message => TargetRef::Message("report".into()),
            Intake::Span => TargetRef::Span(q1!(o, "SELECT span_id FROM memory.spans")),
            Intake::Line => TargetRef::Line(q1!(o, "SELECT line_id FROM memory.lines")),
            Intake::Page => TargetRef::Page(q1!(o, "SELECT page_slug FROM learning.evidence")),
            _ => target,
        }
    };
    if intake == Intake::Channel {
        close_goal_with_source(
            &o,
            "Goal based on report",
            q1!(o, "SELECT line_id FROM memory.lines"),
        )
        .await;
    }
    if intake == Intake::Source {
        ex!(o, "INSERT INTO learning.evidence (agent_id, kind, event_key, session_id, sources, subjects, summary)
        SELECT 'a', 'goal_end', 'goal:report', session_id, sources, subjects, 'Goal based on report' FROM learning.evidence");
    }
    batch!(o, "SELECT memory.set_compiled(page_slug, 'Acme sent 72 crates') FROM learning.evidence WHERE kind = 'page_change';
        SELECT memory.set_compiled(page_slug, 'New summary of 72 crates') FROM learning.evidence WHERE kind = 'page_change';
        INSERT INTO learning.reviews (agent_id, status, reason_code, rationale, finding)
        VALUES ('a', 'kept', 'prior', 'Unrelated outcome', '{\"title\":\"Unrelated\"}');");
    let second = match &target {
        TargetRef::Channel(id) => format!("extract:channel:{id}0:other"),
        _ => "second".to_owned(),
    };
    for key in ["first", second.as_str()] {
        add_evidence(&s, "a", key, key, &[key], &[key], key).await;
    }
    let conv: Uuid = q1!(
        o,
        "SELECT conversation_id FROM talk.conversations WHERE agent_id = 'a' AND kind = 'app'"
    );
    let (turn, _, _) = crate::forget::insert_turn_msg(
        &o,
        conv,
        "a",
        "running",
        "a:withdraw",
        Some("person:owner"),
        &format!("Forget {}.", target.display()),
    )
    .await;
    let withdraw = async || {
        forget::run(
            &s,
            None,
            &agent,
            turn,
            std::slice::from_ref(&target),
            Scope::Item,
        )
        .await
        .unwrap();
    };
    if when == ForgetAt::Queued {
        withdraw().await;
    }
    let (release, gate) = mpsc::channel();
    let text = if when == ForgetAt::Queued {
        "Live finding"
    } else {
        "Acme sent 72 crates"
    };
    let magpie = Magpie::start(vec![Reply::Gated(
        vec![
            json!({
                "outcome":"kept", "reason_code":"pattern_kept", "rationale":text,
                "finding":{"title":"Check", "summary":text}
            })
            .to_string(),
        ],
        gate,
    )]);
    let gateway =
        lina_core::model::Magpie::new(&magpie.base_url(), "synthetic-magpie-key").unwrap();
    let review = learn::step(&s, &gateway, &agent);
    let interrupt = async {
        tokio::time::timeout(Duration::from_secs(10), async {
            while magpie.requests().is_empty() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        if when == ForgetAt::InFlight {
            withdraw().await;
        }
        release.send(()).unwrap();
    };
    let (result, ()) = tokio::join!(review, interrupt);
    let StepOutcome::Settled(record) = result.unwrap() else {
        panic!("missing review outcome")
    };
    if when == ForgetAt::Settled {
        assert_eq!(record.status, ReviewStatus::Kept);
        withdraw().await;
    }
    if intake == Intake::Channel {
        assert_eq!(
            lina_core::memory::keep::channels::ingest(&mut o, &[report_message()])
                .await
                .unwrap(),
            0
        );
    }
    let prompt = user_prompt(&magpie.requests()[0].body);
    assert_eq!(
        prompt.contains("Goal based on report"),
        matches!(intake, Intake::Source | Intake::Channel) && when != ForgetAt::Queued
    );
    assert_eq!(
        prompt.contains("Acme sent 72 crates"),
        when != ForgetAt::Queued
    );
    assert_eq!(
        cnt!(
            o,
            "learning.reviews r WHERE to_jsonb(r)::text LIKE '%Acme sent 72 crates%'"
        ),
        0
    );
    assert_eq!(cnt!(o, "learning.evidence"), 2);
    assert_eq!(
        cnt!(
            o,
            "memory.line_events WHERE before LIKE '%72 crates%' OR after LIKE '%72 crates%'"
        ),
        0
    );
    assert_eq!(
        cnt!(
            o,
            "memory.line_events WHERE after IN ('Earlier summary', 'Independent summary')"
        ),
        if intake == Intake::Page { 1 } else { 2 }
    );
    assert_eq!(
        cnt!(
            o,
            "memory.line_events WHERE before = 'Earlier summary' AND kind = 'replaced'"
        ),
        i64::from(intake != Intake::Page)
    );
    assert_eq!(
        cnt!(
            o,
            "learning.reviews WHERE status = 'kept' AND rationale = 'Unrelated outcome' AND finding->>'title' = 'Unrelated'"
        ),
        1
    );
    match target {
        TargetRef::Message(_) => {
            assert_eq!(cnt!(o, "memory.sources"), 0);
            assert_eq!(
                cnt!(
                    o,
                    "talk.messages WHERE uid = 'report' AND forgotten_at IS NOT NULL"
                ),
                1
            );
        }
        TargetRef::Source(id) => assert_eq!(cnt!(o, "memory.spans WHERE source_id = $1", id), 0),
        TargetRef::Span(_) | TargetRef::Line(_) | TargetRef::Page(_) => {
            assert_eq!(cnt!(o, "memory.sources"), 1);
            assert_eq!(cnt!(o, "memory.spans"), i64::from(intake != Intake::Span));
        }
        TargetRef::Channel(id) => assert_eq!(
            cnt!(o, "memory.channel_messages WHERE message_id = $1", id),
            0
        ),
        _ => unreachable!(),
    }
    assert_eq!(
        cnt!(
            o,
            "memory.lines WHERE text = 'Acme sent 72 crates' AND state = 'current'"
        ),
        0
    );
    assert_eq!(
        cnt!(
            o,
            "learning.evidence WHERE event_key IN ('first', $2) AND shown_in_review_id = $1",
            record.review_id,
            second
        ),
        2
    );
    assert_eq!(
        cnt!(
            o,
            "learning.reviews WHERE reached_model AND jsonb_array_length(evidence) = 2"
        ),
        1
    );
    if when == ForgetAt::InFlight {
        assert_eq!(record.status, ReviewStatus::Deferred);
        assert!(record.finding.is_none() && record.rationale.is_empty());
    }
    if when == ForgetAt::Queued {
        assert_eq!(record.status, ReviewStatus::Kept);
        assert_eq!(record.rationale, "Live finding");
    } else {
        assert_eq!(
            cnt!(
                o,
                "learning.reviews WHERE status = 'deferred' AND finding IS NULL"
            ),
            1
        );
    }
    assert_eq!(
        learn::step(&s, &gateway, &agent).await.unwrap(),
        StepOutcome::Idle
    );
    assert_eq!(magpie.requests().len(), 1);
}

fn report_message() -> lina_core::memory::keep::channels::ChannelMessage {
    lina_core::memory::keep::channels::ChannelMessage {
        channel: "talk".into(),
        account: "local".into(),
        room: "port".into(),
        room_name: None,
        id: "report".into(),
        sender: "other".into(),
        sender_name: None,
        sender_phone: None,
        sender_mail: None,
        ts: "2026-01-01T12:00:00Z".into(),
        text: "Acme shipped 72 crates.".into(),
        attachments: vec![],
    }
}

async fn channel_report(o: &mut tokio_postgres::Client) -> i64 {
    batch!(o, "INSERT INTO memory.channel_accounts(channel,key,read_since) VALUES ('talk','local','2025-01-01');
        INSERT INTO memory.channel_rooms(account_id,key) SELECT account_id,'port' FROM memory.channel_accounts;
        INSERT INTO memory.channel_messages(room_id,key,sender,ts,text,live)
        SELECT room_id,'first',account_id,now(),'What shipped?',false FROM memory.channel_rooms;");
    assert_eq!(
        lina_core::memory::keep::channels::ingest(o, &[report_message()])
            .await
            .unwrap(),
        1
    );
    q1!(
        o,
        "SELECT message_id FROM memory.channel_messages WHERE key = 'report' AND live"
    )
}

fn channel_fact(id: i64, fact: &str) -> String {
    json!({"source_id":format!("chan:{id}"),"who":"Acme","when":"2026-01-01","what":fact})
        .to_string()
}

#[tokio::test]
async fn channel_forget_prevents_late_extraction_and_redelivery() {
    delayed_channel("chan_late_extract", Intake::Channel).await;
}

#[tokio::test]
async fn page_forget_blocks_a_pending_channel_fact_after_the_page_returns() {
    delayed_channel("chan_late_page", Intake::Page).await;
}

async fn delayed_channel(name: &str, intake: Intake) {
    use lina_core::memory::forget::{self, Scope, TargetRef};
    use lina_core::memory::keep::channels::{self, ChannelMessage};
    let db = db_init(name, &["a"]);
    let mut o = owner(&db).await;
    let s = store(&db, 2).await;
    let conv = open_conv(&o, "a", "app").await;
    batch!(
        o,
        "SET lina.agent_id = 'a'; SELECT memory.page_for('person', 'Acme', '{}', false, true);"
    );
    let id = channel_report(&mut o).await;
    let fresh = ChannelMessage {
        id: "fresh".into(),
        text: "Acme shipped 18 boxes.".into(),
        ..report_message()
    };
    let target = if intake == Intake::Page {
        TargetRef::Page(q1!(o, "SELECT slug FROM memory.pages WHERE title='Acme'"))
    } else {
        TargetRef::Channel(id)
    };
    channels::ingest(&mut o, &[fresh]).await.unwrap();
    let next: i64 = q1!(
        o,
        "SELECT message_id FROM memory.channel_messages WHERE key='fresh'"
    );
    let (release, gate) = mpsc::channel();
    let model = Magpie::start(vec![
        Reply::Gated(vec![channel_fact(id, "Acme sent 72 crates")], gate),
        Reply::Stream(vec![channel_fact(next, "Acme sent 18 boxes")], None),
    ]);
    let _core = crate::server::Core::start(&db, &model);
    tokio::time::timeout(Duration::from_secs(10), async {
        while model.requests().is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert!(user_prompt(&model.requests()[0].body).contains("72 crates"));
    let (turn, _, _) = crate::forget::insert_turn_msg(
        &o,
        conv,
        "a",
        "running",
        "a:late",
        Some("person:owner"),
        &format!("Forget {}.", target.display()),
    )
    .await;
    forget::run(&s, None, &AgentId::new("a"), turn, &[target], Scope::Item)
        .await
        .unwrap();
    if intake == Intake::Page {
        batch!(
            o,
            "SELECT memory.page_for('person','Acme','{}',false,true);"
        );
    }
    release.send(()).unwrap();
    crate::turn_extraction::wait_for(
        &o,
        "SELECT count(*)=2 FROM memory.extraction_jobs WHERE kind='channel' AND outcome IS NOT NULL",
    )
    .await;
    if intake == Intake::Channel {
        assert_eq!(
            channels::ingest(&mut o, &[report_message()]).await.unwrap(),
            0
        );
        assert_eq!(cnt!(o, "memory.channel_messages WHERE key = 'report'"), 0);
        assert_eq!(
            cnt!(
                o,
                "memory.extraction_jobs WHERE kind = 'channel' AND item = $1 AND outcome = 'withdrawn'",
                id
            ),
            1
        );
    }
    let retained = i64::from(intake == Intake::Channel);
    assert_eq!(cnt!(o, "learning.evidence"), retained);
    assert_eq!(cnt!(o, "memory.lines WHERE text LIKE '%72 crates%'"), 0);
    assert_eq!(
        cnt!(o, "memory.lines WHERE text = 'Acme sent 18 boxes'"),
        retained
    );
    assert_eq!(model.requests().len(), 2);
}

const REPORT: &str = "Report: Acme shipped 72 crates. Acme pays on Friday.";

#[tokio::test]
async fn span_forget_preserves_a_sibling_on_the_same_page() {
    forget_passage("span_sibling", false).await;
}

#[tokio::test]
async fn span_forget_rejects_a_late_overlapping_quote_and_masks_retries() {
    forget_passage("span_delayed", true).await;
}

async fn forget_passage(name: &str, delayed: bool) {
    use lina_core::memory::forget::{self, Scope, TargetRef};
    let db = db_init(name, &["a"]);
    let o = owner(&db).await;
    let s = store(&db, 2).await;
    let source = crate::turn_extraction::seed_report(&o, REPORT).await;
    let span: i64 = q1!(o, "SELECT memory.add_span($1, 21, 30)", source);
    let (release, gate) = mpsc::channel();
    let facts = json!({"facts":[
        {"kind":"company","name":"Acme","date":"2026-01-01","fact":"Acme sent 72 crates","quote":"Acme shipped 72 crates."},
        {"kind":"company","name":"Acme","date":"2026-01-01","fact":"Friday is payday","quote":"Acme pays on Friday."}
    ]});
    let model = Magpie::start(vec![Reply::Gated(vec![facts.to_string()], gate)]);
    let core = crate::server::Core::start(&db, &model);
    tokio::time::timeout(Duration::from_secs(10), async {
        while model.requests().is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert!(user_prompt(&model.requests()[0].body).contains("72 crates"));
    let done = "SELECT EXISTS (SELECT FROM memory.extraction_jobs WHERE outcome = 'done')";
    if !delayed {
        release.send(()).unwrap();
        crate::turn_extraction::wait_for(&o, done).await;
        assert_eq!(cnt!(o, "learning.evidence"), 2);
    }
    let conv: Uuid = q1!(
        o,
        "SELECT conversation_id FROM talk.conversations WHERE kind='app'"
    );
    let (turn, _, _) = crate::forget::insert_turn_msg(
        &o,
        conv,
        "a",
        "running",
        "a:partial",
        Some("person:owner"),
        &format!("Forget span:{span}."),
    )
    .await;
    forget::run(
        &s,
        None,
        &AgentId::new("a"),
        turn,
        &[TargetRef::Span(span)],
        Scope::Item,
    )
    .await
    .unwrap();
    if delayed {
        release.send(()).unwrap();
        crate::turn_extraction::wait_for(&o, done).await;
    }
    drop(core);
    assert_eq!(cnt!(o, "memory.sources WHERE body = $1", REPORT), 1);
    assert_eq!(
        cnt!(o, "memory.lines WHERE text = 'Acme sent 72 crates'"),
        0
    );
    assert_eq!(
        cnt!(o, "learning.evidence WHERE summary LIKE '%72 crates%'"),
        0
    );
    assert_eq!(
        cnt!(
            o,
            "learning.evidence WHERE summary LIKE '%Friday is payday%'"
        ),
        1
    );
    let boundaries: bool = q1!(o, "SELECT memory.add_span($1, 0, 21) IS NOT NULL AND memory.add_span($1, 30, 31) IS NOT NULL
        AND memory.add_span($1, 20, 22) IS NULL AND memory.add_span($1, 23, 27) IS NULL AND memory.add_span($1, 29, 32) IS NULL", source);
    assert!(boundaries);
    let reread: i64 = q1!(o, "INSERT INTO memory.sources (agent_id, turn_id, message_id, kind, origin, sha256, bytes, body)
        SELECT agent_id, turn_id, message_id, kind, origin, sha256, bytes, body FROM memory.sources WHERE source_id = $1
        ON CONFLICT (turn_id, kind, sha256, md5(origin)) DO UPDATE SET reread_at = EXCLUDED.read_at RETURNING source_id", source);
    assert_eq!(reread, source);
    ex!(
        o,
        "UPDATE memory.extraction_jobs SET outcome=NULL,due_at=now() WHERE kind='source' AND item=$1",
        reread
    );
    let retry = Magpie::start(vec![Reply::Stream(
        vec![json!({"facts":[facts["facts"][1]]}).to_string()],
        None,
    )]);
    let _core = crate::server::Core::start(&db, &retry);
    crate::turn_extraction::wait_for(&o, done).await;
    let input = user_prompt(&retry.requests()[0].body);
    assert!(!input.contains("72 crates"));
    assert!(input.contains("Acme pays on Friday."));
    assert_eq!(cnt!(o, "learning.evidence"), 1);
}

#[tokio::test]
async fn span_forget_after_upgrade_withdraws_existing_learning_evidence() {
    use lina_core::memory::forget::{self, Scope, TargetRef};
    let (db, o) = crate::migrate::store_below("0297").await;
    batch!(
        o,
        "INSERT INTO world.agents (agent_id, model) VALUES ('a', 'test-model')"
    );
    let source = crate::turn_extraction::seed_report(&o, REPORT).await;
    let span: i64 = q1!(
        o,
        "SELECT memory.add_span($1, 0, char_length(body)) FROM memory.sources WHERE source_id=$1",
        source
    );
    let slug: String = q1!(
        o,
        "SELECT memory.page_for('organization','Acme','{}',false,true)"
    );
    ex!(
        o,
        "SELECT memory.add_line($1, NULL, current_date, 'Acme sent 72 crates', '{}', ARRAY[$2::bigint], 'read', NULL)",
        slug,
        span
    );
    ex!(o, "INSERT INTO learning.evidence (agent_id,kind,event_key,session_id,sources,subjects,summary,page_slug)
        VALUES ('a','page_change','extract:source:' || $1::bigint || ':' || $2,'session','{source:file:old}',ARRAY[$2::text],'Acme (2026-01-01): Acme sent 72 crates',$2)", source, slug);
    db.migrate("lina");
    let s = lina_core::store::Store::connect(&db.app_dsn("lina"), 1)
        .await
        .unwrap();
    assert_eq!(cnt!(o, "learning.evidence"), 1);
    let conv: Uuid = q1!(
        o,
        "SELECT conversation_id FROM talk.conversations WHERE kind='app'"
    );
    let (turn, _, _) = crate::forget::insert_turn_msg(
        &o,
        conv,
        "a",
        "running",
        "a:all",
        Some("person:owner"),
        &format!("Forget span:{span}."),
    )
    .await;
    forget::run(
        &s,
        None,
        &AgentId::new("a"),
        turn,
        &[TargetRef::Span(span)],
        Scope::Item,
    )
    .await
    .unwrap();
    assert_eq!(cnt!(o, "learning.evidence"), 0);
    assert_eq!(cnt!(o, "memory.sources"), 1);
    assert_eq!(cnt!(o, "memory.spans"), 0);
}

#[tokio::test]
async fn span_forget_withdraws_only_goals_that_read_the_passage() {
    use lina_core::memory::forget::{self, Scope, TargetRef};
    let db = db_init("span_goal", &["a"]);
    let o = owner(&db).await;
    let s = store(&db, 1).await;
    let source = crate::turn_extraction::seed_report(&o, REPORT).await;
    let span: i64 = q1!(o, "SELECT memory.add_span($1, 21, 30)", source);
    let sibling: i64 = q1!(o, "SELECT memory.add_span($1, 32, 52)", source);
    for (id, title, later) in [
        (span, "72 crates", false),
        (sibling, "Payday", false),
        (span, "Late 72 crates", true),
        (sibling, "Late independent", true),
    ] {
        let conv = open_conv(&o, "a", "goal").await;
        let goal = Uuid::new_v4();
        ex!(
            o,
            "INSERT INTO goals.goals (goal_id, agent, conversation_id, title, direction) VALUES ($1, 'a', $2, $3, 'Check')",
            goal,
            conv,
            title
        );
        let turn = Uuid::new_v4();
        ex!(
            o,
            "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort) VALUES ($1,'a',$2,'complete','test-model','medium')",
            turn,
            conv
        );
        ex!(
            o,
            "INSERT INTO memory.reads (agent_id, turn_id, via, span_id) VALUES ('a', $1, 'open', $2)",
            turn,
            id
        );
        if later {
            if id == span {
                ex!(
                    o,
                    "INSERT INTO memory.reads (agent_id, turn_id, via, span_id) VALUES ('a', $1, 'open', $2)",
                    turn,
                    sibling
                );
            }
            continue;
        }
        ex!(
            o,
            "UPDATE goals.goals SET state = 'done', state_at = now() WHERE goal_id = $1",
            goal
        );
    }
    assert_eq!(cnt!(o, "learning.evidence WHERE kind = 'goal_end'"), 2);
    let conv: Uuid = q1!(
        o,
        "SELECT conversation_id FROM talk.conversations WHERE kind='app'"
    );
    let (turn, _, _) = crate::forget::insert_turn_msg(
        &o,
        conv,
        "a",
        "running",
        "a:partial",
        Some("person:owner"),
        &format!("Forget span:{span}."),
    )
    .await;
    forget::run(
        &s,
        None,
        &AgentId::new("a"),
        turn,
        &[TargetRef::Span(span)],
        Scope::Item,
    )
    .await
    .unwrap();
    batch!(
        o,
        "UPDATE goals.goals SET state='done', state_at=now() WHERE state='open'"
    );
    assert_eq!(
        cnt!(
            o,
            "learning.evidence WHERE summary LIKE '%Late independent%'"
        ),
        1
    );
    assert_eq!(
        cnt!(o, "learning.evidence WHERE summary LIKE '%72 crates%'"),
        0
    );
    assert_eq!(
        cnt!(o, "learning.evidence WHERE summary LIKE '%Payday%'"),
        1
    );
    assert_eq!(cnt!(o, "goals.goals WHERE state='done'"), 4);
}

#[tokio::test]
async fn rule_forget_excludes_the_rule_and_preserves_independent_evidence() {
    use lina_core::memory::forget::{self, Scope, TargetRef};
    let db = db_init("forget_review_rule", &["a"]);
    let o = owner(&db).await;
    let s = store(&db, 1).await;
    let conv = open_conv(&o, "a", "app").await;
    let rule = Uuid::new_v4();
    crate::forget::insert_turn_msg(
        &o,
        conv,
        "a",
        "complete",
        "a:standing",
        Some("person:owner"),
        "Always check the manifest.",
    )
    .await;
    ex!(
        o,
        "UPDATE talk.messages SET session_id = 'owner-session', grade = 'owner' WHERE uid = 'a:standing'"
    );
    let agent = AgentId::new("a");
    let before = sc!(&s, "a", |tx| {
        tx.execute("SELECT memory.record_standing_rule($1, 'a:standing', 'conduct', 'all', '*', NULL, 'Always check the manifest.')", &[&rule]).await?;
        lina_core::memory::briefing::rules(tx, &agent).await
    });
    assert!(before.contains("Always check the manifest."));
    for key in ["first", "second"] {
        add_evidence(&s, "a", key, key, &[key], &[key], key).await;
    }
    let (turn, _, _) = crate::forget::insert_turn_msg(
        &o,
        conv,
        "a",
        "running",
        "a:remove",
        Some("person:owner"),
        &format!("Forget rule:{rule}."),
    )
    .await;
    forget::run(
        &s,
        None,
        &agent,
        turn,
        &[TargetRef::Rule(rule)],
        Scope::Item,
    )
    .await
    .unwrap();
    let model = Magpie::start(vec![reply(
        "kept",
        "pattern_kept",
        "Independent finding",
        None,
    )]);
    let gateway = lina_core::model::Magpie::new(&model.base_url(), "synthetic-magpie-key").unwrap();
    let StepOutcome::Settled(record) = learn::step(&s, &gateway, &agent).await.unwrap() else {
        panic!("missing outcome")
    };
    assert_eq!(record.evidence_ids.len(), 2);
    assert!(!user_prompt(&model.requests()[0].body).contains("Always check the manifest."));
}

async fn close_goal_with_source(o: &tokio_postgres::Client, title: &str, id: i64) {
    let conv = open_conv(o, "a", "goal").await;
    let goal = Uuid::new_v4();
    let turn = Uuid::new_v4();
    ex!(
        o,
        "INSERT INTO goals.goals (goal_id,agent,conversation_id,title,direction) VALUES ($1,'a',$2,$3,'Check')",
        goal,
        conv,
        title
    );
    ex!(
        o,
        "INSERT INTO talk.turns (turn_id,agent_id,conversation_id,state,model,reasoning_effort) VALUES ($1,'a',$2,'complete','test-model','medium')",
        turn,
        conv
    );
    ex!(
        o,
        "INSERT INTO talk.messages(uid,source,agent_id,role,content,content_sha256,turn_id) VALUES ($1,'agent','a','tool','read','x',$2)",
        title,
        turn
    );
    ex!(
        o,
        "INSERT INTO memory.sources(agent_id,turn_id,message_id,kind,origin,sha256,bytes,body) SELECT 'a',turn_id,message_id,'file','control',encode(sha256(convert_to('other','UTF8')),'hex'),5,'other' FROM talk.messages WHERE turn_id=$1",
        turn
    );
    ex!(
        o,
        "INSERT INTO memory.reads(agent_id,turn_id,via,line_id) VALUES ('a',$1,'search',$2)",
        turn,
        id
    );
    assert_eq!(
        cnt!(
            o,
            "memory.reads WHERE turn_id=$1 AND cardinality(line_spans)=0",
            turn
        ),
        1
    );
    ex!(
        o,
        "UPDATE goals.goals SET state='done',state_at=now() WHERE goal_id=$1",
        goal
    );
    assert_eq!(cnt!(o, "learning.evidence WHERE goal_id=$1", goal), 1);
}

#[tokio::test]
async fn page_forget_rejects_pending_facts_but_accepts_fresh_statements() {
    use lina_core::memory::forget::{self, Scope, TargetRef};
    let db = db_init("page_pending", &["a"]);
    let o = owner(&db).await;
    let s = store(&db, 2).await;
    crate::turn_extraction::seed_report(&o, REPORT).await;
    let slug: String = q1!(
        o,
        "SELECT memory.page_for('organization','Acme','{}',false,true)"
    );
    let (release, gate) = mpsc::channel();
    let facts = json!({"facts":[
        {"kind":"company","name":"Acme","date":"2026-01-01","fact":"Acme sent 72 crates","quote":"Acme shipped 72 crates."},
        {"kind":"topic","name":"Payroll","date":"2026-01-01","fact":"Friday is payday","quote":"Acme pays on Friday."}
    ]});
    let model = Magpie::start(vec![Reply::Gated(vec![facts.to_string()], gate)]);
    let core = crate::server::Core::start(&db, &model);
    tokio::time::timeout(Duration::from_secs(10), async {
        while model.requests().is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert!(user_prompt(&model.requests()[0].body).contains("72 crates"));
    let conv: Uuid = q1!(
        o,
        "SELECT conversation_id FROM talk.conversations WHERE kind='app'"
    );
    let (turn, _, _) = crate::forget::insert_turn_msg(
        &o,
        conv,
        "a",
        "running",
        "a:remove",
        Some("person:owner"),
        &format!("Forget page:{slug}."),
    )
    .await;
    forget::run(
        &s,
        None,
        &AgentId::new("a"),
        turn,
        &[TargetRef::Page(slug.clone())],
        Scope::Item,
    )
    .await
    .unwrap();
    assert_eq!(cnt!(o, "memory.pages WHERE slug=$1", slug), 0);
    release.send(()).unwrap();
    crate::turn_extraction::wait_for(
        &o,
        "SELECT EXISTS (SELECT FROM memory.extraction_jobs WHERE outcome='done')",
    )
    .await;
    drop(core);
    assert_eq!(cnt!(o, "memory.pages WHERE slug=$1", slug), 0);
    assert_eq!(
        cnt!(o, "learning.evidence WHERE summary LIKE '%72 crates%'"),
        0
    );
    assert_eq!(cnt!(o, "memory.lines WHERE text='Friday is payday'"), 1);
    ex!(
        o,
        "INSERT INTO talk.messages(uid,source,agent_id,role,content,content_sha256,turn_id) VALUES ('fresh','agent','a','tool','read','x',$1)",
        turn
    );
    batch!(
        o,
        "INSERT INTO memory.sources(agent_id,turn_id,message_id,kind,origin,sha256,bytes,body) SELECT 'a',turn_id,message_id,'file','fresh',encode(sha256(convert_to('Acme shipped 90 crates.','UTF8')),'hex'),23,'Acme shipped 90 crates.' FROM talk.messages WHERE uid='fresh'; UPDATE talk.turns SET state='complete',ended_at=now() WHERE state='running';"
    );
    let fresh=Magpie::start(vec![Reply::Stream(vec![json!({"facts":[{"kind":"company","name":"Acme","date":"2026-01-02","fact":"Acme sent 90 crates","quote":"Acme shipped 90 crates."}]}).to_string()],None)]);
    let _core = crate::server::Core::start(&db, &fresh);
    crate::turn_extraction::wait_for(
        &o,
        "SELECT count(*)=2 FROM memory.extraction_jobs WHERE outcome='done'",
    )
    .await;
    assert_eq!(
        cnt!(
            o,
            "memory.lines WHERE page_slug=$1 AND text='Acme sent 90 crates'",
            slug
        ),
        1
    );
    assert_eq!(cnt!(o, "learning.evidence WHERE page_slug=$1", slug), 1);
}

#[tokio::test]
async fn owner_line_forget_preserves_another_goals_empty_span_receipt() {
    forget_owner_fact("owner_line_goal", Intake::Line).await;
}

#[tokio::test]
async fn owner_message_forget_withdraws_only_the_goal_that_read_its_line() {
    forget_owner_fact("owner_msg_goal", Intake::Message).await;
}

async fn forget_owner_fact(name: &str, intake: Intake) {
    use lina_core::memory::forget::{self, Scope, TargetRef};
    let db = db_init(name, &["a"]);
    let o = owner(&db).await;
    let s = store(&db, 1).await;
    let conv = open_conv(&o, "a", "app").await;
    batch!(o, "SET lina.agent_id='a'");
    for (uid, title) in [("a:one", "Shipment"), ("a:two", "Payday")] {
        let (_, msg, _) = crate::forget::insert_turn_msg(
            &o,
            conv,
            "a",
            "complete",
            uid,
            Some("person:owner"),
            title,
        )
        .await;
        let id: i64 = q1!(
            o,
            "SELECT memory.add_line(memory.page_for('organization','Acme','{}',false,true),NULL,current_date,$1,ARRAY[$2::bigint])",
            title,
            msg
        );
        close_goal_with_source(&o, title, id).await;
    }
    let target = if intake == Intake::Message {
        TargetRef::Message("a:one".into())
    } else {
        TargetRef::Line(q1!(
            o,
            "SELECT line_id FROM memory.lines WHERE text='Shipment'"
        ))
    };
    let (turn, _, _) = crate::forget::insert_turn_msg(
        &o,
        conv,
        "a",
        "running",
        "a:remove",
        Some("person:owner"),
        &format!("Forget {}.", target.display()),
    )
    .await;
    forget::run(&s, None, &AgentId::new("a"), turn, &[target], Scope::Item)
        .await
        .unwrap();
    assert_eq!(
        cnt!(o, "learning.evidence WHERE summary LIKE '%Shipment%'"),
        0
    );
    assert_eq!(
        cnt!(o, "learning.evidence WHERE summary LIKE '%Payday%'"),
        1
    );
    assert_eq!(cnt!(o, "memory.reads WHERE cardinality(line_spans)=0"), 1);
    assert_eq!(cnt!(o, "goals.goals WHERE state='done'"), 2);
}
