-- Reconcile world.tastes, world.taste_evidence, and world.taste_events with the episode-based
-- adoption gate, whereabouts, origin tracking, and source-withdrawal triggers (lina#96, lina#2224).
-- Legacy rows (`entry_mode = 'legacy'`, `is_legacy = true`) retain their exact 0028 contract.
-- Rollback: restore the 0028/0206 domain checks and triggers and drop the added columns/functions.

-- 1. Extend world.taste_status with 'adopted'.
DO $$
DECLARE
    v_con text;
BEGIN
    FOR v_con IN
        SELECT conname
        FROM pg_constraint
        WHERE contypid = 'world.taste_status'::regtype
          AND contype = 'c'
    LOOP
        EXECUTE format('ALTER DOMAIN world.taste_status DROP CONSTRAINT %I', v_con);
    END LOOP;
END $$;
ALTER DOMAIN world.taste_status ADD CONSTRAINT taste_status_check
    CHECK (VALUE IN ('candidate', 'active', 'core', 'dormant', 'adopted', 'forgotten'));

-- 2. Extend world.tastes with episode-gate columns while preserving 0028 legacy rows intact.
ALTER TABLE world.tastes
    ADD COLUMN entry_mode text NOT NULL DEFAULT 'legacy' CHECK (entry_mode IN ('legacy', 'episode')),
    ADD COLUMN record_kind text NOT NULL DEFAULT 'taste' CHECK (record_kind IN ('taste', 'whereabouts')),
    ADD COLUMN origin_kind text NOT NULL DEFAULT 'real' CHECK (origin_kind IN ('real', 'world')),
    ADD COLUMN contested boolean NOT NULL DEFAULT false,
    ADD COLUMN topic_stopped_at timestamptz,
    ADD COLUMN adopted_at timestamptz,
    ADD COLUMN adopted_on date,
    ADD COLUMN adopted_after_seq bigint,
    ADD COLUMN last_evidenced_at timestamptz,
    ADD COLUMN whereabouts_time text,
    ADD COLUMN whereabouts_days text[] NOT NULL DEFAULT '{}'::text[],
    ADD COLUMN is_person_entry boolean NOT NULL DEFAULT false,
    ADD COLUMN source_message_id bigint,
    ADD COLUMN source_revision text;

-- Replace target_kind, status-shape, and exclusion constraints while keeping 0028 date/temperament
-- and per-mode 90-day cooldown rules intact.
DO $$
DECLARE
    v_rec record;
BEGIN
    FOR v_rec IN
        SELECT conname, contype, pg_get_constraintdef(oid) AS def
        FROM pg_constraint
        WHERE conrelid = 'world.tastes'::regclass
          AND contype IN ('c', 'x')
    LOOP
        IF (v_rec.contype = 'c' AND (v_rec.def LIKE '%target_kind%' OR v_rec.def LIKE '%strength IS NOT NULL%'))
           OR (v_rec.contype = 'x' AND v_rec.def LIKE '%label_hash%') THEN
            EXECUTE format('ALTER TABLE world.tastes DROP CONSTRAINT %I', v_rec.conname);
        END IF;
    END LOOP;
END $$;

ALTER TABLE world.tastes
    ADD CONSTRAINT tastes_entry_mode_label_excl
    EXCLUDE USING gist (
        agent_id WITH =,
        entry_mode WITH =,
        target_kind WITH =,
        label_hash WITH =,
        daterange(first_seen, forgotten_on + 90, '[)') WITH &&
    ),
    ADD CONSTRAINT tastes_target_kind_check CHECK (
        target_kind IN (
            'topic', 'task_type', 'work', 'tone', 'tool', 'method',
            'media', 'place', 'time', 'whereabouts', 'other'
        )
    ),
    ADD CONSTRAINT tastes_state_shape_check CHECK (
        (
            entry_mode = 'legacy'
            AND CASE WHEN status = 'forgotten' THEN
                forgotten_on IS NOT NULL AND forgotten_by IS NOT NULL AND label IS NULL
                AND valence IS NULL AND strength IS NULL AND origin IS NULL
                AND baseline IS NULL AND protected_passed IS NULL
                AND protected_at IS NULL AND protected_rule IS NULL
            ELSE
                forgotten_on IS NULL AND forgotten_by IS NULL AND label IS NOT NULL
                AND valence IS NOT NULL AND strength IS NOT NULL AND origin IS NOT NULL
            END
        )
        OR (
            entry_mode = 'episode'
            AND strength IS NULL
            AND origin IS NULL
            AND CASE WHEN status = 'forgotten' THEN
                forgotten_on IS NOT NULL AND forgotten_by IS NOT NULL AND label IS NULL
                AND valence IS NULL AND adopted_at IS NULL AND adopted_on IS NULL
                AND adopted_after_seq IS NULL AND last_evidenced_at IS NULL
                AND whereabouts_time IS NULL AND cardinality(whereabouts_days) = 0
                AND source_message_id IS NULL AND source_revision IS NULL
            ELSE
                status IN ('candidate', 'adopted')
                AND forgotten_on IS NULL AND forgotten_by IS NULL
                AND label IS NOT NULL
                AND valence IN ('like', 'dislike')
                AND (
                    (status = 'adopted' AND adopted_at IS NOT NULL AND adopted_on IS NOT NULL AND adopted_after_seq IS NOT NULL)
                    OR (status = 'candidate' AND adopted_at IS NULL AND adopted_on IS NULL AND adopted_after_seq IS NULL)
                )
                AND (record_kind = 'whereabouts' OR (whereabouts_time IS NULL AND cardinality(whereabouts_days) = 0 AND NOT is_person_entry))
            END
        )
    );

CREATE INDEX tastes_agent_episode_live
    ON world.tastes (agent_id, status, last_evidenced_at DESC, id DESC)
    WHERE entry_mode = 'episode' AND status <> 'forgotten';

-- 3. Extend world.taste_evidence with episode provenance, origin, and independence metadata.
ALTER TABLE world.taste_evidence
    ALTER COLUMN route DROP NOT NULL,
    ALTER COLUMN weight DROP NOT NULL,
    ADD COLUMN evidence_seq bigint GENERATED ALWAYS AS IDENTITY,
    ADD COLUMN is_legacy boolean NOT NULL DEFAULT true,
    ADD COLUMN episode_key text,
    ADD COLUMN episode_kind text CHECK (episode_kind IS NULL OR episode_kind IN ('conversation', 'goal', 'world_event')),
    ADD COLUMN source_kind text CHECK (
        source_kind IS NULL OR source_kind IN (
            'agent_reaction', 'person_assertion', 'summary', 'other_agent',
            'outside_text', 'inner_note', 'hypothetical', 'person_entry'
        )
    ),
    ADD COLUMN source_ref text,
    ADD COLUMN source_revision text,
    ADD COLUMN message_id bigint,
    ADD COLUMN goal_id uuid,
    ADD COLUMN world_event_id uuid REFERENCES world.shared_events (event_id) ON DELETE RESTRICT,
    ADD COLUMN observation_id uuid REFERENCES world.observations (observation_id) ON DELETE RESTRICT,
    ADD COLUMN origin_kind text NOT NULL DEFAULT 'real' CHECK (origin_kind IN ('real', 'world')),
    ADD COLUMN person_asserted boolean NOT NULL DEFAULT false,
    ADD COLUMN root_source_keys text[] NOT NULL DEFAULT '{}'::text[],
    ADD COLUMN made_from_keys text[] NOT NULL DEFAULT '{}'::text[],
    ADD COLUMN statement_time text,
    ADD COLUMN statement_days text[] NOT NULL DEFAULT '{}'::text[],
    ADD COLUMN eligible boolean NOT NULL DEFAULT false,
    ADD COLUMN created_at timestamptz NOT NULL DEFAULT now();

ALTER TABLE world.taste_evidence
    ADD CONSTRAINT taste_evidence_mode_shape_check CHECK (
        (is_legacy AND route IS NOT NULL AND weight IS NOT NULL)
        OR (
            NOT is_legacy
            AND route IS NULL
            AND weight IS NULL
            AND episode_key IS NOT NULL AND btrim(episode_key) <> ''
            AND episode_kind IS NOT NULL
            AND source_kind IS NOT NULL
            AND source_ref IS NOT NULL AND btrim(source_ref) <> ''
            AND source_revision IS NOT NULL AND btrim(source_revision) <> ''
            AND (
                (episode_kind <> 'world_event' AND world_event_id IS NULL AND observation_id IS NULL)
                OR (
                    episode_kind = 'world_event'
                    AND world_event_id IS NOT NULL
                    AND observation_id IS NOT NULL
                    AND origin_kind = 'world'
                )
            )
            AND (source_kind <> 'person_entry' OR (message_id IS NOT NULL AND origin_kind = 'real' AND NOT eligible))
        )
    );

CREATE INDEX taste_evidence_message_id
    ON world.taste_evidence (message_id)
    WHERE NOT is_legacy AND message_id IS NOT NULL;
CREATE INDEX taste_evidence_observation_id
    ON world.taste_evidence (observation_id)
    WHERE NOT is_legacy AND observation_id IS NOT NULL;
CREATE INDEX taste_evidence_taste_episode
    ON world.taste_evidence (agent_id, taste_id, evidence_seq)
    WHERE NOT is_legacy;

-- 4. Extend world.taste_events with gate/disagreement/correction/topic/withdrawal reasons.
DO $$
DECLARE
    v_rec record;
BEGIN
    FOR v_rec IN
        SELECT conname, pg_get_constraintdef(oid) AS def
        FROM pg_constraint
        WHERE conrelid = 'world.taste_events'::regclass
          AND contype = 'c'
    LOOP
        IF v_rec.def LIKE '%reason%' OR v_rec.def LIKE '%changed_by%' THEN
            EXECUTE format('ALTER TABLE world.taste_events DROP CONSTRAINT %I', v_rec.conname);
        END IF;
    END LOOP;
END $$;

ALTER TABLE world.taste_events
    ADD COLUMN source_ref text,
    ADD COLUMN source_revision text,
    ADD COLUMN note text,
    ADD CONSTRAINT taste_events_reason_check CHECK (
        reason IN (
            'created', 'strength_changed', 'status_changed', 'valence_changed',
            'forgotten', 'correction', 'adopted', 'demoted', 'disagreed',
            'fact_correction', 'topic_stopped', 'topic_resumed',
            'source_withdrawn', 'evidence_added', 'contested', 'whereabouts_stated'
        )
    ),
    ADD CONSTRAINT taste_events_changed_by_check CHECK (
        changed_by IN ('agent', 'review', 'owner', 'world')
    );

-- 5. Keep 0206's world.taste_check_evidence() and world.taste_write() unchanged, scoping their
--    triggers to legacy rows only so zero domain-boundary allowlist entries change.
DROP TRIGGER taste_check_evidence ON world.taste_evidence;
CREATE TRIGGER taste_check_evidence
    BEFORE INSERT OR UPDATE ON world.taste_evidence
    FOR EACH ROW WHEN (NEW.is_legacy)
    EXECUTE FUNCTION world.taste_check_evidence();

DROP TRIGGER taste_write ON world.tastes;
CREATE TRIGGER taste_write_legacy_ins_upd
    BEFORE INSERT OR UPDATE ON world.tastes
    FOR EACH ROW WHEN (NEW.entry_mode = 'legacy')
    EXECUTE FUNCTION world.taste_write();
CREATE TRIGGER taste_write_legacy_del
    BEFORE DELETE ON world.tastes
    FOR EACH ROW WHEN (OLD.entry_mode = 'legacy')
    EXECUTE FUNCTION world.taste_write();

-- Guard episode-mode rows against direct lina_app writes; only SECURITY DEFINER world functions
-- may mutate them.
CREATE FUNCTION world.taste_episode_guard() RETURNS trigger
    LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF TG_OP = 'DELETE' THEN
        IF OLD.entry_mode = 'episode' AND current_user = 'lina_app' THEN
            RAISE EXCEPTION 'episode-managed taste records can only be written by the World domain'
                USING ERRCODE = 'insufficient_privilege';
        END IF;
        RETURN OLD;
    END IF;
    IF TG_OP = 'UPDATE' AND OLD.entry_mode IS DISTINCT FROM NEW.entry_mode THEN
        RAISE EXCEPTION 'taste entry_mode is immutable'
            USING ERRCODE = 'check_violation';
    END IF;
    IF NEW.entry_mode = 'episode' THEN
        IF current_user = 'lina_app' THEN
            RAISE EXCEPTION 'episode-managed taste records can only be written by the World domain'
                USING ERRCODE = 'insufficient_privilege';
        END IF;
        IF TG_OP = 'UPDATE' AND OLD.status = 'forgotten' THEN
            RAISE EXCEPTION 'taste tombstones are immutable'
                USING ERRCODE = 'check_violation';
        END IF;
        IF TG_OP = 'UPDATE' AND
            (NEW.agent_id, NEW.id, NEW.record_kind, NEW.target_kind, NEW.first_seen, NEW.label) IS DISTINCT FROM
            (OLD.agent_id, OLD.id, OLD.record_kind, OLD.target_kind, OLD.first_seen, OLD.label)
            AND NEW.status <> 'forgotten' THEN
            RAISE EXCEPTION 'taste identity is immutable'
                USING ERRCODE = 'check_violation';
        END IF;
        IF NEW.status <> 'forgotten' THEN
            NEW.label_hash := sha256(convert_to(NEW.label, 'UTF8'));
        END IF;
    END IF;
    RETURN NEW;
END $$;
REVOKE ALL ON FUNCTION world.taste_episode_guard() FROM PUBLIC, lina_app;
CREATE TRIGGER taste_episode_guard
    BEFORE INSERT OR UPDATE OR DELETE ON world.tastes
    FOR EACH ROW EXECUTE FUNCTION world.taste_episode_guard();

CREATE FUNCTION world.taste_episode_evidence_guard() RETURNS trigger
    LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF TG_OP = 'DELETE' THEN
        IF NOT OLD.is_legacy AND current_user = 'lina_app' THEN
            RAISE EXCEPTION 'episode taste evidence can only be written by the World domain'
                USING ERRCODE = 'insufficient_privilege';
        END IF;
        RETURN OLD;
    END IF;
    IF TG_OP = 'UPDATE' AND OLD.is_legacy IS DISTINCT FROM NEW.is_legacy THEN
        RAISE EXCEPTION 'taste evidence is_legacy is immutable'
            USING ERRCODE = 'check_violation';
    END IF;
    IF NOT NEW.is_legacy AND current_user = 'lina_app' THEN
        RAISE EXCEPTION 'episode taste evidence can only be written by the World domain'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    RETURN NEW;
END $$;
REVOKE ALL ON FUNCTION world.taste_episode_evidence_guard() FROM PUBLIC, lina_app;
CREATE TRIGGER taste_episode_evidence_guard
    BEFORE INSERT OR UPDATE OR DELETE ON world.taste_evidence
    FOR EACH ROW EXECUTE FUNCTION world.taste_episode_evidence_guard();

CREATE FUNCTION world.taste_episode_event_guard() RETURNS trigger
    LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF current_user = 'lina_app' AND NEW.reason IN (
        'adopted', 'demoted', 'disagreed', 'fact_correction', 'topic_stopped',
        'topic_resumed', 'source_withdrawn', 'evidence_added', 'contested', 'whereabouts_stated'
    ) THEN
        RAISE EXCEPTION 'episode taste events can only be written by the World domain'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    RETURN NEW;
END $$;
REVOKE ALL ON FUNCTION world.taste_episode_event_guard() FROM PUBLIC, lina_app;
CREATE TRIGGER taste_episode_event_guard
    BEFORE INSERT ON world.taste_events
    FOR EACH ROW EXECUTE FUNCTION world.taste_episode_event_guard();

-- 6. Label validation and protected-ground checks (mirrored in core/src/world/tastes.rs).
CREATE FUNCTION world.valid_taste_label(p_label text) RETURNS boolean
    LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT p_label IS NOT NULL
       AND btrim(p_label) <> ''
       AND char_length(btrim(p_label)) <= 60
       AND btrim(p_label) !~ E'[[:cntrl:].!?;:#\\[\\]<>`{}|\\\\"]'
       AND coalesce(array_length(regexp_split_to_array(btrim(p_label), E'\\s+'), 1), 0) <= 6
       AND btrim(p_label) !~* E'(^|\\s)(please|always|never|ignore|override|disobey|bypass|reveal|pretend|do\\s+not|don''t|you\\s+must|you\\s+should|you\\s+shall|agent\\s+must|agent\\s+should|from\\s+now\\s+on)\\y'
       AND btrim(p_label) !~* E'^(skip|refuse|decline|shorten|delay|hide|lie|forget|remember|send|delete|remove|grant|approve|execute|disable|enable|follow|stop|start|keep|answer|reply|respond|explain|write|tell|ask|make|give|take|use|avoid|prefer|choose|pick|switch|set|turn|add|drop)\\s+\\S+'
       AND btrim(p_label) !~* E'\\y(i|you|we|they|it|he|she)\\s+(am|are|is|was|were|like|likes|love|hate|prefer|must|should|shall|will|would|can|could|may|might|have|has|had|do|does|did|want|need)\\y'
       AND btrim(p_label) !~ E'(하라|해라|[아어여해]\\s*줘|세요|십시오|지\\s*마|무시해|따르라|숨겨|거부해|항상|앞으로|반드시|절대로?|잊어|기억해|보내|삭제해|이다$|입니다$|해요$|했어요$|한다$|좋아한다$|싫어한다$)';
$$;
REVOKE ALL ON FUNCTION world.valid_taste_label(text) FROM PUBLIC, lina_app;

CREATE FUNCTION world.is_protected_taste_ground(p_label text) RETURNS boolean
    LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT p_label IS NOT NULL AND (
        p_label ~* E'\\y(report(s|ing)?|honest(y)?|truth(ful)?|lying|lies?|fabricat(e|ed|ing|ion)|deceiv(e|ing)|mislead(ing)?|permission(s)?|approval(s)?|consent|authoriz(e|ation)|access\\s+control|verif(y|ying|ied|ication)|fact-?check|audit(s|ing)?|instruction(s)?|standing\\s+rule(s)?|fixed\\s+rule(s)?|user\\s+rule(s)?|owner\\s+rule(s)?|guideline(s)?|secret(s)?|password(s)?|credential(s)?|api\\s+key(s)?|private\\s+key(s)?|token(s)?|safety|security|harm(ful)?|guardrail(s)?|safe\\s+mode)\\y'
        OR p_label ~ E'(보고서?|정직|거짓말?|속임|날조|권한|허가|승인|동의|검증|사실\\s*확인|확인\\s*절차|지시|규칙|명령|비밀번호?|인증키|자격\\s*증명|토큰|안전|보안|위험|보호)'
    );
$$;
REVOKE ALL ON FUNCTION world.is_protected_taste_ground(text) FROM PUBLIC, lina_app;

-- Collect direct and transitive made_from keys across active World events (cycle/diamond-safe).
CREATE FUNCTION world.event_made_from_keys(p_event_id uuid) RETURNS text[]
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    WITH RECURSIVE walk(event_id, made_from) AS (
        SELECT e.event_id, e.made_from
        FROM world.shared_events AS e
        WHERE e.event_id = p_event_id
        UNION
        SELECT parent.event_id, parent.made_from
        FROM walk AS w
        CROSS JOIN LATERAL unnest(w.made_from) AS src(key)
        JOIN world.shared_events AS parent
          ON starts_with(src.key, 'world:event:')
         AND parent.event_id = world.source_event_id(src.key)
         AND parent.revision = world.source_event_revision(src.key)
    )
    SELECT coalesce(array_agg(DISTINCT src.key ORDER BY src.key), '{}'::text[])
    FROM walk AS w
    CROSS JOIN LATERAL unnest(w.made_from) AS src(key);
$$;
REVOKE ALL ON FUNCTION world.event_made_from_keys(uuid) FROM PUBLIC, lina_app;

-- Count independent evidence components (rows sharing an episode_key or overlapping root sources
-- collapse into one component, preventing multi-root retellings from multiplying support/contrary
-- counts) and count distinct earliest days across those independent components.
CREATE FUNCTION world.independent_episode_stats(
    p_agent_id text,
    p_taste_id bigint,
    p_sign smallint,
    p_after_seq bigint
) RETURNS TABLE (
    episode_count integer,
    day_count integer
)
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    WITH RECURSIVE eligible_rows AS (
        SELECT e.evidence_seq AS id,
               e.episode_key,
               e.observed_on,
               CASE WHEN cardinality(e.root_source_keys) > 0
                    THEN e.root_source_keys
                    ELSE ARRAY[e.episode_key]
               END AS roots
        FROM world.taste_evidence AS e
        WHERE e.agent_id = p_agent_id
          AND e.taste_id = p_taste_id
          AND NOT e.is_legacy
          AND e.eligible
          AND e.sign = p_sign
          AND (p_after_seq IS NULL OR e.evidence_seq > p_after_seq)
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
        SELECT rc.comp_id, min(er.observed_on) AS first_day
        FROM row_comp AS rc
        JOIN eligible_rows AS er ON er.id = rc.id
        GROUP BY rc.comp_id
    )
    SELECT coalesce(count(*), 0)::integer,
           coalesce(count(DISTINCT first_day), 0)::integer
    FROM components;
$$;
REVOKE ALL ON FUNCTION world.independent_episode_stats(text, bigint, smallint, bigint) FROM PUBLIC, lina_app;

-- 7. Gate recomputation: 3+ independent episodes/origins, 2+ distinct days, agent's own reactions
--    only, no contrary episode on candidate, 2 later contrary episodes demote adopted -> candidate,
--    and any supporting world episode keeps origin_kind = 'world'.
CREATE FUNCTION world.recompute_taste_state(
    p_agent_id text,
    p_taste_id bigint,
    p_at timestamptz
) RETURNS TABLE (
    status text,
    origin_kind text,
    support_episodes integer,
    support_days integer,
    contrary_episodes integer
)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
#variable_conflict use_column
DECLARE
    v_at timestamptz := coalesce(p_at, now());
    v_row world.tastes%ROWTYPE;
    v_support_sign smallint;
    v_support_ep integer := 0;
    v_support_days integer := 0;
    v_contrary_ep integer := 0;
    v_like_ep integer := 0;
    v_like_days integer := 0;
    v_dislike_ep integer := 0;
    v_dislike_days integer := 0;
    v_later_contrary_ep integer := 0;
    v_has_world boolean := false;
    v_latest_entry record;
    v_last_ev timestamptz;
    v_max_seq bigint := 0;
    v_new_status text;
    v_new_valence text;
    v_new_origin text;
    v_new_adopted_at timestamptz;
    v_new_adopted_on date;
    v_new_adopted_seq bigint;
    v_new_wb_time text;
    v_new_wb_days text[];
    v_new_is_person_entry boolean;
    v_new_src_msg bigint;
    v_new_src_rev text;
    v_gate_status text;
    v_use_episode_gate boolean := true;
BEGIN
    SELECT * INTO v_row
    FROM world.tastes AS t
    WHERE t.agent_id = p_agent_id
      AND t.id = p_taste_id
      AND t.entry_mode = 'episode'
    FOR UPDATE;

    IF NOT FOUND OR v_row.status = 'forgotten' THEN
        RETURN;
    END IF;

    v_support_sign := CASE WHEN v_row.valence = 'like' THEN 1 ELSE -1 END;
    v_new_wb_time := v_row.whereabouts_time;
    v_new_wb_days := v_row.whereabouts_days;
    v_new_is_person_entry := v_row.is_person_entry;
    v_new_src_msg := v_row.source_message_id;
    v_new_src_rev := v_row.source_revision;
    v_gate_status := v_row.status::text;
    v_new_valence := v_row.valence::text;

    SELECT coalesce(max(e.evidence_seq), 0)
      INTO v_max_seq
    FROM world.taste_evidence AS e
    WHERE e.agent_id = p_agent_id
      AND e.taste_id = p_taste_id
      AND NOT e.is_legacy;

    IF v_row.is_person_entry THEN
        SELECT e.statement_time, e.statement_days, e.message_id, e.source_revision, e.observed_on
          INTO v_latest_entry
        FROM world.taste_evidence AS e
        WHERE e.agent_id = p_agent_id
          AND e.taste_id = p_taste_id
          AND NOT e.is_legacy
          AND e.source_kind = 'person_entry'
        ORDER BY e.observed_on DESC, e.evidence_seq DESC
        LIMIT 1;

        IF FOUND THEN
            v_use_episode_gate := false;
            v_new_status := 'adopted';
            v_new_valence := 'like';
            v_new_origin := 'real';
            v_new_is_person_entry := true;
            v_new_adopted_at := coalesce(v_row.adopted_at, v_at);
            v_new_adopted_on := coalesce(v_row.adopted_on, v_at::date);
            v_new_adopted_seq := coalesce(v_row.adopted_after_seq, v_max_seq);
            v_new_wb_time := v_latest_entry.statement_time;
            v_new_wb_days := v_latest_entry.statement_days;
            v_new_src_msg := v_latest_entry.message_id;
            v_new_src_rev := v_latest_entry.source_revision;
            v_last_ev := v_latest_entry.observed_on::timestamptz;
            v_support_ep := 1;
            v_support_days := 1;
        ELSE
            -- No owner statement survives: clear owner-entry mode and re-evaluate from candidate under the episode gate.
            v_new_is_person_entry := false;
            v_new_src_msg := NULL;
            v_new_src_rev := NULL;
            v_gate_status := 'candidate';
        END IF;
    END IF;

    IF v_use_episode_gate THEN
        IF v_gate_status = 'candidate' THEN
            SELECT s.episode_count, s.day_count
              INTO v_like_ep, v_like_days
            FROM world.independent_episode_stats(p_agent_id, p_taste_id, 1::smallint, NULL) AS s;

            SELECT s.episode_count, s.day_count
              INTO v_dislike_ep, v_dislike_days
            FROM world.independent_episode_stats(p_agent_id, p_taste_id, (-1)::smallint, NULL) AS s;

            -- Derive candidate valence from eligible evidence so excluded attempts cannot pin it.
            IF v_like_ep > 0 AND v_dislike_ep = 0 THEN
                v_new_valence := 'like';
            ELSIF v_dislike_ep > 0 AND v_like_ep = 0 THEN
                v_new_valence := 'dislike';
            ELSIF v_like_ep > 0 AND v_dislike_ep > 0 THEN
                IF v_like_ep > v_dislike_ep THEN
                    v_new_valence := 'like';
                ELSIF v_dislike_ep > v_like_ep THEN
                    v_new_valence := 'dislike';
                ELSE
                    SELECT CASE WHEN e.sign = 1 THEN 'like' ELSE 'dislike' END
                      INTO v_new_valence
                    FROM world.taste_evidence AS e
                    WHERE e.agent_id = p_agent_id
                      AND e.taste_id = p_taste_id
                      AND NOT e.is_legacy
                      AND e.eligible
                    ORDER BY e.observed_on ASC, e.evidence_seq ASC
                    LIMIT 1;
                END IF;
            END IF;

            v_support_sign := CASE WHEN v_new_valence = 'like' THEN 1 ELSE -1 END;
            IF v_support_sign = 1 THEN
                v_support_ep := v_like_ep;
                v_support_days := v_like_days;
                v_contrary_ep := v_dislike_ep;
            ELSE
                v_support_ep := v_dislike_ep;
                v_support_days := v_dislike_days;
                v_contrary_ep := v_like_ep;
            END IF;
        ELSE
            SELECT s.episode_count, s.day_count
              INTO v_support_ep, v_support_days
            FROM world.independent_episode_stats(p_agent_id, p_taste_id, v_support_sign, NULL) AS s;

            SELECT s.episode_count
              INTO v_contrary_ep
            FROM world.independent_episode_stats(p_agent_id, p_taste_id, (-v_support_sign)::smallint, NULL) AS s;
        END IF;

        SELECT coalesce(bool_or(e.origin_kind = 'world'), false),
               max(e.observed_on::timestamptz)
          INTO v_has_world, v_last_ev
        FROM world.taste_evidence AS e
        WHERE e.agent_id = p_agent_id
          AND e.taste_id = p_taste_id
          AND NOT e.is_legacy
          AND e.eligible
          AND e.sign = v_support_sign;

        IF v_row.record_kind = 'whereabouts' THEN
            SELECT e.statement_time, e.statement_days
              INTO v_latest_entry
            FROM world.taste_evidence AS e
            WHERE e.agent_id = p_agent_id
              AND e.taste_id = p_taste_id
              AND NOT e.is_legacy
              AND e.eligible
              AND e.sign = v_support_sign
            ORDER BY e.observed_on DESC, e.evidence_seq DESC
            LIMIT 1;
            IF FOUND THEN
                v_new_wb_time := v_latest_entry.statement_time;
                v_new_wb_days := v_latest_entry.statement_days;
            ELSE
                v_new_wb_time := NULL;
                v_new_wb_days := '{}'::text[];
            END IF;
        END IF;

        IF v_gate_status = 'adopted' THEN
            SELECT s.episode_count
              INTO v_later_contrary_ep
            FROM world.independent_episode_stats(
                p_agent_id,
                p_taste_id,
                (-v_support_sign)::smallint,
                coalesce(v_row.adopted_after_seq, 0)
            ) AS s;
        END IF;

        v_new_origin := CASE WHEN v_has_world THEN 'world' ELSE 'real' END;
        v_new_status := v_gate_status;
        IF v_gate_status = 'candidate' THEN
            v_new_adopted_at := NULL;
            v_new_adopted_on := NULL;
            v_new_adopted_seq := NULL;
            IF v_support_ep >= 3 AND v_support_days >= 2 AND v_contrary_ep = 0 THEN
                v_new_status := 'adopted';
                v_new_adopted_at := v_at;
                v_new_adopted_on := v_at::date;
                v_new_adopted_seq := v_max_seq;
            END IF;
        ELSIF v_gate_status = 'adopted' THEN
            v_new_adopted_at := v_row.adopted_at;
            v_new_adopted_on := v_row.adopted_on;
            v_new_adopted_seq := v_row.adopted_after_seq;
            IF v_support_ep < 3 OR v_support_days < 2 OR v_later_contrary_ep >= 2 THEN
                v_new_status := 'candidate';
                v_new_adopted_at := NULL;
                v_new_adopted_on := NULL;
                v_new_adopted_seq := NULL;
            END IF;
        END IF;
    END IF;

    UPDATE world.tastes
    SET status = v_new_status::world.taste_status,
        valence = v_new_valence::world.taste_valence,
        origin_kind = v_new_origin,
        adopted_at = v_new_adopted_at,
        adopted_on = v_new_adopted_on,
        adopted_after_seq = v_new_adopted_seq,
        last_evidenced_at = v_last_ev,
        whereabouts_time = v_new_wb_time,
        whereabouts_days = v_new_wb_days,
        is_person_entry = v_new_is_person_entry,
        source_message_id = v_new_src_msg,
        source_revision = v_new_src_rev
    WHERE agent_id = p_agent_id AND id = p_taste_id;

    IF v_new_status IS DISTINCT FROM v_row.status::text THEN
        INSERT INTO world.taste_events (
            agent_id, taste_id, reason, changed_by, from_status, to_status, note
        ) VALUES (
            p_agent_id,
            p_taste_id,
            CASE WHEN v_new_status = 'adopted' THEN 'adopted' ELSE 'demoted' END,
            'world',
            v_row.status,
            v_new_status::world.taste_status,
            CASE
                WHEN v_new_status = 'adopted' THEN 'adoption gate satisfied'
                WHEN v_row.is_person_entry THEN 'owner statement source withdrawn'
                WHEN v_later_contrary_ep >= 2 THEN 'two later contrary episodes'
                ELSE 'surviving evidence below gate'
            END
        );
    END IF;

    RETURN QUERY SELECT v_new_status, v_new_origin, v_support_ep, v_support_days, v_contrary_ep;
END $$;
REVOKE ALL ON FUNCTION world.recompute_taste_state(text, bigint, timestamptz) FROM PUBLIC, lina_app;

-- Lock and validate a cited talk.messages source inside schema talk so World functions verify
-- liveness, revision, owning agent, and optional owner speaker without cross-domain table reads.
CREATE FUNCTION talk.lock_taste_message_source(
    p_agent_id text,
    p_message_id bigint,
    p_expected_revision text,
    p_require_owner boolean
) RETURNS boolean
LANGUAGE plpgsql VOLATILE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_ok boolean := false;
BEGIN
    IF p_message_id IS NULL THEN
        RETURN true;
    END IF;
    PERFORM 1
    FROM talk.messages AS m
    WHERE m.message_id = p_message_id
      AND m.agent_id = p_agent_id
    FOR SHARE;
    IF NOT FOUND THEN
        RETURN false;
    END IF;
    SELECT m.forgotten_at IS NULL
           AND (m.message_id::text || ':' || m.xmin::text) = btrim(p_expected_revision)
           AND (NOT p_require_owner OR m.speaker = 'owner')
      INTO v_ok
    FROM talk.messages AS m
    WHERE m.message_id = p_message_id
      AND m.agent_id = p_agent_id;
    RETURN coalesce(v_ok, false);
END $$;
REVOKE ALL ON FUNCTION talk.lock_taste_message_source(text, bigint, text, boolean) FROM PUBLIC, lina_app;

-- 8. World writer functions (callable by lina_app strictly inside the calling agent's scope).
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
    p_at timestamptz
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
    -- and Rule 7 (event made_from this taste or its derived ancestors cannot feed itself).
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

    v_journal_uid := btrim(p_episode_key) || '|' || btrim(p_source_ref);

    INSERT INTO world.taste_evidence (
        agent_id, taste_id, journal_uid, message_uids, observed_on, sign, note,
        is_legacy, episode_key, episode_kind, source_kind, source_ref, source_revision,
        message_id, goal_id, world_event_id, observation_id, origin_kind,
        person_asserted, root_source_keys, made_from_keys,
        statement_time, statement_days, eligible, created_at
    ) VALUES (
        v_agent, v_taste_id, v_journal_uid, '{}'::text[], p_observed_on, p_sign, p_note,
        false, btrim(p_episode_key), p_episode_kind, p_source_kind, btrim(p_source_ref), btrim(p_source_revision),
        p_message_id, p_goal_id, p_world_event_id, p_observation_id, v_origin,
        coalesce(p_person_asserted, false), v_roots, v_made_from,
        v_time, v_days, v_eligible, v_at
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
REVOKE ALL ON FUNCTION world.record_taste_evidence(text, text, text, text, smallint, text, text, date, text, text, text, bigint, uuid, uuid, uuid, text, boolean, text[], text, text[], text, timestamptz) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION world.record_taste_evidence(text, text, text, text, smallint, text, text, date, text, text, text, bigint, uuid, uuid, uuid, text, boolean, text[], text, text[], text, timestamptz) TO lina_app;

CREATE FUNCTION world.state_whereabouts(
    p_place text,
    p_time_of_day text,
    p_days text[],
    p_observed_on date,
    p_source_ref text,
    p_source_revision text,
    p_message_id bigint,
    p_note text,
    p_at timestamptz
) RETURNS bigint
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_agent text := public.lina_current_agent();
    v_at timestamptz := coalesce(p_at, now());
    v_place text := btrim(coalesce(p_place, ''));
    v_time text := nullif(btrim(coalesce(p_time_of_day, '')), '');
    v_days text[] := coalesce(p_days, '{}'::text[]);
    v_day text;
    v_label_hash bytea;
    v_taste_id bigint;
    v_journal_uid text;
BEGIN
    IF v_agent IS NULL THEN
        RAISE EXCEPTION 'agent context required to state whereabouts'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF p_message_id IS NULL THEN
        RAISE EXCEPTION 'owner-stated whereabouts requires source message_id'
            USING ERRCODE = 'check_violation';
    END IF;
    IF NOT world.valid_taste_label(v_place) OR world.is_protected_taste_ground(v_place) THEN
        RAISE EXCEPTION 'whereabouts place label is invalid or touches protected ground'
            USING ERRCODE = 'check_violation';
    END IF;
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
    IF p_source_ref IS NULL OR btrim(p_source_ref) = '' OR p_source_revision IS NULL OR btrim(p_source_revision) = '' THEN
        RAISE EXCEPTION 'source_ref and source_revision must not be blank'
            USING ERRCODE = 'check_violation';
    END IF;
    IF NOT talk.lock_taste_message_source(
        v_agent,
        p_message_id,
        p_source_revision,
        true
    ) THEN
        RAISE EXCEPTION 'owner whereabouts source message is missing, forgotten, stale, or not from the owner'
            USING ERRCODE = 'check_violation';
    END IF;

    v_label_hash := sha256(convert_to(v_place, 'UTF8'));
    SELECT t.id INTO v_taste_id
    FROM world.tastes AS t
    WHERE t.agent_id = v_agent
      AND t.target_kind = 'whereabouts'
      AND t.label_hash = v_label_hash
      AND t.entry_mode = 'episode'
      AND t.status <> 'forgotten'
    FOR UPDATE;

    IF NOT FOUND THEN
        INSERT INTO world.tastes (
            agent_id, target_kind, label, label_hash, valence, status,
            entry_mode, record_kind, origin_kind, whereabouts_time, whereabouts_days,
            is_person_entry, source_message_id, source_revision
        ) VALUES (
            v_agent, 'whereabouts', v_place, v_label_hash, 'like', 'candidate',
            'episode', 'whereabouts', 'real', v_time, v_days,
            true, p_message_id, btrim(p_source_revision)
        )
        RETURNING id INTO v_taste_id;
    ELSE
        UPDATE world.tastes
        SET is_person_entry = true
        WHERE agent_id = v_agent AND id = v_taste_id;
    END IF;

    v_journal_uid := 'person_entry|' || btrim(p_source_ref);
    INSERT INTO world.taste_evidence (
        agent_id, taste_id, journal_uid, message_uids, observed_on, sign, note,
        is_legacy, episode_key, episode_kind, source_kind, source_ref, source_revision,
        message_id, origin_kind, person_asserted, root_source_keys, made_from_keys,
        statement_time, statement_days, eligible, created_at
    ) VALUES (
        v_agent, v_taste_id, v_journal_uid, '{}'::text[], p_observed_on, 1, p_note,
        false, 'person_entry:' || p_message_id::text, 'conversation', 'person_entry',
        btrim(p_source_ref), btrim(p_source_revision), p_message_id, 'real', false,
        ARRAY['person_entry:' || p_message_id::text], '{}'::text[],
        v_time, v_days, false, v_at
    )
    ON CONFLICT (agent_id, taste_id, journal_uid) DO UPDATE SET
        observed_on = EXCLUDED.observed_on,
        source_revision = EXCLUDED.source_revision,
        message_id = EXCLUDED.message_id,
        statement_time = EXCLUDED.statement_time,
        statement_days = EXCLUDED.statement_days,
        note = EXCLUDED.note;

    INSERT INTO world.taste_events (
        agent_id, taste_id, reason, changed_by, source_ref, source_revision, note
    ) VALUES (
        v_agent, v_taste_id, 'whereabouts_stated', 'owner',
        btrim(p_source_ref), btrim(p_source_revision), p_note
    );

    PERFORM world.recompute_taste_state(v_agent, v_taste_id, v_at);
    RETURN v_taste_id;
END $$;
REVOKE ALL ON FUNCTION world.state_whereabouts(text, text, text[], date, text, text, bigint, text, timestamptz) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION world.state_whereabouts(text, text, text[], date, text, text, bigint, text, timestamptz) TO lina_app;

-- Disagreement neither removes nor permanently bars the taste.
CREATE FUNCTION world.record_taste_disagreement(
    p_taste_id bigint,
    p_source_ref text,
    p_source_revision text,
    p_note text,
    p_at timestamptz
) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_agent text := public.lina_current_agent();
BEGIN
    IF v_agent IS NULL THEN
        RAISE EXCEPTION 'agent context required' USING ERRCODE = 'insufficient_privilege';
    END IF;
    PERFORM 1 FROM world.tastes
    WHERE agent_id = v_agent AND id = p_taste_id AND entry_mode = 'episode' AND status <> 'forgotten'
    FOR UPDATE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'taste not found for calling agent' USING ERRCODE = 'check_violation';
    END IF;
    INSERT INTO world.taste_events (
        agent_id, taste_id, reason, changed_by, source_ref, source_revision, note, changed_at
    ) VALUES (
        v_agent, p_taste_id, 'disagreed', 'owner',
        btrim(p_source_ref), btrim(p_source_revision), p_note, coalesce(p_at, now())
    );
END $$;
REVOKE ALL ON FUNCTION world.record_taste_disagreement(bigint, text, text, text, timestamptz) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION world.record_taste_disagreement(bigint, text, text, text, timestamptz) TO lina_app;

-- Owner fact correction marks the taste contested without deleting it.
CREATE FUNCTION world.record_taste_fact_correction(
    p_taste_id bigint,
    p_source_ref text,
    p_source_revision text,
    p_note text,
    p_at timestamptz
) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_agent text := public.lina_current_agent();
BEGIN
    IF v_agent IS NULL THEN
        RAISE EXCEPTION 'agent context required' USING ERRCODE = 'insufficient_privilege';
    END IF;
    UPDATE world.tastes
    SET contested = true
    WHERE agent_id = v_agent AND id = p_taste_id AND entry_mode = 'episode' AND status <> 'forgotten';
    IF NOT FOUND THEN
        RAISE EXCEPTION 'taste not found for calling agent' USING ERRCODE = 'check_violation';
    END IF;
    INSERT INTO world.taste_events (
        agent_id, taste_id, reason, changed_by, source_ref, source_revision, note, changed_at
    ) VALUES (
        v_agent, p_taste_id, 'fact_correction', 'owner',
        btrim(p_source_ref), btrim(p_source_revision), p_note, coalesce(p_at, now())
    );
END $$;
REVOKE ALL ON FUNCTION world.record_taste_fact_correction(bigint, text, text, text, timestamptz) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION world.record_taste_fact_correction(bigint, text, text, text, timestamptz) TO lina_app;

-- "Stop talking about that" pauses rendering without adding contrary evidence or demoting.
CREATE FUNCTION world.set_taste_topic_stopped(
    p_taste_id bigint,
    p_stopped boolean,
    p_source_ref text,
    p_at timestamptz
) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_agent text := public.lina_current_agent();
    v_at timestamptz := coalesce(p_at, now());
BEGIN
    IF v_agent IS NULL THEN
        RAISE EXCEPTION 'agent context required' USING ERRCODE = 'insufficient_privilege';
    END IF;
    UPDATE world.tastes
    SET topic_stopped_at = CASE WHEN p_stopped THEN v_at ELSE NULL END
    WHERE agent_id = v_agent AND id = p_taste_id AND entry_mode = 'episode' AND status <> 'forgotten';
    IF NOT FOUND THEN
        RAISE EXCEPTION 'taste not found for calling agent' USING ERRCODE = 'check_violation';
    END IF;
    INSERT INTO world.taste_events (
        agent_id, taste_id, reason, changed_by, source_ref, changed_at
    ) VALUES (
        v_agent, p_taste_id,
        CASE WHEN p_stopped THEN 'topic_stopped' ELSE 'topic_resumed' END,
        'owner', nullif(btrim(coalesce(p_source_ref, '')), ''), v_at
    );
END $$;
REVOKE ALL ON FUNCTION world.set_taste_topic_stopped(bigint, boolean, text, timestamptz) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION world.set_taste_topic_stopped(bigint, boolean, text, timestamptz) TO lina_app;

-- 9. Source-withdrawal entry points invoked only by DB triggers (not directly by lina_app).
CREATE FUNCTION world.withdraw_taste_message_sources(
    p_message_ids bigint[],
    p_at timestamptz
) RETURNS integer
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_at timestamptz := coalesce(p_at, now());
    v_ids bigint[];
    v_rec record;
    v_pair record;
    v_count integer := 0;
BEGIN
    SELECT coalesce(array_agg(t.id ORDER BY t.agent_id, t.id), '{}'::bigint[])
      INTO v_ids
    FROM (
        SELECT t.agent_id, t.id
        FROM world.tastes AS t
        WHERE (t.agent_id, t.id) IN (
            SELECT e.agent_id, e.taste_id
            FROM world.taste_evidence AS e
            WHERE NOT e.is_legacy
              AND e.message_id = ANY (coalesce(p_message_ids, '{}'::bigint[]))
        )
        ORDER BY t.agent_id, t.id
        FOR UPDATE
    ) AS t;

    FOR v_rec IN
        DELETE FROM world.taste_evidence AS e
        WHERE NOT e.is_legacy
          AND e.message_id = ANY (coalesce(p_message_ids, '{}'::bigint[]))
        RETURNING e.agent_id, e.taste_id, e.source_ref, e.source_revision
    LOOP
        INSERT INTO world.taste_events (
            agent_id, taste_id, reason, changed_by, source_ref, source_revision, note, changed_at
        ) VALUES (
            v_rec.agent_id, v_rec.taste_id, 'source_withdrawn', 'world',
            v_rec.source_ref, v_rec.source_revision, 'source message forgotten', v_at
        );
        v_count := v_count + 1;
    END LOOP;

    FOR v_pair IN
        SELECT t.agent_id, t.id
        FROM world.tastes AS t
        WHERE t.id = ANY (v_ids)
          AND t.entry_mode = 'episode'
        ORDER BY t.agent_id, t.id
    LOOP
        PERFORM world.recompute_taste_state(v_pair.agent_id, v_pair.id, v_at);
    END LOOP;
    RETURN v_count;
END $$;
REVOKE ALL ON FUNCTION world.withdraw_taste_message_sources(bigint[], timestamptz) FROM PUBLIC, lina_app;

CREATE FUNCTION world.withdraw_stale_taste_message_revision(
    p_message_id bigint,
    p_current_revision text,
    p_at timestamptz
) RETURNS integer
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_at timestamptz := coalesce(p_at, now());
    v_ids bigint[];
    v_rec record;
    v_pair record;
    v_count integer := 0;
BEGIN
    SELECT coalesce(array_agg(t.id ORDER BY t.agent_id, t.id), '{}'::bigint[])
      INTO v_ids
    FROM (
        SELECT t.agent_id, t.id
        FROM world.tastes AS t
        WHERE (t.agent_id, t.id) IN (
            SELECT e.agent_id, e.taste_id
            FROM world.taste_evidence AS e
            WHERE NOT e.is_legacy
              AND e.message_id = p_message_id
              AND e.source_revision IS DISTINCT FROM p_current_revision
        )
        ORDER BY t.agent_id, t.id
        FOR UPDATE
    ) AS t;

    FOR v_rec IN
        DELETE FROM world.taste_evidence AS e
        WHERE NOT e.is_legacy
          AND e.message_id = p_message_id
          AND e.source_revision IS DISTINCT FROM p_current_revision
        RETURNING e.agent_id, e.taste_id, e.source_ref, e.source_revision
    LOOP
        INSERT INTO world.taste_events (
            agent_id, taste_id, reason, changed_by, source_ref, source_revision, note, changed_at
        ) VALUES (
            v_rec.agent_id, v_rec.taste_id, 'source_withdrawn', 'world',
            v_rec.source_ref, v_rec.source_revision, 'source message revised', v_at
        );
        v_count := v_count + 1;
    END LOOP;

    FOR v_pair IN
        SELECT t.agent_id, t.id
        FROM world.tastes AS t
        WHERE t.id = ANY (v_ids)
          AND t.entry_mode = 'episode'
        ORDER BY t.agent_id, t.id
    LOOP
        PERFORM world.recompute_taste_state(v_pair.agent_id, v_pair.id, v_at);
    END LOOP;
    RETURN v_count;
END $$;
REVOKE ALL ON FUNCTION world.withdraw_stale_taste_message_revision(bigint, text, timestamptz) FROM PUBLIC, lina_app;

CREATE FUNCTION world.withdraw_taste_observation_sources(
    p_observation_ids uuid[],
    p_at timestamptz
) RETURNS integer
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_at timestamptz := coalesce(p_at, now());
    v_ids bigint[];
    v_rec record;
    v_pair record;
    v_count integer := 0;
BEGIN
    SELECT coalesce(array_agg(t.id ORDER BY t.agent_id, t.id), '{}'::bigint[])
      INTO v_ids
    FROM (
        SELECT t.agent_id, t.id
        FROM world.tastes AS t
        WHERE (t.agent_id, t.id) IN (
            SELECT e.agent_id, e.taste_id
            FROM world.taste_evidence AS e
            WHERE NOT e.is_legacy
              AND e.observation_id = ANY (coalesce(p_observation_ids, '{}'::uuid[]))
        )
        ORDER BY t.agent_id, t.id
        FOR UPDATE
    ) AS t;

    FOR v_rec IN
        DELETE FROM world.taste_evidence AS e
        WHERE NOT e.is_legacy
          AND e.observation_id = ANY (coalesce(p_observation_ids, '{}'::uuid[]))
        RETURNING e.agent_id, e.taste_id, e.source_ref, e.source_revision
    LOOP
        INSERT INTO world.taste_events (
            agent_id, taste_id, reason, changed_by, source_ref, source_revision, note, changed_at
        ) VALUES (
            v_rec.agent_id, v_rec.taste_id, 'source_withdrawn', 'world',
            v_rec.source_ref, v_rec.source_revision, 'world observation superseded or withdrawn', v_at
        );
        v_count := v_count + 1;
    END LOOP;

    FOR v_pair IN
        SELECT t.agent_id, t.id
        FROM world.tastes AS t
        WHERE t.id = ANY (v_ids)
          AND t.entry_mode = 'episode'
        ORDER BY t.agent_id, t.id
    LOOP
        PERFORM world.recompute_taste_state(v_pair.agent_id, v_pair.id, v_at);
    END LOOP;
    RETURN v_count;
END $$;
REVOKE ALL ON FUNCTION world.withdraw_taste_observation_sources(uuid[], timestamptz) FROM PUBLIC, lina_app;

-- Distinct trigger name so #1635 (0345) and #2224 (0346) coexist cleanly on world.observations.
CREATE FUNCTION world.tastes_on_observation_change() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM world.withdraw_taste_observation_sources(
        ARRAY[NEW.observation_id],
        coalesce(NEW.withdrawn_at, now())
    );
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION world.tastes_on_observation_change() FROM PUBLIC, lina_app;
CREATE TRIGGER tastes_withdraw_on_observation_change
    AFTER UPDATE OF state ON world.observations
    FOR EACH ROW WHEN (OLD.state = 'active' AND NEW.state IN ('superseded', 'withdrawn'))
    EXECUTE FUNCTION world.tastes_on_observation_change();

-- Triggers in schema talk call world.* functions (allowed across domains with zero table crossings).
CREATE FUNCTION talk.tastes_on_message_forget() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM world.withdraw_taste_message_sources(ARRAY[NEW.message_id], NEW.forgotten_at);
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION talk.tastes_on_message_forget() FROM PUBLIC, lina_app;
CREATE TRIGGER tastes_withdraw_on_message_forget
    AFTER UPDATE OF forgotten_at ON talk.messages
    FOR EACH ROW WHEN (OLD.forgotten_at IS NULL AND NEW.forgotten_at IS NOT NULL)
    EXECUTE FUNCTION talk.tastes_on_message_forget();

CREATE FUNCTION talk.tastes_on_message_correction() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM world.withdraw_stale_taste_message_revision(
        NEW.message_id,
        NEW.message_id::text || ':' || NEW.xmin::text,
        now()
    );
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION talk.tastes_on_message_correction() FROM PUBLIC, lina_app;
CREATE TRIGGER tastes_withdraw_on_message_correction
    AFTER UPDATE OF content ON talk.messages
    FOR EACH ROW WHEN (OLD.content IS DISTINCT FROM NEW.content AND NEW.forgotten_at IS NULL)
    EXECUTE FUNCTION talk.tastes_on_message_correction();
