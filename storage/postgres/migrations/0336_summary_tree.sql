-- Keep summary ids, policies, vector triggers and search's bound references (0312).
-- Rollback: move the table and grade function back to talk, restore the functions from
-- 0206, 0311 and 0321 and remove the added trigger, helpers, index and turn_ids column.
ALTER TABLE talk.summaries SET SCHEMA memory;
ALTER FUNCTION talk.summaries_grade() SET SCHEMA memory;
ALTER TABLE memory.summaries ADD COLUMN turn_ids uuid[];

-- Sequence numbers delimit a chunk, but gaps and withdrawn messages are not sources.
CREATE FUNCTION talk.summary_inputs(conv uuid, first_seq bigint, last_seq bigint)
    RETURNS TABLE (turn_id uuid, seq bigint, message_id bigint, revision text, grade text)
    LANGUAGE sql STABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT t.turn_id, t.seq, m.message_id, m.message_id::text || ':' || m.xmin::text, m.grade
    FROM talk.turns t JOIN talk.messages m USING (turn_id)
    WHERE t.conversation_id = conv AND t.seq BETWEEN first_seq AND last_seq AND m.forgotten_at IS NULL;
$$;
REVOKE ALL ON FUNCTION talk.summary_inputs(uuid, bigint, bigint) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION talk.summary_inputs(uuid, bigint, bigint) TO lina_app;

CREATE OR REPLACE FUNCTION memory.summaries_grade() RETURNS trigger
    LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    SELECT coalesce(array_agg(t.turn_id ORDER BY t.seq), '{}'), memory.lowest_grade(array_agg(t.grade))
    INTO NEW.turn_ids, NEW.grade
    FROM (
        SELECT turn_id, seq, memory.lowest_grade(array_agg(coalesce(grade, 'external'))) AS grade
        FROM talk.summary_inputs(NEW.conversation_id, NEW.from_turn, NEW.to_turn)
        GROUP BY turn_id, seq
    ) t;
    RETURN NEW;
END $$;

-- Run the same trigger over the existing tree before requiring provenance on every row.
UPDATE memory.summaries SET turn_ids = DEFAULT;
ALTER TABLE memory.summaries ALTER COLUMN turn_ids SET NOT NULL;
CREATE INDEX summaries_turn_ids ON memory.summaries USING gin (turn_ids);

-- Serialize the revision check with a withdrawal and with talk's placement.
CREATE FUNCTION talk.lock_conversation(conv uuid) RETURNS boolean
    LANGUAGE sql SET search_path = pg_catalog, pg_temp
    RETURN EXISTS (SELECT FROM talk.conversations WHERE conversation_id = conv FOR NO KEY UPDATE);
