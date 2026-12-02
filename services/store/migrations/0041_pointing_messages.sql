-- Messages that point (lina#1364, build 5 contract design on lina#1099). A message of the Rust core can point at one item of
-- the work view or at one report, stored in its existing `native` column under the key `ref`, with its `kind` and
-- `id`. A card is an assistant message with no text that points at an item; a report in the chat is an assistant
-- message that points at a row of reports.report and holds the agent's line on what the person must do. These rows
-- have source core and uid core:<agent>:<hex>.

-- The core posts one card for each item in a conversation. The person's words point at an item as often as they like.
CREATE UNIQUE INDEX messages_one_card ON memory.messages (conversation_id, (native #>> '{ref,id}'))
    WHERE role = 'assistant' AND native #>> '{ref,kind}' = 'item';
