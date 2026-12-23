-- An opened replaced line quotes in `now` the value that holds today, which can sit several corrections after its
-- immediate successor `replaced_by`; `current` names the line that text belongs to (lina#2322). Forgetting that line
-- scrubs `now` from earlier results, and forgetting a line between the two leaves it. Results stored before this have
-- no `current`: their `now` is the text of `replaced_by`.
-- Rollback: restore talk.redact_tool_json and talk.collect_redaction_spans from 0351_forget_quoted_results.sql.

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
