//! Consolidated integration tests for goals, handoffs, run briefs, verification, and routine ticks.

use lina_mock_magpie as magpie;
#[allow(dead_code)]
mod lina_node;
mod opening;
#[allow(dead_code, reason = "each suite uses the calls it needs")]
#[path = "support/passkey.rs"]
mod passkey;
#[path = "support/releases.rs"]
mod releases;
mod runner;
mod server;
mod support;

#[path = "goal_suite/acts.rs"]
mod acts;
#[path = "goal_suite/answer_retry.rs"]
mod answer_retry;
#[path = "goal_suite/common.rs"]
mod common;
#[path = "goal_suite/connection_wait.rs"]
mod connection_wait;
#[path = "goal_suite/driver.rs"]
mod driver;
#[path = "goal_suite/duty.rs"]
mod duty;
#[path = "goal_suite/forge_branch.rs"]
mod forge_branch;
#[path = "goal_suite/goal.rs"]
mod goal;
#[path = "goal_suite/goal_area.rs"]
mod goal_area;
#[path = "goal_suite/goal_ask.rs"]
mod goal_ask;
#[path = "goal_suite/goal_card.rs"]
mod goal_card;
#[path = "goal_suite/goal_context.rs"]
mod goal_context;
#[path = "goal_suite/goal_decision.rs"]
mod goal_decision;
#[path = "goal_suite/goal_digest.rs"]
mod goal_digest;
#[path = "goal_suite/goal_end.rs"]
mod goal_end;
#[path = "goal_suite/goal_expected.rs"]
mod goal_expected;
#[path = "goal_suite/goal_files.rs"]
mod goal_files;
#[path = "goal_suite/goal_ground.rs"]
mod goal_ground;
#[path = "goal_suite/goal_meta.rs"]
mod goal_meta;
#[path = "goal_suite/goal_nodes.rs"]
mod goal_nodes;
#[path = "goal_suite/goal_origin.rs"]
mod goal_origin;
#[path = "goal_suite/goal_owner.rs"]
mod goal_owner;
#[path = "goal_suite/goal_playbook.rs"]
mod goal_playbook;
#[path = "goal_suite/goal_read.rs"]
mod goal_read;
#[path = "goal_suite/goal_resend.rs"]
mod goal_resend;
#[path = "goal_suite/goal_resend_worker.rs"]
mod goal_resend_worker;
#[path = "goal_suite/goal_resume.rs"]
mod goal_resume;
#[path = "goal_suite/goal_todos.rs"]
mod goal_todos;
#[path = "goal_suite/goal_watch.rs"]
mod goal_watch;
#[path = "goal_suite/ground_wait.rs"]
mod ground_wait;
#[path = "goal_suite/handoff.rs"]
mod handoff;
#[path = "goal_suite/handoff_contract.rs"]
mod handoff_contract;
#[path = "goal_suite/judge_planning.rs"]
mod judge_planning;
#[path = "goal_suite/limit_wait.rs"]
mod limit_wait;
#[path = "goal_suite/multi_step.rs"]
mod multi_step;
#[path = "goal_suite/outcome.rs"]
mod outcome;
#[path = "goal_suite/outward.rs"]
mod outward;
#[path = "goal_suite/request_ledger.rs"]
mod request_ledger;
#[path = "goal_suite/review_window.rs"]
mod review_window;
#[path = "goal_suite/run_answers.rs"]
mod run_answers;
#[path = "goal_suite/run_brief.rs"]
mod run_brief;
#[path = "goal_suite/run_reads.rs"]
mod run_reads;
#[path = "goal_suite/stall.rs"]
mod stall;
#[path = "goal_suite/tick.rs"]
mod tick;
#[path = "goal_suite/turn_waits.rs"]
mod turn_waits;
#[path = "goal_suite/verify.rs"]
mod verify;
#[path = "goal_suite/view_tool.rs"]
mod view_tool;
#[path = "goal_suite/withdrawn_grounds.rs"]
mod withdrawn_grounds;
