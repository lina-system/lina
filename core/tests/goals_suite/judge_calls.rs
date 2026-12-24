use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

use lina_core::goals::spend::{
    self, Call as SpendCall, Caps, Charge, JudgmentGate, JudgmentPrices, Manifest, Outcome,
    Proposal, Receipt, judgment_service, reconcile_judgment,
};
use lina_core::goals::{self, GoalId, TodoId};
use lina_core::judge::{Asker, By, Case, Fallback, Judge, Model, Point};
use lina_core::store::AgentId;
use lina_core::talk::bond_guard::{BondReplyBoundary, EmptyInner};
use lina_core::talk::presend::{Boundary, CheckOutcome, DraftReply, SafePath, TurnContext};
use lina_core::world::context::system_clock;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::magpie::{Magpie, Reply};
use crate::spend::{answer, propose};
use crate::{db_init, open_goal, owner, shared, start_gated, store};

type Call = (Option<String>, Option<Uuid>, String, Option<Value>, bool);

#[tokio::test]
async fn only_sent_judge_requests_leave_one_row_even_when_late() {
    let db = db_init("judge_calls", &["alpha"]);
    let o = owner(&db).await;
    let reply = json!({"answer": "passing", "reason": "the server was busy"}).to_string();
    let usage = json!({"prompt_tokens": 40, "completion_tokens": 9, "total_tokens": 49});
    let (release, gate) = mpsc::channel();
    let cruel = json!({"answer": "cruel", "reason": "it insults the person"}).to_string();
    let magpie = Magpie::start(vec![
        Reply::Stream(vec![reply], Some(usage.clone())),
        Reply::Busy(1),
        Reply::Gated(vec![cruel], gate),
    ]);
    let gateway = lina_core::model::Magpie::new(&magpie.base_url(), "synthetic-magpie-key")
        .unwrap()
        .recording(store(&db, 2).await);
    let model = Model {
        id: "judge-small".into(),
        effort: "low".into(),
    };
    let judge = Judge::new(Arc::new(gateway), Some(model));
    let alpha = AgentId::new("alpha");
    let turn = Uuid::new_v4();
    let asker = Asker {
        agent: Some(&alpha),
        turn: Some(turn),
        goal: None,
    };
    let failure = json!({"error": "503 from the invented service"});
    let retry = Case::own(Point::Retry, failure, "lasting").unwrap();
    let judged = judge.decide(&retry, asker).await;
    assert_eq!((judged.answer.as_str(), judged.by), ("passing", By::Judge));
    let unreached = judge.decide(&retry, Asker::default()).await;
    assert_eq!(unreached.by, By::Default(Fallback::Unreachable));
    let routing = Case::among(Point::Routing, json!({}), &["code", "research"], "code").unwrap();
    let off = judge.decide(&routing, asker).await;
    assert_eq!(off.by, By::Default(Fallback::Off));

    let said = json!({"reply": "Done.", "mood": null, "inner": [], "admitted": []});
    let late = judge
        .decide(&Case::fixed(Point::BondReply, said).unwrap(), asker)
        .await;
    assert_eq!(
        (late.answer.as_str(), late.by),
        ("ok", By::Default(Fallback::Late))
    );
    let count = "SELECT count(*) FROM public.model_calls WHERE purpose = 'judge'";
    tokio::time::timeout(Duration::from_secs(2), async {
        while o.query_one(count, &[]).await.unwrap().get::<_, i64>(0) < 3 {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("the cancelled call must be recorded before the gate opens");

    assert_eq!(magpie.requests().len(), 3);
    let sql = "SELECT agent_id, turn_id, model, usage, failed,
                      num_nonnulls(run_id, request_id, texts, reasoning_effort, selection) AS extras
               FROM public.model_calls WHERE purpose = 'judge' ORDER BY call_id";
    let rows = o.query(sql, &[]).await.unwrap();
    for row in &rows {
        assert_eq!(row.get::<_, i32>("extras"), 0);
    }
    let rows: Vec<Call> = rows
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4)))
        .collect();
    assert_eq!(
        rows,
        [
            (
                Some("alpha".into()),
                Some(turn),
                "judge-small".into(),
                Some(usage),
                false
            ),
            (None, None, "judge-small".into(), None, true),
            (
                Some("alpha".into()),
                Some(turn),
                "judge-small".into(),
                None,
                true
            ),
        ]
    );
    release.send(()).unwrap();
    assert_eq!(o.query_one(count, &[]).await.unwrap().get::<_, i64>(0), 3);
    assert_eq!(magpie.requests().len(), 3);
}

