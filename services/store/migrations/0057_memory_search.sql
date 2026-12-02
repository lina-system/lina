-- The one search, its lexical leg (lina#1083): a term matches a text that holds it as a substring, both in NFC and
-- lower case. memory.grams gives every one- and two-character window of the folded text, and a GIN index on it
-- answers a term of any length, a two-character Korean term inside a compound word too: a row is a candidate when its
-- grams hold every gram of the term, and strpos then confirms it. The index covers what was said, so tool rows,
-- which only echo a tool's output, are neither indexed nor searched. A message is inserted in every turn, so the
-- index holds rows of up to 20,000 characters only, which costs an insert a few milliseconds at most; the rare longer
-- row is listed by its own small index and checked by strpos alone.
-- Rollback: DROP FUNCTION memory.search(text[], integer), memory.excerpt(text, text[]), memory.term(text);
-- DROP INDEX memory.messages_grams, memory.messages_long; DROP FUNCTION memory.grams(text), memory.fold(text);

CREATE FUNCTION memory.fold(body text) RETURNS text
    LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE
    RETURN pg_catalog.lower(normalize(body, NFC));

-- The pairs from even and from odd positions are each cut by regexp_replace and string_to_array, so no row is built
-- for each gram: a message is inserted in every turn. U+FFFF, a noncharacter, marks the cuts, so only a gram that holds
-- it is not indexed. GIN drops repeated keys itself.
CREATE FUNCTION memory.grams(body text) RETURNS text[]
    LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE
BEGIN ATOMIC
    SELECT pg_catalog.array_remove(
        pg_catalog.string_to_array(f.text, NULL)
        || pg_catalog.string_to_array(pg_catalog.regexp_replace(f.text, '(..)', E'\\1\uFFFF', 'g'), E'\uFFFF')
        || pg_catalog.string_to_array(
               pg_catalog.regexp_replace(pg_catalog.substr(f.text, 2), '(..)', E'\\1\uFFFF', 'g'), E'\uFFFF'),
        '')
    FROM (SELECT memory.fold(body) AS text) AS f;
END;

CREATE INDEX messages_grams ON memory.messages USING gin (memory.grams(content))
    WHERE role IS DISTINCT FROM 'tool' AND length(content) <= 20000;
CREATE INDEX messages_long ON memory.messages (message_id)
    WHERE role IS DISTINCT FROM 'tool' AND length(content) > 20000;

-- A query word as it is matched: folded, then without one trailing Korean particle when two characters or more
-- remain, the longest particle first (the list of hermes_cli/brain/links.py). The shorter term is a substring of the
-- longer one, so nothing the whole word finds is lost.
CREATE FUNCTION memory.term(word text) RETURNS text
    LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE
BEGIN ATOMIC
    SELECT coalesce(
        (SELECT pg_catalog.left(folded.text, -pg_catalog.length(particle))
         FROM unnest(ARRAY['에서', '에게', '께서', '으로', '이랑', '하고', '부터', '까지', '처럼', '보다', '한테',
                           '이나', '이며', '이고', '은', '는', '이', '가', '을', '를', '의', '에', '께', '와', '과',
                           '로', '도', '만', '랑']) AS particle
         WHERE pg_catalog.right(folded.text, pg_catalog.length(particle)) = particle
             AND pg_catalog.length(folded.text) - pg_catalog.length(particle) >= 2
             AND pg_catalog.substr(folded.text, pg_catalog.length(folded.text) - pg_catalog.length(particle), 1)
                 ~ '[가-힣]'
         ORDER BY pg_catalog.length(particle) DESC
         LIMIT 1),
        folded.text)
    FROM (SELECT memory.fold(word) AS text) AS folded;
END;

-- About 240 characters of *body* around the first of the folded *terms* it holds, white space collapsed.
CREATE FUNCTION memory.excerpt(body text, terms text[]) RETURNS text
    LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE
BEGIN ATOMIC
    SELECT CASE WHEN pg_catalog.length(flat.text) <= 240 THEN flat.text
        ELSE concat(CASE WHEN cut.start > 0 THEN '…' END, pg_catalog.substr(flat.text, cut.start + 1, 240),
                    CASE WHEN cut.start + 240 < pg_catalog.length(flat.text) THEN '…' END) END
    FROM (SELECT pg_catalog.btrim(pg_catalog.regexp_replace(normalize(body, NFC), '\s+', ' ', 'g'))
              AS text) AS flat,
        LATERAL (SELECT min(nullif(pg_catalog.strpos(pg_catalog.lower(flat.text), term), 0)) AS at
                 FROM unnest(terms) AS term) AS hit,
        LATERAL (SELECT greatest(0, least(coalesce(hit.at, 1) - 1 - 80, pg_catalog.length(flat.text) - 240))
                     AS start) AS cut;
END;

-- The caller's own rows and the shared rows that hold one of the *terms* at least, the most terms first, then the
-- newest: up to *n* of them, 50 at most. It runs with its owner's rights so that the gram index serves it (Postgres
-- puts no operator that is not leakproof ahead of the row policies), and it filters every row itself.
CREATE FUNCTION memory.search(terms text[], n integer)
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
    )
    SELECT 'msg:' || m.uid, 'msg', coalesce(m.ts, m.observed_at), coalesce(m.grade, 'external'),
        memory.excerpt(m.content, wanted.terms), held.terms::double precision
    FROM held JOIN memory.messages AS m USING (message_id), wanted
    ORDER BY held.terms DESC, coalesce(m.ts, m.observed_at) DESC, m.message_id DESC
    LIMIT least(greatest(n, 1), 50);
END;

REVOKE ALL ON FUNCTION memory.search(text[], integer) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.search(text[], integer) TO lina_app;
