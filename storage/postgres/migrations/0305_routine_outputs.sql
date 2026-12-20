CREATE TABLE memory.routine_bindings (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    routine_id uuid NOT NULL REFERENCES public.routines,
    revision bigint NOT NULL,
    agent_id text NOT NULL,
    conversation_id uuid NOT NULL,
    cron text NOT NULL,
    zone text NOT NULL,
    account_id bigint NOT NULL REFERENCES memory.channel_accounts,
    holder text NOT NULL CHECK (holder = 'owner'),
    output text NOT NULL CHECK (btrim(output) <> ''),
    FOREIGN KEY (conversation_id, agent_id) REFERENCES talk.conversations (conversation_id, agent_id),
    UNIQUE (routine_id, revision, output),
    UNIQUE (id, agent_id)
);

CREATE TABLE memory.routine_periods (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    agent_id text NOT NULL,
    binding_id bigint NOT NULL,
    starts_at timestamptz NOT NULL,
    ends_at timestamptz NOT NULL CHECK (ends_at > starts_at),
    gap text CHECK (gap IN ('missing_value','read_failed','unrecoverable')),
    FOREIGN KEY (binding_id, agent_id) REFERENCES memory.routine_bindings (id, agent_id),
    UNIQUE (binding_id, starts_at, ends_at),
    UNIQUE (id, agent_id)
);

CREATE TABLE memory.routine_evidence (
    period_id bigint NOT NULL,
    agent_id text NOT NULL,
    turn_id uuid NOT NULL,
    conversation_id uuid NOT NULL,
    account_id bigint NOT NULL,
    source_id bigint NOT NULL,
    holder text NOT NULL CHECK (holder = 'owner'),
    FOREIGN KEY (period_id, agent_id) REFERENCES memory.routine_periods (id, agent_id),
    value bigint NOT NULL,
    PRIMARY KEY (period_id, agent_id, turn_id, source_id, value)
);

CREATE TABLE memory.routine_records (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    agent_id text NOT NULL,
    period_id bigint NOT NULL UNIQUE,
    turn_id uuid NOT NULL,
    source_id bigint NOT NULL,
    value bigint NOT NULL,
    backfilled boolean NOT NULL,
    CONSTRAINT verified_output FOREIGN KEY (period_id, agent_id, turn_id, source_id, value)
        REFERENCES memory.routine_evidence (period_id, agent_id, turn_id, source_id, value)
);

REVOKE ALL ON memory.routine_bindings, memory.routine_periods, memory.routine_evidence,
    memory.routine_records FROM lina_app, PUBLIC;
GRANT SELECT ON memory.routine_bindings TO lina_app;
GRANT SELECT (period_id, agent_id, turn_id, conversation_id, account_id, source_id, holder) ON memory.routine_evidence TO lina_app;
GRANT SELECT, INSERT, UPDATE (gap) ON memory.routine_periods TO lina_app;
GRANT INSERT, SELECT (id, agent_id, period_id, turn_id, source_id, backfilled)
    ON memory.routine_records TO lina_app;
