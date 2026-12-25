-- Habits of one agent, each derived from two or more corrections of its work that ask for the same change (lina#2573).
-- A habit holds none of the person's words: its text and its reach are read from its source corrections, so what a
-- source gave goes with the source. It applies until an objection ends it, and its row goes when a withdrawn source
-- leaves fewer than two or would widen it. It is never a row of memory.standing_rules.
-- Zero existing rows change. A work correction recorded from now on carries `detail.reach`: the recipient and the
-- goal it was made for, and as `kind` whether it is about how the person works (`general`), depends on the recipient
-- (`recipient`) or is `unknown`, each as far as it was told. One recorded before has none and never counts toward a habit.
-- Rollback: drop the two triggers on talk.messages, talk.withdraw_message_correction, memory.withdraw_correction,
-- memory.end_habit, memory.keep_habit, memory.lock_habits, memory.correction_reach and talk.same_instruction, then
-- memory.habit_sources and memory.habits.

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

-- How far the changes these corrections ask for reach together. The one place that decides it: for a habit to be kept,
-- shown or ended, and for one correction that may join. Two corrections about how the person works make a general reach,
-- which a narrower one beside them does not take away; a correction alone has its own. Without a general reach the one
-- named recipient bounds it, and a goal while every correction was made in it. `dependent`: one of them says that it
-- depends on the recipient. `recipient_missing`: it does, and none of them names one. `opposed`: one of them says that it
-- depends on the recipient and another that it is general. No habit holds two such corrections.
CREATE FUNCTION memory.correction_reach(p_corrections uuid[])
RETURNS TABLE (general boolean, recipients bigint, recipient text, goal uuid, dependent boolean, recipient_missing boolean,
               opposed boolean)
LANGUAGE sql STABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT r.general, r.recipients,
           CASE WHEN NOT r.general THEN r.recipient END,
           CASE WHEN NOT r.general THEN r.goal END,
           r.dependent,
           NOT r.general AND r.recipients = 0 AND r.dependent,
           r.dependent AND r.any_general
    FROM (SELECT count(*) FILTER (WHERE c.detail #>> '{reach,kind}' = 'general') >= least(count(*), 2) AS general,
                 count(*) FILTER (WHERE c.detail #>> '{reach,kind}' = 'general') > 0 AS any_general,
                 count(DISTINCT memory.name_key(c.detail #>> '{reach,recipient}')) AS recipients,
                 max(c.detail #>> '{reach,recipient}') AS recipient,
                 CASE WHEN count(c.detail #>> '{reach,goal}') = count(*) AND count(DISTINCT c.detail #>> '{reach,goal}') = 1
                      THEN min(c.detail #>> '{reach,goal}')::uuid END AS goal,
                 count(*) FILTER (WHERE c.detail #>> '{reach,kind}' = 'recipient') > 0 AS dependent
          FROM memory.corrections AS c WHERE c.correction_id = ANY(p_corrections)) AS r
$$;

-- The uids of the messages that are one instruction with any of these, themselves among them: from each back through
-- what it retries (`native.retry_of`) to the first, then every message that retries one of those. It is the chain that
-- core/src/talk/attempts.rs reads for turns. The walk goes by the stored row number, so a deleted message still links its
-- retries. A forgotten one keeps no link of its own: forgetting one in the middle parts what came before it from what
-- retried it.
CREATE FUNCTION talk.same_instruction(p_agent text, p_uids text[]) RETURNS SETOF text
LANGUAGE sql STABLE SET search_path = pg_catalog, pg_temp AS $$
    WITH RECURSIVE up(id) AS (
        SELECT m.message_id FROM talk.messages AS m WHERE m.agent_id = p_agent AND m.uid = ANY(p_uids)
        UNION
        SELECT (m.native ->> 'retry_of')::bigint FROM up JOIN talk.messages AS m ON m.message_id = up.id
        WHERE m.agent_id = p_agent AND m.native ? 'retry_of'),
    chain(id) AS (
        SELECT up.id FROM up
        UNION
        SELECT m.message_id FROM chain JOIN talk.messages AS m ON (m.native ->> 'retry_of')::bigint = chain.id
        WHERE m.agent_id = p_agent AND m.role = 'user' AND m.speaker = 'owner')
    SELECT m.uid FROM talk.messages AS m WHERE m.agent_id = p_agent AND m.message_id IN (SELECT chain.id FROM chain)
$$;

-- The agent says that two of its work corrections ask for the same change; this checks everything that can be checked
-- and joins them, with the habits they already belong to. Calls of one agent run one after another, so corrections
-- stored at the same time meet in one habit.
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
    mine uuid[];
    theirs uuid[];
    joint record;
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

    -- The forgetting of another source of these habits waits here, or is waited for, before the sources are read.
    PERFORM FROM memory.habits AS h
        WHERE h.habit_id IN (SELECT s.habit_id FROM memory.habit_sources AS s WHERE s.correction_id IN (p_correction, p_earlier))
        ORDER BY h.habit_id FOR UPDATE;
    SELECT s.habit_id INTO own FROM memory.habit_sources AS s WHERE s.correction_id = p_correction;
    SELECT s.habit_id INTO prior FROM memory.habit_sources AS s WHERE s.correction_id = p_earlier;
    SELECT coalesce(array_agg(s.correction_id), ARRAY[p_correction]) INTO mine
        FROM memory.habit_sources AS s WHERE s.habit_id = own;
    SELECT coalesce(array_agg(s.correction_id), ARRAY[p_earlier]) INTO theirs
        FROM memory.habit_sources AS s WHERE s.habit_id = prior;
    -- A message sent again counts once, so no source of one side may be of one chain with a source of the other. The two
    -- sides overlap only when both corrections are in one habit already.
    IF NOT mine && theirs AND EXISTS (
        SELECT FROM memory.corrections AS c WHERE c.correction_id = ANY(theirs)
            AND c.message_uid IN (SELECT talk.same_instruction(caller, ARRAY(
                SELECT o.message_uid FROM memory.corrections AS o WHERE o.correction_id = ANY(mine))))) THEN
        RETURN QUERY SELECT 'same_message', NULL::uuid;
        RETURN;
    END IF;
    IF EXISTS (SELECT FROM memory.habits AS h WHERE h.habit_id IN (own, prior) AND h.ended_at IS NOT NULL) THEN
        RETURN QUERY SELECT 'objected', NULL::uuid;
        RETURN;
    END IF;
    SELECT * INTO joint FROM memory.correction_reach(mine || theirs);
    -- Only what is general on both sides joins across recipients.
    IF joint.recipients > 1 AND NOT ((SELECT r.general FROM memory.correction_reach(mine) AS r)
                                     AND (SELECT r.general FROM memory.correction_reach(theirs) AS r)) THEN
        RETURN QUERY SELECT 'other_recipient', NULL::uuid;
        RETURN;
    END IF;
    -- However many general corrections there are, they never widen a change that depends on the recipient, and it never
    -- narrows them.
    IF joint.opposed THEN
        RETURN QUERY SELECT 'other_reach', NULL::uuid;
        RETURN;
    END IF;

    -- Two habits for the same change become the older one, so one objection ends it.
    SELECT h.habit_id INTO kept FROM memory.habits AS h
        WHERE h.habit_id IN (own, prior) ORDER BY h.created_at, h.habit_id LIMIT 1;
    IF kept IS NULL THEN
        INSERT INTO memory.habits (agent_id, holder) VALUES (caller, 'owner') RETURNING habit_id INTO kept;
    END IF;
    INSERT INTO memory.habit_sources (correction_id, habit_id, agent_id, holder)
        SELECT DISTINCT id, kept, caller, 'owner' FROM unnest(mine || theirs) AS id
        ON CONFLICT (correction_id) DO UPDATE SET habit_id = excluded.habit_id;
    DELETE FROM memory.habits AS h WHERE h.habit_id IN (own, prior) AND h.habit_id <> kept;
    RETURN QUERY SELECT CASE WHEN joint.recipient_missing THEN 'recipient_missing' ELSE 'kept' END, kept;
END $$;

-- Held by every call that records a correction, joins two or ends a habit. Taken before the turn's message is locked:
-- two turns that each name the other's correction would otherwise wait for each other.
CREATE FUNCTION memory.lock_habits() RETURNS void
LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT pg_advisory_xact_lock(hashtextextended('memory.habits:' || public.lina_current_agent(), 0));
$$;

-- One objection ends a habit for good. Its sources stay, so the same corrections cannot make it again. The lock keeps a
-- correction from joining a habit that is ending.
CREATE FUNCTION memory.end_habit(p_habit uuid, p_message_uid text) RETURNS boolean
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM memory.lock_habits();
    UPDATE memory.habits SET ended_at = now(), ended_by_uid = p_message_uid
        WHERE habit_id = p_habit AND agent_id = public.lina_current_agent()
          AND holder = public.lina_current_person() AND ended_at IS NULL;
    RETURN FOUND;
END $$;

REVOKE ALL ON FUNCTION talk.same_instruction(text, text[]), memory.correction_reach(uuid[]), memory.keep_habit(uuid, uuid),
    memory.lock_habits(), memory.end_habit(uuid, text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION talk.same_instruction(text, text[]), memory.correction_reach(uuid[]), memory.keep_habit(uuid, uuid),
    memory.lock_habits(), memory.end_habit(uuid, text) TO lina_app;

-- A message that was forgotten, deleted or rewritten is no source any more, and its correction keeps no reach. The habit
-- goes with it when fewer than two sources are left, when it alone named the recipient or said that the habit depends on
-- one (general corrections could widen the rest later), or when what is left agrees on no reach. The other corrections
-- are then free to count toward a new habit. A goal that bounds a habit is every source's, so losing one never lifts it.
CREATE FUNCTION memory.withdraw_correction(p_agent text, p_message_uid text) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    gone uuid;
    kept uuid;
    applies boolean;
    rest uuid[];
    had record;
    has record;
BEGIN
    SELECT c.correction_id INTO gone FROM memory.corrections AS c
        WHERE c.about = 'work' AND c.agent_id = p_agent AND c.message_uid = p_message_uid;
    IF NOT FOUND THEN
        RETURN;
    END IF;
    -- A habit that was merged into another while this waited is gone, and the source is then found in the other.
    LOOP
        SELECT s.habit_id INTO kept FROM memory.habit_sources AS s WHERE s.correction_id = gone;
        EXIT WHEN NOT FOUND;
        SELECT h.ended_at IS NULL INTO applies FROM memory.habits AS h WHERE h.habit_id = kept FOR UPDATE;
        EXIT WHEN FOUND;
    END LOOP;
    IF kept IS NOT NULL THEN
        rest := ARRAY(SELECT s.correction_id FROM memory.habit_sources AS s WHERE s.habit_id = kept AND s.correction_id <> gone);
        SELECT * INTO had FROM memory.correction_reach(rest || gone);
        SELECT * INTO has FROM memory.correction_reach(rest);
        DELETE FROM memory.habit_sources AS s WHERE s.correction_id = gone;
        IF applies AND (cardinality(rest) < 2
                OR (had.recipient IS NOT NULL AND has.recipient IS NULL)
                OR (had.dependent AND NOT has.dependent)
                OR (has.recipients > 1 AND NOT has.general)) THEN
            DELETE FROM memory.habit_sources AS s WHERE s.habit_id = kept;
            DELETE FROM memory.habits AS h WHERE h.habit_id = kept;
        END IF;
    END IF;
    UPDATE memory.corrections AS c SET detail = c.detail - 'reach' WHERE c.correction_id = gone AND c.detail ? 'reach';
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
