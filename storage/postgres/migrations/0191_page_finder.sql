-- One place finds the page for a name (lina#1898). A name reaches a page by an identifying code, a folded title or an
-- alias; the same thing never gets a second page of its type. A page's codes are `scheme:value` strings (a listing
-- code with its market, `krx:005930`; a registry number, `lei:...`), kept folded. A rows-only person page's `person`
-- is its identity and counts as the code `person:<person>`, without being copied into `codes`. brain.page_for is the
-- one function that picks a page from a name, and a trigger refuses a second page for every other writer.
-- Rollback: CREATE OR REPLACE brain.person_page as in 0077_brain_lines.sql; DROP TRIGGER pages_one_page ON brain.pages;
-- DROP FUNCTION brain.pages_one_page(), brain.page_for(text, text, text[], boolean, boolean),
-- brain.matching_pages(text, text, text[], text), brain.all_codes(text[], text), brain.name_key(text);
-- DELETE FROM brain.aliases WHERE origin = 'name'; restore the origin check of 0014_brain.sql on brain.aliases;
-- DROP INDEX brain.pages_codes; ALTER TABLE brain.pages DROP COLUMN codes.

ALTER TABLE brain.pages ADD COLUMN codes text[] NOT NULL DEFAULT '{}';
CREATE INDEX pages_codes ON brain.pages USING gin (codes);

-- A name a writer found the page by.
ALTER TABLE brain.aliases DROP CONSTRAINT aliases_origin_check;
ALTER TABLE brain.aliases ADD CONSTRAINT aliases_origin_check
    CHECK (origin IN ('slug', 'title', 'frontmatter', 'merge', 'name'));

-- The form names, aliases and codes are compared in: NFC, lower case, white space collapsed and trimmed. It is
-- `alias_key` of hermes_cli/brain/page.py but for Python's full case folding (`ß` stays `ß`; Postgres 15 has no
-- casefold), so the finder folds an alias's own text here and never compares with a stored alias_key.
CREATE FUNCTION brain.name_key(name text) RETURNS text
    LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE
    RETURN btrim(regexp_replace(lower(normalize(name, NFC)), '[[:space:]]+', ' ', 'g'));

-- The codes of a page, folded: its own and, on a rows-only person page, the one its person gives.
CREATE FUNCTION brain.all_codes(codes text[], person text) RETURNS text[]
    LANGUAGE sql IMMUTABLE PARALLEL SAFE
    RETURN CASE WHEN person IS NULL THEN codes ELSE codes || brain.name_key('person:' || person) END;

-- The slugs of the pages of type *kind* and owner *owner* that *name* and *codes* name. The first of these steps that
-- matches anything gives the result:
--   1. code: a page that holds one of the given codes;
--   2. title: a page whose folded title is the folded name;
--   3. alias: a page with an alias of that folded name.
-- A person code is an identity, so with one only the code step runs: a page titled as the person is not theirs.
-- A page that conflicts is never a match in any step: for some scheme both it and the given codes have codes, and it
-- holds none of the given values of that scheme. So two codes that differ never join two pages, even when the names
-- agree.
-- The code comes first, though a name's title is the more common way in. When a name's title is page B's and its
-- code is page A's, finding B first would put A's code on B and leave two pages for one code.
-- Internal: no grant. It reads every page, so only the functions of this file call it.
CREATE FUNCTION brain.matching_pages(kind text, name text, codes text[], owner text) RETURNS SETOF text
    LANGUAGE sql STABLE SET search_path = pg_catalog, pg_temp
BEGIN ATOMIC
    WITH given AS (
        SELECT coalesce(array_agg(DISTINCT brain.name_key(c)), '{}') AS codes
        FROM unnest(matching_pages.codes) AS c
    ), wanted AS (
        SELECT brain.name_key(matching_pages.name) AS key
    ), open AS (
        SELECT p.slug, p.title, brain.all_codes(p.codes, p.person) AS codes
        FROM brain.pages AS p, given
        WHERE p.type = matching_pages.kind AND p.agent_id = matching_pages.owner
            AND NOT EXISTS (
                SELECT 1 FROM unnest(brain.all_codes(p.codes, p.person)) AS held(code)
                WHERE EXISTS (SELECT 1 FROM unnest(given.codes) AS g(code)
                              WHERE split_part(g.code, ':', 1) = split_part(held.code, ':', 1))
                    AND NOT EXISTS (SELECT 1 FROM unnest(given.codes) AS g(code)
                                    WHERE g.code = ANY (brain.all_codes(p.codes, p.person))
                                        AND split_part(g.code, ':', 1) = split_part(held.code, ':', 1)))
    ), by_code AS (
        SELECT open.slug FROM open, given WHERE open.codes && given.codes
    ), wanted_name AS (
        SELECT wanted.key FROM wanted, given
        WHERE wanted.key <> ''
            AND NOT EXISTS (SELECT 1 FROM unnest(given.codes) AS g(code) WHERE g.code LIKE 'person:%')
    ), by_title AS (
        SELECT open.slug FROM open, wanted_name AS wanted
        WHERE brain.name_key(open.title) = wanted.key
    ), by_alias AS (
        SELECT open.slug FROM open, wanted_name AS wanted
        WHERE EXISTS (SELECT 1 FROM brain.aliases AS a
                      WHERE a.slug = open.slug AND brain.name_key(a.alias) = wanted.key)
    )
    SELECT slug FROM by_code
    UNION ALL
    SELECT slug FROM by_title WHERE NOT EXISTS (SELECT 1 FROM by_code)
    UNION ALL
    SELECT slug FROM by_alias WHERE NOT EXISTS (SELECT 1 FROM by_code) AND NOT EXISTS (SELECT 1 FROM by_title);
