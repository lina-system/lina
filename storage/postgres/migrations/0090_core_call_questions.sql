-- A turn's questions come back in the conversation's history (lina#1555). A call that asks the person keeps what it
-- asked when it asks, and the answer when it comes: the option, or the person's own words, or no answer for a
-- question whose answer is not stored, as a skill variable's. An approval's answer is approve or reject, or the
-- person's words. No message is stored: the history reads these rows.
ALTER TABLE memory.tool_calls
    ADD COLUMN question jsonb,
    ADD COLUMN asked_at timestamptz,
    ADD COLUMN answer text,
    ADD COLUMN answered_at timestamptz,
    ADD CONSTRAINT tool_calls_asked CHECK ((question IS NULL) = (asked_at IS NULL)),
    ADD CONSTRAINT tool_calls_answered CHECK (answered_at IS NULL OR asked_at IS NOT NULL);
