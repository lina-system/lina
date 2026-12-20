-- The brain's lines, and its private and shared pages (lina#1032). A page is shared (agent_id '*') or private to one
-- agent. Row security does not reach a file, so a page with a file, a wiki page of the brain repository, is always
-- shared; only a person page, which is rows only, can be private. A line is one dated item of a page with its grade
-- and the messages it was drawn from. A line and its sources take their page's owner, and a line goes when any of its
-- sources goes. lina_app reads these tables under the agent policy and the shared one and writes none of them: three
-- functions with the owner's rights are the only writers, each holding its rule. The index of the brain repository
-- owns a file page's lines that come from its file (in_file); the refiners add the others. The timeline rows of the
-- imported pages move into lines, and the search finds lines and pages beside messages and summaries.
-- Rollback: recreate memory.search as in 0068_memory_summaries.sql; then DROP FUNCTION brain.person_page(text,
-- boolean), brain.add_line(text, text, date, text, bigint[]), brain.index(text, jsonb); DROP TABLE brain.line_sources,
-- brain.lines; DROP FUNCTION brain.line_sources_drop_line(); DROP INDEX brain.pages_grams; DELETE FROM brain.pages
-- WHERE root_id IS NULL; ALTER TABLE brain.pages NO FORCE ROW LEVEL SECURITY, DISABLE ROW LEVEL SECURITY, DROP COLUMN
-- agent_id CASCADE, DROP COLUMN person, DROP COLUMN compiled_at, ALTER COLUMN page_id DROP DEFAULT, ALTER COLUMN
-- root_id SET NOT NULL, ALTER COLUMN path SET NOT NULL, ALTER COLUMN content_sha256 SET NOT NULL; DROP SEQUENCE
-- brain.page_ids; DELETE FROM memory.refine_marks WHERE refiner = 'index';

-- A rows-only page takes its id here; a file page imported by Python keeps its hash id (0014).
CREATE SEQUENCE brain.page_ids;

ALTER TABLE brain.pages
    ADD COLUMN agent_id text NOT NULL DEFAULT '*',
    -- 'owner', or an id of memory.identities; NULL for a wiki page.
    ADD COLUMN person text,
    -- When the page's text was last written.
    ADD COLUMN compiled_at timestamptz NOT NULL DEFAULT now(),
    ADD UNIQUE (agent_id, person),
    ADD CHECK (agent_id = '*' OR path IS NULL),
    ALTER COLUMN page_id SET DEFAULT nextval('brain.page_ids'),
    -- A person page is rows only; a page indexed from the brain repository has no imported root.
    ALTER COLUMN root_id DROP NOT NULL,
    ALTER COLUMN path DROP NOT NULL,
    ALTER COLUMN content_sha256 DROP NOT NULL;

CREATE TABLE brain.lines (
    line_id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    agent_id text NOT NULL DEFAULT '*',
    page_slug text REFERENCES brain.pages (slug) ON UPDATE CASCADE ON DELETE CASCADE,
    -- An external item no page claims yet.
    who text,
    at date NOT NULL,
    grade text NOT NULL CHECK (grade IN ('owner', 'agent', 'external')),
    text text NOT NULL,
    -- A line of the page's file: the index owns these rows.
    in_file boolean NOT NULL DEFAULT false,
    confirmed_by bigint REFERENCES memory.messages (message_id) ON DELETE SET NULL,
    made_at timestamptz NOT NULL DEFAULT now(),
    CHECK (page_slug IS NOT NULL OR who IS NOT NULL)
);
CREATE INDEX lines_page ON brain.lines (page_slug, at);

CREATE TABLE brain.line_sources (
    line_id bigint NOT NULL REFERENCES brain.lines (line_id) ON DELETE CASCADE,
    message_id bigint NOT NULL REFERENCES memory.messages (message_id) ON DELETE CASCADE,
    agent_id text NOT NULL DEFAULT '*',
    PRIMARY KEY (line_id, message_id)
);
CREATE INDEX line_sources_message ON brain.line_sources (message_id);

