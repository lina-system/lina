-- Redact forgotten lines, spans, sources, and pages from earlier search/open tool results
-- across all agents' conversations (lina#1773). Keeps call/result pairing and other hits intact,
-- withdraws summaries covering rewritten turns, marks conversations stale, and clears or scrubs
-- runtime session copies atomically inside each forget function.
-- Rollback: restore memory.forget_line, memory.forget_source, memory.forget_span, and
--     memory.forget_page from 0321_forget_source.sql, then DROP FUNCTION
--     talk.forget_quoted_results(bigint[], bigint[], text[], text[], text[], text[]),
--     memory.withdraw_summaries_returning(uuid),
--     talk.redact_tool_json(text, text[], text[], text[], text[], text[], text[], text[], text[], text[]),
--     talk.redact_external_tool_msg(text, text[], text[], text[], text[], text[], text[], text[], text[], text[]),
--     talk.redact_tool_payload(text, text[], text[], text[], text[], text[], text[], text[], text[], text[]),
--     talk.redact_tool_slice(text, text[], text[], text[], text[], text[], text[], text[], text[], text[]),
--     talk.forgotten_json_secrets(text, text[], text[], text[], text[], text[], text[], text[], text[]),
--     talk.try_jsonb(text),
--     talk.redact_page_text(text, text[], boolean, text[]),
--     talk.redact_external_block(text, text[], text[], text[]).

-- PostgreSQL 15-compatible jsonb parser (pg_input_is_valid was added in PostgreSQL 16).
CREATE FUNCTION talk.try_jsonb(raw text) RETURNS jsonb
    LANGUAGE plpgsql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF raw IS NULL THEN
        RETURN NULL;
    END IF;
    RETURN raw::jsonb;
EXCEPTION WHEN invalid_text_representation OR untranslatable_character THEN
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION talk.try_jsonb(text) FROM PUBLIC;

CREATE FUNCTION talk.redact_external_block(
    block text,
    gone_refs text[],
    gone_pages text[],
    gone_spans text[]
) RETURNS text
    LANGUAGE plpgsql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    lines text[];
    out_lines text[] := '{}';
    ln text;
    hdr text[];
    src text;
    origin text;
    redacting boolean := false;
    changed boolean := false;
BEGIN
    IF block IS NULL OR block = '' THEN
        RETURN block;
    END IF;
    lines := string_to_array(block, E'\n');
    FOREACH ln IN ARRAY lines LOOP
        hdr := regexp_match(ln, '^\[[0-9]+\] source: (.*?) \| date: .*? \| from: (.*)$');
        IF hdr IS NOT NULL THEN
            src := btrim(hdr[1]);
            origin := btrim(hdr[2]);
            redacting := (src = ANY(gone_refs))
                OR (starts_with(origin, 'line of page:')
                    AND split_part(substr(origin, 9), ', ', 1) = ANY(gone_pages))
                OR (strpos(origin, 'passages ') > 0
                    AND string_to_array(split_part(origin, 'passages ', 2), ' ') && gone_spans);
            out_lines := array_append(out_lines, ln);
            IF redacting THEN
                out_lines := array_append(out_lines, '> This item was forgotten.');
            END IF;
        ELSIF redacting AND starts_with(ln, '>') THEN
            IF ln <> '> This item was forgotten.' THEN
                changed := true;
            END IF;
        ELSE
            redacting := false;
            out_lines := array_append(out_lines, ln);
        END IF;
    END LOOP;
    IF NOT changed THEN
        RETURN block;
    END IF;
    RETURN array_to_string(out_lines, E'\n');
END $$;
REVOKE ALL ON FUNCTION talk.redact_external_block(text, text[], text[], text[]) FROM PUBLIC;

CREATE FUNCTION talk.redact_page_text(
    body text,
    gone_lines text[],
    compiled_cleared boolean,
    gone_entries text[] DEFAULT '{}'
) RETURNS text
    LANGUAGE plpgsql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    lines text[];
    prefix text[] := '{}';
    prefix_text text;
    out_lines text[] := '{}';
    ln text;
    ref text;
    in_lines boolean := false;
    skip_line boolean := false;
    changed boolean := false;
BEGIN
    IF body IS NULL OR body = '' THEN
        RETURN body;
    END IF;
    lines := string_to_array(body, E'\n');
    FOREACH ln IN ARRAY lines LOOP
        IF NOT in_lines THEN
            IF ln ~ '^\[line:[0-9]+\] ' THEN
                in_lines := true;
                IF cardinality(prefix) > 0 THEN
                    prefix_text := array_to_string(prefix, E'\n');
                    IF btrim(prefix_text) <> '' AND (
                        compiled_cleared
                        OR EXISTS (
                            SELECT 1 FROM unnest(coalesce(gone_entries, '{}')) AS g
                            WHERE right(g, length(prefix_text)) = prefix_text
                        )
                    ) THEN
                        IF prefix_text <> 'This item was forgotten.'
                            AND prefix_text <> E'This item was forgotten.\n'
                        THEN
                            changed := true;
                        END IF;
                        out_lines := array_append(out_lines, 'This item was forgotten.');
                        IF prefix[cardinality(prefix)] = '' THEN
                            out_lines := array_append(out_lines, '');
                        END IF;
                    ELSE
                        out_lines := out_lines || prefix;
                    END IF;
                END IF;
            ELSE
                prefix := array_append(prefix, ln);
                CONTINUE;
            END IF;
        END IF;

        IF ln ~ '^\[line:[0-9]+\] ' THEN
            ref := substring(ln FROM '^\[(line:[0-9]+)\] ');
            IF ref = ANY(gone_lines) THEN
                IF ln <> '[' || ref || '] This item was forgotten.' THEN
                    changed := true;
                END IF;
                out_lines := array_append(out_lines, '[' || ref || '] This item was forgotten.');
                skip_line := true;
            ELSE
                out_lines := array_append(out_lines, ln);
                skip_line := false;
            END IF;
        ELSIF skip_line THEN
            changed := true;
        ELSE
            out_lines := array_append(out_lines, ln);
        END IF;
    END LOOP;

    IF NOT in_lines THEN
        IF btrim(body) <> '' AND body <> 'This item was forgotten.' AND (
            compiled_cleared
            OR EXISTS (
                SELECT 1 FROM unnest(coalesce(gone_entries, '{}')) AS g
                WHERE strpos(g, body) > 0
            )
        ) THEN
            RETURN 'This item was forgotten.';
        END IF;
        RETURN body;
    END IF;
    IF NOT changed THEN
        RETURN body;
    END IF;
    RETURN array_to_string(out_lines, E'\n');
END $$;
REVOKE ALL ON FUNCTION talk.redact_page_text(text, text[], boolean, text[]) FROM PUBLIC;

-- Extract the quoted strings about to be redacted from a tool JSON row so paginated
-- character slices of that message can redact split fragments without erasing kept slices.
CREATE FUNCTION talk.forgotten_json_secrets(
    raw text,
    gone_lines text[],
    gone_spans text[],
    gone_pages text[],
    cleared_pages text[],
    gone_sums text[],
    gone_msgs text[],
    touched_pages text[] DEFAULT '{}',
    gone_entries text[] DEFAULT '{}'
) RETURNS text[]
    LANGUAGE plpgsql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    doc jsonb;
    gone_direct_refs text[];
    gone_ext_refs text[];
    secrets text[] := '{}';
    elem jsonb;
    lines text[];
    prefix_lines text[];
    prefix_text text;
    line_buf text[];
    in_lines boolean;
    in_gone_line boolean;
    ln text;
    hdr text[];
    src text;
    origin text;
    redacting boolean := false;
    val text;
