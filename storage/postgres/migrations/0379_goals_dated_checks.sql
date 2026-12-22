-- Dated checks for goals and decisions (lina#107).
-- Holds measurable outcomes with a due date and origin ('person' word vs 'agent' assumption),
-- enters each due check once, enforces evidence_date >= due_date, records its outcome once, and
-- requires person-ground checks to link a judgement to-do with no recommendation or default wait.
-- PG 15 compatible; zero existing rows removed or rewritten.
-- Rollback:
--   DROP FUNCTION goals.dated_check_review(uuid, text, bigint, date, text),
--       goals.dated_check_enter(uuid, date, uuid, uuid),
--       goals.due_dated_checks(date),
--       goals.dated_check_add(uuid, bigint, text, text, numeric, text, date, text, bigint, text, boolean);
--   DROP TABLE goals.dated_checks;

CREATE TABLE goals.dated_checks (
    check_id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    agent_id text NOT NULL DEFAULT public.lina_current_agent() CHECK (btrim(agent_id) <> ''),
    goal_id uuid NOT NULL REFERENCES goals.goals (goal_id),
    decision_id bigint REFERENCES goals.decisions (decision_id),
    what text NOT NULL CHECK (btrim(what) <> ''),
    direction text NOT NULL CHECK (direction IN ('above', 'below', 'at_least', 'at_most', 'equals')),
    threshold numeric NOT NULL CHECK (threshold NOT IN ('NaN'::numeric, 'Infinity'::numeric, '-Infinity'::numeric)),
    unit text NOT NULL CHECK (btrim(unit) <> ''),
    due_date date NOT NULL,
    origin text NOT NULL CHECK (origin IN ('person', 'agent')),
    source_message_id bigint CHECK (source_message_id IS NULL OR source_message_id > 0),
    source_expected text CHECK (source_expected IS NULL OR btrim(source_expected) <> ''),
    on_person_ground boolean NOT NULL DEFAULT false,
    entered_at timestamptz,
    entered_turn_id uuid,
    question_todo_id uuid REFERENCES goals.todos (todo_id),
    outcome text CHECK (outcome IS NULL OR outcome IN ('came_true', 'did_not', 'unclear')),
    evidence_source_id bigint,
    evidence_date date,
    review_note text,
    reviewed_at timestamptz,
    created_at timestamptz NOT NULL DEFAULT now(),
    CHECK ((entered_turn_id IS NULL) = (entered_at IS NULL)),
    CHECK (question_todo_id IS NULL OR (on_person_ground AND entered_at IS NOT NULL)),
    CHECK ((outcome IS NULL) = (reviewed_at IS NULL)),
    CHECK ((outcome IS NULL) = (evidence_date IS NULL)),
    CHECK (evidence_date IS NULL OR evidence_date >= due_date),
    CHECK (evidence_source_id IS NULL OR outcome IS NOT NULL),
    CHECK (review_note IS NULL OR outcome IS NOT NULL)
);

CREATE UNIQUE INDEX dated_checks_expected_once
    ON goals.dated_checks (goal_id, source_expected)
    WHERE decision_id IS NULL AND source_expected IS NOT NULL;

CREATE INDEX dated_checks_due_pending
    ON goals.dated_checks (due_date, check_id)
    WHERE entered_at IS NULL;

CREATE INDEX dated_checks_goal_idx
    ON goals.dated_checks (goal_id, due_date, check_id);

CREATE INDEX dated_checks_decision_idx
    ON goals.dated_checks (decision_id)
    WHERE decision_id IS NOT NULL;

SELECT public.lina_apply_agent_rls('goals.dated_checks');

CREATE POLICY lina_owner_holder_select ON goals.dated_checks AS RESTRICTIVE FOR SELECT
    USING ('owner' = ANY (public.lina_current_holders()));
CREATE POLICY lina_owner_holder_insert ON goals.dated_checks AS RESTRICTIVE FOR INSERT
    WITH CHECK (public.lina_current_person() = 'owner');
CREATE POLICY lina_owner_holder_update ON goals.dated_checks AS RESTRICTIVE FOR UPDATE
    USING (public.lina_current_person() = 'owner')
    WITH CHECK (public.lina_current_person() = 'owner');
CREATE POLICY lina_owner_holder_delete ON goals.dated_checks AS RESTRICTIVE FOR DELETE
    USING (public.lina_current_person() = 'owner');

REVOKE ALL ON goals.dated_checks FROM PUBLIC, lina_app;
GRANT SELECT ON goals.dated_checks TO lina_app;

-- Adds one dated check belonging to the caller's goal (and optionally one decision on that goal).
-- Deduplicates identical expected-line checks on the same goal without failing.
CREATE FUNCTION goals.dated_check_add(
    p_goal_id uuid,
    p_decision_id bigint,
    p_what text,
    p_direction text,
    p_threshold numeric,
    p_unit text,
    p_due_date date,
    p_origin text,
    p_source_message_id bigint,
    p_source_expected text,
    p_on_person_ground boolean
) RETURNS uuid
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_agent text := public.lina_current_agent();
    v_expected text := nullif(btrim(p_source_expected), '');
    v_check_id uuid;
BEGIN
    IF v_agent IS NULL OR public.lina_current_person() IS DISTINCT FROM 'owner' THEN
        RAISE EXCEPTION 'owner agent scope is required' USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF NOT EXISTS (
        SELECT 1 FROM goals.goals AS g
        WHERE g.goal_id = p_goal_id AND g.agent = v_agent
    ) THEN
        RAISE EXCEPTION 'goal not accessible to calling agent' USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF p_decision_id IS NOT NULL AND NOT EXISTS (
        SELECT 1 FROM goals.decisions AS d
        WHERE d.decision_id = p_decision_id AND d.goal_id = p_goal_id AND d.agent = v_agent
    ) THEN
        RAISE EXCEPTION 'decision not accessible to calling agent on goal' USING ERRCODE = 'insufficient_privilege';
    END IF;
    INSERT INTO goals.dated_checks (
        agent_id, goal_id, decision_id, what, direction, threshold, unit,
        due_date, origin, source_message_id, source_expected, on_person_ground
    ) VALUES (
        v_agent, p_goal_id, p_decision_id, btrim(p_what), p_direction, p_threshold, btrim(p_unit),
        p_due_date, p_origin, p_source_message_id, v_expected, coalesce(p_on_person_ground, false)
    )
    ON CONFLICT (goal_id, source_expected)
        WHERE decision_id IS NULL AND source_expected IS NOT NULL
        DO NOTHING
    RETURNING check_id INTO v_check_id;

    IF v_check_id IS NULL AND p_decision_id IS NULL AND v_expected IS NOT NULL THEN
        SELECT d.check_id INTO v_check_id
        FROM goals.dated_checks AS d
        WHERE d.goal_id = p_goal_id
          AND d.agent_id = v_agent
          AND d.decision_id IS NULL
          AND d.source_expected = v_expected;
    END IF;
    RETURN v_check_id;
END $$;
REVOKE ALL ON FUNCTION goals.dated_check_add(
    uuid, bigint, text, text, numeric, text, date, text, bigint, text, boolean
) FROM PUBLIC, lina_app;
GRANT EXECUTE ON FUNCTION goals.dated_check_add(
    uuid, bigint, text, text, numeric, text, date, text, bigint, text, boolean
) TO lina_app;

-- Lists un-entered due check IDs only; shared dispatch sees all agents, scoped calls see only their own.
CREATE FUNCTION goals.due_dated_checks(p_today date)
RETURNS TABLE (check_id uuid, goal_id uuid, agent_id text)
LANGUAGE plpgsql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_agent text := public.lina_current_agent();
BEGIN
    IF public.lina_current_person() IS DISTINCT FROM 'owner' THEN
        RETURN;
    END IF;
    RETURN QUERY
    SELECT d.check_id, d.goal_id, d.agent_id
    FROM goals.dated_checks AS d
    WHERE d.entered_at IS NULL
      AND d.due_date <= p_today
      AND (v_agent IS NULL OR d.agent_id = v_agent)
    ORDER BY d.due_date, d.created_at, d.check_id;
END $$;
REVOKE ALL ON FUNCTION goals.due_dated_checks(date) FROM PUBLIC, lina_app;
GRANT EXECUTE ON FUNCTION goals.due_dated_checks(date) TO lina_app;

-- Marks one due check as having entered its agent's session exactly once, enforcing the person-ground card rule.
CREATE FUNCTION goals.dated_check_enter(
    p_check_id uuid,
    p_today date,
    p_turn_id uuid,
    p_question_todo_id uuid
) RETURNS boolean
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_agent text := public.lina_current_agent();
    v_row goals.dated_checks%ROWTYPE;
BEGIN
    IF v_agent IS NULL OR public.lina_current_person() IS DISTINCT FROM 'owner' THEN
        RAISE EXCEPTION 'owner agent scope is required' USING ERRCODE = 'insufficient_privilege';
    END IF;
    SELECT * INTO v_row
    FROM goals.dated_checks AS d
    WHERE d.check_id = p_check_id AND d.agent_id = v_agent
    FOR UPDATE;
    IF NOT FOUND OR v_row.entered_at IS NOT NULL OR v_row.due_date > p_today THEN
        RETURN false;
    END IF;
    IF p_turn_id IS NULL THEN
        RAISE EXCEPTION 'entered turn id is required' USING ERRCODE = 'check_violation';
    END IF;
    IF v_row.on_person_ground THEN
        IF p_question_todo_id IS NULL THEN
            RAISE EXCEPTION 'person-ground check requires a judgement question to-do' USING ERRCODE = 'check_violation';
        END IF;
        IF NOT EXISTS (
            SELECT 1 FROM goals.todos AS w
            WHERE w.todo_id = p_question_todo_id
              AND w.goal_id = v_row.goal_id
              AND w.keeper = v_agent
              AND w.judgement
              AND w.recommend = ''
              AND w.auto_at IS NULL
              AND cardinality(w.options) = 0
        ) THEN
            RAISE EXCEPTION 'person-ground check question must be a judgement without recommendation or default'
                USING ERRCODE = 'check_violation';
        END IF;
    ELSIF p_question_todo_id IS NOT NULL THEN
        RAISE EXCEPTION 'non-ground check must not link a question to-do' USING ERRCODE = 'check_violation';
    END IF;

    UPDATE goals.dated_checks
    SET entered_at = now(),
        entered_turn_id = p_turn_id,
        question_todo_id = p_question_todo_id
    WHERE check_id = v_row.check_id;
    RETURN true;
END $$;
REVOKE ALL ON FUNCTION goals.dated_check_enter(uuid, date, uuid, uuid) FROM PUBLIC, lina_app;
GRANT EXECUTE ON FUNCTION goals.dated_check_enter(uuid, date, uuid, uuid) TO lina_app;

-- Records a dated check's outcome once, refusing evidence dated before due_date and any second review.
CREATE FUNCTION goals.dated_check_review(
    p_check_id uuid,
    p_outcome text,
    p_evidence_source_id bigint,
    p_evidence_date date,
    p_note text
) RETURNS text
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_agent text := public.lina_current_agent();
    v_row goals.dated_checks%ROWTYPE;
BEGIN
    IF v_agent IS NULL OR public.lina_current_person() IS DISTINCT FROM 'owner' THEN
        RAISE EXCEPTION 'owner agent scope is required' USING ERRCODE = 'insufficient_privilege';
    END IF;
    SELECT * INTO v_row
    FROM goals.dated_checks AS d
    WHERE d.check_id = p_check_id AND d.agent_id = v_agent
    FOR UPDATE;
    IF NOT FOUND THEN
        RETURN 'missing';
    END IF;
    IF v_row.outcome IS NOT NULL THEN
        RETURN 'already_reviewed';
    END IF;
    IF p_outcome IS NULL OR p_outcome NOT IN ('came_true', 'did_not', 'unclear') THEN
        RETURN 'invalid_outcome';
    END IF;
    IF p_evidence_date IS NULL THEN
        RETURN 'missing_evidence_date';
    END IF;
    IF p_evidence_date < v_row.due_date THEN
        RETURN 'evidence_too_early';
    END IF;

    UPDATE goals.dated_checks
    SET outcome = p_outcome,
        evidence_source_id = p_evidence_source_id,
        evidence_date = p_evidence_date,
        review_note = nullif(btrim(p_note), ''),
        reviewed_at = now()
    WHERE check_id = v_row.check_id;
    RETURN 'recorded';
END $$;
REVOKE ALL ON FUNCTION goals.dated_check_review(uuid, text, bigint, date, text) FROM PUBLIC, lina_app;
GRANT EXECUTE ON FUNCTION goals.dated_check_review(uuid, text, bigint, date, text) TO lina_app;
