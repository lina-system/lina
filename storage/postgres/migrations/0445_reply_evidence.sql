-- A channel message as evidence on the to-do of its thread (lina#1595). Intake files an outside request as a to-do with
-- the request's thread and message id (public.intake_decisions). A later stored message of that thread is linked to
-- the open to-do, once, when the one who asked or the person wrote it. Anyone else in the thread links nothing.
-- A link is a goals.todo_evidence row of the kind `reply`, so the rules of 0282 hold for it as they are: only the
-- person ends a to-do that has one, and the row goes when its message goes. The row holds no text and no agent: the
-- excerpt is read from the message each time (goals.todo_replies), so it follows an edit and never outlives its
-- source. A reply says what was written, not that the to-do is settled, so goals.todo_evidence_shown, which the
-- person's check on several to-dos goes by, leaves it out. A to-do still has at most one line that settles it.
-- The core matches, no agent or model does: when a message is stored and when a request is filed, whichever comes
-- last, and again when a stored message is delivered with another sender, time, text or attachments. All run at commit
-- under the events lock, so of two at once the later sees the earlier, and the lock is the last one either takes.
-- A reply that comes, changes or goes is a `todo` event, so a board drops a withdrawn excerpt.
-- Existing rows stay as they are and no old message is matched.
-- Rollback: DROP TRIGGER attach_replies ON channels.messages; DROP TRIGGER attach_replies_again ON
--     channels.messages; DROP TRIGGER attach_replies ON public.intake_decisions; DROP TRIGGER
--     todo_evidence_changed ON goals.todo_evidence; DROP FUNCTION goals.attach_replies(), goals.todo_evidence_changed(),
--     goals.todo_replies(uuid); delete the `reply` rows; restore goals.todo_evidence_shown(uuid), the primary key, the
--     kind check and both NOT NULL as in 0282 and 0384; DROP FUNCTION
--     channels.thread_replies(text, text, text, bigint), channels.message_thread(bigint), channels.message_free(bigint),
--     channels.message_shown(bigint), channels.lock_named_messages(bigint[]);
--     DROP INDEX channels.rooms_key, goals.todo_evidence_settles; drop the constraint todo_evidence_reply_check.

ALTER TABLE goals.todo_evidence
    DROP CONSTRAINT todo_evidence_pkey,
    ADD CONSTRAINT todo_evidence_pkey PRIMARY KEY (todo_id, source, kind),
    DROP CONSTRAINT todo_evidence_kind_check,
    ADD CONSTRAINT todo_evidence_kind_check CHECK (kind IN ('approval_mail', 'sent_mail', 'approval_notice', 'reply')),
    ALTER COLUMN line DROP NOT NULL,
    ALTER COLUMN agent DROP NOT NULL,
    ADD CONSTRAINT todo_evidence_reply_check CHECK (
        (kind = 'reply') = (line IS NULL) AND (kind = 'reply') = (agent IS NULL)
    );
CREATE UNIQUE INDEX todo_evidence_settles ON goals.todo_evidence (todo_id) WHERE kind <> 'reply';

CREATE INDEX rooms_key ON channels.rooms (key);

-- The thread a stored message belongs to: its room. A mail thread is a room of its own, and no other channel stores
-- a thread inside a room.
CREATE FUNCTION channels.message_thread(message bigint) RETURNS text
    LANGUAGE sql STABLE SET search_path = pg_catalog, pg_temp
BEGIN ATOMIC
    SELECT r.key FROM channels.messages AS m JOIN channels.rooms AS r USING (room_id)
    WHERE m.message_id = message_thread.message;
END;
REVOKE ALL ON FUNCTION channels.message_thread(bigint) FROM PUBLIC;

-- The replies to message *asked_key* of *thread*, sent by *asked_by*: other messages of the same room, no older than it
-- (a mail's time can be in whole seconds), by the account that asked or by the person's own account, with
-- something in them. Messages from before the account was connected count like later ones (0384). A request not stored, or that someone else sent, has none.
-- Two own accounts can hold a copy of one room each; the first stored copy answers for both, so a message is not linked
-- twice. *stored* is the one message to look at: unless it is the request, no other is read, so a busy room is not read
-- again for each of its messages. A message that is being deleted is passed over: waiting for it under the events lock
-- could deadlock with the delete.
CREATE FUNCTION channels.thread_replies(thread text, asked_key text, asked_by text, stored bigint) RETURNS SETOF bigint
    LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    request record;
    candidates bigint[] := ARRAY[stored];
BEGIN
    SELECT q.message_id, q.room_id, q.ts, q.sender, r.account_id AS own INTO request
    FROM channels.rooms AS r
    JOIN channels.messages AS q USING (room_id)
    JOIN channels.accounts AS s ON s.account_id = q.sender
    WHERE r.key = thread AND NOT r.left_out AND q.key = asked_key
        AND lower(asked_by) IN (lower(s.key), lower(s.name), lower(s.mail))
    ORDER BY q.message_id
    LIMIT 1;
    IF NOT FOUND THEN
        RETURN;
    END IF;
    IF stored IS NULL OR stored = request.message_id THEN
        candidates := ARRAY(SELECT m.message_id FROM channels.messages AS m WHERE m.room_id = request.room_id);
    END IF;
    RETURN QUERY
    SELECT m.message_id
    FROM channels.messages AS m
    WHERE m.message_id = ANY (candidates) AND m.room_id = request.room_id
        AND m.message_id <> request.message_id AND m.ts >= request.ts
        AND m.sender IN (request.sender, request.own) AND (m.text ~ '\S' OR m.attachments <> '[]'::jsonb)
    FOR KEY SHARE SKIP LOCKED;
END $$;
REVOKE ALL ON FUNCTION channels.thread_replies(text, text, text, bigint) FROM PUBLIC;

-- Whether no other transaction is deleting the message, and none can until this one ends.
CREATE FUNCTION channels.message_free(message bigint) RETURNS boolean
    LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM FROM channels.messages AS m WHERE m.message_id = message_free.message
    FOR KEY SHARE SKIP LOCKED;
    RETURN FOUND;
END $$;
REVOKE ALL ON FUNCTION channels.message_free(bigint) FROM PUBLIC;

-- Locks the messages a forget names, in one order, before the forget takes the events lock: attach_replies below takes that
-- lock while its transaction still holds the row of the message it stored.
CREATE FUNCTION channels.lock_named_messages(ids bigint[]) RETURNS void
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM FROM channels.messages AS m WHERE m.message_id = ANY (ids) ORDER BY m.message_id FOR UPDATE;
END $$;
REVOKE ALL ON FUNCTION channels.lock_named_messages(bigint[]) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION channels.lock_named_messages(bigint[]) TO lina_app;

-- A stored message as the board may show it, and no row while it may not. A message with no text shows its attachments'
-- names.
CREATE FUNCTION channels.message_shown(message bigint)
    RETURNS TABLE (sender text, own boolean, at timestamptz, excerpt text)
    LANGUAGE sql STABLE SET search_path = pg_catalog, pg_temp
BEGIN ATOMIC
    SELECT coalesce(s.name, s.key), m.sender = r.account_id, m.ts,
        coalesce(nullif(memory.excerpt(m.text, '{}'), ''),
                 (SELECT string_agg(a.file ->> 'name', ', ') FROM jsonb_array_elements(m.attachments) AS a(file)), '')
    FROM channels.messages AS m
    JOIN channels.rooms AS r USING (room_id)
    JOIN channels.accounts AS s ON s.account_id = m.sender
    WHERE m.message_id = message_shown.message AND channels.shown(m.message_id);
END;
REVOKE ALL ON FUNCTION channels.message_shown(bigint) FROM PUBLIC;

-- As in 0384, without the replies.
CREATE OR REPLACE FUNCTION goals.todo_evidence_shown(todo uuid) RETURNS TABLE (kind text, line text)
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT e.kind, e.line
    FROM goals.todo_evidence AS e
    JOIN goals.todos AS w ON w.todo_id = e.todo_id
    WHERE e.todo_id = todo_evidence_shown.todo AND e.kind <> 'reply' AND w.shown_at IS NOT NULL
        AND channels.shown(e.source);
$$;

-- The replies linked to a to-do that the board may show, the newest ten: a busy room must not fill the list.
CREATE FUNCTION goals.todo_replies(todo uuid)
    RETURNS TABLE (message bigint, sender text, own boolean, at timestamptz, excerpt text)
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT e.source, m.sender, m.own, m.at, m.excerpt
    FROM goals.todo_evidence AS e
    JOIN goals.todos AS w ON w.todo_id = e.todo_id
    CROSS JOIN LATERAL channels.message_shown(e.source) AS m
    WHERE e.todo_id = todo_replies.todo AND e.kind = 'reply' AND w.shown_at IS NOT NULL
    ORDER BY m.at DESC, e.source DESC
    LIMIT 10;
$$;
REVOKE ALL ON FUNCTION goals.todo_replies(uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION goals.todo_replies(uuid) TO lina_app;

-- With the owner's rights: the one who files a request reads no channel message and writes no evidence. A message that
-- changed first loses the links that no longer hold, its own and, when it is a request, those of its replies; a link
-- or a linked message that another transaction holds is left as it is, since that one may still roll back.
CREATE FUNCTION goals.attach_replies() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    filed uuid;
    stored bigint;
    in_thread text;
    asked uuid[];
BEGIN
    PERFORM pg_advisory_xact_lock(hashtextextended('public.events', 0));
    IF TG_TABLE_NAME = 'intake_decisions' THEN
        filed := NEW.decision_id;
        in_thread := NEW.thread_key;
    ELSE
        stored := NEW.message_id;
        in_thread := channels.message_thread(stored);
    END IF;
    IF TG_OP = 'UPDATE' THEN
        asked := ARRAY(SELECT d.target_id FROM public.intake_decisions AS d
            WHERE d.thread_key = in_thread AND d.source_id = NEW.key AND d.source = 'outside' AND d.route = 'owner_todo');
        DELETE FROM goals.todo_evidence AS e USING (
            SELECT l.todo_id, l.source
            FROM goals.todo_evidence AS l
            WHERE l.kind = 'reply' AND (l.source = stored OR l.todo_id = ANY (asked))
                AND channels.message_thread(l.source) = in_thread AND channels.message_free(l.source)
                AND NOT EXISTS (
                    SELECT FROM public.intake_decisions AS d
                    CROSS JOIN LATERAL channels.thread_replies(d.thread_key, d.source_id, d.sender, l.source) AS r(reply)
                    WHERE d.target_id = l.todo_id AND d.thread_key = in_thread AND d.source = 'outside'
                        AND d.route = 'owner_todo' AND r.reply = l.source)
            FOR UPDATE OF l SKIP LOCKED
        ) AS stale
        WHERE e.todo_id = stale.todo_id AND e.source = stale.source AND e.kind = 'reply';
        INSERT INTO public.events (source, kind, id)
        SELECT 'goals', 'todo', e.todo_id::text FROM goals.todo_evidence AS e
        WHERE e.source = stored AND e.kind = 'reply';
    END IF;
    INSERT INTO goals.todo_evidence (todo_id, kind, source)
    SELECT w.todo_id, 'reply', r.reply
    FROM public.intake_decisions AS d
    JOIN goals.todos AS w ON w.todo_id = d.target_id AND w.state = 'open'
    CROSS JOIN LATERAL channels.thread_replies(d.thread_key, d.source_id, d.sender, stored) AS r(reply)
    WHERE d.thread_key = in_thread AND d.source = 'outside' AND d.route = 'owner_todo'
        AND (filed IS NULL OR d.decision_id = filed)
    ON CONFLICT DO NOTHING;
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION goals.attach_replies() FROM PUBLIC;

CREATE CONSTRAINT TRIGGER attach_replies AFTER INSERT ON channels.messages
    DEFERRABLE INITIALLY DEFERRED FOR EACH ROW
    EXECUTE FUNCTION goals.attach_replies();
CREATE CONSTRAINT TRIGGER attach_replies_again AFTER UPDATE OF sender, ts, text, attachments ON channels.messages
    DEFERRABLE INITIALLY DEFERRED FOR EACH ROW
    WHEN ((OLD.sender, OLD.ts, OLD.text, OLD.attachments)
        IS DISTINCT FROM (NEW.sender, NEW.ts, NEW.text, NEW.attachments))
    EXECUTE FUNCTION goals.attach_replies();
CREATE CONSTRAINT TRIGGER attach_replies AFTER INSERT ON public.intake_decisions
    DEFERRABLE INITIALLY DEFERRED FOR EACH ROW
    WHEN (NEW.source = 'outside' AND NEW.route = 'owner_todo' AND NEW.thread_key IS NOT NULL)
    EXECUTE FUNCTION goals.attach_replies();

CREATE FUNCTION goals.todo_evidence_changed() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM pg_advisory_xact_lock(hashtextextended('public.events', 0));
    INSERT INTO public.events (source, kind, id) VALUES ('goals', 'todo', coalesce(NEW.todo_id, OLD.todo_id)::text);
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION goals.todo_evidence_changed() FROM PUBLIC;
CREATE CONSTRAINT TRIGGER todo_evidence_changed AFTER INSERT OR DELETE ON goals.todo_evidence
    DEFERRABLE INITIALLY DEFERRED FOR EACH ROW
    EXECUTE FUNCTION goals.todo_evidence_changed();
