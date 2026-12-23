-- A remember call carries the words it keeps in its arguments. Forgetting the line it kept, or for a call that kept
-- nothing a message of the person's in its turn, empties those arguments and rewrites the call's result in the same
-- transaction, in every conversation that holds the call.
-- Rollback: DROP TRIGGER messages_forget_late_call ON talk.messages; DROP TRIGGER line_sources_keep_gone ON
--     memory.line_sources; DROP FUNCTION talk.forget_quoted_results(bigint[], bigint[], text[], text[], text[], text[],
--     text[], bigint[]) and restore it from 0380_forget_expand_ask_results.sql; DROP FUNCTION talk.forget_late_call(),
--     talk.calls_without_line(text[]), talk.call_text(bigint), talk.calling_message(bigint), talk.kept_refs(text),
--     memory.messages_under_lines(bigint[]), talk.keep_gone_source(), talk.keeping_tools(); DROP TABLE talk.gone_line_sources, talk.gone_lines. Arguments
--     already emptied stay empty.

-- The tools whose calls carry what they keep. KEEPING_TOOLS in core/src/talk/tool_calls.rs is the same list.
CREATE FUNCTION talk.keeping_tools() RETURNS text[]
    LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT ARRAY['remember'];
$$;
REVOKE ALL ON FUNCTION talk.keeping_tools() FROM PUBLIC;

-- The ids of forgotten lines, so a result stored after the forget is known by its line. A line can also go without a
-- forget (a Brain index rebuild, two accounts split), and no time tells whether a forget that waited came first.
CREATE TABLE talk.gone_lines (line_id bigint PRIMARY KEY);
ALTER TABLE talk.gone_lines ENABLE ROW LEVEL SECURITY;
ALTER TABLE talk.gone_lines FORCE ROW LEVEL SECURITY;
REVOKE ALL ON talk.gone_lines FROM lina_app, PUBLIC;

-- The messages a deleted line rested on. The line and its sources are gone when a forget rewrites the calls, and a
-- call that kept nothing is found by those messages. Read only for the lines in talk.gone_lines.
CREATE TABLE talk.gone_line_sources (line_id bigint, message_id bigint, PRIMARY KEY (line_id, message_id));
CREATE INDEX gone_line_sources_message ON talk.gone_line_sources (message_id);
ALTER TABLE talk.gone_line_sources ENABLE ROW LEVEL SECURITY;
ALTER TABLE talk.gone_line_sources FORCE ROW LEVEL SECURITY;
REVOKE ALL ON talk.gone_line_sources FROM lina_app, PUBLIC;

CREATE FUNCTION talk.keep_gone_source() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    INSERT INTO talk.gone_line_sources (line_id, message_id) VALUES (OLD.line_id, OLD.message_id) ON CONFLICT DO NOTHING;
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION talk.keep_gone_source() FROM PUBLIC;
CREATE TRIGGER line_sources_keep_gone AFTER DELETE ON memory.line_sources
    FOR EACH ROW EXECUTE FUNCTION talk.keep_gone_source();

-- The lines the result of such a call names: the one it kept or found already kept, or a similar one it quotes. A line
-- the call replaced held other words, and the prose of an error can name a line that never was.
CREATE FUNCTION talk.kept_refs(content text) RETURNS text[]
    LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT coalesce(array_agg(ref[1]), '{}')
    FROM (SELECT talk.try_jsonb(content) AS doc) AS result,
        LATERAL regexp_matches(
            CASE WHEN jsonb_typeof(result.doc) = 'object' THEN (result.doc - 'replaced' - 'error')::text ELSE '' END,
            '"(line:[0-9]{1,18})"', 'g') AS ref;
$$;
REVOKE ALL ON FUNCTION talk.kept_refs(text) FROM PUBLIC;

-- The assistant message that made the call a tool message answers. Goal turns reuse call ids, so the nearest one before.
CREATE FUNCTION talk.calling_message(result_message bigint) RETURNS bigint
    LANGUAGE sql STABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT max(made.message_id)
    FROM talk.messages AS result
    JOIN talk.messages AS made ON made.turn_id = result.turn_id AND made.message_id < result.message_id
    WHERE result.message_id = result_message AND made.role = 'assistant'
        AND made.tool_calls @> jsonb_build_array(jsonb_build_object('id', result.tool_call_id));
$$;
REVOKE ALL ON FUNCTION talk.calling_message(bigint) FROM PUBLIC;

-- The messages the given lines rest on, while they are there.
CREATE FUNCTION memory.messages_under_lines(lines bigint[]) RETURNS SETOF bigint
    LANGUAGE sql STABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT s.message_id FROM memory.line_sources AS s WHERE s.line_id = ANY(lines);
$$;
REVOKE ALL ON FUNCTION memory.messages_under_lines(bigint[]) FROM PUBLIC;

