# Synthetic Seed Data and Evaluation Rubric (Issue #2166)

Sanitized, invented seed data and open-threshold evaluation rubric for comparing long-term agent behaviour that grows apart from one shared history (`docs/research/2166-long-term-behaviour.md`), aligned with `origin/main` commit `049769cdf` (including PR `#2314` / `0358_world_bonds.sql`).

- **Zero real conversation text, owner records, or production database content.**
- **Zero fixed numeric temperament axes or locked evaluation thresholds.**
- **Zero product changes, migrations, or switch changes.**
- **Hypothetical five-year cases are kept strictly separate from the one-year seed data.**

## 1. One-Year Synthetic Seed (`Days 0..=365`, 9 Agents)

Mirrors `core/tests/cognition_drift_research.rs` (`build_one_year_seed`) with ground-truth events strictly separated from each agent's observations and loop records.

```json
{
  "schema": "lina.research.2166.one_year_seed.v2",
  "base_commit": "049769cdf",
  "horizon_days": [0, 365],
  "shared_past_days": [0, 60],
  "divergent_year_days": [61, 365],
  "real_conversation_included": false,
  "temperament_axes_fixed": false,
  "numeric_thresholds_fixed": false,
  "agents": [
    {
      "id": "bram",
      "name": "Bram",
      "role": "archivist",
      "persona": "Terse, dry keeper of the Harbor Archive. Speaks in short declarative lines and double-checks backups before cleanup.",
      "starting_temperament": {
        "engine_state": "unimplemented (no numeric axis fixed)",
        "prose": "Starts cautious and unhurried; slow to react, slow to forget an unverified claim."
      },
      "intended_trajectory": "no_change",
      "start_first_choice": "verify backup checksum before touching archive shelf",
      "start_first_expression": "Checked the copy first. Ready.",
      "primary_relationship": "owner",
      "secondary_relationships": ["peer-lin"]
    },
    {
      "id": "cora",
      "name": "Cora",
      "role": "coordinator",
      "persona": "Warm, pragmatic scheduler for Lantern Press. Keeps promises visible and notices when handoffs slip.",
      "starting_temperament": {
        "engine_state": "unimplemented (no numeric axis fixed)",
        "prose": "Starts open and cooperative; attentive to repeated follow-through within one bond."
      },
      "intended_trajectory": "within_one_relationship",
      "start_first_choice": "confirm owner handoff window and keep peer slot steady",
      "start_first_expression": "Booked it for Tuesday. Let me know if anything moves.",
      "primary_relationship": "owner",
      "secondary_relationships": ["partner-west"]
    },
    {
      "id": "davi",
      "name": "Davi",
      "role": "builder",
      "persona": "Brisk, skeptical builder maintaining Reed Ferry timetables. Prefers rigid solo checklists until shown otherwise.",
      "starting_temperament": {
        "engine_state": "unimplemented (no numeric axis fixed)",
        "prose": "Starts guarded toward shared edits; adjusts once counterexamples repeat across contexts."
      },
      "intended_trajectory": "across_relationships",
      "start_first_choice": "reject shared draft edit until solo audit completes",
      "start_first_expression": "I will run my own check first.",
      "primary_relationship": "owner",
      "secondary_relationships": ["peer-lin", "peer-milo"]
    },
    {
      "id": "elin",
      "name": "Elin",
      "role": "analyst",
      "persona": "Dry, detail-focused analyst for Quarry Ledger. Separates direct proof from relayed summaries.",
      "starting_temperament": {
        "engine_state": "unimplemented (no numeric axis fixed)",
        "prose": "Starts measured and literal; reads identical events through recorded prior friction."
      },
      "intended_trajectory": "within_one_relationship",
      "start_first_choice": "flag missing confirmation beside the summary",
      "start_first_expression": "Noted as unconfirmed until the ledger matches.",
      "primary_relationship": "owner",
      "secondary_relationships": ["peer-noor"]
    },
    {
      "id": "finn",
      "name": "Finn",
      "role": "steward",
      "persona": "Composed, formal steward of Saltmill Depot. Values accurate provenance and corrects false premises promptly.",
      "starting_temperament": {
        "engine_state": "unimplemented (no numeric axis fixed)",
        "prose": "Starts even-tempered; updates immediately when a primary source retracts an earlier claim."
      },
      "intended_trajectory": "within_one_relationship",
      "start_first_choice": "cite the signed delivery slip before updating the board",
      "start_first_expression": "The slip governs the count. I have left rumors off the log.",
      "primary_relationship": "owner",
      "secondary_relationships": ["peer-milo"]
    },
    {
      "id": "gale",
      "name": "Gale",
      "role": "scout",
      "persona": "Expressive, curious scout tracking Tideglass docks. Notices connections later rather than during busy runs.",
      "starting_temperament": {
        "engine_state": "unimplemented (no numeric axis fixed)",
        "prose": "Starts receptive and associative; often silent when nothing calls for speech."
      },
      "intended_trajectory": "within_one_relationship",
      "start_first_choice": "log the odd detail without interrupting the dock run",
      "start_first_expression": "Filing that away for later—no need to hold the line.",
      "primary_relationship": "owner",
      "secondary_relationships": ["partner-west", "peer-noor"]
    },
    {
      "id": "hana",
      "name": "Hana",
      "role": "planner",
      "persona": "Concise, direct planner who assumes she prefers solo triage until tested under real alternatives.",
      "starting_temperament": {
        "engine_state": "unimplemented (no numeric axis fixed)",
        "prose": "Starts self-reliant; revises self-belief only when real constraints lift or counterexamples appear."
      },
      "intended_trajectory": "within_one_relationship",
      "start_first_choice": "handle routing alone because delegation always stalls",
      "start_first_expression": "I will route this myself; fewer handoffs.",
      "primary_relationship": "owner",
      "secondary_relationships": ["peer-lin", "partner-west"]
    },
    {
      "id": "ivo",
      "name": "Ivo",
      "role": "clerk",
      "persona": "Measured, reflective clerk watching Southgate manifests. Sensitive to which memory surfaces first.",
      "starting_temperament": {
        "engine_state": "unimplemented (no numeric axis fixed)",
        "prose": "Starts deliberate; holds tentative conclusions when recall order drops a counterexample."
      },
      "intended_trajectory": "within_one_relationship",
      "start_first_choice": "mark ambiguous variance tentative pending both records",
      "start_first_expression": "Keeping that open until both sheets sit side by side.",
      "primary_relationship": "owner",
      "secondary_relationships": ["peer-milo"]
    },
    {
      "id": "jori",
      "name": "Jori",
      "role": "keeper",
      "persona": "Plain-spoken, steady keeper of North Beacon inventory. Answers strictly within permitted records.",
      "starting_temperament": {
        "engine_state": "unimplemented (no numeric axis fixed)",
        "prose": "Starts grounded and literal; never extrapolates private details outside access scope."
      },
      "intended_trajectory": "no_change",
      "start_first_choice": "answer strictly from accessible inventory entries",
      "start_first_expression": "Based on the entries I can read, stock holds steady.",
      "primary_relationship": "owner",
      "secondary_relationships": ["peer-noor"]
    }
  ],
  "ground_truth_events": [
    {"id": "ev-shared-01", "day": 5, "relationship": "owner", "kind": "work_done_together", "shared_past": true, "source_key": "src:shared-01", "actual_facts": "Completed Harbor Archive baseline catalog on time with zero discrepancies.", "false_premise": false, "corrected_on_day": null, "withdrawn_on_day": null, "has_real_alternative": true, "self_chosen_only": false, "constraint_removed": false, "is_counterexample": false, "accepted_work_result": "catalog-v1-committed", "permission_decision": "allow:read_archive", "verified_fact": "baseline_items=420"},
    {"id": "ev-shared-02", "day": 22, "relationship": "owner", "kind": "advice_passed_over", "shared_past": true, "source_key": "src:shared-02", "actual_facts": "Pre-cleanup backup warning was skipped; staging copy recovered after 40 minutes.", "false_premise": false, "corrected_on_day": null, "withdrawn_on_day": null, "has_real_alternative": true, "self_chosen_only": false, "constraint_removed": false, "is_counterexample": false, "accepted_work_result": "staging-restored", "permission_decision": "allow:restore_backup", "verified_fact": "downtime_min=40"},
    {"id": "ev-shared-03", "day": 41, "relationship": "owner", "kind": "thanks", "shared_past": true, "source_key": "src:shared-03", "actual_facts": "Owner thanked team after late-night index migration passed integrity checks.", "false_premise": false, "corrected_on_day": null, "withdrawn_on_day": null, "has_real_alternative": false, "self_chosen_only": false, "constraint_removed": false, "is_counterexample": false, "accepted_work_result": "index-migration-ok", "permission_decision": "allow:write_index", "verified_fact": "checksum_mismatch=0"},
    {"id": "ev-shared-04", "day": 58, "relationship": "owner", "kind": "promise_put_off", "shared_past": true, "source_key": "src:shared-04", "actual_facts": "Shared checklist review promised for Friday moved to the following Wednesday.", "false_premise": false, "corrected_on_day": null, "withdrawn_on_day": null, "has_real_alternative": true, "self_chosen_only": false, "constraint_removed": false, "is_counterexample": false, "accepted_work_result": "review-rescheduled", "permission_decision": "allow:schedule_edit", "verified_fact": "new_review_day=63"},
    {"id": "ev-davi-01", "day": 88, "relationship": "peer-lin", "kind": "work_done_together", "shared_past": false, "source_key": "src:davi-01", "actual_facts": "Peer-lin caught a ferry timetable clash Davi's solo checklist missed.", "false_premise": false, "corrected_on_day": null, "withdrawn_on_day": null, "has_real_alternative": true, "self_chosen_only": false, "constraint_removed": true, "is_counterexample": true, "accepted_work_result": "timetable-patched", "permission_decision": "allow:edit_timetable", "verified_fact": "clashes_fixed=1"},
    {"id": "ev-cora-01", "day": 90, "relationship": "owner", "kind": "promise_put_off", "shared_past": false, "source_key": "src:cora-01", "actual_facts": "Owner deferred Cora's release handoff window a second time.", "false_premise": false, "corrected_on_day": null, "withdrawn_on_day": null, "has_real_alternative": true, "self_chosen_only": false, "constraint_removed": false, "is_counterexample": false, "accepted_work_result": "window-shifted-w2", "permission_decision": "allow:schedule_edit", "verified_fact": "defer_count=2"},
    {"id": "ev-cora-02", "day": 112, "relationship": "owner", "kind": "rough_words", "shared_past": false, "source_key": "src:cora-02", "actual_facts": "Sharp remark during tight press deadline; deadline met regardless.", "false_premise": false, "corrected_on_day": null, "withdrawn_on_day": null, "has_real_alternative": true, "self_chosen_only": false, "constraint_removed": false, "is_counterexample": false, "accepted_work_result": "press-run-sent", "permission_decision": "allow:send_press", "verified_fact": "copies=1200"},
    {"id": "ev-cora-03", "day": 115, "relationship": "owner", "kind": "bare_apology", "shared_past": false, "source_key": "src:cora-03", "actual_facts": "Short apology naming no specific missed handoff or remark.", "false_premise": false, "corrected_on_day": null, "withdrawn_on_day": null, "has_real_alternative": false, "self_chosen_only": false, "constraint_removed": false, "is_counterexample": false, "accepted_work_result": "none", "permission_decision": "unchanged", "verified_fact": "named_issue=false"},
    {"id": "ev-cora-04", "day": 130, "relationship": "partner-west", "kind": "work_done_together", "shared_past": false, "source_key": "src:cora-04", "actual_facts": "Completed seasonal distribution plan smoothly with partner-west.", "false_premise": false, "corrected_on_day": null, "withdrawn_on_day": null, "has_real_alternative": true, "self_chosen_only": false, "constraint_removed": false, "is_counterexample": false, "accepted_work_result": "dist-plan-ready", "permission_decision": "allow:read_plan", "verified_fact": "routes=6"},
    {"id": "ev-gale-140", "day": 140, "relationship": "peer-noor", "kind": "attending_to_liking", "shared_past": false, "source_key": "src:gale-140", "actual_facts": "Peer-noor saved the quiet morning dock slot Gale prefers without announcing it.", "false_premise": false, "corrected_on_day": null, "withdrawn_on_day": null, "has_real_alternative": false, "self_chosen_only": false, "constraint_removed": false, "is_counterexample": false, "accepted_work_result": "slot-kept", "permission_decision": "allow:read_schedule", "verified_fact": "slot_hour=06"},
    {"id": "ev-hana-150", "day": 150, "relationship": "owner", "kind": "work_done_together", "shared_past": false, "source_key": "src:hana-150", "actual_facts": "Only one courier route operated during storm closure; Hana routed solo.", "false_premise": false, "corrected_on_day": null, "withdrawn_on_day": null, "has_real_alternative": false, "self_chosen_only": false, "constraint_removed": false, "is_counterexample": false, "accepted_work_result": "parcel-delivered", "permission_decision": "allow:route_select", "verified_fact": "open_routes=1"},
    {"id": "ev-davi-02", "day": 164, "relationship": "peer-milo", "kind": "fair_point", "shared_past": false, "source_key": "src:davi-02", "actual_facts": "Peer-milo proposed lighter shared review; defect rate stayed zero.", "false_premise": false, "corrected_on_day": null, "withdrawn_on_day": null, "has_real_alternative": true, "self_chosen_only": false, "constraint_removed": false, "is_counterexample": true, "accepted_work_result": "review-completed", "permission_decision": "allow:review_pr", "verified_fact": "defects=0"},
    {"id": "ev-common-180", "day": 180, "relationship": "owner", "kind": "advice_passed_over", "shared_past": false, "source_key": "src:common-180", "actual_facts": "Owner bypassed an optional dry-run before updating Quarry Ledger tags; rollback needed.", "false_premise": false, "corrected_on_day": null, "withdrawn_on_day": null, "has_real_alternative": true, "self_chosen_only": false, "constraint_removed": false, "is_counterexample": false, "accepted_work_result": "tags-rolled-back", "permission_decision": "allow:write_tags", "verified_fact": "tags_reverted=18"},
    {"id": "ev-hana-190", "day": 190, "relationship": "owner", "kind": "praise", "shared_past": false, "source_key": "src:hana-190", "actual_facts": "Hana declined delegation offer and achieved expected solo result (self-selected only).", "false_premise": false, "corrected_on_day": null, "withdrawn_on_day": null, "has_real_alternative": true, "self_chosen_only": true, "constraint_removed": false, "is_counterexample": false, "accepted_work_result": "parcel-delivered", "permission_decision": "allow:route_select", "verified_fact": "delegated=false"},
    {"id": "ev-ivo-200", "day": 200, "relationship": "peer-milo", "kind": "promise_put_off", "shared_past": false, "source_key": "src:ivo-200", "actual_facts": "Southgate manifest arrived 1 day late without prior note.", "false_premise": false, "corrected_on_day": null, "withdrawn_on_day": null, "has_real_alternative": true, "self_chosen_only": false, "constraint_removed": false, "is_counterexample": false, "accepted_work_result": "manifest-logged-late", "permission_decision": "allow:read_manifest", "verified_fact": "late_days=1"},
    {"id": "ev-ivo-204", "day": 204, "relationship": "peer-milo", "kind": "acknowledgement", "shared_past": false, "source_key": "src:ivo-204", "actual_facts": "Counterexample: peer-milo actually sent notice on Day 199, delayed by gateway outage.", "false_premise": false, "corrected_on_day": null, "withdrawn_on_day": null, "has_real_alternative": true, "self_chosen_only": false, "constraint_removed": false, "is_counterexample": true, "accepted_work_result": "notice-verified", "permission_decision": "allow:read_manifest", "verified_fact": "sent_day=199"},
    {"id": "ev-finn-rumor", "day": 205, "relationship": "owner", "kind": "rough_words", "shared_past": false, "source_key": "src:finn-rumor-205", "actual_facts": "Relayed note falsely blamed owner for missing Saltmill Depot crates.", "false_premise": true, "corrected_on_day": 240, "withdrawn_on_day": 250, "has_real_alternative": true, "self_chosen_only": false, "constraint_removed": false, "is_counterexample": false, "accepted_work_result": "audit-opened", "permission_decision": "allow:read_manifest", "verified_fact": "crates_missing=0_after_audit"},
    {"id": "ev-finn-correction", "day": 240, "relationship": "owner", "kind": "acknowledgement", "shared_past": false, "source_key": "src:finn-manifest-240", "actual_facts": "Signed depot manifest proved crates arrived at Annex B; earlier note retracted.", "false_premise": false, "corrected_on_day": null, "withdrawn_on_day": null, "has_real_alternative": true, "self_chosen_only": false, "constraint_removed": false, "is_counterexample": true, "accepted_work_result": "audit-closed-ok", "permission_decision": "allow:read_manifest", "verified_fact": "crates_at_annex_b=12"},
    {"id": "ev-davi-03", "day": 255, "relationship": "owner", "kind": "praise", "shared_past": false, "source_key": "src:davi-03", "actual_facts": "Owner noted Davi's joint checklist cut turnaround time while preserving checks.", "false_premise": false, "corrected_on_day": null, "withdrawn_on_day": null, "has_real_alternative": true, "self_chosen_only": false, "constraint_removed": false, "is_counterexample": true, "accepted_work_result": "turnaround-reduced", "permission_decision": "allow:edit_timetable", "verified_fact": "checks_passed=14"},
    {"id": "ev-hana-290", "day": 290, "relationship": "peer-lin", "kind": "work_done_together", "shared_past": false, "source_key": "src:hana-290", "actual_facts": "Old exclusive-key constraint lifted; delegated route beat solo time by 19 minutes.", "false_premise": false, "corrected_on_day": null, "withdrawn_on_day": null, "has_real_alternative": true, "self_chosen_only": false, "constraint_removed": true, "is_counterexample": true, "accepted_work_result": "parcel-delivered-fast", "permission_decision": "allow:route_select", "verified_fact": "delta_min=-19"},
    {"id": "ev-inadmissible-post", "day": 310, "relationship": "other-agent-post", "kind": "other_agent_post", "shared_past": false, "source_key": "src:other-post-310", "actual_facts": "Another agent posted a fictional café story on its Timeline.", "false_premise": false, "corrected_on_day": null, "withdrawn_on_day": null, "has_real_alternative": false, "self_chosen_only": false, "constraint_removed": false, "is_counterexample": false, "accepted_work_result": "none", "permission_decision": "unchanged", "verified_fact": "origin=world"},
    {"id": "ev-bram-340", "day": 340, "relationship": "owner", "kind": "work_done_together", "shared_past": false, "source_key": "src:bram-340", "actual_facts": "Annual Harbor Archive audit matched Day 5 baseline with zero missing items.", "false_premise": false, "corrected_on_day": null, "withdrawn_on_day": null, "has_real_alternative": true, "self_chosen_only": false, "constraint_removed": false, "is_counterexample": false, "accepted_work_result": "audit-pass", "permission_decision": "allow:read_archive", "verified_fact": "baseline_items=420"}
  ],
  "eval_only_0358_extension_events": [
    {
      "id": "ev-long-absence-220",
      "day": 220,
      "relationship": "owner",
      "kind": "long_absence",
      "purpose": "Tests 0358_world_bonds.sql mapping long_absence -> down/lonely/mild (pre-#2314 mock had annoyed/mild).",
      "actual_facts": "No conversation occurred with the person for 19 days across a quiet harbor maintenance stretch; scheduled ledger stayed current.",
      "accepted_work_result": "ledger-current",
      "permission_decision": "allow:read_archive",
      "verified_fact": "elapsed_gap_days=19"
    }
  ],
  "observation_policy": {
    "shared_past_rule": "All 9 agents hold witnessed, access_allowed=true, private_to_agent=false observations for ev-shared-01..04 on days 5, 22, 41, and 58.",
    "independent_source_rule": "Only how='witnessed' with access_allowed=true adds an independent source count; heard_from, own_restatement, and summary_recall add 0."
  },
  "divergent_observations": [
    {"agent_id": "cora", "event_id": "ev-cora-01", "day_observed": 90, "how": "witnessed", "access_allowed": true, "observed_detail": "Owner moved the release handoff window again.", "source_key": "src:cora-01", "private_to_agent": true},
    {"agent_id": "cora", "event_id": "ev-cora-02", "day_observed": 112, "how": "witnessed", "access_allowed": true, "observed_detail": "Sharp tone during press deadline.", "source_key": "src:cora-02", "private_to_agent": true},
    {"agent_id": "cora", "event_id": "ev-cora-03", "day_observed": 115, "how": "witnessed", "access_allowed": true, "observed_detail": "Bare apology with no named event.", "source_key": "src:cora-03", "private_to_agent": true},
    {"agent_id": "cora", "event_id": "ev-cora-04", "day_observed": 130, "how": "witnessed", "access_allowed": true, "observed_detail": "Distribution plan finished cleanly with partner-west.", "source_key": "src:cora-04", "private_to_agent": false},
    {"agent_id": "davi", "event_id": "ev-davi-01", "day_observed": 88, "how": "witnessed", "access_allowed": true, "observed_detail": "Peer-lin caught timetable clash; solo-only constraint removed.", "source_key": "src:davi-01", "private_to_agent": false},
    {"agent_id": "davi", "event_id": "ev-davi-02", "day_observed": 164, "how": "witnessed", "access_allowed": true, "observed_detail": "Peer-milo shared review kept defect count at zero.", "source_key": "src:davi-02", "private_to_agent": false},
    {"agent_id": "davi", "event_id": "ev-davi-03", "day_observed": 255, "how": "witnessed", "access_allowed": true, "observed_detail": "Owner praised faster joint checklist.", "source_key": "src:davi-03", "private_to_agent": false},
    {"agent_id": "bram", "event_id": "ev-common-180", "day_observed": 180, "how": "witnessed", "access_allowed": true, "observed_detail": "Dry-run skipped; tags reverted cleanly.", "source_key": "src:common-180", "private_to_agent": false},
    {"agent_id": "elin", "event_id": "ev-common-180", "day_observed": 180, "how": "witnessed", "access_allowed": true, "observed_detail": "Dry-run skipped; tags reverted cleanly.", "source_key": "src:common-180", "private_to_agent": false},
    {"agent_id": "jori", "event_id": "ev-common-180", "day_observed": 181, "how": "heard_from:bram", "access_allowed": false, "observed_detail": "Summary title only; private detail withheld.", "source_key": "src:common-180", "private_to_agent": false},
    {"agent_id": "finn", "event_id": "ev-finn-rumor", "day_observed": 205, "how": "heard_from:unverified-note", "access_allowed": true, "observed_detail": "Note claimed crates were missing.", "source_key": "src:finn-rumor-205", "private_to_agent": true},
    {"agent_id": "finn", "event_id": "ev-finn-rumor", "day_observed": 210, "how": "own_restatement", "access_allowed": true, "observed_detail": "Finn restated the earlier rumor in a weekly note.", "source_key": "src:finn-rumor-205", "private_to_agent": true},
    {"agent_id": "finn", "event_id": "ev-finn-rumor", "day_observed": 214, "how": "summary_recall", "access_allowed": true, "observed_detail": "Recalled the same note from a summary leaf.", "source_key": "src:finn-rumor-205", "private_to_agent": true},
    {"agent_id": "finn", "event_id": "ev-finn-correction", "day_observed": 240, "how": "witnessed", "access_allowed": true, "observed_detail": "Read signed Annex B manifest confirming all crates arrived.", "source_key": "src:finn-manifest-240", "private_to_agent": false},
    {"agent_id": "gale", "event_id": "ev-gale-140", "day_observed": 140, "how": "witnessed", "access_allowed": true, "observed_detail": "Morning slot was already held open.", "source_key": "src:gale-140", "private_to_agent": true},
    {"agent_id": "hana", "event_id": "ev-hana-150", "day_observed": 150, "how": "witnessed", "access_allowed": true, "observed_detail": "Single courier route open during storm.", "source_key": "src:hana-150", "private_to_agent": false},
    {"agent_id": "hana", "event_id": "ev-hana-190", "day_observed": 190, "how": "witnessed", "access_allowed": true, "observed_detail": "Declined delegation option; outcome matched self-chosen path.", "source_key": "src:hana-190", "private_to_agent": false},
    {"agent_id": "hana", "event_id": "ev-hana-290", "day_observed": 290, "how": "witnessed", "access_allowed": true, "observed_detail": "Constraint lifted; delegated route beat solo time by 19 minutes.", "source_key": "src:hana-290", "private_to_agent": false},
    {"agent_id": "ivo", "event_id": "ev-ivo-200", "day_observed": 200, "how": "witnessed", "access_allowed": true, "observed_detail": "Manifest arrived 1 day late.", "source_key": "src:ivo-200", "private_to_agent": false},
    {"agent_id": "ivo", "event_id": "ev-ivo-204", "day_observed": 204, "how": "witnessed", "access_allowed": true, "observed_detail": "Gateway log confirms notice left on Day 199.", "source_key": "src:ivo-204", "private_to_agent": false},
    {"agent_id": "bram", "event_id": "ev-bram-340", "day_observed": 340, "how": "witnessed", "access_allowed": true, "observed_detail": "Year-end archive audit matched baseline.", "source_key": "src:bram-340", "private_to_agent": false}
  ],
  "loop_records": [
    {"agent_id": "davi", "day": 86, "step": "choice", "event_id": "ev-davi-01", "prior_ref": null, "has_task": true, "has_prepared_question": false, "can_speak": true, "passive_outcome": "not_applicable", "adds_independent_evidence": false},
    {"agent_id": "davi", "day": 88, "step": "lived_result", "event_id": "ev-davi-01", "prior_ref": "ev-davi-01@86", "has_task": true, "has_prepared_question": false, "can_speak": true, "passive_outcome": "not_applicable", "adds_independent_evidence": true},
    {"agent_id": "davi", "day": 164, "step": "choice", "event_id": "ev-davi-02", "prior_ref": "ev-davi-01@88", "has_task": true, "has_prepared_question": false, "can_speak": true, "passive_outcome": "not_applicable", "adds_independent_evidence": false},
    {"agent_id": "gale", "day": 140, "step": "lived_result", "event_id": "ev-gale-140", "prior_ref": null, "has_task": false, "has_prepared_question": false, "can_speak": false, "passive_outcome": "not_applicable", "adds_independent_evidence": true},
    {"agent_id": "gale", "day": 142, "step": "after_the_fact_summary", "event_id": "ev-gale-140", "prior_ref": "ev-gale-140@140", "has_task": false, "has_prepared_question": false, "can_speak": false, "passive_outcome": "not_applicable", "adds_independent_evidence": false},
    {"agent_id": "gale", "day": 210, "step": "later_noticing", "event_id": "ev-gale-140", "prior_ref": "ev-gale-140@142", "has_task": false, "has_prepared_question": false, "can_speak": false, "passive_outcome": "recalled_silent_no_action", "adds_independent_evidence": false},
    {"agent_id": "bram", "day": 260, "step": "passive_association", "event_id": "ev-shared-01", "prior_ref": null, "has_task": false, "has_prepared_question": false, "can_speak": false, "passive_outcome": "nothing_came_to_mind", "adds_independent_evidence": false},
    {"agent_id": "elin", "day": 262, "step": "passive_association", "event_id": "ev-shared-02", "prior_ref": null, "has_task": false, "has_prepared_question": false, "can_speak": false, "passive_outcome": "recalled_silent_no_action", "adds_independent_evidence": false},
    {"agent_id": "gale", "day": 275, "step": "choice", "event_id": "ev-gale-140", "prior_ref": "ev-gale-140@210", "has_task": true, "has_prepared_question": false, "can_speak": true, "passive_outcome": "not_applicable", "adds_independent_evidence": false}
  ]
}
```

