-- The vector leg of the one search (lina#1030). The core embeds each row it reads that has no vector: a user or
-- assistant message (kind msg), a summary (sum), a brain line (line) and a brain page (page). A vector takes its row's
-- owner, '*' for a shared row (a message with scope 'agents' too, whoever its agent), so every agent that reads the
-- row reads its vector. It is written only through vec.put or as the agent's own row, and goes with its row.
-- memory.search fuses the lexical hits with the vectors nearest to the embedded query by reciprocal rank. A chunk
-- vector that stands for one whole message becomes that message's msg vector; the other old kinds stay unread.
-- Rollback: DROP FUNCTION memory.search(text[], vector, text, integer); DROP TRIGGER messages_drop_changed_vector,
-- summaries_drop_changed_vector, lines_drop_changed_vector on their tables; recreate memory.search as in
-- 0154_search_work_record.sql with REVOKE ALL FROM PUBLIC and GRANT EXECUTE TO lina_app; DROP TRIGGER
-- messages_drop_vector, messages_forgotten_drop_vector ON memory.messages; DROP TRIGGER summaries_drop_vector ON
-- memory.summaries; DROP TRIGGER lines_drop_vector ON brain.lines; DROP TRIGGER pages_drop_changed_vector ON
-- brain.pages; DROP FUNCTION vec.drop_vector(), vec.put(text,
-- bigint, text, vector, text); DROP POLICY lina_shared_vectors ON vec.embeddings; DELETE FROM vec.embeddings WHERE
-- kind IN ('msg', 'sum', 'line'); then the CHECK of 0014_brain.sql again. The moved chunk vectors do not move back.

ALTER TABLE vec.embeddings DROP CONSTRAINT embeddings_kind_check;
ALTER TABLE vec.embeddings ADD CONSTRAINT embeddings_kind_check
    CHECK (kind IN ('message', 'chunk', 'summary', 'document', 'page', 'msg', 'sum', 'line'));

-- A chunk that is one whole message (no chunk_index, so no span of it) moves to the message: the newest such vector
-- for each model, unless the message has one. A forgotten message, and one with no agent that is not shared, which
-- no agent reads, keeps its chunk vector unread.
WITH moved AS (
    DELETE FROM vec.embeddings AS e USING vec.chunks AS c, memory.messages AS m
    WHERE e.kind = 'chunk' AND e.item_id = c.chunk_id AND cardinality(c.message_ids) = 1 AND c.chunk_index IS NULL
        AND m.message_id = c.message_ids[1] AND (m.agent_id IS NOT NULL OR m.scope = 'agents')
        AND m.forgotten_at IS NULL
    RETURNING m.message_id, CASE WHEN m.scope = 'agents' THEN '*' ELSE m.agent_id END AS agent_id, e.model, e.dim,
        e.embedding, c.chunk_id
)
INSERT INTO vec.embeddings (kind, item_id, agent_id, model, dim, embedding)
SELECT DISTINCT ON (moved.message_id, moved.model)
    'msg', moved.message_id, moved.agent_id, moved.model, moved.dim, moved.embedding
FROM moved
ORDER BY moved.message_id, moved.model, moved.chunk_id DESC
ON CONFLICT (kind, item_id, model) DO NOTHING;

-- Every agent reads the shared vectors. lina_agent_rows lets lina_app write its own only, so a shared one is written
-- through vec.put.
CREATE POLICY lina_shared_vectors ON vec.embeddings
    FOR SELECT TO lina_app USING (kind IN ('msg', 'sum', 'line', 'page') AND agent_id = '*');

-- The vector of one row the caller may read, owned as the row is. The row is locked until commit, so a delete or a
-- forget that runs beside this one waits and then takes the vector too. digest is the md5 of the text the vector was
-- made of: a row whose text changed while it was embedded gets no vector, so it stays due and is embedded again.
CREATE FUNCTION vec.put(kind text, item_id bigint, model text, embedding vector, digest text) RETURNS void
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    row_owner text;
    body text;
BEGIN
    IF put.kind = 'msg' THEN
        SELECT CASE WHEN m.scope = 'agents' THEN '*' ELSE m.agent_id END, m.content INTO row_owner, body
        FROM memory.messages AS m
        WHERE m.message_id = put.item_id AND (m.agent_id = public.lina_current_agent() OR m.scope = 'agents')
            AND m.role IN ('user', 'assistant') AND m.forgotten_at IS NULL
        FOR SHARE;
    ELSIF put.kind = 'sum' THEN
        SELECT s.agent_id, s.text INTO row_owner, body FROM memory.summaries AS s
        WHERE s.summary_id = put.item_id AND s.agent_id = public.lina_current_agent()
        FOR SHARE;
    ELSIF put.kind = 'line' THEN
        SELECT l.agent_id, l.text INTO row_owner, body FROM brain.lines AS l
        WHERE l.line_id = put.item_id AND l.agent_id IN ('*', public.lina_current_agent())
        FOR SHARE;
    ELSIF put.kind = 'page' THEN
        SELECT p.agent_id, p.title || ' ' || p.compiled_truth INTO row_owner, body FROM brain.pages AS p
        WHERE p.page_id = put.item_id AND p.agent_id IN ('*', public.lina_current_agent())
        FOR SHARE;
    END IF;
    IF row_owner IS NULL THEN
        RAISE EXCEPTION 'no % row % that the caller may read', put.kind, put.item_id
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF md5(body) IS DISTINCT FROM put.digest THEN
        RETURN;
    END IF;
    INSERT INTO vec.embeddings (kind, item_id, agent_id, model, dim, embedding)
    VALUES (put.kind, put.item_id, row_owner, put.model, public.vector_dims(put.embedding), put.embedding)
    ON CONFLICT ON CONSTRAINT embeddings_pkey
    DO UPDATE SET agent_id = excluded.agent_id, dim = excluded.dim, embedding = excluded.embedding;
END $$;

REVOKE ALL ON FUNCTION vec.put(text, bigint, text, vector, text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION vec.put(text, bigint, text, vector, text) TO lina_app;

-- A vector must not outlive its row, whoever deletes it, so this runs with its owner's rights. Pages have
-- pages_drop_vector (0014).
CREATE FUNCTION vec.drop_vector() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    gone bigint;
BEGIN
    CASE TG_ARGV[0]
        WHEN 'msg' THEN gone := OLD.message_id;
        WHEN 'sum' THEN gone := OLD.summary_id;
        WHEN 'line' THEN gone := OLD.line_id;
    END CASE;
    DELETE FROM vec.embeddings AS e WHERE e.kind = TG_ARGV[0] AND e.item_id = gone;
    RETURN NULL;
END $$;

CREATE TRIGGER messages_drop_vector AFTER DELETE ON memory.messages
    FOR EACH ROW EXECUTE FUNCTION vec.drop_vector('msg');
CREATE TRIGGER messages_forgotten_drop_vector AFTER UPDATE OF forgotten_at ON memory.messages
    FOR EACH ROW WHEN (OLD.forgotten_at IS NULL AND NEW.forgotten_at IS NOT NULL)
    EXECUTE FUNCTION vec.drop_vector('msg');
CREATE TRIGGER summaries_drop_vector AFTER DELETE ON memory.summaries
    FOR EACH ROW EXECUTE FUNCTION vec.drop_vector('sum');
CREATE TRIGGER lines_drop_vector AFTER DELETE ON brain.lines
    FOR EACH ROW EXECUTE FUNCTION vec.drop_vector('line');
-- No writer changes a message's content, a summary's text or a line's text today, but the store allows it (lina_app
-- updates its own messages and summaries, the owner any row), and a vector of text the row no longer holds would never
-- mend. So a change drops it, and the embed refiner writes a new one.
CREATE TRIGGER messages_drop_changed_vector AFTER UPDATE OF content ON memory.messages
    FOR EACH ROW WHEN (OLD.content IS DISTINCT FROM NEW.content) EXECUTE FUNCTION vec.drop_vector('msg');
CREATE TRIGGER summaries_drop_changed_vector AFTER UPDATE OF text ON memory.summaries
    FOR EACH ROW WHEN (OLD.text IS DISTINCT FROM NEW.text) EXECUTE FUNCTION vec.drop_vector('sum');
CREATE TRIGGER lines_drop_changed_vector AFTER UPDATE OF text ON brain.lines
    FOR EACH ROW WHEN (OLD.text IS DISTINCT FROM NEW.text) EXECUTE FUNCTION vec.drop_vector('line');
-- A page's vector is of its title and compiled truth. brain.index rewrites the title with no new file hash, and a page
-- with no file has no hash at all, so 0014's pages_drop_stale_vector misses both: either text changing drops the
-- vector, and the embed refiner writes a new one.
CREATE TRIGGER pages_drop_changed_vector AFTER UPDATE OF title, compiled_truth ON brain.pages
    FOR EACH ROW WHEN ((OLD.title, OLD.compiled_truth) IS DISTINCT FROM (NEW.title, NEW.compiled_truth))
    EXECUTE FUNCTION brain.drop_page_vector();

DROP FUNCTION memory.search(text[], integer);

-- The lexical leg is 0154's hits in 0154's order. The vector leg, when there is a query vector, is the rows of that
-- model nearest to it among the caller's own and the shared vectors. Each leg gives 50 rows, and a ref scores the sum
-- of 1 / (60 + its rank) over the legs that hold it. The HNSW index filters after it scans, so the scan goes on until
-- the leg has the caller's rows, however many of other agents' lie nearer.
CREATE FUNCTION memory.search(terms text[], query_vector vector, model text, n integer)
    RETURNS TABLE (ref text, kind text, at timestamptz, grade text, text text, score double precision)
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp SET hnsw.iterative_scan = strict_order
BEGIN ATOMIC
    WITH wanted AS (
        SELECT array_agg(DISTINCT memory.term(word)) AS terms FROM unnest(terms) AS word WHERE memory.term(word) <> ''
    ), held AS (
        SELECT found.message_id, count(*) AS terms
        FROM wanted, unnest(wanted.terms) AS term,
            LATERAL (SELECT m.message_id FROM memory.messages AS m
                     WHERE memory.grams(m.content) @> memory.grams(term)
                         AND m.role IS DISTINCT FROM 'tool' AND length(m.content) <= 20000
                         AND (m.agent_id = public.lina_current_agent() OR m.scope = 'agents')
                         AND m.forgotten_at IS NULL
                         AND strpos(memory.fold(m.content), term) > 0
                     UNION ALL
                     SELECT m.message_id FROM memory.messages AS m
                     WHERE m.role IS DISTINCT FROM 'tool' AND length(m.content) > 20000
                         AND (m.agent_id = public.lina_current_agent() OR m.scope = 'agents')
                         AND m.forgotten_at IS NULL
                         AND strpos(memory.fold(m.content), term) > 0) AS found
        GROUP BY found.message_id
    ), summed AS (
        SELECT found.summary_id, count(*) AS terms
        FROM wanted, unnest(wanted.terms) AS term,
            LATERAL (SELECT s.summary_id FROM memory.summaries AS s
                     WHERE memory.grams(s.text) @> memory.grams(term)
                         AND s.agent_id = public.lina_current_agent()
                         AND strpos(memory.fold(s.text), term) > 0) AS found
        GROUP BY found.summary_id
    ), lined AS (
        SELECT found.line_id, count(*) AS terms
        FROM wanted, unnest(wanted.terms) AS term,
            LATERAL (SELECT l.line_id FROM brain.lines AS l
                     WHERE memory.grams(l.text) @> memory.grams(term)
                         AND l.agent_id IN ('*', public.lina_current_agent())
                         AND strpos(memory.fold(l.text), term) > 0) AS found
        GROUP BY found.line_id
    ), paged AS (
        SELECT found.slug, count(*) AS terms
        FROM wanted, unnest(wanted.terms) AS term,
            LATERAL (SELECT p.slug FROM brain.pages AS p
                     WHERE memory.grams(p.title || ' ' || p.compiled_truth) @> memory.grams(term)
                         AND p.agent_id IN ('*', public.lina_current_agent())
                         AND strpos(memory.fold(p.title || ' ' || p.compiled_truth), term) > 0) AS found
        GROUP BY found.slug
    ), goaled AS (
        SELECT found.goal_id, count(*) AS terms
        FROM wanted, unnest(wanted.terms) AS term,
            LATERAL (SELECT g.goal_id FROM work.goals AS g
                     WHERE strpos(memory.fold(concat_ws(' ', g.title, g.direction, nullif(g.line, ''))), term) > 0)
                AS found
        GROUP BY found.goal_id
    ), todoed AS (
        SELECT found.todo_id, count(*) AS terms
        FROM wanted, unnest(wanted.terms) AS term,
            LATERAL (SELECT t.todo_id FROM work.todos AS t
                     WHERE strpos(memory.fold(concat_ws(' ', t.what, nullif(t.why, ''), nullif(t.line, ''),
                         nullif(t.note, ''), nullif(t.answer, ''))), term) > 0) AS found
        GROUP BY found.todo_id
    ), decided AS (
        SELECT found.decision_id, count(*) AS terms
        FROM wanted, unnest(wanted.terms) AS term,
            LATERAL (SELECT d.decision_id FROM work.decisions AS d
                     WHERE strpos(memory.fold(coalesce(d.sentence, d.data::text)), term) > 0) AS found
        GROUP BY found.decision_id
    ), hits AS (
        SELECT 'msg:' || m.uid AS ref, 'msg' AS kind, coalesce(m.ts, m.observed_at) AS at,
            coalesce(m.grade, 'external') AS grade, m.content AS body, held.terms, m.message_id AS id
        FROM held JOIN memory.messages AS m USING (message_id)
        UNION ALL
        SELECT 'sum:' || s.summary_id, 'sum', s.made_at, s.grade, s.text, summed.terms, s.summary_id
        FROM summed JOIN memory.summaries AS s USING (summary_id)
        UNION ALL
        -- Midnight UTC, whatever the session's time zone: the tool prints the date in UTC.
        SELECT 'line:' || l.line_id, 'line', l.at::timestamp AT TIME ZONE 'UTC', l.grade, l.text, lined.terms,
            l.line_id
        FROM lined JOIN brain.lines AS l USING (line_id)
        UNION ALL
        SELECT 'page:' || p.slug, 'page', p.compiled_at, 'agent', p.title || ' ' || p.compiled_truth, paged.terms,
            p.page_id
        FROM paged JOIN brain.pages AS p USING (slug)
        UNION ALL
        SELECT 'goal:' || g.goal_id, 'goal', g.changed_at, 'agent',
            concat_ws(' ', g.title, g.direction, nullif(g.line, '')), goaled.terms, 0::bigint
        FROM goaled JOIN work.goals AS g USING (goal_id)
        UNION ALL
        SELECT 'todo:' || t.todo_id, 'todo', t.state_at,
            CASE WHEN t.opened_by = 'person' THEN 'owner' ELSE 'agent' END,
            concat_ws(' ', t.what, nullif(t.why, ''), nullif(t.line, ''), nullif(t.note, ''), nullif(t.answer, '')),
            todoed.terms, 0::bigint
        FROM todoed JOIN work.todos AS t USING (todo_id)
        UNION ALL
        SELECT 'decision:' || d.decision_id, 'decision', d.at,
            CASE d.origin WHEN 'person' THEN 'owner' WHEN 'agent' THEN 'agent' ELSE d.origin END,
            coalesce(d.sentence, d.data::text), decided.terms, d.decision_id
        FROM decided JOIN work.decisions AS d USING (decision_id)
    ), lexical AS (
        SELECT hits.ref, hits.kind, hits.at, hits.grade, hits.body,
            row_number() OVER (ORDER BY hits.terms DESC, hits.at DESC, hits.kind, hits.id DESC, hits.ref) AS lex_rank
        FROM hits
        ORDER BY lex_rank
        LIMIT 50
    ), near AS (
        SELECT e.kind, e.item_id, e.embedding <=> search.query_vector AS distance
        FROM vec.embeddings AS e
        WHERE search.query_vector IS NOT NULL AND e.model = search.model
            AND e.kind IN ('msg', 'sum', 'line', 'page') AND e.agent_id IN ('*', public.lina_current_agent())
        ORDER BY e.embedding <=> search.query_vector
        LIMIT 50
    ), meant AS (
        SELECT 'msg:' || m.uid AS ref, 'msg' AS kind, coalesce(m.ts, m.observed_at) AS at,
            coalesce(m.grade, 'external') AS grade, m.content AS body, near.distance
        FROM near JOIN memory.messages AS m ON near.kind = 'msg' AND m.message_id = near.item_id
        WHERE m.role IS DISTINCT FROM 'tool' AND (m.agent_id = public.lina_current_agent() OR m.scope = 'agents')
            AND m.forgotten_at IS NULL
        UNION ALL
        SELECT 'sum:' || s.summary_id, 'sum', s.made_at, s.grade, s.text, near.distance
        FROM near JOIN memory.summaries AS s ON near.kind = 'sum' AND s.summary_id = near.item_id
        WHERE s.agent_id = public.lina_current_agent()
        UNION ALL
        SELECT 'line:' || l.line_id, 'line', l.at::timestamp AT TIME ZONE 'UTC', l.grade, l.text, near.distance
        FROM near JOIN brain.lines AS l ON near.kind = 'line' AND l.line_id = near.item_id
        WHERE l.agent_id IN ('*', public.lina_current_agent())
        UNION ALL
        SELECT 'page:' || p.slug, 'page', p.compiled_at, 'agent', p.title || ' ' || p.compiled_truth, near.distance
        FROM near JOIN brain.pages AS p ON near.kind = 'page' AND p.page_id = near.item_id
        WHERE p.agent_id IN ('*', public.lina_current_agent())
    ), legs AS (
        SELECT lexical.ref, lexical.kind, lexical.at, lexical.grade, lexical.body, lexical.lex_rank AS rank
        FROM lexical
        UNION ALL
        SELECT meant.ref, meant.kind, meant.at, meant.grade, meant.body,
            row_number() OVER (ORDER BY meant.distance, meant.ref) AS vec_rank
        FROM meant
    ), fused AS (
        SELECT legs.ref, legs.kind, legs.at, legs.grade, legs.body,
            sum(1.0 / (60 + legs.rank))::double precision AS score
        FROM legs
        GROUP BY legs.ref, legs.kind, legs.at, legs.grade, legs.body
    )
    SELECT fused.ref, fused.kind, fused.at, fused.grade, memory.excerpt(fused.body, wanted.terms), fused.score
    FROM fused, wanted
    ORDER BY fused.score DESC, fused.at DESC, fused.kind, fused.ref
    LIMIT least(greatest(n, 1), 50);
END;

REVOKE ALL ON FUNCTION memory.search(text[], vector, text, integer) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.search(text[], vector, text, integer) TO lina_app;
