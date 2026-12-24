-- A visit to a place strengthens a taste only when something gave it a reason (lina#96, gate rule 1).
-- Restated from 0346: world.independent_episode_stats (same signature) and world.record_taste_evidence, dropped and
-- created again with two optional parameters, so a call without them still works and a place it names is a bare visit.
-- Rows from before keep what they counted for: their is_visit is NULL and nothing here recomputes a taste.
-- Rollback: drop world.record_taste_evidence with its two last parameters, restore both functions from 0346, then drop
-- world.had_company(uuid), world.is_taste_place(text, text, text), the three columns and world.visit_reason.

-- What may give a visit a reason. Each counts the same. To add one, extend this check and VisitReason in
-- core/src/world/tastes.rs.
CREATE DOMAIN world.visit_reason AS text
    CONSTRAINT visit_reason_check CHECK (VALUE IN ('learned', 'company'));

ALTER TABLE world.taste_evidence
    ADD COLUMN is_visit boolean,
    ADD COLUMN visit_reason world.visit_reason,
    -- Whether the missing reason is all that keeps it from counting.
    ADD COLUMN lacks_only_reason boolean NOT NULL DEFAULT false,
    ADD CONSTRAINT taste_evidence_visit_check CHECK (
        (visit_reason IS NULL OR is_visit IS TRUE)
        AND (is_visit IS NOT TRUE OR visit_reason IS NOT NULL OR NOT eligible)
        AND (NOT lacks_only_reason OR (is_visit IS TRUE AND visit_reason IS NULL))
    );

-- Whether a taste is for a place: by its kind, or because the agent has a place of that name on record, so another kind
-- or spelling does not turn a bare visit into a liking that counts.
CREATE FUNCTION world.is_taste_place(p_agent_id text, p_target_kind text, p_label text) RETURNS boolean
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT p_target_kind = 'place' OR EXISTS (
        SELECT
        FROM world.tastes AS t
        WHERE t.agent_id = p_agent_id
          AND t.entry_mode = 'episode'
          AND t.status <> 'forgotten'
          AND t.target_kind IN ('place', 'whereabouts')
          AND regexp_replace(lower(t.label), E'^(the|an?)\\s+|\\s+', '', 'g')
            = regexp_replace(lower(p_label), E'^(the|an?)\\s+|\\s+', '', 'g')
    );
$$;
REVOKE ALL ON FUNCTION world.is_taste_place(text, text, text) FROM PUBLIC, lina_app;

-- Whether somebody else took part in an event the calling agent witnessed. What it only heard of is no company.
CREATE FUNCTION world.had_company(p_observation_id uuid) RETURNS boolean
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT EXISTS (
        SELECT
        FROM world.observations AS o
        JOIN world.shared_events AS e
          ON e.event_id = o.event_id AND e.revision = o.event_revision
        WHERE o.observation_id = p_observation_id
          AND o.agent_id = public.lina_current_agent()
          AND o.how = 'witnessed'
          AND o.state = 'active'
          AND e.participants <> ARRAY[o.agent_id]
    );
$$;
REVOKE ALL ON FUNCTION world.had_company(uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION world.had_company(uuid) TO lina_app;

-- A bare visit adds no episode and joins no two, but one that shares an episode or a root with a counted visit still
-- dates it: a retelling with a reason is as old as the visit it retells. A row out for another reason dates nothing, as
-- before.
CREATE OR REPLACE FUNCTION world.independent_episode_stats(
    p_agent_id text,
    p_taste_id bigint,
    p_sign smallint,
    p_after_seq bigint
) RETURNS TABLE (
    episode_count integer,
    day_count integer
)
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    WITH RECURSIVE dated_rows AS (
        SELECT e.evidence_seq AS id,
               e.episode_key,
               e.observed_on,
               e.eligible,
               CASE WHEN cardinality(e.root_source_keys) > 0
                    THEN e.root_source_keys
                    ELSE ARRAY[e.episode_key]
               END AS roots
        FROM world.taste_evidence AS e
        WHERE e.agent_id = p_agent_id
          AND e.taste_id = p_taste_id
          AND NOT e.is_legacy
          AND (e.eligible OR e.lacks_only_reason)
          AND e.sign = p_sign
          AND (p_after_seq IS NULL OR e.evidence_seq > p_after_seq)
    ),
    eligible_rows AS (
        SELECT id, episode_key, observed_on, roots FROM dated_rows WHERE eligible
    ),
    edges(a, b) AS (
        SELECT r1.id, r2.id
        FROM eligible_rows AS r1
        JOIN eligible_rows AS r2
          ON r1.episode_key = r2.episode_key
          OR r1.roots && r2.roots
    ),
    closure(start_id, reach_id) AS (
        SELECT id, id FROM eligible_rows
        UNION
        SELECT c.start_id, ed.b
        FROM closure AS c
        JOIN edges AS ed ON ed.a = c.reach_id
    ),
    row_comp AS (
        SELECT c.start_id AS id, min(c.reach_id) AS comp_id
        FROM closure AS c
        GROUP BY c.start_id
    ),
    components AS (
        SELECT rc.comp_id, min(d.observed_on) AS first_day
        FROM row_comp AS rc
        JOIN eligible_rows AS er ON er.id = rc.id
        JOIN dated_rows AS d
          ON d.id = er.id
          OR (NOT d.eligible AND (d.episode_key = er.episode_key OR d.roots && er.roots))
        GROUP BY rc.comp_id
    )
    SELECT coalesce(count(*), 0)::integer,
           coalesce(count(DISTINCT first_day), 0)::integer
    FROM components;
$$;

DROP FUNCTION world.record_taste_evidence(text, text, text, text, smallint, text, text, date, text, text, text, bigint, uuid, uuid, uuid, text, boolean, text[], text, text[], text, timestamptz);
CREATE FUNCTION world.record_taste_evidence(
    p_record_kind text,
    p_target_kind text,
    p_label text,
    p_valence text,
    p_sign smallint,
    p_episode_key text,
    p_episode_kind text,
    p_observed_on date,
    p_source_kind text,
    p_source_ref text,
    p_source_revision text,
    p_message_id bigint,
    p_goal_id uuid,
    p_world_event_id uuid,
    p_observation_id uuid,
    p_origin_kind text,
    p_person_asserted boolean,
    p_made_from_keys text[],
    p_whereabouts_time text,
    p_whereabouts_days text[],
    p_note text,
    p_at timestamptz,
    p_is_visit boolean DEFAULT NULL,
    p_visit_reason text DEFAULT NULL
) RETURNS TABLE (
    taste_id bigint,
    status text,
    origin_kind text,
    eligible boolean,
    support_episodes integer,
    support_days integer,
    contrary_episodes integer
)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
#variable_conflict use_column
DECLARE
    v_agent text := public.lina_current_agent();
    v_at timestamptz := coalesce(p_at, now());
    v_label text := btrim(coalesce(p_label, ''));
    v_target_kind text := CASE WHEN p_record_kind = 'whereabouts' THEN 'whereabouts' ELSE p_target_kind END;
    v_label_hash bytea;
    v_taste_id bigint;
    v_origin text := coalesce(p_origin_kind, 'real');
    v_obs_ok boolean := true;
    v_roots text[];
    v_made_from text[] := coalesce(p_made_from_keys, '{}'::text[]);
    v_event_made_from text[];
    v_eligible boolean;
    v_lacks_only_reason boolean;
    v_is_visit boolean;
    v_visit_reason world.visit_reason := p_visit_reason;
    v_journal_uid text;
    v_days text[] := coalesce(p_whereabouts_days, '{}'::text[]);
    v_time text := nullif(btrim(coalesce(p_whereabouts_time, '')), '');
    v_day text;
    v_res record;
BEGIN
    IF v_agent IS NULL THEN
        RAISE EXCEPTION 'agent context required to record taste evidence'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF p_record_kind NOT IN ('taste', 'whereabouts') THEN
        RAISE EXCEPTION 'unsupported record_kind %', p_record_kind
            USING ERRCODE = 'check_violation';
    END IF;
    IF p_record_kind = 'taste' AND p_target_kind = 'whereabouts' THEN
        RAISE EXCEPTION 'a taste for a place has the target kind place'
            USING ERRCODE = 'check_violation';
    END IF;
    IF p_valence NOT IN ('like', 'dislike') OR p_sign NOT IN (-1, 1) THEN
        RAISE EXCEPTION 'valence must be like/dislike and sign must be -1 or 1'
            USING ERRCODE = 'check_violation';
    END IF;
    IF NOT world.valid_taste_label(v_label) THEN
        RAISE EXCEPTION 'taste label must be a short noun phrase without sentences or instructions'
            USING ERRCODE = 'check_violation';
    END IF;
    IF world.is_protected_taste_ground(v_label) THEN
        RAISE EXCEPTION 'taste candidate touches protected ground and cannot be written'
            USING ERRCODE = 'check_violation';
    END IF;
    IF p_record_kind = 'whereabouts' THEN
        IF v_time IS NOT NULL AND (NOT world.valid_taste_label(v_time) OR world.is_protected_taste_ground(v_time)) THEN
            RAISE EXCEPTION 'whereabouts time label is invalid or touches protected ground'
                USING ERRCODE = 'check_violation';
        END IF;
        FOREACH v_day IN ARRAY v_days LOOP
            IF NOT world.valid_taste_label(v_day) OR world.is_protected_taste_ground(v_day) THEN
                RAISE EXCEPTION 'whereabouts day label is invalid or touches protected ground'
                    USING ERRCODE = 'check_violation';
            END IF;
        END LOOP;
    ELSE
        v_time := NULL;
        v_days := '{}'::text[];
    END IF;
    IF p_episode_key IS NULL OR btrim(p_episode_key) = '' THEN
        RAISE EXCEPTION 'episode_key must not be blank'
            USING ERRCODE = 'check_violation';
    END IF;
    IF p_source_ref IS NULL OR btrim(p_source_ref) = '' OR p_source_revision IS NULL OR btrim(p_source_revision) = '' THEN
        RAISE EXCEPTION 'source_ref and source_revision must not be blank'
            USING ERRCODE = 'check_violation';
    END IF;
    IF p_source_kind = 'person_entry' THEN
        RAISE EXCEPTION 'use world.state_whereabouts for owner-stated whereabouts'
            USING ERRCODE = 'check_violation';
    END IF;

    -- Lock order: talk.messages -> world.shared_events -> world.observations -> world.tastes.
    IF p_message_id IS NOT NULL AND NOT talk.lock_taste_message_source(
        v_agent,
        p_message_id,
        p_source_revision,
        false
    ) THEN
        RAISE EXCEPTION 'cited source message is missing, forgotten, stale, or not owned by the calling agent'
            USING ERRCODE = 'check_violation';
    END IF;

    -- Lock world.shared_events -> world.observations before world.tastes to match 0340 lock order.
    IF p_episode_kind = 'world_event' THEN
        IF p_world_event_id IS NULL OR p_observation_id IS NULL THEN
            RAISE EXCEPTION 'world_event evidence requires world_event_id and observation_id'
                USING ERRCODE = 'check_violation';
        END IF;
        v_origin := 'world';
        PERFORM 1 FROM world.shared_events AS e WHERE e.event_id = p_world_event_id FOR SHARE;
        PERFORM 1 FROM world.observations AS o WHERE o.observation_id = p_observation_id FOR SHARE;

        SELECT EXISTS (
            SELECT 1
            FROM world.observations AS o
            JOIN world.shared_events AS e
              ON e.event_id = o.event_id
            WHERE o.observation_id = p_observation_id
              AND o.event_id = p_world_event_id
              AND o.agent_id = v_agent
              AND o.state = 'active'
              AND o.how = 'witnessed'
              AND e.state = 'active'
              AND e.revision = o.event_revision
        )
        INTO v_obs_ok;

        IF NOT EXISTS (
            SELECT 1
            FROM world.observations AS o
            WHERE o.observation_id = p_observation_id
              AND o.event_id = p_world_event_id
              AND o.agent_id = v_agent
        ) THEN
            RAISE EXCEPTION 'observation must belong to the calling agent and event'
                USING ERRCODE = 'check_violation';
        END IF;

        v_roots := world.root_sources(ARRAY[p_world_event_id]);
        IF cardinality(v_roots) = 0 THEN
            v_roots := ARRAY['world:event:' || p_world_event_id::text];
        END IF;
        v_event_made_from := world.event_made_from_keys(p_world_event_id);
        SELECT coalesce(array_agg(DISTINCT k ORDER BY k), '{}'::text[])
          INTO v_made_from
        FROM unnest(v_made_from || v_event_made_from) AS k
        WHERE k IS NOT NULL AND btrim(k) <> '';
    ELSE
        IF p_world_event_id IS NOT NULL OR p_observation_id IS NOT NULL THEN
            RAISE EXCEPTION 'non-world evidence must not carry world event or observation ids'
                USING ERRCODE = 'check_violation';
        END IF;
        v_roots := ARRAY[btrim(p_episode_key)];
        SELECT coalesce(array_agg(DISTINCT k ORDER BY k), '{}'::text[])
          INTO v_made_from
        FROM unnest(v_made_from) AS k
        WHERE k IS NOT NULL AND btrim(k) <> '';
    END IF;

    -- Where the agent was is no taste, so whereabouts carry no visit and count each time. For a taste, a place is a
    -- visit unless the caller says it was not there, and a World event always is one.
    IF p_record_kind = 'taste' THEN
        v_is_visit := p_is_visit;
        IF world.is_taste_place(v_agent, v_target_kind, v_label) THEN
            v_is_visit := p_episode_kind = 'world_event' OR coalesce(p_is_visit, true);
        END IF;
    END IF;
    IF v_visit_reason IS NOT NULL AND v_is_visit IS NOT TRUE THEN
        RAISE EXCEPTION 'only a visit has a visit reason'
            USING ERRCODE = 'check_violation';
    END IF;
    -- The event knows who was there, whatever the caller says.
    IF v_visit_reason = 'company' AND p_episode_kind = 'world_event'
        AND NOT world.had_company(p_observation_id) THEN
        v_visit_reason := NULL;
    END IF;

    v_label_hash := sha256(convert_to(v_label, 'UTF8'));
    SELECT t.id INTO v_taste_id
    FROM world.tastes AS t
    WHERE t.agent_id = v_agent
      AND t.target_kind = v_target_kind
      AND t.label_hash = v_label_hash
      AND t.entry_mode = 'episode'
      AND t.status <> 'forgotten'
    FOR UPDATE;

    IF NOT FOUND THEN
        INSERT INTO world.tastes (
            agent_id, target_kind, label, label_hash, valence, status,
            entry_mode, record_kind, origin_kind
        ) VALUES (
            v_agent, v_target_kind, v_label, v_label_hash, p_valence::world.taste_valence, 'candidate',
            'episode', p_record_kind, 'real'
        )
        RETURNING id INTO v_taste_id;

        INSERT INTO world.taste_events (
            agent_id, taste_id, reason, changed_by, to_status, source_ref, source_revision, note
        ) VALUES (
            v_agent, v_taste_id, 'created', 'world', 'candidate',
            btrim(p_source_ref), btrim(p_source_revision), p_note
        );
    END IF;

    -- Rule 3 (agent's own reaction only; not assertion/summary/other agent/outside/inner/hypothetical)
    -- and Rule 7 (event made_from this taste or its derived ancestors cannot feed itself). A reason lifts neither: it is
    -- one more thing a visit needs (Rule 1).
    v_eligible :=
        p_source_kind = 'agent_reaction'
        AND NOT coalesce(p_person_asserted, false)
        AND v_obs_ok
        AND NOT EXISTS (
            SELECT 1
            FROM unnest(v_made_from) AS mk
            WHERE mk IN (
                'taste:' || v_taste_id::text,
                'world:taste:' || v_taste_id::text,
                'whereabouts:' || v_taste_id::text
            )
        );
    v_lacks_only_reason := v_eligible AND v_is_visit IS TRUE AND v_visit_reason IS NULL;
    v_eligible := v_eligible AND NOT v_lacks_only_reason;

    v_journal_uid := btrim(p_episode_key) || '|' || btrim(p_source_ref);

    INSERT INTO world.taste_evidence (
        agent_id, taste_id, journal_uid, message_uids, observed_on, sign, note,
        is_legacy, episode_key, episode_kind, source_kind, source_ref, source_revision,
        message_id, goal_id, world_event_id, observation_id, origin_kind,
        person_asserted, root_source_keys, made_from_keys,
        statement_time, statement_days, eligible, created_at, is_visit, visit_reason,
        lacks_only_reason
    ) VALUES (
        v_agent, v_taste_id, v_journal_uid, '{}'::text[], p_observed_on, p_sign, p_note,
        false, btrim(p_episode_key), p_episode_kind, p_source_kind, btrim(p_source_ref), btrim(p_source_revision),
        p_message_id, p_goal_id, p_world_event_id, p_observation_id, v_origin,
        coalesce(p_person_asserted, false), v_roots, v_made_from,
        v_time, v_days, v_eligible, v_at, v_is_visit, v_visit_reason,
        v_lacks_only_reason
    )
    ON CONFLICT (agent_id, taste_id, journal_uid) DO NOTHING;

    IF FOUND THEN
        INSERT INTO world.taste_events (
            agent_id, taste_id, reason, changed_by, source_ref, source_revision, note
        ) VALUES (
            v_agent, v_taste_id, 'evidence_added', 'world',
            btrim(p_source_ref), btrim(p_source_revision), p_note
        );
    END IF;

    SELECT * INTO v_res FROM world.recompute_taste_state(v_agent, v_taste_id, v_at);
    RETURN QUERY SELECT v_taste_id, v_res.status, v_res.origin_kind, v_eligible,
                        v_res.support_episodes, v_res.support_days, v_res.contrary_episodes;
END $$;
REVOKE ALL ON FUNCTION world.record_taste_evidence(text, text, text, text, smallint, text, text, date, text, text, text, bigint, uuid, uuid, uuid, text, boolean, text[], text, text[], text, timestamptz, boolean, text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION world.record_taste_evidence(text, text, text, text, smallint, text, text, date, text, text, text, bigint, uuid, uuid, uuid, text, boolean, text[], text, text[], text, timestamptz, boolean, text) TO lina_app;
