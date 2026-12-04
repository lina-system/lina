-- The person named in a page file's front matter (lina#1751). A marked head is skipped, and that front matter is
-- not in the table yet, so the next pass has to read the files again.
ALTER TABLE brain.pages ADD COLUMN marked_person text;

DELETE FROM memory.refine_marks WHERE refiner = 'index';

-- Converges the index of the file pages to the brain repository at commit *head*. *pages* holds every page file
-- there: {slug, path, type (null when the file names none), title, compiled, sha256, person (null when the file
-- names none), lines: [{at, grade, text, ref}]}.
-- A line keeps its row, and with it its id and sources, for as long as its text stays in the file; its date and grade
-- are the file's, so a line moved here from the timeline is graded as its file reads now. A source is only ever added
-- here: deleting a source row deletes its line, so a ref taken off a line in the file leaves the row.
CREATE OR REPLACE FUNCTION brain.index(head text, pages jsonb) RETURNS void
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
            normalize(f.title, NFC) AS title, f.compiled, f.sha256,
            nullif(btrim(normalize(f.person, NFC)), '') AS person
        FROM jsonb_to_recordset(index.pages)
            AS f(slug text, path text, type text, title text, compiled text, sha256 text, person text)
    ), changed AS (
        UPDATE brain.pages AS p
        SET path = files.path, title = files.title, compiled_truth = files.compiled, content_sha256 = files.sha256,
            type = coalesce(files.type, p.type), marked_person = files.person,
            compiled_at = CASE WHEN p.content_sha256 IS DISTINCT FROM files.sha256 THEN now() ELSE p.compiled_at END
        FROM files
        WHERE p.slug = files.slug
            AND (p.content_sha256, p.path, p.title, p.marked_person)
                IS DISTINCT FROM (files.sha256, files.path, files.title, files.person)
    )
    INSERT INTO brain.pages (slug, path, type, title, compiled_truth, content_sha256, marked_person)
    SELECT files.slug, files.path, coalesce(files.type, 'concept'), files.title, files.compiled, files.sha256,
        files.person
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
