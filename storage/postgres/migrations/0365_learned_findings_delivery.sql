-- Deliver learned findings as marked data with memory.reads receipts, and retire findings
-- on the owner's word so they are neither listed nor proposed again (lina#156).
-- Rollback: remove finding_id/finding_version/finding_spans and updated checks/unique key on
-- memory.reads; drop functions/triggers added here; restore save_finding, edit_finding_passage,
-- revert_finding_passage, restore_finding_version, upsert_proposal, and offer_custom_skill
-- from 0348_learning_findings.sql; restore check_read_sources, forget_message_reads, and
-- received_spans from 0276_memory_reads.sql; drop retired_at, retired_by_uid, and
-- retired_key_sha256 on memory.findings and restore its status CHECK to ('active', 'withdrawn').

-- Track owner-retired findings separately from source-withdrawn ones so retirement cannot be
-- cleared by a later refinement, edit, revert, restore, or proposal.
ALTER TABLE memory.findings
    ADD COLUMN retired_at timestamptz,
    ADD COLUMN retired_by_uid text,
    ADD COLUMN retired_key_sha256 text;

CREATE INDEX findings_retired_key
    ON memory.findings (agent_id, holder, retired_key_sha256)
    WHERE retired_key_sha256 IS NOT NULL;

DO $$
DECLARE
    v_con text;
BEGIN
    FOR v_con IN
        SELECT conname
        FROM pg_constraint
        WHERE conrelid = 'memory.findings'::regclass
          AND contype = 'c'
          AND pg_get_constraintdef(oid) LIKE '%status%'
          AND pg_get_constraintdef(oid) LIKE '%withdrawn%'
    LOOP
        EXECUTE format('ALTER TABLE memory.findings DROP CONSTRAINT %I', v_con);
    END LOOP;
END $$;

ALTER TABLE memory.findings
    ADD CONSTRAINT findings_status_check
    CHECK (status IN ('active', 'withdrawn', 'retired'));

-- Talk-owned message guards so memory functions never query talk.messages directly.
CREATE FUNCTION talk.live_owner_message(p_uid text, p_agent text, p_holder text) RETURNS boolean
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT EXISTS (
        SELECT 1
        FROM talk.messages AS m
        WHERE m.uid = btrim(coalesce(p_uid, ''))
          AND m.agent_id = p_agent
          AND m.holder = p_holder
          AND m.speaker = 'owner'
          AND m.forgotten_at IS NULL
    );
$$;
REVOKE ALL ON FUNCTION talk.live_owner_message(text, text, text) FROM PUBLIC;

CREATE FUNCTION talk.lock_readable_messages(p_ids bigint[], p_uid text) RETURNS boolean
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    source record;
BEGIN
    FOR source IN
        SELECT m.forgotten_at
        FROM talk.messages AS m
        WHERE m.message_id = ANY (coalesce(p_ids, '{}'))
           OR (p_uid IS NOT NULL AND m.uid = p_uid)
        FOR SHARE
    LOOP
        IF source.forgotten_at IS NOT NULL THEN
            RETURN false;
        END IF;
    END LOOP;
    RETURN true;
END $$;
REVOKE ALL ON FUNCTION talk.lock_readable_messages(bigint[], text) FROM PUBLIC;

-- Check whether a specific finding version is active, unretired, readable under the caller's
-- agent and holder scope, backed by >= 2 live spans from >= 2 distinct sources, and free of
-- forgotten source messages.
CREATE FUNCTION memory.finding_readable(p_finding_id uuid, p_version integer) RETURNS boolean
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT EXISTS (
        SELECT 1
        FROM memory.findings AS f
        JOIN memory.finding_versions AS fv
          ON fv.finding_id = f.finding_id AND fv.version = p_version AND fv.agent_id = f.agent_id
        CROSS JOIN LATERAL (
            SELECT memory.finding_live_passages(fv.passages) AS passages
        ) AS live
        CROSS JOIN LATERAL memory.rebuild_finding_fields(live.passages) AS rf
        WHERE f.finding_id = p_finding_id
          AND f.agent_id = public.lina_current_agent()
          AND f.holder = ANY (public.lina_current_holders())
          AND f.status = 'active'
          AND f.retired_at IS NULL
          AND fv.withdrawn_at IS NULL
          AND memory.finding_version_status(f.agent_id, live.passages, fv.title, rf.summary, false) = 'active'
          AND NOT EXISTS (
              SELECT 1
              FROM memory.finding_version_spans AS fvs
              WHERE fvs.finding_id = f.finding_id
                AND fvs.version = p_version
                AND NOT memory.span_readable(fvs.span_id)
          )
    );
$$;
REVOKE ALL ON FUNCTION memory.finding_readable(uuid, integer) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.finding_readable(uuid, integer) TO lina_app;

-- Retire an active finding on the strength of a live owner message in the caller's agent and
-- holder scope, withdrawing any linked proposals (and their approval cards) and skill offers.
CREATE FUNCTION memory.retire_finding(p_finding_id uuid, p_source_uid text) RETURNS boolean
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_agent text := public.lina_current_agent();
    v_holder text := public.lina_current_person();
    v_uid text := btrim(coalesce(p_source_uid, ''));
    v_retracted_todos uuid[];
BEGIN
    IF v_uid = '' THEN
        RETURN false;
    END IF;
    IF NOT talk.live_owner_message(v_uid, v_agent, v_holder) THEN
        RETURN false;
    END IF;

    UPDATE memory.findings AS f
    SET status = 'retired',
        retired_at = now(),
        retired_by_uid = v_uid,
        retired_key_sha256 = CASE
            WHEN f.finding_key <> ('withdrawn:' || f.finding_id::text)
                THEN encode(sha256(convert_to(f.finding_key, 'UTF8')), 'hex')
            ELSE NULL
        END,
        updated_at = now()
    WHERE f.finding_id = p_finding_id
      AND f.agent_id = v_agent
      AND f.holder = v_holder
      AND f.status = 'active'
      AND f.retired_at IS NULL;
    IF NOT FOUND THEN
        RETURN false;
    END IF;

    WITH retracted AS (
        UPDATE learning.proposals AS lp
        SET state = 'withdrawn',
            title = '',
            body = '',
            evidence_span_ids = '{}',
            updated_at = now()
        WHERE lp.finding_id = p_finding_id
          AND lp.agent_id = v_agent
        RETURNING lp.approval_todo_id
    )
    SELECT coalesce(array_agg(approval_todo_id) FILTER (WHERE approval_todo_id IS NOT NULL), '{}')
    INTO v_retracted_todos
    FROM retracted;

    PERFORM learning.retract_proposal_cards(v_retracted_todos);

    UPDATE learning.custom_skill_offers AS o
    SET state = 'withdrawn',
        name = '',
        summary = '',
        evidence_span_ids = '{}'
    WHERE o.finding_id = p_finding_id
      AND o.agent_id = v_agent;

    RETURN true;
