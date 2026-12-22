-- Redact forgotten lines, spans, sources, and pages from earlier search/open tool results
-- across all agents' conversations (lina#1773). Keeps call/result pairing and other hits intact,
-- withdraws summaries covering rewritten turns, marks conversations stale, and clears or scrubs
-- runtime session copies atomically inside each forget function.
-- Rollback: restore memory.forget_line, memory.forget_source, memory.forget_span, and
--     memory.forget_page from 0321_forget_source.sql, then DROP FUNCTION
--     talk.forget_quoted_results(bigint[], bigint[], text[], text[], text[], text[]),
--     memory.withdraw_summaries_returning(uuid),
--     talk.collect_redaction_spans(text, text[], text[], text[], text[], text[], text[], text[], text[], jsonb, integer, integer[], jsonb),
--     talk.redact_tool_json(text, text[], text[], text[], text[], text[], text[], text[], text[], integer, integer[]),
--     talk.redact_saved_result(text, text[], text[], text[], text[], text[], text[], text[], text[], integer, integer[]),
--     talk.redact_external_tool_msg(text, text[], text[], text[], text[], text[], text[], text[], text[]),
--     talk.redact_tool_payload(text, text[], text[], text[], text[], text[], text[], text[], text[]),
--     talk.redact_tool_slice(text, text[], text[], text[], text[], text[], text[], text[], text[]),
--     talk.external_block_spans(text, text[], text[], text[]),
--     talk.updated_msg_slice_bounds(text, jsonb, jsonb),
--     talk.clip_external_slice(text, jsonb, text, integer, integer, integer),
--     talk.locate_external_slice(text, jsonb, text, integer, integer, integer),
--     talk.clip_spans_to_slice(text, jsonb, text, integer, integer, integer),
--     talk.locate_slice(text, jsonb, text, integer, integer, integer),
--     talk.shift_slice_bounds(integer, integer, jsonb),
--     talk.raw_offset_for_escaped(text, integer),
--     talk.escape_external_with_spans(text, jsonb),
--     talk.json_encode_span_map(text, jsonb, integer),
--     talk.shift_page_bounds(text, jsonb, integer, integer[]),
--     talk.apply_text_spans(text, jsonb),
--     talk.json_string_val_span(text, integer, text),
--     talk.try_jsonb(text),
--     talk.split_json_newlines(text),
--     talk.start_entry_continuations(text[], text, text, boolean),
--     talk.advance_entry_continuations(text[], text, boolean),
--     talk.redact_page_text(text, text[], boolean, text[], integer, integer[]),
--     talk.redact_external_block(text, text[], text[], text[]),
--     memory.forget_mark(),
--     TABLE memory.shared_forget_marks,
--     TABLE talk.msg_slice_bounds,
--     TABLE talk.page_open_bounds.

