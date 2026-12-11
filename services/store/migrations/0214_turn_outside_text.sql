-- A turn that read outside text (lina#575): the tool and the call that first brought in a web page, a search result or
-- another tool's answer. Null: the turn read none, or ran before these columns.
ALTER TABLE talk.turns
    ADD COLUMN outside_tool text,
    ADD COLUMN outside_call text;
