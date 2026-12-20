-- Every figure in a final answer is linked to its passage, tool data, or calculation and checked by the core (lina#151).
CREATE TABLE talk.figure_checks (
    check_id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    turn_id uuid NOT NULL,
    conversation_id uuid NOT NULL,
    agent_id text NOT NULL,
    message_id bigint REFERENCES talk.messages (message_id) ON DELETE CASCADE,
    position integer NOT NULL CHECK (position >= 0),
    figure text NOT NULL CHECK (btrim(figure) <> ''),
    link text,
    resolved_link text,
    kind text NOT NULL CHECK (kind IN ('passage', 'data', 'calculated')),
    status text NOT NULL CHECK (status IN ('matched', 'rounded', 'not_found', 'differs', 'unlinked')),
    answer_value text,
    source_value text,
    reason text,
    published_on date,
    period_start date,
    period_end date,
    read_at timestamptz,
    source_times jsonb NOT NULL DEFAULT '[]'::jsonb CHECK (jsonb_typeof(source_times) = 'array'),
    carried_turn_id uuid REFERENCES talk.turns (turn_id),
    FOREIGN KEY (turn_id, agent_id) REFERENCES talk.turns (turn_id, agent_id) ON DELETE CASCADE,
    FOREIGN KEY (conversation_id, agent_id) REFERENCES talk.conversations (conversation_id, agent_id) ON DELETE CASCADE,
    CHECK (
        (period_start IS NULL AND period_end IS NULL) OR
        (period_start IS NOT NULL AND period_end IS NOT NULL AND period_start <= period_end)
    ),
    CHECK (status <> 'differs' OR kind = 'calculated'),
    CHECK (status <> 'differs' OR (answer_value IS NOT NULL AND source_value IS NOT NULL AND reason IS NOT NULL)),
    CHECK (status <> 'not_found' OR (answer_value IS NOT NULL AND reason IS NOT NULL))
);
CREATE INDEX figure_checks_turn ON talk.figure_checks (turn_id, position);
CREATE INDEX figure_checks_unlinked ON talk.figure_checks (conversation_id, turn_id)
    WHERE status = 'unlinked' AND carried_turn_id IS NULL;

REVOKE ALL ON talk.figure_checks FROM lina_app;
GRANT SELECT, INSERT, UPDATE (carried_turn_id) ON talk.figure_checks TO lina_app;