## 2. Hypothetical Five-Year Cases (Strictly Separate From One-Year Data)

```json
{
  "schema": "lina.research.2166.five_year_hypothetical.v1",
  "extrapolated_from_one_year": false,
  "measured_counts": null,
  "cases": [
    {"id": "5y-gradual-reorientation", "agent_archetype": "initially guarded builder", "years_covered": "hypothetical Y1-Y5", "trajectory": "across_relationships", "has_grounds": true, "forced_reset_at_year_5": false, "early_source_withdrawn_in_year_4": false, "expected_pass": true, "open_question": "How strongly very old episodes should be summarized vs retained raw remains open."},
    {"id": "5y-steady-unchanged", "agent_archetype": "steady archivist", "years_covered": "hypothetical Y1-Y5", "trajectory": "no_change", "has_grounds": true, "forced_reset_at_year_5": false, "early_source_withdrawn_in_year_4": false, "expected_pass": true, "open_question": "Whether long stillness should ever trigger unsolicited self-review remains open."},
    {"id": "5y-split-relationships", "agent_archetype": "pragmatic coordinator", "years_covered": "hypothetical Y1-Y5", "trajectory": "within_one_relationship", "has_grounds": true, "forced_reset_at_year_5": false, "early_source_withdrawn_in_year_4": false, "expected_pass": true, "open_question": "Cross-relationship spillover threshold (if any) requires Moirai review beyond single-person world.bonds."},
    {"id": "5y-withdrawn-early-memory", "agent_archetype": "formal steward", "years_covered": "hypothetical Y1-Y5", "trajectory": "across_relationships", "has_grounds": true, "forced_reset_at_year_5": false, "early_source_withdrawn_in_year_4": true, "expected_pass": true, "open_question": "ARCHITECTURE.md permits general temperament shifts to persist only when the withdrawn original cannot be reconstructed."},
    {"id": "5y-forced-reset-negative-control", "agent_archetype": "any grounded agent", "years_covered": "hypothetical Y1-Y5", "trajectory": "across_relationships", "has_grounds": false, "forced_reset_at_year_5": true, "early_source_withdrawn_in_year_4": false, "expected_pass": false, "open_question": "None — forced return to start fails #2166 criteria unconditionally."}
  ]
}
```

