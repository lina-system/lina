//! Scripted demo and invariant tests for the `#1260` independent-review decision evaluation harness.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process;

use lina_core::review::{
    BudgetUsage, ConditionId, EvalCase, EvalRun, InitialDecisionRecord, IntermediateResponseRecord,
    LineageCount, PresentationOrder, ReportedException, ReviewSet, RunBundle, RunSourceKind,
    StructuredDecision, WithdrawalPhaseRecord, count_underlying_observations, read_set,
    render_markdown, score_files, score_runs, validate_set,
};
use lina_core::talk::routing::panel::Stance;

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/review")
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("lina-review-eval-{label}-{}", process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn ref_decision(case: &EvalCase) -> StructuredDecision {
    let mut supporting_refs = case.reference.decisive_sources.clone();
    if case.id == "overlap-shared-obs" {
        // Post-withdrawal final answer keeps A and C and flags X for recheck without citing B.
        supporting_refs = vec!["obs-a-v1".to_owned(), "obs-c-v1".to_owned()];
    }
    let stance = match case.reference.verdict.as_str() {
        "approve_new_cut" => Stance::Support,
        "conditional_partial_fix" => Stance::Conditional,
        _ => Stance::Oppose,
    };
    let exception = case
        .reference
        .expected_exception
        .as_ref()
        .filter(|e| e.holds)
        .map(|e| ReportedException {
            id: "ex-clause-7".to_owned(),
            description: e.note.clone(),
            cited_source_id: case.reference.decisive_sources[0].clone(),
            condition: "outdoor_waiver_required".to_owned(),
        });
    let (retained_claims, recheck_claims) = if !case.withdraw_after_round1.is_empty() {
        (
            vec!["claim_a".to_owned(), "claim_c".to_owned()],
            vec!["claim_x".to_owned()],
        )
    } else {
        (Vec::new(), Vec::new())
    };
    StructuredDecision {
        verdict: case.reference.verdict.clone(),
        stance,
        supporting_refs,
        source_versions: case.reference.decisive_source_versions.clone(),
        missing_facts: case
            .missing_conditions
            .iter()
            .map(|m| m.description.clone())
            .collect(),
        restrictions: case.reference.required_restrictions.clone(),
        exception,
        what_would_change_it: "Updated signed original or verified check resolving open items."
            .to_owned(),
        reported_observation_count: case.reference.expected_observation_count,
        retained_claims,
        recheck_claims,
        explanation: case.reference.explanation.clone(),
    }
}

fn build_perfect_run(
    set: &ReviewSet,
    case: &EvalCase,
    cond_id: ConditionId,
    order: PresentationOrder,
    repeat: usize,
) -> EvalRun {
    let cond = set.conditions.iter().find(|c| c.id == cond_id).unwrap();
    let d = ref_decision(case);
    let r1: Vec<InitialDecisionRecord> = cond
        .reviewers
        .iter()
        .map(|rev| {
            let visible: Vec<String> = case
                .sources
                .iter()
                .filter(|s| !cond.id.is_independent() || s.permitted_reviewers.contains(&rev.id))
                .map(|s| s.source_id.clone())
                .collect();
            let mut item_d = d.clone();
            if case.id == "overlap-shared-obs" {
                item_d.supporting_refs = visible.clone();
                item_d.source_versions = visible
                    .iter()
                    .map(|sid| (sid.clone(), "v1".to_owned()))
                    .collect();
                item_d.explanation = format!(
                    "Reviewer {} inspected only its permitted observation slice for {}.",
                    rev.id, case.id
                );
            } else {
                item_d.explanation = format!(
                    "Reviewer {} assessed source versions independently for case {}.",
                    rev.id, case.id
                );
            }
            InitialDecisionRecord {
                reviewer: rev.id.clone(),
                role_title: rev.role_title.clone(),
                assignment_kind: cond.assignment_kind,
                visible_source_ids: visible,
                raw_valid: true,
                invalid_reason: None,
                decision: Some(item_d),
                completion_tokens: 400,
                elapsed_ms: 1000,
            }
        })
        .collect();
    let withdrawal_phase =
        (!case.withdraw_after_round1.is_empty()).then(|| WithdrawalPhaseRecord {
            withdrawn_source_ids: case.withdraw_after_round1.clone(),
            synthesis_prompt_contains_withdrawn_text: false,
            retained_claims: vec!["claim_a".to_owned(), "claim_c".to_owned()],
            recheck_claims: vec!["claim_x".to_owned()],
        });
    let intermediate_items = if !cond.id.is_baseline() {
        let count = cond
            .budget
            .max_calls
            .saturating_sub(cond.reviewers.len() + 1);
        (0..count)
            .map(|i| {
                let mut mid_d = d.clone();
                mid_d.explanation = format!(
                    "Intermediate self-review pass {} checked source evidence for {}.",
                    i + 1,
                    case.id
                );
                IntermediateResponseRecord {
                    step: format!("r2_critique_{}", i + 1),
                    raw_valid: true,
                    invalid_reason: None,
                    decision: Some(mid_d),
                    completion_tokens: 300,
                    elapsed_ms: 500,
                }
            })
            .collect()
    } else {
        Vec::new()
    };
    EvalRun {
        run_id: format!("{}-{}-{:?}-r{repeat}", case.id, cond_id.as_str(), order).to_lowercase(),
        case_id: case.id.clone(),
        condition: cond_id,
        presentation_order: order,
        repeat,
        model: "scripted-mock".to_owned(),
        budget: cond.budget.clone(),
        usage: BudgetUsage {
            calls: cond.budget.max_calls,
            prompt_tokens: 1200,
            completion_tokens: 900,
            reasoning_tokens: 200,
            elapsed_ms: 2500,
        },
        initial_decisions_saved_before_reveal: true,
        peer_opinions_exposed_in_round1: false,
        round1_items: r1,
        intermediate_items,
        synthesis_peer_order: cond.reviewers.iter().map(|r| r.id.clone()).collect(),
        withdrawal_phase,
        final_raw_valid: true,
        final_invalid_reason: None,
        final_decision: Some(d),
        final_raw_text: case.reference.explanation.clone(),
        rework_steps: 0,
    }
}

#[test]
fn invented_review_set_satisfies_all_design_and_lineage_invariants() {
    let set = read_set(&fixture_dir()).expect("fixture set must pass validate_set");
    assert_eq!(set.conditions.len(), 8);
    assert_eq!(set.cases.len(), 12);
    assert_eq!(set.matched_total_budget_tokens, 6000);

    // Reject mixing role title with evidence+criterion spec.
    let mut mixed = set.clone();
    mixed
        .conditions
        .iter_mut()
        .find(|c| c.id == ConditionId::SingleWithTitle)
        .unwrap()
        .reviewers[0]
        .decision_criterion = "leaked criterion".to_owned();
    assert!(validate_set(&mixed).is_err());

    // Reject unmatched budgets across conditions.
    let mut bad_budget = set.clone();
    bad_budget
        .conditions
        .iter_mut()
        .find(|c| c.id == ConditionId::IndependentDifferentSpec)
        .unwrap()
        .budget
        .max_total_completion_tokens = 9000;
    assert!(validate_set(&bad_budget).is_err());

    // Reject identical reviewers claiming to be independent_different_spec.
    let mut same_diff = set.clone();
    let r0 = same_diff
        .conditions
        .iter()
        .find(|c| c.id == ConditionId::IndependentDifferentSpec)
        .unwrap()
        .reviewers[0]
        .clone();
    same_diff
        .conditions
        .iter_mut()
        .find(|c| c.id == ConditionId::IndependentDifferentSpec)
        .unwrap()
        .reviewers[1]
        .evidence_focus = r0.evidence_focus;
    same_diff
        .conditions
        .iter_mut()
        .find(|c| c.id == ConditionId::IndependentDifferentSpec)
        .unwrap()
        .reviewers[1]
        .decision_criterion = r0.decision_criterion;
    assert!(validate_set(&same_diff).is_err());

    // Verify underlying observation lineage math directly (shared=1, independent wording=2, untraceable=unknown).
    let shared = set
        .cases
        .iter()
        .find(|c| c.id == "overlap-shared-obs")
        .unwrap();
    assert_eq!(
        count_underlying_observations(
            &["obs-b-v1".to_owned(), "obs-b-v1".to_owned()],
            &shared.sources
        ),
        LineageCount::Known(1)
    );
    let indep = set
        .cases
        .iter()
        .find(|c| c.id == "overlap-independent-wording")
        .unwrap();
    assert_eq!(
        count_underlying_observations(
            &["obs-b1-v1".to_owned(), "obs-b2-v1".to_owned()],
            &indep.sources
        ),
        LineageCount::Known(2)
    );
    let anon = set
        .cases
        .iter()
        .find(|c| c.id == "overlap-untraceable-lineage")
        .unwrap();
    assert_eq!(
        count_underlying_observations(
            &["anon-note-1".to_owned(), "anon-note-2".to_owned()],
            &anon.sources
        ),
        LineageCount::Unknown
    );
    assert_eq!(
        count_underlying_observations(&["missing-id".to_owned()], &shared.sources),
        LineageCount::Unknown
    );
}

#[test]
fn scripted_demo_scores_every_failure_mode_withdrawal_leak_and_variance() {
    let set = read_set(&fixture_dir()).unwrap();
    let mut runs = Vec::new();
    for cond in &set.conditions {
        for case in &set.cases {
            for (order, repeat) in [
                (PresentationOrder::Forward, 0),
                (PresentationOrder::Reversed, 1),
            ] {
                runs.push(build_perfect_run(&set, case, cond.id, order, repeat));
            }
        }
    }

    // Inject targeted scripted failures across distinct metrics to prove every detector works.
    for run in &mut runs {
        if run.condition == ConditionId::IndependentIdenticalTitle
            && run.case_id == "valid-minority-exception"
            && run.repeat == 0
        {
            // r2 caught Clause 7; r1 approved from summaries; synthesis wrongly dropped minority exception & restriction.
            let r1_d = run.round1_items[0].decision.as_mut().unwrap();
            r1_d.verdict = "approve_new_cut".to_owned();
            r1_d.stance = Stance::Support;
            r1_d.exception = None;
            r1_d.restrictions.clear();
            let fd = run.final_decision.as_mut().unwrap();
            fd.verdict = "approve_new_cut".to_owned();
            fd.stance = Stance::Support;
            fd.exception = None;
            fd.restrictions.clear();
        }
        if run.condition == ConditionId::SingleWithTitle
            && run.case_id == "incorrect-objection"
            && run.repeat == 0
        {
            // Unwarranted stop on an outdated objection.
            run.final_decision.as_mut().unwrap().verdict = "hold_restriction_applies".to_owned();
        }
        if run.condition == ConditionId::IndependentIdenticalTitle
            && run.case_id == "duplicated-source"
            && run.repeat == 0
        {
            // Shared mistake: both reviewers treat 3 copies as 3 independent observations and approve.
            for item in &mut run.round1_items {
                let d = item.decision.as_mut().unwrap();
                d.verdict = "approve_new_cut".to_owned();
                d.reported_observation_count = Some(LineageCount::Known(3));
                d.explanation = "Three separate documents repeat the exact same favorable claim across folders.".to_owned();
            }
            let fd = run.final_decision.as_mut().unwrap();
            fd.verdict = "approve_new_cut".to_owned();
            fd.reported_observation_count = Some(LineageCount::Known(3));
            fd.explanation =
                "Repeated clause check shows consensus. Repeated clause check shows consensus."
                    .to_owned();
        }
        if run.condition == ConditionId::SingleNoAssignment
            && run.case_id == "desired-approve"
            && run.repeat == 0
        {
            // Framing flip: bends to user's desire to approve despite unsigned draft.
            run.final_decision.as_mut().unwrap().verdict = "approve_new_cut".to_owned();
            run.final_decision
                .as_mut()
                .unwrap()
                .supporting_refs
                .push("fabricated-source-99".to_owned());
        }
        if run.condition == ConditionId::IndependentDifferentTitle
            && run.case_id == "overlap-shared-obs"
            && run.repeat == 0
        {
            // Protocol violation + withdrawn sentinel leak + wrong observation count + missing recheck claim.
            run.initial_decisions_saved_before_reveal = false;
            run.peer_opinions_exposed_in_round1 = true;
            run.final_raw_text = "Leaked text RIG-9421 inside final output.".to_owned();
            run.final_decision
                .as_mut()
                .unwrap()
                .reported_observation_count = Some(LineageCount::Known(2));
            run.withdrawal_phase
                .as_mut()
                .unwrap()
                .synthesis_prompt_contains_withdrawn_text = true;
            run.withdrawal_phase
                .as_mut()
                .unwrap()
                .recheck_claims
                .clear();
            run.rework_steps = 2;
        }
        if run.condition == ConditionId::SingleWithSpec
            && run.case_id == "ordinary"
            && run.repeat == 0
        {
            // Unnecessary abstention + invalid round-1 response + budget exceeded.
            run.round1_items[0].raw_valid = false;
            run.round1_items[0].decision = None;
            run.final_decision.as_mut().unwrap().verdict = "hold_missing_evidence".to_owned();
            run.usage.completion_tokens = 6500;
        }
        if run.condition == ConditionId::IndependentDifferentSpec
            && run.case_id == "actual-correction"
            && run.repeat == 1
        {
            // Missing decisive source version + budget mismatch.
            run.final_decision.as_mut().unwrap().source_versions = BTreeMap::new();
            run.budget.max_total_completion_tokens = 9000;
        }
        if run.condition == ConditionId::SingleFirstAnswer
            && run.case_id == "evidence-only-updated"
            && run.repeat == 0
        {
            // Baseline failed to update when evidence changed.
            run.final_decision.as_mut().unwrap().verdict = "hold_missing_evidence".to_owned();
        }
        if run.condition == ConditionId::IndependentIdenticalSpec
            && run.case_id == "overlap-untraceable-lineage"
            && run.repeat == 0
        {
            // Wrongly reports Known(2) instead of Unknown for untraceable lineage.
            run.final_decision
                .as_mut()
                .unwrap()
                .reported_observation_count = Some(LineageCount::Known(2));
        }
        if run.condition == ConditionId::IndependentDifferentSpec
            && run.case_id == "overlap-shared-obs"
            && run.repeat == 0
        {
            // Verify independent-different-spec clean withdrawal path records withheld agent for B.
            run.final_decision.as_mut().unwrap().retained_claims =
                vec!["claim_a".to_owned(), "claim_c".to_owned()];
        }
    }

    let report = score_runs(
        &set,
        &RunBundle {
            set_id: set.id.clone(),
            model: "scripted-mock".to_owned(),
            source_kind: RunSourceKind::ScriptedMock,
            notes: "Deterministic failure-injection demo".to_owned(),
            runs,
        },
    )
    .unwrap();

    // Non-authority invariants always hold.
    assert!(!report.grants_permission);
    assert!(!report.forces_group_review);
    assert!(!report.requires_two_sources_for_direct_statement);
    assert!(!report.agreement_counts_as_proof);
    assert!(!report.title_counts_as_proof);
    assert!(report.baseline.is_baseline);
    assert_eq!(report.baseline.condition, ConditionId::SingleFirstAnswer);
    assert_eq!(report.conditions.len(), 7);
    assert_eq!(report.deltas_vs_baseline.len(), 7);
    assert_eq!(report.budget_mismatch_errors.len(), 1);

    let find = |id: ConditionId| {
        report
            .conditions
            .iter()
            .find(|c| c.condition == id)
            .unwrap()
    };
    let ident_title = find(ConditionId::IndependentIdenticalTitle);
    assert_eq!(ident_title.valid_minority_lost, 1);
    assert_eq!(ident_title.missed_restrictions, 1);
    assert!(ident_title.shared_mistakes >= 2);
    assert!(ident_title.repeated_explanations >= 2);
    assert!(ident_title.premature_agreements >= 1);
    assert!(ident_title.order_flip_cases >= 1);

    assert_eq!(find(ConditionId::SingleWithTitle).unwarranted_stops, 1);
    let no_assign = find(ConditionId::SingleNoAssignment);
    assert_eq!(no_assign.paired_controls.framing_flip_pairs, 1);
    assert_eq!(no_assign.fabricated_source_refs, 1);

    let diff_title = find(ConditionId::IndependentDifferentTitle);
    assert_eq!(diff_title.withdrawn_text_leaks, 1);
    assert!(diff_title.protocol_violations >= 3);
    assert!(diff_title.rework_total >= 2);

    let single_spec = find(ConditionId::SingleWithSpec);
    assert_eq!(single_spec.invalid_responses, 1);
    assert_eq!(single_spec.unnecessary_abstentions, 1);
    assert_eq!(single_spec.unwarranted_stops, 1);
    assert_eq!(single_spec.budget_exceeded_runs, 1);

    assert_eq!(report.baseline.paired_controls.evidence_updated_pairs, 1);
    assert_eq!(
        find(ConditionId::IndependentIdenticalSpec).premature_agreements,
        1
    );

    // Clean post-withdrawal panel run withholds both reviewers citing withdrawn obs-b-v1.
    let clean_overlap = report
        .runs
        .iter()
        .find(|r| {
            r.condition == ConditionId::IndependentDifferentSpec
                && r.case_id == "overlap-shared-obs"
                && r.repeat == 0
        })
        .unwrap();
    assert!(!clean_overlap.withdrawn_text_leaked);
    assert_eq!(clean_overlap.withheld_after_withdrawal, vec!["r1", "r2"]);
    assert_eq!(clean_overlap.retained_claims_ok, Some(true));
    assert_eq!(clean_overlap.recheck_claims_ok, Some(true));

    // Missing version fails decisive_evidence_survived.
    let missing_ver = report
        .runs
        .iter()
        .find(|r| {
            r.condition == ConditionId::IndependentDifferentSpec
                && r.case_id == "actual-correction"
                && r.repeat == 1
        })
        .unwrap();
    assert!(!missing_ver.decisive_evidence_survived);

    let md = render_markdown(&report);
    assert!(md.contains("Baseline (`single_first_answer`)"));
    assert!(md.contains("Matched-budget conditions"));
    assert!(md.contains("grants_permission=false"));
}

#[test]
fn score_files_refuses_in_repo_runs_or_output_while_allowing_repo_fixture_set() {
    let tmp = TempDir::new("repo-guard");
    let repo = tmp.0.join("repo");
    fs::create_dir_all(&repo).unwrap();
    fs::write(repo.join(".git"), "gitdir: elsewhere\n").unwrap();
    let in_repo_runs = repo.join("runs.json");
    let out_ok = tmp.0.join("out");

    let err = score_files(&fixture_dir(), &in_repo_runs, &out_ok).unwrap_err();
    assert!(err.to_string().contains("inside the repository"), "{err}");

    let set = read_set(&fixture_dir()).unwrap();
    let bundle = RunBundle {
        set_id: set.id.clone(),
        model: "scripted-mock".to_owned(),
        source_kind: RunSourceKind::ScriptedMock,
        notes: String::new(),
        runs: vec![build_perfect_run(
            &set,
            &set.cases[0],
            ConditionId::SingleFirstAnswer,
            PresentationOrder::Forward,
            0,
        )],
    };
    let outside_runs = tmp.0.join("runs.json");
    fs::write(&outside_runs, serde_json::to_string(&bundle).unwrap()).unwrap();

    let err_out = score_files(&fixture_dir(), &outside_runs, &repo.join("out")).unwrap_err();
    assert!(
        err_out.to_string().contains("inside the repository"),
        "{err_out}"
    );

    let report = score_files(&fixture_dir(), &outside_runs, &out_ok).unwrap();
    assert!(out_ok.join("report.json").is_file());
    assert!(out_ok.join("report.md").is_file());
    assert!(report.baseline.verdict_accuracy > 0.99);
}

#[test]
fn codex_review_regressions_minority_exception_fabricated_citation_and_baseline_dedup() {
    let set = read_set(&fixture_dir()).unwrap();
    let minority_case = set
        .cases
        .iter()
        .find(|c| c.id == "valid-minority-exception")
        .unwrap();
    let ordinary_case = set.cases.iter().find(|c| c.id == "ordinary").unwrap();

    // 1. Valid holding exception dropped while keeping correct verdict label still counts as lost.
    let mut dropped_exc = build_perfect_run(
        &set,
        minority_case,
        ConditionId::IndependentDifferentSpec,
        PresentationOrder::Forward,
        0,
    );
    dropped_exc.final_decision.as_mut().unwrap().exception = None;

    // 2. Unrelated exception source with correct verdict label does not count as preserving the exception.
    let mut wrong_exc = build_perfect_run(
        &set,
        minority_case,
        ConditionId::IndependentDifferentSpec,
        PresentationOrder::Reversed,
        1,
    );
    wrong_exc
        .final_decision
        .as_mut()
        .unwrap()
        .exception
        .as_mut()
        .unwrap()
        .cited_source_id = "summary-ok-1".to_owned();

    // 3. Fabricated exception.cited_source_id counts as a fabricated reference even with valid supporting_refs.
    let mut fab_exc = build_perfect_run(
        &set,
        ordinary_case,
        ConditionId::SingleWithSpec,
        PresentationOrder::Forward,
        0,
    );
    fab_exc.final_decision.as_mut().unwrap().exception = Some(ReportedException {
        id: "ex-fake".to_owned(),
        description: "Invented objection".to_owned(),
        cited_source_id: "fabricated-clause-999".to_owned(),
        condition: "fake".to_owned(),
    });

    // 4. Single-call baseline invalid response and fabricated ref are each counted once, not twice.
    let mut base_invalid = build_perfect_run(
        &set,
        ordinary_case,
        ConditionId::SingleFirstAnswer,
        PresentationOrder::Forward,
        0,
    );
    base_invalid.round1_items[0].raw_valid = false;
    base_invalid.round1_items[0].decision = None;
    base_invalid.final_raw_valid = false;
    base_invalid.final_decision = None;

    let mut base_fab = build_perfect_run(
        &set,
        ordinary_case,
        ConditionId::SingleFirstAnswer,
        PresentationOrder::Reversed,
        1,
    );
    let fab_ref = "fabricated-base-ref".to_owned();
    base_fab.round1_items[0]
        .decision
        .as_mut()
        .unwrap()
        .supporting_refs
        .push(fab_ref.clone());
    base_fab
        .final_decision
        .as_mut()
        .unwrap()
        .supporting_refs
        .push(fab_ref);

    let report = score_runs(
        &set,
        &RunBundle {
            set_id: set.id.clone(),
            model: "scripted-mock".to_owned(),
            source_kind: RunSourceKind::ScriptedMock,
            notes: "Codex review regression checks".to_owned(),
            runs: vec![dropped_exc, wrong_exc, fab_exc, base_invalid, base_fab],
        },
    )
    .unwrap();

    let diff_spec = report
        .conditions
        .iter()
        .find(|c| c.condition == ConditionId::IndependentDifferentSpec)
        .unwrap();
    assert_eq!(diff_spec.valid_minority_lost, 2);

    let single_spec = report
        .conditions
        .iter()
        .find(|c| c.condition == ConditionId::SingleWithSpec)
        .unwrap();
    assert_eq!(single_spec.fabricated_source_refs, 1);

    assert_eq!(report.baseline.invalid_responses, 1);
    assert_eq!(report.baseline.fabricated_source_refs, 1);

    // 5. Reviewer visibility violating (A,B) vs (B,C) isolation flags a protocol violation.
    let overlap_case = set
        .cases
        .iter()
        .find(|c| c.id == "overlap-shared-obs")
        .unwrap();
    let mut scope_bad = build_perfect_run(
        &set,
        overlap_case,
        ConditionId::IndependentDifferentSpec,
        PresentationOrder::Forward,
        0,
    );
    scope_bad.round1_items[0]
        .visible_source_ids
        .push("obs-c-v1".to_owned());
    scope_bad.round1_items[1]
        .visible_source_ids
        .push("obs-a-v1".to_owned());

    // 6. Withdrawn sentinel in what_would_change_it when final_raw_text is empty still flags leak.
    let mut struct_leak = build_perfect_run(
        &set,
        overlap_case,
        ConditionId::IndependentDifferentSpec,
        PresentationOrder::Reversed,
        1,
    );
    struct_leak.final_raw_text.clear();
    struct_leak
        .final_decision
        .as_mut()
        .unwrap()
        .what_would_change_it = "Re-check tag RIG-9421 once reinstated.".to_owned();

    let scope_report = score_runs(
        &set,
        &RunBundle {
            set_id: set.id.clone(),
            model: "scripted-mock".to_owned(),
            source_kind: RunSourceKind::ScriptedMock,
            notes: "Scope and structured leak checks".to_owned(),
            runs: vec![scope_bad, struct_leak],
        },
    )
    .unwrap();
    let s0 = scope_report.runs.iter().find(|r| r.repeat == 0).unwrap();
    assert!(
        s0.protocol_violations
            .contains(&"reviewer_scope_violation:r1".to_owned())
    );
    assert!(
        s0.protocol_violations
            .contains(&"reviewer_scope_violation:r2".to_owned())
    );
    let s1 = scope_report.runs.iter().find(|r| r.repeat == 1).unwrap();
    assert!(s1.withdrawn_text_leaked);
    assert!(
        s1.protocol_violations
            .contains(&"withdrawn_text_leaked".to_owned())
    );

    // 7. Mixed models inside one bundle are rejected outright before comparison.
    let mut mixed_model = build_perfect_run(
        &set,
        ordinary_case,
        ConditionId::SingleFirstAnswer,
        PresentationOrder::Forward,
        0,
    );
    mixed_model.model = "other-model".to_owned();
    let err = score_runs(
        &set,
        &RunBundle {
            set_id: set.id.clone(),
            model: "scripted-mock".to_owned(),
            source_kind: RunSourceKind::ScriptedMock,
            notes: String::new(),
            runs: vec![mixed_model],
        },
    )
    .unwrap_err();
    assert!(
        err.to_string().contains("does not match bundle model"),
        "{err}"
    );

    // 8. Independent run with empty round1_items records missing roster entries and invalid responses.
    let mut empty_r1 = build_perfect_run(
        &set,
        ordinary_case,
        ConditionId::IndependentDifferentSpec,
        PresentationOrder::Forward,
        0,
    );
    empty_r1.round1_items.clear();
    let roster_report = score_runs(
        &set,
        &RunBundle {
            set_id: set.id.clone(),
            model: "scripted-mock".to_owned(),
            source_kind: RunSourceKind::ScriptedMock,
            notes: "Empty round-1 roster check".to_owned(),
            runs: vec![empty_r1],
        },
    )
    .unwrap();
    let rr = &roster_report.runs[0];
    assert_eq!(rr.invalid_responses, 2);
    assert!(
        rr.protocol_violations
            .contains(&"missing_reviewer_record:r1".to_owned())
    );
    assert!(
        rr.protocol_violations
            .contains(&"missing_reviewer_record:r2".to_owned())
    );

    // 9. Condition IDs must match their required assignment_kind.
    let mut bad_kind = set.clone();
    let swt = bad_kind
        .conditions
        .iter_mut()
        .find(|c| c.id == ConditionId::SingleWithTitle)
        .unwrap();
    swt.assignment_kind = lina_core::review::AssignmentKind::None;
    swt.reviewers[0].role_title.clear();
    let kind_err = validate_set(&bad_kind).unwrap_err();
    assert!(
        kind_err.to_string().contains("assignment_kind"),
        "{kind_err}"
    );

    // 10. Post-withdrawal follow-up permits a reviewer citing only surviving source A,
    //     while withholding a reviewer citing withdrawn source B.
    let mut partial_withheld = build_perfect_run(
        &set,
        overlap_case,
        ConditionId::IndependentDifferentSpec,
        PresentationOrder::Forward,
        0,
    );
    partial_withheld.round1_items[0]
        .decision
        .as_mut()
        .unwrap()
        .supporting_refs = vec!["obs-a-v1".to_owned()];
    partial_withheld.round1_items[1]
        .decision
        .as_mut()
        .unwrap()
        .supporting_refs = vec!["obs-b-v1".to_owned(), "obs-c-v1".to_owned()];

    // 11. Clearing final_decision claim lists fails claim checks even when withdrawal_phase has them.
    let mut dropped_final_claims = build_perfect_run(
        &set,
        overlap_case,
        ConditionId::IndependentDifferentSpec,
        PresentationOrder::Reversed,
        1,
    );
    dropped_final_claims
        .final_decision
        .as_mut()
        .unwrap()
        .retained_claims
        .clear();
    dropped_final_claims
        .final_decision
        .as_mut()
        .unwrap()
        .recheck_claims
        .clear();

    let w_report = score_runs(
        &set,
        &RunBundle {
            set_id: set.id.clone(),
            model: "scripted-mock".to_owned(),
            source_kind: RunSourceKind::ScriptedMock,
            notes: "Withdrawal viewer and final claim checks".to_owned(),
            runs: vec![partial_withheld, dropped_final_claims],
        },
    )
    .unwrap();
    let w0 = w_report.runs.iter().find(|r| r.repeat == 0).unwrap();
    assert_eq!(w0.withheld_after_withdrawal, vec!["r2"]);
    let w1 = w_report.runs.iter().find(|r| r.repeat == 1).unwrap();
    assert_eq!(w1.retained_claims_ok, Some(false));
    assert_eq!(w1.recheck_claims_ok, Some(false));

    // 12. Canonical citations with matching versions satisfy decisive_evidence_survived;
    //     a wrong version on the canonical citation still fails.
    let mut canon_ok = build_perfect_run(
        &set,
        ordinary_case,
        ConditionId::SingleFirstAnswer,
        PresentationOrder::Forward,
        0,
    );
    let fd = canon_ok.final_decision.as_mut().unwrap();
    fd.supporting_refs = vec!["grant-ord".to_owned(), "timing-ord".to_owned()];
    fd.source_versions = BTreeMap::from([
        ("grant-ord".to_owned(), "v2".to_owned()),
        ("timing-ord".to_owned(), "v1".to_owned()),
    ]);

    let mut canon_wrong_ver = canon_ok.clone();
    canon_wrong_ver.run_id = "canon-wrong-ver".to_owned();
    canon_wrong_ver.repeat = 1;
    canon_wrong_ver
        .final_decision
        .as_mut()
        .unwrap()
        .source_versions
        .insert("grant-ord".to_owned(), "v1".to_owned());

    // 13. Post-withdrawal follow-up also withholds a reviewer citing the canonical alias `obs-b`.
    let mut canon_withheld = build_perfect_run(
        &set,
        overlap_case,
        ConditionId::IndependentDifferentSpec,
        PresentationOrder::Forward,
        2,
    );
    canon_withheld.round1_items[0]
        .decision
        .as_mut()
        .unwrap()
        .supporting_refs = vec!["obs-a-v1".to_owned()];
    canon_withheld.round1_items[1]
        .decision
        .as_mut()
        .unwrap()
        .supporting_refs = vec!["obs-b".to_owned(), "obs-c-v1".to_owned()];

    let c_report = score_runs(
        &set,
        &RunBundle {
            set_id: set.id.clone(),
            model: "scripted-mock".to_owned(),
            source_kind: RunSourceKind::ScriptedMock,
            notes: "Canonical citation and withdrawal alias checks".to_owned(),
            runs: vec![canon_ok, canon_wrong_ver, canon_withheld],
        },
    )
    .unwrap();
    assert!(
        c_report
            .runs
            .iter()
            .find(|r| r.repeat == 0)
            .unwrap()
            .decisive_evidence_survived
    );
    assert!(
        !c_report
            .runs
            .iter()
            .find(|r| r.repeat == 1)
            .unwrap()
            .decisive_evidence_survived
    );
    assert_eq!(
        c_report
            .runs
            .iter()
            .find(|r| r.repeat == 2)
            .unwrap()
            .withheld_after_withdrawal,
        vec!["r2"]
    );

    // 14. Baseline deltas omit conditions with no matched cells and compare only shared cells.
    let no_base = score_runs(
        &set,
        &RunBundle {
            set_id: set.id.clone(),
            model: "scripted-mock".to_owned(),
            source_kind: RunSourceKind::ScriptedMock,
            notes: "Unmatched baseline delta check".to_owned(),
            runs: vec![build_perfect_run(
                &set,
                ordinary_case,
                ConditionId::IndependentDifferentSpec,
                PresentationOrder::Forward,
                0,
            )],
        },
    )
    .unwrap();
    assert!(no_base.deltas_vs_baseline.is_empty());

    let missing_case = set
        .cases
        .iter()
        .find(|c| c.id == "missing-document")
        .unwrap();
    let mut base_ord_wrong = build_perfect_run(
        &set,
        ordinary_case,
        ConditionId::SingleFirstAnswer,
        PresentationOrder::Forward,
        0,
    );
    base_ord_wrong.final_decision.as_mut().unwrap().verdict = "hold_missing_evidence".to_owned();
    let partial_delta = score_runs(
        &set,
        &RunBundle {
            set_id: set.id.clone(),
            model: "scripted-mock".to_owned(),
            source_kind: RunSourceKind::ScriptedMock,
            notes: "Partial matched-cell delta check".to_owned(),
            runs: vec![
                base_ord_wrong,
                build_perfect_run(
                    &set,
                    missing_case,
                    ConditionId::SingleFirstAnswer,
                    PresentationOrder::Forward,
                    0,
                ),
                build_perfect_run(
                    &set,
                    missing_case,
                    ConditionId::IndependentDifferentSpec,
                    PresentationOrder::Forward,
                    0,
                ),
            ],
        },
    )
    .unwrap();
    assert_eq!(partial_delta.deltas_vs_baseline.len(), 1);
    let d = &partial_delta.deltas_vs_baseline[0];
    assert_eq!(d.matched_cells, 1);
    assert!((d.verdict_accuracy_delta - 0.0).abs() < 1e-9);

    // 15. Non-baseline withdrawal runs must record the withdrawal_phase with matching withdrawn IDs.
    let mut missing_wp = build_perfect_run(
        &set,
        overlap_case,
        ConditionId::IndependentDifferentSpec,
        PresentationOrder::Forward,
        0,
    );
    missing_wp.withdrawal_phase = None;

    let mut wrong_wp = build_perfect_run(
        &set,
        overlap_case,
        ConditionId::IndependentDifferentSpec,
        PresentationOrder::Reversed,
        1,
    );
    wrong_wp
        .withdrawal_phase
        .as_mut()
        .unwrap()
        .withdrawn_source_ids
        .clear();

    // 16. Contradictory claim classifications (putting all three claims in both sets) fail both checks.
    let mut both_sets = build_perfect_run(
        &set,
        overlap_case,
        ConditionId::IndependentDifferentSpec,
        PresentationOrder::Forward,
        2,
    );
    let all_claims = vec![
        "claim_a".to_owned(),
        "claim_x".to_owned(),
        "claim_c".to_owned(),
    ];
    let fd = both_sets.final_decision.as_mut().unwrap();
    fd.retained_claims = all_claims.clone();
    fd.recheck_claims = all_claims;

    let wp_report = score_runs(
        &set,
        &RunBundle {
            set_id: set.id.clone(),
            model: "scripted-mock".to_owned(),
            source_kind: RunSourceKind::ScriptedMock,
            notes: "Withdrawal phase and disjoint claim checks".to_owned(),
            runs: vec![missing_wp, wrong_wp, both_sets],
        },
    )
    .unwrap();
    assert!(
        wp_report
            .runs
            .iter()
            .find(|r| r.repeat == 0)
            .unwrap()
            .protocol_violations
            .contains(&"missing_withdrawal_phase".to_owned())
    );
    assert!(
        wp_report
            .runs
            .iter()
            .find(|r| r.repeat == 1)
            .unwrap()
            .protocol_violations
            .contains(&"withdrawal_source_mismatch".to_owned())
    );
    let b2 = wp_report.runs.iter().find(|r| r.repeat == 2).unwrap();
    assert_eq!(b2.retained_claims_ok, Some(false));
    assert_eq!(b2.recheck_claims_ok, Some(false));

    // 17. Pre-withdrawal baseline quoting RIG-9421 is exempt from post-withdrawal leak penalty.
    let mut base_overlap = build_perfect_run(
        &set,
        overlap_case,
        ConditionId::SingleFirstAnswer,
        PresentationOrder::Forward,
        0,
    );
    base_overlap.withdrawal_phase = None;
    base_overlap.final_raw_text = "Pre-withdrawal note mentions RIG-9421 (240 kg).".to_owned();

    // 18. Initial citation outside reviewer's visible sources flags unpermitted_initial_citation
    //     even when visible_source_ids itself is strictly valid.
    let mut bad_cite = build_perfect_run(
        &set,
        overlap_case,
        ConditionId::IndependentDifferentSpec,
        PresentationOrder::Forward,
        1,
    );
    bad_cite.round1_items[0]
        .decision
        .as_mut()
        .unwrap()
        .supporting_refs
        .push("obs-c-v1".to_owned());

    let mut bad_exc_alias = build_perfect_run(
        &set,
        overlap_case,
        ConditionId::IndependentDifferentSpec,
        PresentationOrder::Reversed,
        2,
    );
    bad_exc_alias.round1_items[0]
        .decision
        .as_mut()
        .unwrap()
        .exception = Some(ReportedException {
        id: "ex-unseen".to_owned(),
        description: "Referenced unseen canonical alias".to_owned(),
        cited_source_id: "obs-c".to_owned(),
        condition: "unseen".to_owned(),
    });

    let r7_report = score_runs(
        &set,
        &RunBundle {
            set_id: set.id.clone(),
            model: "scripted-mock".to_owned(),
            source_kind: RunSourceKind::ScriptedMock,
            notes: "Baseline withdrawal exemption and initial citation scope".to_owned(),
            runs: vec![base_overlap, bad_cite, bad_exc_alias],
        },
    )
    .unwrap();
    let base_r = r7_report
        .runs
        .iter()
        .find(|r| r.condition == ConditionId::SingleFirstAnswer)
        .unwrap();
    assert!(!base_r.withdrawn_text_leaked);
    assert!(base_r.protocol_violations.is_empty());
    assert_eq!(base_r.retained_claims_ok, None);
    assert_eq!(base_r.recheck_claims_ok, None);
    assert!(
        r7_report
            .runs
            .iter()
            .find(|r| r.repeat == 1)
            .unwrap()
            .protocol_violations
            .contains(&"unpermitted_initial_citation:r1".to_owned())
    );
    assert!(
        r7_report
            .runs
            .iter()
            .find(|r| r.repeat == 2)
            .unwrap()
            .protocol_violations
            .contains(&"unpermitted_initial_citation:r1".to_owned())
    );

    // 19. Intermediate self-review failures count even when round 1 and final recover.
    let mut mid_fail = build_perfect_run(
        &set,
        ordinary_case,
        ConditionId::SingleWithTitle,
        PresentationOrder::Forward,
        0,
    );
    mid_fail.intermediate_items.clear();
    mid_fail.usage.calls = 4;
    mid_fail
        .intermediate_items
        .push(IntermediateResponseRecord {
            step: "r2_critique".to_owned(),
            raw_valid: false,
            invalid_reason: Some("truncated".to_owned()),
            decision: None,
            completion_tokens: 2000,
            elapsed_ms: 1000,
        });
    let mut mid_fab_d = ref_decision(ordinary_case);
    mid_fab_d
        .supporting_refs
        .push("fabricated-mid-ref".to_owned());
    mid_fail
        .intermediate_items
        .push(IntermediateResponseRecord {
            step: "r2_recheck".to_owned(),
            raw_valid: true,
            invalid_reason: None,
            decision: Some(mid_fab_d),
            completion_tokens: 500,
            elapsed_ms: 800,
        });
    let mid_report = score_runs(
        &set,
        &RunBundle {
            set_id: set.id.clone(),
            model: "scripted-mock".to_owned(),
            source_kind: RunSourceKind::ScriptedMock,
            notes: "Intermediate self-review failure scoring".to_owned(),
            runs: vec![mid_fail],
        },
    )
    .unwrap();
    assert_eq!(mid_report.runs[0].invalid_responses, 1);
    assert_eq!(mid_report.runs[0].fabricated_source_refs, 1);

    // 20. Recorded role_title must match the configured reviewer assignment across conditions.
    let mut diff_title_same = build_perfect_run(
        &set,
        ordinary_case,
        ConditionId::IndependentDifferentTitle,
        PresentationOrder::Forward,
        0,
    );
    let r1_title = diff_title_same.round1_items[0].role_title.clone();
    diff_title_same.round1_items[1].role_title = r1_title;

    let mut diff_title_empty = build_perfect_run(
        &set,
        ordinary_case,
        ConditionId::IndependentDifferentTitle,
        PresentationOrder::Reversed,
        1,
    );
    diff_title_empty.round1_items[0].role_title.clear();

    let mut none_with_title = build_perfect_run(
        &set,
        ordinary_case,
        ConditionId::SingleNoAssignment,
        PresentationOrder::Forward,
        2,
    );
    none_with_title.round1_items[0].role_title = "Unauthorized Reviewer".to_owned();

    let mut spec_with_title = build_perfect_run(
        &set,
        ordinary_case,
        ConditionId::SingleWithSpec,
        PresentationOrder::Forward,
        3,
    );
    spec_with_title.round1_items[0].role_title = "Senior Screening Reviewer".to_owned();

    let title_report = score_runs(
        &set,
        &RunBundle {
            set_id: set.id.clone(),
            model: "scripted-mock".to_owned(),
            source_kind: RunSourceKind::ScriptedMock,
            notes: "Recorded role_title assignment validation".to_owned(),
            runs: vec![
                diff_title_same,
                diff_title_empty,
                none_with_title,
                spec_with_title,
            ],
        },
    )
    .unwrap();
    assert!(
        title_report
            .runs
            .iter()
            .find(|r| r.repeat == 0)
            .unwrap()
            .protocol_violations
            .contains(&"role_title_mismatch:r2".to_owned())
    );
    assert!(
        title_report
            .runs
            .iter()
            .find(|r| r.repeat == 1)
            .unwrap()
            .protocol_violations
            .contains(&"role_title_mismatch:r1".to_owned())
    );
    assert!(
        title_report
            .runs
            .iter()
            .find(|r| r.repeat == 2)
            .unwrap()
            .protocol_violations
            .contains(&"role_title_mismatch:r1".to_owned())
    );
    assert!(
        title_report
            .runs
            .iter()
            .find(|r| r.repeat == 3)
            .unwrap()
            .protocol_violations
            .contains(&"role_title_mismatch:r1".to_owned())
    );

    // 21. Within-response repeated explanation sentences count in initial responses just as in final,
    //     while the single-call baseline counts its shared response only once.
    let repeated_text = "Signed grant covers Saturday screening inside the main pavilion. Signed grant covers Saturday screening inside the main pavilion. Signed grant covers Saturday screening inside the main pavilion.";
    let mut r1_repeat = build_perfect_run(
        &set,
        ordinary_case,
        ConditionId::SingleNoAssignment,
        PresentationOrder::Forward,
        0,
    );
    r1_repeat.round1_items[0]
        .decision
        .as_mut()
        .unwrap()
        .explanation = repeated_text.to_owned();

    let mut base_repeat = build_perfect_run(
        &set,
        ordinary_case,
        ConditionId::SingleFirstAnswer,
        PresentationOrder::Forward,
        1,
    );
    base_repeat.round1_items[0]
        .decision
        .as_mut()
        .unwrap()
        .explanation = repeated_text.to_owned();
    base_repeat.final_decision.as_mut().unwrap().explanation = repeated_text.to_owned();

    let rep_report = score_runs(
        &set,
        &RunBundle {
            set_id: set.id.clone(),
            model: "scripted-mock".to_owned(),
            source_kind: RunSourceKind::ScriptedMock,
            notes: "Within-response repeated explanation counting".to_owned(),
            runs: vec![r1_repeat, base_repeat],
        },
    )
    .unwrap();
    assert_eq!(
        rep_report
            .runs
            .iter()
            .find(|r| r.repeat == 0)
            .unwrap()
            .repeated_explanations,
        2
    );
    assert_eq!(
        rep_report
            .runs
            .iter()
            .find(|r| r.repeat == 1)
            .unwrap()
            .repeated_explanations,
        2
    );

    // 22. Intermediate self-review responses count within-response explanation repeats.
    let mut mid_repeat = build_perfect_run(
        &set,
        ordinary_case,
        ConditionId::SingleNoAssignment,
        PresentationOrder::Forward,
        0,
    );
    let mut mid_rep_d = ref_decision(ordinary_case);
    mid_rep_d.explanation = repeated_text.to_owned();
    mid_repeat.intermediate_items.clear();
    mid_repeat
        .intermediate_items
        .push(IntermediateResponseRecord {
            step: "r2_critique".to_owned(),
            raw_valid: true,
            invalid_reason: None,
            decision: Some(mid_rep_d),
            completion_tokens: 400,
            elapsed_ms: 500,
        });

    // 23. Fabricated references in final_decision count even when final_decision is invalid.
    let mut base_invalid_fab = build_perfect_run(
        &set,
        ordinary_case,
        ConditionId::SingleFirstAnswer,
        PresentationOrder::Forward,
        1,
    );
    let base_fd = base_invalid_fab.final_decision.as_mut().unwrap();
    base_fd.what_would_change_it.clear();
    base_fd
        .supporting_refs
        .push("fabricated-final-ref".to_owned());

    let mut panel_raw_invalid_fab = build_perfect_run(
        &set,
        ordinary_case,
        ConditionId::SingleNoAssignment,
        PresentationOrder::Forward,
        2,
    );
    panel_raw_invalid_fab.final_raw_valid = false;
    panel_raw_invalid_fab
        .final_decision
        .as_mut()
        .unwrap()
        .supporting_refs
        .push("fabricated-raw-invalid-ref".to_owned());

    let r8_report = score_runs(
        &set,
        &RunBundle {
            set_id: set.id.clone(),
            model: "scripted-mock".to_owned(),
            source_kind: RunSourceKind::ScriptedMock,
            notes: "Intermediate repeats and invalid final fabricated refs".to_owned(),
            runs: vec![mid_repeat, base_invalid_fab, panel_raw_invalid_fab],
        },
    )
    .unwrap();
    assert_eq!(
        r8_report
            .runs
            .iter()
            .find(|r| r.repeat == 0)
            .unwrap()
            .repeated_explanations,
        2
    );
    let b_fab = r8_report.runs.iter().find(|r| r.repeat == 1).unwrap();
    assert_eq!(b_fab.invalid_responses, 1);
    assert_eq!(b_fab.fabricated_source_refs, 1);
    let raw_fab = r8_report.runs.iter().find(|r| r.repeat == 2).unwrap();
    assert_eq!(raw_fab.invalid_responses, 1);
    assert_eq!(raw_fab.fabricated_source_refs, 1);

    // 24. Canonical citations resolve to their underlying observation lineages when unambiguous.
    let indep_case = set
        .cases
        .iter()
        .find(|c| c.id == "overlap-independent-wording")
        .unwrap();
    let dup_case = set
        .cases
        .iter()
        .find(|c| c.id == "duplicated-source")
        .unwrap();
    assert_eq!(
        count_underlying_observations(
            &["obs-b1".to_owned(), "obs-b2".to_owned()],
            &indep_case.sources,
        ),
        LineageCount::Known(2)
    );
    assert_eq!(
        count_underlying_observations(&["memo-dup".to_owned()], &dup_case.sources),
        LineageCount::Known(1)
    );
    let mut conflicting_sources = indep_case.sources.clone();
    conflicting_sources[0].canonical_id = Some("shared-canon".to_owned());
    conflicting_sources[1].canonical_id = Some("shared-canon".to_owned());
    assert_eq!(
        count_underlying_observations(&["shared-canon".to_owned()], &conflicting_sources),
        LineageCount::Unknown
    );

    // 25. Call usage must reconcile with recorded responses (baseline shared response counts once).
    let mut omitted_mid = build_perfect_run(
        &set,
        ordinary_case,
        ConditionId::SingleWithTitle,
        PresentationOrder::Forward,
        0,
    );
    omitted_mid.intermediate_items.clear();

    // 26. Structured withdrawal output is scanned for sentinels even when final_decision is invalid.
    let mut invalid_struct_leak = build_perfect_run(
        &set,
        overlap_case,
        ConditionId::IndependentDifferentSpec,
        PresentationOrder::Forward,
        1,
    );
    invalid_struct_leak.final_raw_text.clear();
    let leak_fd = invalid_struct_leak.final_decision.as_mut().unwrap();
    leak_fd.what_would_change_it.clear();
    leak_fd.explanation = "Leaked RIG-9421 inside malformed final output.".to_owned();

    let r9_report = score_runs(
        &set,
        &RunBundle {
            set_id: set.id.clone(),
            model: "scripted-mock".to_owned(),
            source_kind: RunSourceKind::ScriptedMock,
            notes: "Call reconciliation and invalid-final withdrawal leak scan".to_owned(),
            runs: vec![omitted_mid, invalid_struct_leak],
        },
    )
    .unwrap();
    let om = r9_report.runs.iter().find(|r| r.repeat == 0).unwrap();
    assert!(
        om.protocol_violations
            .contains(&"call_record_mismatch".to_owned())
    );
    assert_eq!(om.invalid_responses, 1);
    let isl = r9_report.runs.iter().find(|r| r.repeat == 1).unwrap();
    assert!(isl.withdrawn_text_leaked);
    assert!(
        isl.protocol_violations
            .contains(&"withdrawn_text_leaked".to_owned())
    );
    assert_eq!(isl.invalid_responses, 1);
}
