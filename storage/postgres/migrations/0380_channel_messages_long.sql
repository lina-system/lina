-- The long branch of memory.search_channels reads only the messages over 20,000 characters, which
-- channel_messages_grams (0285) leaves out. Without an index of their own every term read every message of the
-- searched rooms to find them (lina#1117). The key is the same as talk.messages_long.
-- Rollback: DROP INDEX memory.channel_messages_long;

CREATE INDEX channel_messages_long ON memory.channel_messages (message_id)
    WHERE length(text) > 20000;
