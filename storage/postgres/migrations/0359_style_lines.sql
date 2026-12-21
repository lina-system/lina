-- Learned per-agent talking style lines with #89 capture (`about = 'style'`), #96-equivalent
-- adoption gate (3+ independent conversations, 2+ distinct days, 0 contrary conversations),
-- permanent forget tombstones so forgotten style lines are never proposed again, and source
-- withdrawal triggers on talk.messages (lina#564, ARCHITECTURE.md principle 9).
-- PG 15 compatible; zero existing rows removed.
-- Rollback: restore the 0314/0321 CHECK constraints, drop the triggers/functions, and drop
-- memory.style_events, memory.style_evidence, memory.style_lines.

-- 1. Extend memory.corrections.about with 'style' and keep one style correction per owner message.
DO $$
DECLARE
    v_con text;
BEGIN
    FOR v_con IN
        SELECT conname
        FROM pg_constraint
        WHERE conrelid = 'memory.corrections'::regclass
          AND contype = 'c'
          AND pg_get_constraintdef(oid) LIKE '%about%'
          AND pg_get_constraintdef(oid) LIKE '%sorting%'
    LOOP
        EXECUTE format('ALTER TABLE memory.corrections DROP CONSTRAINT %I', v_con);
    END LOOP;
END $$;

ALTER TABLE memory.corrections
    ADD CONSTRAINT corrections_about_check
    CHECK (about IN ('sorting', 'work', 'card', 'style'));

CREATE UNIQUE INDEX corrections_style_message
    ON memory.corrections (agent_id, message_uid)
    WHERE about = 'style';

-- 2. Extend memory.forgotten.kind with 'style'.
DO $$
DECLARE
    v_con text;
BEGIN
    FOR v_con IN
        SELECT conname
        FROM pg_constraint
        WHERE conrelid = 'memory.forgotten'::regclass
          AND contype = 'c'
          AND pg_get_constraintdef(oid) LIKE '%kind%'
          AND pg_get_constraintdef(oid) LIKE '%rule%'
    LOOP
        EXECUTE format('ALTER TABLE memory.forgotten DROP CONSTRAINT %I', v_con);
    END LOOP;
END $$;

ALTER TABLE memory.forgotten
    ADD CONSTRAINT forgotten_kind_check
    CHECK (kind IN ('msg', 'line', 'source', 'span', 'page', 'page_history', 'refinement', 'rule', 'chan', 'style'));

-- 3. Episode-gated talking style tables (agent-scoped via 0014 event trigger; lina_app reads only).
CREATE TABLE memory.style_lines (
    style_id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    agent_id text NOT NULL,
    holder text NOT NULL DEFAULT public.lina_current_person() CHECK (holder = 'owner'),
    person_ref text NOT NULL DEFAULT 'owner' CHECK (btrim(person_ref) <> ''),
    page_slug text NOT NULL CHECK (btrim(page_slug) <> ''),
    kind text NOT NULL CHECK (kind IN ('said', 'behavior')),
    statement text,
    behavior_code text CHECK (
        behavior_code IS NULL
        OR behavior_code IN ('brief_replies', 'detailed_replies', 'follow_up_questions')
    ),
    statement_hash text NOT NULL CHECK (btrim(statement_hash) <> ''),
    context_goal text NOT NULL DEFAULT 'any' CHECK (context_goal IN ('any', 'goal_running', 'no_goal')),
    context_time text NOT NULL DEFAULT 'any' CHECK (context_time IN ('any', 'morning', 'afternoon', 'evening', 'night')),
    context_state text NOT NULL DEFAULT 'any' CHECK (context_state IN ('any', 'after_hard_day')),
    status text NOT NULL DEFAULT 'candidate' CHECK (status IN ('candidate', 'adopted', 'forgotten')),
    adopted_at timestamptz,
    adopted_on date,
    adopted_after_seq bigint,
    last_evidenced_at timestamptz,
    created_at timestamptz NOT NULL DEFAULT now(),
    forgotten_at timestamptz,
    forgotten_by text,
    order_message_id bigint,
    CONSTRAINT style_lines_unique_key UNIQUE (agent_id, person_ref, statement_hash),
    CONSTRAINT style_lines_shape_check CHECK (
        CASE WHEN status = 'forgotten' THEN
            forgotten_at IS NOT NULL
            AND forgotten_by IS NOT NULL
            AND statement IS NULL
            AND behavior_code IS NULL
            AND adopted_at IS NULL
            AND adopted_on IS NULL
            AND adopted_after_seq IS NULL
            AND last_evidenced_at IS NULL
        ELSE
            status IN ('candidate', 'adopted')
            AND forgotten_at IS NULL
            AND forgotten_by IS NULL
            AND (
                (kind = 'said' AND statement IS NOT NULL AND btrim(statement) <> '' AND behavior_code IS NULL)
                OR (kind = 'behavior' AND statement IS NULL AND behavior_code IS NOT NULL)
            )
            AND (
                (status = 'adopted' AND adopted_at IS NOT NULL AND adopted_on IS NOT NULL AND adopted_after_seq IS NOT NULL)
                OR (status = 'candidate' AND adopted_at IS NULL AND adopted_on IS NULL AND adopted_after_seq IS NULL)
            )
        END
    )
);

CREATE INDEX style_lines_agent_live
    ON memory.style_lines (agent_id, person_ref, status, created_at, style_id)
    WHERE status <> 'forgotten';

REVOKE ALL ON memory.style_lines FROM lina_app;
GRANT SELECT ON memory.style_lines TO lina_app;
SELECT public.lina_apply_holder_rls('memory.style_lines'::regclass);

CREATE TABLE memory.style_evidence (
    evidence_id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    evidence_seq bigint GENERATED ALWAYS AS IDENTITY,
    agent_id text NOT NULL,
    holder text NOT NULL DEFAULT public.lina_current_person() CHECK (holder = 'owner'),
    style_id uuid NOT NULL REFERENCES memory.style_lines (style_id),
    conversation_id uuid NOT NULL,
    episode_key text NOT NULL CHECK (btrim(episode_key) <> ''),
    observed_on date NOT NULL,
    source_kind text NOT NULL CHECK (source_kind IN ('correction', 'behavior')),
    message_id bigint NOT NULL,
    message_uid text NOT NULL CHECK (btrim(message_uid) <> ''),
    source_revision text NOT NULL CHECK (btrim(source_revision) <> ''),
    correction_id uuid REFERENCES memory.corrections (correction_id),
    sign smallint NOT NULL CHECK (sign IN (1, -1)),
    created_at timestamptz NOT NULL DEFAULT now(),
    CONSTRAINT style_evidence_unique_source UNIQUE (agent_id, style_id, conversation_id, source_kind, message_id)
);

CREATE INDEX style_evidence_message_id ON memory.style_evidence (message_id);
CREATE INDEX style_evidence_style_seq ON memory.style_evidence (agent_id, style_id, evidence_seq);

REVOKE ALL ON memory.style_evidence FROM lina_app;
GRANT SELECT ON memory.style_evidence TO lina_app;
SELECT public.lina_apply_holder_rls('memory.style_evidence'::regclass);

CREATE TABLE memory.style_events (
    event_id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    agent_id text NOT NULL,
    holder text NOT NULL DEFAULT public.lina_current_person() CHECK (holder = 'owner'),
    style_id uuid NOT NULL REFERENCES memory.style_lines (style_id),
    reason text NOT NULL CHECK (
        reason IN ('created', 'evidence_added', 'adopted', 'demoted', 'forgotten', 'source_withdrawn', 'refused_forgotten')
    ),
    from_status text,
    to_status text,
    note text,
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX style_events_style ON memory.style_events (agent_id, style_id, event_id);

REVOKE ALL ON memory.style_events FROM lina_app;
GRANT SELECT ON memory.style_events TO lina_app;
SELECT public.lina_apply_holder_rls('memory.style_events'::regclass);

-- 4. Hash helper for permanent forgotten-line suppression.
CREATE FUNCTION memory.style_statement_hash(
    p_kind text,
    p_goal text,
    p_time text,
    p_state text,
    p_key text
) RETURNS text
    LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT encode(
        sha256(
            convert_to(
                concat_ws(
                    '|',
                    p_kind,
                    p_goal,
                    p_time,
                    p_state,
                    memory.fold(regexp_replace(btrim(p_key), '\s+', ' ', 'g'))
                ),
                'UTF8'
            )
        ),
        'hex'
    );
$$;
REVOKE ALL ON FUNCTION memory.style_statement_hash(text, text, text, text, text) FROM PUBLIC, lina_app;

-- 5. Lock and validate a cited owner message inside schema talk (zero cross-domain table reads).
--    Computes episode_key from conversation_id plus the count of >= 1 hour idle gaps so the single
--    persistent app conversation still separates independent chat sessions cleanly.
CREATE FUNCTION talk.lock_style_message_source(
    p_agent_id text,
    p_message_uid text,
    p_conversation_id uuid
) RETURNS TABLE (
    message_id bigint,
    owner_text text,
    source_revision text,
    observed_on date,
    episode_key text
)
LANGUAGE plpgsql VOLATILE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
#variable_conflict use_column
DECLARE
    v_msg record;
    v_text text;
    v_episode_key text;
BEGIN
    SELECT m.message_id, m.native, m.ts, m.xmin
      INTO v_msg
    FROM talk.messages AS m
    WHERE m.uid = p_message_uid
      AND m.agent_id = p_agent_id
      AND m.holder = 'owner'
      AND m.conversation_id = p_conversation_id::text
      AND m.role = 'user'
      AND m.speaker = 'owner'
      AND m.grade = 'owner'
      AND m.forgotten_at IS NULL
      AND NOT (coalesce(m.native, '{}'::jsonb) ? 'answers')
    FOR SHARE;

    IF NOT FOUND THEN
        RETURN;
    END IF;

    SELECT string_agg(part->>'text', E'\n\n' ORDER BY n)
      INTO v_text
    FROM jsonb_array_elements(coalesce(v_msg.native #> '{input,parts}', '[]'::jsonb))
         WITH ORDINALITY AS p(part, n)
    WHERE part->>'type' = 'text';

    IF v_text IS NULL OR btrim(v_text) = '' THEN
        RETURN;
    END IF;

    WITH ordered AS (
        SELECT m.message_id,
               m.ts,
               lag(m.ts) OVER (ORDER BY m.message_id) AS prev_ts
        FROM talk.messages AS m
        WHERE m.agent_id = p_agent_id
          AND m.holder = 'owner'
          AND m.conversation_id = p_conversation_id::text
          AND m.role IN ('user', 'assistant')
          AND m.forgotten_at IS NULL
          AND m.message_id <= v_msg.message_id
    )
    -- Anchor each episode on its first message_id rather than a cumulative gap count so
    -- forgetting an earlier session never shifts later sessions onto an existing episode_key.
    SELECT p_conversation_id::text || ':' || coalesce(
               max(CASE WHEN prev_ts IS NULL OR ts - prev_ts >= interval '1 hour' THEN message_id END),
               v_msg.message_id
           )::text
      INTO v_episode_key
    FROM ordered;

    RETURN QUERY SELECT
        v_msg.message_id,
        v_text,
        v_msg.message_id::text || ':' || v_msg.xmin::text,
        coalesce((v_msg.ts AT TIME ZONE 'UTC')::date, current_date),
        v_episode_key;
END $$;
REVOKE ALL ON FUNCTION talk.lock_style_message_source(text, text, uuid) FROM PUBLIC, lina_app;

-- 6. Gate recomputation: 3+ independent episodes, 2+ distinct days, 0 contrary episodes.
--    Demotes adopted -> candidate if surviving evidence drops below gate or 2+ later contrary
--    episodes arrive. Forgotten is terminal.
CREATE FUNCTION memory.recompute_style_state(
    p_agent_id text,
    p_style_id uuid,
    p_at timestamptz
) RETURNS TABLE (
    status text,
    support_episodes integer,
    support_days integer,
    contrary_episodes integer
)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
#variable_conflict use_column
DECLARE
    v_at timestamptz := coalesce(p_at, now());
    v_row memory.style_lines%ROWTYPE;
    v_support_ep integer := 0;
    v_support_days integer := 0;
    v_contrary_ep integer := 0;
    v_later_contrary_ep integer := 0;
    v_last_ev timestamptz;
    v_max_seq bigint := 0;
    v_new_status text;
    v_new_adopted_at timestamptz;
    v_new_adopted_on date;
    v_new_adopted_seq bigint;
BEGIN
    SELECT * INTO v_row
    FROM memory.style_lines AS s
    WHERE s.agent_id = p_agent_id
      AND s.style_id = p_style_id
    FOR UPDATE;

    IF NOT FOUND OR v_row.status = 'forgotten' THEN
        RETURN;
    END IF;

    SELECT coalesce(max(e.evidence_seq), 0),
           max(e.observed_on::timestamptz)
      INTO v_max_seq, v_last_ev
    FROM memory.style_evidence AS e
    WHERE e.agent_id = p_agent_id
      AND e.style_id = p_style_id;

    SELECT coalesce(count(DISTINCT e.episode_key), 0)::integer,
           coalesce(count(DISTINCT e.observed_on), 0)::integer
      INTO v_support_ep, v_support_days
    FROM memory.style_evidence AS e
    WHERE e.agent_id = p_agent_id
      AND e.style_id = p_style_id
      AND e.sign = 1;

    SELECT coalesce(count(DISTINCT e.episode_key), 0)::integer
      INTO v_contrary_ep
    FROM memory.style_evidence AS e
    WHERE e.agent_id = p_agent_id
      AND e.style_id = p_style_id
      AND e.sign = -1;

    v_new_status := v_row.status;
    v_new_adopted_at := v_row.adopted_at;
    v_new_adopted_on := v_row.adopted_on;
    v_new_adopted_seq := v_row.adopted_after_seq;

    IF v_row.status = 'candidate' THEN
        IF v_support_ep >= 3 AND v_support_days >= 2 AND v_contrary_ep = 0 THEN
            v_new_status := 'adopted';
            v_new_adopted_at := v_at;
            v_new_adopted_on := v_at::date;
            v_new_adopted_seq := v_max_seq;
        END IF;
    ELSIF v_row.status = 'adopted' THEN
        SELECT coalesce(count(DISTINCT e.episode_key), 0)::integer
          INTO v_later_contrary_ep
        FROM memory.style_evidence AS e
        WHERE e.agent_id = p_agent_id
          AND e.style_id = p_style_id
          AND e.sign = -1
          AND e.evidence_seq > coalesce(v_row.adopted_after_seq, 0);

        IF v_support_ep < 3 OR v_support_days < 2 OR v_later_contrary_ep >= 2 THEN
            v_new_status := 'candidate';
            v_new_adopted_at := NULL;
            v_new_adopted_on := NULL;
            v_new_adopted_seq := NULL;
        END IF;
    END IF;

    UPDATE memory.style_lines
    SET status = v_new_status,
        adopted_at = v_new_adopted_at,
        adopted_on = v_new_adopted_on,
        adopted_after_seq = v_new_adopted_seq,
        last_evidenced_at = v_last_ev
    WHERE agent_id = p_agent_id AND style_id = p_style_id;

    IF v_new_status IS DISTINCT FROM v_row.status THEN
        INSERT INTO memory.style_events (
            agent_id, holder, style_id, reason, from_status, to_status, note
        ) VALUES (
            p_agent_id,
            'owner',
            p_style_id,
            CASE WHEN v_new_status = 'adopted' THEN 'adopted' ELSE 'demoted' END,
            v_row.status,
            v_new_status,
            CASE
                WHEN v_new_status = 'adopted' THEN 'adoption gate satisfied'
                WHEN v_later_contrary_ep >= 2 THEN 'two later contrary episodes'
                ELSE 'surviving evidence below gate'
            END
        );
    END IF;

    RETURN QUERY SELECT v_new_status, v_support_ep, v_support_days, v_contrary_ep;
END $$;
REVOKE ALL ON FUNCTION memory.recompute_style_state(text, uuid, timestamptz) FROM PUBLIC, lina_app;

-- 7. Style evidence writer (callable by lina_app strictly in the calling agent's scope).
CREATE FUNCTION memory.record_style_evidence(
    p_person_ref text,
    p_kind text,
    p_statement text,
    p_behavior_code text,
    p_context_goal text,
    p_context_time text,
    p_context_state text,
    p_conversation_id uuid,
    p_message_uid text,
    p_correction_id uuid,
    p_sign smallint,
    p_observed_on date,
    p_at timestamptz
) RETURNS TABLE (
    style_id uuid,
    status text,
    support_episodes integer,
    support_days integer,
    contrary_episodes integer
)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
#variable_conflict use_column
DECLARE
    v_agent text := public.lina_current_agent();
    v_person text := btrim(coalesce(p_person_ref, ''));
    v_at timestamptz := coalesce(p_at, now());
    v_statement text;
    v_key text;
    v_hash text;
    v_src record;
    v_row memory.style_lines%ROWTYPE;
    v_page text;
    v_style_id uuid;
    v_source_kind text;
    v_inserted integer;
BEGIN
    IF v_agent IS NULL OR btrim(v_agent) = '' OR v_person = '' THEN
        RAISE EXCEPTION 'agent and person_ref are required' USING ERRCODE = 'check_violation';
    END IF;
    IF public.lina_current_person() IS DISTINCT FROM 'owner' THEN
        RAISE EXCEPTION 'talking style lines belong to the owner' USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF p_kind NOT IN ('said', 'behavior') THEN
        RAISE EXCEPTION 'invalid style kind' USING ERRCODE = 'check_violation';
    END IF;
    IF p_sign NOT IN (1, -1) THEN
        RAISE EXCEPTION 'invalid style sign' USING ERRCODE = 'check_violation';
    END IF;

    SELECT * INTO v_src
    FROM talk.lock_style_message_source(v_agent, p_message_uid, p_conversation_id);
    IF NOT FOUND THEN
        RAISE EXCEPTION 'style evidence requires a live owner text message in this conversation'
            USING ERRCODE = 'check_violation';
    END IF;

    IF p_kind = 'said' THEN
        v_statement := btrim(coalesce(p_statement, ''));
        IF v_statement = '' OR strpos(v_src.owner_text, v_statement) = 0 THEN
            RAISE EXCEPTION 'style statement must appear verbatim in the owner text part'
                USING ERRCODE = 'check_violation';
        END IF;
        v_key := v_statement;
        v_source_kind := 'correction';
    ELSE
        IF p_behavior_code IS NULL OR p_statement IS NOT NULL THEN
            RAISE EXCEPTION 'behavior style lines accept only a fixed behavior_code'
                USING ERRCODE = 'check_violation';
        END IF;
        v_statement := NULL;
        v_key := p_behavior_code;
        v_source_kind := 'behavior';
    END IF;

    v_hash := memory.style_statement_hash(
        p_kind,
        p_context_goal,
        p_context_time,
        p_context_state,
        v_key
    );

    SELECT * INTO v_row
    FROM memory.style_lines AS s
    WHERE s.agent_id = v_agent
      AND s.person_ref = v_person
      AND s.statement_hash = v_hash
    FOR UPDATE;

    IF FOUND AND v_row.status = 'forgotten' THEN
        INSERT INTO memory.style_events (agent_id, holder, style_id, reason, from_status, to_status, note)
        VALUES (v_agent, 'owner', v_row.style_id, 'refused_forgotten', 'forgotten', 'forgotten', 'style line was forgotten');
        RETURN QUERY SELECT v_row.style_id, 'forgotten'::text, 0, 0, 0;
        RETURN;
    END IF;

    IF NOT FOUND THEN
        v_page := memory.page_of('person:' || v_person, true);
        v_style_id := gen_random_uuid();
        INSERT INTO memory.style_lines (
            style_id, agent_id, holder, person_ref, page_slug, kind, statement, behavior_code,
            statement_hash, context_goal, context_time, context_state, status, created_at
        ) VALUES (
            v_style_id, v_agent, 'owner', v_person, v_page, p_kind, v_statement, p_behavior_code,
            v_hash, p_context_goal, p_context_time, p_context_state, 'candidate', v_at
        );
        INSERT INTO memory.style_events (agent_id, holder, style_id, reason, from_status, to_status, note)
        VALUES (v_agent, 'owner', v_style_id, 'created', NULL, 'candidate', 'candidate style line recorded');
    ELSE
        v_style_id := v_row.style_id;
    END IF;

    INSERT INTO memory.style_evidence (
        agent_id, holder, style_id, conversation_id, episode_key, observed_on, source_kind,
        message_id, message_uid, source_revision, correction_id, sign, created_at
    ) VALUES (
        v_agent, 'owner', v_style_id, p_conversation_id, v_src.episode_key, coalesce(p_observed_on, v_src.observed_on), v_source_kind,
        v_src.message_id, p_message_uid, v_src.source_revision, p_correction_id, p_sign, v_at
    )
    ON CONFLICT (agent_id, style_id, conversation_id, source_kind, message_id) DO NOTHING;

    GET DIAGNOSTICS v_inserted = ROW_COUNT;
    IF v_inserted > 0 THEN
        INSERT INTO memory.style_events (agent_id, holder, style_id, reason, from_status, to_status, note)
        VALUES (v_agent, 'owner', v_style_id, 'evidence_added', NULL, NULL, v_source_kind);
    END IF;

    RETURN QUERY
    SELECT v_style_id, r.status, r.support_episodes, r.support_days, r.contrary_episodes
    FROM memory.recompute_style_state(v_agent, v_style_id, v_at) AS r;
END $$;
REVOKE ALL ON FUNCTION memory.record_style_evidence(
    text, text, text, text, text, text, text, uuid, text, uuid, smallint, date, timestamptz
) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.record_style_evidence(
    text, text, text, text, text, text, text, uuid, text, uuid, smallint, date, timestamptz
) TO lina_app;

-- 8. Forget a style line permanently (mirrors memory.forget_rule; never touches world.tastes).
CREATE FUNCTION memory.forget_style(
    target_style uuid,
    order_message bigint,
    actor_person text
) RETURNS text
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_row memory.style_lines%ROWTYPE;
BEGIN
    IF NOT memory.forget_check_order(order_message, actor_person) THEN
        RETURN 'unauthorized';
    END IF;
    IF actor_person NOT IN ('owner', 'person:owner')
       OR public.lina_current_person() IS DISTINCT FROM 'owner' THEN
        RETURN 'unauthorized';
    END IF;

    SELECT * INTO v_row
    FROM memory.style_lines AS s
    WHERE s.style_id = target_style
      AND s.agent_id = public.lina_current_agent()
    FOR UPDATE;

    IF NOT FOUND THEN
        RETURN 'missing';
    END IF;
    IF v_row.status = 'forgotten' THEN
        RETURN 'already_forgotten';
    END IF;

    INSERT INTO memory.forgotten (
        kind, target_key, source_message_id, content_sha256, agent_id, person_ref, order_message_id, holder
    ) VALUES (
        'style', 'style:' || target_style::text, NULL, v_row.statement_hash,
        'agent:' || v_row.agent_id, actor_person, order_message, 'owner'
    )
    ON CONFLICT DO NOTHING;

    UPDATE memory.style_lines
    SET status = 'forgotten',
        statement = NULL,
        behavior_code = NULL,
        adopted_at = NULL,
        adopted_on = NULL,
        adopted_after_seq = NULL,
        last_evidenced_at = NULL,
        forgotten_at = now(),
        forgotten_by = actor_person,
        order_message_id = order_message
    WHERE style_id = target_style AND agent_id = v_row.agent_id;

    INSERT INTO memory.style_events (agent_id, holder, style_id, reason, from_status, to_status, note)
    VALUES (v_row.agent_id, 'owner', target_style, 'forgotten', v_row.status, 'forgotten', 'removed by owner');

    RETURN 'forgotten';
END $$;
REVOKE ALL ON FUNCTION memory.forget_style(uuid, bigint, text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.forget_style(uuid, bigint, text) TO lina_app;

-- 9. Source-withdrawal entry points called only by talk.messages triggers.
CREATE FUNCTION memory.withdraw_style_message_sources(
    p_message_ids bigint[],
    p_at timestamptz
) RETURNS integer
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_at timestamptz := coalesce(p_at, now());
    v_ids uuid[];
    v_rec record;
    v_pair record;
    v_count integer := 0;
BEGIN
    SELECT coalesce(array_agg(s.style_id ORDER BY s.agent_id, s.style_id), '{}'::uuid[])
      INTO v_ids
    FROM (
        SELECT s.agent_id, s.style_id
        FROM memory.style_lines AS s
        WHERE (s.agent_id, s.style_id) IN (
            SELECT e.agent_id, e.style_id
            FROM memory.style_evidence AS e
            WHERE e.message_id = ANY (coalesce(p_message_ids, '{}'::bigint[]))
        )
        ORDER BY s.agent_id, s.style_id
        FOR UPDATE
    ) AS s;

    FOR v_rec IN
        DELETE FROM memory.style_evidence AS e
        WHERE e.message_id = ANY (coalesce(p_message_ids, '{}'::bigint[]))
        RETURNING e.agent_id, e.style_id
    LOOP
        INSERT INTO memory.style_events (agent_id, holder, style_id, reason, note, created_at)
        VALUES (v_rec.agent_id, 'owner', v_rec.style_id, 'source_withdrawn', 'source message forgotten', v_at);
        v_count := v_count + 1;
    END LOOP;

    FOR v_pair IN
        SELECT s.agent_id, s.style_id
        FROM memory.style_lines AS s
        WHERE s.style_id = ANY (v_ids)
          AND s.status <> 'forgotten'
        ORDER BY s.agent_id, s.style_id
    LOOP
        PERFORM memory.recompute_style_state(v_pair.agent_id, v_pair.style_id, v_at);
    END LOOP;
    RETURN v_count;
END $$;
REVOKE ALL ON FUNCTION memory.withdraw_style_message_sources(bigint[], timestamptz) FROM PUBLIC, lina_app;

CREATE FUNCTION memory.withdraw_stale_style_message_revision(
    p_message_id bigint,
    p_current_revision text,
    p_at timestamptz
) RETURNS integer
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_at timestamptz := coalesce(p_at, now());
    v_ids uuid[];
    v_rec record;
    v_pair record;
    v_count integer := 0;
BEGIN
    SELECT coalesce(array_agg(s.style_id ORDER BY s.agent_id, s.style_id), '{}'::uuid[])
      INTO v_ids
    FROM (
        SELECT s.agent_id, s.style_id
        FROM memory.style_lines AS s
        WHERE (s.agent_id, s.style_id) IN (
            SELECT e.agent_id, e.style_id
            FROM memory.style_evidence AS e
            WHERE e.message_id = p_message_id
              AND e.source_revision IS DISTINCT FROM p_current_revision
        )
        ORDER BY s.agent_id, s.style_id
        FOR UPDATE
    ) AS s;

    FOR v_rec IN
        DELETE FROM memory.style_evidence AS e
        WHERE e.message_id = p_message_id
          AND e.source_revision IS DISTINCT FROM p_current_revision
        RETURNING e.agent_id, e.style_id
    LOOP
        INSERT INTO memory.style_events (agent_id, holder, style_id, reason, note, created_at)
        VALUES (v_rec.agent_id, 'owner', v_rec.style_id, 'source_withdrawn', 'source message revised', v_at);
        v_count := v_count + 1;
    END LOOP;

    FOR v_pair IN
        SELECT s.agent_id, s.style_id
        FROM memory.style_lines AS s
        WHERE s.style_id = ANY (v_ids)
          AND s.status <> 'forgotten'
        ORDER BY s.agent_id, s.style_id
    LOOP
        PERFORM memory.recompute_style_state(v_pair.agent_id, v_pair.style_id, v_at);
    END LOOP;
    RETURN v_count;
END $$;
REVOKE ALL ON FUNCTION memory.withdraw_stale_style_message_revision(bigint, text, timestamptz) FROM PUBLIC, lina_app;

-- Triggers in schema talk call memory.* functions (zero cross-domain table reads).
CREATE FUNCTION talk.style_on_message_forget() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM memory.withdraw_style_message_sources(ARRAY[NEW.message_id], NEW.forgotten_at);
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION talk.style_on_message_forget() FROM PUBLIC, lina_app;
CREATE TRIGGER style_withdraw_on_message_forget
    AFTER UPDATE OF forgotten_at ON talk.messages
    FOR EACH ROW WHEN (OLD.forgotten_at IS NULL AND NEW.forgotten_at IS NOT NULL)
    EXECUTE FUNCTION talk.style_on_message_forget();

CREATE FUNCTION talk.style_on_message_correction() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM memory.withdraw_stale_style_message_revision(
        NEW.message_id,
        NEW.message_id::text || ':' || NEW.xmin::text,
        now()
    );
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION talk.style_on_message_correction() FROM PUBLIC, lina_app;
CREATE TRIGGER style_withdraw_on_message_correction
    AFTER UPDATE OF content ON talk.messages
    FOR EACH ROW WHEN (OLD.content IS DISTINCT FROM NEW.content AND NEW.forgotten_at IS NULL)
    EXECUTE FUNCTION talk.style_on_message_correction();