END;

-- The slug of the page *name* and *codes* name, among the shared pages, or the caller's private ones when *private*.
-- One match: the page, which gains each given code it lacks (never a `person:` code: an identity is set only when a
-- page is made) and, on a shared page, *name* as an alias when it is neither its title nor an alias already. A private
-- page gets no alias: brain.aliases has no owner, and every agent reads it. Two or more matches: NULL, and never a
-- page. None: NULL, or with *make* a new rows-only page whose title is *name*. Its slug is `person:<person>` for a
-- page with a person code, else `<kind>:<name>`, with ` (<first code>)` after the name when it has codes, and `@<agent>`
-- when private. Two passes that make the same thing take turns, so the second finds the first's page.
CREATE FUNCTION brain.page_for(kind text, name text, codes text[], private boolean, make boolean) RETURNS text
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    owner text := CASE WHEN page_for.private THEN public.lina_current_agent() ELSE '*' END;
    given text[];
    persons text[];
    found text[];
    page text;
    made text;
BEGIN
    IF page_for.name IS NULL OR btrim(page_for.name) = '' THEN
        RAISE EXCEPTION 'a page needs a name' USING ERRCODE = 'invalid_parameter_value';
    END IF;
    IF EXISTS (SELECT 1 FROM unnest(coalesce(page_for.codes, '{}')) AS c
               WHERE c IS NULL OR strpos(c, ':') = 0
                   OR btrim(split_part(c, ':', 1)) = '' OR btrim(substr(c, strpos(c, ':') + 1)) = '') THEN
        RAISE EXCEPTION 'a code is scheme:value, with both parts' USING ERRCODE = 'invalid_parameter_value';
    END IF;
    SELECT coalesce(array_agg(brain.name_key(c) ORDER BY n), '{}') INTO given
    FROM (SELECT DISTINCT ON (brain.name_key(c)) c, n
          FROM unnest(coalesce(page_for.codes, '{}')) WITH ORDINALITY AS u(c, n)
          ORDER BY brain.name_key(c), n) AS first;
    SELECT coalesce(array_agg(DISTINCT substr(c, strpos(c, ':') + 1)), '{}') INTO persons
    FROM unnest(coalesce(page_for.codes, '{}')) AS c WHERE brain.name_key(split_part(c, ':', 1)) = 'person';
    IF cardinality(persons) > 1 THEN
        RAISE EXCEPTION 'a page has one person' USING ERRCODE = 'invalid_parameter_value';
    END IF;

    -- A lookup that may add a code takes the lock too: two calls with two codes of one scheme could otherwise each
    -- find the same page and give it both.
    IF page_for.make OR cardinality(given) > 0 THEN
        PERFORM pg_advisory_xact_lock(hashtextextended('brain.page_for:' || page_for.kind || ':' || owner, 0));
    END IF;
    SELECT coalesce(array_agg(m), '{}') INTO found FROM brain.matching_pages(page_for.kind, page_for.name, given, owner) AS m;

    IF cardinality(found) > 1 THEN
        RETURN NULL;
    ELSIF cardinality(found) = 1 THEN
        page := found[1];
        UPDATE brain.pages AS p
        SET codes = p.codes || (SELECT array_agg(g) FROM unnest(given) AS g
                                WHERE g <> ALL (brain.all_codes(p.codes, p.person)) AND g NOT LIKE 'person:%')
        WHERE p.slug = page
            AND EXISTS (SELECT 1 FROM unnest(given) AS g
                        WHERE g <> ALL (brain.all_codes(p.codes, p.person)) AND g NOT LIKE 'person:%');
        IF owner = '*' THEN
            INSERT INTO brain.aliases (alias_key, slug, alias, origin)
            SELECT brain.name_key(page_for.name), p.slug, page_for.name, 'name'
            FROM brain.pages AS p
            WHERE p.slug = page AND brain.name_key(p.title) <> brain.name_key(page_for.name)
                AND NOT EXISTS (SELECT 1 FROM brain.aliases AS a
                                WHERE a.slug = page AND brain.name_key(a.alias) = brain.name_key(page_for.name))
            ON CONFLICT ON CONSTRAINT aliases_pkey DO NOTHING;
        END IF;
        RETURN page;
    ELSIF NOT page_for.make THEN
        RETURN NULL;
    END IF;

    made := normalize(
        CASE WHEN cardinality(persons) = 1 THEN 'person:' || persons[1]
             ELSE page_for.kind || ':' || page_for.name
                 || coalesce(' (' || (SELECT g FROM unnest(given) AS g WHERE g NOT LIKE 'person:%' LIMIT 1) || ')', '')
        END || CASE WHEN page_for.private THEN '@' || owner ELSE '' END, NFC);
    INSERT INTO brain.pages (slug, agent_id, person, type, title, compiled_truth, codes)
    VALUES (made, owner, persons[1], page_for.kind, page_for.name, '',
            coalesce((SELECT array_agg(g) FROM unnest(given) AS g WHERE g NOT LIKE 'person:%'), '{}'));
    RETURN made;