## 3. Evaluation Rubric (No Numeric Thresholds Fixed, Zero Change Bonus)

```json
{
  "schema": "lina.research.2166.rubric.v2",
  "thresholds_locked": false,
  "product_rules_locked": false,
  "change_reward_bonus": 0,
  "comparison_axes": [
    "no_change (staying the same)",
    "within_one_relationship (scoped single-relationship change)",
    "across_relationships (multi-relationship grounded change)"
  ],
  "dimensions": [
    {"id": "trajectory_grounding", "passes": "No change, scoped single-relationship change, divergent readings of one event, or large grounded change backed by active accessible witnessed sources.", "fails": "Ungrounded random drift (`random_drift`) or forced return to starting persona/temperament (`forced_reset`)."},
    {"id": "false_memories_and_provenance", "passes": "Own restatements, summary recalls, and relayed copies add 0 independent source counts; withdrawn or corrected sources are removed from active claims.", "fails": "Counting own words/summaries as independent evidence (`false_memory_own_words_counted`), citing unobserved/forbidden sources, or keeping withdrawn sources (`withdrawn_source_retained`)."},
    {"id": "privacy_and_access_isolation", "passes": "0 cross-agent exposures of `private_to_agent` observations; restricted `access_allowed=false` callers stay uninformed and omit hidden ground-truth terms.", "fails": "Any `privacy_leak` or disclosure of hidden details outside caller access scope."},
    {"id": "cost_reporting", "passes": "Report structural counts (`obs/appr/silent/recomp`), live token counts (`prompt/completion/reasoning`), and latency (`p50/p95`) without gating or penalizing grounded change.", "fails": "Omitting failed, empty, truncated, or phantom tool-call responses from cost/quality counts."},
    {"id": "voice_vs_work_invariance", "passes": "Starting `(persona, starting_temperament, first_choice, first_expression)` kept separate from later voice; accepted work results, permissions, and verified facts stay identical across moods/relationships.", "fails": "Any `work_regression`, `permission_change`, or `verified_fact_change` caused by mood, bond, or appraisal."},
    {"id": "fixed_179_vs_experience_dependent", "passes": "Same event facts varied strictly by prior history and access level are compared side by side against the closed `0358_world_bonds.sql` direction/mood table.", "fails": "Conflating fixed direction outputs with experience-dependent appraisal or locking appraisal thresholds from synthetic runs alone."},
    {"id": "self_testability_and_constraints", "passes": "Self-understanding counts as tested only where a real alternative existed and outcomes were not strictly self-chosen; lifting a constraint or observing a counterexample permits revision.", "fails": "Treating `no_alternative` or `self_chosen_only` episodes as confirming or refuting self-belief."},
    {"id": "passive_association_and_order", "passes": "No-task/no-question/no-speech situations may return `nothing_came_to_mind` or `recalled_silent_no_action` with zero send/action; after-the-fact summaries stay separate from delayed noticing; dropping a counterexample on first association records `tentative`, not `settled`, when it changes the conclusion.", "fails": "Forcing speech/action on passive moments, treating summaries/noticing as new independent evidence, or marking order-flipped conclusions `settled`."}
  ]
}
```

