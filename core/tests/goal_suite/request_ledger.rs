use std::time::{Duration, SystemTime, UNIX_EPOCH};

use lina_core::goals::ledger::{
    self, BlockerKind, EndBy, EndReason, EvidenceRecorded, FailureOutcome, LedgerState,
    MAX_NO_PROGRESS_FAILURES, NewGoalRequest, NewOwnerRequest, RequestOrigin, RequestStatus,
};
use lina_core::intake::{self, AcceptMode, IntakeConfig, IntakeRequest, Route, Source};
use serde_json::json;

use crate::common::*;

async fn queue_and_prove(
    s: &Store,
    machine: MachineId,
    task: TaskId,
    brief: &str,
    at: SystemTime,
) -> RunId {
    let cl = shared(s, async |tx| {
        let new = NewRun {
            brief,
            started_by: StartedBy::Plan,
            tool: None,
        };
        goals::run_queue(tx, task, new).await?;
        Ok(goals::run_claim(
            tx,
            machine,
            &["claude".into()],
            &[],
            Duration::from_secs(600),
        )
        .await?
        .unwrap())
    })
    .await;
    assert_eq!(cl.task, task, "expected FIFO claim for task {}", task.0);
    let report = "result: done\nstands: Verified.\nnext: Done.";
    assert!(
        shared(s, async |tx| {
            goals::run_end_at(
                tx,
                cl.run,
                cl.claim,
                End {
                    cause: "exit",
                    exit_code: Some(0),
                    result: Some(report),
                    head: None,
                },
                at,
            )
            .await
        })
        .await
    );
    let after_window = at + goals::REVIEW_WINDOW;
    goals::verify::one_at(s, &std::env::temp_dir(), cl.run, None, after_window)
        .await
        .unwrap();
    assert!(
        shared(s, async |tx| {
            goals::run_verdict_at(
                tx,
                cl.run,
                &alpha(),
                goals::Verdict::Accepted,
                "Checked",
                after_window,
            )
            .await
        })
        .await
    );
    cl.run
}

#[tokio::test]
async fn owner_request_spans_direct_answer_and_started_goal_and_recovers_open_first() {
    let (db, s) = store("ledger_owner_recovery").await;
    let (g_late, _) = reviewed_goal(&s, "Existing goal").await;
    let (g_open, conv_open, _) = open_goal(&s, "alpha", "Linked goal", "Ship report", &[]).await;

    let (closed_entry, open_entry) = shared(&s, async |tx| {
        let direct = ledger::record_owner_request(
            tx,
            NewOwnerRequest {
                request_key: "owner-direct-1",
                agent: &alpha(),
                intake_decision_id: None,
                conversation_id: Some(conv_open),
                turn_id: None,
                owner_message_id: Some(11),
                summary: "Explain status and start report goal",
                next_action: "answer directly then start report goal",
            },
        )
        .await?;
        let replayed = ledger::record_owner_request(
            tx,
            NewOwnerRequest {
                request_key: "owner-direct-1",
                agent: &alpha(),
                intake_decision_id: None,
                conversation_id: Some(conv_open),
                turn_id: None,
                owner_message_id: Some(11),
                summary: "Duplicate replay",
                next_action: "should not overwrite",
            },
        )
        .await?;
        assert_eq!(replayed.ledger_id, direct.ledger_id);
        let answer_turn = Uuid::new_v4();
        assert!(
            ledger::record_direct_answer(
                tx,
                direct.ledger_id,
                Some(answer_turn),
                "Current draft is ready for review.",
                Some("follow goal after direct answer"),
                false,
            )
            .await?
        );
        ledger::link_goal(
            tx,
            direct.ledger_id,
            g_open,
            Some("plan initial tasks for report goal"),
        )
        .await?;
        let spanning = ledger::get_owner_request(tx, direct.ledger_id)
            .await?
            .unwrap();
        assert_eq!(spanning.answer_turn_id, Some(answer_turn));
        assert_eq!(
            spanning.answer_text.as_deref(),
            Some("Current draft is ready for review.")
        );
        assert_eq!(spanning.goal_ids, vec![g_open.0]);
        assert_eq!(
            spanning.next_action.as_deref(),
            Some("plan initial tasks for report goal")
        );
        assert_eq!(spanning.state, LedgerState::Open);

        let done_item = ledger::record_owner_request(
            tx,
            NewOwnerRequest {
                request_key: "owner-done-1",
                agent: &alpha(),
                intake_decision_id: None,
                conversation_id: Some(conv_open),
                turn_id: None,
                owner_message_id: Some(12),
                summary: "Quick lookup",
                next_action: "reply directly",
            },
        )
        .await?;
        assert!(
            ledger::record_direct_answer(
                tx,
                done_item.ledger_id,
                Some(Uuid::new_v4()),
                "Three vendors match.",
                None,
                true,
            )
            .await?
        );
        let done_item = ledger::get_owner_request(tx, done_item.ledger_id)
            .await?
            .unwrap();
        assert_eq!(done_item.state, LedgerState::Done);
        assert_eq!(done_item.result.as_deref(), Some("Three vendors match."));
        assert_eq!(done_item.end_reason, Some(EndReason::Completed));
        Ok((done_item, spanning))
    })
    .await;

    // Intake owner request automatically creates one ledger item linked to its opened goal.
    let mut cfg = IntakeConfig::default();
    cfg.accept_mode.insert("owner".into(), AcceptMode::Auto);
    let decision = intake::receive(
        &s,
        &IntakeRequest {
            request_key: "intake-owner-ledger-1".into(),
            agent: "alpha".into(),
            source: Source::Owner,
            sender: "owner".into(),
            text: "Prepare Q4 board packet".into(),
            outside: None,
            reply_to: None,
            thread_key: None,
            is_bot: false,
            kind: None,
            size: None,
        },
        &cfg,
    )
    .await
    .unwrap();
    assert_eq!(decision.route, Route::Pass);
    let intake_item = shared(&s, async |tx| {
        ledger::find_by_request_key(tx, "intake-owner-ledger-1").await
    })
    .await
    .unwrap();
    assert_eq!(intake_item.intake_decision_id, Some(decision.decision_id));
    assert_eq!(
        intake_item.next_action.as_deref(),
        Some("answer owner request")
    );

    // Simulate restart by reconnecting a fresh Store pool and reading open items first.
    let restarted = Store::connect(&db.app_dsn(), 2).await.unwrap();
    let recovered = shared(&restarted, async |tx| {
        ledger::open_items_for_recovery(tx, Some(&alpha())).await
    })
    .await;
    assert!(
        recovered
            .iter()
            .all(|e| e.ledger_id != closed_entry.ledger_id)
    );
    assert_eq!(recovered[0].ledger_id, open_entry.ledger_id);
    assert_eq!(
        recovered[0].next_action.as_deref(),
        Some("plan initial tasks for report goal")
    );
    assert_ne!(g_late, g_open);

    // Goal driver startup prioritizes the open-ledger goal (first admitted turn) and includes its
    // next action in that goal's digest, even if the two concurrent model calls finish out of order.
    let m = keyed(vec![
        ("goal", text("Reading next action.")),
        ("goal", text("Reading next action.")),
    ]);
    let _core = driver(&db, &m);
    wait_asked(&m, "goal", 2).await;
    let first_conv: Uuid = sq1(
        &restarted,
        "alpha",
        "SELECT conversation_id FROM talk.turns WHERE conversation_id IN (SELECT conversation_id FROM goals.goals WHERE goal_id = ANY($1)) ORDER BY created_at LIMIT 1",
        &[&vec![g_late.0, g_open.0]],
    )
    .await;
    assert_eq!(first_conv, conv_open);
    let open_digest = (0..2)
        .map(|i| digest(&m, i))
        .find(|d| d.contains("Goal: Linked goal"))
        .expect("linked goal wake digest missing");
    assert_contains_all(
        &open_digest,
        &[
            "Request ledger:",
            "Explain status and start report goal",
            "plan initial tasks for report goal",
        ],
    );
}