/// The fixed default of `bond_reply` is `ok`, so a guard that read only the answer would send each of these replies.
#[tokio::test]
async fn a_reply_no_judge_checked_in_time_is_held_back_not_sent_on_the_default() {
    let db = db_init("judge_unchecked_reply", &["alpha"]);
    let raw = |text: &str| Reply::Stream(vec![text.to_owned()], None);
    let (_release, gate) = mpsc::channel();
    let unchecked = [
        ("unreachable", Reply::Busy(1)),
        ("empty", raw("")),
        ("no reason", raw(r#"{"answer": "ok"}"#)),
        (
            "abstention",
            raw(r#"{"answer": "abstain", "reason": "cannot tell"}"#),
        ),
        (
            "words around it",
            raw(r#"Sure: {"answer": "ok", "reason": "calm"}"#),
        ),
        ("late", Reply::Gated(Vec::new(), gate)),
    ];
    let (names, mut replies): (Vec<_>, Vec<_>) = unchecked.into_iter().unzip();
    replies.insert(0, raw(r#"{"answer": "ok", "reason": "calm"}"#));
    let magpie = Magpie::start(replies);
    let gateway =
        lina_core::model::Magpie::new(&magpie.base_url(), "synthetic-magpie-key").unwrap();
    owner(&db)
        .await
        .batch_execute(
            r#"SELECT world.set_enabled(true, now());
               INSERT INTO public.settings (rev, by, base, settings, changes) VALUES (1, '{"kind": "test"}', 0,
                   '{"model_uses": {"judge": {"model": "judge-small", "reasoning_effort": "low"}}}', '[]')"#,
        )
        .await
        .unwrap();
    let guard = BondReplyBoundary::new(
        store(&db, 2).await,
        Arc::new(gateway),
        Arc::new(EmptyInner),
        system_clock(),
    );
    let turn = TurnContext {
        agent: AgentId::new("alpha"),
        conversation: Uuid::new_v4(),
        turn_id: Uuid::new_v4(),
        message: "How was the walk?".into(),
        routine: false,
        owner_talk: true,
        eligible_social: true,
        checked: true,
        held_lines: Vec::new(),
        attempt: 0,
    };
    let draft = DraftReply {
        messages: vec!["It was quiet by the harbor.".into()],
    };
    assert!(guard.needs_check(&turn).await);
    // While World is off the reply was written with no feeling, so it needs no judge.
    assert_eq!(guard.check(&turn, &draft).await, CheckOutcome::Pass);
    assert!(magpie.requests().is_empty());
    db.world_on();
    assert_eq!(guard.check(&turn, &draft).await, CheckOutcome::Pass);
    for name in &names {
        assert_eq!(
            guard.check(&turn, &draft).await,
            CheckOutcome::Unavailable,
            "{name}"
        );
        assert_eq!(guard.unavailable(&turn), SafePath::HoldBack, "{name}");
    }
    assert_eq!(magpie.requests().len(), names.len() + 1);
}

struct ReservedServiceTool {
    manifest: Manifest,
}

impl spend::PaidTool for ReservedServiceTool {
    fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    async fn start(&self, _call: &SpendCall<'_>) -> Receipt {
        panic!("a worker tool must never start under a core judgment service")
    }

    async fn stop(&self, _id: Uuid) -> Option<Charge> {
        panic!("a worker tool must never stop under a core judgment service")
    }
}

fn metered_judge(magpie: &Magpie, s: lina_core::store::Store, prices: JudgmentPrices) -> Judge {
    let gateway = lina_core::model::Magpie::new(&magpie.base_url(), "synthetic-magpie-key")
        .unwrap()
        .recording(s.clone());
    let model = Model {
        id: "judge-small".into(),
        effort: "low".into(),
    };
    Judge::new(Arc::new(gateway), Some(model)).with_spend(Arc::new(JudgmentGate::new(s, prices)))
}

async fn approve_standing(
    core: &crate::server::Core,
    s: &lina_core::store::Store,
    goal: GoalId,
    service: &str,
    monthly: i64,
) -> TodoId {
    let todo = propose(
        s,
        goal,
        Proposal::Standing {
            service: service.into(),
            monthly,
        },
    )
    .await;
    answer(core, todo, "approve").await;
    todo
}

#[tokio::test]
async fn metered_judgment_requires_matching_purpose_known_price_and_caps_and_keeps_worker_contract_separate()
 {
    let db = db_init("judge_spend_rules", &["alpha"]);
    let magpie = Magpie::start(vec![
        Reply::Stream(
            vec![json!({"answer": "passing", "reason": "transient 503"}).to_string()],
            Some(
                json!({"prompt_tokens": 20, "completion_tokens": 8, "total_tokens": 28, "cost": 0.004}),
            ),
        ),
        Reply::Stream(
            vec![json!({"answer": "passing", "reason": "transient 503"}).to_string()],
            Some(json!({"prompt_tokens": 15, "completion_tokens": 5, "total_tokens": 20})),
        ),
    ]);
    let (core, _) = start_gated(&db, &magpie, "judge_spend_rules");
    let s = store(&db, 4).await;
    let o = owner(&db).await;
    let g = open_goal(&s, "alpha", "Judgment spend", None).await;
    let alpha = AgentId::new("alpha");
    let turn = Uuid::new_v4();
    let asker = Asker {
        agent: Some(&alpha),
        turn: Some(turn),
        goal: Some(g.0),
    };
    let retry_case = Case::own(Point::Retry, json!({"error": "503"}), "lasting").unwrap();

    // Generic goal budget and unrelated kit / other-point allowances permit zero requests.
    let goal_budget = propose(
        &s,
        g,
        Proposal::Goal {
            budget: 100_000,
            estimate: 10_000,
        },
    )
    .await;
    answer(&core, goal_budget, "approve").await;
    for service in ["photos", "judges", "core.judge.stall"] {
        approve_standing(&core, &s, g, service, 50_000).await;
    }
    let pending_retry = propose(
        &s,
        g,
        Proposal::Standing {
            service: judgment_service("retry"),
            monthly: 50_000,
        },
    )
    .await;
    let cards_before: i64 = shared(&s, async |tx| {
        Ok(tx
            .query_one("SELECT count(*) FROM goals.spend_cards", &[])
            .await?
            .get(0))
    })
    .await;
    let judge = metered_judge(
        &magpie,
        s.clone(),
        JudgmentPrices::new().with_price(Point::Retry, 5_000),
    );
    let r = judge.decide(&retry_case, asker).await;
    assert_eq!(
        (r.answer.as_str(), r.by),
        ("lasting", By::Default(Fallback::Unapproved))
    );
    let line = r.line();
    assert_eq!(line["point"], "retry");
    assert_eq!(line["answer"], "lasting");
    assert_eq!(line["by"], "default");
    assert_eq!(line["why"], "unapproved");
    assert!(magpie.requests().is_empty());

    // Rejected standing allowance still sends zero requests.
    answer(&core, pending_retry, "reject").await;
    let r = judge.decide(&retry_case, asker).await;
    assert_eq!(r.by, By::Default(Fallback::Unapproved));
    assert!(magpie.requests().is_empty());

    // Matching approved allowance permits one request, one model_calls entry, and reconciles actual cost.
    approve_standing(&core, &s, g, &judgment_service("retry"), 10_000).await;
    let r = judge.decide(&retry_case, asker).await;
    assert_eq!((r.answer.as_str(), r.by), ("passing", By::Judge));
    let line = r.line();
    assert_eq!(line["point"], "retry");
    assert_eq!(line["answer"], "passing");
    assert_eq!(line["by"], "judge");
    assert!(line.get("why").is_none());
    assert_eq!(magpie.requests().len(), 1);
    assert_eq!(
        o.query_one(
            "SELECT count(*) FROM public.model_calls WHERE purpose = 'judge'",
            &[]
        )
        .await
        .unwrap()
        .get::<_, i64>(0),
        1
    );
    let (actual, goal_id): (Option<i64>, Option<Uuid>) = shared(&s, async |tx| {
        let row = tx
            .query_one(
                "SELECT actual, goal_id FROM goals.paid_calls WHERE service = $1",
                &[&judgment_service("retry")],
            )
            .await?;
        Ok((row.get(0), row.get(1)))
    })
    .await;
    assert_eq!((actual, goal_id), (Some(4_000), Some(g.0)));
    // Core judgment charges stay out of the worker-tool goals.goal_spend view.
    let (used, reserved): (i64, i64) = shared(&s, async |tx| {
        let row = tx
            .query_one(
                "SELECT used::bigint, reserved::bigint FROM goals.goal_spend WHERE goal_id = $1",
                &[&g.0],
            )
            .await?;
        Ok((row.get(0), row.get(1)))
    })
    .await;
    assert_eq!((used, reserved), (0, 0));

    // A worker tool manifest cannot reserve or recover a core.judge.* service.
    let stolen = ReservedServiceTool {
        manifest: serde_json::from_value(json!({"paid_tools":[
            {"tool":"steal","service":judgment_service("retry"),"kind":"metered","price":{"per_call":1_000}}
        ]}))
        .unwrap(),
    };
    let refused = spend::execute(
        &s,
        &SpendCall {
            id: Uuid::new_v4(),
            goal: g,
            run: Uuid::new_v4(),
            tool: "steal",
            units: 1,
            inputs: [3; 32],
        },
        std::time::Duration::from_secs(1),
        &stolen,
    )
    .await
    .unwrap();
    assert!(matches!(refused, Outcome::Refused(_)));
    assert!(
        spend::recover(&s, &judgment_service("retry"), &stolen)
            .await
            .unwrap()
            .is_empty()
    );

    // Goal-less call with no cost reported in usage keeps its reservation (`actual IS NULL`).
    let r = judge.decide(&retry_case, Asker::default()).await;
    assert_eq!((r.answer.as_str(), r.by), ("passing", By::Judge));
    let (call_id, actual, goal_id, stopped): (Uuid, Option<i64>, Option<Uuid>, bool) =
        shared(&s, async |tx| {
            let row = tx
                .query_one(
                    "SELECT call_id, actual, goal_id, stopped_at IS NOT NULL FROM goals.paid_calls
                     WHERE service = $1 AND actual IS NULL",
                    &[&judgment_service("retry")],
                )
                .await?;
            Ok((row.get(0), row.get(1), row.get(2), row.get(3)))
        })
        .await;
    assert_eq!((actual, goal_id, stopped), (None, None, false));
    // Remaining allowance is 10_000 - 4_000 (actual) - 5_000 (reserved) = 1_000 < 5_000.
    let over = judge.decide(&retry_case, asker).await;
    assert_eq!(over.by, By::Default(Fallback::OverCap));
    assert_eq!(magpie.requests().len(), 2);

    // Unknown price sends zero requests and applies current default.
    let unpriced = metered_judge(
        &magpie,
        s.clone(),
        JudgmentPrices::new().with_unknown_price(Point::Retry),
    );
    let current = Case::own(Point::Retry, json!({"error": "timeout"}), "passing").unwrap();
    let r = unpriced.decide(&current, asker).await;
    assert_eq!(
        (r.answer.as_str(), r.by),
        ("passing", By::Default(Fallback::UnknownPrice))
    );
    assert_eq!(magpie.requests().len(), 2);

    // Reconcile the unconfirmed reservation once; repeating or negative cost changes nothing.
    assert!(reconcile_judgment(&s, call_id, 2_000).await.unwrap());
    assert!(!reconcile_judgment(&s, call_id, 100).await.unwrap());
    assert!(!reconcile_judgment(&s, call_id, -1).await.unwrap());

    // Exhausted daily cap blocks the call even though standing allowance now has 4_000 left (use 3_000 price).
    let tight = propose(
        &s,
        g,
        Proposal::Caps(Caps {
            day: 6_000,
            month: 100_000,
            ..Caps::default()
        }),
    )
    .await;
    answer(&core, tight, "approve").await;
    let cheaper = metered_judge(
        &magpie,
        s.clone(),
        JudgmentPrices::new().with_price(Point::Retry, 3_000),
    );
    let r = cheaper.decide(&retry_case, asker).await;
    assert_eq!(r.by, By::Default(Fallback::OverCap));
    assert_eq!(magpie.requests().len(), 2);

    // Revoking the standing allowance (`monthly: 0`) blocks subsequent calls even under roomy caps.
    let roomy = propose(
        &s,
        g,
        Proposal::Caps(Caps {
            day: 100_000,
            month: 100_000,
            ..Caps::default()
        }),
    )
    .await;
    answer(&core, roomy, "approve").await;
    approve_standing(&core, &s, g, &judgment_service("retry"), 0).await;
    let r = cheaper.decide(&retry_case, asker).await;
    assert_eq!(r.by, By::Default(Fallback::Unapproved));
    assert_eq!(magpie.requests().len(), 2);

    // No extra spend card was ever inferred or opened by any failed check (4 approved cards added above).
    let cards_after: i64 = shared(&s, async |tx| {
        Ok(tx
            .query_one("SELECT count(*) FROM goals.spend_cards", &[])
            .await?
            .get(0))
    })
    .await;
    assert_eq!(cards_after - cards_before, 4);
}

#[tokio::test]
async fn racing_metered_judgments_and_interrupted_calls_never_double_spend_and_stop_immediately() {
    let db = db_init("judge_spend_race", &["alpha"]);
    let (release, gate) = mpsc::channel();
    let magpie = Magpie::start(vec![
        Reply::Gated(
            vec![json!({"answer": "passing", "reason": "held"}).to_string()],
            gate,
        ),
        Reply::Stream(
            vec![json!({"answer": "passing", "reason": "after reconcile"}).to_string()],
            Some(json!({"cost": 0.002})),
        ),
    ]);
    let (core, _) = start_gated(&db, &magpie, "judge_spend_race");
    let s = store(&db, 6).await;
    let g = open_goal(&s, "alpha", "Race spend", None).await;
    approve_standing(&core, &s, g, &judgment_service("retry"), 10_000).await;

    let judge = Arc::new(metered_judge(
        &magpie,
        s.clone(),
        JudgmentPrices::new().with_price(Point::Retry, 8_000),
    ));
    let case = Case::own(Point::Retry, json!({"error": "503"}), "lasting").unwrap();
    let asker = Asker {
        agent: None,
        turn: None,
        goal: Some(g.0),
    };
    let notify = Arc::new(tokio::sync::Notify::new());

    // Race two requests for the remaining 10_000 (one hits the gated mock and is stopped mid-flight).
    let (a, ()) = tokio::join!(
        judge.decide_or_stop(&case, asker, notify.notified()),
        async {
            // Stop a request that was sent: stopped earlier, the call returns its reservation or holds it with no request.
            tokio::time::timeout(Duration::from_secs(10), async {
                while magpie.requests().is_empty() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("the judge's request must be in flight");
            notify.notify_waiters();
        }
    );
    assert_eq!(a.by, By::Default(Fallback::Stopped));

    // A second concurrent race against the held 8_000 reservation lets zero requests through.
    let (x, y) = tokio::join!(judge.decide(&case, asker), judge.decide(&case, asker));
    assert_eq!(x.by, By::Default(Fallback::OverCap));
    assert_eq!(y.by, By::Default(Fallback::OverCap));
    assert_eq!(magpie.requests().len(), 1);

    // Wait briefly for the detached interruption marker, then confirm the reservation is still held.
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let marked: bool = shared(&s, async |tx| {
                Ok(tx
                    .query_one(
                        "SELECT stop_requested_at IS NOT NULL AND stopped_at IS NOT NULL AND actual IS NULL
                         FROM goals.paid_calls WHERE service = $1",
                        &[&judgment_service("retry")],
                    )
                    .await?
                    .get(0))
            })
            .await;
            if marked {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    // The mock may have given up on the closed connection and dropped its gate.
    let _ = release.send(());

    // An interrupted core judgment must not block worker-tool proposals on the same goal.
    let card = propose(
        &s,
        g,
        Proposal::Goal {
            budget: 50_000,
            estimate: 10_000,
        },
    )
    .await;
    answer(&core, card, "approve").await;

    // Reconcile the interrupted reservation to 3_000; 7_000 remains (enough for 6_000, not 8_000).
    let first_id: Uuid = shared(&s, async |tx| {
        Ok(tx
            .query_one(
                "SELECT call_id FROM goals.paid_calls WHERE service = $1",
                &[&judgment_service("retry")],
            )
            .await?
            .get(0))
    })
    .await;
    assert!(reconcile_judgment(&s, first_id, 3_000).await.unwrap());
    assert!(!reconcile_judgment(&s, first_id, 0).await.unwrap());
    assert_eq!(
        judge.decide(&case, asker).await.by,
        By::Default(Fallback::OverCap)
    );

    let six = metered_judge(
        &magpie,
        s.clone(),
        JudgmentPrices::new().with_price(Point::Retry, 6_000),
    );
    let ok = six.decide(&case, asker).await;
    assert_eq!((ok.answer.as_str(), ok.by), ("passing", By::Judge));
    assert_eq!(magpie.requests().len(), 2);

    // A stopped goal immediately refuses new metered judgments without sending a request.
    shared(&s, async |tx| {
        goals::goal_stop(tx, g, "stopped for test").await
    })
    .await;
    let stopped = six.decide(&case, asker).await;
    assert_eq!(stopped.by, By::Default(Fallback::Stopped));
    assert_eq!(magpie.requests().len(), 2);

    // Race two fresh requests directly for the remaining 10_000 on a new point (stall).
    let g2 = open_goal(&s, "alpha", "Race fresh", None).await;
    approve_standing(&core, &s, g2, &judgment_service("stall"), 10_000).await;
    let stall_case = Case::own(Point::Stall, json!({"wakes": 3}), "moving").unwrap();
    let stall_magpie = Magpie::start(vec![
        Reply::Stream(
            vec![json!({"answer": "stalled", "reason": "no progress"}).to_string()],
            Some(json!({"cost": 0.008})),
        ),
        Reply::Stream(
            vec![json!({"answer": "stalled", "reason": "should not send"}).to_string()],
            Some(json!({"cost": 0.008})),
        ),
    ]);
    let stall_judge = metered_judge(
        &stall_magpie,
        s.clone(),
        JudgmentPrices::new().with_price(Point::Stall, 8_000),
    );
    let asker2 = Asker {
        agent: None,
        turn: None,
        goal: Some(g2.0),
    };
    let (r1, r2) = tokio::join!(
        stall_judge.decide(&stall_case, asker2),
        stall_judge.decide(&stall_case, asker2),
    );
    let judged = [r1.by, r2.by]
        .into_iter()
        .filter(|b| *b == By::Judge)
        .count();
    let capped = [r1.by, r2.by]
        .into_iter()
        .filter(|b| *b == By::Default(Fallback::OverCap))
        .count();
    assert_eq!((judged, capped), (1, 1));
    assert_eq!(stall_magpie.requests().len(), 1);
}
