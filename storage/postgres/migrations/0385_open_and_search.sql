-- Two independent parts: what forgetting removes from an opened replaced line (lina#2322), and a distance limit for the
-- vector leg of memory.search (lina#2509).

-- Part 1.
-- An opened replaced line quotes in `now` the value that holds today, which can sit several corrections after its
-- immediate successor `replaced_by`; `current` names the line that text belongs to (lina#2322). Forgetting that line
-- scrubs `now` from earlier results, and forgetting a line between the two leaves it. Results stored before this have
-- no `current`: their `now` is the text of `replaced_by`.
-- Rollback: restore talk.redact_tool_json and talk.collect_redaction_spans from 0351_forget_quoted_results.sql. They do
-- not know `current`: forgetting a later line then leaves its text in the `now` of results stored since this migration.

CREATE OR REPLACE FUNCTION talk.redact_tool_json(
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
            IF kind = 'line' AND coalesce(doc ->> 'current', doc ->> 'replaced_by') = ANY(gone_lines)
                AND jsonb_typeof(doc -> 'now') = 'string'
                AND doc ->> 'now' <> 'This item was forgotten.'
            THEN
                doc := jsonb_set(doc, '{now}', to_jsonb('This item was forgotten.'::text), false);
                changed := true;
            END IF;
        ELSE
            IF kind = 'line' AND coalesce(doc ->> 'current', doc ->> 'replaced_by') = ANY(gone_lines)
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

CREATE OR REPLACE FUNCTION talk.collect_redaction_spans(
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
            IF kind = 'line' AND coalesce(doc ->> 'current', doc ->> 'replaced_by') = ANY(gone_lines)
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

        IF kind = 'line' AND coalesce(doc ->> 'current', doc ->> 'replaced_by') = ANY(gone_lines)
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

-- Part 2.
-- Drop unrelated text from the vector leg of memory.search for the calibrated embedding model (lina#2285).
-- Measured with its 2,048 values on Korean text: relevant 0.2757 to 0.7123, unrelated from 0.6909. The limit keeps every
-- relevant one. Rollback: restore memory.search from 0347.

CREATE OR REPLACE FUNCTION memory.search(terms text[], query_vector vector, model text, n integer)
    RETURNS TABLE (ref text, kind text, at timestamptz, grade text, text text, score double precision)
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp SET hnsw.iterative_scan = strict_order
BEGIN ATOMIC
    WITH wanted AS (
        SELECT array_agg(DISTINCT memory.term(word)) AS terms FROM unnest(terms) AS word WHERE memory.term(word) <> ''
    ), holders AS (
        SELECT public.lina_current_holders() AS list
    ), held AS (
        SELECT found.message_id, count(*) AS terms
        FROM wanted, holders, unnest(wanted.terms) AS term,
            LATERAL (SELECT m.message_id FROM talk.messages AS m
                     WHERE memory.grams(m.content) @> memory.grams(term)
                         AND m.role IS DISTINCT FROM 'tool' AND length(m.content) <= 20000
                         AND (m.agent_id = public.lina_current_agent() OR m.scope = 'agents')
                         AND m.holder = ANY (holders.list)
                         AND m.forgotten_at IS NULL
                         AND strpos(memory.fold(m.content), term) > 0
                     UNION ALL
                     SELECT m.message_id FROM talk.messages AS m
                     WHERE m.role IS DISTINCT FROM 'tool' AND length(m.content) > 20000
                         AND (m.agent_id = public.lina_current_agent() OR m.scope = 'agents')
                         AND m.holder = ANY (holders.list)
                         AND m.forgotten_at IS NULL
                         AND strpos(memory.fold(m.content), term) > 0) AS found
        GROUP BY found.message_id
    ), summed AS (
        SELECT found.summary_id, count(*) AS terms
        FROM wanted, holders, unnest(wanted.terms) AS term,
            LATERAL (SELECT s.summary_id FROM memory.summaries AS s
                     WHERE memory.grams(s.text) @> memory.grams(term)
                         AND s.agent_id = public.lina_current_agent()
                         AND s.holder = ANY (holders.list)
                         AND strpos(memory.fold(s.text), term) > 0) AS found
        GROUP BY found.summary_id
    ), lined AS (
        SELECT found.line_id, count(*) AS terms
        FROM wanted, holders, unnest(wanted.terms) AS term,
            LATERAL (SELECT l.line_id FROM memory.lines AS l
                     WHERE memory.grams(l.text) @> memory.grams(term)
                         AND l.agent_id IN ('*', public.lina_current_agent())
                         AND l.holder = ANY (holders.list)
                         AND l.state IN ('current', 'contested')
                         AND NOT EXISTS (SELECT 1 FROM memory.line_sources AS s
                                             JOIN talk.messages AS m USING (message_id)
                                         WHERE s.line_id = l.line_id AND m.forgotten_at IS NOT NULL)
                         AND strpos(memory.fold(l.text), term) > 0) AS found
        GROUP BY found.line_id
    ), paged AS (
        SELECT found.slug, count(*) AS terms
        FROM wanted, holders, unnest(wanted.terms) AS term,
            LATERAL (SELECT p.slug FROM memory.pages AS p
                     WHERE memory.grams(p.title || ' ' || p.compiled_truth) @> memory.grams(term)
                         AND p.agent_id IN ('*', public.lina_current_agent())
                         AND p.holder = ANY (holders.list)
                         AND strpos(memory.fold(p.title || ' ' || p.compiled_truth), term) > 0) AS found
        GROUP BY found.slug
    ), goaled AS (
        SELECT found.goal_id, count(*) AS terms
        FROM wanted, holders, unnest(wanted.terms) AS term,
            LATERAL (SELECT g.goal_id FROM goals.goals AS g
                     WHERE 'owner' = ANY (holders.list)
                         AND strpos(memory.fold(concat_ws(' ', g.title, g.direction, nullif(g.line, ''))), term) > 0)
                AS found
        GROUP BY found.goal_id
    ), todoed AS (
        SELECT found.todo_id, count(*) AS terms
        FROM wanted, holders, unnest(wanted.terms) AS term,
            LATERAL (SELECT t.todo_id FROM goals.todos AS t
                     WHERE 'owner' = ANY (holders.list)
                         AND strpos(memory.fold(concat_ws(' ', t.what, nullif(t.why, ''), nullif(t.line, ''),
                             nullif(t.note, ''), nullif(t.answer, ''))), term) > 0) AS found
        GROUP BY found.todo_id
    ), decided AS (
        SELECT found.decision_id, count(*) AS terms
        FROM wanted, holders, unnest(wanted.terms) AS term,
            LATERAL (SELECT d.decision_id FROM goals.decisions AS d
                     WHERE 'owner' = ANY (holders.list)
                         AND strpos(memory.fold(coalesce(d.sentence, d.data::text)), term) > 0) AS found
        GROUP BY found.decision_id
    ), hits AS (
        SELECT 'msg:' || m.uid AS ref, 'msg' AS kind, coalesce(m.ts, m.observed_at) AS at,
            coalesce(m.grade, 'external') AS grade, m.content AS body, held.terms, m.message_id AS id
        FROM held JOIN talk.messages AS m USING (message_id)
        UNION ALL
        SELECT 'sum:' || s.summary_id, 'sum', s.made_at, s.grade, s.text, summed.terms, s.summary_id
        FROM summed JOIN memory.summaries AS s USING (summary_id)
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
        FROM memory.embeddings AS e, holders
        WHERE public.vector_dims(search.query_vector) = 1024 AND e.model = search.model
            AND e.kind IN ('msg', 'sum', 'line', 'page')
            AND e.agent_id IN ('*', public.lina_current_agent())
            AND e.holder = ANY (holders.list)
            -- Before the limit: a replaced or ended line, or one whose source is forgotten, keeps its vector, and must
            -- not take a shown line's place.
            AND (e.kind <> 'line' OR EXISTS (
                SELECT 1 FROM memory.lines AS l
                WHERE l.line_id = e.item_id
                    AND l.holder = ANY (holders.list)
                    AND l.state IN ('current', 'contested')
                    AND NOT EXISTS (SELECT 1 FROM memory.line_sources AS s JOIN talk.messages AS m USING (message_id)
                                    WHERE s.line_id = l.line_id AND m.forgotten_at IS NOT NULL)))
        ORDER BY e.embedding <=> search.query_vector
        LIMIT 50
    ), near_2048 AS (
        SELECT e.kind, e.item_id, e.embedding <=> CASE WHEN public.vector_dims(search.query_vector) = 2048 THEN search.query_vector::public.halfvec(2048) END AS distance
        FROM memory.embeddings_2048 AS e, holders
        WHERE public.vector_dims(search.query_vector) = 2048 AND e.model = search.model
            AND e.kind IN ('msg', 'sum', 'line', 'page')
            AND e.agent_id IN ('*', public.lina_current_agent())
            AND e.holder = ANY (holders.list)
            -- Before the limit: a replaced or ended line, or one whose source is forgotten, keeps its vector, and must
            -- not take a shown line's place.
            AND (e.kind <> 'line' OR EXISTS (
                SELECT 1 FROM memory.lines AS l
                WHERE l.line_id = e.item_id
                    AND l.holder = ANY (holders.list)
                    AND l.state IN ('current', 'contested')
                    AND NOT EXISTS (SELECT 1 FROM memory.line_sources AS s JOIN talk.messages AS m USING (message_id)
                                    WHERE s.line_id = l.line_id AND m.forgotten_at IS NOT NULL)))
        ORDER BY e.embedding <=> CASE WHEN public.vector_dims(search.query_vector) = 2048 THEN search.query_vector::public.halfvec(2048) END
        LIMIT 50
    ), near AS (
        SELECT * FROM near_1024
        UNION ALL
        -- Text further than this from the query is unrelated for this model. Dropped before the legs are fused, so a text
        -- that only shares a word gains no second score and pushes no close text down. Other models are not calibrated.
        SELECT * FROM near_2048
        WHERE search.model !~ '(^|/)comsat-embed-ko-8b-preview$' OR near_2048.distance < 0.72
    ), meant AS (
        SELECT 'msg:' || m.uid AS ref, 'msg' AS kind, coalesce(m.ts, m.observed_at) AS at,
            coalesce(m.grade, 'external') AS grade, m.content AS body, near.distance
        FROM near, holders, talk.messages AS m
        WHERE near.kind = 'msg' AND m.message_id = near.item_id
            AND m.role IS DISTINCT FROM 'tool' AND (m.agent_id = public.lina_current_agent() OR m.scope = 'agents')
            AND m.holder = ANY (holders.list)
            AND m.forgotten_at IS NULL
        UNION ALL
        SELECT 'sum:' || s.summary_id, 'sum', s.made_at, s.grade, s.text, near.distance
        FROM near, holders, memory.summaries AS s
        WHERE near.kind = 'sum' AND s.summary_id = near.item_id
            AND s.agent_id = public.lina_current_agent()
            AND s.holder = ANY (holders.list)
        UNION ALL
        SELECT 'line:' || l.line_id, 'line', l.at::timestamp AT TIME ZONE 'UTC', l.grade, l.text, near.distance
        FROM near, holders, memory.lines AS l
        WHERE near.kind = 'line' AND l.line_id = near.item_id
            AND l.agent_id IN ('*', public.lina_current_agent())
            AND l.holder = ANY (holders.list)
        UNION ALL
        SELECT 'page:' || p.slug, 'page', p.compiled_at, 'agent', p.title || ' ' || p.compiled_truth, near.distance
        FROM near, holders, memory.pages AS p
        WHERE near.kind = 'page' AND p.page_id = near.item_id
            AND p.agent_id IN ('*', public.lina_current_agent())
            AND p.holder = ANY (holders.list)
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
