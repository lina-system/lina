-- The one task that prepares a to-do an incoming request opened (lina#1596). `prepares` names the to-do, and its
-- unique index holds an item to one such task whatever is repeated, retried or interrupted. The day's ceiling counts
-- these tasks by when their goal was opened. It is NULL on every other task, and on every task from before this
-- migration: a preparation goal opened earlier goes on as its session planned it.
-- Rollback: ALTER TABLE goals.tasks DROP COLUMN prepares;

ALTER TABLE goals.tasks ADD COLUMN prepares uuid REFERENCES goals.todos (todo_id);
CREATE UNIQUE INDEX tasks_prepares ON goals.tasks (prepares) WHERE prepares IS NOT NULL;
