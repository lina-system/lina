-- A withdrawn source holds the outgoing act that rests on it (lina#2560).
-- What a goal read is known from its receipts in memory.reads, and a receipt goes in the transaction that withdraws its
-- source, through its foreign keys or memory.forget_message_reads. One note for each open goal and run that lost a
-- receipt stays behind, in that same transaction, so a withdrawal that is rolled back leaves none. A card carries the
-- number of notes it was written with, and a higher number holds the act (core/src/goals/outward.rs).
-- Zero existing rows are read, removed or rewritten: what was withdrawn before this migration left no trace to note.
-- Rollback:
--   DROP TRIGGER note_withdrawn_grounds ON memory.reads;
--   DROP FUNCTION goals.note_withdrawn_grounds();
--   DROP TABLE goals.withdrawn_grounds;
--   ALTER TABLE goals.act_attempts DROP COLUMN withdrawn_at;

-- Something an open goal had read was withdrawn. It names neither the source nor its text.
CREATE TABLE goals.withdrawn_grounds (
    ground_id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    goal_id uuid NOT NULL REFERENCES goals.goals (goal_id) ON DELETE CASCADE,
    -- NULL: the goal's own session read it, so it is a ground of all the goal's work.
    run_id uuid REFERENCES goals.runs (run_id) ON DELETE CASCADE,
    at timestamptz NOT NULL DEFAULT clock_timestamp()
);
CREATE INDEX withdrawn_grounds_goal ON goals.withdrawn_grounds (goal_id);
REVOKE ALL ON goals.withdrawn_grounds FROM PUBLIC, lina_app;
GRANT SELECT ON goals.withdrawn_grounds TO lina_app;

-- When the core recorded on the goal that a ground was withdrawn after this attempt had started.
ALTER TABLE goals.act_attempts ADD COLUMN withdrawn_at timestamptz;

-- As the owner: the one who withdraws a source may not read every agent's turns, and the app role writes no note.
-- When the run, the turn or the goal itself is deleted, the joins find nothing and no note is written.
CREATE FUNCTION goals.note_withdrawn_grounds() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    INSERT INTO goals.withdrawn_grounds (goal_id, run_id)
    SELECT g.goal_id, lost.run_id
    FROM (
        SELECT t.goal_id, r.run_id
        FROM gone r JOIN goals.runs u ON u.run_id = r.run_id JOIN goals.tasks t ON t.task_id = u.task_id
        WHERE num_nonnulls(r.line_id, r.span_id, r.summary_id, r.finding_id) > 0
        UNION
        SELECT s.goal_id, NULL::uuid
        FROM gone r JOIN talk.turns u ON u.turn_id = r.turn_id JOIN goals.goals s ON s.conversation_id = u.conversation_id
        WHERE num_nonnulls(r.line_id, r.span_id, r.summary_id, r.finding_id) > 0
    ) AS lost
    JOIN goals.goals g ON g.goal_id = lost.goal_id
    WHERE g.state = 'open'
    ORDER BY g.goal_id, lost.run_id;
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION goals.note_withdrawn_grounds() FROM PUBLIC;
CREATE TRIGGER note_withdrawn_grounds AFTER DELETE ON memory.reads
    REFERENCING OLD TABLE AS gone FOR EACH STATEMENT EXECUTE FUNCTION goals.note_withdrawn_grounds();