-- MVCC append-only watermark bumped whenever any forget touches shared data (including private
-- source/span forgets that clear a shared page's compilation), so in-flight reads revalidate
-- atomically on commit without exposing another agent's private forget ledger rows.
CREATE TABLE memory.shared_forget_marks (
    mark_id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY
);
ALTER TABLE memory.shared_forget_marks ENABLE ROW LEVEL SECURITY;
ALTER TABLE memory.shared_forget_marks FORCE ROW LEVEL SECURITY;
REVOKE ALL ON memory.shared_forget_marks FROM lina_app, PUBLIC;

CREATE FUNCTION memory.forget_mark()
    RETURNS TABLE (forget_count bigint, max_forget_id bigint, shared_count bigint, shared_mark bigint)
    LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT (SELECT count(*)::bigint FROM memory.forgotten
            WHERE agent_id IN ('*', public.lina_current_agent())),
           (SELECT coalesce(max(forget_id), 0)::bigint FROM memory.forgotten
            WHERE agent_id IN ('*', public.lina_current_agent())),
           (SELECT count(*)::bigint FROM memory.shared_forget_marks),
           (SELECT coalesce(max(mark_id), 0)::bigint FROM memory.shared_forget_marks);
$$;
REVOKE ALL ON FUNCTION memory.forget_mark() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.forget_mark() TO lina_app;

-- Record the compilation prefix length and real entry start offsets of each open(page:...) result
-- so header-shaped text inside compiled_truth or a line body (including slices starting mid-header
-- or after state transitions/masking) cannot spoof an entry boundary.
CREATE TABLE talk.page_open_bounds (
    conversation_id text NOT NULL,
    turn_id uuid NOT NULL,
    call_id text NOT NULL,
    agent_id text NOT NULL DEFAULT public.lina_current_agent(),
    page_slug text NOT NULL,
    compiled_chars integer NOT NULL CHECK (compiled_chars >= 0),
    entry_starts integer[],
    PRIMARY KEY (conversation_id, turn_id, call_id)
);
ALTER TABLE talk.page_open_bounds ENABLE ROW LEVEL SECURITY;
ALTER TABLE talk.page_open_bounds FORCE ROW LEVEL SECURITY;
GRANT SELECT, INSERT, UPDATE ON talk.page_open_bounds TO lina_app;

-- Preserve exact 1-based [slice_start, slice_end) coordinates inside the referenced message
-- across successive forgets that shorten or expand the source message while leaving doc.next
-- at its pre-forget offset (lina#1773).
CREATE TABLE talk.msg_slice_bounds (
    message_id bigint NOT NULL,
    field text NOT NULL CHECK (field IN ('text', 'external')),
    slice_start integer NOT NULL CHECK (slice_start >= 1),
    slice_end integer NOT NULL CHECK (slice_end >= slice_start),
    PRIMARY KEY (message_id, field)
);
ALTER TABLE talk.msg_slice_bounds ENABLE ROW LEVEL SECURITY;
ALTER TABLE talk.msg_slice_bounds FORCE ROW LEVEL SECURITY;
REVOKE ALL ON TABLE talk.msg_slice_bounds FROM lina_app, PUBLIC;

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

-- Split a JSON-encoded string fragment on real newline escapes (\n or \u000a) without
-- splitting literal backslash-n sequences (\\n). `PAGE` in core/src/adapters/tools/open.rs
-- emits chr(10) (LF) separators (JSON-encoded as \n), distinct from literal backslash+n.
CREATE FUNCTION talk.split_json_newlines(raw_text text)
    RETURNS TABLE(seg text, seg_start integer, sep text)
    LANGUAGE plpgsql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    total integer := coalesce(length(raw_text), 0);
    pos integer := 1;
    seg_pos integer := 1;
    bs integer;
    nxt text;
    hex text;
BEGIN
    IF raw_text IS NULL THEN
        RETURN;
    END IF;
    LOOP
        bs := strpos(substr(raw_text, pos), '\');
        IF bs = 0 THEN
            seg := substr(raw_text, seg_pos);
            seg_start := seg_pos;
            sep := '';
            RETURN NEXT;
            RETURN;
        END IF;
        bs := pos + bs - 1;
        IF bs >= total THEN
            seg := substr(raw_text, seg_pos);
            seg_start := seg_pos;
            sep := '';
            RETURN NEXT;
            RETURN;
        END IF;
        nxt := substr(raw_text, bs + 1, 1);
        IF nxt = 'n' THEN
            seg := substr(raw_text, seg_pos, bs - seg_pos);
            seg_start := seg_pos;
            sep := '\n';
            RETURN NEXT;
            pos := bs + 2;
            seg_pos := pos;
        ELSIF nxt = 'u' AND bs + 5 <= total THEN
            hex := substr(raw_text, bs + 2, 4);
            IF lower(hex) = '000a' THEN
                seg := substr(raw_text, seg_pos, bs - seg_pos);
                seg_start := seg_pos;
                sep := substr(raw_text, bs, 6);
                RETURN NEXT;
                pos := bs + 6;
                seg_pos := pos;
            ELSE
                pos := bs + 6;
            END IF;
        ELSE
            pos := bs + 2;
        END IF;
    END LOOP;
END $$;
REVOKE ALL ON FUNCTION talk.split_json_newlines(text) FROM PUBLIC;

-- Match the unconsumed tail(s) of forgotten page entries so an embedded LF followed by
-- `[line:<id>] ` inside a forgotten line's text is not mistaken for a new entry boundary.
CREATE FUNCTION talk.start_entry_continuations(
    gone_entries text[],
    line_ref text,
    body_plain text,
    is_last boolean
) RETURNS text[]
    LANGUAGE plpgsql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    prefix text := '[' || line_ref || '] ';
    g text;
    g_body text;
    norm_plain text;
    candidates text[] := '{}';
    cand text;
    k integer;
    suf text;
    pos integer;
    hit integer;
    m_start integer;
    m_end integer;
    rems text[] := '{}';
BEGIN
    IF body_plain IS NULL THEN
        RETURN rems;
    END IF;
    -- Strip mutable `contested with line:<id>` annotations so entries opened before or after
    -- a state transition still match their immutable line body across embedded line headers.
    norm_plain := regexp_replace(body_plain, '^([0-9]{4}-[0-9]{2}-[0-9]{2} [a-z]+) contested with line:[0-9]+ ', '\1 ');
    candidates := ARRAY[norm_plain];
    -- Account for slices starting inside `[line:<id>] `, where open.rs prepends a full header
    -- over the remaining partial header (e.g. `[line:20] ine:20] 2026-11-20 ...`).
    FOR k IN 2..length(prefix) LOOP
        suf := substr(prefix, k);
        IF starts_with(body_plain, suf) THEN
            cand := regexp_replace(
                substr(body_plain, length(suf) + 1),
                '^([0-9]{4}-[0-9]{2}-[0-9]{2} [a-z]+) contested with line:[0-9]+ ',
                '\1 '
            );
            IF cand <> norm_plain THEN
                candidates := array_append(candidates, cand);
            END IF;
            EXIT;
        END IF;
    END LOOP;
    FOREACH g IN ARRAY coalesce(gone_entries, '{}') LOOP
        IF NOT starts_with(g, prefix) THEN
            CONTINUE;
        END IF;
        g_body := regexp_replace(
            substr(g, length(prefix) + 1),
            '^([0-9]{4}-[0-9]{2}-[0-9]{2} [a-z]+) contested with line:[0-9]+ ',
            '\1 '
        );
        FOREACH cand IN ARRAY candidates LOOP
            IF cand = '' THEN
                pos := 1;
                LOOP
                    hit := strpos(substr(g_body, pos), E'\n');
                    EXIT WHEN hit = 0;
                    m_start := pos + hit - 1;
                    rems := array_append(rems, substr(g_body, m_start + 1));
                    pos := m_start + 1;
                END LOOP;
                IF is_last THEN
                    rems := array_append(rems, '');
                END IF;
                CONTINUE;
            END IF;
            pos := 1;
            LOOP
                hit := strpos(substr(g_body, pos), cand);
                EXIT WHEN hit = 0;
                m_start := pos + hit - 1;
                m_end := m_start + length(cand);
                IF m_end > length(g_body) THEN
                    rems := array_append(rems, '');
                ELSIF substr(g_body, m_end, 1) = E'\n' THEN
                    rems := array_append(rems, substr(g_body, m_end + 1));
                ELSIF is_last THEN
                    rems := array_append(rems, '');
                END IF;
                pos := m_start + 1;
            END LOOP;
        END LOOP;
    END LOOP;
    RETURN rems;
END $$;
REVOKE ALL ON FUNCTION talk.start_entry_continuations(text[], text, text, boolean) FROM PUBLIC;

CREATE FUNCTION talk.advance_entry_continuations(
    rems text[],
    seg_plain text,
    is_last boolean
) RETURNS text[]
    LANGUAGE plpgsql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    r text;
    next_rems text[] := '{}';
BEGIN
    IF seg_plain IS NULL THEN
        RETURN next_rems;
    END IF;
    FOREACH r IN ARRAY coalesce(rems, '{}') LOOP
        IF r = '' THEN
            CONTINUE;
        ELSIF r = seg_plain THEN
            next_rems := array_append(next_rems, '');
        ELSIF starts_with(r, seg_plain || E'\n') THEN
            next_rems := array_append(next_rems, substr(r, length(seg_plain) + 2));
        ELSIF is_last AND starts_with(r, seg_plain) THEN
            next_rems := array_append(next_rems, '');
        END IF;
    END LOOP;
    RETURN next_rems;
END $$;
REVOKE ALL ON FUNCTION talk.advance_entry_continuations(text[], text, boolean) FROM PUBLIC;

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
    gone_entries text[] DEFAULT '{}',
    p_compiled_chars integer DEFAULT NULL,
    p_entry_starts integer[] DEFAULT NULL
) RETURNS text
    LANGUAGE plpgsql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    lines text[];
    line_idx integer;
    is_last boolean;
    prefix text[] := '{}';
    prefix_text text;
    out_lines text[] := '{}';
    head_text text := '';
    comp_chars integer;
    comp_text text;
    rest_body text;
    dec_pos integer := 0;
    is_real_entry boolean := true;
    ln text;
    ref text;
    body_plain text;
    gone_rems text[] := '{}';
    next_rems text[];
    in_lines boolean := false;
    skip_line boolean := false;
    changed boolean := false;
BEGIN
    IF body IS NULL OR body = '' THEN
        RETURN body;
    END IF;
    rest_body := body;
    IF p_compiled_chars IS NOT NULL THEN
        comp_chars := greatest(0, least(p_compiled_chars, length(body)));
        IF comp_chars > 0 THEN
            comp_text := substr(body, 1, comp_chars);
            IF btrim(comp_text) <> '' AND comp_text <> 'This item was forgotten.' AND (
                compiled_cleared
                OR EXISTS (
                    SELECT 1 FROM unnest(coalesce(gone_entries, '{}')) AS g
                    WHERE strpos(g, comp_text) > 0
                )
            ) THEN
                head_text := 'This item was forgotten.';
                changed := true;
            ELSE
                head_text := comp_text;
            END IF;
            rest_body := substr(body, comp_chars + 1);
            dec_pos := comp_chars;
            IF rest_body = '' THEN
                RETURN CASE WHEN changed THEN head_text ELSE body END;
            END IF;
        END IF;
        in_lines := true;
    END IF;
    lines := string_to_array(rest_body, E'\n');
    FOR line_idx IN 1..cardinality(lines) LOOP
        ln := lines[line_idx];
        is_last := (line_idx = cardinality(lines));
        IF p_entry_starts IS NOT NULL THEN
            is_real_entry := (dec_pos = ANY(p_entry_starts));
            dec_pos := dec_pos + length(ln) + 1;
        ELSE
            is_real_entry := true;
        END IF;
        IF NOT in_lines THEN
            IF is_real_entry AND ln ~ '^\[line:[0-9]+\] ' THEN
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

        IF skip_line AND cardinality(gone_rems) > 0 THEN
            next_rems := talk.advance_entry_continuations(gone_rems, ln, is_last);
            IF cardinality(next_rems) > 0 THEN
                gone_rems := next_rems;
                changed := true;
                CONTINUE;
            END IF;
            gone_rems := '{}';
        END IF;

        IF is_real_entry AND ln ~ '^\[line:[0-9]+\] ' THEN
            ref := substring(ln FROM '^\[(line:[0-9]+)\] ');
            IF ref = ANY(gone_lines) THEN
                IF ln <> '[' || ref || '] This item was forgotten.' THEN
                    changed := true;
                END IF;
                out_lines := array_append(out_lines, '[' || ref || '] This item was forgotten.');
                skip_line := true;
                IF p_entry_starts IS NULL THEN
                    body_plain := substr(ln, length('[' || ref || '] ') + 1);
                    gone_rems := talk.start_entry_continuations(gone_entries, ref, body_plain, is_last);
                ELSE
                    gone_rems := '{}';
                END IF;
            ELSE
                out_lines := array_append(out_lines, ln);
                skip_line := false;
                gone_rems := '{}';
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
    RETURN head_text || array_to_string(out_lines, E'\n');
END $$;
REVOKE ALL ON FUNCTION talk.redact_page_text(text, text[], boolean, text[], integer, integer[]) FROM PUBLIC;

-- Return 1-based [val_start, val_end) bounds of a JSON string property's raw value content
-- at the object depth starting at search_from, skipping nested values and string literals.
CREATE FUNCTION talk.json_string_val_span(
    raw text,
    search_from integer,
    key_name text
) RETURNS integer[]
    LANGUAGE plpgsql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    total_len integer := length(raw);
    i integer := search_from;
    depth integer := 0;
    ch text;
    k_start integer;
    k_end integer;
    k_text text;
    v_start integer;
BEGIN
    IF raw IS NULL OR key_name IS NULL OR i < 1 OR i > total_len THEN
        RETURN NULL;
    END IF;
    IF substr(raw, i, 1) = '{' THEN
        i := i + 1;
    END IF;
    WHILE i <= total_len LOOP
        ch := substr(raw, i, 1);
        IF ch IN ('{', '[') THEN
            depth := depth + 1;
            i := i + 1;
        ELSIF ch IN ('}', ']') THEN
            EXIT WHEN depth = 0;
            depth := depth - 1;
            i := i + 1;
        ELSIF ch = '"' THEN
            k_start := i + 1;
            i := k_start;
            WHILE i <= total_len LOOP
                ch := substr(raw, i, 1);
                IF ch = '\' THEN
                    i := i + 2;
                ELSIF ch = '"' THEN
                    EXIT;
                ELSE
                    i := i + 1;
                END IF;
            END LOOP;
            EXIT WHEN i > total_len;
            k_end := i;
            i := i + 1;
            IF depth = 0 THEN
                k_text := substr(raw, k_start, k_end - k_start);
                IF k_text = key_name THEN
                    WHILE i <= total_len AND substr(raw, i, 1) IN (' ', E'\t', E'\r', E'\n') LOOP
                        i := i + 1;
                    END LOOP;
                    IF i <= total_len AND substr(raw, i, 1) = ':' THEN
                        i := i + 1;
                        WHILE i <= total_len AND substr(raw, i, 1) IN (' ', E'\t', E'\r', E'\n') LOOP
                            i := i + 1;
                        END LOOP;
                        IF i <= total_len AND substr(raw, i, 1) = '"' THEN
                            v_start := i + 1;
                            i := v_start;
                            WHILE i <= total_len LOOP
                                ch := substr(raw, i, 1);
                                IF ch = '\' THEN
                                    i := i + 2;
                                ELSIF ch = '"' THEN
                                    RETURN ARRAY[v_start, i];
                                ELSE
                                    i := i + 1;
                                END IF;
                            END LOOP;
                            RETURN NULL;
                        END IF;
                    END IF;
                END IF;
            END IF;
        ELSE
            i := i + 1;
        END IF;
    END LOOP;
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION talk.json_string_val_span(text, integer, text) FROM PUBLIC;

-- Apply 1-based [start, end, repl] spans to raw text, merging overlaps and preserving
-- everything outside the spans byte-for-byte.
CREATE FUNCTION talk.apply_text_spans(raw text, spans jsonb) RETURNS text
    LANGUAGE plpgsql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    elem jsonb;
    merged jsonb := '[]'::jsonb;
    cur_s integer := NULL;
    cur_e integer := NULL;
    cur_r text := '';
    s integer;
    e integer;
    r text;
    out_text text := raw;
    idx integer;
BEGIN
    IF raw IS NULL OR spans IS NULL OR jsonb_typeof(spans) <> 'array' OR jsonb_array_length(spans) = 0 THEN
        RETURN raw;
    END IF;
    FOR elem IN
        SELECT value FROM jsonb_array_elements(spans) AS t(value)
        ORDER BY (value ->> 0)::integer ASC, (value ->> 1)::integer ASC
    LOOP
        s := (elem ->> 0)::integer;
        e := (elem ->> 1)::integer;
        r := elem ->> 2;
        CONTINUE WHEN e <= s OR substr(raw, s, e - s) = r;
        IF cur_s IS NULL THEN
            cur_s := s; cur_e := e; cur_r := r;
        ELSIF s < cur_e THEN
            cur_e := greatest(cur_e, e);
            IF cur_r = '' AND r <> '' THEN
                cur_r := r;
            END IF;
        ELSE
            merged := merged || jsonb_build_array(jsonb_build_array(cur_s, cur_e, cur_r));
            cur_s := s; cur_e := e; cur_r := r;
        END IF;
    END LOOP;
    IF cur_s IS NOT NULL THEN
        merged := merged || jsonb_build_array(jsonb_build_array(cur_s, cur_e, cur_r));
    END IF;
    IF jsonb_array_length(merged) = 0 THEN
        RETURN raw;
    END IF;
    FOR idx IN REVERSE (jsonb_array_length(merged) - 1)..0 LOOP
        elem := merged -> idx;
        s := (elem ->> 0)::integer;
        e := (elem ->> 1)::integer;
        r := elem ->> 2;
        out_text := substr(out_text, 1, s - 1) || r || substr(out_text, e);
    END LOOP;
    RETURN out_text;
END $$;
REVOKE ALL ON FUNCTION talk.apply_text_spans(text, jsonb) FROM PUBLIC;

-- Map 1-based spans inside a decoded string into raw JSON string coordinates starting at val_start.
CREATE FUNCTION talk.json_encode_span_map(
    plain text,
    spans jsonb,
    val_start integer
) RETURNS jsonb
    LANGUAGE plpgsql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    elem jsonb;
    out_spans jsonb := '[]'::jsonb;
    s integer;
    e integer;
    r text;
    j_s integer;
    j_e integer;
    j_r text;
BEGIN
    IF spans IS NULL OR jsonb_typeof(spans) <> 'array' OR jsonb_array_length(spans) = 0 THEN
        RETURN '[]'::jsonb;
    END IF;
    FOR elem IN SELECT value FROM jsonb_array_elements(spans) LOOP
        s := (elem ->> 0)::integer;
        e := (elem ->> 1)::integer;
        r := elem ->> 2;
        j_s := val_start + length(to_jsonb(substr(plain, 1, s - 1))::text) - 2;
        j_e := val_start + length(to_jsonb(substr(plain, 1, e - 1))::text) - 2;
        j_r := substr(to_jsonb(r)::text, 2, length(to_jsonb(r)::text) - 2);
        out_spans := out_spans || jsonb_build_array(jsonb_build_array(j_s, j_e, j_r));
    END LOOP;
    RETURN out_spans;
END $$;
REVOKE ALL ON FUNCTION talk.json_encode_span_map(text, jsonb, integer) FROM PUBLIC;

-- Shift compiled_chars and entry_starts from base raw JSON text into post-span decoded coordinates.
CREATE FUNCTION talk.shift_page_bounds(
    raw text,
    spans jsonb,
    p_compiled_chars integer,
    p_entry_starts integer[]
) RETURNS jsonb
    LANGUAGE plpgsql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    val_span integer[];
    elem jsonb;
    merged jsonb := '[]'::jsonb;
    cur_s integer := NULL;
    cur_e integer := NULL;
    cur_r text := '';
    s integer;
    e integer;
    r text;
    ds integer;
    de integer;
    dr integer;
    delta integer;
    new_comp integer := p_compiled_chars;
    new_starts integer[] := p_entry_starts;
    idx integer;
BEGIN
    IF raw IS NULL OR spans IS NULL OR jsonb_typeof(spans) <> 'array' OR jsonb_array_length(spans) = 0 THEN
        RETURN jsonb_build_object(
            'compiled_chars', p_compiled_chars,
            'entry_starts', CASE WHEN p_entry_starts IS NULL THEN NULL::jsonb ELSE to_jsonb(p_entry_starts) END
        );
    END IF;
    val_span := talk.json_string_val_span(raw, 1, 'text');
    IF val_span IS NULL THEN
        RETURN jsonb_build_object(
            'compiled_chars', p_compiled_chars,
            'entry_starts', CASE WHEN p_entry_starts IS NULL THEN NULL::jsonb ELSE to_jsonb(p_entry_starts) END
        );
    END IF;
    FOR elem IN
        SELECT value FROM jsonb_array_elements(spans) AS t(value)
        ORDER BY (value ->> 0)::integer ASC, (value ->> 1)::integer ASC
    LOOP
        s := (elem ->> 0)::integer;
        e := (elem ->> 1)::integer;
        r := elem ->> 2;
        CONTINUE WHEN e <= s OR s < val_span[1] OR e > val_span[2] OR substr(raw, s, e - s) = r;
        IF cur_s IS NULL THEN
            cur_s := s; cur_e := e; cur_r := r;
        ELSIF s < cur_e THEN
            cur_e := greatest(cur_e, e);
            IF cur_r = '' AND r <> '' THEN
                cur_r := r;
            END IF;
        ELSE
            merged := merged || jsonb_build_array(jsonb_build_array(cur_s, cur_e, cur_r));
            cur_s := s; cur_e := e; cur_r := r;
        END IF;
    END LOOP;
    IF cur_s IS NOT NULL THEN
        merged := merged || jsonb_build_array(jsonb_build_array(cur_s, cur_e, cur_r));
    END IF;
    FOR elem IN SELECT value FROM jsonb_array_elements(merged) LOOP
        s := (elem ->> 0)::integer;
        e := (elem ->> 1)::integer;
        r := elem ->> 2;
        ds := length(coalesce(
            talk.try_jsonb('"' || substr(raw, val_span[1], s - val_span[1]) || '"') #>> '{}',
            substr(raw, val_span[1], s - val_span[1])
        ));
        de := length(coalesce(
            talk.try_jsonb('"' || substr(raw, val_span[1], e - val_span[1]) || '"') #>> '{}',
            substr(raw, val_span[1], e - val_span[1])
        ));
        dr := length(coalesce(talk.try_jsonb('"' || r || '"') #>> '{}', r));
        delta := dr - (de - ds);
        IF new_comp IS NOT NULL AND new_comp > 0 AND ds = 0 AND de <= p_compiled_chars THEN
            new_comp := dr + (p_compiled_chars - de);
        END IF;
        IF p_entry_starts IS NOT NULL THEN
            FOR idx IN 1..cardinality(p_entry_starts) LOOP
                IF de <= p_entry_starts[idx] THEN
                    new_starts[idx] := new_starts[idx] + delta;
                END IF;
            END LOOP;
        END IF;
    END LOOP;
    RETURN jsonb_build_object(
        'compiled_chars', new_comp,
        'entry_starts', CASE WHEN p_entry_starts IS NULL THEN NULL::jsonb ELSE to_jsonb(new_starts) END
    );
END $$;
REVOKE ALL ON FUNCTION talk.shift_page_bounds(text, jsonb, integer, integer[]) FROM PUBLIC;

-- Mirror quoted::block's <external-data> fence escaping and Unicode line-break normalization
-- (core/src/platform/quoted.rs) while shifting 1-based span offsets accordingly.
CREATE FUNCTION talk.escape_external_with_spans(
    raw text,
    spans jsonb
) RETURNS jsonb
    LANGUAGE plpgsql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    rest text := raw;
    out_text text := '';
    norm_text text := '';
    tag text;
    tag_pos integer;
    orig_pos integer := 1;
    lt_positions integer[] := '{}';
    rn_positions integer[] := '{}';
    rn_pos integer;
    shifted jsonb := '[]'::jsonb;
    elem jsonb;
    s integer;
    e integer;
    shift_s integer;
    shift_e integer;
    lt_p integer;
    rn_p integer;
    max_end integer;
BEGIN
    LOOP
        tag := substring(rest FROM '(?i)<\s*/?\s*external-data');
        EXIT WHEN tag IS NULL;
        tag_pos := strpos(rest, tag);
        lt_positions := array_append(lt_positions, orig_pos + tag_pos - 1);
        out_text := out_text || substr(rest, 1, tag_pos - 1) || '&lt;' || substr(tag, 2);
        rest := substr(rest, tag_pos + length(tag));
        orig_pos := orig_pos + tag_pos + length(tag) - 1;
    END LOOP;
    out_text := out_text || rest;

    -- Shift spans for < -> &lt; before measuring CRLF offsets in out_text coordinates.
    IF cardinality(lt_positions) > 0 THEN
        FOR elem IN SELECT value FROM jsonb_array_elements(coalesce(spans, '[]'::jsonb)) LOOP
            s := (elem ->> 0)::integer;
            e := (elem ->> 1)::integer;
            shift_s := 0;
            shift_e := 0;
            FOREACH lt_p IN ARRAY lt_positions LOOP
                IF lt_p < s THEN
                    shift_s := shift_s + 3;
                END IF;
                IF lt_p < e THEN
                    shift_e := shift_e + 3;
                END IF;
            END LOOP;
            shifted := shifted || jsonb_build_array(jsonb_build_array(s + shift_s, e + shift_e, elem ->> 2));
        END LOOP;
    ELSE
        shifted := coalesce(spans, '[]'::jsonb);
    END IF;

    -- Collapse CRLF -> LF (length 2 -> 1), recording each CRLF start in out_text coordinates.
    IF strpos(out_text, E'\r\n') > 0 THEN
        rest := out_text;
        orig_pos := 1;
        LOOP
            rn_pos := strpos(rest, E'\r\n');
            EXIT WHEN rn_pos = 0;
            rn_positions := array_append(rn_positions, orig_pos + rn_pos - 1);
            norm_text := norm_text || substr(rest, 1, rn_pos - 1) || E'\n';
            rest := substr(rest, rn_pos + 2);
            orig_pos := orig_pos + rn_pos + 1;
        END LOOP;
        norm_text := norm_text || rest;
        out_text := norm_text;
    END IF;

    -- Normalize remaining single-char Unicode line breaks from quoted::BREAKS (1 -> 1 char).
    out_text := translate(
        out_text,
        E'\r\x0b\x0c\x1c\x1d\x1e' || chr(133) || chr(8232) || chr(8233),
        repeat(E'\n', 9)
    );
    -- quoted::split drops a single trailing break.
    IF right(out_text, 1) = E'\n' THEN
        out_text := substr(out_text, 1, length(out_text) - 1);
    END IF;

    IF cardinality(rn_positions) = 0 THEN
        max_end := length(out_text) + 1;
        IF EXISTS (
            SELECT 1 FROM jsonb_array_elements(shifted) AS t(value)
            WHERE (value ->> 0)::integer > max_end OR (value ->> 1)::integer > max_end
        ) THEN
            shifted := coalesce((
                SELECT jsonb_agg(jsonb_build_array(
                    least((value ->> 0)::integer, max_end),
                    least((value ->> 1)::integer, max_end),
                    value ->> 2
                ))
                FROM jsonb_array_elements(shifted) AS t(value)
            ), '[]'::jsonb);
        END IF;
        RETURN jsonb_build_object('text', out_text, 'spans', shifted);
    END IF;

    max_end := length(out_text) + 1;
    RETURN jsonb_build_object(
        'text', out_text,
        'spans', coalesce((
            SELECT jsonb_agg(jsonb_build_array(
                least(
                    (value ->> 0)::integer - (SELECT count(*)::integer FROM unnest(rn_positions) AS p WHERE p < (value ->> 0)::integer),
                    max_end
                ),
                least(
                    (value ->> 1)::integer - (SELECT count(*)::integer FROM unnest(rn_positions) AS p WHERE p < (value ->> 1)::integer),
                    max_end
                ),
                value ->> 2
            ))
            FROM jsonb_array_elements(shifted) AS t(value)
        ), '[]'::jsonb)
    );
END $$;
REVOKE ALL ON FUNCTION talk.escape_external_with_spans(text, jsonb) FROM PUBLIC;

-- Invert talk.escape_external_with_spans from a 1-based escaped offset back to raw coordinates.
CREATE FUNCTION talk.raw_offset_for_escaped(
    raw text,
    esc_pos integer
) RETURNS integer
    LANGUAGE plpgsql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    rest text := coalesce(raw, '');
    raw_len integer := length(rest);
    tag text;
    tag_pos integer;
    orig_pos integer := 1;
    lt_positions integer[] := '{}';
    rn_positions integer[] := '{}';
    out_text text := '';
    rn_pos integer;
    out_pos integer;
    r_cur integer;
    lt_idx integer;
    p integer;
BEGIN
    IF esc_pos IS NULL OR esc_pos <= 1 THEN
        RETURN 1;
    END IF;
    LOOP
        tag := substring(rest FROM '(?i)<\s*/?\s*external-data');
        EXIT WHEN tag IS NULL;
        tag_pos := strpos(rest, tag);
        lt_positions := array_append(lt_positions, orig_pos + tag_pos - 1);
        out_text := out_text || substr(rest, 1, tag_pos - 1) || '&lt;' || substr(tag, 2);
        rest := substr(rest, tag_pos + length(tag));
        orig_pos := orig_pos + tag_pos + length(tag) - 1;
    END LOOP;
    out_text := out_text || rest;

    rest := out_text;
    orig_pos := 1;
    LOOP
        rn_pos := strpos(rest, E'\r\n');
        EXIT WHEN rn_pos = 0;
        rn_positions := array_append(rn_positions, orig_pos + rn_pos - 1);
        rest := substr(rest, rn_pos + 2);
        orig_pos := orig_pos + rn_pos + 1;
    END LOOP;

    out_pos := esc_pos;
    FOREACH p IN ARRAY rn_positions LOOP
        EXIT WHEN p >= out_pos;
        out_pos := out_pos + 1;
    END LOOP;

    r_cur := out_pos;
    FOR lt_idx IN 1..cardinality(lt_positions) LOOP
        p := lt_positions[lt_idx] + (lt_idx - 1) * 3;
        EXIT WHEN p >= out_pos;
        IF out_pos < p + 4 THEN
            RETURN greatest(1, least(raw_len + 1, lt_positions[lt_idx]));
        END IF;
        r_cur := r_cur - 3;
    END LOOP;
    RETURN greatest(1, least(raw_len + 1, r_cur));
END $$;
REVOKE ALL ON FUNCTION talk.raw_offset_for_escaped(text, integer) FROM PUBLIC;

-- Shift a 1-based half-open [raw_start, raw_end) slice through sorted non-overlapping edits.
CREATE FUNCTION talk.shift_slice_bounds(
    raw_start integer,
    raw_end integer,
    spans jsonb
) RETURNS integer[]
    LANGUAGE plpgsql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    new_start integer := raw_start;
    new_end integer := raw_end;
    elem jsonb;
    s integer;
    e integer;
    rep_len integer;
    delta integer;
BEGIN
    FOR elem IN
        SELECT value FROM jsonb_array_elements(coalesce(spans, '[]'::jsonb))
        ORDER BY (value ->> 0)::integer ASC, (value ->> 1)::integer ASC
    LOOP
        s := (elem ->> 0)::integer;
        e := (elem ->> 1)::integer;
        rep_len := length(coalesce(elem ->> 2, ''));
        delta := rep_len - (e - s);
        IF e <= raw_start THEN
            new_start := new_start + delta;
        ELSIF s < raw_start AND raw_start < e THEN
            new_start := new_start + (s - raw_start);
        END IF;
        IF e <= raw_end THEN
            new_end := new_end + delta;
        ELSIF s < raw_end AND raw_end < e THEN
            new_end := new_end + (s + rep_len - raw_end);
        END IF;
    END LOOP;
    new_start := greatest(1, new_start);
    new_end := greatest(new_start, new_end);
    RETURN ARRAY[new_start, new_end];
END $$;
REVOKE ALL ON FUNCTION talk.shift_slice_bounds(integer, integer, jsonb) FROM PUBLIC;

-- Locate a slice inside an originating message and clip its redacted spans.
-- Returns {"clipped": [...], "start": raw_start, "end": raw_end}, or NULL if unlocated.
CREATE FUNCTION talk.locate_slice(
    orig text,
    spans jsonb,
    slice text,
    next_off integer,
    p_slice_start integer DEFAULT NULL,
    p_slice_end integer DEFAULT NULL
) RETURNS jsonb
    LANGUAGE plpgsql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    s_len integer := length(coalesce(slice, ''));
    o_len integer := length(coalesce(orig, ''));
    pos integer := NULL;
    first_hit integer;
    slice_end integer;
    elem jsonb;
    s integer;
    e integer;
    clipped jsonb := '[]'::jsonb;
BEGIN
    IF orig IS NULL OR slice IS NULL OR s_len = 0 THEN
        RETURN NULL;
    END IF;
    IF p_slice_start IS NOT NULL AND p_slice_end IS NOT NULL
        AND p_slice_start >= 1 AND p_slice_end - p_slice_start = s_len
        AND substr(orig, p_slice_start, s_len) = slice
    THEN
        pos := p_slice_start;
    ELSIF next_off IS NOT NULL AND next_off > 0 AND s_len <= next_off
        AND substr(orig, next_off - s_len + 1, s_len) = slice
    THEN
        pos := next_off - s_len + 1;
    ELSIF next_off IS NULL AND s_len <= o_len AND right(orig, s_len) = slice THEN
        pos := o_len - s_len + 1;
    ELSE
        first_hit := strpos(orig, slice);
        IF first_hit > 0 AND strpos(substr(orig, first_hit + 1), slice) = 0 THEN
            pos := first_hit;
        END IF;
    END IF;
    IF pos IS NULL THEN
        RETURN NULL;
    END IF;
    slice_end := pos + s_len;
    FOR elem IN SELECT value FROM jsonb_array_elements(coalesce(spans, '[]'::jsonb)) LOOP
        s := (elem ->> 0)::integer;
        e := (elem ->> 1)::integer;
        IF e <= pos OR s >= slice_end THEN
            CONTINUE;
        END IF;
        clipped := clipped || jsonb_build_array(
            jsonb_build_array(greatest(s, pos) - pos + 1, least(e, slice_end) - pos + 1, elem ->> 2)
        );
    END LOOP;
    RETURN jsonb_build_object('clipped', clipped, 'start', pos, 'end', slice_end);
END $$;
REVOKE ALL ON FUNCTION talk.locate_slice(text, jsonb, text, integer, integer, integer) FROM PUBLIC;

-- Clip an originating message's redacted spans to a proven slice offset inside it.
-- Returns '[]' when the slice is located with zero overlap, or NULL if unlocated.
CREATE FUNCTION talk.clip_spans_to_slice(
    orig text,
    spans jsonb,
    slice text,
    next_off integer,
    p_slice_start integer DEFAULT NULL,
    p_slice_end integer DEFAULT NULL
) RETURNS jsonb
    LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT talk.locate_slice(orig, spans, slice, next_off, p_slice_start, p_slice_end) -> 'clipped';
$$;
REVOKE ALL ON FUNCTION talk.clip_spans_to_slice(text, jsonb, text, integer, integer, integer) FROM PUBLIC;

-- Locate an originating message's raw [start, end) slice and clip spans onto an open msg: external slice.
-- Uses persisted slice bounds when available, or slices the trailing window ending at next_off (or EOF)
-- before escaping so 8,000-char, byte-trimmed, and successively rewritten slices match exactly.
CREATE FUNCTION talk.locate_external_slice(
    orig_before text,
    orig_spans jsonb,
    quoted_raw text,
    next_off integer,
    p_slice_start integer DEFAULT NULL,
    p_slice_end integer DEFAULT NULL
) RETURNS jsonb
    LANGUAGE plpgsql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    o_len integer := length(coalesce(orig_before, ''));
    win_start integer;
    win_end integer;
    raw_slice text;
    s_start integer;
    s_end integer;
    elem jsonb;
    s integer;
    e integer;
    raw_clipped jsonb := '[]'::jsonb;
    esc_slice jsonb;
    esc_text text;
    esc_len integer;
    q_len integer;
    q_start integer;
    q_end integer;
    q_clipped jsonb := '[]'::jsonb;
    raw_start integer;
    orig_esc jsonb;
    loc jsonb;
BEGIN
    IF orig_before IS NULL OR quoted_raw IS NULL THEN
        RETURN NULL;
    END IF;
    q_len := length(quoted_raw);
    IF q_len = 0 THEN
        RETURN NULL;
    END IF;
    IF o_len > 0 THEN
        IF p_slice_start IS NOT NULL AND p_slice_end IS NOT NULL THEN
            win_start := greatest(1, least(o_len + 1, p_slice_start));
            win_end := greatest(win_start - 1, least(o_len, p_slice_end - 1));
        ELSE
            win_end := CASE WHEN next_off IS NOT NULL THEN least(o_len, next_off) ELSE o_len END;
            win_start := greatest(1, win_end - 8000 + 1);
        END IF;
        IF win_end >= win_start THEN
            raw_slice := substr(orig_before, win_start, win_end - win_start + 1);
            s_start := win_start;
            s_end := win_start + length(raw_slice);
            FOR elem IN SELECT value FROM jsonb_array_elements(coalesce(orig_spans, '[]'::jsonb)) LOOP
                s := (elem ->> 0)::integer;
                e := (elem ->> 1)::integer;
                IF e <= s_start OR s >= s_end THEN
                    CONTINUE;
                END IF;
                raw_clipped := raw_clipped || jsonb_build_array(
                    jsonb_build_array(greatest(s, s_start) - s_start + 1, least(e, s_end) - s_start + 1, elem ->> 2)
                );
            END LOOP;
            esc_slice := talk.escape_external_with_spans(raw_slice, raw_clipped);
            esc_text := esc_slice ->> 'text';
            esc_len := length(esc_text);
            IF q_len <= esc_len AND right(esc_text, q_len) = quoted_raw THEN
                q_start := esc_len - q_len + 1;
                q_end := esc_len + 1;
                FOR elem IN SELECT value FROM jsonb_array_elements(coalesce(esc_slice -> 'spans', '[]'::jsonb)) LOOP
                    s := (elem ->> 0)::integer;
                    e := (elem ->> 1)::integer;
                    IF e <= q_start OR s >= q_end THEN
                        CONTINUE;
                    END IF;
                    q_clipped := q_clipped || jsonb_build_array(
                        jsonb_build_array(greatest(s, q_start) - q_start + 1, least(e, q_end) - q_start + 1, elem ->> 2)
                    );
                END LOOP;
                raw_start := CASE
                    WHEN q_start = 1 THEN win_start
                    ELSE win_start + talk.raw_offset_for_escaped(raw_slice, q_start) - 1
                END;
                RETURN jsonb_build_object('clipped', q_clipped, 'start', raw_start, 'end', s_end);
            END IF;
        END IF;
    END IF;
    orig_esc := talk.escape_external_with_spans(orig_before, orig_spans);
    loc := talk.locate_slice(orig_esc ->> 'text', orig_esc -> 'spans', quoted_raw, next_off);
    IF loc IS NULL THEN
        RETURN NULL;
    END IF;
    RETURN jsonb_build_object(
        'clipped', loc -> 'clipped',
        'start', talk.raw_offset_for_escaped(orig_before, (loc ->> 'start')::integer),
        'end', talk.raw_offset_for_escaped(orig_before, (loc ->> 'end')::integer)
    );
END $$;
REVOKE ALL ON FUNCTION talk.locate_external_slice(text, jsonb, text, integer, integer, integer) FROM PUBLIC;

-- Clip an originating message's spans onto an open msg: external slice.
CREATE FUNCTION talk.clip_external_slice(
    orig_before text,
    orig_spans jsonb,
    quoted_raw text,
    next_off integer,
    p_slice_start integer DEFAULT NULL,
    p_slice_end integer DEFAULT NULL
) RETURNS jsonb
    LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT CASE
        WHEN orig_before IS NULL OR quoted_raw IS NULL THEN NULL
        WHEN length(quoted_raw) = 0 THEN '[]'::jsonb
        ELSE talk.locate_external_slice(orig_before, orig_spans, quoted_raw, next_off, p_slice_start, p_slice_end) -> 'clipped'
    END;
$$;
REVOKE ALL ON FUNCTION talk.clip_external_slice(text, jsonb, text, integer, integer, integer) FROM PUBLIC;

-- Compute shifted [slice_start, slice_end) coordinates for an open msg: copy after orig_entry rewrites its source.
CREATE FUNCTION talk.updated_msg_slice_bounds(
    raw text,
    orig_entry jsonb,
    cur_bounds jsonb
) RETURNS jsonb
    LANGUAGE plpgsql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    doc jsonb;
    next_off integer;
    sb_start integer;
    sb_end integer;
    loc jsonb;
    shifted integer[];
    out_bounds jsonb := '{}'::jsonb;
    lines text[];
    ln text;
    in_item boolean := false;
    q_lines text[] := '{}';
    blocks text[] := '{}';
    p_len integer;
    quoted_raw text;
BEGIN
    doc := talk.try_jsonb(raw);
    IF doc IS NULL OR jsonb_typeof(doc) <> 'object' OR orig_entry IS NULL THEN
        RETURN NULL;
    END IF;
    next_off := CASE WHEN jsonb_typeof(doc -> 'next') = 'number' THEN (doc ->> 'next')::integer ELSE NULL END;

    IF jsonb_typeof(doc -> 'text') = 'string' THEN
        sb_start := CASE WHEN jsonb_typeof(cur_bounds #> '{text,0}') = 'number'
                         THEN (cur_bounds #>> '{text,0}')::integer ELSE NULL END;
        sb_end := CASE WHEN jsonb_typeof(cur_bounds #> '{text,1}') = 'number'
                       THEN (cur_bounds #>> '{text,1}')::integer ELSE NULL END;
        loc := talk.locate_slice(orig_entry ->> 'before', orig_entry -> 'spans', doc ->> 'text', next_off, sb_start, sb_end);
        IF loc IS NOT NULL THEN
            shifted := talk.shift_slice_bounds((loc ->> 'start')::integer, (loc ->> 'end')::integer, orig_entry -> 'spans');
            IF shifted[1] <> (loc ->> 'start')::integer OR shifted[2] <> (loc ->> 'end')::integer OR (cur_bounds ? 'text') THEN
                out_bounds := jsonb_set(out_bounds, ARRAY['text'], to_jsonb(shifted), true);
            END IF;
        END IF;
    END IF;

    IF jsonb_typeof(doc -> 'external') = 'string' THEN
        lines := string_to_array(doc ->> 'external', E'\n');
        FOREACH ln IN ARRAY lines LOOP
            IF ln ~ '^\[[0-9]+\] source: .* \| date: .* \| from: ' THEN
                IF in_item AND cardinality(q_lines) > 0 THEN
                    blocks := array_append(blocks, array_to_string(q_lines, E'\n'));
                END IF;
                in_item := true;
                q_lines := '{}';
            ELSIF in_item AND starts_with(ln, '>') THEN
                p_len := CASE WHEN starts_with(ln, '> ') THEN 2 ELSE 1 END;
                q_lines := array_append(q_lines, substr(ln, p_len + 1));
            ELSE
                IF in_item AND cardinality(q_lines) > 0 THEN
                    blocks := array_append(blocks, array_to_string(q_lines, E'\n'));
                END IF;
                in_item := false;
                q_lines := '{}';
            END IF;
        END LOOP;
        IF in_item AND cardinality(q_lines) > 0 THEN
            blocks := array_append(blocks, array_to_string(q_lines, E'\n'));
        END IF;
        IF cardinality(blocks) = 1 THEN
            quoted_raw := blocks[1];
            sb_start := CASE WHEN jsonb_typeof(cur_bounds #> '{external,0}') = 'number'
                             THEN (cur_bounds #>> '{external,0}')::integer ELSE NULL END;
            sb_end := CASE WHEN jsonb_typeof(cur_bounds #> '{external,1}') = 'number'
                           THEN (cur_bounds #>> '{external,1}')::integer ELSE NULL END;
            loc := talk.locate_external_slice(orig_entry ->> 'before', orig_entry -> 'spans', quoted_raw, next_off, sb_start, sb_end);
            IF loc IS NOT NULL THEN
                shifted := talk.shift_slice_bounds((loc ->> 'start')::integer, (loc ->> 'end')::integer, orig_entry -> 'spans');
                IF shifted[1] <> (loc ->> 'start')::integer OR shifted[2] <> (loc ->> 'end')::integer OR (cur_bounds ? 'external') THEN
                    out_bounds := jsonb_set(out_bounds, ARRAY['external'], to_jsonb(shifted), true);
                END IF;
            END IF;
        END IF;
    END IF;

    IF out_bounds = '{}'::jsonb THEN
        RETURN NULL;
    END IF;
    RETURN out_bounds;
END $$;
REVOKE ALL ON FUNCTION talk.updated_msg_slice_bounds(text, jsonb, jsonb) FROM PUBLIC;

-- Compute 1-based spans replacing each forgotten item's quoted lines inside an <external-data> block.
CREATE FUNCTION talk.external_block_spans(
    block text,
    gone_refs text[],
    gone_pages text[],
    gone_spans text[]
) RETURNS jsonb
    LANGUAGE plpgsql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    lines text[];
    ln text;
    off integer := 1;
    hdr text[];
    src text;
    origin text;
    redacting boolean := false;
    run_start integer := NULL;
    run_end integer := NULL;
    out_spans jsonb := '[]'::jsonb;
BEGIN
    IF block IS NULL OR block = '' THEN
        RETURN out_spans;
    END IF;
    lines := string_to_array(block, E'\n');
    FOREACH ln IN ARRAY lines LOOP
        hdr := regexp_match(ln, '^\[[0-9]+\] source: (.*?) \| date: .*? \| from: (.*)$');
        IF hdr IS NOT NULL THEN
            IF run_start IS NOT NULL THEN
                out_spans := out_spans || jsonb_build_array(
                    jsonb_build_array(run_start, run_end, '> This item was forgotten.')
                );
                run_start := NULL;
            END IF;
            src := btrim(hdr[1]);
            origin := btrim(hdr[2]);
            redacting := (src = ANY(gone_refs))
                OR (starts_with(origin, 'line of page:')
                    AND split_part(substr(origin, 9), ', ', 1) = ANY(gone_pages))
                OR (strpos(origin, 'passages ') > 0
                    AND string_to_array(split_part(origin, 'passages ', 2), ' ') && gone_spans);
        ELSIF redacting AND starts_with(ln, '>') THEN
            IF run_start IS NULL THEN
                run_start := off;
            END IF;
            run_end := off + length(ln);
        ELSE
            IF run_start IS NOT NULL THEN
                out_spans := out_spans || jsonb_build_array(
                    jsonb_build_array(run_start, run_end, '> This item was forgotten.')
                );
                run_start := NULL;
            END IF;
            redacting := false;
        END IF;
        off := off + length(ln) + 1;
    END LOOP;
    IF run_start IS NOT NULL THEN
        out_spans := out_spans || jsonb_build_array(
            jsonb_build_array(run_start, run_end, '> This item was forgotten.')
        );
    END IF;
    RETURN out_spans;
END $$;
REVOKE ALL ON FUNCTION talk.external_block_spans(text, text[], text[], text[]) FROM PUBLIC;

-- Structural-only fallback for non-canonical or unlocated slices: only redacts items that carry
-- explicit ref/line/page/source provenance (never text-only suffix or prefix equality).
CREATE FUNCTION talk.redact_tool_slice(
    slice text,
    gone_lines text[],
    gone_spans text[],
    gone_pages text[],
    cleared_pages text[],
    gone_sums text[],
    gone_msgs text[],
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
    seg_row record;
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
    seg_plain text;
    body_plain text;
    gone_rems text[] := '{}';
    next_rems text[];
    is_last boolean;
    line_ref text;
    prefix_json text;
    prefix_plain text;
    seg text;
    hdr text[];
    src text;
    origin text;
    redacting boolean := false;
    changed boolean := false;
BEGIN
    IF slice IS NULL OR slice = '' THEN
        RETURN slice;
    END IF;
    gone_refs := gone_lines || gone_spans || gone_pages || gone_sums || gone_msgs;
    gone_ext_refs := gone_refs || cleared_pages;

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
        FOR seg_row IN SELECT s.seg, s.sep FROM talk.split_json_newlines(rebuilt) AS s LOOP
            seg := seg_row.seg;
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
            is_last := (seg_row.sep = '' OR seg_tail <> '');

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

            IF skip_page_line AND cardinality(gone_rems) > 0 THEN
                seg_plain := coalesce(talk.try_jsonb('"' || seg_body || '"') #>> '{}', seg_body);
                next_rems := talk.advance_entry_continuations(gone_rems, seg_plain, is_last);
                IF cardinality(next_rems) > 0 THEN
                    gone_rems := next_rems;
                    changed := true;
                    IF seg_tail <> '' THEN
                        out_segs := array_append(out_segs, seg_tail);
                        skip_page_line := false;
                        gone_rems := '{}';
                    END IF;
                    CONTINUE;
                END IF;
                gone_rems := '{}';
            END IF;

            IF seg_body ~ '^\[line:[0-9]+\] ' THEN
                line_ref := substring(seg_body FROM '^\[(line:[0-9]+)\] ');
                IF line_ref = ANY(gone_lines) THEN
                    IF seg_body <> '[' || line_ref || '] This item was forgotten.' THEN
                        changed := true;
                    END IF;
                    out_segs := array_append(out_segs, page_head || '[' || line_ref || '] This item was forgotten.' || seg_tail);
                    skip_page_line := (seg_tail = '');
                    IF skip_page_line THEN
                        seg_plain := coalesce(talk.try_jsonb('"' || seg_body || '"') #>> '{}', seg_body);
                        body_plain := substr(seg_plain, length('[' || line_ref || '] ') + 1);
                        gone_rems := talk.start_entry_continuations(gone_entries, line_ref, body_plain, is_last);
                    ELSE
                        gone_rems := '{}';
                    END IF;
                ELSE
                    out_segs := array_append(out_segs, page_head || seg_body || seg_tail);
                    skip_page_line := false;
                    gone_rems := '{}';
                END IF;
                page_head := '';
            ELSIF skip_page_line THEN
                changed := true;
                IF seg_tail <> '' THEN
                    out_segs := array_append(out_segs, seg_tail);
                    skip_page_line := false;
                    gone_rems := '{}';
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
    ELSIF strpos(rebuilt, '\n') > 0 OR strpos(lower(rebuilt), '\u000a') > 0 OR strpos(rebuilt, '[line:') > 0 THEN
        FOR seg_row IN SELECT s.seg, s.sep FROM talk.split_json_newlines(rebuilt) AS s LOOP
            seg := seg_row.seg;
            seg_parts := regexp_match(seg, '^((?:\\.|[^"\\])*)(".*)?$');
            seg_body := coalesce(seg_parts[1], seg);
            seg_tail := coalesce(seg_parts[2], '');
            is_last := (seg_row.sep = '' OR seg_tail <> '');
            IF skip_page_line AND cardinality(gone_rems) > 0 THEN
                seg_plain := coalesce(talk.try_jsonb('"' || seg_body || '"') #>> '{}', seg_body);
                next_rems := talk.advance_entry_continuations(gone_rems, seg_plain, is_last);
                IF cardinality(next_rems) > 0 THEN
                    gone_rems := next_rems;
                    changed := true;
                    IF seg_tail <> '' THEN
                        out_segs := array_append(out_segs, seg_tail);
                        skip_page_line := false;
                        gone_rems := '{}';
                    END IF;
                    CONTINUE;
                END IF;
                gone_rems := '{}';
            END IF;
            hdr := regexp_match(seg, '^\[[0-9]+\] source: (.*?) \| date: .*? \| from: (.*)$');
            IF hdr IS NOT NULL THEN
                skip_page_line := false;
                gone_rems := '{}';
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
                    IF skip_page_line THEN
                        seg_plain := coalesce(talk.try_jsonb('"' || seg_body || '"') #>> '{}', seg_body);
                        body_plain := substr(seg_plain, length('[' || line_ref || '] ') + 1);
                        gone_rems := talk.start_entry_continuations(gone_entries, line_ref, body_plain, is_last);
                    ELSE
                        gone_rems := '{}';
                    END IF;
                ELSE
                    out_segs := array_append(out_segs, seg);
                    skip_page_line := false;
                    gone_rems := '{}';
                END IF;
            ELSIF skip_page_line THEN
                changed := true;
                IF seg_tail <> '' THEN
                    out_segs := array_append(out_segs, seg_tail);
                    skip_page_line := false;
                    gone_rems := '{}';
                END IF;
            ELSE
                redacting := false;
                out_segs := array_append(out_segs, seg);
            END IF;
        END LOOP;
        rebuilt := array_to_string(out_segs, '\n');
    END IF;

    IF NOT changed THEN
        RETURN slice;
    END IF;
    RETURN rebuilt;
END $$;
REVOKE ALL ON FUNCTION talk.redact_tool_slice(text, text[], text[], text[], text[], text[], text[], text[], text[]) FROM PUBLIC;

-- Dispatch between complete JSON redaction and structural slice redaction for reopened tool messages.
CREATE FUNCTION talk.redact_tool_payload(
    payload text,
    gone_lines text[],
    gone_spans text[],
    gone_pages text[],
    cleared_pages text[],
    touched_pages text[],
    gone_entries text[],
    gone_sums text[],
    gone_msgs text[]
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
                cleared_pages, touched_pages, gone_entries, gone_sums, gone_msgs
            );
        END IF;
    END IF;
    RETURN talk.redact_tool_slice(
        payload, gone_lines, gone_spans, gone_pages,
        cleared_pages, gone_sums, gone_msgs, touched_pages, gone_entries
    );
END $$;
REVOKE ALL ON FUNCTION talk.redact_tool_payload(text, text[], text[], text[], text[], text[], text[], text[], text[]) FROM PUBLIC;

-- Scrub <lina-saved-result> previews created when an oversized open/search result was budgeted
-- before trimming, stripping both the preview text and the saved-file path hint.
CREATE FUNCTION talk.redact_saved_result(
    raw text,
    gone_lines text[],
    gone_spans text[],
    gone_pages text[],
    cleared_pages text[],
    touched_pages text[],
    gone_entries text[],
    gone_sums text[],
    gone_msgs text[],
    p_compiled_chars integer DEFAULT NULL,
    p_entry_starts integer[] DEFAULT NULL
) RETURNS text
    LANGUAGE plpgsql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    p_idx integer;
    h_end integer;
    header_part text;
    suffix text;
    body_part text;
    ref_val text;
    kind_val text;
    gone_direct_refs text[];
    t_idx integer;
    text_prefix text;
    text_body text;
    new_body text;
    saved_note text := 'LINA removed the saved copy because it contained forgotten content.';
    new_header text;
BEGIN
    IF raw IS NULL OR NOT starts_with(raw, E'<lina-saved-result>\n') THEN
        RETURN raw;
    END IF;
    p_idx := strpos(raw, E'\n\nPreview (first ');
    IF p_idx = 0 THEN
        RETURN raw;
    END IF;
    h_end := strpos(substr(raw, p_idx), E' chars):\n');
    IF h_end = 0 THEN
        RETURN raw;
    END IF;
    h_end := p_idx + h_end + length(E' chars):\n') - 1;
    header_part := substr(raw, 1, h_end - 1);
    IF right(raw, length(E'\n...\n</lina-saved-result>')) = E'\n...\n</lina-saved-result>' THEN
        suffix := E'\n...\n</lina-saved-result>';
    ELSIF right(raw, length(E'\n</lina-saved-result>')) = E'\n</lina-saved-result>' THEN
        suffix := E'\n</lina-saved-result>';
    ELSE
        RETURN raw;
    END IF;
    body_part := substr(raw, h_end, length(raw) - h_end - length(suffix) + 1);
    ref_val := substring(body_part FROM E'(?:^|\n)ref:\n([^\n]+)(?:\n|$)');
    kind_val := substring(body_part FROM E'(?:^|\n)kind:\n([^\n]+)(?:\n|$)');
    gone_direct_refs := gone_lines || gone_spans || gone_pages || gone_sums || gone_msgs;
    new_header := regexp_replace(header_part, E'LINA saved all of it to: [^\n]+(?:\n[^\n]+)?', saved_note);

    IF ref_val IS NOT NULL AND ref_val = ANY(gone_direct_refs) THEN
        IF body_part = 'This item was forgotten.' AND new_header = header_part THEN
            RETURN raw;
        END IF;
        RETURN new_header || 'This item was forgotten.' || E'\n</lina-saved-result>';
    END IF;
    IF kind_val = 'page' AND ref_val IS NOT NULL AND (
        ref_val = ANY(cleared_pages)
        OR ref_val = ANY(touched_pages)
        OR cardinality(gone_lines) > 0
    ) THEN
        IF starts_with(body_part, E'text:\n') THEN
            text_prefix := E'text:\n';
            text_body := substr(body_part, 7);
        ELSE
            t_idx := strpos(body_part, E'\ntext:\n');
            IF t_idx = 0 THEN
                RETURN raw;
            END IF;
            text_prefix := substr(body_part, 1, t_idx + 6);
            text_body := substr(body_part, t_idx + 7);
        END IF;
        new_body := talk.redact_page_text(
            text_body,
            gone_lines,
            ref_val = ANY(cleared_pages),
            CASE WHEN ref_val = ANY(touched_pages) THEN gone_entries ELSE '{}'::text[] END,
            p_compiled_chars,
            p_entry_starts
        );
        IF new_body IS DISTINCT FROM text_body THEN
            RETURN new_header || text_prefix || new_body || suffix;
        END IF;
        RETURN raw;
    END IF;
    IF ref_val IS NULL AND EXISTS (
        SELECT 1 FROM unnest(gone_direct_refs || cleared_pages) AS needle
        WHERE strpos(body_part, needle) > 0
    ) THEN
        IF body_part = 'This item was forgotten.' AND new_header = header_part THEN
            RETURN raw;
        END IF;
        RETURN new_header || 'This item was forgotten.' || E'\n</lina-saved-result>';
    END IF;
    RETURN raw;
END $$;
REVOKE ALL ON FUNCTION talk.redact_saved_result(text, text[], text[], text[], text[], text[], text[], text[], text[], integer, integer[]) FROM PUBLIC;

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
    gone_msgs text[]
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
                    cleared_pages, touched_pages, gone_entries, gone_sums, gone_msgs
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
                    cleared_pages, touched_pages, gone_entries, gone_sums, gone_msgs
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
            cleared_pages, touched_pages, gone_entries, gone_sums, gone_msgs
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
REVOKE ALL ON FUNCTION talk.redact_external_tool_msg(text, text[], text[], text[], text[], text[], text[], text[], text[]) FROM PUBLIC;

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
    p_compiled_chars integer DEFAULT NULL,
    p_entry_starts integer[] DEFAULT NULL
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
        RETURN talk.redact_saved_result(
            raw, gone_lines, gone_spans, gone_pages,
            cleared_pages, touched_pages, gone_entries, gone_sums, gone_msgs,
            p_compiled_chars, p_entry_starts
        );
    END IF;
    IF jsonb_typeof(doc) <> 'object' THEN
        RETURN raw;
    END IF;

    gone_refs := gone_lines || gone_spans || gone_pages || gone_sums || gone_msgs;
    gone_ext_refs := gone_refs || cleared_pages;

    IF doc ? 'ref' THEN
        ref := doc ->> 'ref';
        kind := doc ->> 'kind';
        IF ref = ANY(gone_msgs) THEN
            IF jsonb_typeof(doc -> 'text') = 'string' THEN
                inner_text := doc ->> 'text';
                inner_redacted := talk.redact_tool_payload(
                    inner_text, gone_lines, gone_spans, gone_pages,
                    cleared_pages, touched_pages, gone_entries, gone_sums, gone_msgs
                );
                IF inner_redacted IS DISTINCT FROM inner_text THEN
                    doc := jsonb_set(doc, '{text}', to_jsonb(inner_redacted), false);
                    changed := true;
                END IF;
            END IF;
            IF jsonb_typeof(doc -> 'external') = 'string' THEN
                new_ext := talk.redact_external_tool_msg(
                    doc ->> 'external', gone_lines, gone_spans, gone_pages,
                    cleared_pages, touched_pages, gone_entries, gone_sums, gone_msgs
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
                    CASE WHEN ref = ANY(touched_pages) THEN gone_entries ELSE '{}'::text[] END,
                    p_compiled_chars,
                    p_entry_starts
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
REVOKE ALL ON FUNCTION talk.redact_tool_json(text, text[], text[], text[], text[], text[], text[], text[], text[], integer, integer[]) FROM PUBLIC;

-- Compute exact 1-based [start, end, repl] spans inside raw JSON tool content so edits keep
-- compact formatting/key order intact and reopened open msg: slices clip strictly by provenance.
CREATE FUNCTION talk.collect_redaction_spans(
    raw text,
    gone_lines text[],
    gone_spans text[],
    gone_pages text[],
    cleared_pages text[],
    touched_pages text[],
    gone_entries text[],
    gone_sums text[],
    gone_msgs text[],
    orig_map jsonb,
    p_compiled_chars integer DEFAULT NULL,
    p_entry_starts integer[] DEFAULT NULL,
    p_slice_bounds jsonb DEFAULT NULL
) RETURNS jsonb
    LANGUAGE plpgsql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    doc jsonb;
    gone_direct_refs text[];
    gone_ext_refs text[];
    spans jsonb := '[]'::jsonb;
    ref text;
    kind text;
    val_span integer[];
    plain text;
    enc_plain text;
    ext_spans jsonb;
    mapped jsonb;
    orig_entry jsonb;
    next_off integer;
    sb_start integer;
    sb_end integer;
    lines text[];
    ln text;
    ln_off integer := 1;
    in_item boolean := false;
    q_starts integer[] := '{}';
    q_lens integer[] := '{}';
    b_starts integer[] := '{}';
    q_lines text[] := '{}';
    q_pos integer := 1;
    quoted_raw text;
    clipped jsonb;
    elem jsonb;
    cs integer;
    ce integer;
    bs integer;
    be integer;
    k integer;
    p_len integer;
    item_ok boolean := true;
    raw_body text;
    entry_base_off integer;
    comp_chars integer;
    enc_comp text;
    dec_pos integer := 0;
    is_real_entry boolean := true;
    seg_row record;
    seg text;
    seg_off integer;
    last_nonblank_end integer;
    prev_sep_len integer := 0;
    in_lines boolean := false;
    prefix_end integer;
    prefix_json text;
    prefix_plain text;
    entry_start integer;
    entry_end integer;
    in_gone boolean := false;
    gone_rems text[] := '{}';
    next_rems text[];
    seg_plain text;
    body_plain text;
    line_ref text;
    rest text;
    cur_pos integer := 1;
    obj_text text;
    obj_pos integer;
    obj_start integer;
    obj jsonb;
BEGIN
    doc := talk.try_jsonb(raw);
    IF doc IS NULL OR jsonb_typeof(doc) <> 'object' THEN
        RETURN NULL;
    END IF;
    gone_direct_refs := gone_lines || gone_spans || gone_pages || gone_sums;
    gone_ext_refs := gone_direct_refs || gone_msgs || cleared_pages;

    IF doc ? 'ref' THEN
        ref := doc ->> 'ref';
        kind := doc ->> 'kind';
        IF ref = ANY(gone_msgs) THEN
            IF orig_map IS NULL OR NOT (orig_map ? ref) THEN
                RETURN NULL;
            END IF;
            orig_entry := orig_map -> ref;
            next_off := CASE WHEN jsonb_typeof(doc -> 'next') = 'number' THEN (doc ->> 'next')::integer ELSE NULL END;

            IF jsonb_typeof(doc -> 'text') = 'string' THEN
                plain := doc ->> 'text';
                val_span := talk.json_string_val_span(raw, 1, 'text');
                IF val_span IS NULL THEN
                    RETURN NULL;
                END IF;
                enc_plain := substr(to_jsonb(plain)::text, 2, length(to_jsonb(plain)::text) - 2);
                IF substr(raw, val_span[1], val_span[2] - val_span[1]) <> enc_plain THEN
                    RETURN NULL;
                END IF;
                sb_start := CASE WHEN jsonb_typeof(p_slice_bounds #> '{text,0}') = 'number'
                                 THEN (p_slice_bounds #>> '{text,0}')::integer ELSE NULL END;
                sb_end := CASE WHEN jsonb_typeof(p_slice_bounds #> '{text,1}') = 'number'
                               THEN (p_slice_bounds #>> '{text,1}')::integer ELSE NULL END;
                clipped := talk.clip_spans_to_slice(orig_entry ->> 'before', orig_entry -> 'spans', plain, next_off, sb_start, sb_end);
                IF clipped IS NULL THEN
                    RETURN NULL;
                END IF;
                spans := spans || talk.json_encode_span_map(plain, clipped, val_span[1]);
            END IF;

            IF jsonb_typeof(doc -> 'external') = 'string' THEN
                plain := doc ->> 'external';
                val_span := talk.json_string_val_span(raw, 1, 'external');
                IF val_span IS NULL THEN
                    RETURN NULL;
                END IF;
                enc_plain := substr(to_jsonb(plain)::text, 2, length(to_jsonb(plain)::text) - 2);
                IF substr(raw, val_span[1], val_span[2] - val_span[1]) <> enc_plain THEN
                    RETURN NULL;
                END IF;
                sb_start := CASE WHEN jsonb_typeof(p_slice_bounds #> '{external,0}') = 'number'
                                 THEN (p_slice_bounds #>> '{external,0}')::integer ELSE NULL END;
                sb_end := CASE WHEN jsonb_typeof(p_slice_bounds #> '{external,1}') = 'number'
                               THEN (p_slice_bounds #>> '{external,1}')::integer ELSE NULL END;
                ext_spans := '[]'::jsonb;
                lines := string_to_array(plain, E'\n');
                FOREACH ln IN ARRAY lines LOOP
                    IF ln ~ '^\[[0-9]+\] source: .* \| date: .* \| from: ' THEN
                        IF in_item AND cardinality(q_lines) > 0 THEN
                            quoted_raw := array_to_string(q_lines, E'\n');
                            clipped := talk.clip_external_slice(orig_entry ->> 'before', orig_entry -> 'spans', quoted_raw, next_off, sb_start, sb_end);
                            IF clipped IS NULL THEN
                                item_ok := false;
                            ELSE
                                FOR elem IN SELECT value FROM jsonb_array_elements(clipped) LOOP
                                    cs := (elem ->> 0)::integer;
                                    ce := (elem ->> 1)::integer;
                                    bs := NULL; be := NULL;
                                    FOR k IN 1..cardinality(q_starts) LOOP
                                        IF bs IS NULL AND cs <= q_starts[k] + q_lens[k] THEN
                                            bs := b_starts[k] + (cs - q_starts[k]);
                                        END IF;
                                        IF ce <= q_starts[k] + q_lens[k] THEN
                                            be := b_starts[k] + (ce - q_starts[k]);
                                            EXIT;
                                        END IF;
                                    END LOOP;
                                    IF bs IS NULL THEN
                                        bs := b_starts[cardinality(b_starts)] + q_lens[cardinality(q_lens)];
                                    END IF;
                                    IF be IS NULL THEN
                                        be := b_starts[cardinality(b_starts)] + q_lens[cardinality(q_lens)];
                                    END IF;
                                    ext_spans := ext_spans || jsonb_build_array(jsonb_build_array(bs, be, elem ->> 2));
                                END LOOP;
                            END IF;
                        END IF;
                        in_item := true;
                        q_starts := '{}'; q_lens := '{}'; b_starts := '{}'; q_lines := '{}'; q_pos := 1;
                    ELSIF in_item AND starts_with(ln, '>') THEN
                        p_len := CASE WHEN starts_with(ln, '> ') THEN 2 ELSE 1 END;
                        q_lines := array_append(q_lines, substr(ln, p_len + 1));
                        q_starts := array_append(q_starts, q_pos);
                        q_lens := array_append(q_lens, length(ln) - p_len);
                        b_starts := array_append(b_starts, ln_off + p_len);
                        q_pos := q_pos + (length(ln) - p_len) + 1;
                    ELSE
                        IF in_item AND cardinality(q_lines) > 0 THEN
                            quoted_raw := array_to_string(q_lines, E'\n');
                            clipped := talk.clip_external_slice(orig_entry ->> 'before', orig_entry -> 'spans', quoted_raw, next_off, sb_start, sb_end);
                            IF clipped IS NULL THEN
                                item_ok := false;
                            ELSE
                                FOR elem IN SELECT value FROM jsonb_array_elements(clipped) LOOP
                                    cs := (elem ->> 0)::integer;
                                    ce := (elem ->> 1)::integer;
                                    bs := NULL; be := NULL;
                                    FOR k IN 1..cardinality(q_starts) LOOP
                                        IF bs IS NULL AND cs <= q_starts[k] + q_lens[k] THEN
                                            bs := b_starts[k] + (cs - q_starts[k]);
                                        END IF;
                                        IF ce <= q_starts[k] + q_lens[k] THEN
                                            be := b_starts[k] + (ce - q_starts[k]);
                                            EXIT;
                                        END IF;
                                    END LOOP;
                                    IF bs IS NULL THEN
                                        bs := b_starts[cardinality(b_starts)] + q_lens[cardinality(q_lens)];
                                    END IF;
                                    IF be IS NULL THEN
                                        be := b_starts[cardinality(b_starts)] + q_lens[cardinality(q_lens)];
                                    END IF;
                                    ext_spans := ext_spans || jsonb_build_array(jsonb_build_array(bs, be, elem ->> 2));
                                END LOOP;
                            END IF;
                        END IF;
                        in_item := false;
                        q_starts := '{}'; q_lens := '{}'; b_starts := '{}'; q_lines := '{}'; q_pos := 1;
                    END IF;
                    ln_off := ln_off + length(ln) + 1;
                END LOOP;
                IF in_item AND cardinality(q_lines) > 0 THEN
                    quoted_raw := array_to_string(q_lines, E'\n');
                    clipped := talk.clip_external_slice(orig_entry ->> 'before', orig_entry -> 'spans', quoted_raw, next_off, sb_start, sb_end);
                    IF clipped IS NULL THEN
                        item_ok := false;
                    ELSE
                        FOR elem IN SELECT value FROM jsonb_array_elements(clipped) LOOP
                            cs := (elem ->> 0)::integer;
                            ce := (elem ->> 1)::integer;
                            bs := NULL; be := NULL;
                            FOR k IN 1..cardinality(q_starts) LOOP
                                IF bs IS NULL AND cs <= q_starts[k] + q_lens[k] THEN
                                    bs := b_starts[k] + (cs - q_starts[k]);
                                END IF;
                                IF ce <= q_starts[k] + q_lens[k] THEN
                                    be := b_starts[k] + (ce - q_starts[k]);
                                    EXIT;
                                END IF;
                            END LOOP;
                            IF bs IS NULL THEN
                                bs := b_starts[cardinality(b_starts)] + q_lens[cardinality(q_lens)];
                            END IF;
                            IF be IS NULL THEN
                                be := b_starts[cardinality(b_starts)] + q_lens[cardinality(q_lens)];
                            END IF;
                            ext_spans := ext_spans || jsonb_build_array(jsonb_build_array(bs, be, elem ->> 2));
                        END LOOP;
                    END IF;
                END IF;
                IF NOT item_ok THEN
                    RETURN NULL;
                END IF;
                spans := spans || talk.json_encode_span_map(plain, ext_spans, val_span[1]);
            END IF;
            RETURN spans;
        END IF;

        IF ref = ANY(gone_direct_refs) THEN
            IF jsonb_typeof(doc -> 'text') = 'string' AND doc ->> 'text' <> 'This item was forgotten.' THEN
                val_span := talk.json_string_val_span(raw, 1, 'text');
                IF val_span IS NULL THEN
                    RETURN NULL;
                END IF;
                spans := spans || jsonb_build_array(jsonb_build_array(val_span[1], val_span[2], 'This item was forgotten.'));
            END IF;
            IF jsonb_typeof(doc -> 'external') = 'string' THEN
                plain := doc ->> 'external';
                val_span := talk.json_string_val_span(raw, 1, 'external');
                IF val_span IS NULL THEN
                    RETURN NULL;
                END IF;
                enc_plain := substr(to_jsonb(plain)::text, 2, length(to_jsonb(plain)::text) - 2);
                IF substr(raw, val_span[1], val_span[2] - val_span[1]) <> enc_plain THEN
                    RETURN NULL;
                END IF;
                ext_spans := talk.external_block_spans(plain, gone_ext_refs, gone_pages, gone_spans);
                spans := spans || talk.json_encode_span_map(plain, ext_spans, val_span[1]);
            END IF;
            IF kind = 'line' AND (doc ->> 'replaced_by') = ANY(gone_lines)
                AND jsonb_typeof(doc -> 'now') = 'string'
                AND doc ->> 'now' <> 'This item was forgotten.'
            THEN
                val_span := talk.json_string_val_span(raw, 1, 'now');
                IF val_span IS NULL THEN
                    RETURN NULL;
                END IF;
                spans := spans || jsonb_build_array(jsonb_build_array(val_span[1], val_span[2], 'This item was forgotten.'));
            END IF;
            RETURN spans;
        END IF;

        IF kind = 'line' AND (doc ->> 'replaced_by') = ANY(gone_lines)
            AND jsonb_typeof(doc -> 'now') = 'string'
            AND doc ->> 'now' <> 'This item was forgotten.'
        THEN
            val_span := talk.json_string_val_span(raw, 1, 'now');
            IF val_span IS NULL THEN
                RETURN NULL;
            END IF;
            spans := spans || jsonb_build_array(jsonb_build_array(val_span[1], val_span[2], 'This item was forgotten.'));
        END IF;
        IF kind = 'page' AND jsonb_typeof(doc -> 'text') = 'string'
            AND (ref = ANY(cleared_pages) OR ref = ANY(touched_pages) OR cardinality(gone_lines) > 0)
        THEN
            val_span := talk.json_string_val_span(raw, 1, 'text');
            IF val_span IS NULL THEN
                RETURN NULL;
            END IF;
            raw_body := substr(raw, val_span[1], val_span[2] - val_span[1]);
            IF p_compiled_chars IS NOT NULL THEN
                plain := doc ->> 'text';
                comp_chars := greatest(0, least(p_compiled_chars, length(plain)));
                IF comp_chars > 0 THEN
                    prefix_plain := substr(plain, 1, comp_chars);
                    enc_comp := substr(to_jsonb(prefix_plain)::text, 2, length(to_jsonb(prefix_plain)::text) - 2);
                    IF substr(raw_body, 1, length(enc_comp)) <> enc_comp THEN
                        RETURN NULL;
                    END IF;
                    IF btrim(prefix_plain) <> '' AND prefix_plain <> 'This item was forgotten.' AND (
                        ref = ANY(cleared_pages)
                        OR (ref = ANY(touched_pages) AND EXISTS (
                            SELECT 1 FROM unnest(coalesce(gone_entries, '{}')) AS g
                            WHERE strpos(g, prefix_plain) > 0
                        ))
                    ) THEN
                        spans := spans || jsonb_build_array(
                            jsonb_build_array(val_span[1], val_span[1] + length(enc_comp), 'This item was forgotten.')
                        );
                    END IF;
                    raw_body := substr(raw_body, length(enc_comp) + 1);
                    entry_base_off := val_span[1] + length(enc_comp);
                    dec_pos := comp_chars;
                ELSE
                    entry_base_off := val_span[1];
                END IF;
                in_lines := true;
            ELSE
                entry_base_off := val_span[1];
            END IF;
            last_nonblank_end := NULL;
            prev_sep_len := 0;
            FOR seg_row IN SELECT s.seg, s.seg_start, s.sep FROM talk.split_json_newlines(raw_body) AS s LOOP
                seg := seg_row.seg;
                seg_off := entry_base_off + seg_row.seg_start - 1;
                IF p_entry_starts IS NOT NULL THEN
                    seg_plain := coalesce(talk.try_jsonb('"' || seg || '"') #>> '{}', seg);
                    is_real_entry := (dec_pos = ANY(p_entry_starts));
                    dec_pos := dec_pos + length(seg_plain) + CASE WHEN seg_row.sep <> '' THEN 1 ELSE 0 END;
                ELSE
                    is_real_entry := true;
                END IF;
                IF NOT in_lines THEN
                    IF is_real_entry AND seg ~ '^\[line:[0-9]+\] ' THEN
                        in_lines := true;
                        IF seg_off > val_span[1] THEN
                            prefix_end := seg_off - prev_sep_len;
                            prefix_json := substr(raw, val_span[1], prefix_end - val_span[1]);
                            prefix_plain := coalesce(talk.try_jsonb('"' || prefix_json || '"') #>> '{}', prefix_json);
                            IF btrim(prefix_plain) <> '' AND (
                                ref = ANY(cleared_pages)
                                OR (ref = ANY(touched_pages) AND EXISTS (
                                    SELECT 1 FROM unnest(coalesce(gone_entries, '{}')) AS g
                                    WHERE right(g, length(prefix_plain)) = prefix_plain
                                ))
                            ) THEN
                                spans := spans || jsonb_build_array(
                                    jsonb_build_array(val_span[1], coalesce(last_nonblank_end, prefix_end), 'This item was forgotten.')
                                );
                            END IF;
                        END IF;
                    ELSE
                        IF seg <> '' THEN
                            last_nonblank_end := seg_off + length(seg);
                        END IF;
                        prev_sep_len := length(seg_row.sep);
                        CONTINUE;
                    END IF;
                END IF;
                IF in_gone AND cardinality(gone_rems) > 0 THEN
                    seg_plain := coalesce(talk.try_jsonb('"' || seg || '"') #>> '{}', seg);
                    next_rems := talk.advance_entry_continuations(gone_rems, seg_plain, seg_row.sep = '');
                    IF cardinality(next_rems) > 0 THEN
                        gone_rems := next_rems;
                        entry_end := seg_off + length(seg);
                        prev_sep_len := length(seg_row.sep);
                        CONTINUE;
                    END IF;
                    gone_rems := '{}';
                END IF;
                IF is_real_entry AND seg ~ '^\[line:[0-9]+\] ' THEN
                    IF in_gone THEN
                        spans := spans || jsonb_build_array(
                            jsonb_build_array(entry_start, entry_end, 'This item was forgotten.')
                        );
                        in_gone := false;
                    END IF;
                    line_ref := substring(seg FROM '^\[(line:[0-9]+)\] ');
                    IF line_ref = ANY(gone_lines) THEN
                        entry_start := seg_off + length('[' || line_ref || '] ');
                        entry_end := seg_off + length(seg);
                        in_gone := true;
                        IF p_entry_starts IS NULL THEN
                            seg_plain := coalesce(talk.try_jsonb('"' || seg || '"') #>> '{}', seg);
                            body_plain := substr(seg_plain, length('[' || line_ref || '] ') + 1);
                            gone_rems := talk.start_entry_continuations(gone_entries, line_ref, body_plain, seg_row.sep = '');
                        ELSE
                            gone_rems := '{}';
                        END IF;
                    END IF;
                ELSIF in_gone THEN
                    entry_end := seg_off + length(seg);
                END IF;
                prev_sep_len := length(seg_row.sep);
            END LOOP;
            IF in_gone THEN
                spans := spans || jsonb_build_array(
                    jsonb_build_array(entry_start, entry_end, 'This item was forgotten.')
                );
            ELSIF NOT in_lines AND raw_body <> '' THEN
                prefix_plain := coalesce(talk.try_jsonb('"' || raw_body || '"') #>> '{}', raw_body);
                IF btrim(prefix_plain) <> '' AND prefix_plain <> 'This item was forgotten.' AND (
                    ref = ANY(cleared_pages)
                    OR (ref = ANY(touched_pages) AND EXISTS (
                        SELECT 1 FROM unnest(coalesce(gone_entries, '{}')) AS g
                        WHERE strpos(g, prefix_plain) > 0
                    ))
                ) THEN
                    spans := spans || jsonb_build_array(
                        jsonb_build_array(val_span[1], val_span[2], 'This item was forgotten.')
                    );
                END IF;
            END IF;
        END IF;
        RETURN spans;
    END IF;

    IF jsonb_typeof(doc -> 'hits') = 'array' THEN
        rest := raw;
        LOOP
            obj_text := substring(rest FROM '(\{(?:[^{}"]|"(?:\\.|[^"\\])*")*\})');
            EXIT WHEN obj_text IS NULL;
            obj_pos := strpos(rest, obj_text);
            obj_start := cur_pos + obj_pos - 1;
            rest := substr(rest, obj_pos + length(obj_text));
            cur_pos := cur_pos + obj_pos + length(obj_text) - 1;
            obj := talk.try_jsonb(obj_text);
            IF obj IS NOT NULL AND jsonb_typeof(obj) = 'object'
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
                val_span := talk.json_string_val_span(raw, obj_start, 'excerpt');
                IF val_span IS NOT NULL AND val_span[2] <= obj_start + length(obj_text) THEN
                    spans := spans || jsonb_build_array(
                        jsonb_build_array(val_span[1], val_span[2], 'This item was forgotten.')
                    );
                ELSE
                    RETURN NULL;
                END IF;
            END IF;
        END LOOP;
    END IF;
    IF jsonb_typeof(doc -> 'external') = 'string' THEN
        plain := doc ->> 'external';
        val_span := talk.json_string_val_span(raw, 1, 'external');
        IF val_span IS NULL THEN
            RETURN NULL;
        END IF;
        enc_plain := substr(to_jsonb(plain)::text, 2, length(to_jsonb(plain)::text) - 2);
        IF substr(raw, val_span[1], val_span[2] - val_span[1]) <> enc_plain THEN
            RETURN NULL;
        END IF;
        ext_spans := talk.external_block_spans(plain, gone_ext_refs, gone_pages, gone_spans);
        spans := spans || talk.json_encode_span_map(plain, ext_spans, val_span[1]);
    END IF;
    RETURN spans;
END $$;
REVOKE ALL ON FUNCTION talk.collect_redaction_spans(text, text[], text[], text[], text[], text[], text[], text[], text[], jsonb, integer, integer[], jsonb) FROM PUBLIC;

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
    orig_map jsonb := '{}'::jsonb;
    orig_contents jsonb := '{}'::jsonb;
    orig_bounds jsonb := '{}'::jsonb;
    update_bounds jsonb := '{}'::jsonb;
    orig_slice_bounds jsonb := '{}'::jsonb;
    update_slice_bounds jsonb := '{}'::jsonb;
    msg_slice_bounds jsonb;
    shifted_slice jsonb;
    base_doc jsonb;
    sbound_key text;
    sbound_val jsonb;
    conv_seqs jsonb := '{}'::jsonb;
    touched_msgs jsonb := '{}'::jsonb;
    conv_key text;
    conv_min_seq bigint;
    tmsg jsonb;
    tmsg_key text;
    tmsg_base text;
    tmsg_new text;
    tmsg_call_id text;
    tmsg_tool_name text;
    tmsg_bound jsonb;
    tmsg_comp integer;
    tmsg_starts integer[];
    bound_obj jsonb;
    bound_compiled_chars integer;
    bound_entry_starts integer[];
    shifted_bounds jsonb;
    new_comp_chars integer;
    bound_val jsonb;
    msg_id_key text;
    base_content text;
    needles text[];
    cand_ids bigint[];
    cand_id bigint;
    new_sums text[];
    new_msgs text[];
    new_orig jsonb;
    msg_spans jsonb;
    sl_spans jsonb;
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
        new_orig := '{}'::jsonb;

        SELECT coalesce(array_agg(m.message_id ORDER BY m.message_id), '{}') INTO cand_ids
        FROM talk.messages AS m
        WHERE m.role = 'tool'
            AND m.tool_name IN ('search', 'open')
            AND m.forgotten_at IS NULL
            AND EXISTS (
                SELECT 1 FROM unnest(needles) AS needle
                WHERE strpos(m.content, needle) > 0
            );

        -- Serialize non-empty scrubs before locking any row so cross-pass summary/msg propagation
        -- cannot invert message locks across concurrent forgets, while target-free forgets still
        -- run concurrently (e.g. out-of-order shared_forget_marks commits).
        IF cardinality(cand_ids) > 0 THEN
            PERFORM pg_advisory_xact_lock(hashtextextended('talk.forget_quoted_results', 0));
        END IF;

        -- Pre-lock every candidate tool message in ascending message_id order before touching any
        -- message or conversation row so concurrent forgets on different targets cannot deadlock.
        PERFORM m.message_id
        FROM talk.messages AS m
        WHERE m.message_id = ANY(cand_ids)
            AND m.role = 'tool'
            AND m.tool_name IN ('search', 'open')
            AND m.forgotten_at IS NULL
        ORDER BY m.message_id
        FOR UPDATE OF m;

        FOREACH cand_id IN ARRAY cand_ids LOOP
            SELECT m.message_id, m.uid, m.content, m.conversation_id AS msg_conversation_id,
                   m.turn_id AS msg_turn_id, m.tool_call_id, m.tool_name, t.turn_id, t.conversation_id, t.seq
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

            msg_id_key := msg_row.message_id::text;
            base_content := CASE WHEN orig_contents ? msg_id_key THEN orig_contents ->> msg_id_key ELSE msg_row.content END;
            IF orig_bounds ? msg_id_key THEN
                bound_obj := orig_bounds -> msg_id_key;
                bound_compiled_chars := CASE WHEN jsonb_typeof(bound_obj -> 'compiled_chars') = 'number'
                                             THEN (bound_obj ->> 'compiled_chars')::integer ELSE NULL END;
                bound_entry_starts := CASE WHEN jsonb_typeof(bound_obj -> 'entry_starts') = 'array'
                                           THEN ARRAY(SELECT x::integer FROM jsonb_array_elements_text(bound_obj -> 'entry_starts') AS x)
                                           ELSE NULL END;
            ELSIF msg_row.tool_name = 'open' AND msg_row.msg_turn_id IS NOT NULL AND msg_row.tool_call_id IS NOT NULL THEN
                SELECT b.compiled_chars, b.entry_starts INTO bound_compiled_chars, bound_entry_starts
                FROM talk.page_open_bounds AS b
                WHERE b.conversation_id = msg_row.msg_conversation_id
                    AND b.turn_id = msg_row.msg_turn_id
                    AND b.call_id = msg_row.tool_call_id;
                IF NOT FOUND THEN
                    bound_compiled_chars := NULL;
                    bound_entry_starts := NULL;
                END IF;
                orig_bounds := jsonb_set(
                    orig_bounds,
                    ARRAY[msg_id_key],
                    jsonb_build_object(
                        'compiled_chars', bound_compiled_chars,
                        'entry_starts', CASE WHEN bound_entry_starts IS NULL THEN NULL::jsonb ELSE to_jsonb(bound_entry_starts) END
                    ),
                    true
                );
            ELSE
                bound_compiled_chars := NULL;
                bound_entry_starts := NULL;
            END IF;

            IF orig_slice_bounds ? msg_id_key THEN
                msg_slice_bounds := orig_slice_bounds -> msg_id_key;
            ELSIF msg_row.tool_name = 'open' THEN
                SELECT coalesce(jsonb_object_agg(sb.field, jsonb_build_array(sb.slice_start, sb.slice_end)), '{}'::jsonb)
                INTO msg_slice_bounds
                FROM talk.msg_slice_bounds AS sb
                WHERE sb.message_id = msg_row.message_id;
                orig_slice_bounds := jsonb_set(orig_slice_bounds, ARRAY[msg_id_key], msg_slice_bounds, true);
            ELSE
                msg_slice_bounds := '{}'::jsonb;
            END IF;

            msg_spans := talk.collect_redaction_spans(
                base_content, gone_lines, gone_spans, gone_pages,
                cleared_pages, touched_pages, gone_entries, gone_sums, gone_msgs, orig_map,
                bound_compiled_chars, bound_entry_starts, msg_slice_bounds
            );
            IF msg_spans IS NOT NULL THEN
                new_content := talk.apply_text_spans(base_content, msg_spans);
            ELSE
                new_content := talk.redact_tool_json(
                    base_content, gone_lines, gone_spans, gone_pages,
                    cleared_pages, touched_pages, gone_entries, gone_sums, gone_msgs,
                    bound_compiled_chars, bound_entry_starts
                );
            END IF;

            -- Persist shifted [slice_start, slice_end) even when this sibling slice did not overlap
            -- the edit, so a later forget still locates it inside the shortened or expanded source.
            IF msg_row.tool_name = 'open' THEN
                base_doc := talk.try_jsonb(base_content);
                IF base_doc IS NOT NULL AND jsonb_typeof(base_doc) = 'object'
                    AND (base_doc ->> 'ref') = ANY(gone_msgs)
                    AND orig_map ? (base_doc ->> 'ref')
                THEN
                    shifted_slice := talk.updated_msg_slice_bounds(
                        base_content, orig_map -> (base_doc ->> 'ref'), msg_slice_bounds
                    );
                    IF shifted_slice IS NOT NULL THEN
                        FOR sbound_key, sbound_val IN SELECT key, value FROM jsonb_each(shifted_slice) LOOP
                            update_slice_bounds := jsonb_set(
                                update_slice_bounds,
                                ARRAY[msg_id_key || ':' || sbound_key],
                                jsonb_build_object(
                                    'message_id', msg_row.message_id,
                                    'field', sbound_key,
                                    'slice_start', sbound_val -> 0,
                                    'slice_end', sbound_val -> 1
                                ),
                                true
                            );
                        END LOOP;
                    END IF;
                END IF;
            END IF;

            IF new_content IS NOT DISTINCT FROM msg_row.content THEN
                CONTINUE;
            END IF;

            IF bound_compiled_chars IS NOT NULL THEN
                IF msg_spans IS NOT NULL THEN
                    shifted_bounds := talk.shift_page_bounds(
                        base_content, msg_spans, bound_compiled_chars, bound_entry_starts
                    );
                    update_bounds := jsonb_set(
                        update_bounds,
                        ARRAY[msg_id_key],
                        jsonb_build_object(
                            'conv', msg_row.msg_conversation_id,
                            'turn', msg_row.msg_turn_id::text,
                            'call', msg_row.tool_call_id,
                            'compiled_chars', shifted_bounds -> 'compiled_chars',
                            'entry_starts', shifted_bounds -> 'entry_starts'
                        ),
                        true
                    );
                ELSE
                    new_comp_chars := bound_compiled_chars;
                    IF bound_compiled_chars > 0
                        AND starts_with(coalesce(talk.try_jsonb(new_content) ->> 'text', ''), 'This item was forgotten.')
                        AND substr(coalesce(talk.try_jsonb(base_content) ->> 'text', ''), 1, bound_compiled_chars) <> 'This item was forgotten.'
                    THEN
                        new_comp_chars := length('This item was forgotten.');
                    END IF;
                    update_bounds := jsonb_set(
                        update_bounds,
                        ARRAY[msg_id_key],
                        jsonb_build_object(
                            'conv', msg_row.msg_conversation_id,
                            'turn', msg_row.msg_turn_id::text,
                            'call', msg_row.tool_call_id,
                            'compiled_chars', new_comp_chars,
                            'entry_starts', NULL::jsonb
                        ),
                        true
                    );
                END IF;
            END IF;

            IF NOT (orig_contents ? msg_id_key) THEN
                orig_contents := jsonb_set(orig_contents, ARRAY[msg_id_key], to_jsonb(msg_row.content), true);
            END IF;

            IF msg_spans IS NOT NULL AND jsonb_array_length(msg_spans) > 0 THEN
                new_orig := jsonb_set(
                    new_orig,
                    ARRAY['msg:' || msg_row.uid],
                    jsonb_build_object('before', base_content, 'spans', msg_spans),
                    true
                );
            END IF;

            UPDATE talk.messages
            SET content = new_content,
                content_sha256 = encode(sha256(convert_to(new_content, 'UTF8')), 'hex')
            WHERE message_id = msg_row.message_id;

            -- Requeue every content revision so copies pick up cumulative spans from later passes.
            IF NOT (('msg:' || msg_row.uid) = ANY(new_msgs)) THEN
                new_msgs := array_append(new_msgs, 'msg:' || msg_row.uid);
            END IF;

            IF msg_row.turn_id IS NULL THEN
                CONTINUE;
            END IF;

            -- Defer conversation and session_lines writes until all message locks across all passes
            -- are held, then apply them in ascending conversation_id order to prevent lock cycles.
            conv_key := msg_row.conversation_id::text;
            IF conv_seqs ? conv_key THEN
                conv_seqs := jsonb_set(
                    conv_seqs,
                    ARRAY[conv_key],
                    to_jsonb(least((conv_seqs ->> conv_key)::bigint, msg_row.seq::bigint)),
                    true
                );
            ELSE
                conv_seqs := jsonb_set(conv_seqs, ARRAY[conv_key], to_jsonb(msg_row.seq::bigint), true);
            END IF;

            touched_msgs := jsonb_set(
                touched_msgs,
                ARRAY[msg_id_key],
                jsonb_build_object(
                    'id', msg_row.message_id,
                    'conv', conv_key,
                    'call_id', msg_row.tool_call_id,
                    'tool_name', msg_row.tool_name,
                    'new_content', new_content
                ),
                true
            );

            SELECT coalesce(array_agg('sum:' || id), '{}') INTO withdrawn_sums
            FROM unnest(memory.withdraw_summaries_returning(msg_row.turn_id)) AS id;

            IF cardinality(withdrawn_sums) > 0 THEN
                new_sums := new_sums || ARRAY(
                    SELECT s FROM unnest(withdrawn_sums) AS s
                    WHERE NOT (s = ANY(gone_sums)) AND NOT (s = ANY(new_sums))
                );
            END IF;
        END LOOP;

        EXIT WHEN cardinality(new_sums) = 0 AND cardinality(new_msgs) = 0;
        gone_sums := gone_sums || new_sums;
        gone_msgs := gone_msgs || ARRAY(
            SELECT m FROM unnest(new_msgs) AS m WHERE NOT (m = ANY(gone_msgs))
        );
        orig_map := orig_map || new_orig;
        needles := new_sums || new_msgs;
    END LOOP;

    FOR conv_key, conv_min_seq IN
        SELECT key, value::bigint FROM jsonb_each_text(conv_seqs) ORDER BY key ASC
    LOOP
        UPDATE talk.conversations AS c
        SET summary = CASE WHEN c.after_turn IS NOT NULL AND conv_min_seq <= c.after_turn THEN NULL ELSE c.summary END,
            stale = true
        WHERE c.conversation_id = conv_key::uuid;

        IF EXISTS (
            SELECT 1 FROM talk.turns AS rt
            WHERE rt.conversation_id = conv_key::uuid AND rt.state = 'running'
        ) THEN
            DELETE FROM talk.session_lines AS sl
            WHERE sl.conversation_id = conv_key::uuid
                AND sl.line LIKE '%compaction%'
                AND talk.try_jsonb(sl.line) ->> 'type' = 'compaction';

            FOR tmsg IN
                SELECT value
                FROM jsonb_each(touched_msgs)
                WHERE value ->> 'conv' = conv_key
                    AND jsonb_typeof(value -> 'call_id') = 'string'
                    AND jsonb_typeof(value -> 'tool_name') = 'string'
                ORDER BY (value ->> 'id')::bigint ASC
            LOOP
                tmsg_key := tmsg ->> 'id';
                tmsg_base := orig_contents ->> tmsg_key;
                tmsg_new := tmsg ->> 'new_content';
                tmsg_call_id := tmsg ->> 'call_id';
                tmsg_tool_name := tmsg ->> 'tool_name';
                tmsg_bound := orig_bounds -> tmsg_key;
                tmsg_comp := CASE WHEN jsonb_typeof(tmsg_bound -> 'compiled_chars') = 'number'
                                  THEN (tmsg_bound ->> 'compiled_chars')::integer ELSE NULL END;
                tmsg_starts := CASE WHEN jsonb_typeof(tmsg_bound -> 'entry_starts') = 'array'
                                    THEN ARRAY(SELECT x::integer FROM jsonb_array_elements_text(tmsg_bound -> 'entry_starts') AS x)
                                    ELSE NULL END;

                FOR sl_row IN
                    SELECT sl.seq, sl.line
                    FROM talk.session_lines AS sl
                    WHERE sl.conversation_id = conv_key::uuid
                        AND sl.line LIKE '%toolResult%'
                        AND talk.try_jsonb(sl.line) ->> 'type' = 'message'
                        AND talk.try_jsonb(sl.line) #>> '{message,role}' = 'toolResult'
                        AND talk.try_jsonb(sl.line) #>> '{message,toolCallId}' = tmsg_call_id
                        AND talk.try_jsonb(sl.line) #>> '{message,toolName}' = tmsg_tool_name
                    ORDER BY sl.seq ASC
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
                    IF sl_text = tmsg_base THEN
                        sl_redacted := tmsg_new;
                    ELSE
                        sl_spans := talk.collect_redaction_spans(
                            sl_text, gone_lines, gone_spans, gone_pages,
                            cleared_pages, touched_pages, gone_entries, gone_sums, gone_msgs, orig_map,
                            tmsg_comp, tmsg_starts, orig_slice_bounds -> tmsg_key
                        );
                        IF sl_spans IS NOT NULL THEN
                            sl_redacted := talk.apply_text_spans(sl_text, sl_spans);
                        ELSE
                            sl_redacted := talk.redact_tool_json(
                                sl_text, gone_lines, gone_spans, gone_pages,
                                cleared_pages, touched_pages, gone_entries, gone_sums, gone_msgs,
                                tmsg_comp, tmsg_starts
                            );
                        END IF;
                    END IF;
                    IF sl_redacted IS DISTINCT FROM sl_text THEN
                        UPDATE talk.session_lines
                        SET line = (jsonb_set(
                            sl_doc,
                            '{message,content}',
                            jsonb_build_array(jsonb_build_object('type', 'text', 'text', sl_redacted)),
                            true
                        ) #- '{message,details}')::text
                        WHERE conversation_id = conv_key::uuid AND seq = sl_row.seq;
                    ELSIF talk.try_jsonb(sl_text) IS NULL AND sl_text <> tmsg_new THEN
                        UPDATE talk.session_lines
                        SET line = (jsonb_set(
                            sl_doc,
                            '{message,content}',
                            jsonb_build_array(jsonb_build_object('type', 'text', 'text', tmsg_new)),
                            true
                        ) #- '{message,details}')::text
                        WHERE conversation_id = conv_key::uuid AND seq = sl_row.seq;
                    END IF;
                END LOOP;
            END LOOP;
        ELSE
            DELETE FROM talk.session_lines AS sl
            WHERE sl.conversation_id = conv_key::uuid;
        END IF;
    END LOOP;

    FOR bound_val IN
        SELECT value FROM jsonb_each(update_bounds)
        ORDER BY value ->> 'conv', value ->> 'turn', value ->> 'call'
    LOOP
        UPDATE talk.page_open_bounds
        SET compiled_chars = (bound_val ->> 'compiled_chars')::integer,
            entry_starts = CASE WHEN jsonb_typeof(bound_val -> 'entry_starts') = 'array'
                                THEN ARRAY(SELECT x::integer FROM jsonb_array_elements_text(bound_val -> 'entry_starts') AS x)
                                ELSE NULL END
        WHERE conversation_id = bound_val ->> 'conv'
            AND turn_id = (bound_val ->> 'turn')::uuid
            AND call_id = bound_val ->> 'call';
    END LOOP;

    FOR sbound_val IN
        SELECT value FROM jsonb_each(update_slice_bounds)
        ORDER BY (value ->> 'message_id')::bigint ASC, value ->> 'field' ASC
    LOOP
        INSERT INTO talk.msg_slice_bounds (message_id, field, slice_start, slice_end)
        VALUES (
            (sbound_val ->> 'message_id')::bigint,
            sbound_val ->> 'field',
            (sbound_val ->> 'slice_start')::integer,
            (sbound_val ->> 'slice_end')::integer
        )
        ON CONFLICT (message_id, field) DO UPDATE
            SET slice_start = EXCLUDED.slice_start,
                slice_end = EXCLUDED.slice_end;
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
    IF row_line.agent_id = '*' OR (
        row_line.page_slug IS NOT NULL
        AND EXISTS (SELECT 1 FROM memory.pages AS p WHERE p.slug = row_line.page_slug AND p.agent_id = '*')
    ) THEN
        INSERT INTO memory.shared_forget_marks DEFAULT VALUES;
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

    IF row_src.agent_id = '*'
        OR EXISTS (SELECT 1 FROM memory.pages AS p WHERE p.slug = ANY(touched_pages) AND p.agent_id = '*')
        OR EXISTS (SELECT 1 FROM memory.lines AS l WHERE l.line_id = ANY(affected_lines) AND l.agent_id = '*')
    THEN
        INSERT INTO memory.shared_forget_marks DEFAULT VALUES;
    END IF;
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

    IF row_span.agent_id = '*'
        OR EXISTS (SELECT 1 FROM memory.pages AS p WHERE p.slug = ANY(touched_pages) AND p.agent_id = '*')
        OR EXISTS (SELECT 1 FROM memory.lines AS l WHERE l.line_id = ANY(affected_lines) AND l.agent_id = '*')
    THEN
        INSERT INTO memory.shared_forget_marks DEFAULT VALUES;
    END IF;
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

        IF prev_tomb.agent_id = '*' THEN
            INSERT INTO memory.shared_forget_marks DEFAULT VALUES;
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
    IF row_page.agent_id = '*' THEN
        INSERT INTO memory.shared_forget_marks DEFAULT VALUES;
    END IF;
    DELETE FROM memory.pages WHERE memory.pages.page_id = row_page.page_id;

    PERFORM talk.forget_quoted_results(affected_lines, '{}'::bigint[], ARRAY[row_page.slug], '{}'::text[]);

    RETURN QUERY SELECT 'forgotten'::text, row_page.page_id, row_page.path;
END $$;