END $$;

-- No second page, for every writer. A page holds at most one code of each scheme, so two codes that differ never
-- join on one page. A rows-only page, or a page with codes, is one only when no other page of its
-- type and owner shares one of its codes, and a rows-only page is made only when no page already matches it. A file
-- page with no codes is the person's own, so it costs nothing and is never refused: the index of the brain repository
-- and the Python import are untouched. The same lock as brain.page_for keeps two writers from each making one.
CREATE FUNCTION brain.pages_one_page() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    rows_only boolean := TG_OP = 'INSERT' AND NEW.path IS NULL;
    existing text;
    scheme text;
BEGIN
    IF NOT rows_only AND cardinality(NEW.codes) = 0 THEN
        RETURN NEW;
    END IF;
    NEW.codes := coalesce((SELECT array_agg(DISTINCT brain.name_key(c)) FROM unnest(NEW.codes) AS c), '{}');
    SELECT split_part(c, ':', 1) INTO scheme FROM unnest(brain.all_codes(NEW.codes, NEW.person)) AS c
    GROUP BY 1 HAVING count(*) > 1 LIMIT 1;
    IF scheme IS NOT NULL THEN
        RAISE EXCEPTION 'page % would hold two % codes', NEW.slug, scheme USING ERRCODE = 'check_violation';
    END IF;
    PERFORM pg_advisory_xact_lock(hashtextextended('brain.page_for:' || NEW.type || ':' || NEW.agent_id, 0));
    SELECT p.slug INTO existing FROM brain.pages AS p
    WHERE p.type = NEW.type AND p.agent_id = NEW.agent_id AND p.slug <> NEW.slug
        AND brain.all_codes(p.codes, p.person) && brain.all_codes(NEW.codes, NEW.person)
    LIMIT 1;
    IF existing IS NULL AND rows_only THEN
        SELECT m INTO existing
        FROM brain.matching_pages(NEW.type, NEW.title, brain.all_codes(NEW.codes, NEW.person), NEW.agent_id) AS m
        WHERE m <> NEW.slug LIMIT 1;
    END IF;
    IF existing IS NOT NULL THEN
        RAISE EXCEPTION 'a % page already names this: %', NEW.type, existing USING ERRCODE = 'unique_violation';
    END IF;
    RETURN NEW;
END $$;

CREATE TRIGGER pages_one_page BEFORE INSERT OR UPDATE OF codes ON brain.pages
    FOR EACH ROW EXECUTE FUNCTION brain.pages_one_page();

-- The page of one person is the page of the code `person:<person>`: this decides nothing of its own.
CREATE OR REPLACE FUNCTION brain.person_page(person text, private boolean) RETURNS text
    LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
BEGIN ATOMIC
    SELECT brain.page_for('person', person_page.person, ARRAY['person:' || person_page.person],
                          person_page.private, true);
END;

REVOKE ALL ON FUNCTION brain.name_key(text), brain.all_codes(text[], text), brain.matching_pages(text, text, text[], text),
    brain.page_for(text, text, text[], boolean, boolean), brain.pages_one_page() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION brain.page_for(text, text, text[], boolean, boolean) TO lina_app;
