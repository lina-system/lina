-- Bind a task deadline to a project milestone and one-time reminder (lina#1604).
-- Extends #1601 follow-up target kinds to include 'task', creates goals.task_deadlines, and
-- updates goals.items so task rows report their bound due date while keeping the date contract.
-- Rollback: recreate goals.items as in 0266_task_held_by.sql, drop goals.task_deadlines, remove
-- any follow_up rows with follow_up_target_kind = 'task', and restore
-- routines_follow_up_target_kind_check to ('goal', 'todo').

CREATE TABLE goals.task_deadlines (
    task_id uuid PRIMARY KEY REFERENCES goals.tasks ON DELETE CASCADE,
    milestone_id uuid NOT NULL,               -- opaque memory reference; no cross-schema FK
    claim_id uuid,                            -- the claim this value was computed from
    due_at timestamptz,
    due_date date,
    zone text,
    lead interval NOT NULL DEFAULT '0',       -- task due = milestone due - lead
    reminder_lead interval NOT NULL DEFAULT '1 day',
    reminder_at time,                         -- local time of day; NULL keeps the due time
    follow_up_id uuid UNIQUE,                 -- #1601 one-time follow-up, target_kind 'task'
    version bigint NOT NULL DEFAULT 1,        -- raised by every edit
    auto_version bigint NOT NULL DEFAULT 1,   -- version last written by bind or reconciliation
    reminder_auto_version bigint NOT NULL DEFAULT 1,
    edit_origin text NOT NULL CHECK (edit_origin IN ('person', 'agent', 'reconciliation')),
    updated_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    CHECK (num_nonnulls(due_at, due_date) <= 1),
    CHECK (zone IS NULL OR btrim(zone) <> ''),
    CHECK (due_at IS NULL OR zone IS NOT NULL),
    CHECK (version >= 1 AND auto_version >= 1 AND reminder_auto_version >= 1)
);

CREATE INDEX task_deadlines_milestone_idx
    ON goals.task_deadlines (milestone_id);

GRANT SELECT, INSERT, UPDATE ON goals.task_deadlines TO lina_app;

ALTER TABLE public.routines
    DROP CONSTRAINT routines_follow_up_target_kind_check,
    ADD CONSTRAINT routines_follow_up_target_kind_check
        CHECK (follow_up_target_kind IN ('goal', 'todo', 'task'));

CREATE OR REPLACE VIEW goals.items WITH (security_invoker = true) AS
SELECT g.goal_id AS item_id, 'goal'::text AS kind, g.title, s.reading AS state,
       CASE WHEN s.reading = 'stuck' THEN '{}' ELSE s.detail END, s.since, g.line,
       g.agent, NULL::text AS doer, false AS on_person, NULL::uuid AS goal_id, NULL::uuid AS task_id,
       g.conversation_id, g.due, g.created_at AS born, 0 AS n, s.waits
FROM goals.goals g JOIN goals.goal_stand s USING (goal_id)
UNION ALL
SELECT t.task_id, 'task', t.title,
       CASE WHEN t.state <> 'planned' THEN t.state
            WHEN EXISTS (SELECT FROM goals.todos w WHERE (w.task_id = t.task_id OR w.todo_id = ANY(t.held_by))
                         AND w.state = 'open') THEN 'waiting'
            WHEN runs.since IS NULL THEN 'not_started'
            WHEN g.state = 'stopped' THEN 'stopped'
            WHEN runs.active THEN 'running'
            ELSE 'waiting' END,
       CASE WHEN t.state = 'planned'
            THEN ARRAY(SELECT w.what FROM goals.todos w
                       WHERE (w.task_id = t.task_id OR w.todo_id = ANY(t.held_by)) AND w.state = 'open'
                       ORDER BY w.created_at)
            ELSE '{}' END,
       greatest(t.state_at, runs.since, CASE WHEN t.state = 'planned' AND runs.since IS NOT NULL THEN g.state_at END,
                (SELECT max(w.state_at) FROM goals.todos w WHERE w.task_id = t.task_id OR w.todo_id = ANY(t.held_by))),
       t.line,
       g.agent, t.doer, false, t.goal_id, NULL, g.conversation_id,
       coalesce(d.due_date, (d.due_at AT TIME ZONE d.zone)::date),
       g.created_at, t.n,
       '[]'::jsonb
FROM goals.tasks t JOIN goals.goals g USING (goal_id)
LEFT JOIN goals.task_deadlines d ON d.task_id = t.task_id
CROSS JOIN LATERAL (
    SELECT max(r.state_at) AS since, bool_or(r.state IN ('queued','running','checking')) AS active
    FROM goals.runs r WHERE r.task_id = t.task_id
) runs
UNION ALL
SELECT w.todo_id, 'todo', w.what, CASE w.state WHEN 'open' THEN 'waiting' ELSE 'done' END,
       '{}', w.state_at, w.line,
       w.keeper, NULL, w.state = 'open' AND w.shown_at IS NOT NULL AND NOT goals.went_ahead(w.todo_id),
       w.goal_id, w.task_id, g.conversation_id, w.due, w.created_at, 0,
       '[]'::jsonb
FROM goals.todos w LEFT JOIN goals.goals g USING (goal_id);
