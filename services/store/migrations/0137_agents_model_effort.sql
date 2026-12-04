-- GET /agents has to show an unset agent as null for both model and reasoning effort (lina#1747).
-- That read sets no agent, and memory.agents is row-level secure, so this view is what a shared read
-- can see. The view runs with the rights of the role that ran migrate, as it has since 0065. The stored
-- effort defaults to medium, which is not a choice the person made, so an agent with no model reads null.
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
       CASE WHEN model IS NULL THEN NULL ELSE reasoning_effort END AS reasoning_effort
FROM memory.agents
WHERE deleted_at IS NULL;