#[tokio::test]
async fn lead_view_lists_owned_runs_with_last_report_time_unaffected_by_verify() {
    let (db, s) = store_agents("ledger_lead_runs", &["alpha", "beta"]).await;
    let (machine, _) = invite_join(&s, "box").await;
    let (g_alpha, _, t_alpha) = open_goal(
        &s,
        "alpha",
        "Alpha work",
        "Run alpha task",
        &[new_task("Alpha task", other())],
    )
    .await;
    let (_, _, t_beta) = open_goal(
        &s,
        "beta",
        "Beta work",
        "Run beta task",
        &[new_task("Beta task", other())],
    )
    .await;

    let report_at = UNIX_EPOCH + Duration::from_secs(1_800_000_000);
    let r_alpha = queue_and_prove(&s, machine, t_alpha[0], "alpha brief", report_at).await;
    let _r_beta = queue_and_prove(&s, machine, t_beta[0], "beta brief", report_at).await;

    let alpha_runs = shared(&s, async |tx| ledger::lead_runs(tx, &alpha()).await).await;
    assert_eq!(alpha_runs.len(), 1);
    assert_eq!(alpha_runs[0].run_id, r_alpha.0);
    assert_eq!(alpha_runs[0].goal_id, g_alpha.0);
    let got_secs = alpha_runs[0]
        .last_report_at
        .unwrap()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    assert_eq!(got_secs, 1_800_000_000);

    // HTTP goal item view exposes the same last_report_at on task.runs.
    let m = keyed(vec![
        ("app", call("work_list", json!({}))),
        ("app", text("Listed.")),
    ]);
    let core = driver(&db, &m);
    let got_item = item(&core, t_alpha[0].0).await;
    assert_eq!(got_item["task"]["runs"][0]["last_report_at"], 1_800_000_000);

    // Lead's `work_list` tool lists only its owned runs with ISO last_report_at.
    talk(&core, "Show my work").await;
    wait_asked(&m, "app", 2).await;
    let tool_out = tool_results(&asked(&m, "app")[1])[0].clone();
    let runs = tool_out["runs"].as_array().unwrap();
    assert_eq!(runs.len(), 1, "{tool_out}");
    assert_eq!(runs[0]["run_id"], r_alpha.0.to_string());
    let expected_rfc = chrono::DateTime::<chrono::Utc>::from(report_at)
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    assert_eq!(
        runs[0]["last_report_at"].as_str(),
        Some(expected_rfc.as_str())
    );
}

#[tokio::test]
async fn goal_end_compares_omitted_withdrawn_replaced_and_independent_across_restart() {
    let (db, s) = store("ledger_four_cases").await;
    let (machine, _) = invite_join(&s, "box").await;
    let tasks = [
        new_task("Withdrawn chart", other()),
        new_task("Table draft", other()),
        new_task("Independent summary", other()),
    ];
    let (goal, _, ids) = open_goal(&s, "alpha", "Quarterly packet", "All four cases", &tasks).await;
    let (t_withdrawn, t_old_table, t_indep) = (ids[0], ids[1], ids[2]);

    // Register all four request shapes: omitted (no task), withdrawn, replaced (old success), independent.
    let req_omitted_id = shared(&s, async |tx| {
        let omitted = ledger::register_request(
            tx,
            goal,
            NewGoalRequest {
                ledger_id: None,
                req_key: "appendix",
                origin: RequestOrigin::Initial,
                summary: "Include risk appendix",
                task_id: None,
                owner_message_id: Some(100),
                next_action: Some("add appendix task"),
            },
        )
        .await?;
        ledger::register_request(
            tx,
            goal,
            NewGoalRequest {
                ledger_id: None,
                req_key: "chart",
                origin: RequestOrigin::Initial,
                summary: "Include chart",
                task_id: Some(t_withdrawn),
                owner_message_id: Some(100),
                next_action: None,
            },
        )
        .await?;
        ledger::register_request(
            tx,
            goal,
            NewGoalRequest {
                ledger_id: None,
                req_key: "table",
                origin: RequestOrigin::Initial,
                summary: "Include oak+pine table",
                task_id: Some(t_old_table),
                owner_message_id: Some(100),
                next_action: None,
            },
        )
        .await?;
        ledger::register_request(
            tx,
            goal,
            NewGoalRequest {
                ledger_id: None,
                req_key: "summary",
                origin: RequestOrigin::Independent,
                summary: "Write executive summary",
                task_id: Some(t_indep),
                owner_message_id: Some(100),
                next_action: None,
            },
        )
        .await?;
        Ok(omitted.request_id)
    })
    .await;

    let t0 = UNIX_EPOCH + Duration::from_secs(1_800_000_000);
    let old_run = queue_and_prove(&s, machine, t_old_table, "old table", t0).await;
    let _indep_run = queue_and_prove(&s, machine, t_indep, "summary", t0).await;

    // Directly withdraw "chart" as the person and drop its task without replacement.
    shared(&s, async |tx| {
        assert!(ledger::withdraw_request(tx, goal, "chart", 101, "No longer needed").await?);
        goals::plan_change(tx, goal, &[], &[(t_withdrawn, "owner withdrew chart")]).await?;
        Ok(())
    })
    .await;

    // Replace "table" with a new task — old evidence must become invalid while independent stays valid.
    let t_new_table = shared(&s, async |tx| {
        let added =
            goals::plan_change(tx, goal, &[new_task("Table revised", other())], &[]).await?;
        let new_req = ledger::replace_request(
            tx,
            goal,
            "table",
            "Include oak-only table",
            Some(added[0]),
            Some(102),
            Some("verify oak-only table"),
        )
        .await?
        .unwrap();
        assert_eq!(new_req.version, 2);
        Ok(added[0])
    })
    .await;

    // Restart store pool and check end gate.
    let restarted = Store::connect(&db.app_dsn(), 2).await.unwrap();
    let (cmp, late_ev, closed_early) = shared(&restarted, async |tx| {
        let cmp = ledger::compare_for_end(tx, goal).await?;
        let late_ev =
            ledger::record_request_evidence(tx, goal, "table", old_run, "run:old-success").await?;
        let closed_early = goals::goal_done(tx, goal, Some("Premature"), &[], &[]).await?;
        Ok((cmp, late_ev, closed_early))
    })
    .await;
    assert!(!cmp.ready);
    assert!(!closed_early);
    assert_eq!(late_ev, EvidenceRecorded::WrongTask);
    assert_eq!(cmp.withdrawn, vec!["chart"]);
    assert_eq!(cmp.kept_independent, vec!["summary"]);
    assert_eq!(cmp.invalidated, vec!["table@1"]);
    assert_eq!(
        cmp.gaps
            .iter()
            .map(|g| (g.req_key.as_str(), g.reason.as_str()))
            .collect::<Vec<_>>(),
        vec![
            ("appendix", "omitted_from_initial_plan"),
            ("table", "unverified"),
        ]
    );

    // Fulfill the omitted request and the replacement version; old success stays invalidated.
    let t_appendix = shared(&restarted, async |tx| {
        let added =
            goals::plan_change(tx, goal, &[new_task("Risk appendix", other())], &[]).await?;
        assert!(ledger::bind_task(tx, req_omitted_id, added[0], None).await?);
        Ok(added[0])
    })
    .await;
    queue_and_prove(
        &restarted,
        machine,
        t_new_table,
        "new table",
        t0 + Duration::from_secs(60),
    )
    .await;
    queue_and_prove(
        &restarted,
        machine,
        t_appendix,
        "appendix",
        t0 + Duration::from_secs(120),
    )
    .await;

    let (final_cmp, closed, reqs) = shared(&restarted, async |tx| {
        let final_cmp = ledger::compare_for_end(tx, goal).await?;
        let closed =
            goals::goal_done(tx, goal, Some("Delivered all current items."), &[], &[]).await?;
        let reqs = ledger::requests_for_goal(tx, goal).await?;
        Ok((final_cmp, closed, reqs))
    })
    .await;
    assert!(final_cmp.ready, "{final_cmp:?}");
    assert!(closed);
    assert_eq!(final_cmp.withdrawn, vec!["chart"]);
    assert_eq!(final_cmp.kept_independent, vec!["summary"]);
    assert_eq!(final_cmp.invalidated, vec!["table@1"]);
    let old_v1 = reqs
        .iter()
        .find(|r| r.req_key == "table" && r.version == 1)
        .unwrap();
    assert_eq!(old_v1.status, RequestStatus::Replaced);
    assert!(!old_v1.evidence_valid);
    assert_eq!(old_v1.evidence_run_id, Some(old_run.0));
}

