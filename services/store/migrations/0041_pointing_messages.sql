-- Messages that point (lina#1364, build 5 contract design on lina#1099). A message of the Rust core can point at one item of
-- the work view or at one report, stored in its existing `native` column under the key `ref`, with its `kind` and
-- `id`. A card is an assistant message with no text that points at an item; a report in the chat is an assistant
-- message that points at a row of reports.report and holds the agent's line on what the person must do. These rows
-- have source core and uid core:<agent>:<hex>.

-- The core posts one card for each item in a conversation. The person's words point at an item as often as they like.
CREATE UNIQUE INDEX messages_one_card ON memory.messages (conversation_id, (native #>> '{ref,id}'))
    WHERE role = 'assistant' AND native #>> '{ref,kind}' = 'item';

-- Report rows carry the agent policy, and GET /reports/{id} names no agent, so the core asks who wrote a report and
-- then reads it with that agent's rights. Like memory.recover_turns, it runs with the rights of the role that ran
-- migrate, which must be a superuser or have BYPASSRLS to see every agent's reports.
CREATE FUNCTION reports.author(report text) RETURNS text
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog AS $$
    SELECT agent_id FROM reports.report WHERE report_id = author.report $$;
REVOKE ALL ON FUNCTION reports.author(text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION reports.author(text) TO lina_app;