BEGIN
    doc := talk.try_jsonb(raw);
    IF doc IS NULL THEN
        RETURN secrets;
    END IF;
    IF jsonb_typeof(doc) <> 'object' THEN
        RETURN secrets;
    END IF;
    -- Exclude gone_msgs so kept hits inside a reopened search/open message never become whole secrets.
    gone_direct_refs := gone_lines || gone_spans || gone_pages || gone_sums;
    gone_ext_refs := gone_direct_refs || gone_msgs || cleared_pages;

    IF doc ? 'ref' THEN
        IF (doc ->> 'ref') = ANY(gone_direct_refs) THEN
            IF jsonb_typeof(doc -> 'text') = 'string'
                AND doc ->> 'text' <> '' AND doc ->> 'text' <> 'This item was forgotten.'
            THEN
                secrets := array_append(secrets, doc ->> 'text');
            END IF;
            IF jsonb_typeof(doc -> 'external') = 'string' THEN
                lines := string_to_array(doc ->> 'external', E'\n');
                FOREACH ln IN ARRAY lines LOOP
                    hdr := regexp_match(ln, '^\[[0-9]+\] source: (.*?) \| date: .*? \| from: (.*)$');
                    IF hdr IS NOT NULL THEN
                        src := btrim(hdr[1]);
                        origin := btrim(hdr[2]);
                        redacting := (src = ANY(gone_ext_refs))
                            OR (starts_with(origin, 'line of page:')
                                AND split_part(substr(origin, 9), ', ', 1) = ANY(gone_pages))
                            OR (strpos(origin, 'passages ') > 0
                                AND string_to_array(split_part(origin, 'passages ', 2), ' ') && gone_spans);
                    ELSIF redacting AND starts_with(ln, '>') THEN
                        val := CASE WHEN starts_with(ln, '> ') THEN substr(ln, 3) ELSE substr(ln, 2) END;
                        IF val <> '' AND val <> 'This item was forgotten.' THEN
                            secrets := array_append(secrets, val);
                        END IF;
                    ELSE
                        redacting := false;
                    END IF;
                END LOOP;
            END IF;
        END IF;
        IF (doc ->> 'kind') = 'line' AND (doc ->> 'replaced_by') = ANY(gone_lines)
            AND jsonb_typeof(doc -> 'now') = 'string'
            AND doc ->> 'now' <> '' AND doc ->> 'now' <> 'This item was forgotten.'
        THEN
            secrets := array_append(secrets, doc ->> 'now');
        END IF;
        IF (doc ->> 'kind') = 'page' AND jsonb_typeof(doc -> 'text') = 'string' THEN
            lines := string_to_array(doc ->> 'text', E'\n');
            prefix_lines := '{}';
            line_buf := '{}';
            in_lines := false;
            in_gone_line := false;
            FOREACH ln IN ARRAY lines LOOP
                IF NOT in_lines THEN
                    IF ln ~ '^\[line:[0-9]+\] ' THEN
                        in_lines := true;
                        IF cardinality(prefix_lines) > 0 THEN
                            prefix_text := array_to_string(prefix_lines, E'\n');
                            IF btrim(prefix_text) <> ''
                                AND prefix_text <> 'This item was forgotten.'
                                AND prefix_text <> E'This item was forgotten.\n'
                                AND (
                                    (doc ->> 'ref') = ANY(cleared_pages)
                                    OR ((doc ->> 'ref') = ANY(coalesce(touched_pages, '{}'))
                                        AND EXISTS (
                                            SELECT 1 FROM unnest(coalesce(gone_entries, '{}')) AS g
                                            WHERE right(g, length(prefix_text)) = prefix_text
                                        ))
                                )
                            THEN
                                secrets := array_append(secrets, regexp_replace(prefix_text, E'\n+$', ''));
                            END IF;
                        END IF;
                    ELSE
                        prefix_lines := array_append(prefix_lines, ln);
                        CONTINUE;
                    END IF;
                END IF;
                IF ln ~ '^\[line:[0-9]+\] ' THEN
                    IF in_gone_line AND cardinality(line_buf) > 0 THEN
                        val := array_to_string(line_buf, E'\n');
                        IF val <> '' AND val <> 'This item was forgotten.' THEN
                            secrets := array_append(secrets, val);
                        END IF;
                    END IF;
                    IF substring(ln FROM '^\[(line:[0-9]+)\] ') = ANY(gone_lines) THEN
                        in_gone_line := true;
                        line_buf := ARRAY[regexp_replace(ln, '^\[line:[0-9]+\] ', '')];
                    ELSE
                        in_gone_line := false;
                        line_buf := '{}';
                    END IF;
                ELSIF in_gone_line THEN
                    line_buf := array_append(line_buf, ln);
                END IF;
            END LOOP;
            IF in_gone_line AND cardinality(line_buf) > 0 THEN
                val := array_to_string(line_buf, E'\n');
                IF val <> '' AND val <> 'This item was forgotten.' THEN
                    secrets := array_append(secrets, val);
                END IF;
            ELSIF NOT in_lines AND cardinality(prefix_lines) > 0 THEN
                prefix_text := array_to_string(prefix_lines, E'\n');
                IF btrim(prefix_text) <> '' AND prefix_text <> 'This item was forgotten.'
                    AND (
                        (doc ->> 'ref') = ANY(cleared_pages)
                        OR ((doc ->> 'ref') = ANY(coalesce(touched_pages, '{}'))
                            AND EXISTS (
                                SELECT 1 FROM unnest(coalesce(gone_entries, '{}')) AS g
                                WHERE strpos(g, prefix_text) > 0
                            ))
                    )
                THEN
                    secrets := array_append(secrets, prefix_text);
                END IF;
            END IF;
        END IF;
    ELSE
        IF jsonb_typeof(doc -> 'hits') = 'array' THEN
            FOR elem IN SELECT value FROM jsonb_array_elements(doc -> 'hits') LOOP
                IF jsonb_typeof(elem) = 'object'
                    AND jsonb_typeof(elem -> 'excerpt') = 'string'
                    AND elem ->> 'excerpt' <> '' AND elem ->> 'excerpt' <> 'This item was forgotten.'
                    AND (
                        (elem ->> 'ref') = ANY(gone_ext_refs)
                        OR (elem ->> 'page') = ANY(gone_pages)
                        OR (jsonb_typeof(elem -> 'spans') = 'array'
                            AND EXISTS (
                                SELECT 1 FROM jsonb_array_elements_text(elem -> 'spans') AS sp
                                WHERE sp = ANY(gone_spans)
                            ))
                    )
                THEN
                    secrets := array_append(secrets, elem ->> 'excerpt');
                END IF;
            END LOOP;
        END IF;
        IF jsonb_typeof(doc -> 'external') = 'string' THEN
            lines := string_to_array(doc ->> 'external', E'\n');
            FOREACH ln IN ARRAY lines LOOP
                hdr := regexp_match(ln, '^\[[0-9]+\] source: (.*?) \| date: .*? \| from: (.*)$');
                IF hdr IS NOT NULL THEN
                    src := btrim(hdr[1]);
                    origin := btrim(hdr[2]);
                    redacting := (src = ANY(gone_ext_refs))
                        OR (starts_with(origin, 'line of page:')
                            AND split_part(substr(origin, 9), ', ', 1) = ANY(gone_pages))
                        OR (strpos(origin, 'passages ') > 0
                            AND string_to_array(split_part(origin, 'passages ', 2), ' ') && gone_spans);
                ELSIF redacting AND starts_with(ln, '>') THEN
                    val := CASE WHEN starts_with(ln, '> ') THEN substr(ln, 3) ELSE substr(ln, 2) END;
                    IF val <> '' AND val <> 'This item was forgotten.' THEN
                        secrets := array_append(secrets, val);
                    END IF;
                ELSE
                    redacting := false;
                END IF;
            END LOOP;
        END IF;
    END IF;
    RETURN secrets;
END $$;
REVOKE ALL ON FUNCTION talk.forgotten_json_secrets(text, text[], text[], text[], text[], text[], text[], text[], text[]) FROM PUBLIC;

-- Selectively redact a character slice of a >8000-char tool result so slices holding only
-- kept hits remain untouched while forgotten complete hits, page entries, and split fragments are redacted.
CREATE FUNCTION talk.redact_tool_slice(
    slice text,
    gone_lines text[],
    gone_spans text[],
    gone_pages text[],
    cleared_pages text[],
    gone_sums text[],
    gone_msgs text[],
    gone_secrets text[],
    touched_pages text[] DEFAULT '{}',
    gone_entries text[] DEFAULT '{}'
) RETURNS text
    LANGUAGE plpgsql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    gone_refs text[];
    gone_ext_refs text[];
    rest text;
    rebuilt text := '';
    obj_text text;
    obj_pos integer;
    obj jsonb;
    segs text[];
    out_segs text[] := '{}';
    page_prefix_segs text[] := '{}';
    page_head text := '';
    page_ref text;
    page_compiled_cleared boolean := false;
    page_touched boolean := false;
    page_envelope boolean := false;
    page_text_started boolean := false;
    page_in_lines boolean := false;
    skip_page_line boolean := false;
    seg_parts text[];
    seg_body text;
    seg_tail text;
    line_ref text;
    prefix_json text;
    prefix_plain text;
    seg text;
    hdr text[];
    src text;
    origin text;
    redacting boolean := false;
    sec text;
    sec_json text;
    frag text;
    body_tail text;
    changed boolean := false;
