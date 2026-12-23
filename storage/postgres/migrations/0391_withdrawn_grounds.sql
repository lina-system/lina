-- Forgetting a source holds the outgoing act that rests on it (lina#2560).
-- What a goal read is known from its receipts in memory.reads, and those go together with the source. So the open goals
-- and runs that hold a receipt are noted before that, at the two places where the owner takes a source back: the ledger
-- row that every request to forget writes ahead of its deletes, and the mark of a channel room that is left out. The
-- note commits or rolls back with them. A line that goes or changes in any other way (an edit of the Brain file, a
-- correction, an account split from a person, a deleted run) notes nothing.
-- A card carries the number of notes it was written with, and a higher number holds the act
-- (core/src/goals/outward.rs). Only whether the number grew counts, so one request may leave several notes.
-- Zero existing rows are read, removed or rewritten: what was forgotten before this migration left no trace to note.
-- Rollback:
--   DROP TRIGGER note_left_out_room ON memory.channel_rooms;
--   DROP TRIGGER note_forgotten_grounds ON memory.forgotten;
--   DROP FUNCTION memory.note_left_out_room(), memory.note_forgotten_grounds(),
--       memory.note_withdrawn(bigint[], bigint[], uuid), goals.note_withdrawn_grounds(uuid[], uuid[]);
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

-- Notes the open goals of these turns and runs. As the owner, like the rest here: the one who forgets may not read every
-- agent's turns, and the app role writes no note.
CREATE FUNCTION goals.note_withdrawn_grounds(turns uuid[], runs uuid[]) RETURNS void
    LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    INSERT INTO goals.withdrawn_grounds (goal_id, run_id)
    SELECT g.goal_id, readers.run_id
    FROM (
        SELECT t.goal_id, r.run_id
        FROM goals.runs r JOIN goals.tasks t ON t.task_id = r.task_id
        WHERE r.run_id = ANY(runs)
        UNION
        SELECT s.goal_id, NULL::uuid
        FROM talk.turns u JOIN goals.goals s ON s.conversation_id = u.conversation_id
        WHERE u.turn_id = ANY(turns)
    ) AS readers
    JOIN goals.goals g ON g.goal_id = readers.goal_id
    WHERE g.state = 'open'
    ORDER BY g.goal_id, readers.run_id;
$$;
REVOKE ALL ON FUNCTION goals.note_withdrawn_grounds(uuid[], uuid[]) FROM PUBLIC, lina_app;

-- Finds who received these lines and passages, the findings that rest on the passages, and the summaries of the turn.
CREATE FUNCTION memory.note_withdrawn(gone_lines bigint[], gone_spans bigint[], source_turn uuid) RETURNS void
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    turns uuid[];
    runs uuid[];
BEGIN
    -- The caller deletes these rows next. Locking them now waits for a receipt that is still being written, which the
    -- read below would otherwise miss, and keeps out later ones.
    PERFORM FROM memory.spans WHERE span_id = ANY(gone_spans) ORDER BY span_id FOR UPDATE;
    PERFORM FROM memory.lines WHERE line_id = ANY(gone_lines) ORDER BY line_id FOR UPDATE;
    SELECT array_agg(DISTINCT r.turn_id), array_agg(DISTINCT r.run_id) INTO turns, runs
    FROM (
        SELECT turn_id, run_id FROM memory.reads WHERE line_id = ANY(gone_lines)
        UNION ALL
        SELECT turn_id, run_id FROM memory.reads WHERE span_id = ANY(gone_spans)
        UNION ALL
        SELECT turn_id, run_id FROM memory.reads
        JOIN memory.summaries USING (summary_id) WHERE turn_ids @> ARRAY[source_turn]
        UNION ALL
        SELECT f.turn_id, f.run_id FROM memory.reads f
        JOIN memory.finding_version_spans p ON p.finding_id = f.finding_id AND p.version = f.finding_version
        WHERE p.span_id = ANY(gone_spans)
    ) AS r;
    PERFORM goals.note_withdrawn_grounds(turns, runs);
END $$;
REVOKE ALL ON FUNCTION memory.note_withdrawn(bigint[], bigint[], uuid) FROM PUBLIC, lina_app;

-- Each forget function writes its ledger row before it deletes anything, so the receipts are still there.
CREATE FUNCTION memory.note_forgotten_grounds() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    gone_lines bigint[] := '{}';
    gone_spans bigint[] := '{}';
    source_message bigint;
    source_turn uuid;
BEGIN
    CASE NEW.kind
        WHEN 'line' THEN
            gone_lines := ARRAY[split_part(NEW.target_key, ':', 2)::bigint];
        WHEN 'msg' THEN
            SELECT m.message_id, m.turn_id INTO source_message, source_turn
            FROM talk.messages m WHERE m.uid = NEW.target_key;
            gone_lines := ARRAY(SELECT line_id FROM memory.line_sources WHERE message_id = source_message);
            gone_spans := ARRAY(SELECT p.span_id FROM memory.spans p JOIN memory.sources s USING (source_id)
                           WHERE s.message_id = source_message);
        WHEN 'source' THEN
            gone_spans := ARRAY(SELECT span_id FROM memory.spans
                           WHERE source_id = split_part(NEW.target_key, ':', 2)::bigint);
        WHEN 'span' THEN
            -- Every passage that overlaps the forgotten one goes with it.
            gone_spans := ARRAY(SELECT span_id FROM memory.spans
                           WHERE source_id = NEW.span_source_id
                               AND start_char < NEW.span_end AND NEW.span_start < end_char);
        WHEN 'page', 'page_history' THEN
            gone_lines := ARRAY(SELECT line_id FROM memory.lines WHERE page_slug = NEW.page_slug);
        WHEN 'chan' THEN
            gone_lines := ARRAY(SELECT line_id FROM memory.line_channel_sources
                           WHERE message_id = split_part(NEW.target_key, ':', 2)::bigint);
    END CASE;
    gone_lines := gone_lines || ARRAY(SELECT line_id FROM memory.line_sources WHERE span_id = ANY(gone_spans));
    PERFORM memory.note_withdrawn(gone_lines, gone_spans, source_turn);
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION memory.note_forgotten_grounds() FROM PUBLIC;
-- A rule, a style line and a stored version of a page are no ground of an act.
CREATE TRIGGER note_forgotten_grounds AFTER INSERT ON memory.forgotten
    FOR EACH ROW WHEN (NEW.kind IN ('line', 'msg', 'source', 'span', 'page', 'page_history', 'chan'))
    EXECUTE FUNCTION memory.note_forgotten_grounds();

-- Leaving a room out writes no ledger row. It marks the room and then deletes its messages.
CREATE FUNCTION memory.note_left_out_room() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM memory.note_withdrawn(
        ARRAY(SELECT s.line_id FROM memory.line_channel_sources s
              JOIN memory.channel_messages m USING (message_id) WHERE m.room_id = NEW.room_id),
        '{}', NULL);
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION memory.note_left_out_room() FROM PUBLIC;
CREATE TRIGGER note_left_out_room AFTER UPDATE OF left_out ON memory.channel_rooms
    FOR EACH ROW WHEN (NEW.left_out AND NOT OLD.left_out) EXECUTE FUNCTION memory.note_left_out_room();
