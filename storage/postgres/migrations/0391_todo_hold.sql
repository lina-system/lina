-- The person can put an ordinary question on hold (lina#607): from `on_hold_since` until they answer it or lift the hold,
-- it never goes ahead on its recommendation, whatever they write next and however long it takes.
-- A question on hold carries no time to go ahead at, for every writer. A goal's question that went ahead before the hold
-- holds its goal again while the hold stands, so goals.went_ahead does not hold for it.
-- It does not hold for a judgement either, also one asked again with a recommendation: that waits for the person.
-- Existing rows are not on hold and, apart from such a judgement, read as before.
-- Rollback: recreate goals.went_ahead(uuid) as in 0213_todo_default.sql;
--     ALTER TABLE goals.todos DROP CONSTRAINT todos_hold_no_wait, DROP COLUMN on_hold_since;

ALTER TABLE goals.todos ADD COLUMN on_hold_since timestamptz;
ALTER TABLE goals.todos ADD CONSTRAINT todos_hold_no_wait CHECK (on_hold_since IS NULL OR auto_at IS NULL);

CREATE OR REPLACE FUNCTION goals.went_ahead(todo uuid) RETURNS boolean LANGUAGE sql STABLE AS $$
    SELECT EXISTS (
        SELECT FROM goals.decisions d JOIN goals.todos w USING (todo_id)
        WHERE d.todo_id = todo AND d.origin = 'default' AND w.recommend <> '' AND w.on_hold_since IS NULL
          AND NOT w.judgement
          AND NOT EXISTS (SELECT FROM goals.decisions p
                          WHERE p.todo_id = todo AND p.origin <> 'default' AND p.decision_id > d.decision_id))
$$;