-- The event trigger (0014) gave each of the three lina_agent_rows; every agent also reads the shared rows.
CREATE POLICY lina_shared_rows ON brain.pages FOR SELECT TO lina_app USING (agent_id = '*');
CREATE POLICY lina_shared_rows ON brain.lines FOR SELECT TO lina_app USING (agent_id = '*');
CREATE POLICY lina_shared_rows ON brain.line_sources FOR SELECT TO lina_app USING (agent_id = '*');
GRANT SELECT ON brain.lines, brain.line_sources TO lina_app;

CREATE INDEX lines_grams ON brain.lines USING gin (memory.grams(text));
CREATE INDEX pages_grams ON brain.pages USING gin (memory.grams(title || ' ' || compiled_truth));

-- A line must not outlive a source. A message lina_app deletes takes its source rows by the foreign key, and lina_app
-- cannot delete a line, so this runs with its owner's rights.
CREATE FUNCTION brain.line_sources_drop_line() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    DELETE FROM brain.lines WHERE line_id = OLD.line_id;
    RETURN NULL;
END $$;

CREATE TRIGGER line_sources_drop_line AFTER DELETE ON brain.line_sources
    FOR EACH ROW EXECUTE FUNCTION brain.line_sources_drop_line();

-- The page of one *person*, the shared one or the caller's private one, made at its first use. A file's slug never
-- holds ':', so a person page's slug is never a file's.
CREATE FUNCTION brain.person_page(person text, private boolean) RETURNS text
    LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
BEGIN ATOMIC
    INSERT INTO brain.pages (slug, agent_id, person, type, title, compiled_truth)
    SELECT normalize('person:' || person_page.person
                     || CASE WHEN person_page.private THEN '@' || owner.agent_id ELSE '' END, NFC),
        owner.agent_id, person_page.person, 'person', person_page.person, ''
    FROM (SELECT CASE WHEN person_page.private THEN public.lina_current_agent() ELSE '*' END AS agent_id) AS owner
    ON CONFLICT (agent_id, person) DO NOTHING;
    SELECT p.slug FROM brain.pages AS p
    WHERE p.agent_id = CASE WHEN person_page.private THEN public.lina_current_agent() ELSE '*' END
        AND p.person = person_page.person;
END;

