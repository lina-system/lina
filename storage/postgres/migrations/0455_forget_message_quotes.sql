-- Forgetting a message, or a kept channel message, also clears it, its lines and its passages from earlier search and
-- open results. A learned finding leaves them when the forget removes it or it quotes the forgotten text (lina#2505).
-- Rollback: DROP TRIGGER forget_withdrawn_finding ON memory.findings; DROP TRIGGER quotes_leave_findings ON
--     memory.forgotten; DROP TRIGGER forget_quoting_findings ON memory.sources; DROP FUNCTION
--     memory.forget_withdrawn_finding(), memory.forget_quoting_findings(); restore memory.forget_channel from
--     0384_channel_records.sql, memory.forget_message_results from 0383_forget_expand_ask_results.sql and
--     talk.forget_quoted_results from 0454_forget_call_arguments.sql; then DROP FUNCTION memory.source_quotes(bigint, bigint),
--     talk.message_said(bigint), talk.message_forgotten(bigint), channels.message_said(bigint), talk.quoted_findings(text),
--     memory.clean_quoting_findings(text, text, text, bigint[], bigint[]),
--     memory.quote_marks(text[], text[]).

-- From 0454: p_gone_refs now also count for search and open results.
CREATE OR REPLACE FUNCTION talk.forget_quoted_results(
    p_line_ids bigint[],
    p_span_ids bigint[],
    p_page_slugs text[],
    p_cleared_pages text[],
    p_touched_pages text[] DEFAULT '{}',
    p_gone_entries text[] DEFAULT '{}',
    p_gone_refs text[] DEFAULT '{}'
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
    gone_shown text[];
    call_results bigint[] := '{}';
    found_call record;
    found_turn record;
    emptied_turns uuid[] := '{}';
    new_callers text[];
    caller bigint;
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
    whole_result boolean;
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
    IF cardinality(needles) = 0 THEN
        RETURN;
    END IF;

    FOR found_call IN
        SELECT c.* FROM talk.calls_of(gone_lines || gone_refs) AS c ORDER BY c.made, c.call_id
    LOOP
        IF found_call.result IS NOT NULL THEN
            call_results := array_append(call_results, found_call.result);
            CONTINUE;
        END IF;
        PERFORM pg_advisory_xact_lock(hashtextextended('talk.forget_quoted_results', 0));
        IF found_call.due THEN
            INSERT INTO talk.due_calls (turn_id, call_id) VALUES (found_call.turn_id, found_call.call_id)
            ON CONFLICT DO NOTHING;
            CONTINUE;
        END IF;
        -- Its turn ended before a result was stored.
        PERFORM talk.empty_call(found_call.made, found_call.call_id);
        emptied_turns := array_append(emptied_turns, found_call.turn_id);
        gone_refs := gone_refs || ARRAY(SELECT 'msg:' || m.uid FROM talk.messages AS m WHERE m.message_id = found_call.made);
        SELECT t.turn_id, t.conversation_id::text AS conv, t.seq INTO found_turn
        FROM talk.messages AS m JOIN talk.turns AS t USING (turn_id) WHERE m.message_id = found_call.made;
        conv_seqs := jsonb_set(conv_seqs, ARRAY[found_turn.conv],
            to_jsonb(least((conv_seqs ->> found_turn.conv)::bigint, found_turn.seq::bigint)), true);
        gone_sums := gone_sums || ARRAY(
            SELECT 'sum:' || id FROM unnest(memory.withdraw_summaries_returning(found_turn.turn_id)) AS id);
    END LOOP;
    -- A result of the rule tool shows a rule or a correction under its bare id, and others beside it. It goes whole: the
    -- agent can list again.
    gone_shown := ARRAY(SELECT memory.shown_by_rule(gone_refs));
    call_results := call_results || ARRAY(
        SELECT m.message_id FROM talk.messages AS m
        WHERE m.role = 'tool' AND m.tool_name = 'rule' AND m.forgotten_at IS NULL AND EXISTS (
            SELECT 1 FROM unnest(gone_shown) AS id WHERE strpos(m.content, id) > 0));
    needles := needles || gone_refs || gone_sums;

    LOOP
        new_sums := '{}';
        new_msgs := '{}';
        new_callers := '{}';
        new_orig := '{}'::jsonb;

        SELECT coalesce(array_agg(m.message_id ORDER BY m.message_id), '{}') INTO cand_ids
        FROM talk.messages AS m
        WHERE m.role = 'tool'
            AND (m.tool_name IN ('search', 'open', 'expand', 'ask') OR m.tool_name = ANY(keeping_tools))
            AND m.forgotten_at IS NULL
            AND (m.message_id = ANY(call_results) OR EXISTS (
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

            -- A note after the JSON, as on the third identical call, or a cut leaves no object to clean by parts.
            whole_result := msg_row.tool_name IN ('expand', 'ask') OR (
                msg_row.tool_name IN ('search', 'open') AND talk.try_jsonb(base_content) IS NULL
                AND NOT starts_with(base_content, E'<lina-saved-result>\n')
            );
            IF whole_result THEN
                bound_compiled_chars := NULL;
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
                    WHEN msg_row.message_id = ANY(call_results) OR (msg_row.tool_name = 'remember'
                        AND talk.kept_refs(base_content) && (gone_lines || gone_refs))
                    THEN jsonb_build_array(jsonb_build_array(1, length(base_content) + 1,
                        talk.emptied_result(msg_row.tool_name, base_content, gone_refs)))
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

            IF msg_row.tool_name = ANY(keeping_tools) THEN
                caller := talk.calling_message(msg_row.message_id);
                PERFORM talk.empty_call(caller, msg_row.tool_call_id);
                -- An expand result names the message whose calls it shows, also where it was cut inside a call.
                new_callers := new_callers || ARRAY(SELECT 'msg:' || m.uid FROM talk.messages AS m WHERE m.message_id = caller);
            END IF;
            emptied_turns := array_append(emptied_turns, msg_row.turn_id);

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
        gone_refs := gone_refs || new_callers;
        needles := new_sums || new_msgs || new_callers;
    END LOOP;

    FOR conv_key, conv_min_seq IN
        SELECT key, value::bigint FROM jsonb_each_text(conv_seqs) ORDER BY key ASC
    LOOP
        UPDATE talk.conversations AS c
        SET summary = CASE WHEN c.after_turn IS NOT NULL AND conv_min_seq <= c.after_turn THEN NULL ELSE c.summary END,
            stale = true
        WHERE c.conversation_id = conv_key::uuid;

        -- memory.store_summary checks its sources while it holds that row. One that held it before this forget still
        -- read the old arguments and results, and stored its summary after the ones above were withdrawn.
        PERFORM memory.withdraw_summaries_returning(t.turn_id)
        FROM talk.turns AS t
        WHERE t.turn_id = ANY(emptied_turns) AND t.conversation_id = conv_key::uuid;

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
                    AND value ->> 'tool_name' <> ALL (keeping_tools)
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
                    -- A call id can repeat. This line is another call's, whose stored result is clean by now.
                    IF sl_text <> tmsg_base AND NOT talk.result_rests_on(
                        sl_text,
                        gone_lines || gone_spans || gone_pages || gone_sums || gone_msgs || gone_refs,
                        cleared_pages || touched_pages
                    ) AND EXISTS (
                        SELECT 1 FROM talk.messages AS other
                        WHERE other.conversation_id = conv_key AND other.role = 'tool'
                            AND other.tool_call_id = tmsg_call_id AND other.tool_name = tmsg_tool_name
                            AND other.message_id <> tmsg_key::bigint AND other.forgotten_at IS NULL
                            AND other.content = sl_text
                    ) THEN
                        CONTINUE;
                    END IF;
                    IF sl_text = tmsg_base OR tmsg_tool_name IN ('expand', 'ask') THEN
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
            PERFORM talk.empty_call_lines(conv_key::uuid);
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

-- The words of a message and whose they are.
CREATE FUNCTION talk.message_said(message bigint) RETURNS TABLE (said text, holder text)
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT m.content, m.holder FROM talk.messages AS m WHERE m.message_id = message;
$$;
REVOKE ALL ON FUNCTION talk.message_said(bigint) FROM PUBLIC;

CREATE FUNCTION talk.message_forgotten(message bigint) RETURNS boolean
    LANGUAGE sql STABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT EXISTS (SELECT FROM talk.messages AS m WHERE m.message_id = message AND m.forgotten_at IS NOT NULL);
$$;
REVOKE ALL ON FUNCTION talk.message_forgotten(bigint) FROM PUBLIC;

-- The findings that earlier search and open results of a person hold, one row for each field. In a result a finding is
-- "[1] source: finding:<id>@v1 | date: ... | from: span:7, ...", then its fields, each line after "> ".
CREATE FUNCTION talk.quoted_findings(person text) RETURNS TABLE (finding_id uuid, ref text, origin text, body text)
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT item[2]::uuid, item[1], item[3], field.body
    FROM talk.messages AS m,
        regexp_matches(coalesce(talk.try_jsonb(m.content)->>'external', m.content),
            '^\[[0-9]+\] source: (finding:([0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12})@v[0-9]+) \| date: [^|\n]* \| from: ([^\n]*)((?:\n>[^\n]*)*)',
            'gw') AS item,
        regexp_split_to_table(item[4], '\n> (?:Title|Summary|When|Step|Check|Limit): ') AS field(body)
    WHERE m.role = 'tool' AND m.tool_name IN ('search', 'open') AND m.forgotten_at IS NULL AND m.holder = person
        AND strpos(m.content, 'finding:') > 0;
$$;
REVOKE ALL ON FUNCTION talk.quoted_findings(text) FROM PUBLIC;

-- From 0383, with everything source_quotes finds, and the findings that quote the message.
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
        quotes.lines, quotes.spans, '{}'::text[], quotes.cleared_pages, quotes.touched_pages, quotes.entries, gone_refs
    );
    PERFORM memory.clean_quoting_findings(m.said, m.holder, 'extract:kept:' || msg_id || ':', quotes.lines, quotes.spans)
    FROM talk.message_said(msg_id) AS m;
END $$;

-- The words of a kept channel message.
CREATE FUNCTION channels.message_said(target bigint) RETURNS text
    LANGUAGE sql STABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT m.text FROM channels.messages AS m WHERE m.message_id = target;
$$;
REVOKE ALL ON FUNCTION channels.message_said(bigint) FROM PUBLIC;

-- From 0384, with earlier results and quoting findings cleaned. The ledger row now comes before both, as for a message, so
-- that what they withdraw is noted on the goals that had read it (0447).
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
    FROM channels.message_for_update(target_chan) AS cm;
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

    INSERT INTO memory.forgotten (kind, target_key, source_message_id, channel_room_id, channel_key, content_sha256, agent_id, person_ref, order_message_id)
    VALUES ('chan', 'chan:' || target_chan, NULL, row_chan.room_id, row_chan.key, NULL, '*', actor_person, order_message)
    ON CONFLICT DO NOTHING;

    -- Before the page text is cleared and the delete below takes the lines drawn from this message with it.
    PERFORM talk.forget_quoted_results(q.lines, q.spans, '{}'::text[], q.cleared_pages, q.touched_pages, q.entries,
        ARRAY['chan:' || target_chan])
    FROM memory.source_quotes(NULL, target_chan) AS q;
    PERFORM memory.clean_quoting_findings(channels.message_said(target_chan), 'owner', 'extract:channel:' || target_chan || ':', q.lines, '{}')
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

    UPDATE memory.extraction_jobs AS ej
    SET outcome = 'withdrawn', claim = NULL
    WHERE ej.kind = 'channel' AND ej.item = target_chan AND ej.outcome IS NULL;

    -- Shared channel extraction records evidence under the agent that ran it.
    DELETE FROM learning.evidence
    WHERE kind = 'page_change' AND starts_with(event_key, 'extract:channel:' || target_chan || ':');
    PERFORM channels.delete_message(target_chan);

    UPDATE memory.refinement_heads SET generation = generation + 1 WHERE page_id = ANY(pages);

    RETURN QUERY SELECT 'forgotten'::text, pages;
END $$;

-- The marks in each of *texts*, by its position. Two texts that share a mark share a quote. A mark is
-- - three or five words in a row, unless all of them are very common (written with a leading space, as every run is). A
--   whole web address or file path is one word in a run, so two pages of one site are two words. A date is one word too,
--   and its time is left out. Both count as very common, so a shared site or day among common words is no quote;
-- - a whole web address or file path;
-- - a code or number of four or more characters. A number in groups of three counts without its separators: 45,000 is
--   45000. So does every stretch of two to six neighbouring groups of digits with 9 to 15 digits together, and a whole
--   row from nine digits: 2024 010 1234 5678 holds 010-1234-5678. Four digits that read as a year do not count; 2,026 is
--   an amount. Of a hyphenated code each part that is a code itself counts too (AB-12 in AB-12-CD), and each also
--   without its hyphens. A code inside an address or path is written with a leading slash, and matches only the same
--   code outside of one.
-- - a date with separators (2026-12-24, 2026년 12월 24일), never a strong one. A compact date (20261224) is no mark.
-- Without *wanted* the texts are kept ones, and every run of one or two words is added. With *wanted*, the marks of the
-- kept texts, the texts are forgotten ones: only wanted marks are returned, and one or two words count as a whole.
-- A *strong* mark is unmistakable: five words, an address or path (not a site alone), a number of five or more digits,
-- digit groups with hyphens from nine digits, or a code that mixes letters and digits. An amount with a unit (10am,
-- 10-day) and a word with one number of one or two digits, a year or a compact date (5-star, mid-2026) are no such code.
-- The word list and these limits are provisional. jit stays off: compiling takes longer than the work.
CREATE FUNCTION memory.quote_marks(texts text[], wanted text[] DEFAULT NULL)
    RETURNS TABLE (at bigint, mark text, strong boolean)
    LANGUAGE sql IMMUTABLE PARALLEL SAFE SET search_path = pg_catalog, pg_temp SET jit = off AS $$
    WITH lists AS (
        SELECT 'a|an|the|this|that|these|those|it|its|i|you|he|she|we|they|me|him|her|us|them|my|your|his|our|'
            || 'their|and|or|but|if|so|as|than|then|not|no|yes|of|in|on|at|to|for|from|by|with|about|into|over|'
            || 'up|out|off|is|are|was|were|be|been|being|am|do|does|did|done|have|has|had|will|would|can|could|'
            || 'should|may|might|must|one|some|any|all|each|every|more|most|much|many|very|just|also|only|there|'
            || 'here|now|what|which|who|when|where|how|why|s|t|m|d|re|ve|ll|like|know|want|need|let|get|got|go|'
            || 'going|make|use|see|please|thanks|ok|okay|end|day|네|예|응|아니|아니요|그|이|저|것|수|있다|있는|있어|있어요|있습니다|없다|없는|하는|한|할|해|해요|하고|합니다|그리고|또는|또|'
            || '및|더|안|못|잘|좀|다|때|등|위해|대한|이런|그런|저는|나는|내|제|우리|오늘' AS common,
            'am|pm|st|nd|rd|th|s|ms|secs?|seconds?|m|mins?|minutes?|h|hrs?|hours?|days?|weeks?|months?|years?|old|'
            || 'mm|cm|km|ft|in|mg|g|kg|lbs?|ml|l|kb|mb|gb|tb|p|px|x|k|w|kw|kwh|usd|eur|krw|won' AS unit,
            -- With a scheme or www, a host with a path, a drive, from the root or home, or relative with an extension.
            -- Curly and Korean quotation marks and brackets, and full-width punctuation, end it; so does ")" without its "(".
            replace(replace(replace('(?:[a-z][a-z0-9+.-]*://|www[.])C+|(?:[a-z0-9-]+[.])+[a-z]{2,}(?::[0-9]+)?/C*|'
                || '\m[a-z]:[\\/]C+|(?<![^\s("''\[<:=,Q])(?:/N/|~/|[.]{1,2}/)C+|N(?:/N)+[.][a-z][a-z0-9]{0,4}(?![a-z0-9])',
                'C', '(?:[^\s<>"''\x60|)\]Q]|[(][^\s<>"''\x60|()\]Q]*[)])'), 'N', '[^\s<>"''\x60|)\]/\\Q]+'),
                'Q', '“”„‘’‚«»‹›「」『』｢｣《》〈〉【】〔〕（）［］。、，！？；：') AS address,
            '(?<![a-z0-9-])((?:19|20)[0-9]{2})(?:[-./]|년) ?([01]?[0-9])(?:[-./]|월) ?([0-3]?[0-9])(?:일|(?![0-9]))'
            || '(?:(?:t| |, )?(?:오전 ?|오후 ?)?[0-2]?[0-9](?::[0-5][0-9](?::[0-5][0-9](?:[.,][0-9]+)?)?|시(?: ?[0-5]?[0-9]분)?)'
            || '(?:z| ?[+-][0-9]{2}:?[0-9]{2})?)?(?![a-z0-9-])' AS dated,
            '(?:19|20)[0-9]{2}(?:0[1-9]|1[0-2])(?:0[1-9]|[12][0-9]|3[01])' AS compact
    ), folded AS MATERIALIZED (
        SELECT t.at, translate(memory.fold(t.body), E'\x01\x02', '  ') AS line FROM unnest(texts) WITH ORDINALITY AS t(body, at)
    ), forms AS (
        SELECT address, dated, '^' || compact || '(?:t[0-9]{4}(?:[0-9]{2})?z?|[0-9]{6})?$' AS stamp, '^(?:19|20)[0-9]{2}$' AS year,
            '^[0-9]+(?:' || unit || ')?(?:-(?:[0-9]+(?:' || unit || ')?|' || unit || '))*$' AS amount,
            replace(replace('^(?:W-)*(?:W?N|NW)(?:-W)*$', 'W', '(?:[a-z]{3,}|' || common || '|' || unit || ')'),
                'N', '(?:[0-9]{1,2}|(?:19|20)[0-9]{2}|' || compact || ')') AS worded
        FROM lists
    ), addresses AS MATERIALIZED (
        -- http://www.example.org/a/ is example.org/a, and a Korean particle after an address is not part of it.
        -- A path of dots only (./...) is ".".
        SELECT folded.at, nth, m[1] AS line, coalesce(nullif(rtrim(regexp_replace(rtrim(m[1], './,;:!?*_…'),
            '^[a-z][a-z0-9+.-]*://(?:www[.])?|^www[.]|(?<=[a-z0-9/)*])(?:[을를이가은는의도와과로야]|에|에서|에는|으로|부터|까지|이고|이야|입니다|이에요'
            || '|예요|인데|인데요|이라|이라고|라고|이며|이랑|랑|하고)$', '', 'g'), './*'), ''), '.') AS name
        FROM folded, forms, regexp_matches(line, address, 'g') WITH ORDINALITY AS found(m, nth) WHERE line ~ '[/\\]|www[.]'
    ), rest AS MATERIALIZED (
        -- What is left: \x01 stands for the next address, and a date is one word that starts with \x02. No digits join across.
        SELECT folded.at, regexp_replace(CASE WHEN line ~ '[/\\]|www[.]' THEN regexp_replace(line, address, E' \x01 ', 'g')
            ELSE line END, dated, E' \x02\\1\x02\\2\x02\\3 ', 'g') AS line
        FROM folded, forms
    ), plain AS MATERIALIZED (
        SELECT rest.at, btrim(regexp_replace(line, '[^[:alnum:]\x01\x02]+', ' ', 'g')) AS said FROM rest
    ), tokens AS MATERIALIZED (
        SELECT plain.at, w.n, w.word FROM plain, string_to_table(said, ' ') WITH ORDINALITY AS w(word, n)
    ), named AS (
        SELECT tokens.at, n, word, starts_with(word, E'\x02') OR word ~ stamp
            OR word IN (SELECT string_to_table(common, '|') FROM lists) AS common
        FROM tokens, forms WHERE word <> E'\x01'
        UNION ALL
        SELECT place.at, n, name, true
        FROM (SELECT tokens.at, n, row_number() OVER (PARTITION BY tokens.at ORDER BY n) AS nth FROM tokens WHERE word = E'\x01') AS place
            JOIN addresses USING (at, nth)
    ), words AS (
        SELECT * FROM named
        WHERE wanted IS NULL OR word IN (SELECT string_to_table(btrim(want), ' ') FROM unnest(wanted) AS want)
    ), runs AS (
        SELECT words.at, n, word AS one, lead(word) OVER ahead AS two, lead(word, 2) OVER ahead AS three,
            lead(word, 3) OVER ahead AS four, lead(word, 4) OVER ahead AS five, lead(n) OVER ahead = n + 1 AS two_run,
            lead(n, 2) OVER ahead = n + 2 AS three_run, lead(n, 4) OVER ahead = n + 4 AS five_run,
            common AS one_common, common AND lead(common) OVER ahead AS two_common,
            common AND lead(common) OVER ahead AND lead(common, 2) OVER ahead AS three_common,
            common AND lead(common) OVER ahead AND lead(common, 2) OVER ahead AND lead(common, 3) OVER ahead
                AND lead(common, 4) OVER ahead AS five_common
        FROM words WINDOW ahead AS (PARTITION BY words.at ORDER BY n)
    ), phrases AS (
        SELECT runs.at, concat_ws(' ', '', one, two, three) AS mark, false AS strong FROM runs
        WHERE three_run AND NOT three_common
        UNION ALL
        SELECT runs.at, concat_ws(' ', '', one, two, three, four, five), true FROM runs WHERE five_run AND NOT five_common
        UNION ALL
        SELECT runs.at, ' ' || one, false FROM runs WHERE wanted IS NULL AND NOT one_common
        UNION ALL
        SELECT runs.at, concat_ws(' ', '', one, two), false FROM runs WHERE wanted IS NULL AND two_run AND NOT two_common
        UNION ALL
        SELECT runs.at, concat_ws(' ', '', one, CASE WHEN two_run THEN two END), false FROM runs JOIN plain USING (at)
        WHERE wanted IS NOT NULL AND n = 1 AND said ~ CASE WHEN two_run THEN '^[^ ]+ [^ ]+$' ELSE '^[^ ]+$' END
        UNION ALL
        SELECT addresses.at, name, name ~ '[/\\?]' FROM addresses WHERE name <> '.'
        UNION ALL
        SELECT words.at, ' ' || word, false FROM words WHERE starts_with(word, E'\x02')
    ), lines AS (
        SELECT rest.at, line, false AS inside FROM rest
        UNION ALL
        SELECT addresses.at, line, true FROM addresses
    ), codes AS (
        SELECT lines.at, inside, m[1] AS code, m[1] AS mark
        FROM lines, forms, regexp_matches(line, '([a-z0-9]*[0-9][a-z0-9]*)', 'g') AS m WHERE m[1] !~ year AND m[1] !~ stamp
        UNION ALL
        SELECT lines.at, inside, m[1], form
        FROM lines, regexp_matches(line, '([a-z0-9]+(?:-[a-z0-9]+)+)', 'g') AS m, unnest(ARRAY[m[1], translate(m[1], '-', '')]) AS form
        WHERE m[1] ~ '[0-9]' AND (form = m[1] OR form ~ '[a-z]')
        UNION ALL
        -- A part of digits only counts from seven digits, so the year and month of a date are no code.
        SELECT lines.at, inside, part.value, form FROM lines, regexp_matches(line, '([a-z0-9]+(?:-[a-z0-9]+){2,})', 'g') AS m,
            string_to_array(m[1], '-') AS piece, generate_series(1, cardinality(piece) - 1) AS a,
            generate_series(a + 1, cardinality(piece)) AS z, array_to_string(piece[a:z], '-') AS part(value),
            unnest(ARRAY[part.value, translate(part.value, '-', '')]) AS form
        WHERE length(m[1]) <= 100 AND part.value ~ '[0-9]' AND part.value ~ '[a-z]|([0-9]-?){7}'
            AND (form = part.value OR form ~ '[a-z]')
        UNION ALL
        SELECT lines.at, inside, digits, digits
        FROM lines, regexp_matches(line, '([0-9]+(?:[.,][0-9]+)+)', 'g') AS m,
            translate(substring(m[1] FROM '^(?:[0-9]+(?:,[0-9]{3})+|[0-9]+(?:[.][0-9]{3})+)'), ',.', '') AS digits
        WHERE m[1] ~ '^[0-9]{1,3}(?:(?:,[0-9]{3})+(?:[.][0-9]+)?|(?:[.][0-9]{3})+(?:,[0-9]+)?)$'
        UNION ALL
        SELECT lines.at, inside, digits, digits
        FROM lines, regexp_matches(line, '([0-9]+(?:[ .()-]{1,3}[0-9]+)+)', 'g') AS m,
            regexp_split_to_array(m[1], '[^0-9]+') AS part, generate_series(1, least(cardinality(part) - 1, 100)) AS a,
            generate_series(a + 1, least(a + 5, cardinality(part))) AS z, array_to_string(part[a:z], '') AS digits
        WHERE length(digits) BETWEEN 9 AND 15 AND digits !~ '^(?:(?:19|20)[0-9]{2})+$'
        UNION ALL
        SELECT lines.at, inside, digits, digits
        FROM lines, regexp_matches(line, '([0-9]+(?:[ .()-]{1,3}[0-9]+)+)', 'g') AS m, regexp_replace(m[1], '[^0-9]+', '', 'g') AS digits
        WHERE length(digits) >= 9 AND digits !~ '^(?:(?:19|20)[0-9]{2})+$'
    ), marks AS (
        SELECT * FROM phrases
        UNION ALL
        SELECT codes.at, written, CASE WHEN code ~ '[a-z]' THEN code !~ amount AND code !~ worded
            ELSE length(translate(code, '-', '')) >= CASE WHEN strpos(code, '-') > 0 THEN 9 ELSE 5 END END
        FROM codes, forms, unnest(CASE WHEN wanted IS NULL THEN ARRAY[CASE WHEN inside THEN '/' ELSE '' END || mark]
            WHEN inside THEN ARRAY[mark] ELSE ARRAY[mark, '/' || mark] END) AS written
        WHERE length(mark) >= 4
    )
    SELECT * FROM marks WHERE wanted IS NULL OR mark IN (SELECT unnest(wanted));
$$;
REVOKE ALL ON FUNCTION memory.quote_marks(text[], text[]) FROM PUBLIC;

-- Before *gone* is deleted: every finding of the same person that quotes it leaves earlier results and loses the quoting
-- text, in every version, whether or not it cites the text and whichever agent learned it, because lines and pages are
-- shared between agents. A finding that cites the text, or came from a review that was shown it, is compared by every
-- mark. For any other finding only a strong mark counts, because removed text cannot come back.
-- Earlier results are compared by the text they hold: a finding may have lost the words to an earlier forget. A review,
-- proposal or skill offer of a finding is withdrawn when it quotes the text itself; a review also when the evidence it was
-- shown does. Evidence that quotes the text is deleted, so no later review is shown it (learning.withdraw_reviews
-- withdraws the review that was). Goals are the owner's, and other evidence is about one line.
-- A quoting title becomes the start of the summary. A version left without a summary is withdrawn; the finding is when
-- fewer than two sources hold it. Links to *gone_spans* stay for memory.withdraw_finding_spans, which runs when they go.
CREATE FUNCTION memory.clean_quoting_findings(
    gone text, person text, evidence_key text, gone_lines bigint[], gone_spans bigint[]
) RETURNS void
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp SET jit = off AS $$
DECLARE
    -- The summaries and subjects in the evidence of a review.
    shown_words constant jsonpath := '$[*].keyvalue() ? (@.key == "summary" || @.key == "subjects").value[*]';
    linked uuid[];
    -- The quoting texts of findings, side by side with their findings.
    quoting_ids uuid[];
    quoting_texts text[];
    quoting_reviews uuid[];
    quoting_proposals uuid[];
    quoting_offers uuid[];
    quoting_evidence bigint[];
    shown_texts text[];
    refs text[];
    changed_refs text[];
    withdrawn uuid[];
    cards uuid[];
BEGIN
    linked := ARRAY(
        SELECT fvs.finding_id FROM memory.finding_version_spans AS fvs WHERE fvs.span_id = ANY(gone_spans)
        UNION
        SELECT v.finding_id FROM memory.finding_versions AS v
        WHERE v.review_id IN (
            SELECT e.shown_in_review_id FROM learning.evidence AS e
            WHERE starts_with(e.event_key, evidence_key) OR e.line_id = ANY(gone_lines) OR e.span_ids && gone_spans
            UNION
            SELECT s.review_id FROM learning.review_spans AS s WHERE s.span_id = ANY(gone_spans)
        )
    );

    WITH reviewed AS (
        SELECT v.finding_id, v.review_id FROM memory.finding_versions AS v WHERE v.holder = person
        UNION
        SELECT f.finding_id, r.review_id
        FROM memory.findings AS f JOIN learning.reviews AS r ON r.finding->>'finding_id' = f.finding_id::text
        WHERE f.holder = person
    ), held AS (
        SELECT v.finding_id, 'finding' AS kind, NULL::uuid AS review_id, NULL AS ref, t.body, false AS cites
        FROM memory.finding_versions AS v, unnest(ARRAY[v.title, v.previous_summary]
            || ARRAY(SELECT item->>'text' FROM jsonb_array_elements(v.passages) AS item)) AS t(body)
        WHERE v.holder = person
        UNION ALL
        SELECT f.finding_id, 'finding', NULL, NULL, f.finding_key, false FROM memory.findings AS f WHERE f.holder = person
        UNION ALL
        SELECT reviewed.finding_id, 'review', review_id, NULL, t.body, false
        FROM reviewed JOIN learning.reviews AS r USING (review_id), unnest(r.rationale || ARRAY(
            SELECT value #>> '{}' FROM jsonb_path_query(r.finding, 'strict $.** ? (@.type() == "string")') AS value
        ) || ARRAY(SELECT value #>> '{}' FROM jsonb_path_query(r.evidence, shown_words) AS value)) AS t(body)
        UNION ALL
        SELECT NULL, 'evidence', NULL, e.evidence_id::text, t.body, false
        FROM learning.evidence AS e LEFT JOIN memory.lines AS l USING (line_id), unnest(e.summary || e.subjects) AS t(body)
        WHERE CASE WHEN e.kind = 'goal_end' THEN 'owner' ELSE l.holder END = person
        UNION ALL
        SELECT f.finding_id, 'proposal', NULL, NULL, t.body, false
        FROM memory.findings AS f JOIN learning.proposals AS p USING (finding_id), unnest(ARRAY[p.title, p.body]) AS t(body)
        WHERE f.holder = person
        UNION ALL
        SELECT f.finding_id, 'offer', NULL, NULL, t.body, false
        FROM memory.findings AS f JOIN learning.custom_skill_offers AS o USING (finding_id),
            unnest(ARRAY[o.name, o.summary]) AS t(body)
        WHERE f.holder = person
        UNION ALL
        SELECT q.finding_id, 'result', NULL, q.ref, q.body,
            string_to_array(split_part(q.origin, ';', 1), ', ') && ARRAY(SELECT 'span:' || id FROM unnest(gone_spans) AS id)
        FROM talk.quoted_findings(person) AS q
    ), texts AS MATERIALIZED (
        SELECT held.*, cites OR finding_id = ANY(linked) AS linked FROM held WHERE body <> ''
    ), bodies AS MATERIALIZED (
        -- Each different text is read once, however many versions and results repeat it.
        SELECT body, bool_or(texts.linked) AS linked, row_number() OVER () AS at FROM texts GROUP BY body
    ), said AS MATERIALIZED (
        SELECT bodies.body, m.mark, m.strong
        FROM memory.quote_marks(ARRAY(SELECT body FROM bodies ORDER BY bodies.at)) AS m JOIN bodies USING (at)
        WHERE m.strong OR bodies.linked
    ), heard AS (
        SELECT DISTINCT m.mark, m.strong FROM memory.quote_marks(ARRAY[gone], ARRAY(SELECT DISTINCT mark FROM said)) AS m
    ), quoting AS (
        SELECT said.body, bool_or(said.strong AND heard.strong) AS strong FROM said JOIN heard USING (mark) GROUP BY said.body
    )
    SELECT array_agg(finding_id) FILTER (WHERE kind = 'finding'), array_agg(body) FILTER (WHERE kind = 'finding'),
        array_agg(DISTINCT review_id) FILTER (WHERE kind = 'review'),
        array_agg(DISTINCT finding_id) FILTER (WHERE kind = 'proposal'),
        array_agg(DISTINCT finding_id) FILTER (WHERE kind = 'offer'),
        array_agg(DISTINCT ref) FILTER (WHERE kind = 'result'),
        array_agg(DISTINCT ref::bigint) FILTER (WHERE kind = 'evidence'), array_agg(DISTINCT body) FILTER (WHERE kind = 'review')
    INTO quoting_ids, quoting_texts, quoting_reviews, quoting_proposals, quoting_offers, refs, quoting_evidence, shown_texts
    FROM texts JOIN quoting USING (body)
    WHERE texts.linked OR quoting.strong;

    DELETE FROM learning.evidence WHERE evidence_id = ANY(quoting_evidence);
    UPDATE learning.reviews
    SET status = 'deferred', reason_code = 'evidence_withdrawn', rationale = '', finding = NULL,
        evidence = coalesce((
            SELECT jsonb_agg(item ORDER BY pos) FROM jsonb_array_elements(evidence) WITH ORDINALITY AS shown(item, pos)
            WHERE NOT ARRAY(SELECT value #>> '{}' FROM jsonb_path_query(item, shown_words) AS value) && shown_texts
        ), '[]')
    WHERE review_id = ANY(quoting_reviews);
    UPDATE memory.finding_versions SET previous_summary = NULL
    WHERE (finding_id, previous_summary) IN (SELECT * FROM unnest(quoting_ids, quoting_texts));
    WITH changed AS (
        UPDATE memory.finding_versions AS v
        SET passages = kept, title = clean_title, summary = fields.summary, when_applies = fields.when_applies,
            steps = fields.steps, checks = fields.checks, limits = fields.limits, rationale = fields.rationale,
            withdrawn_at = CASE WHEN btrim(clean_title) = '' OR btrim(fields.summary) = ''
                THEN coalesce(v.withdrawn_at, now()) ELSE v.withdrawn_at END
        FROM memory.finding_versions AS old
            CROSS JOIN LATERAL (
                SELECT coalesce(jsonb_agg(item ORDER BY pos), '[]')
                FROM jsonb_array_elements(old.passages) WITH ORDINALITY AS p(item, pos)
                WHERE ((old.finding_id, item->>'text') IN (SELECT * FROM unnest(quoting_ids, quoting_texts))) IS NOT TRUE
            ) AS k(kept)
            CROSS JOIN LATERAL memory.rebuild_finding_fields(kept) AS fields
            CROSS JOIN LATERAL (
                SELECT CASE WHEN (old.finding_id, old.title) IN (SELECT * FROM unnest(quoting_ids, quoting_texts))
                    THEN left(fields.summary, 80) ELSE old.title END
            ) AS t(clean_title)
        WHERE old.finding_id = ANY(quoting_ids) AND (kept <> old.passages OR clean_title <> old.title)
            AND v.finding_id = old.finding_id AND v.version = old.version
        RETURNING v.finding_id, v.version, v.passages
    ), unlinked AS (
        DELETE FROM memory.finding_version_spans AS fvs USING changed
        WHERE fvs.finding_id = changed.finding_id AND fvs.version = changed.version AND fvs.span_id <> ALL (gone_spans)
            AND fvs.passage_key <> ALL (ARRAY(SELECT coalesce(item->>'id', '') FROM jsonb_array_elements(changed.passages) AS item))
    )
    SELECT array_agg('finding:' || finding_id || '@v' || version) INTO changed_refs FROM changed;
    UPDATE memory.findings SET finding_key = 'withdrawn:' || finding_id, updated_at = now()
    WHERE (finding_id, finding_key) IN (SELECT * FROM unnest(quoting_ids, quoting_texts));

    -- A review that is still running was shown the old text. Without its spans its answer is not saved.
    DELETE FROM learning.review_spans AS s USING learning.reviews AS r, memory.findings AS f
    WHERE r.review_id = s.review_id AND r.finished_at IS NULL AND f.agent_id = r.agent_id AND f.finding_id = ANY(quoting_ids);

    WITH low AS (
        UPDATE memory.findings AS f SET status = 'withdrawn', updated_at = now()
        WHERE f.finding_id = ANY(quoting_ids) AND f.status = 'active' AND (
            SELECT count(DISTINCT (s.kind, s.sha256))
            FROM memory.finding_version_spans AS fvs JOIN memory.sources AS s USING (source_id)
            WHERE fvs.finding_id = f.finding_id AND fvs.version = f.current_version AND fvs.span_id <> ALL (gone_spans)
        ) < 2
        RETURNING f.finding_id
    )
    SELECT array_agg(finding_id) INTO withdrawn FROM low;
    -- What a goal read in one of them is gone, as with a finding that rests on a forgotten passage (memory.note_withdrawn).
    PERFORM goals.note_withdrawn_ground(r.turn_id, r.run_id, NULL, NULL)
    FROM memory.reads AS r WHERE r.finding_id = ANY(withdrawn)
    GROUP BY r.turn_id, r.run_id ORDER BY r.turn_id, r.run_id;
    WITH retracted AS (
        UPDATE learning.proposals
        SET state = 'withdrawn', title = '', body = '', evidence_span_ids = '{}', updated_at = now()
        WHERE finding_id = ANY(withdrawn || quoting_proposals)
        RETURNING approval_todo_id
    )
    SELECT array_agg(approval_todo_id) FILTER (WHERE approval_todo_id IS NOT NULL) INTO cards FROM retracted;
    PERFORM learning.retract_proposal_cards(cards);
    UPDATE learning.custom_skill_offers SET state = 'withdrawn', name = '', summary = '', evidence_span_ids = '{}'
    WHERE finding_id = ANY(withdrawn || quoting_offers);

    refs := refs || changed_refs || ARRAY(SELECT 'finding:' || v.finding_id || '@v' || v.version
                                          FROM memory.finding_versions AS v WHERE v.finding_id = ANY(withdrawn));
    IF cardinality(refs) > 0 THEN
        -- The finding can be another agent's, whose running turn compares only its own marks and the shared ones.
        PERFORM memory.move_forget_mark();
        PERFORM talk.forget_quoted_results('{}'::bigint[], '{}'::bigint[], '{}'::text[], '{}'::text[],
            p_gone_refs => refs);
    END IF;
END $$;
REVOKE ALL ON FUNCTION memory.clean_quoting_findings(text, text, text, bigint[], bigint[]) FROM PUBLIC;

-- A forgotten passage takes every passage that overlaps it along. memory.forget_span records the target just before it
-- deletes them, so their joined text is compared once. Passages that go with their source are compared as part of it.
CREATE FUNCTION memory.forget_quoting_findings() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF TG_TABLE_NAME = 'sources' THEN
        -- A turn that keeps a detail out also drops a page it read. Nobody forgot that page, so older findings stay.
        IF NOT talk.message_forgotten(OLD.message_id) AND NOT EXISTS (
            SELECT FROM memory.forgotten AS f WHERE f.kind = 'source' AND f.target_key = 'source:' || OLD.source_id
        ) THEN
            RETURN OLD;
        END IF;
        PERFORM memory.clean_quoting_findings(OLD.body, OLD.holder, 'extract:source:' || OLD.source_id || ':', '{}',
            ARRAY(SELECT span_id FROM memory.spans WHERE source_id = OLD.source_id));
        RETURN OLD;
    END IF;
    PERFORM memory.clean_quoting_findings(
        substr(s.body, min(sp.start_char) + 1, max(sp.end_char) - min(sp.start_char)), s.holder, NULL, '{}', array_agg(sp.span_id))
    FROM memory.sources AS s JOIN memory.spans AS sp USING (source_id)
    WHERE s.source_id = NEW.span_source_id AND sp.start_char < NEW.span_end AND NEW.span_start < sp.end_char
    GROUP BY s.source_id;
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION memory.forget_quoting_findings() FROM PUBLIC;
CREATE TRIGGER forget_quoting_findings BEFORE DELETE ON memory.sources
    FOR EACH ROW EXECUTE FUNCTION memory.forget_quoting_findings();
-- Its name sorts after note_forgotten_grounds, which locks the passages and lines before a goal is noted.
CREATE TRIGGER quotes_leave_findings AFTER INSERT ON memory.forgotten
    FOR EACH ROW WHEN (NEW.kind = 'span') EXECUTE FUNCTION memory.forget_quoting_findings();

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
