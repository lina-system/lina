-- Memory vectors of 2,048 values, in a table of their own (lina#1533). A model's name does not tell its vectors of one
-- width from another's, so each width has its table and its index, and the column's type refuses any other width.
-- pgvector indexes the vector type up to 2,000 dimensions, so these are kept as halfvec, which HNSW indexes up to 4,000.
-- memory.embeddings keeps its rows and its type: search reads it until lina-core reembed has a 2,048-value vector for
-- every indexed row, and the release before this one reads and writes it as before.
-- Rollback: start the previous release on this store. It knows memory.embeddings and memory.embedding_model.model
-- alone: the rows are still there and follow every change and deletion of their sources (the triggers below), the model
-- is still theirs, and it embeds the rows added since. To remove this migration too: recreate memory.search as in 0248,
-- memory.put_vector, memory.drop_vector and memory.drop_page_vector as in 0206, then drop memory.embeddings_2048 and
-- memory.embedding_model.model_2048.

CREATE TABLE memory.embeddings_2048 (
    kind text NOT NULL CHECK (kind IN ('msg', 'sum', 'line', 'page')),
    item_id bigint NOT NULL,
    agent_id text NOT NULL,
    model text NOT NULL,
    embedding halfvec(2048) NOT NULL,
    PRIMARY KEY (kind, item_id, model)
);
CREATE INDEX embeddings_2048_hnsw ON memory.embeddings_2048
    USING hnsw (embedding halfvec_cosine_ops) WITH (m = 16, ef_construction = 64);
CREATE INDEX embeddings_2048_agent_kind ON memory.embeddings_2048 (agent_id, kind, model);
GRANT SELECT, INSERT, UPDATE, DELETE ON memory.embeddings_2048 TO lina_app;
CREATE POLICY lina_shared_vectors ON memory.embeddings_2048 FOR SELECT TO lina_app USING (agent_id = '*');

-- The served index is a model and a width. model stays the model of the 1,024 values, the one the previous release
-- reads; model_2048 names the model of the 2,048 values once they serve, and until then is empty. A store that already
-- names its model serves 1,024.
ALTER TABLE memory.embedding_model ADD COLUMN model_2048 text CHECK (model_2048 <> '');

-- A source that is deleted, forgotten or changed takes its vectors of both widths, so neither index can bring back
-- what its source no longer says, whichever release serves.
CREATE OR REPLACE FUNCTION memory.drop_vector()
 RETURNS trigger
 LANGUAGE plpgsql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
DECLARE
    gone bigint;
BEGIN
    CASE TG_ARGV[0]
        WHEN 'msg' THEN gone := OLD.message_id;
        WHEN 'sum' THEN gone := OLD.summary_id;
        WHEN 'line' THEN gone := OLD.line_id;
    END CASE;
    DELETE FROM memory.embeddings AS e WHERE e.kind = TG_ARGV[0] AND e.item_id = gone;
    DELETE FROM memory.embeddings_2048 AS e WHERE e.kind = TG_ARGV[0] AND e.item_id = gone;
    RETURN NULL;
END $function$
;
CREATE OR REPLACE FUNCTION memory.drop_page_vector()
 RETURNS trigger
 LANGUAGE plpgsql
AS $function$
BEGIN
    DELETE FROM memory.embeddings WHERE kind = 'page' AND item_id = OLD.page_id;
    DELETE FROM memory.embeddings_2048 WHERE kind = 'page' AND item_id = OLD.page_id;
    RETURN NULL;
END $function$
;

-- As in 0206, but a vector of 2,048 values goes to its own table as halfvec.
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
        SELECT s.agent_id, s.text INTO row_owner, body FROM talk.summaries AS s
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

-- As in 0248, but the vector leg reads only the table of the query vector's width.
CREATE OR REPLACE FUNCTION memory.search(terms text[], query_vector vector, model text, n integer)
    RETURNS TABLE (ref text, kind text, at timestamptz, grade text, text text, score double precision)
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp SET hnsw.iterative_scan = strict_order
BEGIN ATOMIC
    WITH wanted AS (
        SELECT array_agg(DISTINCT memory.term(word)) AS terms FROM unnest(terms) AS word WHERE memory.term(word) <> ''
    ), held AS (
        SELECT found.message_id, count(*) AS terms
        FROM wanted, unnest(wanted.terms) AS term,
            LATERAL (SELECT m.message_id FROM talk.messages AS m
                     WHERE memory.grams(m.content) @> memory.grams(term)
                         AND m.role IS DISTINCT FROM 'tool' AND length(m.content) <= 20000
                         AND (m.agent_id = public.lina_current_agent() OR m.scope = 'agents')
                         AND m.forgotten_at IS NULL
                         AND strpos(memory.fold(m.content), term) > 0
                     UNION ALL
                     SELECT m.message_id FROM talk.messages AS m
                     WHERE m.role IS DISTINCT FROM 'tool' AND length(m.content) > 20000
                         AND (m.agent_id = public.lina_current_agent() OR m.scope = 'agents')
                         AND m.forgotten_at IS NULL
                         AND strpos(memory.fold(m.content), term) > 0) AS found
        GROUP BY found.message_id
    ), summed AS (
        SELECT found.summary_id, count(*) AS terms
        FROM wanted, unnest(wanted.terms) AS term,
            LATERAL (SELECT s.summary_id FROM talk.summaries AS s
                     WHERE memory.grams(s.text) @> memory.grams(term)
                         AND s.agent_id = public.lina_current_agent()
                         AND strpos(memory.fold(s.text), term) > 0) AS found
        GROUP BY found.summary_id
    ), lined AS (
        SELECT found.line_id, count(*) AS terms
        FROM wanted, unnest(wanted.terms) AS term,
            LATERAL (SELECT l.line_id FROM memory.lines AS l
                     WHERE memory.grams(l.text) @> memory.grams(term)
                         AND l.agent_id IN ('*', public.lina_current_agent()) AND l.state IN ('current', 'contested')
                         AND NOT EXISTS (SELECT 1 FROM memory.line_sources AS s
                                             JOIN talk.messages AS m USING (message_id)
                                         WHERE s.line_id = l.line_id AND m.forgotten_at IS NOT NULL)
                         AND strpos(memory.fold(l.text), term) > 0) AS found
        GROUP BY found.line_id
    ), paged AS (
        SELECT found.slug, count(*) AS terms
        FROM wanted, unnest(wanted.terms) AS term,
            LATERAL (SELECT p.slug FROM memory.pages AS p
                     WHERE memory.grams(p.title || ' ' || p.compiled_truth) @> memory.grams(term)
                         AND p.agent_id IN ('*', public.lina_current_agent())
                         AND strpos(memory.fold(p.title || ' ' || p.compiled_truth), term) > 0) AS found
        GROUP BY found.slug
    ), goaled AS (
        SELECT found.goal_id, count(*) AS terms
        FROM wanted, unnest(wanted.terms) AS term,
            LATERAL (SELECT g.goal_id FROM goals.goals AS g
                     WHERE strpos(memory.fold(concat_ws(' ', g.title, g.direction, nullif(g.line, ''))), term) > 0)
                AS found
        GROUP BY found.goal_id
    ), todoed AS (
        SELECT found.todo_id, count(*) AS terms
        FROM wanted, unnest(wanted.terms) AS term,
            LATERAL (SELECT t.todo_id FROM goals.todos AS t
                     WHERE strpos(memory.fold(concat_ws(' ', t.what, nullif(t.why, ''), nullif(t.line, ''),
                         nullif(t.note, ''), nullif(t.answer, ''))), term) > 0) AS found
        GROUP BY found.todo_id
    ), decided AS (
        SELECT found.decision_id, count(*) AS terms
        FROM wanted, unnest(wanted.terms) AS term,
            LATERAL (SELECT d.decision_id FROM goals.decisions AS d
                     WHERE strpos(memory.fold(coalesce(d.sentence, d.data::text)), term) > 0) AS found
        GROUP BY found.decision_id
    ), hits AS (
        SELECT 'msg:' || m.uid AS ref, 'msg' AS kind, coalesce(m.ts, m.observed_at) AS at,
            coalesce(m.grade, 'external') AS grade, m.content AS body, held.terms, m.message_id AS id
        FROM held JOIN talk.messages AS m USING (message_id)
        UNION ALL
        SELECT 'sum:' || s.summary_id, 'sum', s.made_at, s.grade, s.text, summed.terms, s.summary_id
        FROM summed JOIN talk.summaries AS s USING (summary_id)
        UNION ALL
        -- Midnight UTC, whatever the session's time zone: the tool prints the date in UTC.
        SELECT 'line:' || l.line_id, 'line', l.at::timestamp AT TIME ZONE 'UTC', l.grade, l.text, lined.terms,
            l.line_id
        FROM lined JOIN memory.lines AS l USING (line_id)
        UNION ALL
        SELECT 'page:' || p.slug, 'page', p.compiled_at, 'agent', p.title || ' ' || p.compiled_truth, paged.terms,
            p.page_id
        FROM paged JOIN memory.pages AS p USING (slug)
        UNION ALL
        SELECT 'goal:' || g.goal_id, 'goal', g.changed_at, 'agent',
            concat_ws(' ', g.title, g.direction, nullif(g.line, '')), goaled.terms, 0::bigint
        FROM goaled JOIN goals.goals AS g USING (goal_id)
        UNION ALL
        SELECT 'todo:' || t.todo_id, 'todo', t.state_at,
            CASE WHEN t.opened_by = 'person' THEN 'owner' ELSE 'agent' END,
            concat_ws(' ', t.what, nullif(t.why, ''), nullif(t.line, ''), nullif(t.note, ''), nullif(t.answer, '')),
            todoed.terms, 0::bigint
        FROM todoed JOIN goals.todos AS t USING (todo_id)
        UNION ALL
        SELECT 'decision:' || d.decision_id, 'decision', d.at,
            CASE d.origin WHEN 'person' THEN 'owner' WHEN 'agent' THEN 'agent' ELSE d.origin END,
            coalesce(d.sentence, d.data::text), decided.terms, d.decision_id
        FROM decided JOIN goals.decisions AS d USING (decision_id)
    ), lexical AS (
        SELECT hits.ref, hits.kind, hits.at, hits.grade, hits.body,
            row_number() OVER (ORDER BY hits.terms DESC, hits.at DESC, hits.kind COLLATE "C", hits.id DESC,
                                     hits.ref COLLATE "C") AS lex_rank
        FROM hits
        ORDER BY lex_rank
        LIMIT 50
    ), near_1024 AS (
        SELECT e.kind, e.item_id, e.embedding <=> search.query_vector AS distance
        FROM memory.embeddings AS e
        WHERE public.vector_dims(search.query_vector) = 1024 AND e.model = search.model
            AND e.kind IN ('msg', 'sum', 'line', 'page') AND e.agent_id IN ('*', public.lina_current_agent())
            -- Before the limit: a replaced or ended line, or one whose source is forgotten, keeps its vector, and must
            -- not take a shown line's place.
            AND (e.kind <> 'line' OR EXISTS (
                SELECT 1 FROM memory.lines AS l
                WHERE l.line_id = e.item_id AND l.state IN ('current', 'contested')
                    AND NOT EXISTS (SELECT 1 FROM memory.line_sources AS s JOIN talk.messages AS m USING (message_id)
                                    WHERE s.line_id = l.line_id AND m.forgotten_at IS NOT NULL)))
        ORDER BY e.embedding <=> search.query_vector
        LIMIT 50
    ), near_2048 AS (
        SELECT e.kind, e.item_id, e.embedding <=> search.query_vector::public.halfvec(2048) AS distance
        FROM memory.embeddings_2048 AS e
        WHERE public.vector_dims(search.query_vector) = 2048 AND e.model = search.model
            AND e.kind IN ('msg', 'sum', 'line', 'page') AND e.agent_id IN ('*', public.lina_current_agent())
            -- Before the limit: a replaced or ended line, or one whose source is forgotten, keeps its vector, and must
            -- not take a shown line's place.
            AND (e.kind <> 'line' OR EXISTS (
                SELECT 1 FROM memory.lines AS l
                WHERE l.line_id = e.item_id AND l.state IN ('current', 'contested')
                    AND NOT EXISTS (SELECT 1 FROM memory.line_sources AS s JOIN talk.messages AS m USING (message_id)
                                    WHERE s.line_id = l.line_id AND m.forgotten_at IS NOT NULL)))
        ORDER BY e.embedding <=> search.query_vector::public.halfvec(2048)
        LIMIT 50
    ), near AS (
        SELECT * FROM near_1024 UNION ALL SELECT * FROM near_2048
    ), meant AS (
        SELECT 'msg:' || m.uid AS ref, 'msg' AS kind, coalesce(m.ts, m.observed_at) AS at,
            coalesce(m.grade, 'external') AS grade, m.content AS body, near.distance
        FROM near JOIN talk.messages AS m ON near.kind = 'msg' AND m.message_id = near.item_id
        WHERE m.role IS DISTINCT FROM 'tool' AND (m.agent_id = public.lina_current_agent() OR m.scope = 'agents')
            AND m.forgotten_at IS NULL
        UNION ALL
        SELECT 'sum:' || s.summary_id, 'sum', s.made_at, s.grade, s.text, near.distance
        FROM near JOIN talk.summaries AS s ON near.kind = 'sum' AND s.summary_id = near.item_id
        WHERE s.agent_id = public.lina_current_agent()
        UNION ALL
        SELECT 'line:' || l.line_id, 'line', l.at::timestamp AT TIME ZONE 'UTC', l.grade, l.text, near.distance
        FROM near JOIN memory.lines AS l ON near.kind = 'line' AND l.line_id = near.item_id
        WHERE l.agent_id IN ('*', public.lina_current_agent())
        UNION ALL
        SELECT 'page:' || p.slug, 'page', p.compiled_at, 'agent', p.title || ' ' || p.compiled_truth, near.distance
        FROM near JOIN memory.pages AS p ON near.kind = 'page' AND p.page_id = near.item_id
        WHERE p.agent_id IN ('*', public.lina_current_agent())
    ), legs AS (
        SELECT lexical.ref, lexical.kind, lexical.at, lexical.grade, lexical.body, lexical.lex_rank AS rank
        FROM lexical
        UNION ALL
        SELECT meant.ref, meant.kind, meant.at, meant.grade, meant.body,
            row_number() OVER (ORDER BY meant.distance, meant.ref COLLATE "C") AS vec_rank
        FROM meant
    ), fused AS (
        SELECT legs.ref, legs.kind, legs.at, legs.grade, legs.body,
            sum(1.0 / (60 + legs.rank))::double precision AS score
        FROM legs
        GROUP BY legs.ref, legs.kind, legs.at, legs.grade, legs.body
    )
    SELECT fused.ref, fused.kind, fused.at, fused.grade, memory.excerpt(fused.body, wanted.terms), fused.score
    FROM fused, wanted
    ORDER BY fused.score DESC, fused.at DESC, fused.kind COLLATE "C", fused.ref COLLATE "C"
    LIMIT least(greatest(n, 1), 50);
END;
