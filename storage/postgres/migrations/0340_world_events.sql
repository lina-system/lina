-- Shared World events, per-agent observations, separate Timeline posts, and private per-agent
-- interpretations in memory (lina#2194).
-- Rollback: DROP TABLE memory.world_interpretations, world.observations, world.posts, world.shared_events;
--     DROP FUNCTION memory.recompute_world_interpretation(uuid, integer, text, timestamptz),
--         memory.withdraw_world_event_interpretations(uuid[], uuid[], timestamptz),
--         memory.record_world_interpretation(uuid, text, uuid[], text, text, timestamptz),
--         memory.enforce_world_interpretation_origin(),
--         world.withdraw_event(uuid, integer, timestamptz),
--         world.correct_event(uuid, integer, timestamptz, text[], text, text, jsonb, text[], text, jsonb, timestamptz),
--         world.record_heard_observation_from_post(uuid, text, uuid, timestamptz),
--         world.list_published_posts(integer),
--         world.read_published_post(uuid),
--         world.publish_post(uuid, uuid, integer, text, text, timestamptz),
--         world.record_heard_observation_from_obs(uuid, text, uuid, text, timestamptz),
--         world.commit_event(uuid, text, timestamptz, text[], text, uuid, text, jsonb, text[], text, jsonb),
--         world.dependent_events(uuid),
--         world.lock_verified_observations(text, uuid[]),
--         world.verified_observations(text, uuid[]),
--         world.root_sources(uuid[]),
--         world.source_event_revision(text),
--         world.source_event_id(text),
--         world.valid_outcome(jsonb),
--         world.valid_participants(text[]),
--         world.enforce_fiction_origin().

CREATE FUNCTION world.enforce_fiction_origin() RETURNS trigger
    LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF NEW.origin IS DISTINCT FROM 'world' THEN
        RAISE EXCEPTION 'world record origin must be world'
            USING ERRCODE = 'check_violation';
    END IF;
    IF TG_OP = 'UPDATE' AND OLD.origin IS DISTINCT FROM NEW.origin THEN
        RAISE EXCEPTION 'world record origin is immutable'
            USING ERRCODE = 'check_violation';
    END IF;
    RETURN NEW;
END $$;
REVOKE ALL ON FUNCTION world.enforce_fiction_origin() FROM PUBLIC, lina_app;

CREATE FUNCTION memory.enforce_world_interpretation_origin() RETURNS trigger
    LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF NEW.origin IS DISTINCT FROM 'world' THEN
        RAISE EXCEPTION 'world interpretation origin must be world'
            USING ERRCODE = 'check_violation';
    END IF;
    IF TG_OP = 'UPDATE' AND OLD.origin IS DISTINCT FROM NEW.origin THEN
        RAISE EXCEPTION 'world interpretation origin is immutable'
            USING ERRCODE = 'check_violation';
    END IF;
    RETURN NEW;
END $$;
REVOKE ALL ON FUNCTION memory.enforce_world_interpretation_origin() FROM PUBLIC, lina_app;

CREATE FUNCTION world.valid_participants(p_participants text[]) RETURNS boolean
    LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT coalesce(cardinality(p_participants), 0) >= 1
       AND NOT EXISTS (
           SELECT 1
           FROM unnest(p_participants) AS p
           WHERE p IS NULL OR btrim(p) = ''
       );
$$;
REVOKE ALL ON FUNCTION world.valid_participants(text[]) FROM PUBLIC, lina_app;

-- Private exchanges keep only permitted outcome fields and reject transcript or room keys.
CREATE FUNCTION world.valid_outcome(p_outcome jsonb) RETURNS boolean
    LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT p_outcome IS NOT NULL
       AND jsonb_typeof(p_outcome) = 'object'
       AND NOT EXISTS (
           SELECT 1
           FROM jsonb_object_keys(p_outcome) AS k
           WHERE k NOT IN ('summary', 'agreement', 'mood_shift', 'tags')
       )
       AND p_outcome ? 'summary'
       AND jsonb_typeof(p_outcome -> 'summary') = 'string'
       AND btrim(p_outcome ->> 'summary') <> ''
       AND (NOT p_outcome ? 'agreement' OR jsonb_typeof(p_outcome -> 'agreement') IN ('string', 'null'))
       AND (NOT p_outcome ? 'mood_shift' OR jsonb_typeof(p_outcome -> 'mood_shift') IN ('string', 'null'))
       AND (
           NOT p_outcome ? 'tags'
           OR (
               jsonb_typeof(p_outcome -> 'tags') = 'array'
               AND NOT EXISTS (
                   SELECT 1
                   FROM jsonb_array_elements(p_outcome -> 'tags') AS t
                   WHERE jsonb_typeof(t) <> 'string'
               )
           )
       );
$$;
REVOKE ALL ON FUNCTION world.valid_outcome(jsonb) FROM PUBLIC, lina_app;

CREATE TABLE world.shared_events (
    event_id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    kind text NOT NULL DEFAULT 'event' CHECK (kind IN ('event', 'private_exchange')),
    occurred_at timestamptz NOT NULL,
    participants text[] NOT NULL CHECK (world.valid_participants(participants)),
    cause text NOT NULL CHECK (btrim(cause) <> ''),
    caused_by_event_id uuid REFERENCES world.shared_events (event_id) ON DELETE RESTRICT,
    summary text NOT NULL,
    outcome jsonb,
    made_from text[] NOT NULL DEFAULT '{}'::text[],
    revision integer NOT NULL DEFAULT 1 CHECK (revision >= 1),
    state text NOT NULL DEFAULT 'active' CHECK (state IN ('active', 'withdrawn')),
    -- Server-set fiction marker, kept separate from trust_grade.
    origin text NOT NULL DEFAULT 'world' CHECK (origin = 'world'),
    trust_grade text NOT NULL DEFAULT 'external' CHECK (trust_grade IN ('owner', 'agent', 'external')),
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    withdrawn_at timestamptz,
    CHECK (kind <> 'private_exchange' OR cardinality(participants) >= 2),
    CHECK (
        (state = 'withdrawn' AND summary = '' AND outcome IS NULL AND withdrawn_at IS NOT NULL)
        OR (state = 'active' AND btrim(summary) <> '' AND withdrawn_at IS NULL)
    ),
    CHECK (
        (kind = 'event' AND outcome IS NULL)
        OR (kind = 'private_exchange' AND (state = 'withdrawn' OR world.valid_outcome(outcome)))
    )
);
CREATE INDEX events_occurred_at ON world.shared_events (occurred_at DESC);
CREATE INDEX events_made_from ON world.shared_events USING gin (made_from);
CREATE TRIGGER events_lock_origin BEFORE INSERT OR UPDATE ON world.shared_events
    FOR EACH ROW EXECUTE FUNCTION world.enforce_fiction_origin();
ALTER TABLE world.shared_events ENABLE ROW LEVEL SECURITY;
REVOKE ALL ON world.shared_events FROM PUBLIC, lina_app;

CREATE TABLE world.posts (
    post_id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    event_id uuid NOT NULL REFERENCES world.shared_events (event_id) ON DELETE RESTRICT,
    event_revision integer NOT NULL CHECK (event_revision >= 1),
    author_agent_id text NOT NULL CHECK (btrim(author_agent_id) <> ''),
    body text NOT NULL,
    published_at timestamptz NOT NULL DEFAULT now(),
    state text NOT NULL DEFAULT 'published' CHECK (state IN ('published', 'withdrawn')),
    origin text NOT NULL DEFAULT 'world' CHECK (origin = 'world'),
    trust_grade text NOT NULL DEFAULT 'external' CHECK (trust_grade IN ('owner', 'agent', 'external')),
    withdrawn_at timestamptz,
    CHECK (
        (state = 'withdrawn' AND body = '' AND withdrawn_at IS NOT NULL)
        OR (state = 'published' AND btrim(body) <> '' AND withdrawn_at IS NULL)
    )
);
CREATE INDEX posts_event_id ON world.posts (event_id);
CREATE INDEX posts_published ON world.posts (published_at DESC) WHERE state = 'published';
CREATE TRIGGER posts_lock_origin BEFORE INSERT OR UPDATE ON world.posts
    FOR EACH ROW EXECUTE FUNCTION world.enforce_fiction_origin();
ALTER TABLE world.posts ENABLE ROW LEVEL SECURITY;
REVOKE ALL ON world.posts FROM PUBLIC, lina_app;
GRANT SELECT ON world.posts TO lina_app;
CREATE POLICY lina_agent_rows ON world.posts FOR SELECT TO lina_app
    USING (author_agent_id = public.lina_current_agent());

CREATE TABLE world.observations (
    observation_id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    event_id uuid NOT NULL REFERENCES world.shared_events (event_id) ON DELETE RESTRICT,
    event_revision integer NOT NULL CHECK (event_revision >= 1),
    agent_id text NOT NULL CHECK (btrim(agent_id) <> ''),
    how text NOT NULL CHECK (how IN ('witnessed', 'heard')),
    heard_from_agent text,
    heard_from_post_id uuid REFERENCES world.posts (post_id) ON DELETE RESTRICT,
    heard_from_observation_id uuid REFERENCES world.observations (observation_id) ON DELETE RESTRICT,
    source_ref text NOT NULL CHECK (btrim(source_ref) <> ''),
    detail text NOT NULL,
    state text NOT NULL DEFAULT 'active' CHECK (state IN ('active', 'superseded', 'withdrawn')),
    origin text NOT NULL DEFAULT 'world' CHECK (origin = 'world'),
    trust_grade text NOT NULL DEFAULT 'external' CHECK (trust_grade IN ('owner', 'agent', 'external')),
    observed_at timestamptz NOT NULL DEFAULT now(),
    withdrawn_at timestamptz,
    CHECK (
        (how = 'witnessed' AND heard_from_agent IS NULL AND heard_from_post_id IS NULL AND heard_from_observation_id IS NULL)
        OR (
            how = 'heard'
            AND heard_from_agent IS NOT NULL
            AND btrim(heard_from_agent) <> ''
            AND ((heard_from_observation_id IS NOT NULL) <> (heard_from_post_id IS NOT NULL))
        )
    ),
    CHECK (
        (state IN ('superseded', 'withdrawn') AND detail = '' AND withdrawn_at IS NOT NULL)
        OR (state = 'active' AND btrim(detail) <> '' AND withdrawn_at IS NULL)
    )
);
CREATE UNIQUE INDEX observations_witnessed_unique
    ON world.observations (event_id, event_revision, agent_id)
    WHERE how = 'witnessed';
CREATE INDEX observations_event_id ON world.observations (event_id);
CREATE INDEX observations_agent_active ON world.observations (agent_id, observed_at DESC) WHERE state = 'active';
CREATE INDEX observations_from_post ON world.observations (heard_from_post_id) WHERE heard_from_post_id IS NOT NULL;
CREATE INDEX observations_from_obs ON world.observations (heard_from_observation_id) WHERE heard_from_observation_id IS NOT NULL;
CREATE TRIGGER observations_lock_origin BEFORE INSERT OR UPDATE ON world.observations
    FOR EACH ROW EXECUTE FUNCTION world.enforce_fiction_origin();
REVOKE ALL ON world.observations FROM PUBLIC, lina_app;
GRANT SELECT ON world.observations TO lina_app;
-- The DDL event trigger (0206) already enabled and forced RLS with lina_agent_rows.
ALTER POLICY lina_agent_rows ON world.observations TO lina_app
    USING (agent_id = public.lina_current_agent())
    WITH CHECK (agent_id = public.lina_current_agent());

-- Created in schema memory so the DDL event trigger (0206) enforces and forces agent RLS.
CREATE TABLE memory.world_interpretations (
    interpretation_id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    agent_id text NOT NULL CHECK (btrim(agent_id) <> ''),
    subject_key text NOT NULL CHECK (btrim(subject_key) <> ''),
    event_ids uuid[] NOT NULL DEFAULT '{}'::uuid[],
    observation_ids uuid[] NOT NULL DEFAULT '{}'::uuid[],
    source_keys text[] NOT NULL DEFAULT '{}'::text[],
    independent_source_count integer NOT NULL DEFAULT 0 CHECK (independent_source_count >= 0),
    text text NOT NULL,
    revision integer NOT NULL DEFAULT 1 CHECK (revision >= 1),
    state text NOT NULL DEFAULT 'active' CHECK (state IN ('active', 'stale', 'withdrawn')),
    origin text NOT NULL DEFAULT 'world' CHECK (origin = 'world'),
    trust_grade text NOT NULL DEFAULT 'external' CHECK (trust_grade IN ('owner', 'agent', 'external')),
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    withdrawn_at timestamptz,
    CHECK (
        (
            state = 'active'
            AND btrim(text) <> ''
            AND cardinality(observation_ids) >= 1
            AND cardinality(source_keys) >= 1
            AND independent_source_count = cardinality(source_keys)
            AND withdrawn_at IS NULL
        )
        OR (
            state = 'stale'
            AND text = ''
            AND cardinality(observation_ids) >= 1
            AND withdrawn_at IS NULL
        )
        OR (
            state = 'withdrawn'
            AND text = ''
            AND cardinality(observation_ids) = 0
            AND cardinality(event_ids) = 0
            AND cardinality(source_keys) = 0
            AND independent_source_count = 0
            AND withdrawn_at IS NOT NULL
        )
    )
);
CREATE INDEX world_interpretations_agent_state ON memory.world_interpretations (agent_id, state, updated_at DESC);
CREATE INDEX world_interpretations_events ON memory.world_interpretations USING gin (event_ids);
CREATE INDEX world_interpretations_observations ON memory.world_interpretations USING gin (observation_ids);
CREATE TRIGGER world_interpretations_lock_origin BEFORE INSERT OR UPDATE ON memory.world_interpretations
    FOR EACH ROW EXECUTE FUNCTION memory.enforce_world_interpretation_origin();
REVOKE ALL ON memory.world_interpretations FROM PUBLIC, lina_app;
GRANT SELECT ON memory.world_interpretations TO lina_app;

CREATE FUNCTION world.source_event_id(p_key text) RETURNS uuid
    LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT CASE
        WHEN p_key ~ '^world:event:[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}@[1-9][0-9]{0,8}$'
        THEN split_part(substr(p_key, 13), '@', 1)::uuid
    END;
$$;
REVOKE ALL ON FUNCTION world.source_event_id(text) FROM PUBLIC, lina_app;

CREATE FUNCTION world.source_event_revision(p_key text) RETURNS integer
    LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT CASE
        WHEN p_key ~ '^world:event:[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}@[1-9][0-9]{0,8}$'
        THEN split_part(substr(p_key, 13), '@', 2)::integer
    END;
$$;
REVOKE ALL ON FUNCTION world.source_event_revision(text) FROM PUBLIC, lina_app;

-- Canonical root sources across active events so retellings of the same event or shared original
-- count once rather than multiplying independent evidence. Uses UNION to deduplicate visited nodes
-- in diamond provenance graphs instead of expanding every path.
CREATE FUNCTION world.root_sources(p_event_ids uuid[]) RETURNS text[]
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    WITH RECURSIVE walk(event_id, made_from) AS (
        SELECT e.event_id, e.made_from
        FROM world.shared_events AS e
        WHERE e.event_id = ANY (coalesce(p_event_ids, '{}'::uuid[]))
          AND e.state = 'active'
        UNION
        SELECT parent.event_id, parent.made_from
        FROM walk AS w
        CROSS JOIN LATERAL unnest(w.made_from) AS src(key)
        JOIN world.shared_events AS parent
          ON starts_with(src.key, 'world:event:')
         AND parent.event_id = world.source_event_id(src.key)
         AND parent.revision = world.source_event_revision(src.key)
        WHERE parent.state = 'active'
    ),
    leaves AS (
        SELECT 'world:event:' || w.event_id::text AS root_key
        FROM walk AS w
        WHERE cardinality(w.made_from) = 0
        UNION
        SELECT src.key AS root_key
        FROM walk AS w
        CROSS JOIN LATERAL unnest(w.made_from) AS src(key)
        WHERE NOT starts_with(src.key, 'world:event:')
    )
    SELECT coalesce(array_agg(DISTINCT root_key ORDER BY root_key), '{}'::text[])
    FROM leaves;
$$;
REVOKE ALL ON FUNCTION world.root_sources(uuid[]) FROM PUBLIC, lina_app;

CREATE FUNCTION world.verified_observations(p_agent_id text, p_observation_ids uuid[])
    RETURNS TABLE (
        observation_id uuid,
        event_id uuid,
        event_revision integer,
        root_source_keys text[]
    )
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT o.observation_id,
           o.event_id,
           o.event_revision,
           world.root_sources(ARRAY[o.event_id]) AS root_source_keys
    FROM world.observations AS o
    JOIN world.shared_events AS e
      ON e.event_id = o.event_id
    WHERE o.observation_id = ANY (coalesce(p_observation_ids, '{}'::uuid[]))
      AND o.agent_id = p_agent_id
      AND o.state = 'active'
      AND e.state = 'active'
      AND e.revision = o.event_revision;
$$;
REVOKE ALL ON FUNCTION world.verified_observations(text, uuid[]) FROM PUBLIC, lina_app;

-- Locking counterpart used by interpretation writes and recomputes to serialize against
-- world.correct_event and world.withdraw_event. Lock order: world.shared_events -> world.observations.
CREATE FUNCTION world.lock_verified_observations(p_agent_id text, p_observation_ids uuid[])
    RETURNS TABLE (
        observation_id uuid,
        event_id uuid,
        event_revision integer,
        root_source_keys text[]
    )
    LANGUAGE plpgsql VOLATILE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_obs_ids uuid[] := coalesce(p_observation_ids, '{}'::uuid[]);
    v_event_ids uuid[];
BEGIN
    SELECT coalesce(array_agg(DISTINCT o.event_id ORDER BY o.event_id), '{}'::uuid[])
      INTO v_event_ids
    FROM world.observations AS o
    WHERE o.observation_id = ANY (v_obs_ids)
      AND o.agent_id = p_agent_id;

    PERFORM 1
    FROM world.shared_events AS e
    WHERE e.event_id = ANY (v_event_ids)
    ORDER BY e.event_id
    FOR SHARE;

    PERFORM 1
    FROM world.observations AS o
    WHERE o.observation_id = ANY (v_obs_ids)
      AND o.agent_id = p_agent_id
    ORDER BY o.observation_id
    FOR SHARE;

    RETURN QUERY
    SELECT vo.observation_id, vo.event_id, vo.event_revision, vo.root_source_keys
    FROM world.verified_observations(p_agent_id, v_obs_ids) AS vo;
END $$;
REVOKE ALL ON FUNCTION world.lock_verified_observations(text, uuid[]) FROM PUBLIC, lina_app;

CREATE FUNCTION world.dependent_events(p_root_event_id uuid) RETURNS uuid[]
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    WITH RECURSIVE deps(event_id) AS (
        SELECT e.event_id
        FROM world.shared_events AS e
        WHERE e.event_id = p_root_event_id
        UNION
        SELECT child.event_id
        FROM deps AS d
        JOIN world.shared_events AS child
          ON EXISTS (
              SELECT 1
              FROM unnest(child.made_from) AS mk
              WHERE starts_with(mk, 'world:event:')
                AND world.source_event_id(mk) = d.event_id
          )
    )
    SELECT coalesce(array_agg(event_id ORDER BY event_id), '{}'::uuid[])
    FROM deps;
$$;
REVOKE ALL ON FUNCTION world.dependent_events(uuid) FROM PUBLIC, lina_app;

CREATE FUNCTION memory.record_world_interpretation(
    p_interpretation_id uuid,
    p_subject_key text,
    p_observation_ids uuid[],
    p_text text,
    p_trust_grade text,
    p_at timestamptz
) RETURNS TABLE (
    interpretation_id uuid,
    revision integer,
    event_ids uuid[],
    source_keys text[],
    independent_source_count integer
)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_agent text := public.lina_current_agent();
    v_id uuid := coalesce(p_interpretation_id, gen_random_uuid());
    v_at timestamptz := coalesce(p_at, now());
    v_grade text := coalesce(p_trust_grade, 'external');
    v_obs uuid[];
    v_verified_count integer;
    v_events uuid[];
    v_sources text[];
BEGIN
    IF v_agent IS NULL THEN
        RAISE EXCEPTION 'agent context required to record world interpretation'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF p_subject_key IS NULL OR btrim(p_subject_key) = '' THEN
        RAISE EXCEPTION 'subject_key must not be blank'
            USING ERRCODE = 'check_violation';
    END IF;
    IF p_text IS NULL OR btrim(p_text) = '' THEN
        RAISE EXCEPTION 'interpretation text must not be blank'
            USING ERRCODE = 'check_violation';
    END IF;
    IF EXISTS (SELECT 1 FROM unnest(coalesce(p_observation_ids, '{}'::uuid[])) AS o WHERE o IS NULL) THEN
        RAISE EXCEPTION 'observation_ids must not contain null'
            USING ERRCODE = 'check_violation';
    END IF;

    SELECT coalesce(array_agg(DISTINCT o ORDER BY o), '{}'::uuid[])
      INTO v_obs
    FROM unnest(coalesce(p_observation_ids, '{}'::uuid[])) AS o;

    IF cardinality(v_obs) = 0 THEN
        RAISE EXCEPTION 'at least one observation is required'
            USING ERRCODE = 'check_violation';
    END IF;

    WITH verified AS (
        SELECT vo.observation_id, vo.event_id, vo.root_source_keys
        FROM world.lock_verified_observations(v_agent, v_obs) AS vo
    ),
    keys AS (
        SELECT DISTINCT k
        FROM verified AS v
        CROSS JOIN LATERAL unnest(v.root_source_keys) AS s(k)
    )
    SELECT (SELECT count(*)::integer FROM verified),
           (SELECT coalesce(array_agg(DISTINCT v.event_id ORDER BY v.event_id), '{}'::uuid[]) FROM verified AS v),
           (SELECT coalesce(array_agg(k ORDER BY k), '{}'::text[]) FROM keys)
      INTO v_verified_count, v_events, v_sources;

    IF v_verified_count <> cardinality(v_obs) OR cardinality(v_sources) = 0 THEN
        RAISE EXCEPTION 'observations must all be live, current, and owned by the calling agent'
            USING ERRCODE = 'check_violation';
    END IF;

    INSERT INTO memory.world_interpretations (
        interpretation_id, agent_id, subject_key, event_ids, observation_ids,
        source_keys, independent_source_count, text, revision, state, origin,
        trust_grade, created_at, updated_at, withdrawn_at
    ) VALUES (
        v_id, v_agent, btrim(p_subject_key), v_events, v_obs,
        v_sources, cardinality(v_sources), btrim(p_text), 1, 'active', 'world',
        v_grade, v_at, v_at, NULL
    );

    RETURN QUERY SELECT v_id, 1, v_events, v_sources, cardinality(v_sources);
END $$;
REVOKE ALL ON FUNCTION memory.record_world_interpretation(uuid, text, uuid[], text, text, timestamptz) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.record_world_interpretation(uuid, text, uuid[], text, text, timestamptz) TO lina_app;

-- Called by World inside the same transaction as event correction or withdrawal.
CREATE FUNCTION memory.withdraw_world_event_interpretations(
    p_event_ids uuid[],
    p_observation_ids uuid[],
    p_at timestamptz
) RETURNS integer
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_at timestamptz := coalesce(p_at, now());
    v_rec record;
    v_remaining uuid[];
    v_obs uuid[];
    v_events uuid[];
    v_sources text[];
    v_updated integer := 0;
BEGIN
    FOR v_rec IN
        SELECT wi.interpretation_id, wi.agent_id, wi.observation_ids, wi.revision
        FROM memory.world_interpretations AS wi
        WHERE wi.state IN ('active', 'stale')
          AND (
              wi.event_ids && coalesce(p_event_ids, '{}'::uuid[])
              OR wi.observation_ids && coalesce(p_observation_ids, '{}'::uuid[])
          )
        ORDER BY wi.interpretation_id
        FOR UPDATE
    LOOP
        SELECT coalesce(array_agg(DISTINCT o ORDER BY o), '{}'::uuid[])
          INTO v_remaining
        FROM unnest(v_rec.observation_ids) AS o
        WHERE NOT (o = ANY (coalesce(p_observation_ids, '{}'::uuid[])));

        IF cardinality(v_remaining) > 0 THEN
            WITH verified AS (
                SELECT vo.observation_id, vo.event_id, vo.root_source_keys
                FROM world.verified_observations(v_rec.agent_id, v_remaining) AS vo
            ),
            keys AS (
                SELECT DISTINCT k
                FROM verified AS v
                CROSS JOIN LATERAL unnest(v.root_source_keys) AS s(k)
            )
            SELECT (SELECT coalesce(array_agg(DISTINCT v.observation_id ORDER BY v.observation_id), '{}'::uuid[]) FROM verified AS v),
                   (SELECT coalesce(array_agg(DISTINCT v.event_id ORDER BY v.event_id), '{}'::uuid[]) FROM verified AS v),
                   (SELECT coalesce(array_agg(k ORDER BY k), '{}'::text[]) FROM keys)
              INTO v_obs, v_events, v_sources;
        ELSE
            v_obs := '{}'::uuid[];
            v_events := '{}'::uuid[];
            v_sources := '{}'::text[];
        END IF;

        IF cardinality(v_obs) = 0 OR cardinality(v_sources) = 0 THEN
            UPDATE memory.world_interpretations
            SET state = 'withdrawn',
                text = '',
                event_ids = '{}'::uuid[],
                observation_ids = '{}'::uuid[],
                source_keys = '{}'::text[],
                independent_source_count = 0,
                revision = v_rec.revision + 1,
                updated_at = v_at,
                withdrawn_at = v_at
            WHERE interpretation_id = v_rec.interpretation_id;
        ELSE
            UPDATE memory.world_interpretations
            SET state = 'stale',
                text = '',
                event_ids = v_events,
                observation_ids = v_obs,
                source_keys = v_sources,
                independent_source_count = cardinality(v_sources),
                revision = v_rec.revision + 1,
                updated_at = v_at,
                withdrawn_at = NULL
            WHERE interpretation_id = v_rec.interpretation_id;
        END IF;

        v_updated := v_updated + 1;
    END LOOP;

    RETURN v_updated;
END $$;
REVOKE ALL ON FUNCTION memory.withdraw_world_event_interpretations(uuid[], uuid[], timestamptz) FROM PUBLIC, lina_app;

CREATE FUNCTION memory.recompute_world_interpretation(
    p_interpretation_id uuid,
    p_expected_revision integer,
    p_text text,
    p_at timestamptz
) RETURNS boolean
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_agent text := public.lina_current_agent();
    v_at timestamptz := coalesce(p_at, now());
    v_obs_ids uuid[];
    v_rec record;
    v_verified_count integer;
    v_events uuid[];
    v_sources text[];
BEGIN
    IF v_agent IS NULL THEN
        RAISE EXCEPTION 'agent context required to recompute world interpretation'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF p_text IS NULL OR btrim(p_text) = '' THEN
        RAISE EXCEPTION 'interpretation text must not be blank'
            USING ERRCODE = 'check_violation';
    END IF;

    -- Read surviving observation ids without locking memory first so the lock order matches
    -- world.correct_event / world.withdraw_event (events -> observations -> interpretations).
    SELECT wi.observation_ids
      INTO v_obs_ids
    FROM memory.world_interpretations AS wi
    WHERE wi.interpretation_id = p_interpretation_id
      AND wi.agent_id = v_agent
      AND wi.state = 'stale'
      AND wi.revision = p_expected_revision;

    IF NOT FOUND THEN
        RETURN false;
    END IF;

    WITH verified AS (
        SELECT vo.observation_id, vo.event_id, vo.root_source_keys
        FROM world.lock_verified_observations(v_agent, v_obs_ids) AS vo
    ),
    keys AS (
        SELECT DISTINCT k
        FROM verified AS v
        CROSS JOIN LATERAL unnest(v.root_source_keys) AS s(k)
    )
    SELECT (SELECT count(*)::integer FROM verified),
           (SELECT coalesce(array_agg(DISTINCT v.event_id ORDER BY v.event_id), '{}'::uuid[]) FROM verified AS v),
           (SELECT coalesce(array_agg(k ORDER BY k), '{}'::text[]) FROM keys)
      INTO v_verified_count, v_events, v_sources;

    SELECT wi.*
      INTO v_rec
    FROM memory.world_interpretations AS wi
    WHERE wi.interpretation_id = p_interpretation_id
      AND wi.agent_id = v_agent
    FOR UPDATE;

    IF NOT FOUND
       OR v_rec.state <> 'stale'
       OR v_rec.revision <> p_expected_revision
       OR v_rec.observation_ids IS DISTINCT FROM v_obs_ids
       OR v_verified_count <> cardinality(v_obs_ids)
       OR cardinality(v_sources) = 0 THEN
        RETURN false;
    END IF;

    UPDATE memory.world_interpretations
    SET state = 'active',
        text = btrim(p_text),
        event_ids = v_events,
        source_keys = v_sources,
        independent_source_count = cardinality(v_sources),
        revision = v_rec.revision + 1,
        updated_at = v_at
    WHERE interpretation_id = p_interpretation_id;

    RETURN true;
END $$;
REVOKE ALL ON FUNCTION memory.recompute_world_interpretation(uuid, integer, text, timestamptz) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.recompute_world_interpretation(uuid, integer, text, timestamptz) TO lina_app;

CREATE FUNCTION world.commit_event(
    p_event_id uuid,
    p_kind text,
    p_occurred_at timestamptz,
    p_participants text[],
    p_cause text,
    p_caused_by_event_id uuid,
    p_summary text,
    p_outcome jsonb,
    p_made_from text[],
    p_trust_grade text,
    p_participant_views jsonb
) RETURNS TABLE (
    event_id uuid,
    revision integer,
    observation_ids uuid[]
)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_event_id uuid := coalesce(p_event_id, gen_random_uuid());
    v_kind text := coalesce(p_kind, 'event');
    v_grade text := coalesce(p_trust_grade, 'external');
    v_participants text[];
    v_made_from text[];
    v_view_keys text[];
    v_agent text;
    v_obs_id uuid;
    v_obs_ids uuid[] := '{}'::uuid[];
BEGIN
    -- Serialize derivation-graph mutations so concurrent commit_event/correct_event/withdraw_event
    -- cannot enumerate a stale dependency set (same advisory-lock pattern as memory.index).
    PERFORM pg_advisory_xact_lock(hashtextextended('world.shared_events.graph', 0));

    IF NOT world.valid_participants(p_participants) THEN
        RAISE EXCEPTION 'participants must be non-empty without blank names'
            USING ERRCODE = 'check_violation';
    END IF;
    SELECT array_agg(DISTINCT btrim(p) ORDER BY btrim(p))
      INTO v_participants
    FROM unnest(p_participants) AS p;

    IF v_kind = 'private_exchange' THEN
        IF cardinality(v_participants) < 2 THEN
            RAISE EXCEPTION 'private_exchange requires at least two participants'
                USING ERRCODE = 'check_violation';
        END IF;
        IF NOT world.valid_outcome(p_outcome) THEN
            RAISE EXCEPTION 'private_exchange outcome must hold only permitted outcome fields'
                USING ERRCODE = 'check_violation';
        END IF;
    ELSIF v_kind = 'event' THEN
        IF p_outcome IS NOT NULL THEN
            RAISE EXCEPTION 'regular event must not carry private exchange outcome'
                USING ERRCODE = 'check_violation';
        END IF;
    ELSE
        RAISE EXCEPTION 'unsupported world event kind %', v_kind
            USING ERRCODE = 'check_violation';
    END IF;

    IF EXISTS (SELECT 1 FROM unnest(coalesce(p_made_from, '{}'::text[])) AS k WHERE k IS NULL OR btrim(k) = '') THEN
        RAISE EXCEPTION 'made_from must not contain blank keys'
            USING ERRCODE = 'check_violation';
    END IF;
    SELECT coalesce(array_agg(DISTINCT btrim(k) ORDER BY btrim(k)), '{}'::text[])
      INTO v_made_from
    FROM unnest(coalesce(p_made_from, '{}'::text[])) AS k;

    PERFORM 1
    FROM world.shared_events AS e
    WHERE e.event_id = ANY (
        ARRAY(
            SELECT world.source_event_id(k)
            FROM unnest(v_made_from) AS k
            WHERE world.source_event_id(k) IS NOT NULL
        )
    )
    ORDER BY e.event_id
    FOR SHARE;

    IF EXISTS (
        SELECT 1
        FROM unnest(v_made_from) AS k
        WHERE starts_with(k, 'world:event:')
          AND (
              world.source_event_id(k) IS NULL
              OR world.source_event_revision(k) IS NULL
              OR NOT EXISTS (
                  SELECT 1
                  FROM world.shared_events AS e
                  WHERE e.event_id = world.source_event_id(k)
                    AND e.revision = world.source_event_revision(k)
                    AND e.state = 'active'
              )
          )
    ) THEN
        RAISE EXCEPTION 'made_from references a missing, withdrawn, or stale world event revision'
            USING ERRCODE = 'check_violation';
    END IF;

    IF p_participant_views IS NULL OR jsonb_typeof(p_participant_views) <> 'object' THEN
        RAISE EXCEPTION 'participant_views must be a JSON object'
            USING ERRCODE = 'check_violation';
    END IF;
    SELECT coalesce(array_agg(k ORDER BY k), '{}'::text[])
      INTO v_view_keys
    FROM jsonb_object_keys(p_participant_views) AS k;
    IF v_view_keys <> v_participants THEN
        RAISE EXCEPTION 'participant_views keys must exactly match participants'
            USING ERRCODE = 'check_violation';
    END IF;

    INSERT INTO world.shared_events (
        event_id, kind, occurred_at, participants, cause, caused_by_event_id,
        summary, outcome, made_from, revision, state, origin, trust_grade
    ) VALUES (
        v_event_id, v_kind, p_occurred_at, v_participants, btrim(p_cause), p_caused_by_event_id,
        btrim(p_summary), p_outcome, v_made_from, 1, 'active', 'world', v_grade
    );

    FOREACH v_agent IN ARRAY v_participants LOOP
        IF jsonb_typeof(p_participant_views -> v_agent) <> 'string'
           OR btrim(p_participant_views ->> v_agent) = '' THEN
            RAISE EXCEPTION 'observation detail for participant % must be a non-blank string', v_agent
                USING ERRCODE = 'check_violation';
        END IF;
        INSERT INTO world.observations (
            event_id, event_revision, agent_id, how, source_ref,
            detail, state, origin, trust_grade, observed_at
        ) VALUES (
            v_event_id, 1, v_agent, 'witnessed', 'world:event:' || v_event_id::text || '@1',
            btrim(p_participant_views ->> v_agent), 'active', 'world', v_grade, p_occurred_at
        )
        RETURNING observation_id INTO v_obs_id;
        v_obs_ids := array_append(v_obs_ids, v_obs_id);
    END LOOP;

    RETURN QUERY SELECT v_event_id, 1, v_obs_ids;
END $$;
REVOKE ALL ON FUNCTION world.commit_event(uuid, text, timestamptz, text[], text, uuid, text, jsonb, text[], text, jsonb) FROM PUBLIC, lina_app;

CREATE FUNCTION world.record_heard_observation_from_obs(
    p_observation_id uuid,
    p_listener_agent text,
    p_source_observation_id uuid,
    p_allowed_detail text,
    p_observed_at timestamptz
) RETURNS uuid
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_obs_id uuid := coalesce(p_observation_id, gen_random_uuid());
    v_src record;
    v_ev record;
BEGIN
    IF p_listener_agent IS NULL OR btrim(p_listener_agent) = '' THEN
        RAISE EXCEPTION 'listener agent must not be blank'
            USING ERRCODE = 'check_violation';
    END IF;
    IF p_allowed_detail IS NULL OR btrim(p_allowed_detail) = '' THEN
        RAISE EXCEPTION 'allowed detail must not be blank'
            USING ERRCODE = 'check_violation';
    END IF;

    SELECT o.event_id INTO v_ev
    FROM world.observations AS o
    WHERE o.observation_id = p_source_observation_id;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'source observation is missing or inactive'
            USING ERRCODE = 'check_violation';
    END IF;

    PERFORM 1
    FROM world.shared_events AS e
    WHERE e.event_id = v_ev.event_id
    FOR SHARE;

    SELECT o.* INTO v_src
    FROM world.observations AS o
    WHERE o.observation_id = p_source_observation_id
      AND o.state = 'active'
    FOR SHARE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'source observation is missing or inactive'
            USING ERRCODE = 'check_violation';
    END IF;
    IF v_src.agent_id = btrim(p_listener_agent) THEN
        RAISE EXCEPTION 'an agent cannot hear an observation from itself'
            USING ERRCODE = 'check_violation';
    END IF;

    SELECT e.* INTO v_ev
    FROM world.shared_events AS e
    WHERE e.event_id = v_src.event_id
      AND e.state = 'active'
      AND e.revision = v_src.event_revision;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'source event is missing, withdrawn, or superseded'
            USING ERRCODE = 'check_violation';
    END IF;

    INSERT INTO world.observations (
        observation_id, event_id, event_revision, agent_id, how,
        heard_from_agent, heard_from_observation_id, source_ref,
        detail, state, origin, trust_grade, observed_at
    ) VALUES (
        v_obs_id, v_src.event_id, v_src.event_revision, btrim(p_listener_agent), 'heard',
        v_src.agent_id, v_src.observation_id, 'obs:' || v_src.observation_id::text,
        btrim(p_allowed_detail), 'active', 'world', v_src.trust_grade, coalesce(p_observed_at, now())
    );

    RETURN v_obs_id;
END $$;
REVOKE ALL ON FUNCTION world.record_heard_observation_from_obs(uuid, text, uuid, text, timestamptz) FROM PUBLIC, lina_app;

CREATE FUNCTION world.publish_post(
    p_post_id uuid,
    p_event_id uuid,
    p_expected_event_revision integer,
    p_author_agent text,
    p_body text,
    p_published_at timestamptz
) RETURNS uuid
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_post_id uuid := coalesce(p_post_id, gen_random_uuid());
    v_ev record;
BEGIN
    IF p_author_agent IS NULL OR btrim(p_author_agent) = '' THEN
        RAISE EXCEPTION 'author agent must not be blank'
            USING ERRCODE = 'check_violation';
    END IF;
    IF p_body IS NULL OR btrim(p_body) = '' THEN
        RAISE EXCEPTION 'post body must not be blank'
            USING ERRCODE = 'check_violation';
    END IF;
    IF p_expected_event_revision IS NULL OR p_expected_event_revision < 1 THEN
        RAISE EXCEPTION 'expected event revision must be positive'
            USING ERRCODE = 'check_violation';
    END IF;

    SELECT e.* INTO v_ev
    FROM world.shared_events AS e
    WHERE e.event_id = p_event_id
      AND e.state = 'active'
    FOR SHARE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'event is missing or withdrawn'
            USING ERRCODE = 'check_violation';
    END IF;
    IF v_ev.revision <> p_expected_event_revision THEN
        RAISE EXCEPTION 'stale expected event revision % (current %)', p_expected_event_revision, v_ev.revision
            USING ERRCODE = 'serialization_failure';
    END IF;

    PERFORM 1
    FROM world.observations AS o
    WHERE o.event_id = p_event_id
      AND o.event_revision = v_ev.revision
      AND o.agent_id = btrim(p_author_agent)
      AND o.state = 'active'
    ORDER BY o.observation_id
    FOR SHARE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'author has no active observation for this event revision'
            USING ERRCODE = 'insufficient_privilege';
    END IF;

    INSERT INTO world.posts (
        post_id, event_id, event_revision, author_agent_id, body,
        published_at, state, origin, trust_grade, withdrawn_at
    ) VALUES (
        v_post_id, p_event_id, v_ev.revision, btrim(p_author_agent), btrim(p_body),
        coalesce(p_published_at, now()), 'published', 'world', v_ev.trust_grade, NULL
    );

    RETURN v_post_id;
END $$;
REVOKE ALL ON FUNCTION world.publish_post(uuid, uuid, integer, text, text, timestamptz) FROM PUBLIC, lina_app;

-- Timeline published-post read interface: returns only published fields, never private event
-- state (cause, participants, outcome) or raw observations.
CREATE FUNCTION world.read_published_post(p_post_id uuid)
    RETURNS TABLE (
        post_id uuid,
        author_agent_id text,
        event_id uuid,
        event_revision integer,
        body text,
        origin text,
        trust_grade text,
        published_at timestamptz
    )
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT p.post_id, p.author_agent_id, p.event_id, p.event_revision,
           p.body, p.origin, p.trust_grade, p.published_at
    FROM world.posts AS p
    JOIN world.shared_events AS e
      ON e.event_id = p.event_id
    WHERE p.post_id = p_post_id
      AND p.state = 'published'
      AND e.state = 'active'
      AND e.revision = p.event_revision;
$$;
REVOKE ALL ON FUNCTION world.read_published_post(uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION world.read_published_post(uuid) TO lina_app;

CREATE FUNCTION world.list_published_posts(p_limit integer)
    RETURNS TABLE (
        post_id uuid,
        author_agent_id text,
        event_id uuid,
        event_revision integer,
        body text,
        origin text,
        trust_grade text,
        published_at timestamptz
    )
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT p.post_id, p.author_agent_id, p.event_id, p.event_revision,
           p.body, p.origin, p.trust_grade, p.published_at
    FROM world.posts AS p
    JOIN world.shared_events AS e
      ON e.event_id = p.event_id
    WHERE p.state = 'published'
      AND e.state = 'active'
      AND e.revision = p.event_revision
    ORDER BY p.published_at DESC, p.post_id DESC
    LIMIT greatest(coalesce(p_limit, 50), 1);
$$;
REVOKE ALL ON FUNCTION world.list_published_posts(integer) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION world.list_published_posts(integer) TO lina_app;

CREATE FUNCTION world.record_heard_observation_from_post(
    p_observation_id uuid,
    p_listener_agent text,
    p_post_id uuid,
    p_observed_at timestamptz
) RETURNS uuid
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_obs_id uuid := coalesce(p_observation_id, gen_random_uuid());
    v_post record;
BEGIN
    IF p_listener_agent IS NULL OR btrim(p_listener_agent) = '' THEN
        RAISE EXCEPTION 'listener agent must not be blank'
            USING ERRCODE = 'check_violation';
    END IF;

    SELECT p.event_id INTO v_post
    FROM world.posts AS p
    WHERE p.post_id = p_post_id;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'post is missing, withdrawn, or based on a superseded event revision'
            USING ERRCODE = 'check_violation';
    END IF;

    PERFORM 1
    FROM world.shared_events AS e
    WHERE e.event_id = v_post.event_id
    FOR SHARE;

    SELECT p.* INTO v_post
    FROM world.posts AS p
    JOIN world.shared_events AS e
      ON e.event_id = p.event_id
    WHERE p.post_id = p_post_id
      AND p.state = 'published'
      AND e.state = 'active'
      AND e.revision = p.event_revision
    FOR SHARE OF p;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'post is missing, withdrawn, or based on a superseded event revision'
            USING ERRCODE = 'check_violation';
    END IF;

    INSERT INTO world.observations (
        observation_id, event_id, event_revision, agent_id, how,
        heard_from_agent, heard_from_post_id, source_ref,
        detail, state, origin, trust_grade, observed_at
    ) VALUES (
        v_obs_id, v_post.event_id, v_post.event_revision, btrim(p_listener_agent), 'heard',
        v_post.author_agent_id, v_post.post_id, 'post:' || v_post.post_id::text,
        v_post.body, 'active', 'world', v_post.trust_grade, coalesce(p_observed_at, now())
    );

    RETURN v_obs_id;
END $$;
REVOKE ALL ON FUNCTION world.record_heard_observation_from_post(uuid, text, uuid, timestamptz) FROM PUBLIC, lina_app;

CREATE FUNCTION world.correct_event(
    p_event_id uuid,
    p_expected_revision integer,
    p_occurred_at timestamptz,
    p_participants text[],
    p_cause text,
    p_summary text,
    p_outcome jsonb,
    p_made_from text[],
    p_trust_grade text,
    p_participant_views jsonb,
    p_corrected_at timestamptz
) RETURNS TABLE (
    new_revision integer,
    new_observation_ids uuid[],
    withdrawn_event_ids uuid[],
    superseded_observation_ids uuid[],
    withdrawn_post_ids uuid[]
)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_ev record;
    v_at timestamptz := coalesce(p_corrected_at, now());
    v_new_rev integer;
    v_grade text;
    v_participants text[];
    v_made_from text[];
    v_view_keys text[];
    v_all_events uuid[];
    v_child_events uuid[];
    v_superseded_obs uuid[];
    v_child_obs uuid[];
    v_all_obs uuid[];
    v_posts uuid[];
    v_agent text;
    v_obs_id uuid;
    v_new_obs_ids uuid[] := '{}'::uuid[];
BEGIN
    PERFORM pg_advisory_xact_lock(hashtextextended('world.shared_events.graph', 0));

    v_all_events := world.dependent_events(p_event_id);
    PERFORM 1
    FROM world.shared_events AS e
    WHERE e.event_id = ANY (v_all_events)
    ORDER BY e.event_id
    FOR UPDATE;

    SELECT e.* INTO v_ev
    FROM world.shared_events AS e
    WHERE e.event_id = p_event_id;
    IF NOT FOUND OR v_ev.state <> 'active' THEN
        RAISE EXCEPTION 'event is missing or withdrawn'
            USING ERRCODE = 'check_violation';
    END IF;
    IF v_ev.revision <> p_expected_revision THEN
        RAISE EXCEPTION 'stale expected revision % (current %)', p_expected_revision, v_ev.revision
            USING ERRCODE = 'serialization_failure';
    END IF;

    v_new_rev := v_ev.revision + 1;
    v_grade := coalesce(p_trust_grade, v_ev.trust_grade);

    IF NOT world.valid_participants(p_participants) THEN
        RAISE EXCEPTION 'participants must be non-empty without blank names'
            USING ERRCODE = 'check_violation';
    END IF;
    SELECT array_agg(DISTINCT btrim(p) ORDER BY btrim(p))
      INTO v_participants
    FROM unnest(p_participants) AS p;

    IF v_ev.kind = 'private_exchange' THEN
        IF cardinality(v_participants) < 2 THEN
            RAISE EXCEPTION 'private_exchange requires at least two participants'
                USING ERRCODE = 'check_violation';
        END IF;
        IF NOT world.valid_outcome(p_outcome) THEN
            RAISE EXCEPTION 'private_exchange outcome must hold only permitted outcome fields'
                USING ERRCODE = 'check_violation';
        END IF;
    ELSIF p_outcome IS NOT NULL THEN
        RAISE EXCEPTION 'regular event must not carry private exchange outcome'
            USING ERRCODE = 'check_violation';
    END IF;

    IF EXISTS (SELECT 1 FROM unnest(coalesce(p_made_from, '{}'::text[])) AS k WHERE k IS NULL OR btrim(k) = '') THEN
        RAISE EXCEPTION 'made_from must not contain blank keys'
            USING ERRCODE = 'check_violation';
    END IF;
    SELECT coalesce(array_agg(DISTINCT btrim(k) ORDER BY btrim(k)), '{}'::text[])
      INTO v_made_from
    FROM unnest(coalesce(p_made_from, '{}'::text[])) AS k;

    IF p_participant_views IS NULL OR jsonb_typeof(p_participant_views) <> 'object' THEN
        RAISE EXCEPTION 'participant_views must be a JSON object'
            USING ERRCODE = 'check_violation';
    END IF;
    SELECT coalesce(array_agg(k ORDER BY k), '{}'::text[])
      INTO v_view_keys
    FROM jsonb_object_keys(p_participant_views) AS k;
    IF v_view_keys <> v_participants THEN
        RAISE EXCEPTION 'participant_views keys must exactly match participants'
            USING ERRCODE = 'check_violation';
    END IF;

    SELECT coalesce(array_agg(id ORDER BY id), '{}'::uuid[])
      INTO v_child_events
    FROM unnest(v_all_events) AS id
    WHERE id <> p_event_id;

    WITH updated_children AS (
        UPDATE world.shared_events AS e
        SET state = 'withdrawn',
            summary = '',
            outcome = NULL,
            revision = e.revision + 1,
            updated_at = v_at,
            withdrawn_at = v_at
        WHERE e.event_id = ANY (v_child_events)
          AND e.state = 'active'
        RETURNING e.event_id
    )
    SELECT coalesce(array_agg(event_id ORDER BY event_id), '{}'::uuid[])
      INTO v_child_events
    FROM updated_children;

    IF EXISTS (
        SELECT 1
        FROM unnest(v_made_from) AS k
        WHERE starts_with(k, 'world:event:')
          AND (
              world.source_event_id(k) IS NULL
              OR world.source_event_revision(k) IS NULL
              OR world.source_event_id(k) = p_event_id
              OR world.source_event_id(k) = ANY (v_child_events)
          )
    ) THEN
        RAISE EXCEPTION 'made_from references a missing, cyclic, withdrawn, or stale world event revision'
            USING ERRCODE = 'check_violation';
    END IF;

    PERFORM 1
    FROM world.shared_events AS e
    WHERE e.event_id = ANY (
        ARRAY(
            SELECT world.source_event_id(k)
            FROM unnest(v_made_from) AS k
            WHERE world.source_event_id(k) IS NOT NULL
        )
    )
    ORDER BY e.event_id
    FOR SHARE;

    IF EXISTS (
        SELECT 1
        FROM unnest(v_made_from) AS k
        WHERE starts_with(k, 'world:event:')
          AND NOT EXISTS (
              SELECT 1
              FROM world.shared_events AS e
              WHERE e.event_id = world.source_event_id(k)
                AND e.revision = world.source_event_revision(k)
                AND e.state = 'active'
          )
    ) THEN
        RAISE EXCEPTION 'made_from references a missing, cyclic, withdrawn, or stale world event revision'
            USING ERRCODE = 'check_violation';
    END IF;

    UPDATE world.shared_events
    SET occurred_at = p_occurred_at,
        participants = v_participants,
        cause = btrim(p_cause),
        summary = btrim(p_summary),
        outcome = p_outcome,
        made_from = v_made_from,
        trust_grade = v_grade,
        revision = v_new_rev,
        updated_at = v_at
    WHERE event_id = p_event_id;

    WITH superseded AS (
        UPDATE world.observations
        SET state = 'superseded',
            detail = '',
            withdrawn_at = v_at
        WHERE event_id = p_event_id
          AND state = 'active'
        RETURNING observation_id
    )
    SELECT coalesce(array_agg(observation_id ORDER BY observation_id), '{}'::uuid[])
      INTO v_superseded_obs
    FROM superseded;

    WITH withdrawn_child_obs AS (
        UPDATE world.observations
        SET state = 'withdrawn',
            detail = '',
            withdrawn_at = v_at
        WHERE event_id = ANY (v_child_events)
          AND state = 'active'
        RETURNING observation_id
    )
    SELECT coalesce(array_agg(observation_id ORDER BY observation_id), '{}'::uuid[])
      INTO v_child_obs
    FROM withdrawn_child_obs;

    WITH withdrawn_posts AS (
        UPDATE world.posts
        SET state = 'withdrawn',
            body = '',
            withdrawn_at = v_at
        WHERE event_id = ANY (v_all_events)
          AND state = 'published'
        RETURNING post_id
    )
    SELECT coalesce(array_agg(post_id ORDER BY post_id), '{}'::uuid[])
      INTO v_posts
    FROM withdrawn_posts;

    FOREACH v_agent IN ARRAY v_participants LOOP
        IF jsonb_typeof(p_participant_views -> v_agent) <> 'string'
           OR btrim(p_participant_views ->> v_agent) = '' THEN
            RAISE EXCEPTION 'observation detail for participant % must be a non-blank string', v_agent
                USING ERRCODE = 'check_violation';
        END IF;
        INSERT INTO world.observations (
            event_id, event_revision, agent_id, how, source_ref,
            detail, state, origin, trust_grade, observed_at
        ) VALUES (
            p_event_id, v_new_rev, v_agent, 'witnessed',
            'world:event:' || p_event_id::text || '@' || v_new_rev::text,
            btrim(p_participant_views ->> v_agent), 'active', 'world', v_grade, v_at
        )
        RETURNING observation_id INTO v_obs_id;
        v_new_obs_ids := array_append(v_new_obs_ids, v_obs_id);
    END LOOP;

    SELECT coalesce(array_agg(DISTINCT id ORDER BY id), '{}'::uuid[])
      INTO v_all_obs
    FROM unnest(v_superseded_obs || v_child_obs) AS id;

    PERFORM memory.withdraw_world_event_interpretations(v_all_events, v_all_obs, v_at);

    RETURN QUERY SELECT v_new_rev, v_new_obs_ids, v_child_events, v_all_obs, v_posts;
END $$;
REVOKE ALL ON FUNCTION world.correct_event(uuid, integer, timestamptz, text[], text, text, jsonb, text[], text, jsonb, timestamptz) FROM PUBLIC, lina_app;

CREATE FUNCTION world.withdraw_event(
    p_event_id uuid,
    p_expected_revision integer,
    p_withdrawn_at timestamptz
) RETURNS TABLE (
    withdrawn_event_ids uuid[],
    withdrawn_observation_ids uuid[],
    withdrawn_post_ids uuid[]
)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_ev record;
    v_at timestamptz := coalesce(p_withdrawn_at, now());
    v_all_events uuid[];
    v_events uuid[];
    v_obs uuid[];
    v_posts uuid[];
BEGIN
    PERFORM pg_advisory_xact_lock(hashtextextended('world.shared_events.graph', 0));

    v_all_events := world.dependent_events(p_event_id);
    PERFORM 1
    FROM world.shared_events AS e
    WHERE e.event_id = ANY (v_all_events)
    ORDER BY e.event_id
    FOR UPDATE;

    SELECT e.* INTO v_ev
    FROM world.shared_events AS e
    WHERE e.event_id = p_event_id;
    IF NOT FOUND THEN
        RETURN QUERY SELECT '{}'::uuid[], '{}'::uuid[], '{}'::uuid[];
        RETURN;
    END IF;
    IF p_expected_revision IS NOT NULL AND v_ev.revision <> p_expected_revision THEN
        RAISE EXCEPTION 'stale expected revision % (current %)', p_expected_revision, v_ev.revision
            USING ERRCODE = 'serialization_failure';
    END IF;
    IF v_ev.state = 'withdrawn' THEN
        RETURN QUERY SELECT '{}'::uuid[], '{}'::uuid[], '{}'::uuid[];
        RETURN;
    END IF;

    WITH withdrawn_events AS (
        UPDATE world.shared_events AS e
        SET state = 'withdrawn',
            summary = '',
            outcome = NULL,
            revision = e.revision + 1,
            updated_at = v_at,
            withdrawn_at = v_at
        WHERE e.event_id = ANY (v_all_events)
          AND e.state = 'active'
        RETURNING e.event_id
    )
    SELECT coalesce(array_agg(event_id ORDER BY event_id), '{}'::uuid[])
      INTO v_events
    FROM withdrawn_events;

    WITH withdrawn_obs AS (
        UPDATE world.observations
        SET state = 'withdrawn',
            detail = '',
            withdrawn_at = v_at
        WHERE event_id = ANY (v_events)
          AND state = 'active'
        RETURNING observation_id
    )
    SELECT coalesce(array_agg(observation_id ORDER BY observation_id), '{}'::uuid[])
      INTO v_obs
    FROM withdrawn_obs;

    WITH withdrawn_posts AS (
        UPDATE world.posts
        SET state = 'withdrawn',
            body = '',
            withdrawn_at = v_at
        WHERE event_id = ANY (v_events)
          AND state = 'published'
        RETURNING post_id
    )
    SELECT coalesce(array_agg(post_id ORDER BY post_id), '{}'::uuid[])
      INTO v_posts
    FROM withdrawn_posts;

    PERFORM memory.withdraw_world_event_interpretations(v_events, v_obs, v_at);

    RETURN QUERY SELECT v_events, v_obs, v_posts;
END $$;
REVOKE ALL ON FUNCTION world.withdraw_event(uuid, integer, timestamptz) FROM PUBLIC, lina_app;
