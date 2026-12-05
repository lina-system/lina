-- color is last: CREATE OR REPLACE VIEW can only add a column there.
ALTER TABLE memory.agents ADD COLUMN color text CHECK (color IS NULL OR color ~ '^#[0-9A-Fa-f]{6}$');

CREATE OR REPLACE VIEW work.agents AS
SELECT agent_id AS id,
       coalesce(nullif(display_name, ''), agent_id) AS name,
       specialty,
       (SELECT extract(epoch FROM max(m.ts))::float8
        FROM memory.conversations AS c
        JOIN memory.messages AS m ON m.conversation_id = c.conversation_id::text
        WHERE c.agent_id = memory.agents.agent_id
          AND c.kind = 'app'
          AND (m.role = 'assistant' OR (m.role = 'user' AND m.speaker = 'owner'))) AS last_message_at,
       model,
       CASE WHEN model IS NULL THEN NULL ELSE reasoning_effort END AS reasoning_effort,
       color
FROM memory.agents
WHERE deleted_at IS NULL;