-- The words a call asked to keep.
CREATE FUNCTION talk.call_text(result_message bigint) RETURNS text
    LANGUAGE sql STABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT btrim(talk.try_jsonb(c.call #>> '{function,arguments}') ->> 'text')
    FROM talk.messages AS result
    JOIN talk.messages AS made ON made.message_id = talk.calling_message(result.message_id),
        LATERAL jsonb_array_elements(made.tool_calls) AS c (call)
    WHERE result.message_id = result_message AND c.call ->> 'id' = result.tool_call_id
    LIMIT 1;
$$;
REVOKE ALL ON FUNCTION talk.call_text(bigint) FROM PUBLIC;

-- The results of calls that kept nothing (similar, refused, failed, stopped, outcome unknown) and can hold the words of
-- the forgotten refs: calls of a turn with a forgotten message of the person's, or with one a forgotten line rested on,
-- and calls of the same conversation with exactly the text of the call that kept a forgotten line. No result says which
-- message such a call was made from, so a call about something else in that turn is found too.
CREATE FUNCTION talk.calls_without_line(gone text[]) RETURNS bigint[]
    LANGUAGE sql STABLE SET search_path = pg_catalog, pg_temp AS $$
    WITH gone_ids AS (
        SELECT substr(ref, 6)::bigint AS line_id FROM unnest(gone) AS ref WHERE starts_with(ref, 'line:')
    ), sources AS (
        SELECT m.message_id FROM talk.messages AS m
        WHERE m.uid IN (SELECT substr(ref, 5) FROM unnest(gone) AS ref WHERE starts_with(ref, 'msg:'))
        UNION SELECT memory.messages_under_lines(ARRAY(SELECT line_id FROM gone_ids))
        UNION SELECT s.message_id FROM talk.gone_line_sources AS s JOIN gone_ids USING (line_id)
    ), calls AS MATERIALIZED (
        SELECT m.message_id, m.conversation_id, m.turn_id, talk.try_jsonb(m.content) ->> 'kept' AS kept
        FROM talk.messages AS m
        WHERE m.role = 'tool' AND m.tool_name = ANY(talk.keeping_tools()) AND m.forgotten_at IS NULL
    )
    SELECT coalesce(array_agg(found.message_id), '{}')
    FROM (
        SELECT c.message_id
        FROM sources
        JOIN talk.messages AS said USING (message_id)
        JOIN calls AS c ON c.turn_id = said.turn_id
        WHERE said.role = 'user' AND said.speaker = 'owner' AND c.kept IS NULL
        UNION
        SELECT c.message_id
        FROM calls AS keeping
        JOIN calls AS c ON c.conversation_id = keeping.conversation_id
        WHERE keeping.kept = ANY(gone) AND c.kept IS NULL
            AND talk.call_text(c.message_id) = talk.call_text(keeping.message_id)
    ) AS found;
$$;
REVOKE ALL ON FUNCTION talk.calls_without_line(text[]) FROM PUBLIC;

-- From 0380, with the calls of talk.keeping_tools(). p_call_results are results of such calls to rewrite whatever they name.
DROP FUNCTION talk.forget_quoted_results(bigint[], bigint[], text[], text[], text[], text[], text[]);
CREATE FUNCTION talk.forget_quoted_results(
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
    call_results bigint[];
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
    needles := gone_lines || gone_spans || gone_pages || cleared_pages || touched_pages || gone_refs;
    INSERT INTO talk.gone_lines (line_id)
    SELECT DISTINCT substr(ref, 6)::bigint FROM unnest(gone_lines || gone_refs) AS ref WHERE starts_with(ref, 'line:')
    ON CONFLICT DO NOTHING;
    call_results := p_call_results || talk.calls_without_line(gone_lines || gone_refs);
    IF cardinality(needles) = 0 AND cardinality(call_results) = 0 THEN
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
                    WHEN msg_row.message_id = ANY(call_results)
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
REVOKE ALL ON FUNCTION talk.forget_quoted_results(bigint[], bigint[], text[], text[], text[], text[], text[], bigint[]) FROM PUBLIC;

-- A forget can commit after a call kept its line and before the call's result is stored, so it finds no result to
-- rewrite. The lock makes the insert wait for a forget that is still running. A transaction that already holds what a
-- forget needs (the events lock, session lines) takes this lock before those: talk::tool_calls::lock_forgets.
CREATE FUNCTION talk.forget_late_call() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    gone bigint[];
BEGIN
    IF NEW.tool_name IS NULL OR NEW.tool_name <> ALL (talk.keeping_tools()) THEN
        RETURN NULL;
    END IF;
    PERFORM pg_advisory_xact_lock(hashtextextended('talk.forget_quoted_results', 0));
    gone := ARRAY(
        SELECT g.line_id FROM unnest(talk.kept_refs(NEW.content)) AS ref
        JOIN talk.gone_lines AS g ON g.line_id = substr(ref, 6)::bigint
    );
    IF cardinality(gone) > 0 THEN
        -- By its line, so an earlier try with the same text is found with it.
        PERFORM talk.forget_quoted_results(gone, '{}'::bigint[], '{}'::text[], '{}'::text[]);
    ELSIF talk.try_jsonb(NEW.content) ->> 'kept' IS NULL AND EXISTS (
        SELECT 1 FROM talk.messages AS said
        WHERE said.turn_id = NEW.turn_id AND said.role = 'user' AND said.speaker = 'owner'
            AND (said.forgotten_at IS NOT NULL OR EXISTS (
                SELECT 1 FROM talk.gone_line_sources AS s JOIN talk.gone_lines USING (line_id)
                WHERE s.message_id = said.message_id
            ))
    ) THEN
        PERFORM talk.forget_quoted_results('{}'::bigint[], '{}'::bigint[], '{}'::text[], '{}'::text[],
            p_call_results => ARRAY[NEW.message_id]);
    END IF;
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION talk.forget_late_call() FROM PUBLIC;
CREATE TRIGGER messages_forget_late_call AFTER INSERT ON talk.messages
    FOR EACH ROW WHEN (NEW.role = 'tool') EXECUTE FUNCTION talk.forget_late_call();
