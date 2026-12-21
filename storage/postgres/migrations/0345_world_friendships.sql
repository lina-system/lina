-- Directional per-agent friendships, provenance-tracked friendship events, and persistent World
-- on/off state with generation and no-replay watermark (lina#1635).
-- Owner decision (2026-12-18, M6 D6): private agent exchanges remain World state only, with no
-- conversation session, room, or transcript.
-- Rollback: DROP TRIGGER observations_withdraw_friendships ON world.observations;
--     DROP TABLE world.friendship_events, world.friendships, world.engine_state;
--     DROP FUNCTION world.record_post_read_friendship_signal(bigint, text, uuid, text, text, timestamptz),
--         world.record_heard_friendship_signal(bigint, text, text, uuid, text, text, text, timestamptz),
--         world.record_shared_work_event(bigint, uuid, timestamptz, text[], text, uuid, text, text[], text, jsonb, jsonb),
--         world.record_private_exchange(bigint, uuid, timestamptz, text[], text, uuid, text, jsonb, text[], text, jsonb, jsonb),
--         world.apply_peer_updates(uuid, text[], text, jsonb, timestamptz),
--         world.withdraw_observation_friendships(),
--         world.recompute_friendship(text, text, timestamptz),
--         world.advance_processed_at(timestamptz),
--         world.require_active_generation(bigint, timestamptz),
--         world.set_enabled(boolean, timestamptz),
--         world.engine_snapshot(),
--         world.is_enabled().

CREATE TABLE world.engine_state (
    singleton smallint PRIMARY KEY DEFAULT 1 CHECK (singleton = 1),
    enabled boolean NOT NULL DEFAULT false,
    generation bigint NOT NULL DEFAULT 1 CHECK (generation >= 1),
    toggled_at timestamptz NOT NULL DEFAULT now(),
    resumed_at timestamptz,
    last_processed_at timestamptz
);
INSERT INTO world.engine_state (singleton, enabled, generation, toggled_at)
VALUES (1, false, 1, now())
ON CONFLICT (singleton) DO NOTHING;
ALTER TABLE world.engine_state ENABLE ROW LEVEL SECURITY;
REVOKE ALL ON world.engine_state FROM PUBLIC, lina_app;

-- Directional perspective from agent_id toward peer_agent_id. Never copied to the opposite side,
-- never exposed as a numeric score/gauge, and never alters #179 affection or work authority.
CREATE TABLE world.friendships (
    agent_id text NOT NULL CHECK (btrim(agent_id) <> ''),
    peer_agent_id text NOT NULL CHECK (btrim(peer_agent_id) <> '' AND peer_agent_id <> agent_id),
    stance text NOT NULL DEFAULT 'acquaintance'
        CHECK (stance IN ('acquaintance', 'familiar', 'warm', 'guarded')),
    last_event_id uuid REFERENCES world.shared_events (event_id) ON DELETE RESTRICT,
    last_observation_id uuid REFERENCES world.observations (observation_id) ON DELETE RESTRICT,
    shared_cause_keys text[] NOT NULL DEFAULT '{}'::text[],
    direct_event_count integer NOT NULL DEFAULT 0 CHECK (direct_event_count >= 0),
    indirect_event_count integer NOT NULL DEFAULT 0 CHECK (indirect_event_count >= 0),
    work_event_count integer NOT NULL DEFAULT 0 CHECK (work_event_count >= 0),
    note text NOT NULL DEFAULT '',
    revision integer NOT NULL DEFAULT 1 CHECK (revision >= 1),
    origin text NOT NULL DEFAULT 'world' CHECK (origin = 'world'),
    updated_at timestamptz NOT NULL DEFAULT now(),
    last_interacted_at timestamptz,
    PRIMARY KEY (agent_id, peer_agent_id)
);
CREATE INDEX friendships_agent_updated ON world.friendships (agent_id, updated_at DESC);
CREATE TRIGGER friendships_lock_origin BEFORE INSERT OR UPDATE ON world.friendships
    FOR EACH ROW EXECUTE FUNCTION world.enforce_fiction_origin();
REVOKE ALL ON world.friendships FROM PUBLIC, lina_app;
GRANT SELECT ON world.friendships TO lina_app;
-- The DDL event trigger (0206) enables and forces RLS with lina_agent_rows on tables with agent_id.
ALTER POLICY lina_agent_rows ON world.friendships TO lina_app
    USING (agent_id = public.lina_current_agent())
    WITH CHECK (agent_id = public.lina_current_agent());

-- Minimal provenance rows so retellings share one canonical root cause and withdrawals recompute
-- friendships cleanly from surviving active observations. Holds no transcript or room reference.
CREATE TABLE world.friendship_events (
    entry_id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    agent_id text NOT NULL CHECK (btrim(agent_id) <> ''),
    peer_agent_id text NOT NULL CHECK (btrim(peer_agent_id) <> '' AND peer_agent_id <> agent_id),
    observation_id uuid NOT NULL REFERENCES world.observations (observation_id) ON DELETE RESTRICT,
    event_id uuid NOT NULL REFERENCES world.shared_events (event_id) ON DELETE RESTRICT,
    source_kind text NOT NULL
        CHECK (source_kind IN ('direct_exchange', 'shared_work', 'heard_account', 'post_read')),
    root_source_keys text[] NOT NULL CHECK (cardinality(root_source_keys) >= 1),
    effect text NOT NULL CHECK (effect IN ('closer', 'neutral', 'cooler')),
    note text NOT NULL,
    occurred_at timestamptz NOT NULL,
    state text NOT NULL DEFAULT 'active' CHECK (state IN ('active', 'withdrawn')),
    origin text NOT NULL DEFAULT 'world' CHECK (origin = 'world'),
    withdrawn_at timestamptz,
    UNIQUE (agent_id, peer_agent_id, observation_id),
    CHECK (
        (state = 'withdrawn' AND note = '' AND withdrawn_at IS NOT NULL)
        OR (state = 'active' AND btrim(note) <> '' AND withdrawn_at IS NULL)
    )
);
CREATE INDEX friendship_events_pair_state
    ON world.friendship_events (agent_id, peer_agent_id, state, occurred_at DESC);
CREATE INDEX friendship_events_observation ON world.friendship_events (observation_id);
CREATE TRIGGER friendship_events_lock_origin BEFORE INSERT OR UPDATE ON world.friendship_events
    FOR EACH ROW EXECUTE FUNCTION world.enforce_fiction_origin();
REVOKE ALL ON world.friendship_events FROM PUBLIC, lina_app;
GRANT SELECT ON world.friendship_events TO lina_app;
ALTER POLICY lina_agent_rows ON world.friendship_events TO lina_app
    USING (agent_id = public.lina_current_agent())
    WITH CHECK (agent_id = public.lina_current_agent());

CREATE FUNCTION world.is_enabled() RETURNS boolean
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT coalesce((SELECT enabled FROM world.engine_state WHERE singleton = 1), false);
$$;
REVOKE ALL ON FUNCTION world.is_enabled() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION world.is_enabled() TO lina_app;

CREATE FUNCTION world.engine_snapshot()
    RETURNS TABLE (
        enabled boolean,
        generation bigint,
        toggled_at timestamptz,
        resumed_at timestamptz,
        last_processed_at timestamptz
    )
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT s.enabled, s.generation, s.toggled_at, s.resumed_at, s.last_processed_at
    FROM world.engine_state AS s
    WHERE s.singleton = 1;
$$;
REVOKE ALL ON FUNCTION world.engine_snapshot() FROM PUBLIC, lina_app;

-- Bumps generation on every transition so an exchange started before disable/restart cannot commit
-- even after reactivation, and advances last_processed_at on resume to skip missed social turns.
CREATE FUNCTION world.set_enabled(p_enabled boolean, p_at timestamptz)
    RETURNS TABLE (
        enabled boolean,
        generation bigint,
        toggled_at timestamptz,
        resumed_at timestamptz,
        last_processed_at timestamptz
    )
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_at timestamptz := coalesce(p_at, now());
    v_row world.engine_state%ROWTYPE;
BEGIN
    IF p_enabled IS NULL THEN
        RAISE EXCEPTION 'enabled must not be null'
            USING ERRCODE = 'check_violation';
    END IF;

    SELECT s.* INTO v_row
    FROM world.engine_state AS s
    WHERE s.singleton = 1
    FOR UPDATE;

    IF v_row.enabled IS DISTINCT FROM p_enabled THEN
        UPDATE world.engine_state AS s
        SET enabled = p_enabled,
            generation = v_row.generation + 1,
            toggled_at = v_at,
            resumed_at = CASE WHEN p_enabled THEN v_at ELSE v_row.resumed_at END,
            last_processed_at = CASE
                WHEN p_enabled THEN greatest(coalesce(v_row.last_processed_at, v_at), v_at)
                ELSE v_row.last_processed_at
            END
        WHERE s.singleton = 1
        RETURNING s.* INTO v_row;
    END IF;

    RETURN QUERY SELECT
        v_row.enabled,
        v_row.generation,
        v_row.toggled_at,
        v_row.resumed_at,
        v_row.last_processed_at;
END $$;
REVOKE ALL ON FUNCTION world.set_enabled(boolean, timestamptz) FROM PUBLIC, lina_app;

-- Serializes World social writes against world.set_enabled and each other (lock order:
-- engine_state FOR UPDATE -> events -> observations -> friendship_events -> friendships) so
-- advance_processed_at never deadlocks upgrading a shared row lock.
CREATE FUNCTION world.require_active_generation(
    p_expected_generation bigint,
    p_occurred_at timestamptz
) RETURNS void
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_row world.engine_state%ROWTYPE;
BEGIN
    SELECT s.* INTO v_row
    FROM world.engine_state AS s
    WHERE s.singleton = 1
    FOR UPDATE;

    IF NOT FOUND OR NOT v_row.enabled THEN
        RAISE EXCEPTION 'world simulation is disabled'
            USING ERRCODE = 'check_violation';
    END IF;
    IF p_expected_generation IS NOT NULL AND v_row.generation <> p_expected_generation THEN
        RAISE EXCEPTION 'stale world generation % (current %)', p_expected_generation, v_row.generation
            USING ERRCODE = 'serialization_failure';
    END IF;
    IF v_row.resumed_at IS NOT NULL AND p_occurred_at IS NOT NULL AND p_occurred_at < v_row.resumed_at THEN
        RAISE EXCEPTION 'cannot replay world event from before reactivation (% < %)',
            p_occurred_at, v_row.resumed_at
            USING ERRCODE = 'check_violation';
    END IF;
END $$;
REVOKE ALL ON FUNCTION world.require_active_generation(bigint, timestamptz) FROM PUBLIC, lina_app;

CREATE FUNCTION world.advance_processed_at(p_at timestamptz) RETURNS void
    LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    UPDATE world.engine_state
    SET last_processed_at = greatest(coalesce(last_processed_at, p_at), p_at)
    WHERE singleton = 1
      AND p_at IS NOT NULL;
$$;
REVOKE ALL ON FUNCTION world.advance_processed_at(timestamptz) FROM PUBLIC, lina_app;

-- Recomputes one directional friendship row from surviving active provenance rows, counting each
-- canonical root source once so retellings never multiply evidence or shift stance repeatedly.
CREATE FUNCTION world.recompute_friendship(
    p_agent_id text,
    p_peer_agent_id text,
    p_at timestamptz
) RETURNS void
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_at timestamptz := coalesce(p_at, now());
    v_shared_keys text[];
    v_direct_count integer;
    v_work_count integer;
    v_indirect_count integer;
    v_closer integer;
    v_cooler integer;
    v_net integer;
    v_stance text;
    v_last_event_id uuid;
    v_last_obs_id uuid;
    v_last_note text;
    v_last_at timestamptz;
    v_existing_rev integer;
    v_has_row boolean;
BEGIN
    -- Serialize recomputations per directional pair before reading provenance rows so a concurrent
    -- withdrawal cannot commit between aggregation and write-back (restoring a withdrawn cause).
    PERFORM pg_advisory_xact_lock(
        hashtextextended('world.friendships:' || p_agent_id || E'\x1f' || p_peer_agent_id, 0)
    );

    SELECT f.revision INTO v_existing_rev
    FROM world.friendships AS f
    WHERE f.agent_id = p_agent_id
      AND f.peer_agent_id = p_peer_agent_id
    FOR UPDATE;
    v_has_row := FOUND;

    WITH active AS (
        SELECT fe.entry_id, fe.event_id, fe.observation_id, fe.source_kind,
               fe.root_source_keys, fe.effect, fe.note, fe.occurred_at
        FROM world.friendship_events AS fe
        WHERE fe.agent_id = p_agent_id
          AND fe.peer_agent_id = p_peer_agent_id
          AND fe.state = 'active'
    ),
    keyed AS (
        SELECT a.entry_id, a.source_kind, a.effect, a.occurred_at, rk.key
        FROM active AS a
        CROSS JOIN LATERAL unnest(a.root_source_keys) AS rk(key)
    ),
    cause_effects AS (
        -- Direct experience takes precedence over indirect accounts for the same root cause.
        SELECT DISTINCT ON (k.key) k.key, k.effect
        FROM keyed AS k
        ORDER BY k.key,
                 CASE WHEN k.source_kind IN ('direct_exchange', 'shared_work') THEN 0 ELSE 1 END,
                 k.occurred_at DESC,
                 k.entry_id DESC
    ),
    direct_keys AS (
        SELECT DISTINCT k.key FROM keyed AS k WHERE k.source_kind = 'direct_exchange'
    ),
    work_keys AS (
        SELECT DISTINCT k.key FROM keyed AS k WHERE k.source_kind = 'shared_work'
    ),
    indirect_only_keys AS (
        SELECT DISTINCT k.key
        FROM keyed AS k
        WHERE k.source_kind IN ('heard_account', 'post_read')
          AND NOT EXISTS (SELECT 1 FROM direct_keys AS d WHERE d.key = k.key)
          AND NOT EXISTS (SELECT 1 FROM work_keys AS w WHERE w.key = k.key)
    )
    SELECT (SELECT coalesce(array_agg(DISTINCT k.key ORDER BY k.key), '{}'::text[]) FROM keyed AS k),
           (SELECT count(*)::integer FROM direct_keys),
           (SELECT count(*)::integer FROM work_keys),
           (SELECT count(*)::integer FROM indirect_only_keys),
           (SELECT count(*)::integer FROM cause_effects WHERE effect = 'closer'),
           (SELECT count(*)::integer FROM cause_effects WHERE effect = 'cooler'),
           (SELECT a.event_id FROM active AS a ORDER BY a.occurred_at DESC, a.entry_id DESC LIMIT 1),
           (SELECT a.observation_id FROM active AS a ORDER BY a.occurred_at DESC, a.entry_id DESC LIMIT 1),
           (SELECT coalesce(a.note, '') FROM active AS a ORDER BY a.occurred_at DESC, a.entry_id DESC LIMIT 1),
           (SELECT a.occurred_at FROM active AS a ORDER BY a.occurred_at DESC, a.entry_id DESC LIMIT 1)
      INTO v_shared_keys, v_direct_count, v_work_count, v_indirect_count,
           v_closer, v_cooler, v_last_event_id, v_last_obs_id, v_last_note, v_last_at;

    v_net := v_closer - v_cooler;
    v_stance := CASE
        WHEN v_net < 0 THEN 'guarded'
        WHEN v_net >= 2 THEN 'warm'
        WHEN v_net = 1 THEN 'familiar'
        ELSE 'acquaintance'
    END;

    IF NOT v_has_row THEN
        IF cardinality(v_shared_keys) = 0 THEN
            RETURN;
        END IF;
        INSERT INTO world.friendships (
            agent_id, peer_agent_id, stance, last_event_id, last_observation_id,
            shared_cause_keys, direct_event_count, indirect_event_count, work_event_count,
            note, revision, origin, updated_at, last_interacted_at
        ) VALUES (
            p_agent_id, p_peer_agent_id, v_stance, v_last_event_id, v_last_obs_id,
            v_shared_keys, v_direct_count, v_indirect_count, v_work_count,
            coalesce(v_last_note, ''), 1, 'world', v_at, v_last_at
        );
    ELSE
        UPDATE world.friendships
        SET stance = v_stance,
            last_event_id = v_last_event_id,
            last_observation_id = v_last_obs_id,
            shared_cause_keys = v_shared_keys,
            direct_event_count = v_direct_count,
            indirect_event_count = v_indirect_count,
            work_event_count = v_work_count,
            note = coalesce(v_last_note, ''),
            revision = v_existing_rev + 1,
            updated_at = v_at,
            last_interacted_at = v_last_at
        WHERE agent_id = p_agent_id
          AND peer_agent_id = p_peer_agent_id;
    END IF;
END $$;
REVOKE ALL ON FUNCTION world.recompute_friendship(text, text, timestamptz) FROM PUBLIC, lina_app;

-- Fires in the same transaction as world.correct_event and world.withdraw_event (0340) so superseded
-- or withdrawn observations immediately scrub friendship notes and recompute surviving causes.
CREATE FUNCTION world.withdraw_observation_friendships() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_at timestamptz := coalesce(NEW.withdrawn_at, now());
    v_pair record;
    v_pairs jsonb;
BEGIN
    WITH withdrawn AS (
        UPDATE world.friendship_events
        SET state = 'withdrawn',
            note = '',
            withdrawn_at = v_at
        WHERE observation_id = NEW.observation_id
          AND state = 'active'
        RETURNING agent_id, peer_agent_id
    )
    SELECT jsonb_agg(DISTINCT jsonb_build_object('a', w.agent_id, 'p', w.peer_agent_id))
      INTO v_pairs
    FROM withdrawn AS w;

    IF v_pairs IS NULL THEN
        RETURN NEW;
    END IF;

    FOR v_pair IN
        SELECT elem ->> 'a' AS agent_id, elem ->> 'p' AS peer_agent_id
        FROM jsonb_array_elements(v_pairs) AS elem
        ORDER BY elem ->> 'a', elem ->> 'p'
    LOOP
        PERFORM world.recompute_friendship(v_pair.agent_id, v_pair.peer_agent_id, v_at);
    END LOOP;

    RETURN NEW;
END $$;
REVOKE ALL ON FUNCTION world.withdraw_observation_friendships() FROM PUBLIC, lina_app;

CREATE TRIGGER observations_withdraw_friendships
    AFTER UPDATE OF state ON world.observations
    FOR EACH ROW
    WHEN (OLD.state = 'active' AND NEW.state IN ('superseded', 'withdrawn'))
    EXECUTE FUNCTION world.withdraw_observation_friendships();

CREATE FUNCTION world.apply_peer_updates(
    p_event_id uuid,
    p_participants text[],
    p_source_kind text,
    p_peer_updates jsonb,
    p_occurred_at timestamptz
) RETURNS integer
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_item jsonb;
    v_agent text;
    v_peer text;
    v_effect text;
    v_note text;
    v_obs_id uuid;
    v_roots text[];
    v_count integer := 0;
BEGIN
    IF p_peer_updates IS NULL THEN
        RETURN 0;
    END IF;
    IF jsonb_typeof(p_peer_updates) <> 'array' THEN
        RAISE EXCEPTION 'peer_updates must be a JSON array'
            USING ERRCODE = 'check_violation';
    END IF;

    v_roots := world.root_sources(ARRAY[p_event_id]);
    IF cardinality(v_roots) = 0 THEN
        RAISE EXCEPTION 'event has no active root sources'
            USING ERRCODE = 'check_violation';
    END IF;

    FOR v_item IN SELECT elem FROM jsonb_array_elements(p_peer_updates) AS elem LOOP
        IF jsonb_typeof(v_item) <> 'object'
           OR EXISTS (
               SELECT 1
               FROM jsonb_object_keys(v_item) AS k
               WHERE k NOT IN ('agent_id', 'peer_agent_id', 'effect', 'note')
           ) THEN
            RAISE EXCEPTION 'peer update must contain only agent_id, peer_agent_id, effect, and note'
                USING ERRCODE = 'check_violation';
        END IF;

        IF jsonb_typeof(v_item -> 'agent_id') <> 'string'
           OR jsonb_typeof(v_item -> 'peer_agent_id') <> 'string'
           OR jsonb_typeof(v_item -> 'effect') <> 'string'
           OR jsonb_typeof(v_item -> 'note') <> 'string' THEN
            RAISE EXCEPTION 'peer update fields must all be strings'
                USING ERRCODE = 'check_violation';
        END IF;

        v_agent := btrim(v_item ->> 'agent_id');
        v_peer := btrim(v_item ->> 'peer_agent_id');
        v_effect := v_item ->> 'effect';
        v_note := btrim(v_item ->> 'note');

        IF v_agent = '' OR v_peer = '' OR v_agent = v_peer THEN
            RAISE EXCEPTION 'peer update must name two distinct agents'
                USING ERRCODE = 'check_violation';
        END IF;
        IF NOT (v_agent = ANY (p_participants)) OR NOT (v_peer = ANY (p_participants)) THEN
            RAISE EXCEPTION 'peer update agents must both participate in the event'
                USING ERRCODE = 'check_violation';
        END IF;
        IF v_effect NOT IN ('closer', 'neutral', 'cooler') THEN
            RAISE EXCEPTION 'unsupported friendship effect %', v_effect
                USING ERRCODE = 'check_violation';
        END IF;
        IF v_note = '' THEN
            RAISE EXCEPTION 'peer update note must not be blank'
                USING ERRCODE = 'check_violation';
        END IF;

        SELECT o.observation_id INTO v_obs_id
        FROM world.observations AS o
        WHERE o.event_id = p_event_id
          AND o.event_revision = 1
          AND o.agent_id = v_agent
          AND o.how = 'witnessed'
          AND o.state = 'active';
        IF NOT FOUND THEN
            RAISE EXCEPTION 'participant % has no active witnessed observation', v_agent
                USING ERRCODE = 'check_violation';
        END IF;

        INSERT INTO world.friendship_events (
            agent_id, peer_agent_id, observation_id, event_id, source_kind,
            root_source_keys, effect, note, occurred_at, state, origin, withdrawn_at
        ) VALUES (
            v_agent, v_peer, v_obs_id, p_event_id, p_source_kind,
            v_roots, v_effect, v_note, p_occurred_at, 'active', 'world', NULL
        );

        PERFORM world.recompute_friendship(v_agent, v_peer, p_occurred_at);
        v_count := v_count + 1;
    END LOOP;

    RETURN v_count;
END $$;
REVOKE ALL ON FUNCTION world.apply_peer_updates(uuid, text[], text, jsonb, timestamptz) FROM PUBLIC, lina_app;

-- Records a 2-agent or group (3+) private exchange strictly as World state (no session, room, or
-- transcript), updating each specified directional perspective from its own witnessed observation.
CREATE FUNCTION world.record_private_exchange(
    p_expected_generation bigint,
    p_event_id uuid,
    p_occurred_at timestamptz,
    p_participants text[],
    p_cause text,
    p_caused_by_event_id uuid,
    p_summary text,
    p_outcome jsonb,
    p_made_from text[],
    p_trust_grade text,
    p_participant_views jsonb,
    p_peer_updates jsonb
) RETURNS TABLE (
    event_id uuid,
    revision integer,
    observation_ids uuid[],
    friendship_updates integer
)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_ev record;
    v_participants text[];
    v_updates integer;
BEGIN
    PERFORM world.require_active_generation(p_expected_generation, p_occurred_at);

    SELECT ce.event_id, ce.revision, ce.observation_ids
      INTO v_ev
    FROM world.commit_event(
        p_event_id, 'private_exchange', p_occurred_at, p_participants, p_cause,
        p_caused_by_event_id, p_summary, p_outcome, p_made_from, p_trust_grade,
        p_participant_views
    ) AS ce;

    SELECT e.participants INTO v_participants
    FROM world.shared_events AS e
    WHERE e.event_id = v_ev.event_id;

    v_updates := world.apply_peer_updates(
        v_ev.event_id, v_participants, 'direct_exchange', p_peer_updates, p_occurred_at
    );
    PERFORM world.advance_processed_at(p_occurred_at);

    RETURN QUERY SELECT v_ev.event_id, v_ev.revision, v_ev.observation_ids, v_updates;
END $$;
REVOKE ALL ON FUNCTION world.record_private_exchange(bigint, uuid, timestamptz, text[], text, uuid, text, jsonb, text[], text, jsonb, jsonb) FROM PUBLIC, lina_app;

-- Records only the allowed shared-work event fact and conservative directional updates; holds no
-- private exchange text, source text, or competence/review authority.
CREATE FUNCTION world.record_shared_work_event(
    p_expected_generation bigint,
    p_event_id uuid,
    p_occurred_at timestamptz,
    p_participants text[],
    p_cause text,
    p_caused_by_event_id uuid,
    p_summary text,
    p_made_from text[],
    p_trust_grade text,
    p_participant_views jsonb,
    p_peer_updates jsonb
) RETURNS TABLE (
    event_id uuid,
    revision integer,
    observation_ids uuid[],
    friendship_updates integer
)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_ev record;
    v_participants text[];
    v_updates integer;
BEGIN
    PERFORM world.require_active_generation(p_expected_generation, p_occurred_at);

    SELECT ce.event_id, ce.revision, ce.observation_ids
      INTO v_ev
    FROM world.commit_event(
        p_event_id, 'event', p_occurred_at, p_participants, p_cause,
        p_caused_by_event_id, p_summary, NULL, p_made_from, p_trust_grade,
        p_participant_views
    ) AS ce;

    SELECT e.participants INTO v_participants
    FROM world.shared_events AS e
    WHERE e.event_id = v_ev.event_id;

    IF cardinality(v_participants) < 2 THEN
        RAISE EXCEPTION 'shared work event requires at least two participants'
            USING ERRCODE = 'check_violation';
    END IF;

    v_updates := world.apply_peer_updates(
        v_ev.event_id, v_participants, 'shared_work', p_peer_updates, p_occurred_at
    );
    PERFORM world.advance_processed_at(p_occurred_at);

    RETURN QUERY SELECT v_ev.event_id, v_ev.revision, v_ev.observation_ids, v_updates;
END $$;
REVOKE ALL ON FUNCTION world.record_shared_work_event(bigint, uuid, timestamptz, text[], text, uuid, text, text[], text, jsonb, jsonb) FROM PUBLIC, lina_app;

-- Records an allowed relayed account as indirect experience linked to its source observation.
-- Repeated retellings of the same underlying event share one canonical root cause.
CREATE FUNCTION world.record_heard_friendship_signal(
    p_expected_generation bigint,
    p_listener_agent text,
    p_peer_agent text,
    p_source_observation_id uuid,
    p_allowed_detail text,
    p_effect text,
    p_note text,
    p_observed_at timestamptz
) RETURNS uuid
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_at timestamptz := coalesce(p_observed_at, now());
    v_listener text := btrim(coalesce(p_listener_agent, ''));
    v_peer text := btrim(coalesce(p_peer_agent, ''));
    v_note text := btrim(coalesce(p_note, ''));
    v_obs_id uuid;
    v_event_id uuid;
    v_roots text[];
BEGIN
    PERFORM world.require_active_generation(p_expected_generation, v_at);

    IF v_listener = '' OR v_peer = '' OR v_listener = v_peer THEN
        RAISE EXCEPTION 'listener and peer must be two distinct agents'
            USING ERRCODE = 'check_violation';
    END IF;
    IF p_effect IS NULL OR p_effect NOT IN ('closer', 'neutral', 'cooler') THEN
        RAISE EXCEPTION 'unsupported friendship effect %', p_effect
            USING ERRCODE = 'check_violation';
    END IF;
    IF v_note = '' THEN
        RAISE EXCEPTION 'friendship note must not be blank'
            USING ERRCODE = 'check_violation';
    END IF;

    v_obs_id := world.record_heard_observation_from_obs(
        NULL, v_listener, p_source_observation_id, p_allowed_detail, v_at
    );

    SELECT o.event_id INTO v_event_id
    FROM world.observations AS o
    WHERE o.observation_id = v_obs_id;

    v_roots := world.root_sources(ARRAY[v_event_id]);

    INSERT INTO world.friendship_events (
        agent_id, peer_agent_id, observation_id, event_id, source_kind,
        root_source_keys, effect, note, occurred_at, state, origin, withdrawn_at
    ) VALUES (
        v_listener, v_peer, v_obs_id, v_event_id, 'heard_account',
        v_roots, p_effect, v_note, v_at, 'active', 'world', NULL
    );

    PERFORM world.recompute_friendship(v_listener, v_peer, v_at);
    PERFORM world.advance_processed_at(v_at);

    RETURN v_obs_id;
END $$;
REVOKE ALL ON FUNCTION world.record_heard_friendship_signal(bigint, text, text, uuid, text, text, text, timestamptz) FROM PUBLIC, lina_app;

-- Records an agent reading another agent's published Timeline post (#338) and letting that reading
-- inform its own directional stance without creating any work, fact, or authority.
CREATE FUNCTION world.record_post_read_friendship_signal(
    p_expected_generation bigint,
    p_reader_agent text,
    p_post_id uuid,
    p_effect text,
    p_note text,
    p_read_at timestamptz
) RETURNS uuid
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_at timestamptz := coalesce(p_read_at, now());
    v_reader text := btrim(coalesce(p_reader_agent, ''));
    v_note text := btrim(coalesce(p_note, ''));
    v_post record;
    v_obs_id uuid;
    v_roots text[];
BEGIN
    PERFORM world.require_active_generation(p_expected_generation, v_at);

    IF v_reader = '' THEN
        RAISE EXCEPTION 'reader agent must not be blank'
            USING ERRCODE = 'check_violation';
    END IF;
    IF p_effect IS NULL OR p_effect NOT IN ('closer', 'neutral', 'cooler') THEN
        RAISE EXCEPTION 'unsupported friendship effect %', p_effect
            USING ERRCODE = 'check_violation';
    END IF;
    IF v_note = '' THEN
        RAISE EXCEPTION 'friendship note must not be blank'
            USING ERRCODE = 'check_violation';
    END IF;

    SELECT pp.author_agent_id, pp.event_id
      INTO v_post
    FROM world.read_published_post(p_post_id) AS pp;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'post is missing, withdrawn, or based on a superseded event revision'
            USING ERRCODE = 'check_violation';
    END IF;
    IF v_post.author_agent_id = v_reader THEN
        RAISE EXCEPTION 'reading own post does not update peer friendship'
            USING ERRCODE = 'check_violation';
    END IF;

    v_obs_id := world.record_heard_observation_from_post(NULL, v_reader, p_post_id, v_at);
    v_roots := world.root_sources(ARRAY[v_post.event_id]);

    INSERT INTO world.friendship_events (
        agent_id, peer_agent_id, observation_id, event_id, source_kind,
        root_source_keys, effect, note, occurred_at, state, origin, withdrawn_at
    ) VALUES (
        v_reader, v_post.author_agent_id, v_obs_id, v_post.event_id, 'post_read',
        v_roots, p_effect, v_note, v_at, 'active', 'world', NULL
    );

    PERFORM world.recompute_friendship(v_reader, v_post.author_agent_id, v_at);
    PERFORM world.advance_processed_at(v_at);

    RETURN v_obs_id;
END $$;
REVOKE ALL ON FUNCTION world.record_post_read_friendship_signal(bigint, text, uuid, text, text, timestamptz) FROM PUBLIC, lina_app;
