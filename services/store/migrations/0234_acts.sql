-- The record of a task's outward acts (lina#165): what a run sent, published, ordered, posted or submitted outside,
-- declared to the core before the run acts and reported after, so a later run of the task repeats none of it. One row
-- for each task and key. The key is the sha256 of the act's kind and content in a fixed form, so the same act of a
-- later run has the same key. The content itself is not kept: a mail or a form can hold what must not be stored twice.
-- `started` is an act a running run declared and has not reported; the transaction that takes the run out of `running`
-- turns it into `outcome_unknown`, which no run tries again. `failed` is an act that did not happen and may be tried
-- again under the same key. The core reads an unknown outcome once (`read_at`) without repeating the act; proof either
-- way sets the row, and anything less leaves it unknown. `floor` is what Permissions said when the act began: an
-- unknown outcome on the approval floor is asked of the person, any other is asked of nobody. What the core decided
-- without asking is a decision row of the new kind `act`. A row is never deleted.
-- Rollback: DROP TABLE goals.acts; ALTER TABLE permissions.decisions DROP CONSTRAINT decisions_kind_check,
--     ADD CONSTRAINT decisions_kind_check CHECK (kind IN ('kept', 'undone', 'removed', 'refused')); once no row is `act`.

CREATE TABLE goals.acts (
    act_id uuid PRIMARY KEY,
    task_id uuid NOT NULL REFERENCES goals.tasks (task_id),
    run_id uuid NOT NULL REFERENCES goals.runs (run_id),
    key text NOT NULL CHECK (key ~ '^[0-9a-f]{64}$'),
    kind text NOT NULL CHECK (kind <> ''),
    summary text NOT NULL,
    floor boolean NOT NULL,
    state text NOT NULL CHECK (state IN ('started', 'done', 'failed', 'outcome_unknown')),
    result text,
    read_at timestamptz,
    created_at timestamptz NOT NULL DEFAULT now(),
    state_at timestamptz NOT NULL DEFAULT now()
);
CREATE UNIQUE INDEX acts_task_key ON goals.acts (task_id, key);
CREATE INDEX acts_started ON goals.acts (run_id) WHERE state = 'started';
CREATE INDEX acts_outcome_unknown ON goals.acts (state_at) WHERE state = 'outcome_unknown';
GRANT SELECT, INSERT, UPDATE ON goals.acts TO lina_app;

ALTER TABLE permissions.decisions
    DROP CONSTRAINT decisions_kind_check,
    ADD CONSTRAINT decisions_kind_check CHECK (kind IN ('kept', 'undone', 'removed', 'refused', 'act'));
