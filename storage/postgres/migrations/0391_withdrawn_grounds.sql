-- Forgetting a source holds the outgoing act that rests on it (lina#2560).
-- What a goal read is known from its receipts in memory.reads, and those go together with the source. So the goals that
-- are not done, and their runs, are noted before that when they hold a receipt, at the two places where the owner takes a
-- source back: the ledger row that every request to forget writes ahead of its deletes, and the mark of a channel room
-- that is left out. A request also takes the summaries that quote what is forgotten; those are noted as they go.
-- A line or a finding that another source supports may stay, and is a ground still. Which ones stay is for the rules
-- that delete them, so the note waits for the end of the transaction: it stands when something that was read is gone by
-- then, and is dropped otherwise. It commits or rolls back with the request. A line that goes or changes in any other
-- way (an edit of the Brain file or of a queued message, a correction, an account split from a person, a deleted run)
-- notes nothing.
-- A card carries the number of notes it was written with, and a higher number holds the act
-- (core/src/goals/outward.rs). Only whether the number grew counts, so one request may leave several notes.
-- Zero existing rows are read, removed or rewritten: what was forgotten before this migration left no trace to note.
-- Rollback:
--   DROP TRIGGER note_left_out_room ON channels.rooms;
--   DROP TRIGGER note_forgotten_summary ON memory.summaries;
--   DROP TRIGGER note_forgotten_grounds ON memory.forgotten;
--   DROP TABLE goals.withdrawn_grounds;
--   DROP FUNCTION memory.note_left_out_room(), channels.messages_for_update(bigint),
--       memory.note_forgotten_summary(), memory.note_forgotten_grounds(),
--       memory.note_withdrawn(bigint[], bigint[]), goals.settle_withdrawn_ground(),
--       goals.note_withdrawn_ground(uuid, uuid, bigint[], uuid[]), memory.any_gone(bigint[], uuid[]);
--   ALTER TABLE goals.act_attempts DROP COLUMN withdrawn_at, DROP COLUMN withdrawn_before;
--   DROP INDEX memory.forgotten_time;

-- Something a goal had read was withdrawn. It names neither the source nor its text.
CREATE TABLE goals.withdrawn_grounds (
    ground_id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    goal_id uuid NOT NULL REFERENCES goals.goals (goal_id) ON DELETE CASCADE,
    -- NULL: the goal's own session read it, so it is a ground of all the goal's work.
    run_id uuid REFERENCES goals.runs (run_id) ON DELETE CASCADE,
    -- Only inside the withdrawing transaction: the lines and findings that were read and may stay. No committed row has them.
    lines bigint[],
    findings uuid[],
    at timestamptz NOT NULL DEFAULT clock_timestamp()
);
CREATE INDEX withdrawn_grounds_goal ON goals.withdrawn_grounds (goal_id);
REVOKE ALL ON goals.withdrawn_grounds FROM PUBLIC, lina_app;
GRANT SELECT ON goals.withdrawn_grounds TO lina_app;

-- withdrawn_before: how many of these notes the approval that started this attempt was given with. The card cannot tell
-- later, since the person may reopen it. withdrawn_at: when the core recorded on the goal that a ground was withdrawn
-- after the attempt had started.
ALTER TABLE goals.act_attempts
    ADD COLUMN withdrawn_before bigint NOT NULL DEFAULT 0,
    ADD COLUMN withdrawn_at timestamptz;

-- memory.note_forgotten_summary asks for each deleted summary whether its transaction wrote to the ledger.
CREATE INDEX forgotten_time ON memory.forgotten (forgotten_at);

-- Whether one of these lines is gone, or one of these findings no longer stands.
CREATE FUNCTION memory.any_gone(lines bigint[], findings uuid[]) RETURNS boolean
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT EXISTS (SELECT FROM unnest(lines) AS item
                   WHERE NOT EXISTS (SELECT FROM memory.lines l WHERE l.line_id = item))
        OR EXISTS (SELECT FROM unnest(findings) AS item
                   WHERE NOT EXISTS (SELECT FROM memory.findings f WHERE f.finding_id = item AND f.status = 'active'));
$$;
REVOKE ALL ON FUNCTION memory.any_gone(bigint[], uuid[]) FROM PUBLIC, lina_app;

-- Notes the goal of a turn or a run, unless it is done: a stopped goal can be opened again. As the owner, like the rest
-- here: the one who forgets may not read every agent's turns, and the app role writes no note.
CREATE FUNCTION goals.note_withdrawn_ground(turn uuid, run uuid, lines bigint[], findings uuid[]) RETURNS void
    LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    INSERT INTO goals.withdrawn_grounds (goal_id, run_id, lines, findings)
    SELECT g.goal_id, run, lines, findings
    FROM goals.goals g
    WHERE g.state IN ('open', 'stopped') AND g.goal_id = coalesce(
        (SELECT t.goal_id FROM goals.runs r JOIN goals.tasks t USING (task_id) WHERE r.run_id = run),
        (SELECT s.goal_id FROM talk.turns u JOIN goals.goals s USING (conversation_id) WHERE u.turn_id = turn));
$$;
REVOKE ALL ON FUNCTION goals.note_withdrawn_ground(uuid, uuid, bigint[], uuid[]) FROM PUBLIC, lina_app;

-- At the end of the transaction a note without lines and findings stands: a passage or a summary that was read always
-- goes. Any other stands when one of those is gone.
CREATE FUNCTION goals.settle_withdrawn_ground() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF memory.any_gone(NEW.lines, NEW.findings) THEN
        UPDATE goals.withdrawn_grounds SET lines = NULL, findings = NULL WHERE ground_id = NEW.ground_id;
    ELSE
        DELETE FROM goals.withdrawn_grounds WHERE ground_id = NEW.ground_id;
    END IF;
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION goals.settle_withdrawn_ground() FROM PUBLIC;
CREATE CONSTRAINT TRIGGER settle_withdrawn_ground AFTER INSERT ON goals.withdrawn_grounds
    DEFERRABLE INITIALLY DEFERRED FOR EACH ROW WHEN (NEW.lines IS NOT NULL OR NEW.findings IS NOT NULL)
    EXECUTE FUNCTION goals.settle_withdrawn_ground();

-- Finds who received these lines and passages, and the findings that rest on the passages.
CREATE FUNCTION memory.note_withdrawn(gone_lines bigint[], gone_spans bigint[]) RETURNS void
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    -- The caller deletes these rows next. Locking them now waits for a receipt of a line or a passage that is still being
    -- written, which the read below would otherwise miss, and keeps out later ones. A receipt of a finding refers to the
    -- finding alone, so one written at this moment can be missed when a source or a passage is forgotten. The findings are
    -- not locked for it: the writer of a receipt locks the finding and then its messages, and a request to forget a message
    -- holds that message already, so the two could wait for each other.
    PERFORM FROM memory.spans WHERE span_id = ANY(gone_spans) ORDER BY span_id FOR UPDATE;
    PERFORM FROM memory.lines WHERE line_id = ANY(gone_lines) ORDER BY line_id FOR UPDATE;
    PERFORM goals.note_withdrawn_ground(r.turn_id, r.run_id,
        CASE WHEN NOT bool_or(r.goes) THEN array_agg(DISTINCT r.line_id) FILTER (WHERE r.line_id IS NOT NULL) END,
        CASE WHEN NOT bool_or(r.goes) THEN array_agg(DISTINCT r.finding_id) FILTER (WHERE r.finding_id IS NOT NULL) END)
    FROM (
        SELECT turn_id, run_id, false AS goes, line_id, NULL::uuid AS finding_id
        FROM memory.reads WHERE line_id = ANY(gone_lines)
        UNION ALL
        SELECT turn_id, run_id, true, NULL, NULL FROM memory.reads WHERE span_id = ANY(gone_spans)
        UNION ALL
        SELECT f.turn_id, f.run_id, false, NULL, f.finding_id FROM memory.reads f
        JOIN memory.finding_version_spans p ON p.finding_id = f.finding_id AND p.version = f.finding_version
        WHERE p.span_id = ANY(gone_spans)
    ) AS r
    GROUP BY r.turn_id, r.run_id
    ORDER BY r.turn_id, r.run_id;
END $$;
REVOKE ALL ON FUNCTION memory.note_withdrawn(bigint[], bigint[]) FROM PUBLIC, lina_app;

-- Each forget function writes its ledger row before it deletes anything, so the receipts are still there.
CREATE FUNCTION memory.note_forgotten_grounds() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    gone_lines bigint[] := '{}';
    gone_spans bigint[] := '{}';
    source_message bigint;
BEGIN
    CASE NEW.kind
        WHEN 'line' THEN
            gone_lines := ARRAY[split_part(NEW.target_key, ':', 2)::bigint];
        WHEN 'msg' THEN
            SELECT m.message_id INTO source_message FROM talk.messages m WHERE m.uid = NEW.target_key;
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
    PERFORM memory.note_withdrawn(gone_lines, gone_spans);
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION memory.note_forgotten_grounds() FROM PUBLIC;
-- A rule, a style line and a stored version of a page are no ground of an act.
CREATE TRIGGER note_forgotten_grounds AFTER INSERT ON memory.forgotten
    FOR EACH ROW WHEN (NEW.kind IN ('line', 'msg', 'source', 'span', 'page', 'page_history', 'chan'))
    EXECUTE FUNCTION memory.note_forgotten_grounds();

-- A summary also goes when a message of its turns is edited or deleted. A ledger row of this same transaction shows that
-- the owner asked to forget something: forgotten_at is the time the transaction began.
CREATE FUNCTION memory.note_forgotten_summary() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF EXISTS (SELECT FROM memory.forgotten WHERE forgotten_at = now()) THEN
        PERFORM goals.note_withdrawn_ground(r.turn_id, r.run_id, NULL, NULL)
        FROM memory.reads r WHERE r.summary_id = OLD.summary_id ORDER BY r.turn_id, r.run_id;
    END IF;
    RETURN OLD;
END $$;
REVOKE ALL ON FUNCTION memory.note_forgotten_summary() FROM PUBLIC;
CREATE TRIGGER note_forgotten_summary BEFORE DELETE ON memory.summaries
    FOR EACH ROW EXECUTE FUNCTION memory.note_forgotten_summary();

-- The ids of a room's messages, each locked for a delete until the caller's transaction ends. Like
-- channels.message_for_update, it is called only by functions of the owner.
CREATE FUNCTION channels.messages_for_update(of_room bigint) RETURNS SETOF bigint
    LANGUAGE sql SET search_path = pg_catalog, pg_temp AS $$
    SELECT message_id FROM channels.messages WHERE room_id = of_room ORDER BY message_id FOR UPDATE;
$$;
REVOKE ALL ON FUNCTION channels.messages_for_update(bigint) FROM PUBLIC;

-- Leaving a room out writes no ledger row. It marks the room and then deletes its messages. They are locked before the
-- lines, as in memory.forget_channel and in the extraction, which hold a message when they lock a line drawn from it.
CREATE FUNCTION memory.note_left_out_room() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    gone_messages bigint[] := ARRAY(SELECT channels.messages_for_update(NEW.room_id));
BEGIN
    -- Read after the locks are held, so a line whose message was being extracted is seen.
    PERFORM memory.note_withdrawn(
        ARRAY(SELECT line_id FROM memory.line_channel_sources WHERE message_id = ANY(gone_messages)), '{}');
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION memory.note_left_out_room() FROM PUBLIC;
CREATE TRIGGER note_left_out_room AFTER UPDATE OF left_out ON channels.rooms
    FOR EACH ROW WHEN (NEW.left_out AND NOT OLD.left_out) EXECUTE FUNCTION memory.note_left_out_room();