-- One line on *page* (shared or the caller's), or about *who* when no page claims it yet, drawn from *sources*, which
-- must be messages the caller may read. It is trusted no more than its least trusted source and never above agent: a
-- conclusion is an agent's inference even from the owner's own words. A text the page already holds, once folded,
-- adds nothing: then the line id is NULL.
CREATE FUNCTION brain.add_line(page text, who text, at date, text text, sources bigint[]) RETURNS bigint
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    page_owner text := '*';
    made bigint;
BEGIN
    IF add_line.page IS NOT NULL THEN
        SELECT p.agent_id INTO page_owner FROM brain.pages AS p WHERE p.slug = add_line.page;
        IF NOT coalesce(page_owner IN ('*', public.lina_current_agent()), false) THEN
            RAISE EXCEPTION 'page % is neither shared nor the caller''s', add_line.page
                USING ERRCODE = 'insufficient_privilege';
        END IF;
    END IF;
    IF EXISTS (SELECT 1 FROM unnest(add_line.sources) AS s(message_id)
               WHERE NOT EXISTS (SELECT 1 FROM memory.messages AS m
                                 WHERE m.message_id = s.message_id
                                     AND (m.agent_id = public.lina_current_agent() OR m.scope = 'agents'))) THEN
        RAISE EXCEPTION 'a source of the line is not a message the caller may read'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF EXISTS (SELECT 1 FROM brain.lines AS l
               WHERE (l.page_slug = add_line.page
                      OR (add_line.page IS NULL AND l.page_slug IS NULL AND l.who = add_line.who))
                   AND memory.fold(l.text) = memory.fold(add_line.text)) THEN
        RETURN NULL;
    END IF;
    INSERT INTO brain.lines (agent_id, page_slug, who, at, grade, text)
    VALUES (page_owner, add_line.page, add_line.who, add_line.at,
            (SELECT memory.lowest_grade(ARRAY[memory.lowest_grade(array_agg(m.grade)), 'agent'])
             FROM memory.messages AS m WHERE m.message_id = ANY (add_line.sources)),
            add_line.text)
    RETURNING line_id INTO made;
    INSERT INTO brain.line_sources (line_id, message_id, agent_id)
    SELECT DISTINCT made, s.message_id, page_owner FROM unnest(add_line.sources) AS s(message_id);
    RETURN made;
END $$;

-- Converges the index of the file pages to the brain repository at commit *head*. *pages* holds every page file
-- there: {slug, path, type (null when the file names none), title, compiled, sha256, lines: [{at, grade, text, ref}]}.
-- A line keeps its row, and with it its id and sources, for as long as its text stays in the file; its date and grade
-- are the file's, so a line moved here from the timeline is graded as its file reads now. A source is only ever added
-- here: deleting a source row deletes its line, so a ref taken off a line in the file leaves the row.
CREATE FUNCTION brain.index(head text, pages jsonb) RETURNS void
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    -- A page whose file is gone goes with its lines. Its atoms, which nothing reads any more, go too: their deferred
    -- key (0014) would refuse the commit.
    WITH gone AS (
        DELETE FROM brain.pages AS p
        WHERE p.path IS NOT NULL
            AND NOT EXISTS (SELECT 1 FROM jsonb_array_elements(index.pages) AS f
                            WHERE normalize(f->>'slug', NFC) = p.slug)
        RETURNING p.slug
    )
    DELETE FROM brain.atoms AS a USING gone WHERE a.page_slug = gone.slug;

    WITH files AS (
        SELECT normalize(f.slug, NFC) AS slug, normalize(f.path, NFC) AS path, f.type,
            normalize(f.title, NFC) AS title, f.compiled, f.sha256
        FROM jsonb_to_recordset(index.pages)
            AS f(slug text, path text, type text, title text, compiled text, sha256 text)
    ), changed AS (
        UPDATE brain.pages AS p
        SET path = files.path, title = files.title, compiled_truth = files.compiled, content_sha256 = files.sha256,
            type = coalesce(files.type, p.type),
            compiled_at = CASE WHEN p.content_sha256 IS DISTINCT FROM files.sha256 THEN now() ELSE p.compiled_at END
        FROM files
        WHERE p.slug = files.slug
            AND (p.content_sha256, p.path, p.title) IS DISTINCT FROM (files.sha256, files.path, files.title)
    )
    INSERT INTO brain.pages (slug, path, type, title, compiled_truth, content_sha256)
    SELECT files.slug, files.path, coalesce(files.type, 'concept'), files.title, files.compiled, files.sha256
    FROM files
    WHERE NOT EXISTS (SELECT 1 FROM brain.pages AS p WHERE p.slug = files.slug);

    -- The files' lines, one for each text of a page (the first one's date and grade), against the rows of the files'
    -- lines. A line with no date keeps the day it was first indexed.
    WITH wanted AS (
        SELECT DISTINCT ON (f.slug, l.line->>'text') f.slug, l.line->>'text' AS text,
            (l.line->>'at')::date AS at, l.line->>'grade' AS grade, f.n, l.n AS m
        FROM (SELECT normalize(e.page->>'slug', NFC) AS slug, e.page->'lines' AS lines, e.n
              FROM jsonb_array_elements(index.pages) WITH ORDINALITY AS e(page, n)) AS f,
            jsonb_array_elements(f.lines) WITH ORDINALITY AS l(line, n)
        ORDER BY f.slug, l.line->>'text', l.n
    ), left_file AS (
        DELETE FROM brain.lines AS b
        WHERE b.in_file
            AND NOT EXISTS (SELECT 1 FROM wanted WHERE wanted.slug = b.page_slug AND wanted.text = b.text)
    ), stayed AS (
        UPDATE brain.lines AS b SET at = coalesce(wanted.at, b.at), grade = wanted.grade
        FROM wanted
        WHERE b.page_slug = wanted.slug AND b.in_file AND b.text = wanted.text
            AND (b.at, b.grade) IS DISTINCT FROM (coalesce(wanted.at, b.at), wanted.grade)
    )
    INSERT INTO brain.lines (page_slug, at, grade, text, in_file)
    SELECT wanted.slug, coalesce(wanted.at, current_date), wanted.grade, wanted.text, true
    FROM wanted
    WHERE NOT EXISTS (SELECT 1 FROM brain.lines AS b
                      WHERE b.page_slug = wanted.slug AND b.in_file AND b.text = wanted.text)
    ORDER BY wanted.n, wanted.m;

    -- A source row for each line whose ref names a stored message, as for the timeline rows below. Its own statement,
    -- since the lines inserted above are not visible inside theirs.
    INSERT INTO brain.line_sources (line_id, message_id)
    SELECT DISTINCT b.line_id, m.message_id
    FROM jsonb_array_elements(index.pages) AS f
    CROSS JOIN jsonb_array_elements(f->'lines') AS l
    JOIN memory.messages AS m ON m.uid = substr(l->>'ref', 5)
    JOIN brain.lines AS b ON b.page_slug = normalize(f->>'slug', NFC) AND b.in_file AND b.text = l->>'text'
    WHERE l->>'ref' LIKE 'msg:%'
    ON CONFLICT DO NOTHING;

    INSERT INTO memory.refine_marks (refiner, subject, mark) VALUES ('index', '*', index.head)
    ON CONFLICT (refiner, subject) DO UPDATE SET mark = excluded.mark;
