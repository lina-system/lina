-- The context of a conversation (lina#1078): beside the stored system prompt, the summary block that stands for its
-- older turns and the cut after which a request carries its turns raw. A request is the system prompt, the block
-- after it, and the messages of the turns whose seq is above after_turn. A compression sets all three and clears
-- stale in one UPDATE, so a request never sees a block without its cut. stale says the block holds what the store no
-- longer has: a deleted message under the cut clears the block, and the next request compresses before it is sent.
-- Rollback: recreate memory.messages_drop_summaries() as in 0068_memory_summaries.sql; ALTER TABLE
-- memory.conversations DROP COLUMN summary, DROP COLUMN after_turn, DROP COLUMN stale.

ALTER TABLE memory.conversations
    ADD COLUMN summary text,
    ADD COLUMN after_turn bigint,
    ADD COLUMN stale boolean NOT NULL DEFAULT false;

-- As 0068, and a message under the cut takes the block with it.
CREATE OR REPLACE FUNCTION memory.messages_drop_summaries() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    DELETE FROM memory.summaries AS s USING memory.turns AS t
    WHERE t.turn_id = OLD.turn_id AND s.conversation_id = t.conversation_id
        AND t.seq BETWEEN s.from_turn AND s.to_turn;
    UPDATE memory.conversations AS c SET summary = NULL, stale = true
    FROM memory.turns AS t
    WHERE t.turn_id = OLD.turn_id AND c.conversation_id = t.conversation_id AND t.seq <= c.after_turn;
    RETURN NULL;
END $$;
