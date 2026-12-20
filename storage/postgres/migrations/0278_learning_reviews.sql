-- Learning review gate, evidence ledger, and review outcomes (lina#154).
-- Rollback: DROP SCHEMA learning; and restore model_calls_purpose_check without 'learning_review'.

CREATE SCHEMA learning;
GRANT USAGE ON SCHEMA learning TO lina_app;

-- Every learning review outcome, including reviews that kept nothing or did not reach the model.
CREATE TABLE learning.reviews (
    review_id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    agent_id text NOT NULL DEFAULT public.lina_current_agent(),
    status text NOT NULL CHECK (status IN ('kept', 'refined', 'deferred', 'failed')),
    reason_code text NOT NULL CHECK (btrim(reason_code) <> ''),
    evidence jsonb NOT NULL DEFAULT '[]'::jsonb CHECK (jsonb_typeof(evidence) = 'array'),
    rationale text NOT NULL DEFAULT '',
    reached_model boolean NOT NULL DEFAULT false,
    rules_digest text,
    finding jsonb CHECK (finding IS NULL OR jsonb_typeof(finding) = 'object'),
    started_at timestamptz NOT NULL DEFAULT now(),
    finished_at timestamptz
);
CREATE INDEX learning_reviews_rate
    ON learning.reviews (agent_id, started_at DESC)
    WHERE reached_model;

SELECT public.lina_apply_agent_rls('learning.reviews');
REVOKE ALL ON learning.reviews FROM lina_app;
GRANT SELECT, INSERT ON learning.reviews TO lina_app;

-- Candidate evidence produced when a goal ends or extraction changes a page.
-- Once shown_in_review_id is set, the evidence row is never shown to another review.
CREATE TABLE learning.evidence (
    evidence_id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    agent_id text NOT NULL DEFAULT public.lina_current_agent(),
    kind text NOT NULL CHECK (kind IN ('goal_end', 'page_change')),
    event_key text NOT NULL CHECK (btrim(event_key) <> ''),
    session_id text NOT NULL CHECK (btrim(session_id) <> ''),
    sources text[] NOT NULL CHECK (cardinality(sources) > 0),
    subjects text[] NOT NULL CHECK (cardinality(subjects) > 0),
    summary text NOT NULL CHECK (btrim(summary) <> ''),
    goal_id uuid REFERENCES goals.goals (goal_id) ON DELETE SET NULL,
    page_slug text REFERENCES memory.pages (slug) ON DELETE SET NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    shown_in_review_id uuid REFERENCES learning.reviews (review_id) ON DELETE RESTRICT,
    UNIQUE (agent_id, event_key)
);
CREATE INDEX learning_evidence_unshown
    ON learning.evidence (agent_id, evidence_id)
    WHERE shown_in_review_id IS NULL;

SELECT public.lina_apply_agent_rls('learning.evidence');
REVOKE ALL ON learning.evidence FROM lina_app;
GRANT SELECT, INSERT, UPDATE (shown_in_review_id) ON learning.evidence TO lina_app;
GRANT USAGE, SELECT ON SEQUENCE learning.evidence_evidence_id_seq TO lina_app;

-- Prevent un-showing or reassigning evidence that was already shown to a review.
CREATE FUNCTION learning.lock_shown_evidence() RETURNS trigger
    LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF OLD.shown_in_review_id IS NOT NULL AND NEW.shown_in_review_id IS DISTINCT FROM OLD.shown_in_review_id THEN
        RAISE EXCEPTION 'evidence already shown to a learning review' USING ERRCODE = 'check_violation';
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER lock_shown_evidence BEFORE UPDATE OF shown_in_review_id ON learning.evidence
    FOR EACH ROW EXECUTE FUNCTION learning.lock_shown_evidence();

-- At most one unsettled learning review queued per agent at a time.
CREATE TABLE learning.review_queue (
    queue_id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    agent_id text NOT NULL DEFAULT public.lina_current_agent(),
    queued_at timestamptz NOT NULL DEFAULT now(),
    due_at timestamptz NOT NULL DEFAULT now(),
    claim uuid,
    review_id uuid REFERENCES learning.reviews (review_id) ON DELETE SET NULL,
    settled_at timestamptz,
    CHECK ((settled_at IS NULL) = (review_id IS NULL))
);
CREATE UNIQUE INDEX learning_review_queue_pending
    ON learning.review_queue (agent_id)
    WHERE settled_at IS NULL;

SELECT public.lina_apply_agent_rls('learning.review_queue');
REVOKE ALL ON learning.review_queue FROM lina_app;
GRANT SELECT, INSERT, UPDATE ON learning.review_queue TO lina_app;
GRANT USAGE, SELECT ON SEQUENCE learning.review_queue_queue_id_seq TO lina_app;

-- True when unshown evidence for p_agent_id contains two sessions that differ, each citing a source
-- the other never cited, about subjects that do not overlap.
CREATE FUNCTION learning.has_independent_pair(p_agent_id text) RETURNS boolean
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp
BEGIN ATOMIC
    SELECT EXISTS (
        SELECT 1
        FROM learning.evidence AS a
        JOIN learning.evidence AS b
          ON b.agent_id = a.agent_id
         AND b.evidence_id > a.evidence_id
        WHERE a.agent_id = p_agent_id
          AND a.shown_in_review_id IS NULL
          AND b.shown_in_review_id IS NULL
          AND a.session_id <> b.session_id
          AND NOT (a.subjects && b.subjects)
          AND EXISTS (SELECT 1 FROM unnest(a.sources) AS s WHERE NOT (s = ANY(b.sources)))
          AND EXISTS (SELECT 1 FROM unnest(b.sources) AS s WHERE NOT (s = ANY(a.sources)))
    );
END;
REVOKE ALL ON FUNCTION learning.has_independent_pair(text) FROM PUBLIC;

CREATE FUNCTION learning.queue_if_ready(p_agent_id text) RETURNS boolean
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF NOT learning.has_independent_pair(p_agent_id) THEN
        RETURN false;
    END IF;
    INSERT INTO learning.review_queue (agent_id)
    VALUES (p_agent_id)
    ON CONFLICT (agent_id) WHERE settled_at IS NULL DO NOTHING;
    RETURN true;
END $$;
REVOKE ALL ON FUNCTION learning.queue_if_ready(text) FROM PUBLIC;

-- Scoped wrapper for lina_app: only ever inspects and queues for the current agent.
CREATE FUNCTION learning.maybe_queue_review() RETURNS boolean
    LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
BEGIN ATOMIC
    SELECT learning.queue_if_ready(public.lina_current_agent());
END;
REVOKE ALL ON FUNCTION learning.maybe_queue_review() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION learning.maybe_queue_review() TO lina_app;

-- Look up session id and canonical source key for a turn source without crossing domains in core SQL.
CREATE FUNCTION learning.source_session(p_source_id bigint)
    RETURNS TABLE (session_id text, source_key text)
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp
BEGIN ATOMIC
    SELECT t.conversation_id::text, 'source:' || s.kind || ':' || s.sha256
    FROM memory.sources AS s
    JOIN talk.turns AS t USING (turn_id, agent_id)
    WHERE s.source_id = p_source_id
      AND s.agent_id = public.lina_current_agent();
END;
REVOKE ALL ON FUNCTION learning.source_session(bigint) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION learning.source_session(bigint) TO lina_app;

-- Look up session id and canonical source key for a kept message without crossing domains in core SQL.
CREATE FUNCTION learning.message_session(p_message_id bigint)
    RETURNS TABLE (session_id text, source_key text)
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp
BEGIN ATOMIC
    SELECT coalesce(m.conversation_id::text, nullif(btrim(m.session_id), ''), 'msg:' || m.message_id::text),
           'msg:' || m.content_sha256
    FROM talk.messages AS m
    WHERE m.message_id = p_message_id
      AND m.agent_id = public.lina_current_agent();
END;
REVOKE ALL ON FUNCTION learning.message_session(bigint) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION learning.message_session(bigint) TO lina_app;

-- Record candidate learning evidence when an open goal ends (done or stopped) and queue a review
-- only once two independent sessions on non-overlapping subjects exist.
CREATE FUNCTION learning.on_goal_end() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_sources text[];
    v_subjects text[];
    v_summary text;
    v_event_key text;
BEGIN
    SELECT coalesce(array_agg(DISTINCT src ORDER BY src), '{}')
    INTO v_sources
    FROM (
        SELECT 'source:' || s.kind || ':' || s.sha256 AS src
        FROM memory.sources AS s
        JOIN talk.turns AS t USING (turn_id, agent_id)
        WHERE t.conversation_id = NEW.conversation_id
          AND s.agent_id = NEW.agent
        UNION
        SELECT 'source:' || s.kind || ':' || s.sha256 AS src
        FROM memory.reads AS r
        JOIN memory.spans AS p ON p.span_id = r.span_id
        JOIN memory.sources AS s USING (source_id)
        WHERE r.agent_id = NEW.agent
          AND r.span_id IS NOT NULL
          AND (
              r.turn_id IN (
                  SELECT t.turn_id FROM talk.turns AS t
                  WHERE t.conversation_id = NEW.conversation_id AND t.agent_id = NEW.agent
              )
              OR r.run_id IN (
                  SELECT rn.run_id FROM goals.runs AS rn
                  JOIN goals.tasks AS tk USING (task_id)
                  WHERE tk.goal_id = NEW.goal_id
              )
          )
        UNION
        SELECT 'source:' || s.kind || ':' || s.sha256 AS src
        FROM memory.reads AS r
        CROSS JOIN LATERAL unnest(r.line_spans) AS sp(span_id)
        JOIN memory.spans AS p ON p.span_id = sp.span_id
        JOIN memory.sources AS s USING (source_id)
        WHERE r.agent_id = NEW.agent
          AND r.line_spans IS NOT NULL
          AND (
              r.turn_id IN (
                  SELECT t.turn_id FROM talk.turns AS t
                  WHERE t.conversation_id = NEW.conversation_id AND t.agent_id = NEW.agent
              )
              OR r.run_id IN (
                  SELECT rn.run_id FROM goals.runs AS rn
                  JOIN goals.tasks AS tk USING (task_id)
                  WHERE tk.goal_id = NEW.goal_id
              )
          )
    ) AS cited
    WHERE src IS NOT NULL AND btrim(src) <> '';

    IF cardinality(v_sources) = 0 THEN
        RETURN NEW;
    END IF;

    SELECT coalesce(array_agg(DISTINCT subj ORDER BY subj), '{}')
    INTO v_subjects
    FROM (
        SELECT lower(btrim(l.page_slug)) AS subj
        FROM memory.reads AS r
        JOIN memory.lines AS l USING (line_id)
        WHERE r.agent_id = NEW.agent
          AND r.line_id IS NOT NULL
          AND l.page_slug IS NOT NULL
          AND (
              r.turn_id IN (
                  SELECT t.turn_id FROM talk.turns AS t
                  WHERE t.conversation_id = NEW.conversation_id AND t.agent_id = NEW.agent
              )
              OR r.run_id IN (
                  SELECT rn.run_id FROM goals.runs AS rn
                  JOIN goals.tasks AS tk USING (task_id)
                  WHERE tk.goal_id = NEW.goal_id
              )
          )
        UNION
        SELECT 'area:' || lower(btrim(NEW.area)) AS subj
        WHERE NEW.area IS NOT NULL AND btrim(NEW.area) <> ''
    ) AS raw_subjects
    WHERE subj IS NOT NULL AND btrim(subj) <> '';

    IF cardinality(v_subjects) = 0 THEN
        v_subjects := ARRAY['goal:' || lower(btrim(NEW.title))];
    END IF;

    v_summary := format(
        'Goal %s ended (%s%s)%s',
        NEW.title,
        NEW.state,
        CASE WHEN NEW.state_why IS NOT NULL AND btrim(NEW.state_why) <> '' THEN ': ' || NEW.state_why ELSE '' END,
        CASE WHEN NEW.line IS NOT NULL AND btrim(NEW.line) <> '' THEN ' - ' || NEW.line ELSE '' END
    );
    v_event_key := 'goal:' || NEW.goal_id::text || ':' || floor(extract(epoch FROM NEW.state_at))::bigint::text;

    INSERT INTO learning.evidence (agent_id, kind, event_key, session_id, sources, subjects, summary, goal_id)
    VALUES (NEW.agent, 'goal_end', v_event_key, NEW.conversation_id::text, v_sources, v_subjects, v_summary, NEW.goal_id)
    ON CONFLICT (agent_id, event_key) DO NOTHING;

    PERFORM learning.queue_if_ready(NEW.agent);
    RETURN NEW;
END $$;
REVOKE ALL ON FUNCTION learning.on_goal_end() FROM PUBLIC;

CREATE TRIGGER on_goal_end AFTER UPDATE OF state ON goals.goals
    FOR EACH ROW WHEN (OLD.state = 'open' AND NEW.state IN ('done', 'stopped'))
    EXECUTE FUNCTION learning.on_goal_end();

-- Allow learning_review calls in public.model_calls.
ALTER TABLE public.model_calls
    DROP CONSTRAINT model_calls_purpose_check,
    ADD CONSTRAINT model_calls_purpose_check CHECK (purpose IN (
        'turn', 'goal_turn', 'summary', 'extraction', 'promotion', 'consolidation', 'person', 'sentence',
        'subagent', 'comparison', 'index', 'search', 'probe', 'worker', 'judge', 'learning_review'
    ));
