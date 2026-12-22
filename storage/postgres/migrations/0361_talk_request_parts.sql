-- Explicit remaining parts of owner requests in ordinary app conversations (lina#1627).
-- Rollback: DROP TABLE talk.request_parts;

CREATE TABLE talk.request_parts (
    part_id uuid PRIMARY KEY,
    conversation_id uuid NOT NULL,
    agent_id text NOT NULL,
    origin_turn_id uuid REFERENCES talk.turns (turn_id) ON DELETE SET NULL,
    origin_message_id bigint REFERENCES talk.messages (message_id) ON DELETE SET NULL,
    updated_turn_id uuid REFERENCES talk.turns (turn_id) ON DELETE SET NULL,
    updated_message_id bigint REFERENCES talk.messages (message_id) ON DELETE SET NULL,
    key text NOT NULL CHECK (btrim(key) <> ''),
    label text NOT NULL CHECK (btrim(label) <> ''),
    scope text NOT NULL DEFAULT '',
    source_ref text NOT NULL CHECK (btrim(source_ref) <> ''),
    revision integer NOT NULL DEFAULT 1 CHECK (revision >= 1),
    state text NOT NULL CHECK (state IN ('open', 'held', 'complete', 'replaced', 'cancelled')),
    replaced_by uuid REFERENCES talk.request_parts (part_id) ON DELETE SET NULL,
    hold_reason text,
    release_when text,
    linked_kind text CHECK (linked_kind IN ('goal', 'todo', 'question', 'decision')),
    linked_id text,
    carried_turn_id uuid REFERENCES talk.turns (turn_id) ON DELETE SET NULL,
    carried_revision integer,
    prev_carried_revision integer,
    stopped_at timestamptz,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (conversation_id, key),
    FOREIGN KEY (conversation_id, agent_id) REFERENCES talk.conversations (conversation_id, agent_id) ON DELETE CASCADE,
    CHECK (state <> 'replaced' OR replaced_by IS NOT NULL),
    CHECK (state <> 'held' OR (hold_reason IS NOT NULL AND btrim(hold_reason) <> '')),
    CHECK ((linked_kind IS NULL) = (linked_id IS NULL)),
    CHECK (linked_id IS NULL OR btrim(linked_id) <> '')
);

CREATE INDEX request_parts_active
    ON talk.request_parts (conversation_id, state, created_at, part_id)
    WHERE state IN ('open', 'held');

REVOKE ALL ON talk.request_parts FROM lina_app;
GRANT SELECT, INSERT, UPDATE ON talk.request_parts TO lina_app;