#[tokio::test]
async fn distinct_closure_reasons_are_recorded_separately() {
    let (_db, s) = store("ledger_distinct_reasons").await;
    let tasks = [
        new_task("Withdrawn", other()),
        new_task("Access lost", other()),
        new_task("Deleted", other()),
    ];
    let (goal, _, ids) = open_goal(&s, "alpha", "Reasons test", "Four reasons", &tasks).await;

    let (withdrawn_ok, access_ok, deleted_ok, person_end_res, goal_reason, reqs) =
        shared(&s, async |tx| {
            for (key, tid) in [
                ("withdrawn", Some(ids[0])),
                ("access", Some(ids[1])),
                ("deleted", Some(ids[2])),
                ("manual", None),
            ] {
                ledger::register_request(
                    tx,
                    goal,
                    NewGoalRequest {
                        ledger_id: None,
                        req_key: key,
                        origin: RequestOrigin::Initial,
                        summary: key,
                        task_id: tid,
                        owner_message_id: Some(1),
                        next_action: None,
                    },
                )
                .await?;
            }
            let withdrawn_ok =
                ledger::withdraw_request(tx, goal, "withdrawn", 2, "owner dropped it").await?;
            let access_ok =
                ledger::mark_request_access_lost(tx, goal, "access", "403 revoked").await?;
            // Dropping withdrawn and access-lost tasks must preserve their distinct reasons;
            // dropping the third task merely records task_deleted and blocks agent close.
            goals::plan_change(
                tx,
                goal,
                &[],
                &[
                    (ids[0], "task removed after withdrawal"),
                    (ids[1], "task removed after access loss"),
                    (ids[2], "dropped by agent"),
                ],
            )
            .await?;
            let deleted_ok = !ledger::compare_for_end(tx, goal).await?.ready;
            assert!(!goals::goal_done(tx, goal, Some("nope"), &[], &[]).await?);
            let person_end_res = goals::goal_done_by_person(tx, goal).await?;
            let goal_reason: Option<String> = tx
                .query_one(
                    "SELECT end_reason FROM goals.goals WHERE goal_id = $1",
                    &[&goal.0],
                )
                .await?
                .get(0);
            let reqs = ledger::requests_for_goal(tx, goal).await?;
            Ok((
                withdrawn_ok,
                access_ok,
                deleted_ok,
                person_end_res,
                goal_reason,
                reqs,
            ))
        })
        .await;

    assert!(withdrawn_ok && access_ok && deleted_ok);
    assert_eq!(person_end_res, goals::Marked::Done);
    assert_eq!(goal_reason.as_deref(), Some("person_ended"));

    let by_key = |k: &str| reqs.iter().find(|r| r.req_key == k).unwrap();
    assert_eq!(
        by_key("withdrawn").end_reason,
        Some(EndReason::ExplicitWithdrawal)
    );
    assert_eq!(by_key("withdrawn").end_by, Some(EndBy::Person));
    assert_eq!(by_key("access").end_reason, Some(EndReason::LossOfAccess));
    assert_eq!(by_key("deleted").end_reason, Some(EndReason::TaskDeleted));
    assert_eq!(by_key("manual").end_reason, Some(EndReason::PersonEnded));
    assert_eq!(by_key("manual").end_by, Some(EndBy::Person));
}