REVOKE ALL ON FUNCTION talk.lock_conversation(uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION talk.lock_conversation(uuid) TO lina_app;

CREATE OR REPLACE FUNCTION memory.store_summary(conv uuid, level_no integer, first_seq bigint, last_seq bigint,
    sources text[], result_text text) RETURNS void
    LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    revisions text[];
BEGIN
    IF NOT talk.lock_conversation(conv) THEN
        RETURN;
    END IF;
    IF level_no = 0 THEN
        revisions := ARRAY(
            SELECT revision FROM talk.summary_inputs(conv, first_seq, last_seq) ORDER BY seq, message_id
        );
    ELSE
        revisions := ARRAY(
            SELECT s.summary_id::text || ':' || s.xmin::text FROM memory.summaries s
            WHERE s.conversation_id = conv AND s.depth = level_no - 1
                AND s.from_turn >= first_seq AND s.to_turn <= last_seq
            ORDER BY s.from_turn
        );
    END IF;
    IF revisions = sources THEN
        INSERT INTO memory.summaries (agent_id, conversation_id, depth, from_turn, to_turn, text)
        VALUES (public.lina_current_agent(), conv, level_no, first_seq, last_seq, result_text)
        ON CONFLICT DO NOTHING;
    END IF;
END $$;

CREATE FUNCTION memory.withdraw_summaries(source_turn uuid) RETURNS void
    LANGUAGE sql SET search_path = pg_catalog, pg_temp AS $$
    DELETE FROM memory.summaries WHERE turn_ids @> ARRAY[source_turn];
$$;
REVOKE ALL ON FUNCTION memory.withdraw_summaries(uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.withdraw_summaries(uuid) TO lina_app;

CREATE OR REPLACE FUNCTION talk.messages_drop_summaries() RETURNS trigger
    LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    UPDATE talk.conversations AS c
    SET summary = CASE WHEN t.seq <= c.after_turn THEN NULL ELSE c.summary END,
        stale = c.stale OR TG_OP = 'DELETE' OR coalesce(t.seq <= c.after_turn, false)
    FROM talk.turns AS t
    WHERE t.turn_id = OLD.turn_id AND c.conversation_id = t.conversation_id;
    PERFORM memory.withdraw_summaries(OLD.turn_id);
    RETURN NULL;
END $$;

CREATE TRIGGER messages_drop_forgotten_summaries AFTER UPDATE OF forgotten_at ON talk.messages
    FOR EACH ROW WHEN (OLD.turn_id IS NOT NULL AND OLD.forgotten_at IS NULL AND NEW.forgotten_at IS NOT NULL)
    EXECUTE FUNCTION talk.messages_drop_summaries();

-- 0321 without the conversation update, now handled by talk for both events.
CREATE OR REPLACE FUNCTION memory.messages_forgotten_cascade() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    affected_slug text;
    first_event bigint;
BEGIN
    FOR affected_slug, first_event IN
        SELECT l.page_slug, min(e.event_id)
        FROM memory.line_sources AS s
        JOIN memory.lines AS l USING (line_id)
        LEFT JOIN memory.line_events e ON e.line_id = l.line_id
        WHERE s.message_id = NEW.message_id
            AND l.page_slug IS NOT NULL
            AND l.state IN ('current', 'contested')
        GROUP BY l.page_slug
    LOOP
        PERFORM memory.clear_compiled_history(affected_slug, first_event);
    END LOOP;

    DELETE FROM learning.evidence e WHERE e.kind = 'page_change' AND (
        starts_with(e.event_key, 'extract:kept:' || NEW.message_id || ':')
        OR EXISTS (SELECT FROM memory.line_sources ls WHERE ls.message_id = NEW.message_id AND ls.line_id = e.line_id)
    );

    UPDATE memory.refinement_heads AS h
    SET generation = h.generation + 1
    WHERE EXISTS (
        SELECT 1 FROM memory.pages AS p
        JOIN memory.lines AS l ON l.page_slug = p.slug
        JOIN memory.line_sources AS s ON s.line_id = l.line_id
        WHERE p.page_id = h.page_id AND p.agent_id = '*' AND s.message_id = NEW.message_id
    );

    UPDATE memory.extraction_jobs
    SET outcome = 'withdrawn', claim = NULL
    WHERE outcome IS NULL AND (
        (kind = 'kept' AND item = NEW.message_id)
        OR (kind = 'source' AND item IN (
            SELECT src.source_id FROM memory.sources AS src WHERE src.message_id = NEW.message_id
        ))
    );

    INSERT INTO permissions.decisions (agent_id, kind, what, choice, evidence)
    SELECT d.agent_id, 'withdrawn', 'the grounds of decision ' || d.decision_id,
        'left it out of later judgments: a source it rests on is forgotten',
        jsonb_build_object('decision', d.decision_id,
            'gone', jsonb_build_object('kind', 'message', 'id', NEW.message_id))
    FROM permissions.decisions AS d
    WHERE d.evidence ? 'sources'
        AND d.evidence -> 'sources' @> jsonb_build_array(jsonb_build_object('kind', 'message', 'id', NEW.message_id))
        AND NOT EXISTS (
            SELECT 1 FROM permissions.decisions AS w
            WHERE w.kind = 'withdrawn'
                AND w.evidence -> 'decision' = to_jsonb(d.decision_id)
                AND w.evidence -> 'gone' = jsonb_build_object('kind', 'message', 'id', NEW.message_id)
        )
    ORDER BY d.decision_id;

    RETURN NULL;
END $$;

-- Unlike search, the PL/pgSQL vector writer resolves the table name at execution.
CREATE OR REPLACE FUNCTION memory.put_vector(kind text, item_id bigint, model text, embedding vector, digest text)
 RETURNS void
 LANGUAGE plpgsql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
DECLARE
    row_owner text;
    body text;
BEGIN
    IF put_vector.kind = 'msg' THEN
        SELECT CASE WHEN m.scope = 'agents' THEN '*' ELSE m.agent_id END, m.content INTO row_owner, body
        FROM talk.messages AS m
        WHERE m.message_id = put_vector.item_id AND (m.agent_id = public.lina_current_agent() OR m.scope = 'agents')
            AND m.role IN ('user', 'assistant') AND m.forgotten_at IS NULL
        FOR SHARE;
    ELSIF put_vector.kind = 'sum' THEN
        SELECT s.agent_id, s.text INTO row_owner, body FROM memory.summaries AS s
        WHERE s.summary_id = put_vector.item_id AND s.agent_id = public.lina_current_agent()
        FOR SHARE;
    ELSIF put_vector.kind = 'line' THEN
        SELECT l.agent_id, l.text INTO row_owner, body FROM memory.lines AS l
        WHERE l.line_id = put_vector.item_id AND l.agent_id IN ('*', public.lina_current_agent())
        FOR SHARE;
    ELSIF put_vector.kind = 'page' THEN
        SELECT p.agent_id, p.title || ' ' || p.compiled_truth INTO row_owner, body FROM memory.pages AS p
        WHERE p.page_id = put_vector.item_id AND p.agent_id IN ('*', public.lina_current_agent())
        FOR SHARE;
    END IF;
    IF row_owner IS NULL THEN
        RAISE EXCEPTION 'no % row % that the caller may read', put_vector.kind, put_vector.item_id
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF md5(body) IS DISTINCT FROM put_vector.digest THEN
        RETURN;
    END IF;
    IF public.vector_dims(put_vector.embedding) = 2048 THEN
        INSERT INTO memory.embeddings_2048 (kind, item_id, agent_id, model, embedding)
        VALUES (put_vector.kind, put_vector.item_id, row_owner, put_vector.model, put_vector.embedding::public.halfvec(2048))
        ON CONFLICT ON CONSTRAINT embeddings_2048_pkey
        DO UPDATE SET agent_id = excluded.agent_id, embedding = excluded.embedding;
        RETURN;
    END IF;
    INSERT INTO memory.embeddings (kind, item_id, agent_id, model, dim, embedding)
    VALUES (put_vector.kind, put_vector.item_id, row_owner, put_vector.model, public.vector_dims(put_vector.embedding), put_vector.embedding)
    ON CONFLICT ON CONSTRAINT embeddings_pkey
    DO UPDATE SET agent_id = excluded.agent_id, dim = excluded.dim, embedding = excluded.embedding;
END $function$
;
