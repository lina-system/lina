-- Only a successful transition publishes work. The consumer sees the citations after commit.
CREATE TABLE memory.turn_outbox (
    turn_id uuid PRIMARY KEY,
    agent_id text NOT NULL,
    expanded boolean NOT NULL DEFAULT false,
    FOREIGN KEY (turn_id, agent_id) REFERENCES talk.turns (turn_id, agent_id)
);
CREATE INDEX turn_outbox_pending ON memory.turn_outbox (agent_id) WHERE NOT expanded;

CREATE FUNCTION memory.queue_turn() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    INSERT INTO memory.turn_outbox (turn_id, agent_id) VALUES (NEW.turn_id, NEW.agent_id)
    ON CONFLICT DO NOTHING;
    RETURN NEW;
END $$;
REVOKE ALL ON FUNCTION memory.queue_turn() FROM PUBLIC;
CREATE TRIGGER queue_turn AFTER UPDATE OF state ON talk.turns
    FOR EACH ROW WHEN (OLD.state = 'running' AND NEW.state = 'complete')
    EXECUTE FUNCTION memory.queue_turn();

-- The queue holds references only. A removed original cannot be recovered from a pending job.
CREATE TABLE memory.extraction_jobs (
    kind text NOT NULL CHECK (kind IN ('source', 'kept', 'channel')),
    item bigint NOT NULL,
    agent_id text NOT NULL,
    cited bigint[] NOT NULL DEFAULT '{}',
    due_at timestamptz NOT NULL DEFAULT now(),
    claim uuid,
    invalid integer NOT NULL DEFAULT 0,
    shortened boolean NOT NULL DEFAULT false,
    failures integer NOT NULL DEFAULT 0,
    outcome text CHECK (outcome IN ('done', 'reused', 'passed', 'withdrawn', 'failed')),
    PRIMARY KEY (kind, item),
    CHECK ((kind = 'source') = (agent_id <> '*'))
);
CREATE INDEX extraction_pending ON memory.extraction_jobs (agent_id, kind, item) WHERE outcome IS NULL;
-- Kept and channel messages have one shared cursor each. Their original selectors still check access.
CREATE POLICY shared_intake ON memory.extraction_jobs USING (agent_id = '*') WITH CHECK (agent_id = '*');
CREATE TABLE memory.extraction_calls (
    day date PRIMARY KEY,
    calls integer NOT NULL CHECK (calls BETWEEN 1 AND 2000)
);
REVOKE ALL ON memory.turn_outbox, memory.extraction_jobs, memory.extraction_calls FROM lina_app;
GRANT SELECT, UPDATE (expanded) ON memory.turn_outbox TO lina_app;
GRANT SELECT, INSERT, UPDATE ON memory.extraction_jobs, memory.extraction_calls TO lina_app;

-- The answer writer owns this relation. A store without it has no verified citations.
CREATE FUNCTION memory.cited_passages(turn uuid) RETURNS TABLE (source_id bigint, span_id bigint)
    LANGUAGE plpgsql STABLE SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF to_regclass('talk.answer_citations') IS NOT NULL THEN
        RETURN QUERY SELECT DISTINCT c.source_id, c.span_id FROM talk.answer_citations AS c
            JOIN memory.spans AS p ON (p.span_id, p.source_id) = (c.span_id, c.source_id)
            JOIN memory.sources AS s ON s.source_id = p.source_id AND s.agent_id = c.agent_id
            WHERE c.turn_id = turn AND s.turn_id = turn AND c.agent_id = public.lina_current_agent()
                AND (SELECT state FROM memory.read_span(p.span_id)) = 'ok';
    END IF;
END $$;
REVOKE ALL ON FUNCTION memory.cited_passages(uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.cited_passages(uuid) TO lina_app;

CREATE FUNCTION memory.expand_turns() RETURNS void LANGUAGE sql SET search_path = pg_catalog, pg_temp
BEGIN ATOMIC
    WITH pending AS (
        UPDATE memory.turn_outbox SET expanded = true WHERE NOT expanded RETURNING turn_id, agent_id
    )
    INSERT INTO memory.extraction_jobs (kind, item, agent_id, cited)
    SELECT 'source', s.source_id, t.agent_id, ARRAY(SELECT c.span_id FROM memory.cited_passages(t.turn_id) c
        WHERE c.source_id = s.source_id ORDER BY c.span_id)
    FROM pending t JOIN memory.sources s USING (turn_id, agent_id)
    JOIN talk.messages m ON m.message_id = s.message_id AND m.turn_id = s.turn_id
    WHERE s.body IS NOT NULL AND s.body <> '' AND m.forgotten_at IS NULL
    ON CONFLICT DO NOTHING;
END;
REVOKE ALL ON FUNCTION memory.expand_turns() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.expand_turns() TO lina_app;

-- Hold the carrying message until the claim or result transaction commits, never across the model call.
CREATE FUNCTION memory.source_is_live(original_id bigint) RETURNS boolean LANGUAGE sql SET search_path = pg_catalog, pg_temp
BEGIN ATOMIC
    SELECT EXISTS (SELECT FROM memory.sources s JOIN talk.messages m USING (message_id)
        WHERE s.source_id = original_id AND m.turn_id = s.turn_id AND m.forgotten_at IS NULL FOR SHARE OF m);
END;
CREATE FUNCTION memory.kept_for_source(original_id bigint) RETURNS text[] LANGUAGE sql STABLE SET search_path = pg_catalog, pg_temp
BEGIN ATOMIC
    SELECT ARRAY(SELECT DISTINCT l.text FROM memory.sources s JOIN talk.messages m ON m.turn_id = s.turn_id
        JOIN memory.line_sources ls ON ls.message_id = m.message_id JOIN memory.lines l USING (line_id)
        WHERE s.source_id = original_id AND m.forgotten_at IS NULL AND l.state IN ('current','contested')
            AND l.grade = 'agent' ORDER BY l.text);
END;
REVOKE ALL ON FUNCTION memory.source_is_live(bigint), memory.kept_for_source(bigint) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.source_is_live(bigint), memory.kept_for_source(bigint) TO lina_app;