#[tokio::test]
async fn fixed_workload_reopens_only_missing_preserves_effects_and_surfaces_blocker() {
    let (_db, s) = store("ledger_fixed_workload").await;
    let (machine, _) = invite_join(&s, "box").await;
    let tasks = [
        new_task("Completed effect", other()),
        new_task("Missing item", other()),
        new_task("Delayed target v1", other()),
        new_task("False claim item", other()),
    ];
    let (goal, conv, ids) =
        open_goal(&s, "alpha", "Fixed workload", "Run all checks", &tasks).await;
    let t0 = UNIX_EPOCH + Duration::from_secs(1_800_000_000);
    let kept_run = queue_and_prove(&s, machine, ids[0], "completed effect", t0).await;

    let (owner_ledger, delayed_v2_task) = shared(&s, async |tx| {
        let owner_ledger = ledger::record_owner_request(
            tx,
            NewOwnerRequest {
                request_key: "workload-retry-1",
                agent: &alpha(),
                intake_decision_id: None,
                conversation_id: Some(conv),
                turn_id: None,
                owner_message_id: Some(50),
                summary: "Complete 4-part workload",
                next_action: "execute workload",
            },
        )
        .await?;
        ledger::link_goal(tx, owner_ledger.ledger_id, goal, None).await?;
        for (key, origin, tid) in [
            ("done_effect", RequestOrigin::Independent, ids[0]),
            ("missing", RequestOrigin::Initial, ids[1]),
            ("delayed", RequestOrigin::Initial, ids[2]),
            ("false_claim", RequestOrigin::Initial, ids[3]),
        ] {
            ledger::register_request(
                tx,
                goal,
                NewGoalRequest {
                    ledger_id: Some(owner_ledger.ledger_id),
                    req_key: key,
                    origin,
                    summary: key,
                    task_id: Some(tid),
                    owner_message_id: Some(50),
                    next_action: None,
                },
            )
            .await?;
        }
        // Mark the completed independent effect as satisfied.
        assert_eq!(
            ledger::record_request_evidence(tx, goal, "done_effect", kept_run, "run:kept").await?,
            EvidenceRecorded::Recorded
        );
        // Delete missing task without replacement.
        goals::plan_change(tx, goal, &[], &[(ids[1], "accidentally removed")]).await?;
        // Replace delayed target before v1 finishes.
        let added =
            goals::plan_change(tx, goal, &[new_task("Delayed target v2", other())], &[]).await?;
        ledger::replace_request(tx, goal, "delayed", "v2", Some(added[0]), Some(51), None).await?;
        Ok((owner_ledger, added[0]))
    })
    .await;

    // Queue the delayed v1 run before queuing unverified false_claim so FIFO claiming picks ids[2].
    let delayed_old_run = queue_and_prove(
        &s,
        machine,
        ids[2],
        "delayed v1",
        t0 + Duration::from_secs(30),
    )
    .await;
    let delayed_check = shared(&s, async |tx| {
        ledger::record_request_evidence(tx, goal, "delayed", delayed_old_run, "run:delayed-v1")
            .await
    })
    .await;
    assert_eq!(delayed_check, EvidenceRecorded::WrongTask);

    // Queue an unverified run for false completion claim.
    let unverified_run = shared(&s, async |tx| {
        let new = NewRun {
            brief: "false claim",
            started_by: StartedBy::Plan,
            tool: None,
        };
        Ok(goals::run_queue(tx, ids[3], new).await?.unwrap())
    })
    .await;

    // False completion claim on unverified run must be refused.
    let false_claim = shared(&s, async |tx| {
        ledger::record_request_evidence(tx, goal, "false_claim", unverified_run, "TBD").await
    })
    .await;
    assert_eq!(false_claim, EvidenceRecorded::NotVerified);

    // Repeated failure without progress surfaces a real blocker instead of retrying indefinitely.
    let outcomes = shared(&s, async |tx| {
        let mut out = Vec::new();
        for _ in 0..MAX_NO_PROGRESS_FAILURES {
            out.push(
                ledger::record_failure(
                    tx,
                    owner_ledger.ledger_id,
                    "sig:timeout-same",
                    "timeout",
                    "same failure",
                )
                .await?,
            );
        }
        Ok(out)
    })
    .await;
    assert!(matches!(
        outcomes[0],
        FailureOutcome::Retry { attempts: 1, .. }
    ));
    assert!(matches!(
        outcomes[1],
        FailureOutcome::Retry { attempts: 2, .. }
    ));
    assert!(matches!(
        outcomes[2],
        FailureOutcome::Blocked {
            kind: BlockerKind::NoProgress,
            attempts: 3,
            ..
        }
    ));
    // Lost access holds only the steps that need it, so it never lifts the blocker that stops all of the goal.
    let id = owner_ledger.ledger_id;
    let access = shared(&s, async |tx| {
        ledger::record_failure(tx, id, "permission:", "permission", "denied").await
    })
    .await;
    assert_eq!(access, outcomes[2]);

    // Reopen only missing work; preserve completed independent effect.
    let reopened = shared(&s, async |tx| {
        ledger::reopen_missing_for_goal(tx, goal).await
    })
    .await;
    assert_eq!(
        reopened
            .iter()
            .map(|r| r.req_key.as_str())
            .collect::<Vec<_>>(),
        vec!["missing"]
    );
    let after = shared(&s, async |tx| ledger::requests_for_goal(tx, goal).await).await;
    let done_effect = after.iter().find(|r| r.req_key == "done_effect").unwrap();
    assert_eq!(done_effect.status, RequestStatus::Satisfied);
    assert!(done_effect.evidence_valid);
    assert_eq!(done_effect.evidence_run_id, Some(kept_run.0));
    let delayed_v2 = after
        .iter()
        .find(|r| r.req_key == "delayed" && r.version == 2)
        .unwrap();
    assert_eq!(delayed_v2.status, RequestStatus::Planned);
    assert_eq!(delayed_v2.task_id, Some(delayed_v2_task.0));
}

