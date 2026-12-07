-- The lines of an engine session (lina#102). The core is the only store of a session's lines: the engine hands each
-- line over when it makes it, and the core keeps it as one row, so an engine killed at any moment loses nothing it
-- handed over and a reopened session starts a new engine from the stored lines. seq is the line's index, from 0; the
-- text is kept byte for byte, so a line is never cut at a newline, because it holds none. The event trigger (0014)
-- gives the table the agent policy, and the schema's default privileges (0016) give lina_app the writes a rewrite needs.
-- Rollback: DROP TABLE memory.session_lines;

CREATE TABLE memory.session_lines (
    agent_id text NOT NULL,
    conversation_id uuid NOT NULL,
    seq bigint NOT NULL CHECK (seq >= 0),
    line text NOT NULL,
    PRIMARY KEY (conversation_id, seq),
    FOREIGN KEY (conversation_id, agent_id)
        REFERENCES memory.conversations (conversation_id, agent_id)
);
