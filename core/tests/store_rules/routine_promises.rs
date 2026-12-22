use tokio_postgres::error::SqlState;

use crate::*;

const SETUP: &str = "INSERT INTO world.agents (agent_id, model) VALUES ('alpha', 'test-model');
    INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
        VALUES ('00000000-0000-0000-0000-000000000c78', 'alpha', 'app', 'Alpha.');";

#[tokio::test]
async fn routine_promises_enforce_occurrence_uniqueness_and_end_reason_invariants() {
    let (_db, owner) = open_owner("routine_promises_rules").await;
    exec(&owner, SETUP).await;

    exec(
        &owner,
        "INSERT INTO public.routines (
             routine_id, keeper, conversation_id, name, kind, cron, zone, prompt, state, next_due,
             occurrence_key, volunteered, promised_report_at, stop_condition
         ) VALUES (
             '00000000-0000-0000-0000-000000000e78', 'alpha', '00000000-0000-0000-0000-000000000c78',
             'monthly-audit', 'routine', '0 9 1 * *', 'UTC', 'Audit.', 'on', '2030-01-01T09:00:00Z',
             'audit:2030-01', true, '2030-01-01T10:00:00Z', 'Owner archived account'
         );",
    )
    .await;

    refused! { &owner, SqlState::UNIQUE_VIOLATION =>
        "INSERT INTO public.routines (
             routine_id, keeper, conversation_id, name, kind, cron, zone, prompt, state, next_due,
             occurrence_key
         ) VALUES (
             '00000000-0000-0000-0000-000000000e79', 'alpha', '00000000-0000-0000-0000-000000000c78',
             'monthly-audit-dup', 'routine', '0 9 1 * *', 'UTC', 'Audit.', 'on', '2030-01-01T09:00:00Z',
             'audit:2030-01'
         )";
    }

    refused! { &owner, SqlState::CHECK_VIOLATION =>
        // Unattainable requires evidence, non-empty alternatives without blanks/NULLs, and a report uid.
        "INSERT INTO public.routines (
             routine_id, keeper, conversation_id, name, kind, zone, prompt, state, next_due,
             end_reason, ended_at
         ) VALUES (
             '00000000-0000-0000-0000-000000000e80', 'alpha', '00000000-0000-0000-0000-000000000c78',
             'bad-unatt-empty', 'follow_up', 'UTC', 'Check.', 'ended', '2030-01-01T09:00:00Z',
             'unattainable', now()
         )";
        "INSERT INTO public.routines (
             routine_id, keeper, conversation_id, name, kind, zone, prompt, state, next_due,
             end_reason, end_evidence, end_alternatives, end_report_uid, ended_at
         ) VALUES (
             '00000000-0000-0000-0000-000000000e81', 'alpha', '00000000-0000-0000-0000-000000000c78',
             'bad-unatt-null-alt', 'follow_up', 'UTC', 'Check.', 'ended', '2030-01-01T09:00:00Z',
             'unattainable', 'API removed', ARRAY[NULL]::text[], 'core:routine-unattainable:1', now()
         )";
        "INSERT INTO public.routines (
             routine_id, keeper, conversation_id, name, kind, zone, prompt, state, next_due,
             end_reason, end_evidence, end_alternatives, end_report_uid, ended_at
         ) VALUES (
             '00000000-0000-0000-0000-000000000e82', 'alpha', '00000000-0000-0000-0000-000000000c78',
             'bad-unatt-blank-alt', 'follow_up', 'UTC', 'Check.', 'ended', '2030-01-01T09:00:00Z',
             'unattainable', 'API removed', ARRAY[''], 'core:routine-unattainable:2', now()
         )";
        // Non-unattainable rows cannot carry end_alternatives or end_report_uid.
        "INSERT INTO public.routines (
             routine_id, keeper, conversation_id, name, kind, zone, prompt, state, next_due,
             end_reason, end_alternatives, ended_at
         ) VALUES (
             '00000000-0000-0000-0000-000000000e83', 'alpha', '00000000-0000-0000-0000-000000000c78',
             'bad-fulfilled-alts', 'follow_up', 'UTC', 'Check.', 'ended', '2030-01-01T09:00:00Z',
             'fulfilled', ARRAY['Alt'], now()
         )";
        "INSERT INTO public.routines (
             routine_id, keeper, conversation_id, name, kind, zone, prompt, state, next_due,
             end_alternatives
         ) VALUES (
             '00000000-0000-0000-0000-000000000e84', 'alpha', '00000000-0000-0000-0000-000000000c78',
             'bad-active-alts', 'follow_up', 'UTC', 'Check.', 'waiting', '2030-01-01T09:00:00Z',
             ARRAY['Alt']
         )";
        // stop_condition_met requires a routine with stop_condition and end_evidence.
        "INSERT INTO public.routines (
             routine_id, keeper, conversation_id, name, kind, cron, zone, prompt, state, next_due,
             end_reason, end_evidence, ended_at
         ) VALUES (
             '00000000-0000-0000-0000-000000000e85', 'alpha', '00000000-0000-0000-0000-000000000c78',
             'bad-stop-no-cond', 'routine', '0 9 * * *', 'UTC', 'Audit.', 'ended', '2030-01-01T09:00:00Z',
             'stop_condition_met', 'Done', now()
         )";
        // follow_up rejects promised_report_at and stop_condition.
        "INSERT INTO public.routines (
             routine_id, keeper, conversation_id, name, kind, zone, prompt, state, next_due,
             promised_report_at
         ) VALUES (
             '00000000-0000-0000-0000-000000000e86', 'alpha', '00000000-0000-0000-0000-000000000c78',
             'bad-fu-promised', 'follow_up', 'UTC', 'Check.', 'waiting', '2030-01-01T09:00:00Z',
             '2030-01-01T10:00:00Z'
         )";
        // promised_reported_at cannot be set without promised_report_at.
        "INSERT INTO public.routines (
             routine_id, keeper, conversation_id, name, kind, cron, zone, prompt, state, next_due,
             promised_reported_at
         ) VALUES (
             '00000000-0000-0000-0000-000000000e87', 'alpha', '00000000-0000-0000-0000-000000000c78',
             'bad-reported-only', 'routine', '0 9 * * *', 'UTC', 'Audit.', 'on', '2030-01-01T09:00:00Z',
             '2030-01-01T10:00:00Z'
         )";
        // Terminal ended rows cannot carry external_wait_reason.
        "INSERT INTO public.routines (
             routine_id, keeper, conversation_id, name, kind, zone, prompt, state, next_due,
             external_wait_reason, end_reason, ended_at
         ) VALUES (
             '00000000-0000-0000-0000-000000000e88', 'alpha', '00000000-0000-0000-0000-000000000c78',
             'bad-ended-wait', 'follow_up', 'UTC', 'Check.', 'ended', '2030-01-01T09:00:00Z',
             'still waiting', 'user_stopped', now()
         )";
    }

    // Distinct period stays independent.
    exec(
        &owner,
        "INSERT INTO public.routines (
             routine_id, keeper, conversation_id, name, kind, cron, zone, prompt, state, next_due,
             occurrence_key
         ) VALUES (
             '00000000-0000-0000-0000-000000000e89', 'alpha', '00000000-0000-0000-0000-000000000c78',
             'monthly-audit-feb', 'routine', '0 9 1 * *', 'UTC', 'Audit.', 'on', '2030-02-01T09:00:00Z',
             'audit:2030-02'
         );",
    )
    .await;
}
