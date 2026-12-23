-- Habits of one agent, each derived from two or more corrections of its work that ask for the same change (lina#2573).
-- A habit holds none of the person's words: its text and its reach are read from its source corrections, so what a
-- source gave goes with the source. It applies while no objection ended it and at least two sources are left. It is
-- never a row of memory.standing_rules.
-- Zero existing rows change. A work correction recorded from now on carries `detail.reach`: the recipient and the
-- goal it was made for, and as `kind` whether it is about how the person works (`general`), depends on the recipient
-- (`recipient`) or is `unknown`, each as far as it was told. One recorded before has none and never counts toward a habit.
-- Rollback: drop the two triggers on talk.messages, talk.withdraw_message_correction, memory.withdraw_correction,
-- memory.end_habit, memory.keep_habit and memory.lock_habits, then memory.habit_sources and memory.habits.

CREATE TABLE memory.habits (
    habit_id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    agent_id text NOT NULL,
    holder text NOT NULL DEFAULT public.lina_current_person() CHECK (holder = 'owner'),
    created_at timestamptz NOT NULL DEFAULT now(),
    -- The person's message that objected to it.
    ended_by_uid text,
    ended_at timestamptz,
    CHECK ((ended_at IS NULL) = (ended_by_uid IS NULL))
);
REVOKE ALL ON memory.habits FROM lina_app;
GRANT SELECT ON memory.habits TO lina_app;
SELECT public.lina_apply_holder_rls('memory.habits'::regclass);

-- The primary key lets a correction, and so a message, count once and toward one habit only.
CREATE TABLE memory.habit_sources (
    correction_id uuid PRIMARY KEY REFERENCES memory.corrections (correction_id),
    habit_id uuid NOT NULL REFERENCES memory.habits (habit_id),
    agent_id text NOT NULL,
    holder text NOT NULL DEFAULT public.lina_current_person() CHECK (holder = 'owner')
);
CREATE INDEX habit_sources_habit ON memory.habit_sources (habit_id);
REVOKE ALL ON memory.habit_sources FROM lina_app;
GRANT SELECT ON memory.habit_sources TO lina_app;
SELECT public.lina_apply_holder_rls('memory.habit_sources'::regclass);

-- The agent says that two of its work corrections ask for the same change; this checks everything that can be checked
-- and joins them. Calls of one agent run one after another, so corrections stored at the same time meet in one habit.
CREATE FUNCTION memory.keep_habit(p_correction uuid, p_earlier uuid)
RETURNS TABLE (outcome text, habit uuid)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    caller text := public.lina_current_agent();
    source record;
    live integer := 0;
    own uuid;
    prior uuid;
    kept uuid;
BEGIN
    IF caller IS NULL OR public.lina_current_person() IS DISTINCT FROM 'owner' THEN
        RAISE EXCEPTION 'a habit comes from the owner''s corrections of one agent' USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF p_correction = p_earlier THEN
        RETURN QUERY SELECT 'same_message', NULL::uuid;
        RETURN;
    END IF;
    PERFORM memory.lock_habits();

    -- The lock on each message holds off its forgetting until the sources are stored, and then the trigger finds them.
    FOR source IN
        SELECT c.message_uid, c.conversation_id FROM memory.corrections AS c
        WHERE c.correction_id IN (p_correction, p_earlier) AND c.agent_id = caller AND c.holder = 'owner'
          AND c.about = 'work' AND c.detail ? 'reach'
        ORDER BY c.correction_id
    LOOP
        PERFORM FROM talk.lock_style_message_source(caller, source.message_uid, source.conversation_id);
        IF FOUND THEN
            live := live + 1;
        END IF;
    END LOOP;
    IF live < 2 THEN
        RETURN QUERY SELECT 'missing', NULL::uuid;
        RETURN;
    END IF;

    SELECT s.habit_id INTO own FROM memory.habit_sources AS s WHERE s.correction_id = p_correction;
    SELECT s.habit_id INTO prior FROM memory.habit_sources AS s WHERE s.correction_id = p_earlier;
    IF own <> prior THEN
        RETURN QUERY SELECT 'other_habit', NULL::uuid;
        RETURN;
    END IF;
    kept := coalesce(own, prior);
    IF EXISTS (SELECT FROM memory.habits AS h WHERE h.habit_id = kept AND h.ended_at IS NOT NULL) THEN
        RETURN QUERY SELECT 'objected', NULL::uuid;
        RETURN;
    END IF;
    -- Only corrections that are all general join across recipients. An unknown reach keeps the narrower one.
    IF (SELECT count(DISTINCT memory.name_key(c.detail #>> '{reach,recipient}')) > 1
               AND NOT bool_and(c.detail #>> '{reach,kind}' IS NOT DISTINCT FROM 'general')
        FROM memory.corrections AS c
        WHERE c.correction_id IN (p_correction, p_earlier)
           OR c.correction_id IN (SELECT s.correction_id FROM memory.habit_sources AS s WHERE s.habit_id = kept)) THEN
        RETURN QUERY SELECT 'other_recipient', NULL::uuid;
        RETURN;
    END IF;

    IF kept IS NULL THEN
        INSERT INTO memory.habits (agent_id, holder) VALUES (caller, 'owner') RETURNING habit_id INTO kept;
    END IF;
    INSERT INTO memory.habit_sources (correction_id, habit_id, agent_id, holder)
        VALUES (p_earlier, kept, caller, 'owner'), (p_correction, kept, caller, 'owner')
        ON CONFLICT (correction_id) DO NOTHING;
    RETURN QUERY SELECT 'kept', kept;
END $$;

-- Taken before the turn's message is locked: two turns that each name the other's correction would otherwise wait for
-- each other.
CREATE FUNCTION memory.lock_habits() RETURNS void
LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT pg_advisory_xact_lock(hashtextextended('memory.habits:' || public.lina_current_agent(), 0));
$$;

-- One objection ends a habit for good. Its sources stay, so the same corrections cannot make it again.
CREATE FUNCTION memory.end_habit(p_habit uuid, p_message_uid text) RETURNS boolean
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    UPDATE memory.habits SET ended_at = now(), ended_by_uid = p_message_uid
        WHERE habit_id = p_habit AND agent_id = public.lina_current_agent()
          AND holder = public.lina_current_person() AND ended_at IS NULL;
    RETURN FOUND;
END $$;

REVOKE ALL ON FUNCTION memory.keep_habit(uuid, uuid), memory.lock_habits(), memory.end_habit(uuid, text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.keep_habit(uuid, uuid), memory.lock_habits(), memory.end_habit(uuid, text) TO lina_app;

-- A message that was forgotten, deleted or rewritten is no source any more, and its correction keeps no reach.
CREATE FUNCTION memory.withdraw_correction(p_agent text, p_message_uid text) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    DELETE FROM memory.habit_sources AS s USING memory.corrections AS c
        WHERE c.correction_id = s.correction_id AND c.about = 'work'
          AND c.agent_id = p_agent AND c.message_uid = p_message_uid;
    UPDATE memory.corrections SET detail = detail - 'reach'
        WHERE about = 'work' AND agent_id = p_agent AND message_uid = p_message_uid AND detail ? 'reach';
END $$;
REVOKE ALL ON FUNCTION memory.withdraw_correction(text, text) FROM PUBLIC, lina_app;

CREATE FUNCTION talk.withdraw_message_correction() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM memory.withdraw_correction(OLD.agent_id, OLD.uid);
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION talk.withdraw_message_correction() FROM PUBLIC, lina_app;
CREATE TRIGGER withdraw_correction_on_update AFTER UPDATE OF forgotten_at, content ON talk.messages
    FOR EACH ROW WHEN ((OLD.forgotten_at IS NULL AND NEW.forgotten_at IS NOT NULL) OR OLD.content IS DISTINCT FROM NEW.content)
    EXECUTE FUNCTION talk.withdraw_message_correction();
CREATE TRIGGER withdraw_correction_on_delete AFTER DELETE ON talk.messages
    FOR EACH ROW EXECUTE FUNCTION talk.withdraw_message_correction();
