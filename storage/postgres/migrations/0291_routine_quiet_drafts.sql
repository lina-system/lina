-- A quiet routine result needs evidence (lina#1276). routine_no_update now only asks for a quiet finish: the run's
-- draft stays out of the conversation from then on. The result is settled when the turn ends, however it ends
-- (completed, stopped, cut off by a restart, or failed): quiet when every call of the turn other than the quiet request
-- got its own result and none failed, else failed with a reason that names the first such call. A failure reported
-- first keeps its reason. A run that recorded quiet before this migration and has not ended is settled the same way.
-- Rollback: DROP TRIGGER routine_settle ON talk.turns; DROP FUNCTION talk.routine_settle();
-- CREATE OR REPLACE FUNCTION talk.routine_hidden from 0287;
-- ALTER TABLE public.fires DROP CONSTRAINT fire_quiet, DROP COLUMN quiet;

ALTER TABLE public.fires ADD COLUMN quiet boolean NOT NULL DEFAULT false;
UPDATE public.fires SET quiet = true WHERE outcome = 'quiet';
UPDATE public.fires AS f SET outcome = NULL FROM talk.turns AS t
    WHERE t.turn_id = f.turn_id AND f.outcome = 'quiet' AND t.state IN ('queued', 'running');
ALTER TABLE public.fires ADD CONSTRAINT fire_quiet CHECK (outcome IS DISTINCT FROM 'quiet' OR quiet);

CREATE OR REPLACE FUNCTION talk.routine_hidden(id uuid, turn_state text) RETURNS boolean
    LANGUAGE sql STABLE STRICT AS $$
    SELECT EXISTS (SELECT FROM public.fires AS f WHERE f.turn_id = id
        AND (turn_state IN ('queued', 'running') OR f.quiet))
$$;

CREATE FUNCTION talk.routine_settle() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    gap text;
    settled uuid;
BEGIN
    SELECT format(CASE WHEN result.message_id IS NULL THEN '%s returned no result before the run ended.'
                       ELSE '%s failed.' END,
                  CASE WHEN call.name ~ '^[A-Za-z][A-Za-z0-9_.-]{0,63}$' THEN format('The %s call', call.name)
                       ELSE 'A call' END)
    INTO gap
    FROM talk.messages AS made
        CROSS JOIN LATERAL jsonb_array_elements(made.tool_calls) WITH ORDINALITY AS c (value, n)
        CROSS JOIN LATERAL (SELECT c.value ->> 'id' AS id, c.value -> 'function' ->> 'name' AS name) AS call
        -- A retried model call can reuse an id, so a result answers the latest call with its id made before it.
        LEFT JOIN LATERAL (SELECT t.message_id, t.native FROM talk.messages AS t
            WHERE t.turn_id = NEW.turn_id AND t.role = 'tool' AND t.tool_call_id = call.id
                AND t.message_id > made.message_id
                AND NOT EXISTS (SELECT FROM talk.messages AS again
                    WHERE again.turn_id = NEW.turn_id AND again.role = 'assistant'
                        AND again.message_id > made.message_id AND again.message_id < t.message_id
                        AND again.tool_calls @> jsonb_build_array(jsonb_build_object('id', call.id)))
            ORDER BY t.message_id LIMIT 1) AS result ON true
    WHERE made.turn_id = NEW.turn_id AND made.role = 'assistant' AND jsonb_typeof(made.tool_calls) = 'array'
        AND call.name IS DISTINCT FROM 'routine_no_update'
        AND (result.message_id IS NULL OR coalesce((result.native ->> 'failed')::boolean, false))
    ORDER BY made.message_id, c.n
    LIMIT 1;
    UPDATE public.fires SET outcome = CASE WHEN gap IS NULL THEN 'quiet' ELSE 'failed' END, reason = gap
    WHERE turn_id = NEW.turn_id AND quiet AND outcome IS NULL
    RETURNING routine_id INTO settled;
    IF settled IS NOT NULL THEN
        PERFORM pg_advisory_xact_lock(hashtextextended('public.events', 0));
        INSERT INTO public.events (source, kind, id) VALUES ('goals', 'routine', settled::text);
    END IF;
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION talk.routine_settle() FROM PUBLIC;
CREATE TRIGGER routine_settle AFTER UPDATE OF state ON talk.turns
    FOR EACH ROW WHEN (OLD.state IN ('queued', 'running') AND NEW.state NOT IN ('queued', 'running'))
    EXECUTE FUNCTION talk.routine_settle();
