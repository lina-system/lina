-- Forgetting a message, or a kept channel message, also clears it, its lines and its passages from earlier search and
-- open results. A learned finding leaves them when the forget removes it or it quotes the forgotten text (lina#2505).
-- Rollback: DROP TRIGGER forget_withdrawn_finding ON memory.findings; DROP TRIGGER forget_quoting_findings ON
--     memory.spans; DROP TRIGGER forget_quoting_findings ON memory.sources; DROP FUNCTION
--     memory.forget_withdrawn_finding(), memory.forget_quoting_findings(), memory.quotes(text, text); restore
--     memory.forget_channel from 0321_forget_source.sql, and memory.forget_message_results and talk.forget_quoted_results from 0381_forget_call_arguments.sql; then
--     DROP FUNCTION memory.source_quotes(bigint, bigint).

-- From 0381: p_gone_refs now also count for search and open results.
CREATE OR REPLACE FUNCTION talk.forget_quoted_results(
    p_line_ids bigint[],
    p_span_ids bigint[],
    p_page_slugs text[],
    p_cleared_pages text[],
    p_touched_pages text[] DEFAULT '{}',
    p_gone_entries text[] DEFAULT '{}',
    p_gone_refs text[] DEFAULT '{}',
    p_call_results bigint[] DEFAULT '{}'
) RETURNS void
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    keeping_tools constant text[] := talk.keeping_tools();
    gone_lines text[];
    gone_spans text[];
    gone_pages text[];
    cleared_pages text[];
    touched_pages text[];
    gone_entries text[];
    gone_refs text[];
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
    gone_refs := coalesce(p_gone_refs, '{}');
    -- A search or open result that names one loses its whole text, as one that names a withdrawn summary does.
    gone_sums := gone_refs;
    needles := gone_lines || gone_spans || gone_pages || cleared_pages || touched_pages || gone_refs;
    INSERT INTO talk.gone_lines (line_id)
    SELECT DISTINCT substr(ref, 6)::bigint FROM unnest(gone_lines || gone_refs) AS ref WHERE starts_with(ref, 'line:')
    ON CONFLICT DO NOTHING;
    IF cardinality(needles) = 0 AND cardinality(p_call_results) = 0 THEN
        RETURN;
    END IF;

    LOOP
        new_sums := '{}';
        new_msgs := '{}';
        new_orig := '{}'::jsonb;

        SELECT coalesce(array_agg(m.message_id ORDER BY m.message_id), '{}') INTO cand_ids
        FROM talk.messages AS m
        WHERE m.role = 'tool'
            AND (m.tool_name IN ('search', 'open', 'expand', 'ask') OR m.tool_name = ANY(keeping_tools))
            AND m.forgotten_at IS NULL
            AND (m.message_id = ANY(p_call_results) OR EXISTS (
                SELECT 1 FROM unnest(needles) AS needle
                WHERE strpos(m.content, needle) > 0
            ));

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
            AND (m.tool_name IN ('search', 'open', 'expand', 'ask') OR m.tool_name = ANY(keeping_tools))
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
                AND (m.tool_name IN ('search', 'open', 'expand', 'ask') OR m.tool_name = ANY(keeping_tools))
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

            IF msg_row.tool_name IN ('expand', 'ask') THEN
                -- One span over the whole result, so an open(msg:...) copy of it is cut by the same map.
                msg_spans := CASE
                    WHEN talk.result_rests_on(
                        base_content,
                        gone_lines || gone_spans || gone_pages || gone_sums || gone_msgs || gone_refs,
                        cleared_pages || touched_pages
                    ) THEN jsonb_build_array(
                        jsonb_build_array(1, length(base_content) + 1, 'This item was forgotten.')
                    )
                    ELSE '[]'::jsonb
                END;
            ELSIF msg_row.tool_name = ANY(keeping_tools) THEN
                msg_spans := CASE
                    WHEN msg_row.message_id = ANY(p_call_results)
                        OR talk.kept_refs(base_content) && (gone_lines || gone_refs)
                    THEN jsonb_build_array(jsonb_build_array(1, length(base_content) + 1, 'This item was forgotten.'))
                    ELSE '[]'::jsonb
                END;
            ELSE
                msg_spans := talk.collect_redaction_spans(
                    base_content, gone_lines, gone_spans, gone_pages,
                    cleared_pages, touched_pages, gone_entries, gone_sums, gone_msgs, orig_map,
                    bound_compiled_chars, bound_entry_starts, msg_slice_bounds
                );
            END IF;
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

            -- The call keeps its id and name, so the engine still finds the pair, and an empty object as arguments.
            IF msg_row.tool_name = ANY(keeping_tools) THEN
                UPDATE talk.messages AS made
                SET tool_calls = (
                    SELECT jsonb_agg(
                        CASE WHEN c.call ->> 'id' = msg_row.tool_call_id
                             THEN jsonb_set(c.call, '{function,arguments}', '"{}"') ELSE c.call END
                        ORDER BY c.n)
                    FROM jsonb_array_elements(made.tool_calls) WITH ORDINALITY AS c (call, n)
                )
                WHERE made.message_id = talk.calling_message(msg_row.message_id);
            END IF;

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
                    IF sl_text = tmsg_base OR tmsg_tool_name IN ('expand', 'ask') THEN
                        sl_redacted := tmsg_new;
                    ELSIF tmsg_tool_name = ANY(keeping_tools) THEN
                        sl_redacted := CASE WHEN talk.kept_refs(sl_text) && (gone_lines || gone_refs)
                                            THEN tmsg_new ELSE sl_text END;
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
                        IF tmsg_tool_name = ANY(keeping_tools) THEN
                            UPDATE talk.session_lines AS made
                            SET line = jsonb_set(made.line::jsonb, '{message,content}', (
                                SELECT jsonb_agg(
                                    -- Built anew: the engine's other fields of a call can repeat its arguments.
                                    CASE WHEN p.part ->> 'type' = 'toolCall' AND p.part ->> 'id' = tmsg_call_id
                                         THEN jsonb_build_object('type', 'toolCall', 'id', p.part -> 'id',
                                             'name', p.part -> 'name', 'arguments', '{}'::jsonb)
                                         ELSE p.part END
                                    ORDER BY p.n)
                                FROM jsonb_array_elements(made.line::jsonb #> '{message,content}') WITH ORDINALITY AS p (part, n)
                            ))::text
                            WHERE made.conversation_id = conv_key::uuid AND made.seq = (
                                SELECT max(sl.seq) FROM talk.session_lines AS sl
                                WHERE sl.conversation_id = conv_key::uuid AND sl.seq < sl_row.seq
                                    AND sl.line LIKE '%toolCall%'
                                    AND talk.try_jsonb(sl.line) #> '{message,content}'
                                        @> jsonb_build_array(jsonb_build_object('type', 'toolCall', 'id', tmsg_call_id))
                            );
                        END IF;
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

-- What earlier results may quote of a message, or of a kept channel message, in the arguments of
-- talk.forget_quoted_results.
CREATE FUNCTION memory.source_quotes(message bigint, channel_message bigint)
    RETURNS TABLE (lines bigint[], spans bigint[], cleared_pages text[], touched_pages text[], entries text[])
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    WITH passages AS (
        SELECT sp.span_id FROM memory.spans AS sp JOIN memory.sources AS s USING (source_id)
        WHERE s.message_id = message
    ), told AS (
        SELECT l.* FROM memory.lines AS l
        WHERE EXISTS (SELECT 1 FROM memory.line_sources AS ls
                      WHERE ls.line_id = l.line_id
                          AND (ls.message_id = message OR ls.span_id IN (SELECT span_id FROM passages)))
            OR EXISTS (SELECT 1 FROM memory.line_channel_sources AS cs
                       WHERE cs.line_id = l.line_id AND cs.message_id = channel_message)
    ), touched AS (
        SELECT told.page_slug AS slug, bool_or(told.state IN ('replaced', 'ended')) AS had_inactive
        FROM told WHERE told.page_slug IS NOT NULL GROUP BY told.page_slug
    )
    SELECT coalesce((SELECT array_agg(told.line_id) FROM told), '{}'),
        coalesce((SELECT array_agg(passages.span_id) FROM passages), '{}'),
        coalesce((SELECT array_agg(touched.slug) FROM touched JOIN memory.pages AS p USING (slug)
                  WHERE p.path IS NULL
                      AND (p.compiled_truth <> '' OR touched.had_inactive
                           OR EXISTS (SELECT 1 FROM memory.line_events AS e
                                      WHERE e.page_slug = p.slug AND e.kind IN ('replaced', 'ended', 'forgotten')))),
                 '{}'),
        coalesce((SELECT array_agg(touched.slug) FROM touched), '{}'),
        coalesce((SELECT array_agg('[line:' || told.line_id || '] ' || told.at || ' ' || told.grade
                      || CASE WHEN told.state = 'contested' THEN ' contested with line:' || told.contested_with ELSE '' END
                      || ' ' || told.text)
                  FROM told WHERE told.page_slug IS NOT NULL AND told.grade <> 'external'), '{}');
$$;
REVOKE ALL ON FUNCTION memory.source_quotes(bigint, bigint) FROM PUBLIC;

-- From 0381, with everything source_quotes finds.
CREATE OR REPLACE FUNCTION memory.forget_message_results(msg_id bigint, msg_uid text, msg_turn uuid, msg_shared boolean) RETURNS void
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    gone_refs text[];
    quotes record;
    shared_lines boolean;
BEGIN
    SELECT * INTO quotes FROM memory.source_quotes(msg_id, NULL);
    shared_lines := EXISTS (SELECT 1 FROM memory.lines AS l WHERE l.line_id = ANY(quotes.lines) AND l.agent_id = '*');

    SELECT array_agg(r.ref) INTO gone_refs
    FROM (
        SELECT 'msg:' || msg_uid AS ref
        UNION
        SELECT 'line:' || s.line_id FROM memory.line_sources AS s WHERE s.message_id = msg_id
        UNION
        SELECT 'span:' || sp.span_id
        FROM memory.sources AS src JOIN memory.spans AS sp USING (source_id)
        WHERE src.message_id = msg_id
        UNION
        SELECT 'sum:' || s.summary_id FROM memory.summaries AS s WHERE s.turn_ids @> ARRAY[msg_turn]
        UNION
        SELECT 'sum:' || s.summary_id FROM memory.summaries_for_message(msg_id) AS s
    ) AS r;

    -- As in memory.forget_source: a turn of another agent may hold an unsaved answer about shared rows.
    IF msg_shared OR shared_lines THEN
        INSERT INTO memory.shared_forget_marks DEFAULT VALUES;
    END IF;
    PERFORM talk.forget_quoted_results(
        quotes.lines, quotes.spans, '{}'::text[], quotes.cleared_pages, quotes.touched_pages, quotes.entries, gone_refs,
        talk.calls_from(msg_id)
    );
END $$;

-- From 0321, with earlier results cleared.
CREATE OR REPLACE FUNCTION memory.forget_channel(target_chan bigint, order_message bigint, actor_person text)
    RETURNS TABLE (outcome text, affected_pages bigint[])
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
#variable_conflict use_column
DECLARE
    row_chan record;
    pages bigint[];
    affected_slug text;
    first_event bigint;
BEGIN
    IF NOT memory.forget_check_order(order_message, actor_person) THEN
        RETURN QUERY SELECT 'unauthorized'::text, '{}'::bigint[];
        RETURN;
    END IF;
    IF actor_person NOT IN ('owner', 'person:owner') THEN
        RETURN QUERY SELECT 'unauthorized'::text, '{}'::bigint[];
        RETURN;
    END IF;

    SELECT cm.room_id, cm.key INTO row_chan
    FROM memory.channel_messages AS cm
    WHERE cm.message_id = target_chan
    FOR UPDATE;
    IF NOT FOUND THEN
        IF EXISTS (SELECT 1 FROM memory.forgotten WHERE kind = 'chan' AND target_key = 'chan:' || target_chan) THEN
            RETURN QUERY SELECT 'already_forgotten'::text, '{}'::bigint[];
        ELSE
            RETURN QUERY SELECT 'missing'::text, '{}'::bigint[];
        END IF;
        RETURN;
    END IF;

    SELECT coalesce(array_agg(DISTINCT p.page_id), '{}') INTO pages
    FROM memory.line_channel_sources AS s
    JOIN memory.lines AS l USING (line_id)
    JOIN memory.pages AS p ON p.slug = l.page_slug
    WHERE s.message_id = target_chan;

    -- Before the page text is cleared and the delete below takes the lines drawn from this message with it.
    PERFORM talk.forget_quoted_results(q.lines, q.spans, '{}'::text[], q.cleared_pages, q.touched_pages, q.entries,
        ARRAY['chan:' || target_chan])
    FROM memory.source_quotes(NULL, target_chan) AS q;

    FOR affected_slug, first_event IN
        SELECT l.page_slug, min(e.event_id)
        FROM memory.line_channel_sources AS s
        JOIN memory.lines AS l USING (line_id)
        LEFT JOIN memory.line_events e ON e.line_id = l.line_id
        WHERE s.message_id = target_chan
            AND l.page_slug IS NOT NULL
            AND l.state IN ('current', 'contested')
        GROUP BY l.page_slug
    LOOP
        PERFORM memory.clear_compiled_history(affected_slug, first_event);
    END LOOP;

    INSERT INTO memory.forgotten (kind, target_key, source_message_id, channel_room_id, channel_key, content_sha256, agent_id, person_ref, order_message_id)
    VALUES ('chan', 'chan:' || target_chan, NULL, row_chan.room_id, row_chan.key, NULL, '*', actor_person, order_message)
    ON CONFLICT DO NOTHING;

    UPDATE memory.extraction_jobs AS ej
    SET outcome = 'withdrawn', claim = NULL
    WHERE ej.kind = 'channel' AND ej.item = target_chan AND ej.outcome IS NULL;

    -- Shared channel extraction records evidence under the agent that ran it.
    DELETE FROM learning.evidence
    WHERE kind = 'page_change' AND starts_with(event_key, 'extract:channel:' || target_chan || ':');
    DELETE FROM memory.channel_messages WHERE message_id = target_chan;

    UPDATE memory.refinement_heads SET generation = generation + 1 WHERE page_id = ANY(pages);

    RETURN QUERY SELECT 'forgotten'::text, pages;
END $$;

-- Whether *body* repeats *passage*: three words in a row, a shorter passage as a whole, or a number or code of four or
-- more characters. A code can hold hyphens (AB-12). A number in groups of three counts without its separators: 45,000 is
-- 45000. Four digits that read as a year on both sides do not count; 2,000 is an amount.
CREATE FUNCTION memory.quotes(body text, passage text) RETURNS boolean
    LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE SET search_path = pg_catalog, pg_temp AS $$
    WITH folded AS (
        SELECT memory.fold(body) AS said, memory.fold(passage) AS heard
    ), plain AS (
        SELECT ' ' || btrim(regexp_replace(said, '[^[:alnum:]]+', ' ', 'g')) || ' ' AS said,
            ' ' || btrim(regexp_replace(heard, '[^[:alnum:]]+', ' ', 'g')) || ' ' AS heard
        FROM folded
    ), words AS (
        SELECT string_to_array(btrim(said), ' ') AS said, cardinality(string_to_array(btrim(heard), ' ')) AS heard
        FROM plain
    ), codes AS (
        SELECT side.is_body, code.value, code.bare
        FROM folded, LATERAL (VALUES (true, folded.said), (false, folded.heard)) AS side(is_body, line),
        LATERAL (
            SELECT m[1], true FROM regexp_matches(side.line, '([a-z0-9]*[0-9][a-z0-9]*)', 'g') AS m
            UNION ALL
            SELECT m[1], false FROM regexp_matches(side.line, '([a-z0-9]+(?:-[a-z0-9]+)+)', 'g') AS m
            WHERE m[1] ~ '[0-9]'
            UNION ALL
            SELECT translate(m[1], ',.', ''), false FROM regexp_matches(side.line,
                '(?<![0-9.,])([0-9]{1,3}(?:(?:,[0-9]{3})+(?![0-9]|,[0-9])|(?:[.][0-9]{3})+(?![0-9]|[.][0-9])))', 'g') AS m
        ) AS code(value, bare)
        WHERE length(code.value) >= 4
    )
    SELECT EXISTS (
        SELECT 1 FROM plain, words, generate_series(1, cardinality(words.said) - 2) AS n
        WHERE strpos(plain.heard, ' ' || array_to_string(words.said[n:n + 2], ' ') || ' ') > 0
    ) OR EXISTS (
        SELECT 1 FROM plain, words
        WHERE words.heard BETWEEN 1 AND 2 AND strpos(plain.said, plain.heard) > 0
    ) OR EXISTS (
        SELECT 1 FROM codes AS kept JOIN codes AS gone USING (value)
        WHERE kept.is_body AND NOT gone.is_body
            AND NOT (kept.bare AND gone.bare AND value ~ '^(19|20)[0-9]{2}$')
    );
$$;
REVOKE ALL ON FUNCTION memory.quotes(text, text) FROM PUBLIC;

-- Before the passage is gone: a finding that quotes it leaves earlier results and loses the quoting text, also when it
-- keeps enough other sources. Every version is compared: a later one can repeat the words without citing the passage.
-- A quoting title becomes the start of the summary. A version left without a summary is withdrawn; the finding is not,
-- unless memory.withdraw_finding_spans then counts too few sources. Links to the deleted source stay for that trigger.
CREATE FUNCTION memory.forget_quoting_findings() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    passage text;
    gone_span bigint;
    cited uuid[];
    quoting memory.finding_versions%ROWTYPE;
    kept jsonb;
    fields record;
    clean_title text;
    refs text[] := '{}';
BEGIN
    IF TG_TABLE_NAME = 'sources' THEN
        passage := OLD.body;
    ELSE
        gone_span := OLD.span_id;
        -- Nothing when the source itself was deleted: its own trigger has compared the whole text.
        SELECT substr(s.body, OLD.start_char + 1, OLD.end_char - OLD.start_char) INTO passage
        FROM memory.sources AS s WHERE s.source_id = OLD.source_id;
    END IF;
    IF passage IS NULL THEN
        RETURN OLD;
    END IF;
    SELECT array_agg(DISTINCT fvs.finding_id) INTO cited
    FROM memory.finding_version_spans AS fvs
    WHERE fvs.source_id = OLD.source_id AND (gone_span IS NULL OR fvs.span_id = gone_span);

    FOR quoting IN
        SELECT v.* FROM memory.finding_versions AS v
        WHERE v.finding_id = ANY(cited)
            AND memory.quotes(
                concat_ws(' ', v.title, v.summary, v.when_applies, array_to_string(v.steps, ' '),
                    array_to_string(v.checks, ' '), array_to_string(v.limits, ' '), v.rationale),
                passage)
        ORDER BY v.finding_id, v.version
    LOOP
        refs := refs || ('finding:' || quoting.finding_id || '@v' || quoting.version);
        SELECT coalesce(jsonb_agg(item ORDER BY pos), '[]') INTO kept
        FROM jsonb_array_elements(quoting.passages) WITH ORDINALITY AS p(item, pos)
        WHERE NOT memory.quotes(coalesce(item->>'text', ''), passage);
        SELECT * INTO fields FROM memory.rebuild_finding_fields(kept);
        clean_title := CASE WHEN memory.quotes(quoting.title, passage) THEN left(fields.summary, 80) ELSE quoting.title END;
        UPDATE memory.finding_versions
        SET passages = kept, title = clean_title, summary = fields.summary, when_applies = fields.when_applies,
            steps = fields.steps, checks = fields.checks, limits = fields.limits, rationale = fields.rationale,
            withdrawn_at = CASE WHEN btrim(clean_title) = '' OR btrim(fields.summary) = ''
                THEN coalesce(withdrawn_at, now()) ELSE withdrawn_at END
        WHERE finding_id = quoting.finding_id AND version = quoting.version;
        DELETE FROM memory.finding_version_spans AS fvs
        WHERE fvs.finding_id = quoting.finding_id AND fvs.version = quoting.version
            AND fvs.source_id <> OLD.source_id
            AND fvs.passage_key <> ALL (ARRAY(SELECT coalesce(item->>'id', '') FROM jsonb_array_elements(kept) AS item));
        UPDATE learning.reviews
        SET status = 'deferred', reason_code = 'evidence_withdrawn', rationale = '', finding = NULL
        WHERE (review_id = quoting.review_id
                OR (finding->>'finding_id' = quoting.finding_id::text AND finding->>'version' = quoting.version::text))
            AND memory.quotes(concat_ws(' ', rationale, finding::text), passage);
    END LOOP;
    UPDATE memory.finding_versions SET previous_summary = NULL
    WHERE finding_id = ANY(cited) AND memory.quotes(previous_summary, passage);
    UPDATE memory.findings SET finding_key = 'withdrawn:' || finding_id, updated_at = now()
    WHERE finding_id = ANY(cited) AND memory.quotes(finding_key, passage);

    IF cardinality(refs) > 0 THEN
        PERFORM talk.forget_quoted_results('{}'::bigint[], '{}'::bigint[], '{}'::text[], '{}'::text[],
            p_gone_refs => refs);
    END IF;
    RETURN OLD;
END $$;
REVOKE ALL ON FUNCTION memory.forget_quoting_findings() FROM PUBLIC;
CREATE TRIGGER forget_quoting_findings BEFORE DELETE ON memory.sources
    FOR EACH ROW EXECUTE FUNCTION memory.forget_quoting_findings();
CREATE TRIGGER forget_quoting_findings BEFORE DELETE ON memory.spans
    FOR EACH ROW EXECUTE FUNCTION memory.forget_quoting_findings();

-- A finding that lost too many sources to a forget is removed, so every version of it leaves earlier results. That
-- status is set inside the trigger on its deleted passages (memory.withdraw_finding_spans); an owner's edit or revert
-- sets it directly, forgets nothing and leaves the results alone.
CREATE FUNCTION memory.forget_withdrawn_finding() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM talk.forget_quoted_results('{}'::bigint[], '{}'::bigint[], '{}'::text[], '{}'::text[],
        p_gone_refs => ARRAY(SELECT 'finding:' || v.finding_id || '@v' || v.version
                             FROM memory.finding_versions AS v WHERE v.finding_id = NEW.finding_id));
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION memory.forget_withdrawn_finding() FROM PUBLIC;
CREATE TRIGGER forget_withdrawn_finding AFTER UPDATE OF status ON memory.findings
    FOR EACH ROW WHEN (NEW.status = 'withdrawn' AND OLD.status <> 'withdrawn' AND pg_trigger_depth() > 0)
    EXECUTE FUNCTION memory.forget_withdrawn_finding();
