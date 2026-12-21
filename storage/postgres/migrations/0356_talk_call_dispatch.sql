-- Track per-call dispatch state and optional request/act links on talk.tool_calls (lina#653).
-- Owner decision (2026-12-12 audit Q14): lina-core (talk.recover_turns / talk.settle_turn_calls)
-- owns outcome_unknown recording and replay blocking; lina-engine only replays stored lines.
-- Rollback: restore talk.recover_turns() from 0300_routine_checks.sql; DROP FUNCTION talk.settle_turn_calls(uuid);
--   ALTER TABLE talk.tool_calls DROP COLUMN act_id, DROP COLUMN request_ref, DROP COLUMN dispatch;

ALTER TABLE talk.tool_calls
    ADD COLUMN dispatch text NOT NULL DEFAULT 'unknown'
        CHECK (dispatch IN ('not_sent', 'sent', 'unknown')),
    ADD COLUMN request_ref text,
    ADD COLUMN act_id uuid;

CREATE FUNCTION talk.settle_turn_calls(p_turn_id uuid)
 RETURNS void
 LANGUAGE plpgsql
 SET search_path TO 'pg_catalog'
AS $function$
DECLARE
    v_content constant text := '{"code":"outcome_unknown","error":"No result was recorded for this call before its turn ended, so it may or may not have run. It is not run again. Check the current state before you call the tool again."}'::text;
    v_sha256 constant text := encode(sha256(convert_to(v_content, 'UTF8')), 'hex');
    v_rec record;
    v_wire_call_id text;
    v_is_reused boolean;
    v_inserted_msg boolean;
    v_has_real_result boolean;
    v_emit_call_id text;
    v_call_seq bigint;
    v_replaced integer;
    v_next_seq bigint;
    v_parent_id text;
    v_msg jsonb;
    v_line jsonb;
    v_now_ms bigint;
    v_now_iso text;
    v_native jsonb;
BEGIN
    FOR v_rec IN
        WITH updated AS (
            UPDATE talk.tool_calls SET state = 'unknown'
            WHERE turn_id = p_turn_id AND state = 'staged'
            RETURNING conversation_id, call_id, agent_id, turn_id, tool_name, writes, dispatch, request_ref, act_id
        )
        SELECT * FROM updated ORDER BY turn_id, call_id
    LOOP
        CONTINUE WHEN NOT v_rec.writes
            OR v_rec.tool_name IS NULL
            OR v_rec.dispatch = 'not_sent';

        -- STAGE_APPROVED stores reused approval ids as `<wire_id>:<turn_id>` with `<wire_id>` in request_ref.
        -- Keep the suffixed id on talk.tool_calls while matching and emitting the original wire id.
        v_wire_call_id := CASE
            WHEN v_rec.request_ref IS NOT NULL
                 AND v_rec.call_id = v_rec.request_ref || ':' || v_rec.turn_id::text
                THEN v_rec.request_ref
            ELSE v_rec.call_id
        END;
        v_is_reused := v_rec.call_id <> v_wire_call_id;
        v_inserted_msg := false;

        -- A synthetic cutoff line cannot settle a possibly dispatched mutation.
        IF NOT EXISTS (
            SELECT 1 FROM talk.messages m
            WHERE m.turn_id = v_rec.turn_id
              AND m.role = 'tool'
              AND m.tool_call_id = v_wire_call_id
              AND coalesce(m.native ->> 'source', '') NOT IN (
                  'cutoff',
                  'assistant_stop_error',
                  'assistant_stop_aborted',
                  'assistant_stop_skipped',
                  'assistant_stop_length',
                  'interrupt_skipped'
              )
              AND coalesce(m.native ->> 'synthetic', '') <> 'true'
              AND coalesce(m.native ->> '__synthetic', '') <> 'true'
              AND coalesce(m.native ->> '__interrupted', '') <> 'true'
        ) THEN
            v_native := jsonb_strip_nulls(jsonb_build_object(
                'failed', true,
                'outcome_unknown', true,
                'dispatch', v_rec.dispatch,
                'request_ref', v_rec.request_ref,
                'act_id', v_rec.act_id
            ));
            INSERT INTO talk.messages (
                uid, source, agent_id, session_id, conversation_id, turn_id,
                role, scope, content, content_sha256, ts, tool_call_id, tool_name, native
            )
            VALUES (
                'agent:' || v_rec.agent_id || ':' || replace(gen_random_uuid()::text, '-', ''),
                'agent', v_rec.agent_id,
                v_rec.conversation_id::text, v_rec.conversation_id::text, v_rec.turn_id,
                'tool', 'agent', v_content, v_sha256, now(), v_wire_call_id, v_rec.tool_name, v_native
            );
            v_inserted_msg := true;
        END IF;

        -- Record outcome_unknown in talk.session_lines whenever the latest assistant toolCall
        -- has no later real toolResult, or in an app conversation whose held toolCall line was
        -- discarded before persisting (transformMessages surfaces an orphan toolResult as a note).
        -- When a reused approval call's current turn had no result in talk.messages yet an earlier
        -- turn's approval result already resolved v_wire_call_id in talk.session_lines, emit the
        -- orphan warning under the unique suffixed record id so transformMessages does not drop it.
        SELECT max(sl.seq) INTO v_call_seq
        FROM talk.session_lines sl
        WHERE sl.conversation_id = v_rec.conversation_id
          AND strpos(sl.line, '"toolCall"') > 0
          AND strpos(sl.line, v_wire_call_id) > 0
          AND (sl.line::jsonb -> 'message' ->> 'role') = 'assistant'
          AND EXISTS (
              SELECT 1 FROM jsonb_array_elements(
                  CASE WHEN jsonb_typeof(sl.line::jsonb -> 'message' -> 'content') = 'array'
                       THEN sl.line::jsonb -> 'message' -> 'content'
                       ELSE '[]'::jsonb
                  END
              ) AS part
              WHERE part ->> 'type' = 'toolCall' AND part ->> 'id' = v_wire_call_id
          );

        v_has_real_result := EXISTS (
            SELECT 1 FROM talk.session_lines sl
            WHERE sl.conversation_id = v_rec.conversation_id
              AND sl.seq > coalesce(v_call_seq, -1)
              AND strpos(sl.line, '"toolResult"') > 0
              AND strpos(sl.line, v_wire_call_id) > 0
              AND (sl.line::jsonb -> 'message' ->> 'role') = 'toolResult'
              AND (sl.line::jsonb -> 'message' ->> 'toolCallId') = v_wire_call_id
              AND coalesce(sl.line::jsonb -> 'message' -> 'details' ->> 'source', '') NOT IN (
                  'assistant_stop_error',
                  'assistant_stop_aborted',
                  'assistant_stop_skipped',
                  'assistant_stop_length',
                  'interrupt_skipped'
              )
              AND coalesce(sl.line::jsonb -> 'message' -> 'details' ->> 'synthetic', '') <> 'true'
              AND coalesce(sl.line::jsonb -> 'message' -> 'details' ->> '__synthetic', '') <> 'true'
              AND coalesce(sl.line::jsonb -> 'message' -> 'details' ->> '__interrupted', '') <> 'true'
        );

        IF (
            (v_call_seq IS NOT NULL AND NOT v_has_real_result)
            OR (
                (v_call_seq IS NULL OR (v_is_reused AND v_inserted_msg AND v_has_real_result))
                AND EXISTS (
                    SELECT 1 FROM talk.conversations c
                    WHERE c.conversation_id = v_rec.conversation_id AND c.kind = 'app'
                )
            )
        ) AND NOT EXISTS (
            SELECT 1 FROM talk.session_lines sl
            WHERE sl.conversation_id = v_rec.conversation_id
              AND strpos(sl.line, '"core_outcome_unknown"') > 0
              AND (sl.line::jsonb -> 'message' -> 'details' ->> 'source') = 'core_outcome_unknown'
              AND (sl.line::jsonb -> 'message' -> 'details' ->> 'turn_id') = v_rec.turn_id::text
              AND (sl.line::jsonb -> 'message' ->> 'toolCallId') IN (v_wire_call_id, v_rec.call_id)
        ) THEN
            v_emit_call_id := CASE
                WHEN v_is_reused AND v_has_real_result THEN v_rec.call_id
                ELSE v_wire_call_id
            END;
            v_now_ms := floor(extract(epoch FROM clock_timestamp()) * 1000)::bigint;
            v_now_iso := to_char(clock_timestamp() AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.MS"Z"');
            v_msg := jsonb_build_object(
                'role', 'toolResult',
                'toolCallId', v_emit_call_id,
                'toolName', v_rec.tool_name,
                'content', jsonb_build_array(jsonb_build_object('type', 'text', 'text', v_content)),
                'details', jsonb_strip_nulls(jsonb_build_object(
                    'source', 'core_outcome_unknown',
                    'code', 'outcome_unknown',
                    'turn_id', v_rec.turn_id,
                    'dispatch', v_rec.dispatch,
                    'request_ref', v_rec.request_ref,
                    'act_id', v_rec.act_id
                )),
                'isError', true,
                'timestamp', v_now_ms
            );

            -- Replace any synthetic cutoff toolResult in place so transformMessages and replay-policy
            -- see outcome_unknown rather than keeping an earlier "not executed" placeholder.
            v_replaced := 0;
            IF NOT (v_is_reused AND v_has_real_result) THEN
                UPDATE talk.session_lines sl
                SET line = (
                    (sl.line::jsonb - 'message')
                    || jsonb_build_object('type', 'message', 'timestamp', v_now_iso, 'message', v_msg)
                )::text
                WHERE sl.conversation_id = v_rec.conversation_id
                  AND sl.seq > coalesce(v_call_seq, -1)
                  AND strpos(sl.line, '"toolResult"') > 0
                  AND strpos(sl.line, v_wire_call_id) > 0
                  AND (sl.line::jsonb -> 'message' ->> 'role') = 'toolResult'
                  AND (sl.line::jsonb -> 'message' ->> 'toolCallId') = v_wire_call_id
                  AND (
                      coalesce(sl.line::jsonb -> 'message' -> 'details' ->> 'source', '') IN (
                          'assistant_stop_error',
                          'assistant_stop_aborted',
                          'assistant_stop_skipped',
                          'assistant_stop_length',
                          'interrupt_skipped'
                      )
                      OR coalesce(sl.line::jsonb -> 'message' -> 'details' ->> 'synthetic', '') = 'true'
                      OR coalesce(sl.line::jsonb -> 'message' -> 'details' ->> '__synthetic', '') = 'true'
                      OR coalesce(sl.line::jsonb -> 'message' -> 'details' ->> '__interrupted', '') = 'true'
                  );
                GET DIAGNOSTICS v_replaced = ROW_COUNT;
            END IF;

            IF v_replaced = 0 THEN
                SELECT coalesce(max(seq) + 1, 0),
                       (SELECT sl2.line::jsonb ->> 'id' FROM talk.session_lines sl2
                        WHERE sl2.conversation_id = v_rec.conversation_id
                        ORDER BY sl2.seq DESC LIMIT 1)
                INTO v_next_seq, v_parent_id
                FROM talk.session_lines
                WHERE conversation_id = v_rec.conversation_id;

                v_line := jsonb_strip_nulls(jsonb_build_object(
                    'type', 'message',
                    'id', 'ou-' || replace(gen_random_uuid()::text, '-', ''),
                    'parentId', v_parent_id,
                    'timestamp', v_now_iso,
                    'message', v_msg
                ));
                INSERT INTO talk.session_lines (agent_id, conversation_id, seq, line)
                VALUES (v_rec.agent_id, v_rec.conversation_id, v_next_seq, v_line::text);
            END IF;
        END IF;
    END LOOP;
END $function$;
REVOKE ALL ON FUNCTION talk.settle_turn_calls(uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION talk.settle_turn_calls(uuid) TO lina_app;

CREATE OR REPLACE FUNCTION talk.recover_turns()
 RETURNS void
 LANGUAGE plpgsql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog'
AS $function$
DECLARE
    v_turn_id uuid;
BEGIN
    UPDATE talk.turns SET state = 'interrupted', ended_at = now()
    WHERE state IN ('queued', 'running') AND NOT talk.pending_routine(turns);

    FOR v_turn_id IN
        SELECT DISTINCT turn_id FROM talk.tool_calls WHERE state = 'staged' ORDER BY turn_id
    LOOP
        PERFORM talk.settle_turn_calls(v_turn_id);
    END LOOP;
END $function$;