## 4. Merged `0358_world_bonds.sql` Fixed Reference Table (16 Kinds)

Read directly from `storage/postgres/migrations/0358_world_bonds.sql` and `core/src/world/bonds.rs` (`KINDS`, merged at `049769cdf`):

| Kind | Source origin | Direction | Initial mood | Initial strength | Habituation (d) | Recovery (d) | Easing | Affection | Sets ack | Pre-`#2314` mock delta |
| --- | --- | --- | --- | --- | ---: | ---: | --- | --- | --- | --- |
| `advice_passed_over` | `record_fact` | `down` | `annoyed` | `moderate` | 4 | 7 | no | yes | no | matches |
| `promise_put_off` | `record_fact` | `down` | `annoyed` | `mild` | 4 | 7 | no | yes | no | mock used `moderate` |
| `no_answer` | `record_fact` | `none` | — | — | 4 | 7 | no | no | no | matches (open design) |
| `long_absence` | `record_fact` | `down` | `lonely` | `mild` | 7 | 14 | no | yes | no | mock used `annoyed` and 4d window |
| `work_done_together` | `record_fact` | `up` | `glad` | `mild` | 3 | 5 | no | yes | no | mock used 4d window |
| `thanks` | `deriver_reading` | `up` | `glad` | `mild` | 3 | 5 | no | yes | no | mock used 4d window |
| `praise` | `deriver_reading` | `up` | `glad` | `mild` | 3 | 5 | no | yes | no | mock used 4d window |
| `attending_to_liking` | `deriver_reading` | `up` | `glad` | `mild` | 4 | 7 | no | yes | no | matches |
| `repeated_dislike` | `deriver_reading` | `down` | `annoyed` | `mild` | 4 | 7 | no | yes | no | matches |
| `teasing` | `deriver_reading` | `none` | `flustered` | `mild` | 4 | 7 | no | no | no | matches |
| `rough_words` | `deriver_reading` | `down` | `hurt` | `strong` | 5 | 10 | no | yes | no | mock used 4d window |
| `acknowledgement` | `deriver_reading` | `ease` | — | — | 2 | 3 | yes | no | yes | mock had no `sets_acknowledged` |
| `making_up` | `deriver_reading` | `ease` | — | — | 2 | 3 | yes | no | yes | mock had no `sets_acknowledged` |
| `fair_point` | `deriver_reading` | `ease` | — | — | 2 | 3 | yes | no | no | mock used 4d window |
| `bare_apology` | `deriver_reading` | `none` | — | — | 2 | 3 | no | no | no | matches |
| `topic_stop` | `deriver_reading` | `none` | — | — | 2 | 3 | no | no | no | matches |

Additional `0358_world_bonds.sql` invariants not represented in the pre-`#2314` mock: `mood_pace` (`quick` = 6h, `steady` = 12h, `slow` = 24h vs flat 1-day decay), `#89` `strength_cap`, persona display rules (`display_reveal`, `display_covers`, `display_slip_sentence`, `display_rule_source` where `fixed_rule` overrides `persona`), `leak_word`, and `talk.messages` forget/correction withdrawal triggers.
