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

    // Goal driver startup wakes the prioritized open-ledger goal with its next action in the digest.
    let m = keyed(vec![("goal", text("Reading next action."))]);
    let _core = driver(&db, &m);
    wait_asked(&m, "goal", 1).await;
    let first_digest = digest(&m, 0);
    assert_contains_all(
        &first_digest,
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