END $$;

REVOKE ALL ON FUNCTION brain.person_page(text, boolean), brain.add_line(text, text, date, text, bigint[]),
    brain.index(text, jsonb) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION brain.person_page(text, boolean), brain.add_line(text, text, date, text, bigint[]),
    brain.index(text, jsonb) TO lina_app;

-- The timeline rows move into lines of their files: one line for each text of a page, the first entry's, and a source
-- row for each entry whose reference names a stored message. Python still writes brain.timeline, so it stays.
INSERT INTO brain.lines (page_slug, at, grade, text, in_file)
SELECT entry.page_slug, coalesce(entry.entry_date, current_date), entry.grade, entry.text, true
FROM (SELECT DISTINCT ON (t.page_slug, t.text) t.page_slug, t.text, t.entry_date, t.grade, t.line, t.entry_id
      FROM brain.timeline AS t
      ORDER BY t.page_slug, t.text, t.line, t.entry_id) AS entry
ORDER BY entry.page_slug, entry.line, entry.entry_id;

INSERT INTO brain.line_sources (line_id, message_id)
SELECT DISTINCT l.line_id, m.message_id
FROM brain.timeline AS t
JOIN brain.lines AS l ON l.page_slug = t.page_slug AND l.text = t.text
JOIN memory.messages AS m ON t.source_ref = 'msg:' || m.uid;

-- As 0068, and the lines and pages the caller may read, the shared ones and its own, that hold a term, ranked with
-- the messages and summaries by the same rule; messages and summaries come out among themselves exactly as before.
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
    )
    SELECT hits.ref, hits.kind, hits.at, hits.grade, memory.excerpt(hits.body, wanted.terms),
        hits.terms::double precision
    FROM hits, wanted
    ORDER BY hits.terms DESC, hits.at DESC, hits.kind, hits.id DESC
    LIMIT least(greatest(n, 1), 50);
END;
