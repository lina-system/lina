-- The result a routine reports for one run (lina#672): quiet when the check found nothing to tell, failed with a
-- reason when it could not finish. NULL on every run from before this column and on a run that reported neither.
-- talk.routine_hidden keeps a routine turn out of the conversation while it runs and after a quiet result, also when
-- the turn was stopped or cut off after that result.
-- Rollback: CREATE OR REPLACE VIEW world.agent_list from 0190; DROP FUNCTION talk.routine_turn(uuid);
-- DROP FUNCTION talk.routine_hidden(uuid, text);
-- DROP INDEX public.fires_turn; ALTER TABLE public.fires DROP CONSTRAINT fire_outcome, DROP COLUMN reason, DROP COLUMN outcome;

ALTER TABLE public.fires
    ADD COLUMN outcome text,
    ADD COLUMN reason text,
    ADD CONSTRAINT fire_outcome CHECK (
        CASE WHEN outcome IS NULL THEN reason IS NULL
             WHEN outcome = 'quiet' THEN reason IS NULL
             WHEN outcome = 'failed' THEN reason IS NOT NULL AND btrim(reason) <> ''
             ELSE false END);

CREATE INDEX fires_turn ON public.fires (turn_id);

CREATE FUNCTION talk.routine_hidden(id uuid, turn_state text) RETURNS boolean
    LANGUAGE sql STABLE STRICT AS $$
    SELECT EXISTS (SELECT FROM public.fires AS f WHERE f.turn_id = id
        AND (turn_state IN ('queued', 'running') OR (turn_state IN ('complete', 'interrupted') AND f.outcome = 'quiet')))
$$;
REVOKE ALL ON FUNCTION talk.routine_hidden(uuid, text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION talk.routine_hidden(uuid, text) TO lina_app;

-- Whether a routine fired the turn: its reply answers none of the person's waiting messages.
CREATE FUNCTION talk.routine_turn(id uuid) RETURNS boolean
    LANGUAGE sql STABLE STRICT AS $$
    SELECT EXISTS (SELECT FROM public.fires AS f WHERE f.turn_id = id)
$$;
REVOKE ALL ON FUNCTION talk.routine_turn(uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION talk.routine_turn(uuid) TO lina_app;

CREATE OR REPLACE VIEW world.agent_list AS
SELECT agent_id AS id,
       coalesce(nullif(display_name, ''), agent_id) AS name,
       specialty,
       (SELECT extract(epoch FROM max(m.ts))::float8
        FROM talk.conversations AS c
        JOIN talk.messages AS m ON m.conversation_id = c.conversation_id::text
        LEFT JOIN talk.turns AS t ON t.turn_id = m.turn_id
        WHERE c.agent_id = world.agents.agent_id
          AND c.kind = 'app'
          AND ((m.role = 'assistant' AND talk.routine_hidden(t.turn_id, t.state) IS NOT TRUE
                AND ((t.state IN ('complete', 'interrupted') AND m.content <> '')
                     OR NOT EXISTS (SELECT FROM public.fires f WHERE f.turn_id = m.turn_id)))
               OR (m.role = 'user' AND m.speaker = 'owner'))) AS last_message_at,
       model,
       CASE WHEN model IS NULL THEN NULL ELSE reasoning_effort END AS reasoning_effort,
       color
FROM world.agents
WHERE deleted_at IS NULL;
