-- memory.search as in 0311, with the 2,048 leg's cast of the query inside a test of its width (lina#1533). From
-- PostgreSQL 18 a SQL function plans each statement with its arguments' values, so a 1,024-value query's cast to
-- halfvec(2048) was folded while planning and failed, even in the leg its width keeps out. The CASE is folded with it:
-- a 1,024-value query drops the cast, and a 2,048-value one keeps the plain cast the HNSW index orders by.
-- Rollback: recreate memory.search as in 0311.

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
        SELECT e.kind, e.item_id, e.embedding <=> CASE WHEN public.vector_dims(search.query_vector) = 2048 THEN search.query_vector::public.halfvec(2048) END AS distance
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
        ORDER BY e.embedding <=> CASE WHEN public.vector_dims(search.query_vector) = 2048 THEN search.query_vector::public.halfvec(2048) END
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
