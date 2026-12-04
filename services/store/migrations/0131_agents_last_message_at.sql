-- GET /agents names when the person's conversation with each agent last had a message (lina#1732).
-- That read sets no agent, and memory.messages is row-level secure, so the time is computed in this
-- view. The view runs with the rights of the role that ran migrate, as it has since 0065.
CREATE OR REPLACE VIEW work.agents AS
SELECT agent_id AS id,
       coalesce(nullif(display_name, ''), agent_id) AS name,
       specialty,
       (SELECT extract(epoch FROM max(m.ts))::float8
        FROM memory.conversations AS c
        JOIN memory.messages AS m ON m.conversation_id = c.conversation_id::text
        WHERE c.agent_id = memory.agents.agent_id
          AND c.kind = 'app'
          AND (m.role = 'assistant' OR (m.role = 'user' AND m.speaker = 'owner'))) AS last_message_at
FROM memory.agents
WHERE model IS NOT NULL AND deleted_at IS NULL;
