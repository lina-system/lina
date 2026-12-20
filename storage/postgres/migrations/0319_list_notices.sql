-- Each numbered list an agent sends is a notice of kind `list` (lina#7). `data` holds the conversation and message it was
-- sent in, its title, and for each number its text and the to-do it stands for; the person's numbered reply is written
-- through that row. Existing notices keep their kinds.
-- Rollback: DROP INDEX talk.notices_lists; a store that holds `list` rows keeps the wider check.

ALTER TABLE talk.notices DROP CONSTRAINT notices_kind_check;
ALTER TABLE talk.notices ADD CONSTRAINT notices_kind_check
    CHECK (kind IN ('word', 'secret_write', 'tool_failing', 'channel_failing', 'channel_silent', 'desk_failing', 'list'));
CREATE INDEX notices_lists ON talk.notices (agent, (data ->> 'conversation'), at DESC) WHERE kind = 'list';
