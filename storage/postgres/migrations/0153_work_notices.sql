-- A notice is one line an agent tells the person (lina#1655): never a to-do and never a card. The agent's own word
-- holds its sentence; a core event holds its data, and the agent's sentence comes after it, off the turn, so the core
-- writes no sentence of its own for the person. `sentence` NULL is owed (not asked yet), '' asked once with none kept.
-- item_id names a goal, a task or a to-do, so it has no foreign key. `at` is clock_timestamp(), so two notices of one
-- transaction read in the order they were written. The partial index is the claim's, which every goal pass runs.
CREATE TABLE work.notices (
    notice_id uuid PRIMARY KEY,
    at timestamptz NOT NULL DEFAULT clock_timestamp(),
    agent text NOT NULL REFERENCES memory.agents (agent_id),
    kind text NOT NULL CHECK (kind IN ('word','secret_write','tool_failing')),
    data jsonb,
    sentence text,
    item_id uuid,
    read_at timestamptz,
    CHECK ((data IS NULL) = (kind = 'word')),
    CHECK (kind <> 'word' OR coalesce(sentence, '') <> '')
);
CREATE INDEX notices_owed ON work.notices (agent) WHERE sentence IS NULL;
GRANT SELECT, INSERT, UPDATE ON work.notices TO lina_app;
