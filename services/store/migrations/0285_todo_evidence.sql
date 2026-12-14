-- Evidence on a to-do of the person (lina#56). A stored message that settles a to-do is recorded beside it: which of
-- three kinds it is, the message, and one line of what was seen. Evidence never ends the to-do. Outside messages are
-- untrusted data, so a forged mail must not close the person's items, and todos_person_ends holds two rules for
-- every writer:
--   a to-do with evidence ends only by the person;
--   an agent never ends a to-do the person opened, with or without a row here. Whatever the agent names as the
--   source, evidence, earlier talk or a message of this turn, its word is not the person's check. The person's own
--   check ends it as before, and so do an agent's own question, a clarification and an approval card.
-- The row holds no text of the message and goes when its message goes (a room left out, a source deleted), so the
-- line never outlives what it was drawn from; the to-do and the person's own check stay as they were.
-- lina_app reads the table and writes none of it: no record yet says which stored message an agent may read in the
-- original, and reading a line drawn from a message is not that. A to-do from before this table has no row.
-- goals.todo_evidence_shown is what the board may show of it, and what the person may check off with others: the
-- evidence of a to-do already shown to the person, while its source still stands, a message of a room the person did
-- not leave out, read through their own account, on a channel no machine is held on (a refused sign-in or grant, a
-- challenge, signed out). A to-do still held back and a hold on the channel hide the line and remove nothing: the row
-- is there again once the to-do is shown or the hold is lifted, and the two rules hold meanwhile.
-- Rollback: DROP TRIGGER todos_person_ends ON goals.todos; DROP FUNCTION goals.todos_person_ends(),
--     goals.todo_evidence_shown(uuid); DROP TABLE goals.todo_evidence;

CREATE TABLE goals.todo_evidence (
    todo_id uuid PRIMARY KEY REFERENCES goals.todos (todo_id) ON DELETE CASCADE,
    kind text NOT NULL CHECK (kind IN ('approval_mail', 'sent_mail', 'approval_notice')),
    source bigint NOT NULL REFERENCES memory.channel_messages (message_id) ON DELETE CASCADE,
    line text NOT NULL CHECK (length(line) > 0),
    agent text NOT NULL REFERENCES world.agents (agent_id),
    at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX todo_evidence_source ON goals.todo_evidence (source);
GRANT SELECT ON goals.todo_evidence TO lina_app;

CREATE FUNCTION goals.todos_person_ends() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF EXISTS (SELECT FROM goals.todo_evidence AS e WHERE e.todo_id = NEW.todo_id) THEN
        RAISE EXCEPTION 'a to-do with evidence ends only by the person' USING ERRCODE = 'check_violation';
    END IF;
    IF NEW.opened_by = 'person' AND NEW.ended_by = 'agent' THEN
        RAISE EXCEPTION 'an agent does not end the person''s own to-do' USING ERRCODE = 'check_violation';
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER todos_person_ends BEFORE UPDATE OF state ON goals.todos
    FOR EACH ROW WHEN (OLD.state = 'open' AND NEW.state = 'done' AND NEW.ended_by IS DISTINCT FROM 'person')
    EXECUTE FUNCTION goals.todos_person_ends();

CREATE FUNCTION goals.todo_evidence_shown(todo uuid) RETURNS TABLE (kind text, line text)
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT e.kind, e.line
    FROM goals.todo_evidence AS e
    JOIN goals.todos AS w ON w.todo_id = e.todo_id
    JOIN memory.channel_messages AS m ON m.message_id = e.source
    JOIN memory.channel_rooms AS r ON r.room_id = m.room_id
    JOIN memory.channel_accounts AS own ON own.account_id = r.account_id
    WHERE e.todo_id = todo_evidence_shown.todo AND w.shown_at IS NOT NULL
        AND NOT r.left_out AND own.read_since IS NOT NULL
        AND NOT EXISTS (SELECT FROM memory.channel_passes AS p WHERE p.channel = own.channel AND p.held_at IS NOT NULL);
$$;
REVOKE ALL ON FUNCTION goals.todo_evidence_shown(uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION goals.todo_evidence_shown(uuid) TO lina_app;
