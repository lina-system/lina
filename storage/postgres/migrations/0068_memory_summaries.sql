-- Summaries of older turns, and the marks of the refiners that make them (lina#1409). The refine loop of the core
-- reads raw rows off the turn path and writes what it derives from them; the summary refiner writes a tree: a leaf
-- (depth 0) stands for a run of a conversation's turns, a node one depth up for a run of summaries below it. A
-- summary names its run by turn seq, and the messages under it are always the rows of memory.messages whose turn is
-- of its conversation with a seq from from_turn to to_turn: the store grades it by them, deletes it with any of them,
-- and open renders them. Summaries of one depth never overlap in a conversation, so what is due is recomputed from
-- the rows and a killed core repeats nothing it stored. A refiner's mark (memory.refine_marks) says how far it got
-- for one subject; the summary refiner needs none, its summaries are its mark. The search finds the caller's own
-- summaries beside its messages, as kind sum.
-- Rollback: recreate memory.search as in 0057_memory_search.sql; DROP TRIGGER messages_drop_summaries ON
-- memory.messages; DROP TABLE memory.refine_marks, memory.summaries; DROP FUNCTION memory.messages_drop_summaries(),
-- memory.summaries_grade();

CREATE TABLE memory.summaries (
    summary_id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    agent_id text NOT NULL,
    conversation_id uuid NOT NULL,
    depth integer NOT NULL CHECK (depth >= 0),
    from_turn bigint NOT NULL,
    to_turn bigint NOT NULL CHECK (to_turn >= from_turn),
    grade text NOT NULL,
    text text NOT NULL,
    made_at timestamptz NOT NULL DEFAULT now(),
    FOREIGN KEY (conversation_id, agent_id) REFERENCES memory.conversations (conversation_id, agent_id),
    EXCLUDE USING gist (conversation_id WITH =, depth WITH =, int8range(from_turn, to_turn, '[]') WITH &&)
);

-- A summary is trusted no more than the least trusted message under it, so no writer passes a grade.
CREATE FUNCTION memory.summaries_grade() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    NEW.grade := (SELECT memory.lowest_grade(array_agg(coalesce(m.grade, 'external')))
                  FROM memory.turns AS t JOIN memory.messages AS m ON m.turn_id = t.turn_id
                  WHERE t.conversation_id = NEW.conversation_id AND t.seq BETWEEN NEW.from_turn AND NEW.to_turn);
    RETURN NEW;
END $$;

CREATE TRIGGER summaries_grade BEFORE INSERT OR UPDATE ON memory.summaries
    FOR EACH ROW EXECUTE FUNCTION memory.summaries_grade();

-- A summary must not outlive what it restates: a deleted message takes every summary over its turn, at any depth.
-- The refiner then makes them again from the rows that are left.
CREATE FUNCTION memory.messages_drop_summaries() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    DELETE FROM memory.summaries AS s USING memory.turns AS t
    WHERE t.turn_id = OLD.turn_id AND s.conversation_id = t.conversation_id
        AND t.seq BETWEEN s.from_turn AND s.to_turn;
    RETURN NULL;
END $$;

-- Only a turn's message can be under a summary, so the delete paths of rows with no turn pay nothing.
CREATE TRIGGER messages_drop_summaries AFTER DELETE ON memory.messages
    FOR EACH ROW WHEN (OLD.turn_id IS NOT NULL) EXECUTE FUNCTION memory.messages_drop_summaries();

-- subject: a conversation, a page, or '*'; mark: a turn, a message id, or a digest.
CREATE TABLE memory.refine_marks (
    refiner text NOT NULL,
    subject text NOT NULL,
    mark text NOT NULL,
    PRIMARY KEY (refiner, subject)
);

-- A summary is short (the refiner aims at a few thousand characters), so every one is indexed.
CREATE INDEX summaries_grams ON memory.summaries USING gin (memory.grams(text));

-- As 0057, and the caller's own summaries that hold a term, ranked with the messages by the same rule. The kind and
-- the row id break a tie of terms and time, so messages come out among themselves exactly as before.
CREATE OR REPLACE FUNCTION memory.search(terms text[], n integer)
    RETURNS TABLE (ref text, kind text, at timestamptz, grade text, text text, score double precision)
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp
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
    ), hits AS (
        SELECT 'msg:' || m.uid AS ref, 'msg' AS kind, coalesce(m.ts, m.observed_at) AS at,
            coalesce(m.grade, 'external') AS grade, m.content AS body, held.terms, m.message_id AS id
        FROM held JOIN memory.messages AS m USING (message_id)
        UNION ALL
        SELECT 'sum:' || s.summary_id, 'sum', s.made_at, s.grade, s.text, summed.terms, s.summary_id
        FROM summed JOIN memory.summaries AS s USING (summary_id)
    )
    SELECT hits.ref, hits.kind, hits.at, hits.grade, memory.excerpt(hits.body, wanted.terms),
        hits.terms::double precision
    FROM hits, wanted
    ORDER BY hits.terms DESC, hits.at DESC, hits.kind, hits.id DESC
    LIMIT least(greatest(n, 1), 50);
END;
