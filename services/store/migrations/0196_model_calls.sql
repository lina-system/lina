-- One row for every chat request the core sends to the gateway, with what the request was for (lina#1930).
-- memory.turns.usage keeps the usage of a turn's last call only; this table keeps each call, so a turn of ten tool
-- rounds counts ten, and a call outside a turn (a refiner, a sentence, a subagent) counts too. The usage read sums it.
-- A row holds no text of a request or a reply. lina_app writes a row and never changes or deletes one.
-- Rollback: DROP TABLE memory.model_calls;

-- One request. The event trigger (0014) gives it the agent policy; the ALTER below lets a call of no agent in.
CREATE TABLE memory.model_calls (
    call_id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    -- NULL: a call that belongs to no agent, as the voice check's comparing model does.
    agent_id text,
    purpose text NOT NULL CHECK (purpose IN (
        'turn', 'goal_turn', 'summary', 'extraction', 'promotion', 'consolidation', 'person', 'sentence',
        'subagent', 'comparison'
    )),
    -- The turn or the run the call was made for. No foreign key: the row records spend, and spend outlives the turn
    -- or run it measured.
    turn_id uuid,
    run_id uuid,
    model text NOT NULL,
    -- The gateway's last usage object, as it sent it. NULL when it sent none, as a call that failed does.
    usage jsonb CHECK (jsonb_typeof(usage) = 'object'),
    -- When the request was sent.
    started_at timestamptz NOT NULL,
    -- Until the reply was read whole or the call failed.
    duration_ms integer NOT NULL CHECK (duration_ms >= 0),
    -- Until the first chunk of text or of a tool call. NULL when none came.
    first_token_ms integer CHECK (first_token_ms >= 0),
    failed boolean NOT NULL,
    CHECK (num_nonnulls(turn_id, run_id) <= 1)
);
CREATE INDEX model_calls_agent_time ON memory.model_calls (agent_id, started_at);
CREATE INDEX model_calls_turn ON memory.model_calls (turn_id) WHERE turn_id IS NOT NULL;

-- A call of no agent is written and read in a transaction that has no agent, and an agent's never sees it.
ALTER POLICY lina_agent_rows ON memory.model_calls
    USING (agent_id IS NOT DISTINCT FROM public.lina_current_agent())
    WITH CHECK (agent_id IS NOT DISTINCT FROM public.lina_current_agent());

-- The schema's default privileges give lina_app every new table (0016); take the writes it must not have back.
REVOKE ALL ON memory.model_calls FROM lina_app;
GRANT SELECT, INSERT ON memory.model_calls TO lina_app;
