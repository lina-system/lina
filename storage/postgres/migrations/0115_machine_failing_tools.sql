-- A tool that failed its proof opened a to-do for the person, in the core's own sentences (lina#1629). It is the
-- keeper agent's matter: the machine keeps the failure as data. The to-dos still open end with no answer.
ALTER TABLE work.machines ADD COLUMN failing jsonb NOT NULL DEFAULT '{}';

UPDATE work.todos SET state = 'done', ended_by = 'core', answer = NULL, state_at = now()
WHERE state = 'open' AND starts_with(once_key, 'tool:');
