-- What was settled stays (lina#96). A forgotten message takes the text copied from it out of an agent's tastes, and
-- a candidate that no other source supports, which is only a label out of that message. Every other taste keeps its
-- evidence and its state. An edited message changes no taste. World events are never withdrawn or corrected, so the
-- functions and triggers that did it go. Every existing row is kept.
-- Restated: world.taste_keep_history() from 0206, and the trigger taste_check_evidence from 0346.
-- Rollback: DROP TRIGGER tastes_forget_quotes ON talk.messages;
--     DROP FUNCTION talk.tastes_forget_quotes(), world.forget_taste_quotes(text, bigint, text),
--     talk.message_stands(text, bigint), talk.message_names(text, text, text);
--     DROP TRIGGER taste_check_evidence_change ON world.taste_evidence;
--     restore world.taste_keep_history() from 0206, the trigger taste_check_evidence from 0346, and what is dropped here
--     from 0340, 0345 and 0346, functions before triggers.

-- 1. A taste after a forget or an edit of a message it cites.
DROP TRIGGER tastes_withdraw_on_message_forget ON talk.messages;
DROP TRIGGER tastes_withdraw_on_message_correction ON talk.messages;
DROP FUNCTION talk.tastes_on_message_forget();
DROP FUNCTION talk.tastes_on_message_correction();
DROP FUNCTION world.withdraw_taste_message_sources(bigint[], timestamptz);
DROP FUNCTION world.withdraw_stale_taste_message_revision(bigint, text, timestamptz);

-- The history stays append-only, except that a forget may clear a note.
CREATE OR REPLACE FUNCTION world.taste_keep_history()
 RETURNS trigger
 LANGUAGE plpgsql
AS $function$
BEGIN
    IF TG_OP = 'UPDATE' AND current_user <> 'lina_app' AND NEW.note IS NULL
        AND to_jsonb(NEW) - 'note' = to_jsonb(OLD) - 'note' THEN
        RETURN NEW;
    END IF;
    IF TG_OP <> 'INSERT' THEN
        RAISE EXCEPTION 'taste events are append-only' USING ERRCODE = '23514';
    END IF;
    -- An event needs a parent when written, but outlives a candidate's expiry.
    PERFORM 1 FROM world.tastes WHERE agent_id = NEW.agent_id AND id = NEW.taste_id FOR KEY SHARE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'taste event requires an existing taste' USING ERRCODE = '23503';
    END IF;
    RETURN NEW;
END $function$;

-- A legacy row whose source is gone may still lose its note. Any other change needs live sources, as before.
DROP TRIGGER taste_check_evidence ON world.taste_evidence;
CREATE TRIGGER taste_check_evidence
    BEFORE INSERT ON world.taste_evidence
    FOR EACH ROW WHEN (NEW.is_legacy)
    EXECUTE FUNCTION world.taste_check_evidence();
CREATE TRIGGER taste_check_evidence_change
    BEFORE UPDATE ON world.taste_evidence
    FOR EACH ROW WHEN (NEW.is_legacy AND (NEW.note IS NOT NULL
        OR (NEW.agent_id, NEW.taste_id, NEW.journal_uid, NEW.message_uids, NEW.observed_on, NEW.route, NEW.sign, NEW.weight)
            IS DISTINCT FROM
           (OLD.agent_id, OLD.taste_id, OLD.journal_uid, OLD.message_uids, OLD.observed_on, OLD.route, OLD.sign, OLD.weight)))
    EXECUTE FUNCTION world.taste_check_evidence();

CREATE FUNCTION talk.message_stands(p_agent_id text, p_message_id bigint) RETURNS boolean
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT EXISTS (
        SELECT
        FROM talk.messages AS m
        WHERE m.agent_id = p_agent_id AND m.message_id = p_message_id AND m.forgotten_at IS NULL
    );
$$;
REVOKE ALL ON FUNCTION talk.message_stands(text, bigint) FROM PUBLIC, lina_app;

-- Whether a message that stands holds these words itself.
CREATE FUNCTION talk.message_names(p_agent_id text, p_source_ref text, p_words text) RETURNS boolean
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT EXISTS (
        SELECT
        FROM talk.messages AS m
        WHERE m.agent_id = p_agent_id AND 'msg:' || m.uid = p_source_ref AND m.forgotten_at IS NULL
          AND strpos(lower(regexp_replace(m.content, '[\s\u0085\u00a0\u2000-\u200a\u202f\u3000]+', ' ', 'g')), lower(p_words)) > 0
    );
$$;
REVOKE ALL ON FUNCTION talk.message_names(text, text, text) FROM PUBLIC, lina_app;

-- A note holds a message's words, and so does the label of a candidate. The label, and the time and days of a place, stay
-- where they were settled: in an adopted taste and in a place the person stated. A candidate that another source supports
-- stays without the time and days of this message. A stop the person asked for in words that name the topic supports it
-- too, or a later liking would show again. The rest are ids. Rows from before 0346 name their messages by uid alone.
CREATE FUNCTION world.forget_taste_quotes(p_agent_id text, p_message_id bigint, p_uid text) RETURNS void
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_taste_id bigint;
BEGIN
    UPDATE world.taste_events AS h
    SET note = NULL
    WHERE h.agent_id = p_agent_id
      AND h.note IS NOT NULL
      AND (h.source_ref = 'msg:' || p_uid
           OR h.source_revision ~ ('^' || p_message_id || ':[0-9]+$')
           OR EXISTS (
               SELECT
               FROM world.taste_evidence AS e
               WHERE e.agent_id = h.agent_id AND e.taste_id = h.taste_id AND e.message_id = p_message_id
                 AND e.source_ref = h.source_ref
           ));
    UPDATE world.taste_evidence AS e
    SET note = NULL
    WHERE e.agent_id = p_agent_id
      AND e.note IS NOT NULL
      AND (e.message_id = p_message_id
           OR e.source_ref = 'msg:' || p_uid
           OR (e.is_legacy AND (e.journal_uid = p_uid OR p_uid = ANY (e.message_uids))));
    FOR v_taste_id IN
        SELECT t.id
        FROM world.tastes AS t
        WHERE t.agent_id = p_agent_id
          AND t.entry_mode = 'episode'
          AND t.status = 'candidate'
          AND NOT t.is_person_entry
          AND (EXISTS (
              SELECT
              FROM world.taste_evidence AS e
              WHERE e.agent_id = t.agent_id AND e.taste_id = t.id AND e.message_id = p_message_id
          ) OR EXISTS (
              SELECT
              FROM world.taste_events AS h
              WHERE h.agent_id = t.agent_id AND h.taste_id = t.id AND h.reason = 'topic_stopped'
                AND h.source_ref = 'msg:' || p_uid
          ))
          AND NOT (t.topic_stopped_at IS NOT NULL AND EXISTS (
              SELECT
              FROM world.taste_events AS h
              WHERE h.agent_id = t.agent_id AND h.taste_id = t.id AND h.reason = 'topic_stopped'
                AND talk.message_names(h.agent_id, h.source_ref, t.label)
          ))
          AND NOT EXISTS (
              SELECT
              FROM world.taste_evidence AS e
              WHERE e.agent_id = t.agent_id AND e.taste_id = t.id
                AND (e.message_id IS NULL OR talk.message_stands(e.agent_id, e.message_id))
          )
        ORDER BY t.id
        FOR UPDATE
    LOOP
        DELETE FROM world.taste_evidence WHERE agent_id = p_agent_id AND taste_id = v_taste_id;
        DELETE FROM world.tastes WHERE agent_id = p_agent_id AND id = v_taste_id;
    END LOOP;
    FOR v_taste_id IN
        UPDATE world.taste_evidence AS e
        SET statement_time = NULL, statement_days = '{}'
        FROM world.tastes AS t
        WHERE t.agent_id = e.agent_id AND t.id = e.taste_id
          AND t.entry_mode = 'episode' AND t.status = 'candidate' AND NOT t.is_person_entry
          AND e.agent_id = p_agent_id AND e.message_id = p_message_id
          AND NOT talk.message_stands(e.agent_id, e.message_id)
          AND (e.statement_time IS NOT NULL OR e.statement_days <> '{}')
        RETURNING e.taste_id
    LOOP
        PERFORM world.recompute_taste_state(p_agent_id, v_taste_id, now());
    END LOOP;
END $$;
REVOKE ALL ON FUNCTION world.forget_taste_quotes(text, bigint, text) FROM PUBLIC, lina_app;

-- A forget also rewrites the tool results that repeat the forgotten message, so a note on one of those goes too.
CREATE FUNCTION talk.tastes_forget_quotes() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM world.forget_taste_quotes(NEW.agent_id, NEW.message_id, NEW.uid);
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION talk.tastes_forget_quotes() FROM PUBLIC, lina_app;
CREATE TRIGGER tastes_forget_quotes
    AFTER UPDATE OF forgotten_at, content ON talk.messages
    FOR EACH ROW WHEN ((OLD.forgotten_at IS NULL AND NEW.forgotten_at IS NOT NULL)
        OR (NEW.role = 'tool' AND OLD.content IS DISTINCT FROM NEW.content))
    EXECUTE FUNCTION talk.tastes_forget_quotes();

-- 2. Withdrawing and correcting World events, with what only that used.
DROP TRIGGER tastes_withdraw_on_observation_change ON world.observations;
DROP FUNCTION world.tastes_on_observation_change();
DROP FUNCTION world.withdraw_taste_observation_sources(uuid[], timestamptz);
DROP TRIGGER observations_withdraw_friendships ON world.observations;
DROP FUNCTION world.withdraw_observation_friendships();
DROP FUNCTION world.withdraw_event(uuid, integer, timestamptz);
DROP FUNCTION world.correct_event(uuid, integer, timestamptz, text[], text, text, jsonb, text[], text, jsonb, timestamptz);
DROP FUNCTION world.dependent_events(uuid);
DROP FUNCTION memory.recompute_world_interpretation(uuid, integer, text, timestamptz);
DROP FUNCTION memory.withdraw_world_event_interpretations(uuid[], uuid[], timestamptz);
