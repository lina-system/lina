-- The Rust core's conversations and turns (lina#1029, build 1 design on lina#1033). An agent is a row of
-- memory.agents with its model and settings, written by `lina-core agent set`. The core keeps one app conversation
-- per agent; each turn is one row whose state is the turn's state machine (one running turn per conversation), and
-- each message of a turn is a row of memory.messages that names its turn. All three carry agent_id, so row-level
-- security (lina_agent_rows) applies.

-- Agents become rows with a small config. A row with no model is not an agent the core serves.
ALTER TABLE memory.agents
    ADD COLUMN model text,
    ADD COLUMN reasoning_effort text NOT NULL DEFAULT 'medium'
        CHECK (reasoning_effort IN ('none','minimal','low','medium','high','xhigh','max')),
    ADD COLUMN persona text NOT NULL DEFAULT '',
    ADD COLUMN timezone text NOT NULL DEFAULT 'UTC';
GRANT SELECT ON memory.agents TO lina_app;

CREATE TABLE memory.conversations (
    conversation_id uuid PRIMARY KEY,
    agent_id text NOT NULL REFERENCES memory.agents (agent_id),
    kind text NOT NULL CHECK (kind IN ('app')),
    system_prompt text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (agent_id, kind),
    UNIQUE (conversation_id, agent_id)
);

CREATE TABLE memory.turns (
    turn_id uuid PRIMARY KEY,
    agent_id text NOT NULL,
    conversation_id uuid NOT NULL,
    seq bigint GENERATED ALWAYS AS IDENTITY,
    state text NOT NULL CHECK (state IN ('queued','running','complete','failed','interrupted')),
    model text NOT NULL,
    reasoning_effort text NOT NULL,
    usage jsonb,
    error text,
    created_at timestamptz NOT NULL DEFAULT now(),
    ended_at timestamptz,
    UNIQUE (turn_id, agent_id),
    FOREIGN KEY (conversation_id, agent_id)
        REFERENCES memory.conversations (conversation_id, agent_id)
);
CREATE UNIQUE INDEX turns_one_running ON memory.turns (conversation_id) WHERE state = 'running';
CREATE INDEX turns_conversation_seq ON memory.turns (conversation_id, seq);

ALTER TABLE memory.messages
    ADD COLUMN turn_id uuid,
    ADD CONSTRAINT messages_turn FOREIGN KEY (turn_id, agent_id)
        REFERENCES memory.turns (turn_id, agent_id);
CREATE INDEX messages_turn ON memory.messages (turn_id) WHERE turn_id IS NOT NULL;