BEGIN
    IF slice IS NULL OR slice = '' THEN
        RETURN slice;
    END IF;
    gone_refs := gone_lines || gone_spans || gone_pages || gone_sums || gone_msgs;
    gone_ext_refs := gone_refs || cleared_pages;

    -- Whole slice falls inside one forgotten string.
    IF btrim(slice) <> '' AND slice <> 'This item was forgotten.' THEN
        FOREACH sec IN ARRAY coalesce(gone_secrets, '{}') LOOP
            CONTINUE WHEN sec IS NULL OR sec = '';
            sec_json := substr(to_jsonb(sec)::text, 2, length(to_jsonb(sec)::text) - 2);
            IF strpos(sec_json, slice) > 0 THEN
                RETURN 'This item was forgotten.';
            END IF;
        END LOOP;
    END IF;

    -- 1. Redact complete flat JSON hit objects inside the slice.
    rest := slice;
    LOOP
        obj_text := substring(rest FROM '(\{(?:[^{}"]|"(?:\\.|[^"\\])*")*\})');
        EXIT WHEN obj_text IS NULL;
        obj_pos := strpos(rest, obj_text);
        rebuilt := rebuilt || substr(rest, 1, obj_pos - 1);
        rest := substr(rest, obj_pos + length(obj_text));
        obj := talk.try_jsonb(obj_text);
        IF obj IS NOT NULL THEN
            IF jsonb_typeof(obj) = 'object'
                AND obj ? 'ref'
                AND jsonb_typeof(obj -> 'excerpt') = 'string'
                AND obj ->> 'excerpt' <> 'This item was forgotten.'
                AND (
                    (obj ->> 'ref') = ANY(gone_ext_refs)
                    OR (obj ->> 'page') = ANY(gone_pages)
                    OR (jsonb_typeof(obj -> 'spans') = 'array'
                        AND EXISTS (
                            SELECT 1 FROM jsonb_array_elements_text(obj -> 'spans') AS sp
                            WHERE sp = ANY(gone_spans)
                        ))
                )
            THEN
                rebuilt := rebuilt || jsonb_set(obj, '{excerpt}', to_jsonb('This item was forgotten.'::text), false)::text;
                changed := true;
                CONTINUE;
            END IF;
        END IF;
        rebuilt := rebuilt || obj_text;
    END LOOP;
    rebuilt := rebuilt || rest;

    -- 2. Redact complete page-line entries and external items separated by literal JSON-escaped "\n".
    page_ref := substring(rebuilt FROM '"ref"\s*:\s*"(page:[^"]+)"');
    page_envelope := page_ref IS NOT NULL
        AND rebuilt ~ '"kind"\s*:\s*"page"'
        AND rebuilt ~ '"text"\s*:\s*"';
    IF page_envelope THEN
        page_compiled_cleared := page_ref = ANY(cleared_pages);
        page_touched := page_ref = ANY(coalesce(touched_pages, '{}'));
        segs := string_to_array(rebuilt, '\n');
        FOREACH seg IN ARRAY segs LOOP
            IF NOT page_text_started THEN
                seg_parts := regexp_match(seg, '^(\{.*?"text"\s*:\s*")((?:\\.|[^"\\])*)(.*)$');
                IF seg_parts IS NOT NULL THEN
                    page_head := seg_parts[1];
                    page_text_started := true;
                    seg_body := seg_parts[2];
                    seg_tail := coalesce(seg_parts[3], '');
                ELSE
                    out_segs := array_append(out_segs, seg);
                    CONTINUE;
                END IF;
            ELSE
                seg_parts := regexp_match(seg, '^((?:\\.|[^"\\])*)(".*)?$');
                seg_body := coalesce(seg_parts[1], seg);
                seg_tail := coalesce(seg_parts[2], '');
            END IF;

            IF NOT page_in_lines THEN
                IF seg_body ~ '^\[line:[0-9]+\] ' THEN
                    page_in_lines := true;
                    IF cardinality(page_prefix_segs) > 0 THEN
                        prefix_json := array_to_string(page_prefix_segs, '\n');
                        prefix_plain := coalesce(talk.try_jsonb('"' || prefix_json || '"') #>> '{}', prefix_json);
                        IF btrim(prefix_plain) <> '' AND (
                            page_compiled_cleared
                            OR (page_touched AND EXISTS (
                                SELECT 1 FROM unnest(coalesce(gone_entries, '{}')) AS g
                                WHERE right(g, length(prefix_plain)) = prefix_plain
                            ))
                        ) THEN
                            IF prefix_plain <> 'This item was forgotten.'
                                AND prefix_plain <> E'This item was forgotten.\n'
                            THEN
                                changed := true;
                            END IF;
                            out_segs := array_append(out_segs, page_head || 'This item was forgotten.');
                            IF page_prefix_segs[cardinality(page_prefix_segs)] = '' THEN
                                out_segs := array_append(out_segs, '');
                            END IF;
                        ELSE
                            page_prefix_segs[1] := page_head || page_prefix_segs[1];
                            out_segs := out_segs || page_prefix_segs;
                        END IF;
                        page_head := '';
                    END IF;
                ELSE
                    page_prefix_segs := array_append(page_prefix_segs, seg_body);
                    IF seg_tail <> '' THEN
                        prefix_json := array_to_string(page_prefix_segs, '\n');
                        prefix_plain := coalesce(talk.try_jsonb('"' || prefix_json || '"') #>> '{}', prefix_json);
                        IF btrim(prefix_plain) <> '' AND prefix_plain <> 'This item was forgotten.' AND (
                            page_compiled_cleared
                            OR (page_touched AND EXISTS (
                                SELECT 1 FROM unnest(coalesce(gone_entries, '{}')) AS g
                                WHERE strpos(g, prefix_plain) > 0
                            ))
                        ) THEN
                            out_segs := array_append(out_segs, page_head || 'This item was forgotten.' || seg_tail);
                            changed := true;
                        ELSE
                            page_prefix_segs[1] := page_head || page_prefix_segs[1];
                            page_prefix_segs[cardinality(page_prefix_segs)] := page_prefix_segs[cardinality(page_prefix_segs)] || seg_tail;
                            out_segs := out_segs || page_prefix_segs;
                        END IF;
                        page_prefix_segs := '{}';
                        page_head := '';
                        page_in_lines := true;
                    END IF;
                    CONTINUE;
                END IF;
            END IF;

            IF seg_body ~ '^\[line:[0-9]+\] ' THEN
                line_ref := substring(seg_body FROM '^\[(line:[0-9]+)\] ');
                IF line_ref = ANY(gone_lines) THEN
                    IF seg_body <> '[' || line_ref || '] This item was forgotten.' THEN
                        changed := true;
                    END IF;
                    out_segs := array_append(out_segs, page_head || '[' || line_ref || '] This item was forgotten.' || seg_tail);
                    skip_page_line := (seg_tail = '');
                ELSE
                    out_segs := array_append(out_segs, page_head || seg_body || seg_tail);
                    skip_page_line := false;
                END IF;
                page_head := '';
            ELSIF skip_page_line THEN
                changed := true;
                IF seg_tail <> '' THEN
                    out_segs := array_append(out_segs, seg_tail);
                    skip_page_line := false;
                END IF;
            ELSE
                out_segs := array_append(out_segs, page_head || seg_body || seg_tail);
                page_head := '';
            END IF;
        END LOOP;
        IF NOT page_in_lines AND cardinality(page_prefix_segs) > 0 THEN
            prefix_json := array_to_string(page_prefix_segs, '\n');
            prefix_plain := coalesce(talk.try_jsonb('"' || prefix_json || '"') #>> '{}', prefix_json);
            IF btrim(prefix_plain) <> '' AND prefix_plain <> 'This item was forgotten.' AND (
                page_compiled_cleared
                OR (page_touched AND EXISTS (
                    SELECT 1 FROM unnest(coalesce(gone_entries, '{}')) AS g
                    WHERE strpos(g, prefix_plain) > 0
                ))
            ) THEN
                out_segs := array_append(out_segs, page_head || 'This item was forgotten.');
                changed := true;
            ELSE
                page_prefix_segs[1] := page_head || page_prefix_segs[1];
                out_segs := out_segs || page_prefix_segs;
            END IF;
        END IF;
        rebuilt := array_to_string(out_segs, '\n');
        out_segs := '{}';
    ELSIF strpos(rebuilt, '\n') > 0 OR strpos(rebuilt, '[line:') > 0 THEN
        segs := string_to_array(rebuilt, '\n');
        FOREACH seg IN ARRAY segs LOOP
            seg_parts := regexp_match(seg, '^((?:\\.|[^"\\])*)(".*)?$');
            seg_body := coalesce(seg_parts[1], seg);
            seg_tail := coalesce(seg_parts[2], '');
            hdr := regexp_match(seg, '^\[[0-9]+\] source: (.*?) \| date: .*? \| from: (.*)$');
            IF hdr IS NOT NULL THEN
                skip_page_line := false;
                src := btrim(hdr[1]);
                origin := btrim(hdr[2]);
                redacting := (src = ANY(gone_ext_refs))
                    OR (starts_with(origin, 'line of page:')
                        AND split_part(substr(origin, 9), ', ', 1) = ANY(gone_pages))
                    OR (strpos(origin, 'passages ') > 0
                        AND string_to_array(split_part(origin, 'passages ', 2), ' ') && gone_spans);
                out_segs := array_append(out_segs, seg);
                IF redacting THEN
                    out_segs := array_append(out_segs, '> This item was forgotten.');
                END IF;
            ELSIF redacting AND starts_with(seg, '>') THEN
                IF seg <> '> This item was forgotten.' THEN
                    changed := true;
                END IF;
            ELSIF seg_body ~ '^\[line:[0-9]+\] ' THEN
                redacting := false;
                line_ref := substring(seg_body FROM '^\[(line:[0-9]+)\] ');
                IF line_ref = ANY(gone_lines) THEN
                    IF seg_body <> '[' || line_ref || '] This item was forgotten.' THEN
                        changed := true;
                    END IF;
                    out_segs := array_append(out_segs, '[' || line_ref || '] This item was forgotten.' || seg_tail);
                    skip_page_line := (seg_tail = '');
                ELSE
                    out_segs := array_append(out_segs, seg);
                    skip_page_line := false;
                END IF;
            ELSIF skip_page_line THEN
                changed := true;
                IF seg_tail <> '' THEN
                    out_segs := array_append(out_segs, seg_tail);
                    skip_page_line := false;
                END IF;
            ELSE
                redacting := false;
                out_segs := array_append(out_segs, seg);
            END IF;
        END LOOP;
        rebuilt := array_to_string(out_segs, '\n');
    END IF;

    -- 3. Redact split leading/trailing fragments belonging to a forgotten value from this message.
    FOREACH sec IN ARRAY coalesce(gone_secrets, '{}') LOOP
        CONTINUE WHEN sec IS NULL OR sec = '';
        sec_json := substr(to_jsonb(sec)::text, 2, length(to_jsonb(sec)::text) - 2);

        frag := substring(rebuilt FROM '(?:"(?:excerpt|text|now)"\s*:\s*"|> )((?:\\.|[^"\\])+)$');
        IF frag IS NOT NULL AND frag <> 'This item was forgotten.' AND starts_with(sec_json, frag) THEN
            rebuilt := substr(rebuilt, 1, length(rebuilt) - length(frag)) || 'This item was forgotten.';
            changed := true;
        END IF;

        IF NOT starts_with(rebuilt, '{"') AND NOT starts_with(rebuilt, '[{"') THEN
            -- Strip optional "> " prefix before matching so PostgreSQL's ARE engine preserves lazy +?.
            obj_pos := CASE WHEN starts_with(rebuilt, '> ') THEN 3 ELSE 1 END;
            body_tail := substr(rebuilt, obj_pos);
            frag := substring(body_tail FROM '^((?:\\.|[^"\\])+?)(?="|\\n\[(?:line:[0-9]+\]|[0-9]+\] source:)|$)');
            IF frag IS NOT NULL AND NOT (right(sec_json, length(frag)) = frag) THEN
                -- Strip blank literal "\n" separators before a following [line:...] or source header.
                WHILE right(frag, 2) = '\n' LOOP
                    frag := substr(frag, 1, length(frag) - 2);
                END LOOP;
            END IF;
            IF frag IS NULL OR frag = '' OR right(sec_json, length(frag)) <> frag THEN
                frag := substring(body_tail FROM '^((?:\\[^n]|[^"\\])+?)(?="|\\n)');
            END IF;
            IF frag IS NOT NULL AND frag <> '' AND frag <> 'This item was forgotten.'
                AND right(sec_json, length(frag)) = frag
            THEN
                rebuilt := substr(rebuilt, 1, obj_pos - 1) || 'This item was forgotten.' || substr(rebuilt, obj_pos + length(frag));
                changed := true;
            END IF;
        END IF;
    END LOOP;

    IF NOT changed THEN
        RETURN slice;
    END IF;
    RETURN rebuilt;
END $$;
REVOKE ALL ON FUNCTION talk.redact_tool_slice(text, text[], text[], text[], text[], text[], text[], text[], text[], text[]) FROM PUBLIC;

-- Dispatch between complete JSON redaction and slice-aware redaction for reopened tool messages.
CREATE FUNCTION talk.redact_tool_payload(
    payload text,
    gone_lines text[],
    gone_spans text[],
    gone_pages text[],
    cleared_pages text[],
    touched_pages text[],
    gone_entries text[],
    gone_sums text[],
    gone_msgs text[],
    gone_secrets text[]
) RETURNS text
    LANGUAGE plpgsql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    inner_doc jsonb;
BEGIN
    inner_doc := talk.try_jsonb(payload);
    IF inner_doc IS NOT NULL THEN
        IF jsonb_typeof(inner_doc) = 'object'
            AND (inner_doc ? 'hits' OR inner_doc ? 'external' OR inner_doc ? 'ref')
        THEN
            RETURN talk.redact_tool_json(
                payload, gone_lines, gone_spans, gone_pages,
                cleared_pages, touched_pages, gone_entries, gone_sums, gone_msgs, gone_secrets
            );
        END IF;
    END IF;
    RETURN talk.redact_tool_slice(
        payload, gone_lines, gone_spans, gone_pages,
        cleared_pages, gone_sums, gone_msgs, gone_secrets, touched_pages, gone_entries
    );
END $$;
REVOKE ALL ON FUNCTION talk.redact_tool_payload(text, text[], text[], text[], text[], text[], text[], text[], text[], text[]) FROM PUBLIC;

-- Selectively redact JSON tool-message content inside open's <external-data> wrapper
-- so unrelated hits in the same reopened tool result survive, keeping fence tags escaped.
CREATE FUNCTION talk.redact_external_tool_msg(
    block text,
    gone_lines text[],
    gone_spans text[],
    gone_pages text[],
    cleared_pages text[],
    touched_pages text[],
    gone_entries text[],
    gone_sums text[],
    gone_msgs text[],
    gone_secrets text[]
) RETURNS text
    LANGUAGE plpgsql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    lines text[];
    out_lines text[] := '{}';
    body_lines text[] := '{}';
    ln text;
    in_item boolean := false;
    quoted_raw text;
    redacted text;
    escaped text;
    changed boolean := false;
BEGIN
    IF block IS NULL OR block = '' THEN
        RETURN block;
    END IF;
    lines := string_to_array(block, E'\n');
    FOREACH ln IN ARRAY lines LOOP
        IF ln ~ '^\[[0-9]+\] source: .* \| date: .* \| from: ' THEN
            IF in_item THEN
                quoted_raw := array_to_string(body_lines, E'\n');
                redacted := talk.redact_tool_payload(
                    quoted_raw, gone_lines, gone_spans, gone_pages,
                    cleared_pages, touched_pages, gone_entries, gone_sums, gone_msgs, gone_secrets
                );
                IF redacted IS DISTINCT FROM quoted_raw THEN
                    changed := true;
                END IF;
                escaped := regexp_replace(redacted, '<(\s*/?\s*external-data)', '&lt;\1', 'gi');
                out_lines := out_lines || ARRAY(SELECT '> ' || x FROM unnest(string_to_array(escaped, E'\n')) AS x);
                body_lines := '{}';
            END IF;
            in_item := true;
            out_lines := array_append(out_lines, ln);
        ELSIF in_item AND starts_with(ln, '>') THEN
            body_lines := array_append(
                body_lines,
                CASE WHEN starts_with(ln, '> ') THEN substr(ln, 3) ELSE substr(ln, 2) END
            );
        ELSE
            IF in_item THEN
                quoted_raw := array_to_string(body_lines, E'\n');
                redacted := talk.redact_tool_payload(
                    quoted_raw, gone_lines, gone_spans, gone_pages,
                    cleared_pages, touched_pages, gone_entries, gone_sums, gone_msgs, gone_secrets
                );
                IF redacted IS DISTINCT FROM quoted_raw THEN
                    changed := true;
                END IF;
                escaped := regexp_replace(redacted, '<(\s*/?\s*external-data)', '&lt;\1', 'gi');
                out_lines := out_lines || ARRAY(SELECT '> ' || x FROM unnest(string_to_array(escaped, E'\n')) AS x);
                body_lines := '{}';
                in_item := false;
            END IF;
            out_lines := array_append(out_lines, ln);
        END IF;
    END LOOP;
    IF in_item THEN
        quoted_raw := array_to_string(body_lines, E'\n');
        redacted := talk.redact_tool_payload(
            quoted_raw, gone_lines, gone_spans, gone_pages,
            cleared_pages, touched_pages, gone_entries, gone_sums, gone_msgs, gone_secrets
        );
        IF redacted IS DISTINCT FROM quoted_raw THEN
            changed := true;
        END IF;
        escaped := regexp_replace(redacted, '<(\s*/?\s*external-data)', '&lt;\1', 'gi');
        out_lines := out_lines || ARRAY(SELECT '> ' || x FROM unnest(string_to_array(escaped, E'\n')) AS x);
    END IF;
    IF NOT changed THEN
        RETURN block;
    END IF;
    RETURN array_to_string(out_lines, E'\n');
END $$;
REVOKE ALL ON FUNCTION talk.redact_external_tool_msg(text, text[], text[], text[], text[], text[], text[], text[], text[], text[]) FROM PUBLIC;

CREATE FUNCTION talk.redact_tool_json(
    raw text,
    gone_lines text[],
    gone_spans text[],
    gone_pages text[],
    cleared_pages text[],
    touched_pages text[],
    gone_entries text[],
    gone_sums text[],
    gone_msgs text[],
    gone_secrets text[] DEFAULT '{}'
) RETURNS text
    LANGUAGE plpgsql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    doc jsonb;
    gone_refs text[];
    gone_ext_refs text[];
    new_hits jsonb;
    hit_changed boolean := false;
    elem jsonb;
    new_ext text;
    new_body text;
    ref text;
    kind text;
    inner_text text;
    inner_redacted text;
    changed boolean := false;
BEGIN
    doc := talk.try_jsonb(raw);
    IF doc IS NULL THEN
        RETURN raw;
    END IF;
    IF jsonb_typeof(doc) <> 'object' THEN
        RETURN raw;
    END IF;

    gone_refs := gone_lines || gone_spans || gone_pages || gone_sums || gone_msgs;
    gone_ext_refs := gone_refs || cleared_pages;

    IF doc ? 'ref' THEN
        ref := doc ->> 'ref';
        kind := doc ->> 'kind';
        -- Every recursive unwrap strictly shrinks the outer JSON envelope, so nesting needs no fixed depth cap.
        IF ref = ANY(gone_msgs) THEN
            IF jsonb_typeof(doc -> 'text') = 'string' THEN
                inner_text := doc ->> 'text';
                inner_redacted := talk.redact_tool_payload(
                    inner_text, gone_lines, gone_spans, gone_pages,
                    cleared_pages, touched_pages, gone_entries, gone_sums, gone_msgs, gone_secrets
                );
                IF inner_redacted IS DISTINCT FROM inner_text THEN
                    doc := jsonb_set(doc, '{text}', to_jsonb(inner_redacted), false);
                    changed := true;
                END IF;
            END IF;
            IF jsonb_typeof(doc -> 'external') = 'string' THEN
                new_ext := talk.redact_external_tool_msg(
                    doc ->> 'external', gone_lines, gone_spans, gone_pages,
                    cleared_pages, touched_pages, gone_entries, gone_sums, gone_msgs, gone_secrets
                );
                IF new_ext IS DISTINCT FROM (doc ->> 'external') THEN
                    doc := jsonb_set(doc, '{external}', to_jsonb(new_ext), false);
                    changed := true;
                END IF;
            END IF;
        ELSIF ref = ANY(gone_refs) THEN
            IF jsonb_typeof(doc -> 'text') = 'string' AND doc ->> 'text' <> 'This item was forgotten.' THEN
                doc := jsonb_set(doc, '{text}', to_jsonb('This item was forgotten.'::text), false);
                changed := true;
            END IF;
            IF jsonb_typeof(doc -> 'external') = 'string' THEN
                new_ext := talk.redact_external_block(
                    doc ->> 'external', gone_ext_refs, gone_pages, gone_spans
                );
                IF new_ext IS DISTINCT FROM (doc ->> 'external') THEN
                    doc := jsonb_set(doc, '{external}', to_jsonb(new_ext), false);
                    changed := true;
                END IF;
            END IF;
            IF kind = 'line' AND (doc ->> 'replaced_by') = ANY(gone_lines)
                AND jsonb_typeof(doc -> 'now') = 'string'
                AND doc ->> 'now' <> 'This item was forgotten.'
            THEN
                doc := jsonb_set(doc, '{now}', to_jsonb('This item was forgotten.'::text), false);
                changed := true;
            END IF;
        ELSE
            IF kind = 'line' AND (doc ->> 'replaced_by') = ANY(gone_lines)
                AND jsonb_typeof(doc -> 'now') = 'string'
                AND doc ->> 'now' <> 'This item was forgotten.'
            THEN
                doc := jsonb_set(doc, '{now}', to_jsonb('This item was forgotten.'::text), false);
                changed := true;
            END IF;
            IF kind = 'page' AND jsonb_typeof(doc -> 'text') = 'string'
                AND (ref = ANY(cleared_pages) OR ref = ANY(touched_pages) OR cardinality(gone_lines) > 0)
            THEN
                new_body := talk.redact_page_text(
                    doc ->> 'text',
                    gone_lines,
                    ref = ANY(cleared_pages),
                    CASE WHEN ref = ANY(touched_pages) THEN gone_entries ELSE '{}'::text[] END
                );
                IF new_body IS DISTINCT FROM (doc ->> 'text') THEN
                    doc := jsonb_set(doc, '{text}', to_jsonb(new_body), false);
                    changed := true;
                END IF;
            END IF;
        END IF;
    ELSE
        IF jsonb_typeof(doc -> 'hits') = 'array' THEN
            new_hits := '[]'::jsonb;
            FOR elem IN SELECT value FROM jsonb_array_elements(doc -> 'hits') LOOP
                IF jsonb_typeof(elem) = 'object'
                    AND jsonb_typeof(elem -> 'excerpt') = 'string'
                    AND elem ->> 'excerpt' <> 'This item was forgotten.'
                    AND (
                        (elem ->> 'ref') = ANY(gone_ext_refs)
                        OR (elem ->> 'page') = ANY(gone_pages)
                        OR (jsonb_typeof(elem -> 'spans') = 'array'
                            AND EXISTS (
                                SELECT 1 FROM jsonb_array_elements_text(elem -> 'spans') AS sp
                                WHERE sp = ANY(gone_spans)
                            ))
                    )
                THEN
                    elem := jsonb_set(elem, '{excerpt}', to_jsonb('This item was forgotten.'::text), false);
                    hit_changed := true;
                END IF;
                new_hits := new_hits || jsonb_build_array(elem);
            END LOOP;
            IF hit_changed THEN
                doc := jsonb_set(doc, '{hits}', new_hits, false);
                changed := true;
            END IF;
        END IF;
        IF jsonb_typeof(doc -> 'external') = 'string' THEN
            new_ext := talk.redact_external_block(
                doc ->> 'external', gone_ext_refs, gone_pages, gone_spans
            );
            IF new_ext IS DISTINCT FROM (doc ->> 'external') THEN
                doc := jsonb_set(doc, '{external}', to_jsonb(new_ext), false);
                changed := true;
            END IF;
        END IF;
    END IF;

    IF NOT changed THEN
        RETURN raw;
    END IF;
    RETURN doc::text;
END $$;
REVOKE ALL ON FUNCTION talk.redact_tool_json(text, text[], text[], text[], text[], text[], text[], text[], text[], text[]) FROM PUBLIC;

-- Owned by memory so talk.forget_quoted_results never mutates memory.summaries directly.
CREATE FUNCTION memory.withdraw_summaries_returning(source_turn uuid) RETURNS bigint[]
    LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    WITH gone AS (
        DELETE FROM memory.summaries AS s
        WHERE s.turn_ids @> ARRAY[source_turn]
        RETURNING s.summary_id
    )
    SELECT coalesce(array_agg(summary_id), '{}'::bigint[]) FROM gone;
$$;
REVOKE ALL ON FUNCTION memory.withdraw_summaries_returning(uuid) FROM PUBLIC;

-- Runs across all agents as SECURITY DEFINER so a forget in one agent also scrubs
-- another agent's earlier search/open results quoting the same shared target.
CREATE FUNCTION talk.forget_quoted_results(
    p_line_ids bigint[],
    p_span_ids bigint[],
    p_page_slugs text[],
    p_cleared_pages text[],
    p_touched_pages text[] DEFAULT '{}',
    p_gone_entries text[] DEFAULT '{}'
) RETURNS void
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    gone_lines text[];
    gone_spans text[];
    gone_pages text[];
    cleared_pages text[];
    touched_pages text[];
    gone_entries text[];
    gone_sums text[] := '{}';
    gone_msgs text[] := '{}';
    gone_secrets text[] := '{}';
    needles text[];
    cand_ids bigint[];
    cand_id bigint;
    new_sums text[];
    new_msgs text[];
    new_secrets text[];
    msg_secrets text[];
    withdrawn_sums text[];
    msg_row record;
    sl_row record;
    new_content text;
    sl_doc jsonb;
    sl_text text;
    sl_redacted text;
BEGIN
    gone_lines := coalesce((SELECT array_agg(DISTINCT 'line:' || id) FROM unnest(coalesce(p_line_ids, '{}')) AS id), '{}');
    gone_spans := coalesce((SELECT array_agg(DISTINCT 'span:' || id) FROM unnest(coalesce(p_span_ids, '{}')) AS id), '{}');
    gone_pages := coalesce((SELECT array_agg(DISTINCT 'page:' || slug) FROM unnest(coalesce(p_page_slugs, '{}')) AS slug), '{}');
    cleared_pages := coalesce((SELECT array_agg(DISTINCT 'page:' || slug) FROM unnest(coalesce(p_cleared_pages, '{}')) AS slug), '{}');
    touched_pages := coalesce((SELECT array_agg(DISTINCT 'page:' || slug) FROM unnest(coalesce(p_touched_pages, '{}')) AS slug), '{}');
    gone_entries := coalesce(p_gone_entries, '{}');
    needles := gone_lines || gone_spans || gone_pages || cleared_pages || touched_pages;
    IF cardinality(needles) = 0 THEN
        RETURN;
    END IF;

    LOOP
        new_sums := '{}';
        new_msgs := '{}';
        new_secrets := '{}';

        SELECT coalesce(array_agg(m.message_id ORDER BY m.message_id), '{}') INTO cand_ids
        FROM talk.messages AS m
        WHERE m.role = 'tool'
            AND m.tool_name IN ('search', 'open')
            AND m.forgotten_at IS NULL
            AND EXISTS (
                SELECT 1 FROM unnest(needles) AS needle
                WHERE strpos(m.content, needle) > 0
            );

        -- Lock each candidate tool message in ascending message_id order before reading its content
        -- so concurrent forgets on different targets sharing one search result cannot clobber each other.
        FOREACH cand_id IN ARRAY cand_ids LOOP
            SELECT m.message_id, m.uid, m.content, m.tool_call_id, m.tool_name,
                   t.turn_id, t.conversation_id, t.seq
            INTO msg_row
            FROM talk.messages AS m
            LEFT JOIN talk.turns AS t ON t.turn_id = m.turn_id
            WHERE m.message_id = cand_id
                AND m.role = 'tool'
                AND m.tool_name IN ('search', 'open')
                AND m.forgotten_at IS NULL
            FOR UPDATE OF m;
            IF NOT FOUND THEN
                CONTINUE;
            END IF;

            msg_secrets := talk.forgotten_json_secrets(
                msg_row.content, gone_lines, gone_spans, gone_pages,
                cleared_pages, gone_sums, gone_msgs, touched_pages, gone_entries
            );
            new_content := talk.redact_tool_json(
                msg_row.content, gone_lines, gone_spans, gone_pages,
                cleared_pages, touched_pages, gone_entries, gone_sums, gone_msgs, gone_secrets
            );
            IF new_content IS NOT DISTINCT FROM msg_row.content THEN
                CONTINUE;
            END IF;

            IF cardinality(msg_secrets) > 0 THEN
                new_secrets := new_secrets || ARRAY(
                    SELECT s FROM unnest(msg_secrets) AS s
                    WHERE NOT (s = ANY(gone_secrets)) AND NOT (s = ANY(new_secrets))
                );
            END IF;

            UPDATE talk.messages
            SET content = new_content,
                content_sha256 = encode(sha256(convert_to(new_content, 'UTF8')), 'hex')
            WHERE message_id = msg_row.message_id;

            IF NOT (('msg:' || msg_row.uid) = ANY(gone_msgs))
                AND NOT (('msg:' || msg_row.uid) = ANY(new_msgs))
            THEN
                new_msgs := array_append(new_msgs, 'msg:' || msg_row.uid);
            END IF;

            IF msg_row.turn_id IS NULL THEN
                CONTINUE;
            END IF;

            UPDATE talk.conversations AS c
            SET summary = CASE WHEN c.after_turn IS NOT NULL AND msg_row.seq <= c.after_turn THEN NULL ELSE c.summary END,
                stale = true
            WHERE c.conversation_id = msg_row.conversation_id;

            SELECT coalesce(array_agg('sum:' || id), '{}') INTO withdrawn_sums
            FROM unnest(memory.withdraw_summaries_returning(msg_row.turn_id)) AS id;

            IF cardinality(withdrawn_sums) > 0 THEN
                new_sums := new_sums || ARRAY(
                    SELECT s FROM unnest(withdrawn_sums) AS s
                    WHERE NOT (s = ANY(gone_sums)) AND NOT (s = ANY(new_sums))
                );
            END IF;

            IF EXISTS (
                SELECT 1 FROM talk.turns AS rt
                WHERE rt.conversation_id = msg_row.conversation_id AND rt.state = 'running'
            ) THEN
                DELETE FROM talk.session_lines AS sl
                WHERE sl.conversation_id = msg_row.conversation_id
                    AND sl.line LIKE '%compaction%'
                    AND talk.try_jsonb(sl.line) ->> 'type' = 'compaction';

                IF msg_row.tool_call_id IS NOT NULL AND msg_row.tool_name IS NOT NULL THEN
                    FOR sl_row IN
                        SELECT sl.seq, sl.line
                        FROM talk.session_lines AS sl
                        WHERE sl.conversation_id = msg_row.conversation_id
                            AND sl.line LIKE '%toolResult%'
                            AND talk.try_jsonb(sl.line) ->> 'type' = 'message'
                            AND talk.try_jsonb(sl.line) #>> '{message,role}' = 'toolResult'
                            AND talk.try_jsonb(sl.line) #>> '{message,toolCallId}' = msg_row.tool_call_id
                            AND talk.try_jsonb(sl.line) #>> '{message,toolName}' = msg_row.tool_name
                    LOOP
                        sl_doc := sl_row.line::jsonb;
                        sl_text := coalesce((
                            SELECT string_agg(p ->> 'text', E'\n')
                            FROM jsonb_array_elements(
                                CASE WHEN jsonb_typeof(sl_doc #> '{message,content}') = 'array'
                                     THEN sl_doc #> '{message,content}' ELSE '[]'::jsonb END
                            ) AS p
                            WHERE p ->> 'type' = 'text' AND p ? 'text'
                        ), '');
                        sl_redacted := talk.redact_tool_json(
                            sl_text, gone_lines, gone_spans, gone_pages,
                            cleared_pages, touched_pages, gone_entries, gone_sums, gone_msgs, gone_secrets
                        );
                        IF sl_redacted IS DISTINCT FROM sl_text THEN
                            UPDATE talk.session_lines
                            SET line = (jsonb_set(
                                sl_doc,
                                '{message,content}',
                                jsonb_build_array(jsonb_build_object('type', 'text', 'text', sl_redacted)),
                                true
                            ) #- '{message,details}')::text
                            WHERE conversation_id = msg_row.conversation_id AND seq = sl_row.seq;
                        ELSIF talk.try_jsonb(sl_text) IS NULL AND sl_text <> new_content THEN
                            UPDATE talk.session_lines
                            SET line = (jsonb_set(
                                sl_doc,
                                '{message,content}',
                                jsonb_build_array(jsonb_build_object('type', 'text', 'text', new_content)),
                                true
                            ) #- '{message,details}')::text
                            WHERE conversation_id = msg_row.conversation_id AND seq = sl_row.seq;
                        END IF;
                    END LOOP;
                END IF;
            ELSE
                DELETE FROM talk.session_lines AS sl
                WHERE sl.conversation_id = msg_row.conversation_id;
            END IF;
        END LOOP;

        EXIT WHEN cardinality(new_sums) = 0 AND cardinality(new_msgs) = 0;
        gone_sums := gone_sums || new_sums;
        gone_msgs := gone_msgs || new_msgs;
        gone_secrets := gone_secrets || new_secrets;
        needles := new_sums || new_msgs;
    END LOOP;
END $$;
REVOKE ALL ON FUNCTION talk.forget_quoted_results(bigint[], bigint[], text[], text[], text[], text[]) FROM PUBLIC;

-- Forget a single memory line and scrub earlier search/open results quoting it.
CREATE OR REPLACE FUNCTION memory.forget_line(target_line bigint, order_message bigint, actor_person text, expected_text text)
    RETURNS TABLE (outcome text, page_slug text, page_path text, in_file boolean, page_id bigint, line_text text)
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
#variable_conflict use_column
DECLARE
    row_line record;
    found_page_id bigint;
    found_page_path text;
    cleared_pages text[] := '{}';
    touched_pages text[] := '{}';
    gone_entries text[] := '{}';
    text_hash text;
    src_id bigint;
    had_source boolean := false;
BEGIN
    IF NOT memory.forget_check_order(order_message, actor_person) THEN
        RETURN QUERY SELECT 'unauthorized'::text, NULL::text, NULL::text, false, NULL::bigint, NULL::text;
        RETURN;
    END IF;

    SELECT l.* INTO row_line
    FROM memory.lines AS l
    WHERE l.line_id = target_line AND l.agent_id IN ('*', public.lina_current_agent())
    FOR UPDATE;
    IF NOT FOUND THEN
        IF EXISTS (SELECT 1 FROM memory.forgotten WHERE kind = 'line' AND target_key = 'line:' || target_line) THEN
            RETURN QUERY SELECT 'already_forgotten'::text, NULL::text, NULL::text, false, NULL::bigint, NULL::text;
        ELSE
            RETURN QUERY SELECT 'missing'::text, NULL::text, NULL::text, false, NULL::bigint, NULL::text;
        END IF;
        RETURN;
    END IF;

    -- Recheck person authority: reading a line on a shared agent does not grant delete permission over another person's line.
    IF EXISTS (
        SELECT 1 FROM memory.line_sources AS s
        JOIN talk.messages AS m USING (message_id)
        WHERE s.line_id = row_line.line_id
            AND m.speaker = 'owner'
            AND coalesce(nullif(btrim(m.speaker_ref), ''), m.speaker) <> actor_person
    ) THEN
        RETURN QUERY SELECT 'unauthorized'::text, NULL::text, NULL::text, false, NULL::bigint, NULL::text;
        RETURN;
    END IF;
    IF (expected_text IS NOT NULL AND (row_line.text IS DISTINCT FROM expected_text
            OR row_line.state NOT IN ('current', 'contested')))
        OR (actor_person NOT IN ('owner', 'person:owner') AND (row_line.in_file OR NOT EXISTS (
            SELECT 1 FROM memory.line_sources AS s JOIN talk.messages AS m USING (message_id)
            WHERE s.line_id = row_line.line_id AND m.speaker = 'owner'
                AND m.speaker_ref = actor_person
        ))) THEN
        RETURN QUERY SELECT 'unauthorized'::text, NULL::text, NULL::text, false, NULL::bigint, NULL::text;
        RETURN;
    END IF;

    text_hash := encode(sha256(convert_to(memory.fold(row_line.text), 'UTF8')), 'hex');

    FOR src_id IN SELECT DISTINCT s.message_id FROM memory.line_sources AS s WHERE s.line_id = row_line.line_id LOOP
        had_source := true;
        INSERT INTO memory.forgotten (kind, target_key, source_message_id, page_slug, content_sha256, agent_id, person_ref, order_message_id)
        VALUES ('line', 'line:' || row_line.line_id, src_id, row_line.page_slug, text_hash, row_line.agent_id, actor_person, order_message)
        ON CONFLICT DO NOTHING;
    END LOOP;
    IF NOT had_source THEN
        INSERT INTO memory.forgotten (kind, target_key, source_message_id, page_slug, content_sha256, agent_id, person_ref, order_message_id)
        VALUES ('line', 'line:' || row_line.line_id, NULL, row_line.page_slug, text_hash, row_line.agent_id, actor_person, order_message)
        ON CONFLICT DO NOTHING;
    END IF;

    IF row_line.page_slug IS NOT NULL THEN
        SELECT p.page_id, p.path INTO found_page_id, found_page_path FROM memory.pages AS p WHERE p.slug = row_line.page_slug;
    END IF;

    IF row_line.page_slug IS NOT NULL THEN
        touched_pages := ARRAY[row_line.page_slug];
        IF row_line.grade <> 'external' THEN
            gone_entries := ARRAY[
                '[line:' || row_line.line_id || '] ' || row_line.at || ' ' || row_line.grade
                    || CASE WHEN row_line.state = 'contested'
                            THEN ' contested with line:' || row_line.contested_with
                            ELSE '' END
                    || ' ' || row_line.text
            ];
        END IF;
        IF EXISTS (
            SELECT 1 FROM memory.pages AS p
            WHERE p.slug = row_line.page_slug AND p.path IS NULL
                AND (p.compiled_truth <> ''
                     OR row_line.state IN ('replaced', 'ended')
                     OR EXISTS (
                         SELECT 1 FROM memory.line_events AS e
                         WHERE e.page_slug = p.slug AND e.kind IN ('replaced', 'ended', 'forgotten')
                     ))
        ) THEN
            cleared_pages := ARRAY[row_line.page_slug];
        END IF;
        PERFORM memory.clear_compiled_history(row_line.page_slug,
            (SELECT min(event_id) FROM memory.line_events WHERE line_id = row_line.line_id));
    END IF;
    DELETE FROM memory.lines WHERE line_id = row_line.line_id;

    IF row_line.page_slug IS NOT NULL THEN
        IF found_page_id IS NOT NULL THEN
            UPDATE memory.refinement_heads SET generation = generation + 1 WHERE memory.refinement_heads.page_id = found_page_id;
        END IF;
    END IF;

    PERFORM talk.forget_quoted_results(ARRAY[row_line.line_id], '{}'::bigint[], '{}'::text[], cleared_pages, touched_pages, gone_entries);

    RETURN QUERY SELECT 'forgotten'::text, row_line.page_slug, found_page_path, row_line.in_file, found_page_id,
        CASE WHEN row_line.in_file THEN row_line.text ELSE NULL END;
END $$;

-- Forget a kept source and scrub earlier search/open results quoting its spans or citing lines.
CREATE OR REPLACE FUNCTION memory.forget_source(target_source bigint, order_message bigint, actor_person text)
    RETURNS TABLE (outcome text, affected_pages bigint[])
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
#variable_conflict use_column
DECLARE
    row_src record;
    owner_person text;
    pages bigint[];
    affected_spans bigint[];
    affected_lines bigint[];
    cleared_pages text[] := '{}';
    touched_pages text[] := '{}';
    gone_entries text[] := '{}';
    affected_slug text;
    first_event bigint;
    had_inactive boolean;
BEGIN
    IF NOT memory.forget_check_order(order_message, actor_person) THEN
        RETURN QUERY SELECT 'unauthorized'::text, '{}'::bigint[];
        RETURN;
    END IF;

    SELECT s.* INTO row_src
    FROM memory.sources AS s
    WHERE s.source_id = target_source AND s.agent_id = public.lina_current_agent()
    FOR UPDATE;
    IF NOT FOUND THEN
        IF EXISTS (SELECT 1 FROM memory.forgotten WHERE kind = 'source' AND target_key = 'source:' || target_source) THEN
            RETURN QUERY SELECT 'already_forgotten'::text, '{}'::bigint[];
        ELSE
            RETURN QUERY SELECT 'missing'::text, '{}'::bigint[];
        END IF;
        RETURN;
    END IF;

    SELECT coalesce(nullif(btrim(m.speaker_ref), ''), m.speaker) INTO owner_person
    FROM talk.messages AS m WHERE m.message_id = row_src.message_id AND m.speaker = 'owner';
    IF (owner_person IS NOT NULL AND owner_person <> actor_person)
       OR (owner_person IS NULL AND actor_person NOT IN ('owner', 'person:owner')) THEN
        RETURN QUERY SELECT 'unauthorized'::text, '{}'::bigint[];
        RETURN;
    END IF;

    SELECT coalesce(array_agg(DISTINCT sp.span_id), '{}') INTO affected_spans
    FROM memory.spans AS sp
    WHERE sp.source_id = row_src.source_id;

    SELECT coalesce(array_agg(DISTINCT ls.line_id), '{}') INTO affected_lines
    FROM memory.line_sources AS ls
    WHERE ls.span_id = ANY(affected_spans);

    SELECT coalesce(array_agg(DISTINCT p.page_id), '{}') INTO pages
    FROM memory.spans AS sp
    JOIN memory.line_sources AS ls ON ls.span_id = sp.span_id
    JOIN memory.lines AS l ON l.line_id = ls.line_id
    JOIN memory.pages AS p ON p.slug = l.page_slug
    WHERE sp.source_id = row_src.source_id;

    SELECT coalesce(array_agg(DISTINCT
        '[line:' || l.line_id || '] ' || l.at || ' ' || l.grade
            || CASE WHEN l.state = 'contested' THEN ' contested with line:' || l.contested_with ELSE '' END
            || ' ' || l.text
    ), '{}') INTO gone_entries
    FROM memory.lines AS l
    WHERE l.line_id = ANY(affected_lines)
        AND l.page_slug IS NOT NULL
        AND l.grade <> 'external';

    FOR affected_slug, first_event, had_inactive IN
        SELECT l.page_slug, min(e.event_id), bool_or(l.state IN ('replaced', 'ended'))
        FROM memory.spans AS sp
        JOIN memory.line_sources AS ls ON ls.span_id = sp.span_id
        JOIN memory.lines AS l ON l.line_id = ls.line_id
        LEFT JOIN memory.line_events e ON e.line_id = l.line_id
        WHERE sp.source_id = row_src.source_id
            AND l.page_slug IS NOT NULL
        GROUP BY l.page_slug
    LOOP
        touched_pages := array_append(touched_pages, affected_slug);
        IF EXISTS (
            SELECT 1 FROM memory.pages AS p
            WHERE p.slug = affected_slug AND p.path IS NULL
                AND (p.compiled_truth <> ''
                     OR had_inactive
                     OR EXISTS (
                         SELECT 1 FROM memory.line_events AS e
                         WHERE e.page_slug = p.slug AND e.kind IN ('replaced', 'ended', 'forgotten')
                     ))
        ) THEN
            cleared_pages := array_append(cleared_pages, affected_slug);
        END IF;
        PERFORM memory.clear_compiled_history(affected_slug, first_event);
    END LOOP;

    INSERT INTO memory.forgotten (kind, target_key, source_message_id, content_sha256, agent_id, person_ref, order_message_id)
    VALUES ('source', 'source:' || row_src.source_id, row_src.message_id, row_src.sha256, row_src.agent_id, actor_person, order_message)
    ON CONFLICT DO NOTHING;

    UPDATE memory.extraction_jobs AS ej
    SET outcome = 'withdrawn', claim = NULL
    WHERE ej.kind = 'source' AND ej.item = row_src.source_id AND ej.outcome IS NULL;

    DELETE FROM memory.sources WHERE source_id = row_src.source_id;

    UPDATE memory.refinement_heads SET generation = generation + 1 WHERE page_id = ANY(pages);

    PERFORM talk.forget_quoted_results(affected_lines, affected_spans, '{}'::text[], cleared_pages, touched_pages, gone_entries);

    RETURN QUERY SELECT 'forgotten'::text, pages;
END $$;

-- Forget a kept span and scrub earlier search/open results quoting overlapping spans or citing lines.
CREATE OR REPLACE FUNCTION memory.forget_span(target_span bigint, order_message bigint, actor_person text)
    RETURNS TABLE (outcome text, affected_pages bigint[])
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
#variable_conflict use_column
DECLARE
    row_span record;
    owner_person text;
    pages bigint[];
    affected_lines bigint[];
    cleared_pages text[] := '{}';
    touched_pages text[] := '{}';
    gone_entries text[] := '{}';
    affected_slug text;
    first_event bigint;
    had_inactive boolean;
    overlapping_ids bigint[];
BEGIN
    IF NOT memory.forget_check_order(order_message, actor_person) THEN
        RETURN QUERY SELECT 'unauthorized'::text, '{}'::bigint[];
        RETURN;
    END IF;

    SELECT sp.*, s.message_id INTO row_span
    FROM memory.spans AS sp
    JOIN memory.sources AS s USING (source_id)
    WHERE sp.span_id = target_span AND sp.agent_id = public.lina_current_agent()
    FOR NO KEY UPDATE OF s FOR UPDATE OF sp;
    IF NOT FOUND THEN
        IF EXISTS (SELECT 1 FROM memory.forgotten WHERE kind = 'span' AND target_key = 'span:' || target_span) THEN
            RETURN QUERY SELECT 'already_forgotten'::text, '{}'::bigint[];
        ELSE
            RETURN QUERY SELECT 'missing'::text, '{}'::bigint[];
        END IF;
        RETURN;
    END IF;

    SELECT coalesce(nullif(btrim(m.speaker_ref), ''), m.speaker) INTO owner_person
    FROM talk.messages AS m WHERE m.message_id = row_span.message_id AND m.speaker = 'owner';
    IF (owner_person IS NOT NULL AND owner_person <> actor_person)
       OR (owner_person IS NULL AND actor_person NOT IN ('owner', 'person:owner')) THEN
        RETURN QUERY SELECT 'unauthorized'::text, '{}'::bigint[];
        RETURN;
    END IF;

    SELECT array_agg(sp.span_id) INTO overlapping_ids FROM memory.spans sp
    WHERE sp.source_id = row_span.source_id AND sp.start_char < row_span.end_char AND row_span.start_char < sp.end_char;
    SELECT coalesce(array_agg(DISTINCT ls.line_id), '{}') INTO affected_lines
    FROM memory.line_sources AS ls
    WHERE ls.span_id = ANY(overlapping_ids);
    SELECT coalesce(array_agg(DISTINCT p.page_id), '{}') INTO pages
    FROM memory.line_sources AS ls
    JOIN memory.lines AS l ON l.line_id = ls.line_id
    JOIN memory.pages AS p ON p.slug = l.page_slug
    WHERE ls.span_id = ANY(overlapping_ids);

    SELECT coalesce(array_agg(DISTINCT
        '[line:' || l.line_id || '] ' || l.at || ' ' || l.grade
            || CASE WHEN l.state = 'contested' THEN ' contested with line:' || l.contested_with ELSE '' END
            || ' ' || l.text
    ), '{}') INTO gone_entries
    FROM memory.lines AS l
    WHERE l.line_id = ANY(affected_lines)
        AND l.page_slug IS NOT NULL
        AND l.grade <> 'external';

    FOR affected_slug, first_event, had_inactive IN
        SELECT l.page_slug, min(e.event_id), bool_or(l.state IN ('replaced', 'ended'))
        FROM memory.line_sources AS ls
        JOIN memory.lines AS l ON l.line_id = ls.line_id
        LEFT JOIN memory.line_events e ON e.line_id = l.line_id
        WHERE ls.span_id = ANY(overlapping_ids)
            AND l.page_slug IS NOT NULL
        GROUP BY l.page_slug
    LOOP
        touched_pages := array_append(touched_pages, affected_slug);
        IF EXISTS (
            SELECT 1 FROM memory.pages AS p
            WHERE p.slug = affected_slug AND p.path IS NULL
                AND (p.compiled_truth <> ''
                     OR had_inactive
                     OR EXISTS (
                         SELECT 1 FROM memory.line_events AS e
                         WHERE e.page_slug = p.slug AND e.kind IN ('replaced', 'ended', 'forgotten')
                     ))
        ) THEN
            cleared_pages := array_append(cleared_pages, affected_slug);
        END IF;
        PERFORM memory.clear_compiled_history(affected_slug, first_event);
    END LOOP;

    INSERT INTO memory.forgotten (kind, target_key, source_message_id, span_source_id, span_start, span_end, content_sha256, agent_id, person_ref, order_message_id)
    VALUES ('span', 'span:' || row_span.span_id, row_span.message_id, row_span.source_id, row_span.start_char, row_span.end_char, row_span.sha256, row_span.agent_id, actor_person, order_message)
    ON CONFLICT DO NOTHING;

    DELETE FROM memory.spans WHERE span_id = ANY(overlapping_ids);

    UPDATE memory.refinement_heads SET generation = generation + 1 WHERE page_id = ANY(pages);

    PERFORM talk.forget_quoted_results(affected_lines, overlapping_ids, '{}'::text[], cleared_pages, touched_pages, gone_entries);

    RETURN QUERY SELECT 'forgotten'::text, pages;
END $$;

-- Forget a Brain page and scrub earlier search/open results quoting it or its lines.
CREATE OR REPLACE FUNCTION memory.forget_page(target_slug text, include_history boolean, order_message bigint, actor_person text)
    RETURNS TABLE (outcome text, page_id bigint, page_path text)
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
#variable_conflict use_column
DECLARE
    row_page record;
    prev_tomb record;
    affected_lines bigint[];
    ledger_kind text;
    key_name text;
    upgrade_slug text;
BEGIN
    IF NOT memory.forget_check_order(order_message, actor_person) THEN
        RETURN QUERY SELECT 'unauthorized'::text, NULL::bigint, NULL::text;
        RETURN;
    END IF;

    -- Serialize with page_for even when the pending writer would find no page after the delete.
    PERFORM pg_advisory_xact_lock(hashtextextended('memory.page_for:' || p.type || ':*', 0))
    FROM memory.pages p WHERE p.slug = target_slug AND p.agent_id = '*';
    SELECT p.* INTO row_page
    FROM memory.pages AS p
    WHERE p.slug = target_slug AND p.agent_id IN ('*', public.lina_current_agent())
    FOR UPDATE;
    IF NOT FOUND THEN
        IF EXISTS (
            SELECT 1 FROM memory.forgotten
            WHERE kind = 'page_history' AND (target_key = target_slug OR page_slug = target_slug)
        ) THEN
            RETURN QUERY SELECT 'already_forgotten'::text, NULL::bigint, NULL::text;
            RETURN;
        END IF;

        SELECT f.* INTO prev_tomb
        FROM memory.forgotten AS f
        WHERE f.kind = 'page' AND (f.target_key = target_slug OR f.page_slug = target_slug)
        ORDER BY f.forget_id DESC
        LIMIT 1;
        IF NOT FOUND THEN
            RETURN QUERY SELECT 'missing'::text, NULL::bigint, NULL::text;
            RETURN;
        END IF;

        IF NOT include_history THEN
            RETURN QUERY SELECT 'already_forgotten'::text, NULL::bigint, NULL::text;
            RETURN;
        END IF;

        IF (prev_tomb.agent_id = '*' OR prev_tomb.page_path IS NOT NULL)
            AND actor_person NOT IN ('owner', 'person:owner')
        THEN
            RETURN QUERY SELECT 'unauthorized'::text, NULL::bigint, NULL::text;
            RETURN;
        END IF;

        upgrade_slug := coalesce(prev_tomb.page_slug, target_slug);
        key_name := coalesce(prev_tomb.page_path, upgrade_slug);

        INSERT INTO memory.forgotten (kind, target_key, source_message_id, page_id, page_slug, page_path, content_sha256, agent_id, person_ref, order_message_id)
        VALUES ('page_history', key_name, NULL, prev_tomb.page_id, upgrade_slug, prev_tomb.page_path, NULL, prev_tomb.agent_id, actor_person, order_message)
        ON CONFLICT DO NOTHING;

        IF prev_tomb.page_path IS NOT NULL AND prev_tomb.page_path <> upgrade_slug THEN
            INSERT INTO memory.forgotten (kind, target_key, source_message_id, page_id, page_slug, page_path, content_sha256, agent_id, person_ref, order_message_id)
            VALUES ('page_history', upgrade_slug, NULL, prev_tomb.page_id, upgrade_slug, prev_tomb.page_path, NULL, prev_tomb.agent_id, actor_person, order_message)
            ON CONFLICT DO NOTHING;
        END IF;

        PERFORM talk.forget_quoted_results('{}'::bigint[], '{}'::bigint[], ARRAY[upgrade_slug], '{}'::text[]);

        RETURN QUERY SELECT 'forgotten'::text, prev_tomb.page_id, prev_tomb.page_path;
        RETURN;
    END IF;

    IF (row_page.agent_id = '*' OR row_page.path IS NOT NULL) AND actor_person NOT IN ('owner', 'person:owner') THEN
        RETURN QUERY SELECT 'unauthorized'::text, NULL::bigint, NULL::text;
        RETURN;
    END IF;

    SELECT coalesce(array_agg(DISTINCT l.line_id), '{}') INTO affected_lines
    FROM memory.lines AS l
    WHERE l.page_slug = row_page.slug;

    ledger_kind := CASE WHEN include_history THEN 'page_history' ELSE 'page' END;
    key_name := coalesce(row_page.path, row_page.slug);

    -- A retry or a backlog can start extracting an old statement long after this delete.
    INSERT INTO memory.forgotten (kind, target_key, page_id, page_slug, page_path, content_sha256, agent_id,
        person_ref, order_message_id, page_names, page_source_through, page_message_through, page_channel_through)
    VALUES (ledger_kind, key_name, row_page.page_id, row_page.slug, row_page.path,
        CASE WHEN include_history THEN NULL ELSE row_page.content_sha256 END,
        row_page.agent_id, actor_person, order_message,
        ARRAY(SELECT sha256(convert_to(row_page.type || ':' || memory.name_key(n), 'UTF8'))
              FROM (SELECT row_page.title AS n UNION SELECT alias FROM memory.aliases WHERE slug = row_page.slug) names),
        (SELECT max(source_id) FROM memory.sources), (SELECT max(message_id) FROM talk.messages),
        (SELECT max(message_id) FROM memory.channel_messages))
    ON CONFLICT DO NOTHING;

    IF row_page.path IS NOT NULL AND row_page.path <> row_page.slug THEN
        INSERT INTO memory.forgotten (kind, target_key, source_message_id, page_id, page_slug, page_path, content_sha256, agent_id, person_ref, order_message_id)
        VALUES (ledger_kind, row_page.slug, NULL, row_page.page_id, row_page.slug, row_page.path,
            CASE WHEN include_history THEN NULL ELSE row_page.content_sha256 END,
            row_page.agent_id, actor_person, order_message)
        ON CONFLICT DO NOTHING;
    END IF;

    WITH removed AS (
        DELETE FROM memory.refinement_versions v WHERE v.page_id = row_page.page_id RETURNING v.digest
    )
    INSERT INTO memory.forgotten (kind, target_key, page_id, content_sha256, agent_id, person_ref, order_message_id)
    SELECT 'refinement', row_page.page_id::text, row_page.page_id, digest, row_page.agent_id, actor_person, order_message
    FROM removed;
    IF FOUND THEN
        -- The same Git head can now contain an owner edit previously reserved for this page.
        DELETE FROM memory.refine_marks WHERE refiner = 'index' AND subject = '*';
    END IF;
    DELETE FROM memory.refine_marks WHERE refiner = 'consolidate' AND subject = row_page.slug;
    DELETE FROM memory.pages WHERE memory.pages.page_id = row_page.page_id;

    PERFORM talk.forget_quoted_results(affected_lines, '{}'::bigint[], ARRAY[row_page.slug], '{}'::text[]);

    RETURN QUERY SELECT 'forgotten'::text, row_page.page_id, row_page.path;
END $$;
