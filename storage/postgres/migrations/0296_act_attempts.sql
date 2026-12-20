-- The attempt of an outward act (lina#1343). A row of goals.acts is one task and key; each new attempt of a failed
-- act adds one to `attempt` in the transaction that starts it. The core reads, settles and asks about one attempt, and
-- the question it asks the person names it in its once key (`act:<act_id>:<attempt>`), so an answer settles the
-- attempt it was asked about and no later one, whatever the clocks say and however the to-do is reopened.
-- A question opened before attempts were counted (`act:<act_id>`) cannot say which attempt it was about. It is kept
-- with its answer and settles nothing. One still open is ended by the core with a note, as the core ends a to-do, and
-- the next pass asks once about the act's current attempt when that attempt is still unknown and read.
-- Rollback: ALTER TABLE goals.acts DROP COLUMN attempt; once no question names an attempt.

SELECT pg_advisory_xact_lock(hashtextextended('public.events', 0));

ALTER TABLE goals.acts ADD COLUMN attempt integer NOT NULL DEFAULT 1 CHECK (attempt > 0);

WITH closed AS (
    UPDATE goals.todos SET state = 'done', answer = NULL, ended_by = 'core', answer_source = NULL, state_at = now(),
        note = 'this question was asked before the act''s attempts were counted, so it is asked again'
    WHERE state = 'open' AND once_key ~ '^act:[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'
    RETURNING todo_id
), unsent AS (
    UPDATE public.outgoing
        SET state = CASE WHEN state IN ('pending', 'held') THEN 'dropped' ELSE state END,
            resolved_at = coalesce(resolved_at, now()),
            updated_at = now()
        WHERE item_kind = 'todo' AND item_id IN (SELECT todo_id::text FROM closed)
          AND (state IN ('pending', 'held') OR (state = 'sent' AND resolved_at IS NULL))
)
INSERT INTO public.events (source, kind, id) SELECT 'goals', 'todo', todo_id::text FROM closed;
