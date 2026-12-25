-- One World switch (lina#1955): world.engine_state (0345) now governs every World writer, not only the friendship ones.
-- New World rows are refused while World is off or when they describe a time before it was last turned on, and each
-- transition withdraws the World work still open, so a late result finds no claim and turning World on replays nothing.
-- Existing events, posts, bonds, friendships, notes and call records stay. No stored row is removed.
-- Lock order: world.engine_state, then the forget lock (advisory, 'talk.forget_quoted_results'), then talk.messages, then
-- the public.events lock, then the bond advisory lock 179 or the event graph lock, then job, timer, bond, event, taste
-- and outgoing rows. Several messages are locked in ascending message_id before the first is changed, by a writer that
-- cites them and by a forget. A transaction that changes several open reach_out rows takes the events lock before the
-- first. What a person's message drops takes no events lock: it goes one row per transaction, and holds none while it
-- waits for another. A World writer calls world.active_since() first, also before the events lock if it appends an event. The
-- refusing triggers below run after a writer's row locks, so they are not where the order is kept.
-- Rollback:
--   DROP TRIGGER messages_hold_events_on_delete ON talk.messages;
--   DROP TRIGGER messages_hold_events_on_update ON talk.messages;
--   DROP TRIGGER outgoing_world_off ON public.outgoing;
--   DROP TRIGGER inner_deriver_timers_world_off ON memory.inner_deriver_timers;
--   DROP TRIGGER inner_deriver_jobs_world_off ON memory.inner_deriver_jobs;
--   DROP TRIGGER world_interpretations_world_off ON memory.world_interpretations;
--   DROP TRIGGER taste_evidence_world_off ON world.taste_evidence;
--   DROP TRIGGER bond_events_world_off ON world.bond_events;
--   DROP TRIGGER posts_world_off ON world.posts;
--   DROP TRIGGER observations_world_off ON world.observations;
--   DROP TRIGGER shared_events_world_off ON world.shared_events;
--   DROP TRIGGER engine_state_drop_reach_outs ON world.engine_state;
--   DROP TRIGGER engine_state_withdraw_inner_deriver ON world.engine_state;
--   DROP FUNCTION talk.hold_events_for_message_change(),
--       public.drop_reach_outs_on_world_switch(), public.drop_open_reach_outs(timestamptz),
--       memory.withdraw_inner_deriver_on_world_switch(), memory.withdraw_open_inner_deriver(timestamptz),
--       world.refuse_taste_evidence_while_off(), world.forms_taste_while_off(world.taste_evidence),
--       world.refuse_post_while_off(), world.refuse_while_off(), memory.hold_world_switch(),
--       world.active_since();
--   create world.on_since() again from 0422.

-- The time World has been on since, or NULL while it is off. Holds the engine_state lock of
-- world.require_active_generation until commit, so a writer that saw World on finishes before it can be turned off.
CREATE FUNCTION world.active_since() RETURNS timestamptz
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_since timestamptz;
BEGIN
    SELECT CASE WHEN s.enabled THEN coalesce(s.resumed_at, s.toggled_at) END INTO v_since
    FROM world.engine_state AS s
    WHERE s.singleton = 1
    FOR UPDATE;
    RETURN v_since;
END $$;
REVOKE ALL ON FUNCTION world.active_since() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION world.active_since() TO lina_app;
-- 0422 gave the self refiner the same answer under another name.
DROP FUNCTION world.on_since();

-- Memory's own way to take the switch before it locks the World rows an interpretation rests on.
CREATE FUNCTION memory.hold_world_switch() RETURNS void
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM world.active_since();
END $$;
REVOKE ALL ON FUNCTION memory.hold_world_switch() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.hold_world_switch() TO lina_app;

-- The optional argument names the column that says when the new row's event happened.
CREATE FUNCTION world.refuse_while_off() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM world.require_active_generation(NULL, (to_jsonb(NEW) ->> TG_ARGV[0])::timestamptz);
    RETURN NEW;
END $$;
REVOKE ALL ON FUNCTION world.refuse_while_off() FROM PUBLIC, lina_app;

-- A post is as old as the event it shows: one from before World was last turned on is not posted (#338).
CREATE FUNCTION world.refuse_post_while_off() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM world.require_active_generation(
        NULL,
        (SELECT least(e.occurred_at, NEW.published_at) FROM world.shared_events AS e WHERE e.event_id = NEW.event_id)
    );
    RETURN NEW;
END $$;
REVOKE ALL ON FUNCTION world.refuse_post_while_off() FROM PUBLIC, lina_app;

-- The one rule for tastes and whereabouts while World is off: a real conversation may still form them, and nothing that
-- carries a World record or a private note may. World's records are cited as world:, obs: and post: keys, a private note
-- as an inner: key, and a taste or whereabouts by its id, which counts only when that taste is known and of real origin.
-- Keys are compared in lower case and without white space.
CREATE FUNCTION world.forms_taste_while_off(p_evidence world.taste_evidence) RETURNS boolean
    LANGUAGE sql STABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT p_evidence.episode_kind = 'conversation'
        AND p_evidence.origin_kind = 'real'
        AND p_evidence.source_kind <> 'inner_note'
        AND NOT EXISTS (
            SELECT FROM unnest(p_evidence.made_from_keys || p_evidence.episode_key || p_evidence.source_ref) AS k,
                -- \s alone leaves out the no-break and wide spaces.
                regexp_replace(lower(k), '[\s\u00a0\u2000-\u200b\u202f\u3000\ufeff]+', '', 'g') AS key
            WHERE key ~ '^(world|obs|post|inner):'
                OR (
                    key ~ '^(taste|whereabouts):'
                    AND NOT EXISTS (
                        SELECT FROM world.tastes AS t
                        WHERE t.origin_kind = 'real'
                            AND t.id::text = substring(key FROM '^[a-z]+:0*([1-9][0-9]*)$')
                    )
                )
        )
$$;
REVOKE ALL ON FUNCTION world.forms_taste_while_off(world.taste_evidence) FROM PUBLIC, lina_app;

-- Other evidence needs World on, and a World event from before it was last turned on is not taken up.
CREATE FUNCTION world.refuse_taste_evidence_while_off() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF NOT world.forms_taste_while_off(NEW) THEN
        PERFORM world.require_active_generation(
            NULL,
            (SELECT e.occurred_at FROM world.shared_events AS e WHERE e.event_id = NEW.world_event_id)
        );
    END IF;
    RETURN NEW;
END $$;
REVOKE ALL ON FUNCTION world.refuse_taste_evidence_while_off() FROM PUBLIC, lina_app;

CREATE TRIGGER shared_events_world_off BEFORE INSERT ON world.shared_events
    FOR EACH ROW EXECUTE FUNCTION world.refuse_while_off('occurred_at');
-- Witnessed observations come with their event, which is refused itself.
CREATE TRIGGER observations_world_off BEFORE INSERT ON world.observations
    FOR EACH ROW WHEN (NEW.how = 'heard') EXECUTE FUNCTION world.refuse_while_off('observed_at');
CREATE TRIGGER posts_world_off BEFORE INSERT ON world.posts
    FOR EACH ROW EXECUTE FUNCTION world.refuse_post_while_off();
CREATE TRIGGER bond_events_world_off BEFORE INSERT ON world.bond_events
    FOR EACH ROW EXECUTE FUNCTION world.refuse_while_off('occurred_at');
CREATE TRIGGER taste_evidence_world_off BEFORE INSERT ON world.taste_evidence
    FOR EACH ROW WHEN (NOT NEW.is_legacy) EXECUTE FUNCTION world.refuse_taste_evidence_while_off();
CREATE TRIGGER world_interpretations_world_off BEFORE INSERT ON memory.world_interpretations
    FOR EACH ROW EXECUTE FUNCTION world.refuse_while_off();
CREATE TRIGGER inner_deriver_jobs_world_off BEFORE INSERT ON memory.inner_deriver_jobs
    FOR EACH ROW EXECUTE FUNCTION world.refuse_while_off('occurred_at');
CREATE TRIGGER inner_deriver_timers_world_off BEFORE INSERT ON memory.inner_deriver_timers
    FOR EACH ROW EXECUTE FUNCTION world.refuse_while_off();
CREATE TRIGGER outgoing_world_off BEFORE INSERT ON public.outgoing
    FOR EACH ROW WHEN (NEW.kind = 'reach_out') EXECUTE FUNCTION world.refuse_while_off();

-- Withdrawing a claimed job takes its claim token, so the answer of a call already sent commits nothing. The call
-- keeps its row in public.model_calls.
CREATE FUNCTION memory.withdraw_open_inner_deriver(p_at timestamptz) RETURNS void
    LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    UPDATE memory.inner_deriver_jobs
    SET state = 'withdrawn',
        claim_token = NULL,
        claim_expires_at = NULL,
        last_error = NULL,
        withdrawn_at = p_at,
        updated_at = p_at
    WHERE state IN ('queued', 'claimed');
    UPDATE memory.inner_deriver_jobs SET needs_rescan = false WHERE needs_rescan;
    UPDATE memory.inner_deriver_timers
    SET state = 'cancelled',
        resolved_at = p_at
    WHERE state = 'scheduled';
$$;
REVOKE ALL ON FUNCTION memory.withdraw_open_inner_deriver(timestamptz) FROM PUBLIC, lina_app;

CREATE FUNCTION memory.withdraw_inner_deriver_on_world_switch() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM memory.withdraw_open_inner_deriver(NEW.toggled_at);
    RETURN NEW;
END $$;
REVOKE ALL ON FUNCTION memory.withdraw_inner_deriver_on_world_switch() FROM PUBLIC, lina_app;

CREATE FUNCTION public.drop_open_reach_outs(p_at timestamptz) RETURNS void
    LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    UPDATE public.outgoing
    SET state = 'dropped',
        resolved_at = coalesce(resolved_at, p_at),
        updated_at = p_at
    WHERE kind = 'reach_out' AND state IN ('pending', 'held');
$$;
REVOKE ALL ON FUNCTION public.drop_open_reach_outs(timestamptz) FROM PUBLIC, lina_app;

CREATE FUNCTION public.drop_reach_outs_on_world_switch() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM public.drop_open_reach_outs(NEW.toggled_at);
    RETURN NEW;
END $$;
REVOKE ALL ON FUNCTION public.drop_reach_outs_on_world_switch() FROM PUBLIC, lina_app;

CREATE TRIGGER engine_state_withdraw_inner_deriver AFTER UPDATE ON world.engine_state
    FOR EACH ROW WHEN (OLD.generation <> NEW.generation)
    EXECUTE FUNCTION memory.withdraw_inner_deriver_on_world_switch();
CREATE TRIGGER engine_state_drop_reach_outs AFTER UPDATE ON world.engine_state
    FOR EACH ROW WHEN (OLD.generation <> NEW.generation)
    EXECUTE FUNCTION public.drop_reach_outs_on_world_switch();

-- Not every World writer read the switch before this migration, so a store with World off may hold open work.
SELECT memory.withdraw_open_inner_deriver(now()), public.drop_open_reach_outs(now())
FROM world.engine_state
WHERE NOT enabled;

-- A changed message takes the events lock for its event (0360) after its other triggers have locked the deriver rows that
-- rest on it, and a second message of the same transaction before them. Taking the lock ahead of both keeps one order.
CREATE FUNCTION talk.hold_events_for_message_change() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM pg_advisory_xact_lock(hashtextextended('public.events', 0));
    IF TG_OP = 'DELETE' THEN
        RETURN OLD;
    END IF;
    RETURN NEW;
END $$;
REVOKE ALL ON FUNCTION talk.hold_events_for_message_change() FROM PUBLIC, lina_app;

CREATE TRIGGER messages_hold_events_on_update BEFORE UPDATE OF forgotten_at, content ON talk.messages
    FOR EACH ROW
    WHEN (
        NEW.agent_id IS NOT NULL
        AND NEW.source IN ('agent', 'core')
        AND (
            (OLD.forgotten_at IS NULL AND NEW.forgotten_at IS NOT NULL)
            OR OLD.content IS DISTINCT FROM NEW.content
        )
    )
    EXECUTE FUNCTION talk.hold_events_for_message_change();
CREATE TRIGGER messages_hold_events_on_delete BEFORE DELETE ON talk.messages
    FOR EACH ROW WHEN (OLD.agent_id IS NOT NULL AND OLD.source IN ('agent', 'core'))
    EXECUTE FUNCTION talk.hold_events_for_message_change();