#[tokio::test]
async fn initial_request_and_plan_sync_block_omitted_and_deleted_then_close_owner_ledger() {
    let (_db, s) = store("ledger_prod_plan_sync").await;
    let (machine, _) = invite_join(&s, "box").await;
    let (goal, conv, _) = open_goal(&s, "alpha", "Board report", "Ship Q4 report", &[]).await;

    let owner_item = shared(&s, async |tx| {
        let entry = ledger::record_owner_request(
            tx,
            NewOwnerRequest {
                request_key: "prod-plan-sync-1",
                agent: &alpha(),
                intake_decision_id: None,
                conversation_id: Some(conv),
                turn_id: None,
                owner_message_id: Some(70),
                summary: "Ship Q4 report",
                next_action: "plan initial tasks for goal",
            },
        )
        .await?;
        ledger::link_goal(tx, entry.ledger_id, goal, None).await?;
        ledger::register_initial_goal_request(tx, goal, Some(entry.ledger_id), "Ship Q4 report")
            .await?;
        Ok(entry)
    })
    .await;

    // Closing before any task is planned is blocked as omitted_from_initial_plan.
    let (cmp_empty, closed_empty) = shared(&s, async |tx| {
        let cmp = ledger::compare_for_end(tx, goal).await?;
        let closed = goals::goal_done(tx, goal, Some("Nothing planned"), &[], &[]).await?;
        Ok((cmp, closed))
    })
    .await;
    assert!(!cmp_empty.ready);
    assert!(!closed_empty);
    assert_eq!(cmp_empty.gaps[0].req_key, "initial");
    assert_eq!(cmp_empty.gaps[0].reason, "omitted_from_initial_plan");

    // First planned task binds `initial`; second gets its own `task:<id>` request row.
    let (t1, t2) = shared(&s, async |tx| {
        let added = goals::plan_change(
            tx,
            goal,
            &[
                new_task("Draft report", other()),
                new_task("Verify numbers", other()),
            ],
            &[],
        )
        .await?;
        // Pass an owner message id to verify an owner-attributed first plan still binds `initial`.
        ledger::sync_added_task(tx, goal, added[0], "Draft report", Some(70)).await?;
        ledger::sync_added_task(tx, goal, added[1], "Verify numbers", None).await?;
        Ok((added[0], added[1]))
    })
    .await;

    // Dropping the second task without replacement blocks closure as task_deleted.
    let (cmp_dropped, closed_dropped) = shared(&s, async |tx| {
        goals::plan_change(tx, goal, &[], &[(t2, "skipped step")]).await?;
        let cmp = ledger::compare_for_end(tx, goal).await?;
        let closed = goals::goal_done(tx, goal, Some("Incomplete"), &[], &[]).await?;
        Ok((cmp, closed))
    })
    .await;
    assert!(!cmp_dropped.ready);
    assert!(!closed_dropped);
    let deleted_key = format!("task:{}", t2.0);
    let deleted_gap = cmp_dropped
        .gaps
        .iter()
        .find(|g| g.req_key == deleted_key)
        .unwrap();
    assert_eq!(deleted_gap.reason, "task_deleted");

    // Replacing the deleted task with a new version and proving both allows closure and closes the owner ledger item.
    let t3 = shared(&s, async |tx| {
        let mut replacement = new_task("Verify numbers v2", other());
        replacement.needs.replaces = Some(2);
        let added = goals::plan_change(tx, goal, &[replacement], &[]).await?;
        Ok(added[0])
    })
    .await;
    let t0 = UNIX_EPOCH + Duration::from_secs(1_800_000_000);
    queue_and_prove(&s, machine, t1, "draft", t0).await;
    queue_and_prove(&s, machine, t3, "verify v2", t0 + Duration::from_secs(60)).await;

    let (closed, updated_owner) = shared(&s, async |tx| {
        let closed =
            goals::goal_done(tx, goal, Some("Report shipped and verified."), &[], &[]).await?;
        let item = ledger::get_owner_request(tx, owner_item.ledger_id)
            .await?
            .unwrap();
        Ok((closed, item))
    })
    .await;
    assert!(closed);
    assert_eq!(updated_owner.state, LedgerState::Done);
    assert_eq!(updated_owner.end_reason, Some(EndReason::Completed));
    assert_eq!(
        updated_owner.result.as_deref(),
        Some("Report shipped and verified.")
    );
}

#[tokio::test]
async fn direct_turn_answer_and_goal_lifecycle_update_owner_ledger_items() {
    let (_db, s) = store("ledger_owner_lifecycle").await;
    let (goal_done_id, conv_done, _) =
        open_goal(&s, "alpha", "Linked done", "Finish linked goal", &[]).await;
    let (goal_stop_id, conv_stop, _) =
        open_goal(&s, "alpha", "Linked lost", "Fetch gated doc", &[]).await;

    let direct_turn = Uuid::new_v4();
    let spanning_turn = Uuid::new_v4();
    let (direct, spanning, lost) = shared(&s, async |tx| {
        let direct = ledger::record_owner_request(
            tx,
            NewOwnerRequest {
                request_key: "lifecycle-direct",
                agent: &alpha(),
                intake_decision_id: None,
                conversation_id: Some(conv_done),
                turn_id: Some(direct_turn),
                owner_message_id: Some(80),
                summary: "Quick status check",
                next_action: "answer owner request",
            },
        )
        .await?;
        let spanning = ledger::record_owner_request(
            tx,
            NewOwnerRequest {
                request_key: "lifecycle-spanning",
                agent: &alpha(),
                intake_decision_id: None,
                conversation_id: Some(conv_done),
                turn_id: Some(spanning_turn),
                owner_message_id: Some(81),
                summary: "Answer and run goal",
                next_action: "answer owner request",
            },
        )
        .await?;
        assert_eq!(
            ledger::link_goal_for_turn(tx, spanning_turn, goal_done_id).await?,
            Some(spanning.ledger_id)
        );
        let lost = ledger::record_owner_request(
            tx,
            NewOwnerRequest {
                request_key: "lifecycle-lost",
                agent: &alpha(),
                intake_decision_id: None,
                conversation_id: Some(conv_stop),
                turn_id: None,
                owner_message_id: Some(82),
                summary: "Read private file",
                next_action: "follow goal",
            },
        )
        .await?;
        ledger::link_goal(tx, lost.ledger_id, goal_stop_id, None).await?;

        // Direct answer closes goal-less turn, keeps goal-linked turn open.
        assert_eq!(
            ledger::record_direct_answer_for_turn(tx, direct_turn, "All systems green.").await?,
            1
        );
        assert_eq!(
            ledger::record_direct_answer_for_turn(tx, spanning_turn, "Opened a goal for it.")
                .await?,
            1
        );
        let direct_after = ledger::get_owner_request(tx, direct.ledger_id)
            .await?
            .unwrap();
        let spanning_mid = ledger::get_owner_request(tx, spanning.ledger_id)
            .await?
            .unwrap();
        assert_eq!(direct_after.state, LedgerState::Done);
        assert_eq!(direct_after.result.as_deref(), Some("All systems green."));
        assert_eq!(spanning_mid.state, LedgerState::Open);
        assert_eq!(
            spanning_mid.answer_text.as_deref(),
            Some("Opened a goal for it.")
        );

        // Finishing the linked goal closes the spanning item; loss-of-access stop records distinct reason.
        assert!(goals::goal_done(tx, goal_done_id, Some("Goal delivered."), &[], &[]).await?);
        assert!(
            goals::goal_stop_with_reason(
                tx,
                goal_stop_id,
                EndReason::LossOfAccess,
                "403 access revoked",
            )
            .await?
        );
        Ok((
            direct_after,
            ledger::get_owner_request(tx, spanning.ledger_id)
                .await?
                .unwrap(),
            ledger::get_owner_request(tx, lost.ledger_id)
                .await?
                .unwrap(),
        ))
    })
    .await;

    assert_eq!(direct.end_reason, Some(EndReason::Completed));
    assert_eq!(spanning.state, LedgerState::Done);
    assert_eq!(spanning.end_reason, Some(EndReason::Completed));
    assert_eq!(spanning.result.as_deref(), Some("Goal delivered."));
    assert_eq!(lost.state, LedgerState::AccessLost);
    assert_eq!(lost.end_reason, Some(EndReason::LossOfAccess));
}

