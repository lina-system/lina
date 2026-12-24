-- A goal digest quotes the opening of the summaries it carries (lina#1931), and search reads stored digests. When
-- summaries are withdrawn, take their text out of every digest that quoted them, and out of every stored search, open,
-- expand and ask result that copied such a digest, in the same transaction.
-- Rollback: DROP TRIGGER digests_leave_results ON talk.messages; DROP TRIGGER summaries_leave_digests ON
-- memory.summaries; DROP FUNCTION talk.digests_leave_results(), talk.withdrawn_hit_spans(text, jsonb),
-- talk.withdrawn_line_spans(text, text), memory.summaries_leave_digests(), talk.withdraw_from_digests(uuid, bigint[]).

-- Runs as the owner because forgetting a shared source withdraws summaries of other agents too. One statement locks
-- every digest before the first update takes the events lock (talk.messages_emit_event). native.digest_dropped names the
-- summaries that only an earlier render of the digest showed. A withdrawn one leaves that list, which starts the search
-- for copies (talk.digests_leave_results) although the text of the digest stays.
CREATE FUNCTION talk.withdraw_from_digests(conv uuid, gone_summaries bigint[]) RETURNS void
    LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    WITH quoting AS (
        SELECT m.message_id,
            regexp_replace(m.content, '(^|\n)(- \[sum:(?:' || array_to_string(gone_summaries, '|') || ')\]) [^\n]*',
                '\1\2 This item was forgotten.', 'g') AS content,
            CASE WHEN m.native ? 'digest_dropped' THEN jsonb_set(m.native, '{digest_dropped}', (
                SELECT coalesce(jsonb_agg(id), '[]') FROM jsonb_array_elements(m.native -> 'digest_dropped') AS d (id)
                WHERE id::bigint <> ALL (gone_summaries))) ELSE m.native END AS native
        FROM talk.turns AS t JOIN talk.messages AS m ON m.turn_id = t.turn_id
        WHERE t.conversation_id = conv AND m.forgotten_at IS NULL
            AND EXISTS (SELECT FROM unnest(gone_summaries) AS gone (id)
                WHERE m.native -> 'digest_summaries' @> to_jsonb(gone.id)
                    OR m.native -> 'digest_dropped' @> to_jsonb(gone.id))
        ORDER BY m.message_id
        FOR NO KEY UPDATE OF m
    )
    UPDATE talk.messages AS m
    SET content = q.content, content_sha256 = encode(sha256(convert_to(q.content, 'UTF8')), 'hex'), native = q.native
    FROM quoting AS q
    WHERE m.message_id = q.message_id AND (m.content, m.native) IS DISTINCT FROM (q.content, q.native);
$$;
REVOKE ALL ON FUNCTION talk.withdraw_from_digests(uuid, bigint[]) FROM PUBLIC;

CREATE FUNCTION memory.summaries_leave_digests() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    conv uuid;
    ids bigint[];
BEGIN
    FOR conv, ids IN
        SELECT conversation_id, array_agg(summary_id) FROM gone GROUP BY conversation_id ORDER BY conversation_id
    LOOP
        PERFORM talk.withdraw_from_digests(conv, ids);
    END LOOP;
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION memory.summaries_leave_digests() FROM PUBLIC;

CREATE TRIGGER summaries_leave_digests AFTER DELETE ON memory.summaries
    REFERENCING OLD TABLE AS gone FOR EACH STATEMENT EXECUTE FUNCTION memory.summaries_leave_digests();

-- The summary lines whose text `after` no longer has, as [start, end, replacement] in `before` (talk.apply_text_spans).
CREATE FUNCTION talk.withdrawn_line_spans(before text, after text) RETURNS jsonb
    LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT coalesce(jsonb_agg(jsonb_build_array(l.start + length(l.head), l.start + length(l.line), l.marker)
        ORDER BY l.start), '[]')
    FROM (
        SELECT line, substring(line FROM '^- \[sum:[0-9]+\] ') AS head, 'This item was forgotten.' AS marker,
            (1 + sum(length(line) + 1) OVER (ORDER BY n) - length(line) - 1)::integer AS start
        FROM string_to_table(before, E'\n') WITH ORDINALITY AS t (line, n)
    ) AS l
    WHERE l.line <> l.head || l.marker AND l.head || l.marker = ANY (string_to_array(after, E'\n'));
$$;
REVOKE ALL ON FUNCTION talk.withdrawn_line_spans(text, text) FROM PUBLIC;

-- What to replace in the excerpts of a search result, for the hits on a message in `gone`: {"<ref>": {"before", "spans"}}.
-- An excerpt is a cut of the message on one line (memory.excerpt). One that is no longer found there goes whole.
CREATE FUNCTION talk.withdrawn_hit_spans(raw text, gone jsonb) RETURNS jsonb
    LANGUAGE plpgsql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    marker CONSTANT text := 'This item was forgotten.';
    spans jsonb := '[]';
    at integer := 1;
    hit text;
    doc jsonb;
    shown text;
    held integer[];
    source jsonb;
    flat jsonb;
    cuts jsonb;
BEGIN
    FOR hit IN SELECT m.part[1] FROM regexp_matches(raw, '(\{(?:[^{}"]|"(?:\\.|[^"\\])*")*\})', 'g') AS m (part) LOOP
        at := at + strpos(substr(raw, at), hit) - 1;
        doc := talk.try_jsonb(hit);
        source := gone -> (doc ->> 'ref');
        shown := doc ->> 'excerpt';
        IF source IS NOT NULL AND shown <> marker THEN
            held := talk.json_string_val_span(raw, at, 'excerpt');
            SELECT jsonb_agg(jsonb_build_array(f.start, f.start + length(f.words), marker)) INTO flat
            FROM jsonb_array_elements(source -> 'spans') AS span,
                LATERAL (SELECT (span ->> 0)::integer AS first, (span ->> 1)::integer AS past) AS s,
                LATERAL (SELECT
                    length(regexp_replace(normalize(left(source ->> 'before', s.first - 1), NFC), '\s+', ' ', 'g')) + 1 AS start,
                    btrim(regexp_replace(normalize(substr(source ->> 'before', s.first, s.past - s.first), NFC),
                        '\s+', ' ', 'g')) AS words) AS f;
            cuts := talk.clip_spans_to_slice(
                btrim(regexp_replace(normalize(source ->> 'before', NFC), '\s+', ' ', 'g')), flat,
                regexp_replace(shown, '^…|…$', '', 'g'), NULL);
            IF cuts IS NULL OR substr(raw, held[1] - 1, held[2] - held[1] + 2) <> to_jsonb(shown)::text THEN
                spans := spans || jsonb_build_array(jsonb_build_array(held[1], held[2], marker));
            ELSE
                SELECT coalesce(jsonb_agg(jsonb_build_array((cut ->> 0)::integer + starts_with(shown, '…')::integer,
                    (cut ->> 1)::integer + starts_with(shown, '…')::integer, marker)), '[]') INTO cuts
                FROM jsonb_array_elements(cuts) AS cut;
                spans := spans || talk.json_encode_span_map(shown, cuts, held[1]);
            END IF;
        END IF;
        at := at + length(hit);
    END LOOP;
    RETURN spans;
END $$;
REVOKE ALL ON FUNCTION talk.withdrawn_hit_spans(text, jsonb) FROM PUBLIC;

-- Follows the reference of a rewritten digest to the results that copied it, and theirs to the results that copied them.
-- It runs at commit: talk.forget_quoted_results rewrites the same results from the text it read first, and would put the
-- words back. A forget holds its lock until then, so no two of these run at once.
CREATE FUNCTION talk.digests_leave_results() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    marker CONSTANT text := 'This item was forgotten.';
    spans jsonb := talk.withdrawn_line_spans(OLD.content, NEW.content);
    -- What the last pass changed, {"msg:<uid>": {"before", "spans"}}, and the summaries that went with it.
    gone jsonb := '{}';
    sums text[] := '{}';
    next_gone jsonb;
    next_sums text[];
    refs text[];
    result record;
    doc jsonb;
    bounds jsonb;
    kept text;
    -- Every reference followed, and each changed result with its text before.
    followed text[] := '{}';
    changed jsonb := '{}';
    conv record;
BEGIN
    -- After a dropped summary is withdrawn, a copy of the text as it is now stays. One of an earlier render is not found
    -- in it and goes whole. A new render only moves ids between the two lists.
    IF spans <> '[]' OR EXISTS (
        SELECT FROM jsonb_array_elements(OLD.native -> 'digest_dropped') AS dropped (id)
        WHERE NOT ((NEW.native -> 'digest_dropped') || (NEW.native -> 'digest_summaries')) @> id)
    THEN
        gone := jsonb_build_object('msg:' || NEW.uid, jsonb_build_object('before', OLD.content, 'spans', spans));
    END IF;
    WHILE gone <> '{}' OR sums <> '{}' LOOP
        refs := ARRAY(SELECT jsonb_object_keys(gone));
        followed := followed || refs || sums;
        next_gone := '{}';
        next_sums := '{}';
        FOR result IN
            SELECT m.message_id, m.uid, m.tool_name, m.content, m.turn_id
            FROM talk.messages AS m
            WHERE m.role = 'tool' AND m.tool_name IN ('search', 'open', 'expand', 'ask') AND m.forgotten_at IS NULL
                AND m.content LIKE ANY (ARRAY(SELECT '%' || ref || '%' FROM unnest(refs || sums) AS ref))
            ORDER BY m.message_id
            FOR UPDATE
        LOOP
            doc := talk.try_jsonb(result.content);
            spans := NULL;
            IF result.tool_name IN ('search', 'open') THEN
                SELECT coalesce(jsonb_object_agg(b.field, jsonb_build_array(b.slice_start, b.slice_end)), '{}') INTO bounds
                FROM talk.msg_slice_bounds AS b WHERE b.message_id = result.message_id;
                spans := talk.withdrawn_hit_spans(result.content, gone) || talk.collect_redaction_spans(
                    result.content, '{}', '{}', '{}', '{}', '{}', '{}', sums,
                    ARRAY(SELECT ref FROM unnest(refs) AS ref
                        WHERE (doc -> 'hits' @> jsonb_build_array(jsonb_build_object('ref', ref))) IS NOT TRUE),
                    gone, NULL, NULL, bounds);
                IF gone ? (doc ->> 'ref') THEN
                    INSERT INTO talk.msg_slice_bounds AS b (message_id, field, slice_start, slice_end)
                    SELECT result.message_id, key, (value ->> 0)::integer, (value ->> 1)::integer
                    FROM jsonb_each(talk.updated_msg_slice_bounds(result.content, gone -> (doc ->> 'ref'), bounds))
                    ON CONFLICT (message_id, field)
                        DO UPDATE SET slice_start = excluded.slice_start, slice_end = excluded.slice_end;
                END IF;
            END IF;
            -- An expand or ask result, and a copy that is not found in its source any more, goes whole.
            IF spans IS NULL AND talk.result_rests_on(result.content, refs || sums, '{}') THEN
                spans := jsonb_build_array(jsonb_build_array(1, length(result.content) + 1, marker));
            END IF;
            kept := talk.apply_text_spans(result.content, spans);
            CONTINUE WHEN kept = result.content;
            UPDATE talk.messages
            SET content = kept, content_sha256 = encode(sha256(convert_to(kept, 'UTF8')), 'hex')
            WHERE message_id = result.message_id;
            next_gone := next_gone || jsonb_build_object('msg:' || result.uid,
                jsonb_build_object('before', result.content, 'spans', spans));
            next_sums := next_sums || ARRAY(
                SELECT 'sum:' || id FROM unnest(memory.withdraw_summaries_returning(result.turn_id)) AS id);
            changed := jsonb_build_object(result.message_id, result.content) || changed;
        END LOOP;
        gone := next_gone;
        sums := next_sums;
    END LOOP;

    -- The saved session follows, as in talk.forget_quoted_results.
    FOR conv IN
        SELECT t.conversation_id AS id, min(t.seq) AS first_seq
        FROM talk.messages AS m JOIN talk.turns AS t USING (turn_id)
        WHERE changed ? m.message_id::text
        GROUP BY t.conversation_id ORDER BY t.conversation_id
    LOOP
        UPDATE talk.conversations
        SET summary = CASE WHEN conv.first_seq <= after_turn THEN NULL ELSE summary END, stale = true
        WHERE conversation_id = conv.id;
        DELETE FROM talk.session_lines AS l
        WHERE l.conversation_id = conv.id AND (talk.try_jsonb(l.line) ->> 'type' = 'compaction'
            OR NOT EXISTS (SELECT FROM talk.turns AS t WHERE t.conversation_id = conv.id AND t.state = 'running'));
        -- A model can use a call id again, so a line belongs to the result it holds the text of, or whose reference its
        -- shortened text names (core/src/talk/cold.rs). Any other line of the call goes with it if it names what was
        -- followed. Only lines with the call id of a changed result are matched: each match reads every turn.
        UPDATE talk.session_lines AS l
        SET line = (jsonb_set(talk.try_jsonb(l.line), '{message,content}',
            jsonb_build_array(jsonb_build_object('type', 'text', 'text', own.content))) #- '{message,details}')::text
        FROM talk.session_lines AS o
            CROSS JOIN LATERAL (SELECT talk.try_jsonb(o.line) -> 'message' AS message) AS j
            CROSS JOIN LATERAL (
                SELECT string_agg(p ->> 'text', E'\n') AS shown
                FROM jsonb_array_elements(CASE jsonb_typeof(j.message -> 'content') WHEN 'array'
                    THEN j.message -> 'content' ELSE '[]' END) AS p
                WHERE p ->> 'type' = 'text'
            ) AS t
            CROSS JOIN LATERAL (
                SELECT m.message_id, m.content,
                    t.shown IS NOT DISTINCT FROM coalesce(changed ->> m.message_id::text, m.content) AS same,
                    talk.result_rests_on(t.shown, ARRAY['msg:' || m.uid], '{}') AS named
                FROM talk.messages AS m JOIN talk.turns AS made USING (turn_id)
                WHERE made.conversation_id = conv.id AND m.role = 'tool'
                    AND m.tool_call_id = j.message ->> 'toolCallId' AND m.tool_name = j.message ->> 'toolName'
                ORDER BY same DESC, named DESC, changed ? m.message_id::text DESC, m.message_id DESC
                LIMIT 1
            ) AS own
        WHERE l.conversation_id = conv.id AND o.conversation_id = conv.id AND o.seq = l.seq
            AND o.line LIKE '%toolResult%' AND j.message ->> 'role' = 'toolResult'
            AND j.message ->> 'toolCallId' = ANY (ARRAY(SELECT c.tool_call_id FROM talk.messages AS c
                WHERE c.message_id IN (SELECT k::bigint FROM jsonb_object_keys(changed) AS k)))
            AND changed ? own.message_id::text
            AND (own.same OR own.named OR talk.result_rests_on(t.shown, followed, '{}'));
    END LOOP;
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION talk.digests_leave_results() FROM PUBLIC;

CREATE CONSTRAINT TRIGGER digests_leave_results AFTER UPDATE OF content ON talk.messages
    DEFERRABLE INITIALLY DEFERRED FOR EACH ROW
    WHEN (OLD.native ? 'digest_summaries' AND (OLD.content IS DISTINCT FROM NEW.content
        OR OLD.native -> 'digest_dropped' IS DISTINCT FROM NEW.native -> 'digest_dropped'))
    EXECUTE FUNCTION talk.digests_leave_results();
