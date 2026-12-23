-- The model an app conversation keeps (lina#2291). Its first queued turn pins the agent's model, effort and context
-- window on the conversation, and later turns are queued on them until the owner switches the conversation. A turn also
-- keeps the window of the model it was queued on, so a switch behind a queued turn does not move that turn's window.
-- An app conversation that already has turns keeps the pair of its latest one. The store never recorded a window for a
-- turn, so the agent's window at the upgrade stands for it. NULL means not pinned: a conversation with no turn yet, and
-- every goal or agent-to-agent conversation, whose turns choose their model on their own. A turn's NULL window means
-- the agent's.
-- Rollback: ALTER TABLE talk.turns DROP COLUMN context_window; ALTER TABLE talk.conversations
--     DROP CONSTRAINT conversations_model_pin_check, DROP COLUMN model, DROP COLUMN reasoning_effort,
--     DROP COLUMN context_window;

ALTER TABLE talk.conversations
    ADD COLUMN model text,
    ADD COLUMN reasoning_effort text,
    ADD COLUMN context_window integer,
    ADD CONSTRAINT conversations_model_pin_check CHECK (
        num_nulls(model, reasoning_effort, context_window) IN (0, 3) AND (kind = 'app' OR model IS NULL));
ALTER TABLE talk.turns ADD COLUMN context_window integer;

UPDATE talk.conversations AS c
SET model = latest.model, reasoning_effort = latest.reasoning_effort, context_window = a.context_window
FROM (SELECT DISTINCT ON (t.conversation_id) t.conversation_id, t.model, t.reasoning_effort
      FROM talk.turns AS t ORDER BY t.conversation_id, t.seq DESC) AS latest,
    world.agents AS a
WHERE latest.conversation_id = c.conversation_id AND a.agent_id = c.agent_id AND c.kind = 'app';