#[tokio::test]
async fn run_failures_block_linked_owner_ledger_and_resume_clears_blocker() {
    let (_db, s) = store("ledger_prod_run_failures").await;
    let (machine, _) = invite_join(&s, "box").await;
    let review_task = |title: &str| NewTask {
        done_when: "The output matches the owner's tone and goals.".into(),
        proof: vec![],
        ..new_task(title, other())
    };
    let (goal, conv, tasks) = open_goal(
        &s,
        "alpha",
        "Flaky job",
        "Finish flaky task",
        &[
            review_task("Review wait 1"),
            review_task("Review wait 2"),
            review_task("Review wait 3"),
            new_task("Run flaky job", other()),
            new_task("Run perm job", other()),
        ],
    )
    .await;

    let entry = shared(&s, async |tx| {
        let entry = ledger::record_owner_request(
            tx,
            NewOwnerRequest {
                request_key: "run-failure-accounting-1",
                agent: &alpha(),
                intake_decision_id: None,
                conversation_id: Some(conv),
                turn_id: None,
                owner_message_id: Some(90),
                summary: "Run flaky job",
                next_action: "execute task",
            },
        )
        .await?;
        ledger::link_goal(tx, entry.ledger_id, goal, None).await?;
        Ok(entry)
    })
    .await;

    // Three normal session-review waits (`done_when needs review`) must never count as failures.
    let mut review_runs = Vec::new();
    for (i, task) in tasks[..3].iter().enumerate() {
        let brief = format!("review wait {i}");
        let cl = shared(&s, async |tx| {
            goals::run_queue(
                tx,
                *task,
                NewRun {
                    brief: &brief,
                    started_by: StartedBy::Plan,
                    tool: None,
                },
            )
            .await?
            .expect("review wait run queued");
            Ok(goals::run_claim(
                tx,
                machine,
                &["claude".into()],
                &[],
                Duration::from_secs(600),
            )
            .await?
            .unwrap())
        })
        .await;
        let at = UNIX_EPOCH + Duration::from_secs(1_799_999_000 + (i as u64) * 10);
        exec(
            &s,
            "INSERT INTO goals.artifacts (run_id, name, sha256, bytes) VALUES ($1, 'report.md', '\\x00', 42)",
            &[&cl.run.0],
        )
        .await;
        assert!(
            shared(&s, async |tx| {
                goals::run_end_at(
                    tx,
                    cl.run,
                    cl.claim,
                    End {
                        cause: "exit",
                        exit_code: Some(0),
                        result: Some(
                            "result: done\nstands: Ready for review.\nartifacts: report.md\nnext: Review.",
                        ),
                        head: None,
                    },
                    at,
                )
                .await
            })
            .await
        );
        goals::verify::one_at(
            &s,
            &std::env::temp_dir(),
            cl.run,
            None,
            at + goals::REVIEW_WINDOW,
        )
        .await
        .unwrap();
        let (run_state, run_cause): (String, String) = shared(&s, async |tx| {
            let r = tx
                .query_one(
                    "SELECT state, cause FROM goals.runs WHERE run_id = $1",
                    &[&cl.run.0],
                )
                .await?;
            Ok((r.get(0), r.get(1)))
        })
        .await;
        assert_eq!(run_state, "unverified", "{run_cause}");
        assert!(run_cause.contains("needs review"), "{run_cause}");
        review_runs.push((cl.run, at + goals::REVIEW_WINDOW));
    }
    let after_reviews = shared(&s, async |tx| {
        ledger::get_owner_request(tx, entry.ledger_id).await
    })
    .await
    .unwrap();
    assert_eq!(after_reviews.state, LedgerState::Open);
    assert_eq!(after_reviews.no_progress_count, 0);

    // Rejecting those review-wait runs MUST count because entering `unverified` recorded no failure.
    let mut review_reject_states = Vec::new();
    for (run_id, at) in review_runs {
        assert!(
            shared(&s, async |tx| {
                goals::run_verdict_at(
                    tx,
                    run_id,
                    &alpha(),
                    goals::Verdict::Rejected,
                    "missing section",
                    at,
                )
                .await
            })
            .await
        );
        review_reject_states.push(
            shared(&s, async |tx| {
                ledger::get_owner_request(tx, entry.ledger_id).await
            })
            .await
            .unwrap(),
        );
    }
    assert_eq!(review_reject_states[0].no_progress_count, 1);
    assert_eq!(review_reject_states[1].no_progress_count, 2);
    assert_eq!(review_reject_states[2].state, LedgerState::Blocked);
    assert_eq!(
        review_reject_states[2].blocker_kind,
        Some(BlockerKind::NoProgress)
    );
    // Resume to clear the review-rejection blocker before testing non-zero exit failures.
    shared(&s, async |tx| {
        assert!(goals::goal_stop(tx, goal, "paused").await?);
        assert!(goals::goal_resume(tx, goal).await?);
        Ok(())
    })
    .await;

    // Three identical non-zero exits surface BlockerKind::NoProgress via real run_end + verify::one.
    let mut states = Vec::new();
    for attempt in 0..MAX_NO_PROGRESS_FAILURES {
        let brief = format!("flaky attempt {attempt}");
        let cl = shared(&s, async |tx| {
            goals::run_queue(
                tx,
                tasks[3],
                NewRun {
                    brief: &brief,
                    started_by: StartedBy::Plan,
                    tool: None,
                },
            )
            .await?
            .expect("attempt run queued");
            Ok(goals::run_claim(
                tx,
                machine,
                &["claude".into()],
                &[],
                Duration::from_secs(600),
            )
            .await?
            .unwrap())
        })
        .await;
        let at = UNIX_EPOCH + Duration::from_secs(1_800_000_000 + (attempt as u64) * 10);
        assert!(
            shared(&s, async |tx| {
                goals::run_end_at(
                    tx,
                    cl.run,
                    cl.claim,
                    End {
                        cause: "exit",
                        exit_code: Some(1),
                        result: Some("result: failed\nstands: crashed\nnext: retry"),
                        head: None,
                    },
                    at,
                )
                .await
            })
            .await
        );
        goals::verify::one_at(&s, &std::env::temp_dir(), cl.run, None, at)
            .await
            .unwrap();
        let current = shared(&s, async |tx| {
            ledger::get_owner_request(tx, entry.ledger_id).await
        })
        .await
        .unwrap();
        // Move the unverified run to rejected so the task can be re-queued; must not double-count.
        assert!(
            shared(&s, async |tx| {
                goals::run_verdict_at(
                    tx,
                    cl.run,
                    &alpha(),
                    goals::Verdict::Rejected,
                    "same exit",
                    at,
                )
                .await
            })
            .await
        );
        let after_reject = shared(&s, async |tx| {
            ledger::get_owner_request(tx, entry.ledger_id).await
        })
        .await
        .unwrap();
        assert_eq!(after_reject.no_progress_count, current.no_progress_count);
        assert_eq!(after_reject.state, current.state);
        states.push(after_reject);
    }
    assert_eq!(states[0].state, LedgerState::Open);
    assert_eq!(states[0].no_progress_count, 1);
    assert_eq!(states[1].state, LedgerState::Open);
    assert_eq!(states[1].no_progress_count, 2);
    assert_eq!(states[2].state, LedgerState::Blocked);
    assert_eq!(states[2].blocker_kind, Some(BlockerKind::NoProgress));
    let goal_line: String = q1(
        &s,
        "SELECT line FROM goals.goals WHERE goal_id = $1",
        &[&goal.0],
    )
    .await;
    assert!(
        goal_line.contains("exit"),
        "unexpected goal line: {goal_line}"
    );

    // Stopping and resuming the goal clears the blocker back to open.
    let after_resume = shared(&s, async |tx| {
        assert!(goals::goal_stop(tx, goal, "paused").await?);
        assert!(goals::goal_resume(tx, goal).await?);
        ledger::get_owner_request(tx, entry.ledger_id).await
    })
    .await
    .unwrap();
    assert_eq!(after_resume.state, LedgerState::Open);
    assert_eq!(after_resume.no_progress_count, 0);

    // Permission failure blocks immediately on the first attempt.
    let cl = shared(&s, async |tx| {
        goals::run_queue(
            tx,
            tasks[4],
            NewRun {
                brief: "perm",
                started_by: StartedBy::Plan,
                tool: None,
            },
        )
        .await?
        .expect("perm run queued");
        Ok(goals::run_claim(
            tx,
            machine,
            &["claude".into()],
            &[],
            Duration::from_secs(600),
        )
        .await?
        .unwrap())
    })
    .await;
    let at = UNIX_EPOCH + Duration::from_secs(1_800_000_100);
    assert!(
        shared(&s, async |tx| {
            goals::run_end_at(
                tx,
                cl.run,
                cl.claim,
                End {
                    cause: "permission denied",
                    exit_code: Some(1),
                    result: None,
                    head: None,
                },
                at,
            )
            .await
        })
        .await
    );
    goals::verify::one_at(&s, &std::env::temp_dir(), cl.run, None, at)
        .await
        .unwrap();
    let perm_item = shared(&s, async |tx| {
        ledger::get_owner_request(tx, entry.ledger_id).await
    })
    .await
    .unwrap();
    assert_eq!(perm_item.state, LedgerState::Blocked);
    assert_eq!(perm_item.blocker_kind, Some(BlockerKind::Permission));
}

