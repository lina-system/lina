-- Typed records: versioned type contracts, entries with append-only revisions, and the message each one cites (lina#10).
-- The original stays in talk. A source row names the message and the part of it that holds the photo, with the
-- content hash, size and media type when that part points at the large-file store. Picture bytes are never copied here.
-- Rollback: export the four tables after stopping writes, then remove the triggers records_remove_on_message_forget
-- and records_remove_on_message_delete, the functions below, and the tables, and restore talk.forget_quoted_results from
-- 0351_forget_quoted_results.sql.

-- One immutable row for each version of a type; the newest version is in force. The core validates the contract.
CREATE TABLE memory.record_types (
    record_type text NOT NULL CHECK (record_type ~ '^[a-z][a-z0-9_]{0,39}$'),
    version int NOT NULL CHECK (version >= 1),
    contract jsonb NOT NULL CHECK (jsonb_typeof(contract) = 'object'),
    declared_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (record_type, version)
);

-- An entry is about the person's life, so every agent of that person reads it ('*'); holder keeps other people out.
CREATE TABLE memory.record_entries (
    entry_id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    agent_id text NOT NULL DEFAULT '*' CHECK (agent_id = '*'),
    holder text NOT NULL DEFAULT public.lina_current_person() CHECK (public.lina_valid_holder(holder)),
    record_type text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT clock_timestamp()
);
CREATE INDEX record_entries_type ON memory.record_entries (record_type);

CREATE TABLE memory.record_revisions (
    entry_id uuid NOT NULL REFERENCES memory.record_entries ON DELETE CASCADE,
    revision int NOT NULL CHECK (revision >= 1),
    agent_id text NOT NULL DEFAULT '*' CHECK (agent_id = '*'),
    holder text NOT NULL DEFAULT public.lina_current_person() CHECK (public.lina_valid_holder(holder)),
    type_version int NOT NULL CHECK (type_version >= 1),
    -- A JSON null is a value nobody could read: it is unknown, not zero.
    fields jsonb NOT NULL CHECK (jsonb_typeof(fields) = 'object'),
    day date NOT NULL,
    observed_at timestamptz NOT NULL,
    grade text NOT NULL CHECK (grade IN ('owner', 'agent', 'external')),
    source_key text NOT NULL UNIQUE CHECK (btrim(source_key) <> ''),
    recorded_by text NOT NULL,
    recorded_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    replaced_at timestamptz,
    PRIMARY KEY (entry_id, revision)
);
CREATE UNIQUE INDEX record_revisions_one_current ON memory.record_revisions (entry_id) WHERE replaced_at IS NULL;
CREATE INDEX record_revisions_day ON memory.record_revisions (day) WHERE replaced_at IS NULL;

CREATE TABLE memory.record_sources (
    entry_id uuid NOT NULL,
    revision int NOT NULL,
    agent_id text NOT NULL DEFAULT '*' CHECK (agent_id = '*'),
    holder text NOT NULL DEFAULT public.lina_current_person() CHECK (public.lina_valid_holder(holder)),
    -- The agent the message was sent to: its scope is the only one that reads the original.
    source_agent text NOT NULL,
    message_id bigint NOT NULL,
    message_uid text NOT NULL,
    -- The part of the message's input that holds the photo, counting from 0.
    position int CHECK (position >= 0),
    sha256 text CHECK (sha256 ~ '^[0-9a-f]{64}$'),
    size bigint CHECK (size > 0),
    media_type text,
    CHECK (num_nonnulls(sha256, size, media_type) IN (0, 3) AND (sha256 IS NULL OR position IS NOT NULL)),
    FOREIGN KEY (entry_id, revision) REFERENCES memory.record_revisions ON DELETE CASCADE,
    UNIQUE NULLS NOT DISTINCT (entry_id, revision, message_id, position)
);
CREATE INDEX record_sources_message ON memory.record_sources (message_id);

REVOKE ALL ON memory.record_types, memory.record_entries, memory.record_revisions, memory.record_sources
    FROM PUBLIC, lina_app;
GRANT SELECT ON memory.record_types, memory.record_entries, memory.record_revisions, memory.record_sources TO lina_app;
CREATE POLICY lina_shared_rows ON memory.record_entries FOR SELECT TO lina_app USING (agent_id = '*');
CREATE POLICY lina_shared_rows ON memory.record_revisions FOR SELECT TO lina_app USING (agent_id = '*');
CREATE POLICY lina_shared_rows ON memory.record_sources FOR SELECT TO lina_app USING (agent_id = '*');
SELECT public.lina_apply_holder_rls('memory.record_entries'::regclass);
SELECT public.lina_apply_holder_rls('memory.record_revisions'::regclass);
SELECT public.lina_apply_holder_rls('memory.record_sources'::regclass);

-- Declaring the contract in force again returns its version, so a type can be declared at every start.
CREATE FUNCTION memory.declare_record_type(p_record_type text, p_contract jsonb) RETURNS int
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    latest memory.record_types;
BEGIN
    IF public.lina_current_person() IS DISTINCT FROM 'owner' THEN
        RAISE EXCEPTION 'record types are declared for the owner only' USING ERRCODE = 'insufficient_privilege';
    END IF;
    -- Two first versions have no row to lock.
    PERFORM pg_advisory_xact_lock(hashtextextended('memory.record_types:' || p_record_type, 0));
    SELECT * INTO latest FROM memory.record_types t
        WHERE t.record_type = p_record_type ORDER BY t.version DESC LIMIT 1;
    IF latest.contract = p_contract THEN RETURN latest.version; END IF;
    INSERT INTO memory.record_types (record_type, version, contract)
        VALUES (p_record_type, coalesce(latest.version, 0) + 1, p_contract);
    RETURN coalesce(latest.version, 0) + 1;
END $$;

-- Locks the person's own live message and returns what an entry cites of it: no row for any other message.
CREATE FUNCTION talk.lock_record_source(p_agent_id text, p_holder text, p_message_id bigint, p_position int)
RETURNS TABLE (uid text, said_at timestamptz, grade text, part jsonb)
LANGUAGE plpgsql VOLATILE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    -- Conflicts with a forget and with a second write from the same message. Whoever waits reads a new snapshot below.
    PERFORM 1 FROM talk.messages m
        WHERE m.message_id = p_message_id AND m.agent_id = p_agent_id AND m.holder = p_holder FOR NO KEY UPDATE;
    RETURN QUERY SELECT m.uid, coalesce(m.ts, m.observed_at), m.grade, m.native #> ARRAY['input', 'parts', p_position::text]
        FROM talk.messages m
        WHERE m.message_id = p_message_id AND m.agent_id = p_agent_id AND m.holder = p_holder
            AND m.role = 'user' AND m.speaker = 'owner' AND m.grade = 'owner' AND m.forgotten_at IS NULL;
END $$;
REVOKE ALL ON FUNCTION talk.lock_record_source(text, text, bigint, int) FROM PUBLIC, lina_app;

-- The one way to write an entry. A repeated source key returns the entry of the first write.
CREATE FUNCTION memory.add_record(p_record_type text, p_type_version int, p_fields jsonb, p_day date,
    p_message_id bigint, p_position int, p_source_key text)
RETURNS TABLE (entry uuid, replayed boolean)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    caller text := public.lina_current_agent();
    person text := public.lina_current_person();
    said record;
    stored boolean;
BEGIN
    SELECT * INTO said FROM talk.lock_record_source(caller, person, p_message_id, p_position);
    IF NOT FOUND THEN
        RAISE EXCEPTION 'a record needs a live message of the person' USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF p_position IS NOT NULL AND (said.part ->> 'type' IN ('image', 'screen_capture', 'file')) IS NOT TRUE THEN
        RAISE EXCEPTION 'the message has no attachment at part %', p_position USING ERRCODE = 'check_violation';
    END IF;
    IF NOT EXISTS (SELECT FROM memory.record_types t
                   WHERE t.record_type = p_record_type AND t.version = p_type_version) THEN
        RAISE EXCEPTION 'no version % of record type %', p_type_version, p_record_type
            USING ERRCODE = 'foreign_key_violation';
    END IF;

    SELECT r.entry_id INTO entry FROM memory.record_revisions r
        WHERE r.source_key = p_source_key AND r.holder = person;
    replayed := FOUND;
    IF replayed THEN RETURN NEXT; RETURN; END IF;

    INSERT INTO memory.record_entries (holder, record_type) VALUES (person, p_record_type)
        RETURNING entry_id INTO entry;
    INSERT INTO memory.record_revisions (entry_id, revision, holder, type_version, fields, day, observed_at, grade,
                                         source_key, recorded_by)
        VALUES (entry, 1, person, p_type_version, p_fields, p_day, said.said_at, said.grade, p_source_key, caller);
    stored := said.part ->> 'type' = 'file' AND NOT said.part ? 'data';
    INSERT INTO memory.record_sources (entry_id, revision, holder, source_agent, message_id, message_uid, position,
                                       sha256, size, media_type)
        VALUES (entry, 1, person, caller, p_message_id, said.uid, p_position,
                CASE WHEN stored THEN said.part ->> 'sha256' END,
                CASE WHEN stored THEN (said.part ->> 'size')::bigint END,
                CASE WHEN stored THEN said.part ->> 'media_type' END);
    RETURN NEXT;
END $$;

REVOKE ALL ON FUNCTION memory.declare_record_type(text, jsonb),
    memory.add_record(text, int, jsonb, date, bigint, int, text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.declare_record_type(text, jsonb),
    memory.add_record(text, int, jsonb, date, bigint, int, text) TO lina_app;

-- The scrub of 0351 with one more target: the earlier `record` results that show an entry which is gone.
DROP FUNCTION talk.forget_quoted_results(bigint[], bigint[], text[], text[], text[], text[]);
CREATE FUNCTION talk.forget_quoted_results(
    p_line_ids bigint[],
    p_span_ids bigint[],
    p_page_slugs text[],
    p_cleared_pages text[],
    p_touched_pages text[] DEFAULT '{}',
    p_gone_entries text[] DEFAULT '{}',
    p_gone_records uuid[] DEFAULT '{}'
) RETURNS void
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    gone_lines text[];
    gone_spans text[];
    gone_pages text[];
    cleared_pages text[];
    touched_pages text[];
    gone_entries text[];
    gone_records text[];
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
    gone_records := coalesce(p_gone_records::text[], '{}');
    needles := gone_lines || gone_spans || gone_pages || cleared_pages || touched_pages || gone_records;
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
            AND m.tool_name IN ('search', 'open', 'record')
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
            AND m.tool_name IN ('search', 'open', 'record')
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
                AND m.tool_name IN ('search', 'open', 'record')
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

            IF msg_row.tool_name = 'record' THEN
                -- The day totals beside an entry are computed from it, so the whole result goes.
                msg_spans := CASE WHEN EXISTS (
                    SELECT 1 FROM unnest(gone_records) AS gone WHERE strpos(base_content, gone) > 0
                ) THEN jsonb_build_array(jsonb_build_array(1, length(base_content) + 1, 'This item was forgotten.'))
                ELSE '[]'::jsonb END;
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
                    IF sl_text = tmsg_base OR tmsg_tool_name = 'record' THEN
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
REVOKE ALL ON FUNCTION talk.forget_quoted_results(bigint[], bigint[], text[], text[], text[], text[], uuid[]) FROM PUBLIC;

-- Removes the revisions that rest on this message alone, then the entries left with none. Where a later revision went,
-- the newest one left is current again. Results that showed a touched entry are scrubbed in the same transaction.
CREATE FUNCTION memory.remove_records_for_message(p_message_id bigint) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    touched uuid[];
BEGIN
    SELECT array_agg(DISTINCT s.entry_id) INTO touched FROM memory.record_sources s WHERE s.message_id = p_message_id;
    IF touched IS NULL THEN RETURN; END IF;
    DELETE FROM memory.record_sources WHERE message_id = p_message_id;
    DELETE FROM memory.record_revisions r WHERE r.entry_id = ANY (touched) AND NOT EXISTS (
        SELECT FROM memory.record_sources s WHERE s.entry_id = r.entry_id AND s.revision = r.revision);
    DELETE FROM memory.record_entries e WHERE e.entry_id = ANY (touched) AND NOT EXISTS (
        SELECT FROM memory.record_revisions r WHERE r.entry_id = e.entry_id);
    UPDATE memory.record_revisions r SET replaced_at = NULL
        WHERE r.entry_id = ANY (touched) AND r.replaced_at IS NOT NULL
            AND r.revision = (SELECT max(l.revision) FROM memory.record_revisions l WHERE l.entry_id = r.entry_id);
    -- Every agent of the person reads an entry, so a result on its way to any of them is read again.
    INSERT INTO memory.shared_forget_marks DEFAULT VALUES;
    PERFORM talk.forget_quoted_results('{}', '{}', '{}', '{}', p_gone_records => touched);
END $$;
REVOKE ALL ON FUNCTION memory.remove_records_for_message(bigint) FROM PUBLIC, lina_app;

CREATE FUNCTION talk.records_on_message_gone() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM memory.remove_records_for_message(OLD.message_id);
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION talk.records_on_message_gone() FROM PUBLIC, lina_app;
CREATE TRIGGER records_remove_on_message_forget AFTER UPDATE OF forgotten_at ON talk.messages
    FOR EACH ROW WHEN (OLD.forgotten_at IS NULL AND NEW.forgotten_at IS NOT NULL)
    EXECUTE FUNCTION talk.records_on_message_gone();
CREATE TRIGGER records_remove_on_message_delete AFTER DELETE ON talk.messages
    FOR EACH ROW EXECUTE FUNCTION talk.records_on_message_gone();