END $$;
REVOKE ALL ON FUNCTION memory.retire_finding(uuid, text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.retire_finding(uuid, text) TO lina_app;

-- Refuse saving or refining a retired finding so it is neither reactivated nor proposed again.
CREATE OR REPLACE FUNCTION memory.save_finding(
    p_finding_key text,
    p_review_id uuid,
    p_title text,
    p_passages jsonb,
    p_base_version integer DEFAULT NULL
) RETURNS TABLE (outcome text, finding_id uuid, version integer)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_agent text := public.lina_current_agent();
    v_key text := btrim(p_finding_key);
    v_title text := btrim(p_title);
    v_existing memory.findings%ROWTYPE;
    v_old_ver memory.finding_versions%ROWTYPE;
    v_span_ids bigint[];
    v_bad_span bigint;
    v_live_spans integer;
    v_live_sources integer;
    v_fields record;
    v_changed text[];
    v_new_id uuid;
    v_new_ver integer;
BEGIN
    IF v_key = '' OR v_title = '' THEN
        RETURN QUERY SELECT 'invalid'::text, NULL::uuid, NULL::integer;
        RETURN;
    END IF;
    IF jsonb_typeof(coalesce(p_passages, '[]'::jsonb)) <> 'array' THEN
        RETURN QUERY SELECT 'invalid'::text, NULL::uuid, NULL::integer;
        RETURN;
    END IF;

    SELECT * INTO v_existing
    FROM memory.findings AS f
    WHERE f.agent_id = v_agent
      AND f.holder = public.lina_current_person()
      AND (
          f.finding_key = v_key
          OR (
              f.retired_at IS NOT NULL
              AND f.retired_key_sha256 = encode(sha256(convert_to(v_key, 'UTF8')), 'hex')
          )
      )
    ORDER BY (f.finding_key = v_key) DESC, f.retired_at DESC NULLS LAST
    LIMIT 1
    FOR UPDATE;
    IF FOUND AND (v_existing.status = 'retired' OR v_existing.retired_at IS NOT NULL) THEN
        RETURN QUERY SELECT 'retired'::text, v_existing.finding_id, v_existing.current_version;
        RETURN;
    END IF;

    SELECT coalesce(array_agg(DISTINCT sid.raw::bigint), '{}')
    INTO v_span_ids
    FROM jsonb_array_elements(p_passages) AS item
    CROSS JOIN LATERAL jsonb_array_elements_text(coalesce(item->'span_ids', '[]'::jsonb)) AS sid(raw)
    WHERE jsonb_typeof(item) = 'object'
      AND jsonb_typeof(item->'span_ids') = 'array';

    SELECT sid INTO v_bad_span
    FROM unnest(v_span_ids) AS sid
    LEFT JOIN memory.spans AS sp ON sp.span_id = sid AND sp.agent_id = v_agent
    LEFT JOIN LATERAL memory.read_span(sp.span_id) AS chk ON true
    WHERE sp.span_id IS NULL OR chk.state IS DISTINCT FROM 'ok'
    LIMIT 1;
    IF v_bad_span IS NOT NULL THEN
        RETURN QUERY SELECT 'missing_span'::text, NULL::uuid, NULL::integer;
        RETURN;
    END IF;

    SELECT count(DISTINCT sp.span_id)::integer,
           count(DISTINCT ('source:' || s.kind || ':' || s.sha256))::integer
    INTO v_live_spans, v_live_sources
    FROM unnest(v_span_ids) AS sid
    JOIN memory.spans AS sp ON sp.span_id = sid AND sp.agent_id = v_agent
    JOIN memory.sources AS s ON s.source_id = sp.source_id AND s.agent_id = v_agent;

    IF p_base_version IS NULL THEN
        IF v_existing.finding_id IS NOT NULL THEN
            RETURN QUERY SELECT 'stale_version'::text, v_existing.finding_id, v_existing.current_version;
            RETURN;
        END IF;
        IF v_live_spans < 2 OR v_live_sources < 2 THEN
            RETURN QUERY SELECT 'insufficient_spans'::text, NULL::uuid, NULL::integer;
            RETURN;
        END IF;
        SELECT * INTO v_fields FROM memory.rebuild_finding_fields(p_passages);
        IF btrim(v_fields.summary) = '' THEN
            RETURN QUERY SELECT 'invalid'::text, NULL::uuid, NULL::integer;
            RETURN;
        END IF;
        v_changed := memory.changed_passage_ids('[]'::jsonb, p_passages);
        INSERT INTO memory.findings (agent_id, finding_key, current_version, status)
        VALUES (v_agent, v_key, 1, 'active')
        RETURNING memory.findings.finding_id INTO v_new_id;
        INSERT INTO memory.finding_versions (
            finding_id, version, agent_id, base_version, title_origin_version, rationale_origin_version,
            review_id, author, title, summary, previous_summary, when_applies, steps, checks,
            limits, rationale, passages, changed_passages
        ) VALUES (
            v_new_id, 1, v_agent, NULL, 1, 1, p_review_id, 'review', v_title,
            v_fields.summary, NULL, v_fields.when_applies, v_fields.steps, v_fields.checks,
            v_fields.limits, v_fields.rationale, p_passages, v_changed
        );
        PERFORM memory.link_finding_version_spans(v_new_id, 1, v_agent, p_passages);
        RETURN QUERY SELECT 'saved'::text, v_new_id, 1;
        RETURN;
    END IF;

    IF v_existing.finding_id IS NULL THEN
        RETURN QUERY SELECT 'missing_finding'::text, NULL::uuid, NULL::integer;
        RETURN;
    END IF;
    IF v_existing.current_version <> p_base_version THEN
        RETURN QUERY SELECT 'stale_version'::text, v_existing.finding_id, v_existing.current_version;
        RETURN;
    END IF;
    IF v_live_spans < 2 OR v_live_sources < 2 THEN
        RETURN QUERY SELECT 'insufficient_spans'::text, v_existing.finding_id, v_existing.current_version;
        RETURN;
    END IF;

    SELECT * INTO v_old_ver
    FROM memory.finding_versions AS fv
    WHERE fv.finding_id = v_existing.finding_id AND fv.version = v_existing.current_version;

    SELECT * INTO v_fields FROM memory.rebuild_finding_fields(p_passages);
    IF btrim(v_fields.summary) = '' THEN
        RETURN QUERY SELECT 'invalid'::text, v_existing.finding_id, v_existing.current_version;
        RETURN;
    END IF;
    v_new_ver := v_existing.current_version + 1;
    v_changed := memory.changed_passage_ids(v_old_ver.passages, p_passages);

    INSERT INTO memory.finding_versions (
        finding_id, version, agent_id, base_version, title_origin_version, rationale_origin_version,
        review_id, author, title, summary, previous_summary, when_applies, steps, checks,
        limits, rationale, passages, changed_passages
    ) VALUES (
        v_existing.finding_id, v_new_ver, v_agent, v_existing.current_version, v_new_ver, v_new_ver,
        p_review_id, 'review', v_title, v_fields.summary, v_old_ver.summary, v_fields.when_applies,
        v_fields.steps, v_fields.checks, v_fields.limits, v_fields.rationale, p_passages, v_changed
    );
    PERFORM memory.link_finding_version_spans(v_existing.finding_id, v_new_ver, v_agent, p_passages);
    UPDATE memory.findings
    SET current_version = v_new_ver, status = 'active', updated_at = now()
    WHERE memory.findings.finding_id = v_existing.finding_id;
    RETURN QUERY SELECT 'refined'::text, v_existing.finding_id, v_new_ver;
END $$;

CREATE OR REPLACE FUNCTION memory.edit_finding_passage(
    p_finding_id uuid,
    p_base_version integer,
    p_passage_id text,
    p_field text,
    p_new_text text
) RETURNS TABLE (outcome text, version integer)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_agent text := public.lina_current_agent();
    v_f memory.findings%ROWTYPE;
    v_curr memory.finding_versions%ROWTYPE;
    v_live jsonb;
    v_next jsonb;
    v_found boolean := false;
    v_replacement jsonb;
    v_fields record;
    v_new_ver integer;
    v_status text;
BEGIN
    IF btrim(p_passage_id) = ''
       OR p_field NOT IN ('summary', 'when_applies', 'step', 'check', 'limit', 'rationale')
       OR btrim(p_new_text) = ''
    THEN
        RETURN QUERY SELECT 'invalid'::text, NULL::integer;
        RETURN;
    END IF;
    SELECT * INTO v_f
    FROM memory.findings AS f
    WHERE f.finding_id = p_finding_id AND f.agent_id = v_agent AND f.holder = public.lina_current_person()
    FOR UPDATE;
    IF NOT FOUND THEN
        RETURN QUERY SELECT 'missing_finding'::text, NULL::integer;
        RETURN;
    END IF;
    IF v_f.status = 'retired' OR v_f.retired_at IS NOT NULL THEN
        RETURN QUERY SELECT 'retired'::text, v_f.current_version;
        RETURN;
    END IF;
    IF v_f.current_version <> p_base_version THEN
        RETURN QUERY SELECT 'stale_version'::text, v_f.current_version;
        RETURN;
    END IF;
    SELECT * INTO v_curr
    FROM memory.finding_versions AS fv
    WHERE fv.finding_id = p_finding_id AND fv.version = v_f.current_version;

    v_live := memory.finding_live_passages(v_curr.passages);
    v_replacement := jsonb_build_object(
        'id', btrim(p_passage_id),
        'field', p_field,
        'text', p_new_text,
        'by', 'owner',
        'span_ids', '[]'::jsonb
    );

    SELECT coalesce(jsonb_agg(
        CASE WHEN item->>'id' = btrim(p_passage_id) THEN v_replacement ELSE item END
        ORDER BY pos
    ), '[]'::jsonb),
    coalesce(bool_or(item->>'id' = btrim(p_passage_id)), false)
    INTO v_next, v_found
    FROM jsonb_array_elements(v_live) WITH ORDINALITY AS t(item, pos);

    IF NOT v_found THEN
        v_next := v_next || jsonb_build_array(v_replacement);
    END IF;

    SELECT * INTO v_fields FROM memory.rebuild_finding_fields(v_next);
    v_status := memory.finding_version_status(
        v_agent, v_next, v_curr.title, v_fields.summary, v_curr.withdrawn_at IS NOT NULL
    );
    v_new_ver := v_f.current_version + 1;

    INSERT INTO memory.finding_versions (
        finding_id, version, agent_id, base_version, title_origin_version, rationale_origin_version,
        review_id, author, title, summary, previous_summary, when_applies, steps, checks,
        limits, rationale, passages, changed_passages, withdrawn_at
    ) VALUES (
        p_finding_id, v_new_ver, v_agent, v_f.current_version,
        coalesce(v_curr.title_origin_version, v_curr.version),
        CASE WHEN p_field = 'rationale' THEN v_new_ver ELSE coalesce(v_curr.rationale_origin_version, v_curr.version) END,
        NULL, 'owner', v_curr.title,
        v_fields.summary, v_curr.summary, v_fields.when_applies, v_fields.steps, v_fields.checks,
        v_fields.limits, v_fields.rationale, v_next, ARRAY[btrim(p_passage_id)],
        CASE WHEN v_status = 'withdrawn' THEN coalesce(v_curr.withdrawn_at, now()) ELSE NULL END
    );
    PERFORM memory.link_finding_version_spans(p_finding_id, v_new_ver, v_agent, v_next);
    UPDATE memory.findings
    SET current_version = v_new_ver, status = v_status, updated_at = now()
    WHERE finding_id = p_finding_id;
    RETURN QUERY SELECT 'edited'::text, v_new_ver;
END $$;

CREATE OR REPLACE FUNCTION memory.revert_finding_passage(
    p_finding_id uuid,
    p_from_version integer,
    p_passage_id text
) RETURNS TABLE (outcome text, version integer, conflict_passage text)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_agent text := public.lina_current_agent();
    v_pid text := btrim(p_passage_id);
    v_f memory.findings%ROWTYPE;
    v_target memory.finding_versions%ROWTYPE;
    v_before memory.finding_versions%ROWTYPE;
    v_curr memory.finding_versions%ROWTYPE;
    v_target_p jsonb;
    v_before_p jsonb;
    v_curr_p jsonb;
    v_live_curr jsonb;
    v_live_before jsonb;
    v_before_pos bigint;
    v_insert_after bigint;
    v_insert_before bigint;
    v_next jsonb;
    v_has_before boolean := false;
    v_fields record;
    v_new_ver integer;
    v_status text;
BEGIN
    SELECT * INTO v_f
    FROM memory.findings AS f
    WHERE f.finding_id = p_finding_id AND f.agent_id = v_agent AND f.holder = public.lina_current_person()
    FOR UPDATE;
    IF NOT FOUND THEN
        RETURN QUERY SELECT 'missing_finding'::text, NULL::integer, NULL::text;
        RETURN;
    END IF;
    IF v_f.status = 'retired' OR v_f.retired_at IS NOT NULL THEN
        RETURN QUERY SELECT 'retired'::text, v_f.current_version, NULL::text;
        RETURN;
    END IF;
    SELECT * INTO v_target
    FROM memory.finding_versions AS fv
    WHERE fv.finding_id = p_finding_id AND fv.version = p_from_version AND fv.agent_id = v_agent;
    IF NOT FOUND THEN
        RETURN QUERY SELECT 'missing_version'::text, v_f.current_version, NULL::text;
        RETURN;
    END IF;
    IF v_target.base_version IS NOT NULL THEN
        SELECT * INTO v_before
        FROM memory.finding_versions AS fv
        WHERE fv.finding_id = p_finding_id AND fv.version = v_target.base_version AND fv.agent_id = v_agent;
        v_has_before := FOUND;
    END IF;
    SELECT * INTO v_curr
    FROM memory.finding_versions AS fv
    WHERE fv.finding_id = p_finding_id AND fv.version = v_f.current_version AND fv.agent_id = v_agent;

    SELECT item INTO v_target_p
    FROM jsonb_array_elements(memory.finding_live_passages(v_target.passages)) AS item
    WHERE item->>'id' = v_pid
    LIMIT 1;
    IF v_has_before THEN
        SELECT item INTO v_before_p
        FROM jsonb_array_elements(memory.finding_live_passages(v_before.passages)) AS item
        WHERE item->>'id' = v_pid
        LIMIT 1;
    END IF;
    v_live_curr := memory.finding_live_passages(v_curr.passages);
    SELECT item INTO v_curr_p
    FROM jsonb_array_elements(v_live_curr) AS item
    WHERE item->>'id' = v_pid
    LIMIT 1;

    IF (v_target_p->>'text' IS NOT DISTINCT FROM v_before_p->>'text')
       AND (v_target_p->>'field' IS NOT DISTINCT FROM v_before_p->>'field')
    THEN
        RETURN QUERY SELECT 'no_change'::text, v_f.current_version, NULL::text;
        RETURN;
    END IF;

    IF (v_curr_p->>'text' IS DISTINCT FROM v_target_p->>'text')
       OR (v_curr_p->>'field' IS DISTINCT FROM v_target_p->>'field')
       OR (coalesce(v_curr_p->>'by', 'review') IS DISTINCT FROM coalesce(v_target_p->>'by', 'review'))
    THEN
        RETURN QUERY SELECT 'conflict'::text, v_f.current_version, v_pid;
        RETURN;
    END IF;

    IF v_before_p IS NULL THEN
        SELECT coalesce(jsonb_agg(item ORDER BY pos), '[]'::jsonb)
        INTO v_next
        FROM jsonb_array_elements(v_live_curr) WITH ORDINALITY AS t(item, pos)
        WHERE item->>'id' <> v_pid;
    ELSIF EXISTS (SELECT 1 FROM jsonb_array_elements(v_live_curr) AS item WHERE item->>'id' = v_pid) THEN
        SELECT coalesce(jsonb_agg(
            CASE WHEN item->>'id' = v_pid THEN v_before_p ELSE item END
            ORDER BY pos
        ), '[]'::jsonb)
        INTO v_next
        FROM jsonb_array_elements(v_live_curr) WITH ORDINALITY AS t(item, pos);
    ELSE
        v_live_before := memory.finding_live_passages(v_before.passages);
        SELECT pos INTO v_before_pos
        FROM jsonb_array_elements(v_live_before) WITH ORDINALITY AS b(item, pos)
        WHERE item->>'id' = v_pid
        LIMIT 1;

        SELECT c.pos INTO v_insert_after
        FROM jsonb_array_elements(v_live_before) WITH ORDINALITY AS b(item, pos)
        JOIN jsonb_array_elements(v_live_curr) WITH ORDINALITY AS c(item, pos)
          ON c.item->>'id' = b.item->>'id'
        WHERE b.pos < v_before_pos
        ORDER BY b.pos DESC
        LIMIT 1;

        IF v_insert_after IS NOT NULL THEN
            SELECT coalesce(jsonb_agg(item ORDER BY major, minor), '[]'::jsonb)
            INTO v_next
            FROM (
                SELECT item, pos AS major, 0 AS minor
                FROM jsonb_array_elements(v_live_curr) WITH ORDINALITY AS t(item, pos)
                UNION ALL
                SELECT v_before_p, v_insert_after, 1
            ) AS merged;
        ELSE
            SELECT c.pos INTO v_insert_before
            FROM jsonb_array_elements(v_live_before) WITH ORDINALITY AS b(item, pos)
            JOIN jsonb_array_elements(v_live_curr) WITH ORDINALITY AS c(item, pos)
              ON c.item->>'id' = b.item->>'id'
            WHERE b.pos > v_before_pos
            ORDER BY b.pos ASC
            LIMIT 1;

            IF v_insert_before IS NOT NULL THEN
                SELECT coalesce(jsonb_agg(item ORDER BY major, minor), '[]'::jsonb)
                INTO v_next
                FROM (
                    SELECT item, pos AS major, 1 AS minor
                    FROM jsonb_array_elements(v_live_curr) WITH ORDINALITY AS t(item, pos)
                    UNION ALL
                    SELECT v_before_p, v_insert_before, 0
                ) AS merged;
            ELSE
                v_next := v_live_curr || jsonb_build_array(v_before_p);
            END IF;
        END IF;
    END IF;

    SELECT * INTO v_fields FROM memory.rebuild_finding_fields(v_next);
    v_status := memory.finding_version_status(
        v_agent, v_next, v_curr.title, v_fields.summary, false
    );
    v_new_ver := v_f.current_version + 1;

    INSERT INTO memory.finding_versions (
        finding_id, version, agent_id, base_version, title_origin_version, rationale_origin_version,
        review_id, author, title, summary, previous_summary, when_applies, steps, checks,
        limits, rationale, passages, changed_passages, withdrawn_at
    ) VALUES (
        p_finding_id, v_new_ver, v_agent, v_f.current_version,
        coalesce(v_curr.title_origin_version, v_curr.version),
        CASE
            WHEN v_has_before AND (v_pid = 'rationale' OR coalesce(v_before_p->>'field', v_target_p->>'field') = 'rationale')
            THEN coalesce(v_before.rationale_origin_version, v_before.version)
            ELSE coalesce(v_curr.rationale_origin_version, v_curr.version)
        END,
        NULL, 'revert', v_curr.title,
        v_fields.summary, v_curr.summary, v_fields.when_applies, v_fields.steps, v_fields.checks,
        v_fields.limits, v_fields.rationale, v_next, ARRAY[v_pid],
        CASE WHEN v_status = 'withdrawn' THEN coalesce(v_curr.withdrawn_at, now()) ELSE NULL END
    );
    PERFORM memory.link_finding_version_spans(p_finding_id, v_new_ver, v_agent, v_next);
    UPDATE memory.findings
    SET current_version = v_new_ver, status = v_status, updated_at = now()
    WHERE finding_id = p_finding_id;
    RETURN QUERY SELECT 'reverted'::text, v_new_ver, NULL::text;
END $$;

CREATE OR REPLACE FUNCTION memory.restore_finding_version(p_finding_id uuid, p_target_version integer)
RETURNS TABLE (outcome text, version integer)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_agent text := public.lina_current_agent();
    v_f memory.findings%ROWTYPE;
    v_curr memory.finding_versions%ROWTYPE;
    v_target record;
    v_fields record;
    v_changed text[];
    v_new_ver integer;
    v_status text;
    v_target_title_origin integer;
    v_target_rationale_origin integer;
BEGIN
    SELECT * INTO v_f
    FROM memory.findings AS f
    WHERE f.finding_id = p_finding_id AND f.agent_id = v_agent AND f.holder = public.lina_current_person()
    FOR UPDATE;
    IF NOT FOUND THEN
        RETURN QUERY SELECT 'missing_finding'::text, NULL::integer;
        RETURN;
    END IF;
    IF v_f.status = 'retired' OR v_f.retired_at IS NOT NULL THEN
        RETURN QUERY SELECT 'retired'::text, v_f.current_version;
        RETURN;
    END IF;
    SELECT * INTO v_target FROM memory.read_finding_version(p_finding_id, p_target_version);
    IF NOT FOUND THEN
        RETURN QUERY SELECT 'missing_version'::text, v_f.current_version;
        RETURN;
    END IF;
    SELECT coalesce(fv.title_origin_version, fv.version),
           coalesce(fv.rationale_origin_version, fv.version)
    INTO v_target_title_origin, v_target_rationale_origin
    FROM memory.finding_versions AS fv
    WHERE fv.finding_id = p_finding_id AND fv.version = p_target_version AND fv.agent_id = v_agent;
    SELECT * INTO v_curr
    FROM memory.finding_versions AS fv
    WHERE fv.finding_id = p_finding_id AND fv.version = v_f.current_version;

    SELECT * INTO v_fields FROM memory.rebuild_finding_fields(v_target.passages);
    v_status := memory.finding_version_status(
        v_agent, v_target.passages, v_target.title, v_fields.summary, v_target.withdrawn
    );
    v_new_ver := v_f.current_version + 1;
    v_changed := memory.changed_passage_ids(v_curr.passages, v_target.passages);

    INSERT INTO memory.finding_versions (
        finding_id, version, agent_id, base_version, title_origin_version, rationale_origin_version,
        review_id, author, title, summary, previous_summary, when_applies, steps, checks,
        limits, rationale, passages, changed_passages, withdrawn_at
    ) VALUES (
        p_finding_id, v_new_ver, v_agent, v_f.current_version,
        v_target_title_origin, v_target_rationale_origin,
        NULL, 'revert', v_target.title,
        v_fields.summary, v_curr.summary, v_fields.when_applies, v_fields.steps, v_fields.checks,
        v_fields.limits, v_fields.rationale, v_target.passages, v_changed,
        CASE WHEN v_status = 'withdrawn' THEN now() ELSE NULL END
    );
    PERFORM memory.link_finding_version_spans(p_finding_id, v_new_ver, v_agent, v_target.passages);
    UPDATE memory.findings
    SET current_version = v_new_ver, status = v_status, updated_at = now()
    WHERE finding_id = p_finding_id;
    RETURN QUERY SELECT 'restored'::text, v_new_ver;
END $$;

CREATE OR REPLACE FUNCTION learning.upsert_proposal(
    p_finding_id uuid,
    p_kind text,
    p_target_repo text,
    p_target_path text,
    p_repo_is_public boolean,
    p_title text,
    p_body text,
    p_review_id uuid,
    p_span_ids bigint[]
) RETURNS TABLE (proposal_id uuid, created boolean, needs_card boolean, state text, review_count integer)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_agent text := public.lina_current_agent();
    v_f_status text;
    v_f_retired_at timestamptz;
    v_existing learning.proposals%ROWTYPE;
    v_needs_card boolean := (p_kind = 'public_issue' AND coalesce(p_repo_is_public, false));
    v_state text := CASE WHEN v_needs_card THEN 'awaiting_approval' ELSE 'open' END;
    v_new_id uuid;
    v_new_reviews uuid[];
    v_new_spans bigint[];
    v_new_body text;
BEGIN
    IF p_kind NOT IN ('branch_pr', 'public_issue') OR btrim(p_target_repo) = '' OR btrim(p_title) = '' THEN
        RAISE EXCEPTION 'invalid library proposal arguments' USING ERRCODE = 'check_violation';
    END IF;
    SELECT f.status, f.retired_at
    INTO v_f_status, v_f_retired_at
    FROM memory.findings AS f
    WHERE f.finding_id = p_finding_id
      AND f.agent_id = v_agent
      AND f.holder = public.lina_current_person()
    FOR SHARE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'finding % is not one of the caller''s', p_finding_id
            USING ERRCODE = 'insufficient_privilege';
    END IF;

    SELECT * INTO v_existing
    FROM learning.proposals AS lp
    WHERE lp.agent_id = v_agent AND lp.finding_id = p_finding_id
    FOR UPDATE;

    IF v_f_status = 'retired' OR v_f_retired_at IS NOT NULL THEN
        RETURN QUERY SELECT v_existing.proposal_id, false, false, 'retired'::text, coalesce(v_existing.review_count, 0);
        RETURN;
    END IF;

    IF NOT FOUND THEN
        INSERT INTO learning.proposals (
            agent_id, finding_id, kind, target_repo, target_path, title, body,
            repo_is_public, needs_card, state, evidence_review_ids, evidence_span_ids, review_count
        ) VALUES (
            v_agent, p_finding_id, p_kind, btrim(p_target_repo), nullif(btrim(p_target_path), ''),
            btrim(p_title), p_body, coalesce(p_repo_is_public, false), v_needs_card, v_state,
            ARRAY[p_review_id], coalesce(p_span_ids, '{}'), 1
        )
        RETURNING learning.proposals.proposal_id INTO v_new_id;
        RETURN QUERY SELECT v_new_id, true, v_needs_card, v_state, 1;
        RETURN;
    END IF;

    IF p_review_id = ANY(v_existing.evidence_review_ids) THEN
        RETURN QUERY SELECT v_existing.proposal_id, false, v_existing.needs_card, v_existing.state, v_existing.review_count;
        RETURN;
    END IF;

    v_new_reviews := v_existing.evidence_review_ids || p_review_id;
    SELECT coalesce(array_agg(DISTINCT s ORDER BY s), '{}')
    INTO v_new_spans
    FROM unnest(v_existing.evidence_span_ids || coalesce(p_span_ids, '{}')) AS s;
    v_new_body := CASE
        WHEN btrim(p_body) = '' THEN v_existing.body
        WHEN btrim(v_existing.body) = '' THEN p_body
        ELSE v_existing.body || E'\n\n---\n\n' || p_body
    END;

    UPDATE learning.proposals
    SET body = v_new_body,
        evidence_review_ids = v_new_reviews,
        evidence_span_ids = v_new_spans,
        review_count = v_existing.review_count + 1,
        updated_at = now()
    WHERE learning.proposals.proposal_id = v_existing.proposal_id;

    RETURN QUERY SELECT v_existing.proposal_id, false, v_existing.needs_card, v_existing.state, v_existing.review_count + 1;
END $$;

CREATE OR REPLACE FUNCTION learning.offer_custom_skill(
    p_finding_id uuid,
    p_finding_version integer,
    p_review_id uuid,
    p_name text,
    p_summary text
) RETURNS uuid
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_agent text := public.lina_current_agent();
    v_f_status text;
    v_f_retired_at timestamptz;
    v_spans bigint[];
    v_id uuid;
BEGIN
    SELECT f.status, f.retired_at
    INTO v_f_status, v_f_retired_at
    FROM memory.findings AS f
    WHERE f.finding_id = p_finding_id
      AND f.agent_id = v_agent
      AND f.holder = public.lina_current_person()
    FOR SHARE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'finding % is not one of the caller''s', p_finding_id
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF v_f_status = 'retired' OR v_f_retired_at IS NOT NULL THEN
        RETURN NULL;
    END IF;
    SELECT coalesce(array_agg(DISTINCT fvs.span_id ORDER BY fvs.span_id), '{}')
    INTO v_spans
    FROM memory.finding_version_spans AS fvs
    WHERE fvs.finding_id = p_finding_id
      AND fvs.version = p_finding_version
      AND fvs.agent_id = v_agent;
    INSERT INTO learning.custom_skill_offers (agent_id, finding_id, finding_version, review_id, name, summary, state, evidence_span_ids)
    VALUES (v_agent, p_finding_id, p_finding_version, p_review_id, btrim(p_name), p_summary, 'offered', v_spans)
    ON CONFLICT (agent_id, finding_id) DO UPDATE
    SET finding_version = excluded.finding_version,
        review_id = excluded.review_id,
        name = excluded.name,
        summary = excluded.summary,
        state = 'offered',
        evidence_span_ids = excluded.evidence_span_ids
    RETURNING offer_id INTO v_id;
    RETURN v_id;
END $$;

-- Extend memory.reads so turns record learned findings delivered via briefing, search, or open.
ALTER TABLE memory.reads
    ADD COLUMN finding_id uuid REFERENCES memory.findings (finding_id) ON DELETE CASCADE,
    ADD COLUMN finding_version integer,
    ADD COLUMN finding_spans bigint[];

DO $$
DECLARE
    v_con text;
BEGIN
    FOR v_con IN
        SELECT conname
        FROM pg_constraint
        WHERE conrelid = 'memory.reads'::regclass
          AND (
              (contype = 'u')
              OR (
                  contype = 'c'
                  AND (
                      pg_get_constraintdef(oid) LIKE '%num_nonnulls(line_id, span_id, skill, rule_id, inner_id, summary_id)%'
                      OR pg_get_constraintdef(oid) LIKE '%CASE via%'
                  )
              )
          )
    LOOP
        EXECUTE format('ALTER TABLE memory.reads DROP CONSTRAINT %I', v_con);
    END LOOP;
END $$;

ALTER TABLE memory.reads
    ADD CONSTRAINT reads_item_check
        CHECK (num_nonnulls(line_id, span_id, skill, rule_id, inner_id, summary_id, finding_id) = 1),
    ADD CONSTRAINT reads_finding_version_check
        CHECK ((finding_id IS NULL) = (finding_version IS NULL) AND (finding_version IS NULL OR finding_version >= 1)),
    ADD CONSTRAINT reads_finding_spans_check
        CHECK ((finding_id IS NULL) = (finding_spans IS NULL)),
    ADD CONSTRAINT reads_via_check
        CHECK (CASE via
            WHEN 'briefing' THEN (line_id IS NOT NULL OR finding_id IS NOT NULL) AND run_id IS NULL
            WHEN 'search' THEN line_id IS NOT NULL OR span_id IS NOT NULL OR finding_id IS NOT NULL
            WHEN 'open' THEN line_id IS NOT NULL OR span_id IS NOT NULL OR finding_id IS NOT NULL
            WHEN 'skill' THEN skill IS NOT NULL
            WHEN 'rule' THEN rule_id IS NOT NULL
            WHEN 'inner' THEN inner_id IS NOT NULL AND run_id IS NULL
            WHEN 'summary' THEN summary_id IS NOT NULL
            ELSE false
        END),
    ADD CONSTRAINT reads_unique_item
        UNIQUE NULLS NOT DISTINCT (turn_id, run_id, via, line_id, span_id, skill, skill_version, rule_id, rule_version, inner_id, summary_id, finding_id, finding_version);

CREATE INDEX reads_finding ON memory.reads (finding_id, finding_version) WHERE finding_id IS NOT NULL;

GRANT INSERT (finding_id, finding_version, finding_spans) ON memory.reads TO lina_app;

ALTER POLICY visible_read_items ON memory.reads TO lina_app WITH CHECK (
    (run_id IS NULL OR EXISTS (
        SELECT FROM goals.runs r JOIN goals.tasks t USING (task_id) JOIN goals.goals g USING (goal_id)
        WHERE r.run_id = reads.run_id AND g.agent = public.lina_current_agent()))
    AND (line_id IS NULL OR EXISTS (SELECT FROM memory.lines l WHERE l.line_id = reads.line_id))
    AND (span_id IS NULL OR EXISTS (SELECT FROM memory.spans s WHERE s.span_id = reads.span_id))
    AND (summary_id IS NULL OR EXISTS (SELECT FROM memory.summaries s WHERE s.summary_id = reads.summary_id))
    AND (finding_id IS NULL OR EXISTS (
        SELECT FROM memory.findings f
        WHERE f.finding_id = reads.finding_id
          AND f.status = 'active'
          AND f.retired_at IS NULL
    ))
    AND (rule_id IS NULL OR EXISTS (
        SELECT FROM memory.standing_rules s
        WHERE s.rule_id = reads.rule_id
          AND s.version = reads.rule_version
          AND s.kind = 'conduct'
          AND (
              s.scope IN ('all', 'agent')
              OR (s.scope = 'place' AND s.place_ref LIKE 'goal:%' AND (
                  (reads.run_id IS NOT NULL AND s.place_ref = 'goal:' || goals.goal_id_of_run(reads.run_id)::text)
                  OR (reads.turn_id IS NOT NULL AND EXISTS (
                      SELECT FROM talk.turns t
                      WHERE t.turn_id = reads.turn_id
                        AND t.agent_id = public.lina_current_agent()
                        AND s.place_ref = 'goal:' || goals.goal_id_of_conversation(t.conversation_id)::text
                  ))
              ))
          )
          AND (s.status = 'active' OR (reads.turn_id IS NOT NULL AND s.status IN ('replaced', 'ended')))))
    AND (via <> 'inner' OR (run_id IS NULL AND EXISTS (
        SELECT FROM talk.turns t JOIN talk.conversations c USING (conversation_id)
        WHERE t.turn_id = reads.turn_id AND c.kind = 'app')))
);

CREATE FUNCTION memory.capture_finding_spans() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    NEW.finding_spans := ARRAY(
        SELECT DISTINCT fvs.span_id
        FROM memory.finding_version_spans AS fvs
        JOIN memory.spans AS sp ON sp.span_id = fvs.span_id AND sp.agent_id = fvs.agent_id
        WHERE fvs.finding_id = NEW.finding_id
          AND fvs.version = NEW.finding_version
          AND fvs.agent_id = public.lina_current_agent()
          AND (NEW.finding_spans IS NULL OR fvs.span_id = ANY(NEW.finding_spans))
        ORDER BY fvs.span_id
    );
    RETURN NEW;
END $$;
REVOKE ALL ON FUNCTION memory.capture_finding_spans() FROM PUBLIC;
CREATE TRIGGER capture_finding_spans BEFORE INSERT ON memory.reads
    FOR EACH ROW WHEN (NEW.finding_id IS NOT NULL) EXECUTE FUNCTION memory.capture_finding_spans();

CREATE OR REPLACE FUNCTION memory.check_read_sources() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_ids bigint[];
    rule_source text;
BEGIN
    IF NEW.rule_id IS NOT NULL THEN
        SELECT source_uid INTO rule_source FROM memory.standing_rules
        WHERE rule_id = NEW.rule_id AND version = NEW.rule_version AND forgotten_at IS NULL FOR SHARE;
        IF rule_source IS NULL THEN
            RAISE EXCEPTION 'rule is unavailable' USING ERRCODE = 'insufficient_privilege';
        END IF;
    END IF;
    SELECT coalesce(array_agg(mid), '{}')
    INTO v_ids
    FROM (
        SELECT message_id AS mid FROM memory.line_sources WHERE line_id = NEW.line_id
        UNION ALL
        SELECT s.message_id FROM memory.spans p JOIN memory.sources s USING (source_id) WHERE p.span_id = NEW.span_id
        UNION ALL
        SELECT s.message_id
        FROM memory.finding_version_spans fvs
        JOIN memory.sources s ON s.source_id = fvs.source_id
        WHERE NEW.finding_id IS NOT NULL
          AND fvs.finding_id = NEW.finding_id
          AND fvs.version = NEW.finding_version
        UNION ALL
        SELECT NEW.source_message_id WHERE NEW.source_message_id IS NOT NULL
    ) AS refs
    WHERE mid IS NOT NULL;
    IF NOT talk.lock_readable_messages(v_ids, rule_source) THEN
        RAISE EXCEPTION 'source is unavailable' USING ERRCODE = 'insufficient_privilege';
    END IF;
    RETURN NULL;
END $$;

CREATE OR REPLACE FUNCTION memory.forget_message_reads() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    DELETE FROM memory.reads r USING memory.line_sources l
        WHERE l.message_id = OLD.message_id AND r.line_id = l.line_id;
    DELETE FROM memory.reads r USING memory.sources s JOIN memory.spans p USING (source_id)
        WHERE s.message_id = OLD.message_id AND r.span_id = p.span_id;
    DELETE FROM memory.reads r USING memory.finding_version_spans fvs JOIN memory.sources s ON s.source_id = fvs.source_id
        WHERE s.message_id = OLD.message_id AND r.finding_id = fvs.finding_id AND r.finding_version = fvs.version;
    DELETE FROM memory.reads r USING memory.standing_rules s
        WHERE s.source_uid = OLD.uid AND r.rule_id = s.rule_id AND r.rule_version = s.version;
    DELETE FROM memory.reads r
        WHERE r.source_message_id = OLD.message_id;
    RETURN NULL;
END $$;

CREATE FUNCTION memory.forget_finding_span_reads() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    DELETE FROM memory.reads AS r
    USING removed AS rm
    WHERE r.finding_id = rm.finding_id
      AND r.finding_version = rm.version
      AND NOT EXISTS (SELECT 1 FROM memory.spans AS sp WHERE sp.span_id = rm.span_id);
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION memory.forget_finding_span_reads() FROM PUBLIC;
CREATE TRIGGER forget_finding_span_reads AFTER DELETE ON memory.finding_version_spans
    REFERENCING OLD TABLE AS removed FOR EACH STATEMENT
    EXECUTE FUNCTION memory.forget_finding_span_reads();

CREATE OR REPLACE FUNCTION memory.received_spans(turn uuid)
    RETURNS TABLE (via text, line_id bigint, span_id bigint, source_id bigint, passage text)
    LANGUAGE sql STABLE SET search_path = pg_catalog, pg_temp
BEGIN ATOMIC
    SELECT r.via, r.line_id, s.span_id, s.source_id, checked.text
    FROM memory.reads r
    CROSS JOIN LATERAL unnest(CASE
        WHEN r.line_id IS NOT NULL THEN r.line_spans
        WHEN r.finding_id IS NOT NULL THEN r.finding_spans
        ELSE ARRAY[r.span_id]
    END) p(id)
    JOIN memory.spans s ON s.span_id = p.id
    CROSS JOIN LATERAL memory.read_span(s.span_id) checked
    WHERE r.turn_id = received_spans.turn AND checked.state = 'ok'
        AND (r.line_id IS NULL OR EXISTS (SELECT FROM memory.lines l WHERE l.line_id = r.line_id))
        AND (r.finding_id IS NULL OR memory.finding_readable(r.finding_id, r.finding_version));
END;

-- Search active, unretired findings visible to the current agent and holder, returning only live
-- passage text and backing spans/source keys.
CREATE FUNCTION memory.search_findings(
    terms text[],
    n integer,
    include_unmatched boolean DEFAULT false
) RETURNS TABLE (
    finding_id uuid,
    version integer,
    finding_key text,
    updated_at timestamptz,
    title text,
    summary text,
    when_applies text,
    steps text[],
    checks text[],
    limits text[],
    span_ids bigint[],
    source_keys text[],
    matched_terms bigint
)
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    WITH wanted AS (
        SELECT coalesce(array_agg(DISTINCT memory.term(word)), '{}') AS terms
        FROM unnest(coalesce(terms, '{}')) AS word
        WHERE memory.term(word) <> ''
    ),
    scored AS (
        SELECT
            f.finding_id,
            f.current_version AS version,
            f.finding_key,
            f.updated_at,
            fv.title,
            rf.summary,
            rf.when_applies,
            rf.steps,
            rf.checks,
            rf.limits,
            coalesce((
                SELECT array_agg(DISTINCT fvs.span_id ORDER BY fvs.span_id)
                FROM memory.finding_version_spans AS fvs
                JOIN memory.spans AS sp ON sp.span_id = fvs.span_id AND sp.agent_id = f.agent_id
                WHERE fvs.finding_id = f.finding_id
                  AND fvs.version = f.current_version
                  AND fvs.agent_id = f.agent_id
            ), '{}') AS span_ids,
            coalesce((
                SELECT array_agg(DISTINCT ('source:' || s.kind || ':' || s.sha256) ORDER BY ('source:' || s.kind || ':' || s.sha256))
                FROM memory.finding_version_spans AS fvs
                JOIN memory.sources AS s ON s.source_id = fvs.source_id AND s.agent_id = f.agent_id
                WHERE fvs.finding_id = f.finding_id
                  AND fvs.version = f.current_version
                  AND fvs.agent_id = f.agent_id
            ), '{}') AS source_keys,
            (
                SELECT count(*)::bigint
                FROM wanted, unnest(wanted.terms) AS t
                WHERE strpos(
                    memory.fold(concat_ws(' ',
                        fv.title,
                        rf.summary,
                        rf.when_applies,
                        array_to_string(rf.steps, ' '),
                        array_to_string(rf.checks, ' '),
                        array_to_string(rf.limits, ' ')
                    )),
                    t
                ) > 0
            ) AS matched_terms
        FROM memory.findings AS f
        JOIN memory.finding_versions AS fv
          ON fv.finding_id = f.finding_id AND fv.version = f.current_version AND fv.agent_id = f.agent_id
        CROSS JOIN LATERAL (
            SELECT memory.finding_live_passages(fv.passages) AS passages
        ) AS live
        CROSS JOIN LATERAL memory.rebuild_finding_fields(live.passages) AS rf
        WHERE f.agent_id = public.lina_current_agent()
          AND f.holder = ANY (public.lina_current_holders())
          AND f.status = 'active'
          AND f.retired_at IS NULL
          AND fv.withdrawn_at IS NULL
          AND memory.finding_version_status(f.agent_id, live.passages, fv.title, rf.summary, false) = 'active'
          AND NOT EXISTS (
              SELECT 1
              FROM memory.finding_version_spans AS fvs
              WHERE fvs.finding_id = f.finding_id
                AND fvs.version = f.current_version
                AND NOT memory.span_readable(fvs.span_id)
          )
    )
    SELECT s.finding_id, s.version, s.finding_key, s.updated_at, s.title, s.summary,
           s.when_applies, s.steps, s.checks, s.limits, s.span_ids, s.source_keys, s.matched_terms
    FROM scored AS s
    WHERE include_unmatched OR s.matched_terms > 0
    ORDER BY s.matched_terms DESC, s.updated_at DESC, s.finding_id
    LIMIT greatest(coalesce(n, 0), 0);
$$;
REVOKE ALL ON FUNCTION memory.search_findings(text[], integer, boolean) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.search_findings(text[], integer, boolean) TO lina_app;

-- Open one active, unretired finding version (or current_version when p_version is NULL) as marked
-- data with live passages and backing spans/source keys.
CREATE FUNCTION memory.open_finding(p_finding_id uuid, p_version integer DEFAULT NULL)
RETURNS TABLE (
    finding_id uuid,
    version integer,
    finding_key text,
    updated_at timestamptz,
    title text,
    summary text,
    when_applies text,
    steps text[],
    checks text[],
    limits text[],
    span_ids bigint[],
    source_keys text[]
)
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT
        f.finding_id,
        fv.version,
        f.finding_key,
        f.updated_at,
        fv.title,
        rf.summary,
        rf.when_applies,
        rf.steps,
        rf.checks,
        rf.limits,
        coalesce((
            SELECT array_agg(DISTINCT fvs.span_id ORDER BY fvs.span_id)
            FROM memory.finding_version_spans AS fvs
            JOIN memory.spans AS sp ON sp.span_id = fvs.span_id AND sp.agent_id = f.agent_id
            WHERE fvs.finding_id = f.finding_id
              AND fvs.version = fv.version
              AND fvs.agent_id = f.agent_id
        ), '{}'),
        coalesce((
            SELECT array_agg(DISTINCT ('source:' || s.kind || ':' || s.sha256) ORDER BY ('source:' || s.kind || ':' || s.sha256))
            FROM memory.finding_version_spans AS fvs
            JOIN memory.sources AS s ON s.source_id = fvs.source_id AND s.agent_id = f.agent_id
            WHERE fvs.finding_id = f.finding_id
              AND fvs.version = fv.version
              AND fvs.agent_id = f.agent_id
        ), '{}')
    FROM memory.findings AS f
    JOIN memory.finding_versions AS fv
      ON fv.finding_id = f.finding_id
     AND fv.version = coalesce(p_version, f.current_version)
     AND fv.agent_id = f.agent_id
    CROSS JOIN LATERAL (
        SELECT memory.finding_live_passages(fv.passages) AS passages
    ) AS live
    CROSS JOIN LATERAL memory.rebuild_finding_fields(live.passages) AS rf
    WHERE f.finding_id = p_finding_id
      AND f.agent_id = public.lina_current_agent()
      AND f.holder = ANY (public.lina_current_holders())
      AND f.status = 'active'
      AND f.retired_at IS NULL
      AND fv.withdrawn_at IS NULL
      AND memory.finding_version_status(f.agent_id, live.passages, fv.title, rf.summary, false) = 'active'
      AND NOT EXISTS (
          SELECT 1
          FROM memory.finding_version_spans AS fvs
          WHERE fvs.finding_id = f.finding_id
            AND fvs.version = fv.version
            AND NOT memory.span_readable(fvs.span_id)
      );
$$;
REVOKE ALL ON FUNCTION memory.open_finding(uuid, integer) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.open_finding(uuid, integer) TO lina_app;