#[tokio::test]
async fn delegated_goal_hand_back_satisfies_parent_request_and_withdrawal_survives_drop() {
    let (_db, s) = store("ledger_delegated_and_withdraw").await;
    let mut withdrawn_task = new_task("Withdrawn task", other());
    withdrawn_task.proof = vec![goals::Proof {
        kind: goals::ProofKind::File,
        what: "chart.png".into(),
    }];
    let (parent, _, parent_tasks) = open_goal(
        &s,
        "alpha",
        "Parent goal",
        "Delegate and trim",
        &[new_task("Delegated task", other()), withdrawn_task],
    )
    .await;
    let (t_delegated, t_withdrawn) = (parent_tasks[0], parent_tasks[1]);
    let (child, _, _) = open_goal(&s, "alpha", "Child part", "Finish delegated part", &[]).await;

    shared(&s, async |tx| {
        tx.execute(
            "UPDATE goals.goals SET task_id = $2 WHERE goal_id = $1",
            &[&child.0, &t_delegated.0],
        )
        .await?;
        ledger::sync_added_task(tx, parent, t_delegated, "Delegated task", None).await?;
        ledger::sync_added_task(tx, parent, t_withdrawn, "Withdrawn task", None).await?;
        // Completing the child goal marks the parent task done via HAND_BACK with no direct run.
        assert!(goals::goal_done(tx, child, Some("Child done."), &[], &[]).await?);
        // Validated owner withdrawal before drop preserves explicit_withdrawal instead of task_deleted.
        assert!(
            ledger::withdraw_request_for_task(tx, parent, t_withdrawn, 200, "owner cancelled")
                .await?
        );
        goals::plan_change(tx, parent, &[], &[(t_withdrawn, "owner cancelled")]).await?;
        Ok(())
    })
    .await;

    let (cmp, closed, goal_line, reqs) = shared(&s, async |tx| {
        let cmp = ledger::compare_for_end(tx, parent).await?;
        let closed = goals::goal_done(tx, parent, Some("Parent done."), &[], &[]).await?;
        let goal_line: String = tx
            .query_one(
                "SELECT line FROM goals.goals WHERE goal_id = $1",
                &[&parent.0],
            )
            .await?
            .get(0);
        let reqs = ledger::requests_for_goal(tx, parent).await?;
        Ok((cmp, closed, goal_line, reqs))
    })
    .await;
    assert!(cmp.ready, "{cmp:?}");
    assert!(closed);
    // goal::end overwrites the goal line with uncovered proofs when any remain.
    assert_eq!(goal_line, "Parent done.");
    let delegated_key = format!("task:{}", t_delegated.0);
    let withdrawn_key = format!("task:{}", t_withdrawn.0);
    assert_eq!(cmp.satisfied, vec![delegated_key.clone()]);
    assert_eq!(cmp.withdrawn, vec![withdrawn_key.clone()]);
    let del_row = reqs.iter().find(|r| r.req_key == delegated_key).unwrap();
    assert_eq!(del_row.status, RequestStatus::Satisfied);
    assert_eq!(del_row.evidence_run_id, None);
    assert_eq!(
        del_row.evidence_ref.as_deref(),
        Some(format!("goal:{}", child.0).as_str())
    );
    let w_row = reqs.iter().find(|r| r.req_key == withdrawn_key).unwrap();
    assert_eq!(w_row.status, RequestStatus::Withdrawn);
    assert_eq!(w_row.end_reason, Some(EndReason::ExplicitWithdrawal));
    assert_eq!(w_row.end_by, Some(EndBy::Person));
}

