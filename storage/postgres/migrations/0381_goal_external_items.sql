-- Items imported from an external tracker, and the Forge issue number of a code task (lina#1138).
-- goals.todos: external_ref, external_state, external_revision, milestone and labels are what the source says of the
-- item. import_key is the public once_key: one item for each key of a keeper, whatever its state. The internal once_key
-- is unique among open rows only and names what an answer acts on (an outward act, an approval), so a row never holds
-- both. import_due is the due day the source gave last: a due day that differs from it was moved here and is kept.
-- goals.forge_issues: the number a task has in its Forge repository, whichever branches it pushes. Rows are never
-- deleted and lina_app cannot change a number, so a number is never given out again. Whether the issue is open is read
-- from the task. Tasks that already have a pull request are numbered here in the order of their first one.
-- Rollback: DROP TABLE goals.forge_issues; ALTER TABLE goals.todos DROP COLUMN import_due, DROP COLUMN import_key,
--     DROP COLUMN labels, DROP COLUMN milestone, DROP COLUMN external_revision, DROP COLUMN external_state,
--     DROP COLUMN external_ref;

ALTER TABLE goals.todos
    ADD COLUMN external_ref text CHECK (external_ref <> ''),
    ADD COLUMN external_state text CHECK (external_state IN ('open', 'closed')),
    ADD COLUMN external_revision bigint,
    ADD COLUMN milestone text CHECK (milestone <> ''),
    ADD COLUMN labels text[] NOT NULL DEFAULT '{}',
    ADD COLUMN import_key text CHECK (import_key <> ''),
    ADD COLUMN import_due date,
    ADD CONSTRAINT todos_import_keeps_once_key_unset CHECK (import_key IS NULL OR once_key IS NULL);
CREATE UNIQUE INDEX todos_import_key ON goals.todos (keeper, import_key);

CREATE TABLE goals.forge_issues (
    task_id uuid PRIMARY KEY REFERENCES goals.tasks (task_id),
    repo text NOT NULL CHECK (repo <> ''),
    number integer NOT NULL CHECK (number > 0),
    external_ref text CHECK (external_ref <> ''),
    milestone text CHECK (milestone <> ''),
    labels text[] NOT NULL DEFAULT '{}',
    numbered_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (repo, number)
);
GRANT SELECT, INSERT, UPDATE (external_ref, milestone, labels) ON goals.forge_issues TO lina_app;

INSERT INTO goals.forge_issues (task_id, repo, number)
SELECT task_id, repo, row_number() OVER (PARTITION BY repo ORDER BY opened_at, task_id)
FROM (SELECT DISTINCT ON (task_id) task_id, repo, opened_at FROM goals.pull_requests
      ORDER BY task_id, opened_at, pull_request_id) AS first;
