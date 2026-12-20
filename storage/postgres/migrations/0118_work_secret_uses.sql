-- The record of secret uses (lina#1667, docs/design/secrets.md "What is recorded"): one row for each item an agent
-- used or changed, and a row never changes. Titles, labels and ids only: no value, no hash of a value and no length of
-- a value, since a hash of a short value can be searched and a length narrows a guess. A call id is unique within its
-- conversation only, so a call is named by both. A row is a run's, for a use at a claim, or a tool call's.
CREATE TABLE work.secret_uses (
    use_id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    at timestamptz NOT NULL DEFAULT now(),
    agent text NOT NULL REFERENCES memory.agents (agent_id),
    action text NOT NULL CHECK (action IN ('use','add','change','archive','delete','share')),
    title text NOT NULL CHECK (title <> ''),
    item text NOT NULL CHECK (item <> ''),
    field text CHECK (field <> ''),
    vault text NOT NULL CHECK (vault <> ''),
    run_id uuid REFERENCES work.runs (run_id),
    conversation_id uuid,
    call_id text,
    shared_with text[] CHECK (cardinality(shared_with) > 0),
    FOREIGN KEY (conversation_id, call_id) REFERENCES memory.tool_calls (conversation_id, call_id),
    CHECK ((field IS NOT NULL) = (action IN ('use','add','change'))),
    CHECK ((shared_with IS NOT NULL) = (action = 'share')),
    CHECK ((conversation_id IS NULL) = (call_id IS NULL)),
    CHECK ((run_id IS NULL) <> (call_id IS NULL)),
    CHECK (run_id IS NULL OR action = 'use')
);
GRANT SELECT, INSERT ON work.secret_uses TO lina_app;