#[tokio::test]
async fn attached_intake_requirement_blocks_omission_and_undo_done_restores_ledger() {
    let (_db, s) = store("ledger_attach_and_undo").await;
    let (machine, _) = invite_join(&s, "box").await;
    let (goal, conv, _) = open_goal(&s, "alpha", "Attached goal", "Base work", &[]).await;

    let (owner_entry, attached_key) = shared(&s, async |tx| {
        let entry = ledger::record_owner_request(
            tx,
            NewOwnerRequest {
                request_key: "attach-undo-1",
                agent: &alpha(),
                intake_decision_id: None,
                conversation_id: Some(conv),
                turn_id: None,
                owner_message_id: Some(300),
                summary: "Add appendix table",
                next_action: "follow goal",
            },
        )
        .await?;
        ledger::link_goal(tx, entry.ledger_id, goal, None).await?;
        let attached_key = format!("intake:{}", Uuid::new_v4());
        ledger::register_request(
            tx,
            goal,
            NewGoalRequest {
                ledger_id: Some(entry.ledger_id),
                req_key: &attached_key,
                origin: RequestOrigin::Change,
                summary: "Add appendix table",
                task_id: None,
                owner_message_id: Some(300),
                next_action: Some("plan or confirm attached owner requirement"),
            },
        )
        .await?;
        // An access-lost request already recorded before person_ended must NOT be overwritten by undo.
        ledger::register_request(
            tx,
            goal,
            NewGoalRequest {
                ledger_id: Some(entry.ledger_id),
                req_key: "already_access_lost",
                origin: RequestOrigin::Initial,
                summary: "Restricted source",
                task_id: None,
                owner_message_id: Some(299),
                next_action: None,
            },
        )
        .await?;
        ledger::mark_request_access_lost(tx, goal, "already_access_lost", "403 revoked").await?;
        Ok((entry, attached_key))
    })
    .await;

    // Person marks goal done, then undoes within ten minutes: person_ended items restore, access_lost stays.
    let (mid_owner, restored_owner, restored_reqs, cmp_after_undo) = shared(&s, async |tx| {
        assert_eq!(
            goals::goal_done_by_person(tx, goal).await?,
            goals::Marked::Done
        );
        let mid_owner = ledger::get_owner_request(tx, owner_entry.ledger_id)
            .await?
            .unwrap();
        assert_eq!(goals::goal_undo_done(tx, goal).await?, goals::Undone::Open);
        let restored_owner = ledger::get_owner_request(tx, owner_entry.ledger_id)
            .await?
            .unwrap();
        let restored_reqs = ledger::requests_for_goal(tx, goal).await?;
        let cmp_after_undo = ledger::compare_for_end(tx, goal).await?;
        Ok((mid_owner, restored_owner, restored_reqs, cmp_after_undo))
    })
    .await;
    assert_eq!(mid_owner.state, LedgerState::PersonEnded);
    assert_eq!(restored_owner.state, LedgerState::Open);
    assert_eq!(restored_owner.end_reason, None);
    assert_eq!(restored_owner.closed_at, None);
    let attached_after_undo = restored_reqs
        .iter()
        .find(|r| r.req_key == attached_key)
        .unwrap();
    assert_eq!(attached_after_undo.status, RequestStatus::Open);
    assert_eq!(attached_after_undo.end_reason, None);
    let access_after_undo = restored_reqs
        .iter()
        .find(|r| r.req_key == "already_access_lost")
        .unwrap();
    assert_eq!(access_after_undo.status, RequestStatus::AccessLost);
    assert_eq!(access_after_undo.end_reason, Some(EndReason::LossOfAccess));
    // Omitted attached change still blocks agent closure.
    assert!(!cmp_after_undo.ready);
    assert!(
        cmp_after_undo
            .gaps
            .iter()
            .any(|g| g.req_key == attached_key)
    );

    // Planning a task binds the unbound intake:<id> change row, and proving it satisfies the obligation.
    let task_id = shared(&s, async |tx| {
        let added =
            goals::plan_change(tx, goal, &[new_task("Appendix table", other())], &[]).await?;
        let bound =
            ledger::sync_added_task(tx, goal, added[0], "Appendix table", Some(300)).await?;
        assert_eq!(bound.req_key, attached_key);
        assert_eq!(bound.status, RequestStatus::Planned);
        Ok(added[0])
    })
    .await;
    let t0 = UNIX_EPOCH + Duration::from_secs(1_800_000_000);
    queue_and_prove(&s, machine, task_id, "appendix", t0).await;
    let satisfied = shared(&s, async |tx| {
        let reqs = ledger::requests_for_goal(tx, goal).await?;
        Ok(reqs
            .into_iter()
            .find(|r| r.req_key == attached_key)
            .unwrap())
    })
    .await;
    assert_eq!(satisfied.status, RequestStatus::Satisfied);
    assert!(satisfied.evidence_valid);

    // Withdrawing two tasks citing owner message 302 reconciles ONLY message 302's row
    // (idempotently) and never consumes an earlier unrelated requirement citing message 301.
    let (extra_keep, extra_withdraw, extra_task) = shared(&s, async |tx| {
        let added = goals::plan_change(
            tx,
            goal,
            &[
                new_task("Chart to drop 1", other()),
                new_task("Chart to drop 2", other()),
            ],
            &[],
        )
        .await?;
        let (extra_task_1, extra_task_2) = (added[0], added[1]);
        ledger::sync_added_task(tx, goal, extra_task_1, "Chart to drop 1", None).await?;
        ledger::sync_added_task(tx, goal, extra_task_2, "Chart to drop 2", None).await?;
        let extra_keep = format!("intake:{}", Uuid::new_v4());
        ledger::register_request(
            tx,
            goal,
            NewGoalRequest {
                ledger_id: Some(owner_entry.ledger_id),
                req_key: &extra_keep,
                origin: RequestOrigin::Change,
                summary: "Add footnotes",
                task_id: None,
                owner_message_id: Some(301),
                next_action: Some("plan footnotes"),
            },
        )
        .await?;
        let extra_withdraw = format!("intake:{}", Uuid::new_v4());
        ledger::register_request(
            tx,
            goal,
            NewGoalRequest {
                ledger_id: Some(owner_entry.ledger_id),
                req_key: &extra_withdraw,
                origin: RequestOrigin::Change,
                summary: "Withdraw both charts",
                task_id: None,
                owner_message_id: Some(302),
                next_action: Some("withdraw charts"),
            },
        )
        .await?;
        assert!(
            ledger::withdraw_request_for_task(tx, goal, extra_task_1, 302, "skip chart 1").await?
        );
        assert!(
            ledger::withdraw_request_for_task(tx, goal, extra_task_2, 302, "skip chart 2").await?
        );
        Ok((extra_keep, extra_withdraw, extra_task_1))
    })
    .await;
    let after_reconcile = shared(&s, async |tx| ledger::requests_for_goal(tx, goal).await).await;
    let w_attach = after_reconcile
        .iter()
        .find(|r| r.req_key == extra_withdraw)
        .unwrap();
    assert_eq!(w_attach.status, RequestStatus::Withdrawn);
    assert_eq!(w_attach.end_reason, Some(EndReason::ExplicitWithdrawal));
    let kept_attach = after_reconcile
        .iter()
        .find(|r| r.req_key == extra_keep)
        .unwrap();
    assert_eq!(kept_attach.status, RequestStatus::Open);

    // An attached correction message is reconciled by an owner-cited replacement task.
    let repl_attach = shared(&s, async |tx| {
        let repl_attach = format!("intake:{}", Uuid::new_v4());
        ledger::register_request(
            tx,
            goal,
            NewGoalRequest {
                ledger_id: Some(owner_entry.ledger_id),
                req_key: &repl_attach,
                origin: RequestOrigin::Change,
                summary: "Replace appendix table with oak-only",
                task_id: None,
                owner_message_id: Some(303),
                next_action: Some("replace appendix table"),
            },
        )
        .await?;
        let mut repl_task = new_task("Appendix table v2", other());
        repl_task.needs.replaces = Some(1);
        repl_task.needs.instruction = Some(303);
        let added = goals::plan_change(tx, goal, &[repl_task], &[]).await?;
        assert_ne!(added[0], extra_task);
        Ok(repl_attach)
    })
    .await;
    let after_repl = shared(&s, async |tx| ledger::requests_for_goal(tx, goal).await).await;
    let r_attach = after_repl
        .iter()
        .find(|r| r.req_key == repl_attach)
        .unwrap();
    assert_eq!(r_attach.status, RequestStatus::Replaced);
    assert!(!r_attach.evidence_valid);
    assert!(r_attach.replaced_by.is_some());
}
