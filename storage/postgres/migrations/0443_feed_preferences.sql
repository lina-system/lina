-- What a person follows in their information feed and what they said about its items (lina#815).
-- The person (holder) owns every row, never an agent, so the choices stay when the person changes agents.
-- lina_app writes only through the functions below. No existing row is changed.
--
-- The core parses every address and hands over each name as it is compared: p_compared, or a member of p_topics and
-- p_sources. preferences::compared writes an address as //host, //host/path or //host:port/path, so the host ends at
-- the first slash after it. A name in words never starts with a slash.
--
-- One rule resolves contradictory signals: a signal stands until it is undone, and among standing signals the most
-- restrictive wins, whatever their order. Excluding wins over following and over fewer. Hiding wins over saving.
-- A signal that already stands is not recorded twice, so one undo restores exactly the prior effect.
-- Rollback, with a core from before this migration and after memory.feed_owner_contributions got its body of 0413 back:
--   DROP FUNCTION memory.feed_place(bigint, text[]), memory.feed_unplaced();
--   ALTER TABLE memory.feed_contributions DROP COLUMN places;
--   DROP FUNCTION memory.feed_publish_check(uuid, text[], text[]), memory.feed_checks(),
--       memory.feed_item_states(text[]), memory.feed_settings_read(), memory.feed_feedback_undo(uuid, bigint),
--       memory.feed_feedback_add(uuid, text, text, text, text),
--       memory.feed_follow_change(uuid, uuid, bigint, text, text[], boolean, integer, text[]),
--       memory.feed_follow_add(uuid, text, text, text, text[], integer, text[]),
--       memory.feed_finish(text, uuid, jsonb, jsonb, boolean),
--       memory.feed_replay(text, uuid, jsonb), memory.feed_lock(), memory.feed_target_state(text, text),
--       memory.feed_feedback_json(memory.feed_feedback, boolean, boolean),
--       memory.feed_signal_json(memory.feed_feedback), memory.feed_follow_json(memory.feed_follows),
--       memory.feed_stopped(text, text, bigint), memory.feed_covering(text, text, bigint),
--       memory.feed_excluded(text[], text[]),
--       memory.feed_covers(text, text, text), memory.feed_standing(text);
--   DROP TABLE memory.feed_requests, memory.feed_feedback, memory.feed_follows, memory.feed_settings;
--   DROP FUNCTION memory.feed_default_check_minutes(), memory.feed_key(text, text);

-- The key of a name the core prepared for comparison. Item ids are opaque.
CREATE FUNCTION memory.feed_key(p_kind text, p_compared text) RETURNS text
    LANGUAGE sql IMMUTABLE STRICT SET search_path = pg_catalog, pg_temp
    RETURN CASE p_kind WHEN 'item' THEN p_compared ELSE memory.fold(p_compared) END;

-- Provisional, and the only place it is set: six hours, at any hour, for a follow with no chosen interval.
CREATE FUNCTION memory.feed_default_check_minutes() RETURNS integer
    LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp
    RETURN 360;

-- One row for each person. Every change locks it exclusively and a publication locks it shared, so the two never
-- overlap. The revision rises when what may be checked or published changes: any follow, an exclusion or its undo.
CREATE TABLE memory.feed_settings (
    holder text PRIMARY KEY CHECK (public.lina_valid_holder(holder) AND holder !~ '^group:'),
    revision bigint NOT NULL DEFAULT 0 CHECK (revision >= 0)
);

CREATE TABLE memory.feed_follows (
    follow_id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    holder text NOT NULL REFERENCES memory.feed_settings (holder),
    kind text NOT NULL CHECK (kind IN ('topic', 'source')),
    subject text NOT NULL CHECK (btrim(subject) <> '' AND char_length(subject) <= 500),
    subject_key text NOT NULL CHECK (subject_key <> ''),
    -- The agents that check it. An agent reads only the follows that name it.
    agents text[] NOT NULL CHECK (cardinality(agents) BETWEEN 1 AND 50 AND array_position(agents, NULL) IS NULL),
    -- NULL: the person chose no interval, so feed_default_check_minutes() applies. 15 minutes is the scheduler's spacing.
    check_minutes integer CHECK (check_minutes BETWEEN 15 AND 43200),
    state text NOT NULL DEFAULT 'active' CHECK (state IN ('active', 'paused')),
    revision bigint NOT NULL DEFAULT 1 CHECK (revision > 0),
    created_at timestamptz NOT NULL DEFAULT now(),
    changed_at timestamptz NOT NULL DEFAULT now(),
    -- A removed follow keeps its row, so a check in flight is told that it was removed.
    removed_at timestamptz
);
CREATE UNIQUE INDEX feed_follows_once ON memory.feed_follows (holder, kind, subject_key) WHERE removed_at IS NULL;

-- Append-only. An undo is a later row that names the row it undoes.
CREATE TABLE memory.feed_feedback (
    feedback_id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    holder text NOT NULL REFERENCES memory.feed_settings (holder),
    signal text NOT NULL CHECK (signal IN ('read', 'save', 'hide', 'fewer', 'exclude', 'undo')),
    target_kind text NOT NULL CHECK (target_kind IN ('item', 'topic', 'source')),
    target text NOT NULL CHECK (btrim(target) <> '' AND char_length(target) <= 500),
    target_key text NOT NULL CHECK (target_key <> ''),
    undoes bigint UNIQUE REFERENCES memory.feed_feedback (feedback_id),
    created_at timestamptz NOT NULL DEFAULT now(),
    CHECK ((signal = 'undo') = (undoes IS NOT NULL)),
    CHECK (signal NOT IN ('read', 'save', 'hide') OR target_kind = 'item'),
    CHECK (signal <> 'exclude' OR target_kind <> 'item')
);
CREATE INDEX feed_feedback_target ON memory.feed_feedback (holder, target_kind, target_key, signal);

-- The answer each client request got, so a retry gets the same answer and changes nothing.
CREATE TABLE memory.feed_requests (
    holder text NOT NULL REFERENCES memory.feed_settings (holder),
    request_id uuid NOT NULL,
    input jsonb NOT NULL,
    result jsonb NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (holder, request_id)
);

SELECT public.lina_apply_holder_rls('memory.feed_settings'::regclass);
SELECT public.lina_apply_holder_rls('memory.feed_follows'::regclass);
SELECT public.lina_apply_holder_rls('memory.feed_feedback'::regclass);
SELECT public.lina_apply_holder_rls('memory.feed_requests'::regclass);

CREATE POLICY feed_follows_readers ON memory.feed_follows FOR SELECT
    USING (public.lina_current_agent() IS NULL
        OR (removed_at IS NULL AND public.lina_current_agent() = ANY (agents)));
CREATE POLICY feed_feedback_readers ON memory.feed_feedback FOR SELECT
    USING (public.lina_current_agent() IS NULL);

REVOKE ALL ON memory.feed_settings, memory.feed_follows, memory.feed_feedback, memory.feed_requests
    FROM PUBLIC, lina_app;
REVOKE ALL ON SEQUENCE memory.feed_feedback_feedback_id_seq FROM PUBLIC, lina_app;
GRANT SELECT ON memory.feed_follows, memory.feed_feedback TO lina_app;

-- The signals of one person that nothing undid.
CREATE FUNCTION memory.feed_standing(p_holder text) RETURNS SETOF memory.feed_feedback
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT f.* FROM memory.feed_feedback AS f
    WHERE f.holder = p_holder AND f.signal <> 'undo'
        AND NOT EXISTS (SELECT 1 FROM memory.feed_feedback AS u WHERE u.undoes = f.feedback_id);
$$;

-- Whether an exclusion of p_excluded reaches p_key. A topic and a source named in words reach only themselves. An
-- address reaches every address below it, at any port unless it names one.
CREATE FUNCTION memory.feed_covers(p_kind text, p_excluded text, p_key text) RETURNS boolean
    LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT p_key = p_excluded
        OR (p_kind = 'source' AND p_excluded LIKE '//%' AND EXISTS (
            SELECT FROM unnest(ARRAY[p_key, regexp_replace(p_key, '^(//(?:\[[^]]*\]|[^/:?]*)):\d+', '\1')]) AS asked (key)
            WHERE left(asked.key || '/', char_length(p_excluded) + 1)
                IN (p_excluded || '/', p_excluded || '?', p_excluded || '#')));
$$;

-- Whether the current person excluded any of these topics or sources, for whichever agent asks. It answers yes or no
-- and never says which name matched.
CREATE FUNCTION memory.feed_excluded(p_topics text[], p_sources text[]) RETURNS boolean
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT EXISTS (
        SELECT 1
        FROM memory.feed_standing(public.lina_current_person()) AS f
        JOIN (SELECT 'topic' AS kind, memory.feed_key('topic', t) AS key FROM unnest(p_topics) AS t
              UNION ALL
              SELECT 'source', memory.feed_key('source', s) FROM unnest(p_sources) AS s) AS asked
            ON asked.kind = f.target_kind
        WHERE f.signal = 'exclude' AND memory.feed_covers(f.target_kind, f.target_key, asked.key)
    );
$$;

-- The names of the current person's exclusions that reach p_key, without the signal p_but.
CREATE FUNCTION memory.feed_covering(p_kind text, p_key text, p_but bigint) RETURNS jsonb
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT coalesce(jsonb_agg(f.target ORDER BY f.feedback_id), '[]')
    FROM memory.feed_standing(public.lina_current_person()) AS f
    WHERE f.signal = 'exclude' AND f.target_kind = p_kind AND f.feedback_id IS DISTINCT FROM p_but
        AND memory.feed_covers(p_kind, f.target_key, p_key);
$$;

-- The active follows below p_key, by name, that no exclusion but p_but reaches: those p_but stops, or its undo starts.
CREATE FUNCTION memory.feed_stopped(p_kind text, p_key text, p_but bigint) RETURNS jsonb
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT coalesce(jsonb_agg(f.subject ORDER BY f.created_at, f.follow_id), '[]')
    FROM memory.feed_follows AS f
    WHERE f.holder = public.lina_current_person() AND f.removed_at IS NULL AND f.state = 'active' AND f.kind = p_kind
        AND f.subject_key <> p_key AND memory.feed_covers(p_kind, p_key, f.subject_key)
        AND memory.feed_covering(p_kind, f.subject_key, p_but) = '[]';
$$;

CREATE FUNCTION memory.feed_follow_json(f memory.feed_follows) RETURNS jsonb
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT jsonb_build_object(
        'id', f.follow_id, 'kind', f.kind, 'subject', f.subject, 'agents', to_jsonb(f.agents),
        'check_minutes', coalesce(f.check_minutes, memory.feed_default_check_minutes()),
        'interval_chosen', f.check_minutes IS NOT NULL,
        'state', CASE WHEN f.removed_at IS NOT NULL THEN 'removed' ELSE f.state END,
        'excluded', memory.feed_excluded(CASE WHEN f.kind = 'topic' THEN ARRAY[f.subject_key] END,
                                         CASE WHEN f.kind = 'source' THEN ARRAY[f.subject_key] END),
        'excluded_by', memory.feed_covering(f.kind, f.subject_key, NULL),
        'revision', f.revision,
        'changed_at', to_char(f.changed_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"'));
$$;

CREATE FUNCTION memory.feed_signal_json(f memory.feed_feedback) RETURNS jsonb
    LANGUAGE sql STABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT jsonb_build_object(
        'id', f.feedback_id, 'signal', f.signal, 'target_kind', f.target_kind, 'target', f.target,
        'at', to_char(f.created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"'));
$$;

-- What holds for one item, topic or source of the current person now, by its key.
CREATE FUNCTION memory.feed_target_state(p_kind text, p_key text) RETURNS jsonb
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT jsonb_build_object(
        'read', coalesce(bool_or(f.signal = 'read'), false),
        'saved', coalesce(bool_or(f.signal = 'save'), false),
        'hidden', coalesce(bool_or(f.signal = 'hide'), false),
        'fewer', coalesce(bool_or(f.signal = 'fewer'), false),
        'excluded', memory.feed_excluded(CASE WHEN p_kind = 'topic' THEN ARRAY[p_key] END,
                                         CASE WHEN p_kind = 'source' THEN ARRAY[p_key] END),
        'followed', EXISTS (SELECT 1 FROM memory.feed_follows AS w
                            WHERE w.holder = public.lina_current_person() AND w.removed_at IS NULL
                                AND w.kind = p_kind AND w.subject_key = p_key))
    FROM memory.feed_standing(public.lina_current_person()) AS f
    WHERE f.target_kind = p_kind AND f.target_key = p_key;
$$;

-- The answer to a signal or its undo. follow is the state of the follow of the same name. excluded_by names the other
-- exclusions that reach the target. stops names the follows below it that the change stops, or after an undo starts.
CREATE FUNCTION memory.feed_feedback_json(f memory.feed_feedback, p_undone boolean, p_repeated boolean) RETURNS jsonb
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT jsonb_build_object(
        'feedback', memory.feed_signal_json(f), 'undone', p_undone, 'repeated', p_repeated,
        'state', memory.feed_target_state(f.target_kind, f.target_key),
        'follow', (SELECT w.state FROM memory.feed_follows AS w
                   WHERE w.holder = f.holder AND w.removed_at IS NULL AND w.kind = f.target_kind
                       AND w.subject_key = f.target_key),
        'excluded_by', memory.feed_covering(f.target_kind, f.target_key, f.feedback_id),
        'stops', CASE WHEN f.signal = 'exclude' AND NOT p_repeated
                      THEN memory.feed_stopped(f.target_kind, f.target_key, f.feedback_id) ELSE '[]' END);
$$;

-- Starts a change by the person: refuses an agent, then holds the person's settings row until the transaction ends.
CREATE FUNCTION memory.feed_lock() RETURNS text
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_person text := public.lina_current_person();
BEGIN
    IF v_person IS NULL OR public.lina_current_agent() IS NOT NULL THEN
        RAISE EXCEPTION 'only the person changes their feed settings' USING ERRCODE = 'insufficient_privilege';
    END IF;
    INSERT INTO memory.feed_settings (holder) VALUES (v_person) ON CONFLICT (holder) DO NOTHING;
    PERFORM 1 FROM memory.feed_settings AS s WHERE s.holder = v_person FOR UPDATE;
    RETURN v_person;
END $$;

-- The answer an earlier request with this id got. NULL: the id is new.
CREATE FUNCTION memory.feed_replay(p_person text, p_request uuid, p_input jsonb) RETURNS jsonb
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT CASE WHEN r.input = p_input THEN r.result ELSE jsonb_build_object('outcome', 'request_reused') END
    FROM memory.feed_requests AS r
    WHERE r.holder = p_person AND r.request_id = p_request;
$$;

-- Ends a change: raises the settings revision when p_raise, and keeps the answer for a retry.
CREATE FUNCTION memory.feed_finish(p_person text, p_request uuid, p_input jsonb, p_result jsonb, p_raise boolean)
    RETURNS jsonb
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_result jsonb;
BEGIN
    UPDATE memory.feed_settings AS s SET revision = s.revision + p_raise::integer
    WHERE s.holder = p_person
    RETURNING p_result || jsonb_build_object('outcome', 'done', 'settings_revision', s.revision) INTO v_result;
    INSERT INTO memory.feed_requests (holder, request_id, input, result)
    VALUES (p_person, p_request, p_input, v_result);
    RETURN v_result;
END $$;

-- p_known names the agents there are. It is checked after the stored answer, so a retry finds its change also when an
-- agent it names has been retired since.
CREATE FUNCTION memory.feed_follow_add(p_request uuid, p_kind text, p_subject text, p_compared text, p_agents text[],
                                       p_check_minutes integer, p_known text[]) RETURNS jsonb
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_person text := memory.feed_lock();
    v_agents text[] := (SELECT array_agg(DISTINCT a ORDER BY a) FROM unnest(p_agents) AS a);
    v_input jsonb := jsonb_build_object('do', 'follow', 'kind', p_kind, 'subject', p_subject, 'agents', v_agents,
                                        'check_minutes', p_check_minutes);
    v_key text := memory.feed_key(p_kind, p_compared);
    v_unknown text := (SELECT min(a) FROM unnest(p_agents) AS a WHERE a <> ALL (p_known));
    v_row memory.feed_follows%ROWTYPE;
    v_answer jsonb := memory.feed_replay(v_person, p_request, v_input);
BEGIN
    IF v_answer IS NOT NULL THEN
        RETURN v_answer;
    END IF;
    IF v_unknown IS NOT NULL THEN
        RETURN jsonb_build_object('outcome', 'unknown_agent', 'agent', v_unknown);
    END IF;
    SELECT * INTO v_row FROM memory.feed_follows AS f
    WHERE f.holder = v_person AND f.kind = p_kind AND f.subject_key = v_key
        AND f.removed_at IS NULL;
    IF FOUND THEN
        RETURN jsonb_build_object('outcome', 'already_followed', 'follow', memory.feed_follow_json(v_row));
    END IF;
    INSERT INTO memory.feed_follows (holder, kind, subject, subject_key, agents, check_minutes)
    VALUES (v_person, p_kind, btrim(p_subject), v_key, v_agents, p_check_minutes)
    RETURNING * INTO v_row;
    RETURN memory.feed_finish(v_person, p_request, v_input,
        jsonb_build_object('effect', 'added', 'follow', memory.feed_follow_json(v_row)), true);
END $$;

-- p_action is edit, pause, resume or remove. An edit keeps the agents when p_agents is NULL, and the interval unless
-- p_set_interval; a set interval of NULL goes back to the default. What is followed never changes under one id. p_known
-- is as in memory.feed_follow_add.
CREATE FUNCTION memory.feed_follow_change(p_request uuid, p_follow uuid, p_revision bigint, p_action text,
                                          p_agents text[], p_set_interval boolean, p_check_minutes integer,
                                          p_known text[]) RETURNS jsonb
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_person text := memory.feed_lock();
    v_agents text[] := (SELECT array_agg(DISTINCT a ORDER BY a) FROM unnest(p_agents) AS a);
    v_input jsonb := jsonb_build_object('do', p_action, 'follow', p_follow, 'revision', p_revision, 'agents', v_agents,
                                        'set_interval', p_set_interval, 'check_minutes', p_check_minutes);
    v_unknown text := (SELECT min(a) FROM unnest(p_agents) AS a WHERE a <> ALL (p_known));
    v_row memory.feed_follows%ROWTYPE;
    v_answer jsonb := memory.feed_replay(v_person, p_request, v_input);
BEGIN
    IF v_answer IS NOT NULL THEN
        RETURN v_answer;
    END IF;
    IF v_unknown IS NOT NULL THEN
        RETURN jsonb_build_object('outcome', 'unknown_agent', 'agent', v_unknown);
    END IF;
    SELECT * INTO v_row FROM memory.feed_follows AS f
    WHERE f.follow_id = p_follow AND f.holder = v_person AND f.removed_at IS NULL;
    IF NOT FOUND THEN
        RETURN jsonb_build_object('outcome', 'unknown_follow');
    END IF;
    IF v_row.revision <> p_revision THEN
        RETURN jsonb_build_object('outcome', 'stale', 'follow', memory.feed_follow_json(v_row));
    END IF;
    UPDATE memory.feed_follows AS f
    SET agents = coalesce(v_agents, f.agents),
        check_minutes = CASE WHEN p_set_interval THEN p_check_minutes ELSE f.check_minutes END,
        state = CASE p_action WHEN 'pause' THEN 'paused' WHEN 'resume' THEN 'active' ELSE f.state END,
        removed_at = CASE WHEN p_action = 'remove' THEN now() END,
        revision = f.revision + 1,
        changed_at = now()
    WHERE f.follow_id = p_follow
    RETURNING * INTO v_row;
    RETURN memory.feed_finish(v_person, p_request, v_input,
        jsonb_build_object('effect', CASE p_action WHEN 'edit' THEN 'edited' WHEN 'pause' THEN 'paused'
                                                   WHEN 'resume' THEN 'resumed' ELSE 'removed' END,
                           'follow', memory.feed_follow_json(v_row)), true);
END $$;

CREATE FUNCTION memory.feed_feedback_add(p_request uuid, p_signal text, p_target_kind text, p_target text,
                                         p_compared text) RETURNS jsonb
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_person text := memory.feed_lock();
    v_input jsonb := jsonb_build_object('do', p_signal, 'kind', p_target_kind, 'target', p_target);
    v_key text := memory.feed_key(p_target_kind, p_compared);
    v_row memory.feed_feedback%ROWTYPE;
    v_repeated boolean;
    v_answer jsonb := memory.feed_replay(v_person, p_request, v_input);
BEGIN
    IF v_answer IS NOT NULL THEN
        RETURN v_answer;
    END IF;
    SELECT * INTO v_row FROM memory.feed_standing(v_person) AS f
    WHERE f.signal = p_signal AND f.target_kind = p_target_kind
        AND f.target_key = v_key;
    v_repeated := FOUND;
    IF NOT v_repeated THEN
        INSERT INTO memory.feed_feedback (holder, signal, target_kind, target, target_key)
        VALUES (v_person, p_signal, p_target_kind, p_target, v_key)
        RETURNING * INTO v_row;
    END IF;
    RETURN memory.feed_finish(v_person, p_request, v_input,
        memory.feed_feedback_json(v_row, false, v_repeated),
        p_signal = 'exclude' AND NOT v_repeated);
END $$;

-- An undo itself is not undone: the person gives the signal again.
CREATE FUNCTION memory.feed_feedback_undo(p_request uuid, p_feedback bigint) RETURNS jsonb
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_person text := memory.feed_lock();
    v_input jsonb := jsonb_build_object('do', 'undo', 'feedback', p_feedback);
    v_row memory.feed_feedback%ROWTYPE;
    v_repeated boolean;
    v_answer jsonb := memory.feed_replay(v_person, p_request, v_input);
BEGIN
    IF v_answer IS NOT NULL THEN
        RETURN v_answer;
    END IF;
    SELECT * INTO v_row FROM memory.feed_feedback AS f
    WHERE f.feedback_id = p_feedback AND f.holder = v_person AND f.signal <> 'undo';
    IF NOT FOUND THEN
        RETURN jsonb_build_object('outcome', 'unknown_feedback');
    END IF;
    INSERT INTO memory.feed_feedback (holder, signal, target_kind, target, target_key, undoes)
    VALUES (v_person, 'undo', v_row.target_kind, v_row.target, v_row.target_key, p_feedback)
    ON CONFLICT (undoes) DO NOTHING;
    v_repeated := NOT FOUND;
    RETURN memory.feed_finish(v_person, p_request, v_input,
        memory.feed_feedback_json(v_row, true, v_repeated),
        v_row.signal = 'exclude' AND NOT v_repeated);
END $$;

-- The person's effective settings: every follow, every standing signal on a topic or source, and the newest 200
-- standing signals on items. A read is left out: it is no preference.
CREATE FUNCTION memory.feed_settings_read() RETURNS jsonb
    LANGUAGE plpgsql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_person text := public.lina_current_person();
BEGIN
    IF v_person IS NULL OR public.lina_current_agent() IS NOT NULL THEN
        RAISE EXCEPTION 'only the person reads all their feed settings' USING ERRCODE = 'insufficient_privilege';
    END IF;
    RETURN jsonb_build_object(
        'revision', coalesce((SELECT s.revision FROM memory.feed_settings AS s WHERE s.holder = v_person), 0),
        'default_check_minutes', memory.feed_default_check_minutes(),
        'follows', coalesce((SELECT jsonb_agg(memory.feed_follow_json(f) ORDER BY f.created_at, f.follow_id)
                             FROM memory.feed_follows AS f
                             WHERE f.holder = v_person AND f.removed_at IS NULL), '[]'),
        'feedback', coalesce((
            SELECT jsonb_agg(memory.feed_signal_json(ranked.f) ORDER BY (ranked.f).feedback_id DESC)
            FROM (SELECT f, row_number() OVER (PARTITION BY f.target_kind = 'item' ORDER BY f.feedback_id DESC) AS nth
                  FROM memory.feed_standing(v_person) AS f
                  WHERE f.signal <> 'read') AS ranked
            WHERE (ranked.f).target_kind <> 'item' OR ranked.nth <= 200), '[]'));
END $$;

-- What holds for each of these items of the current person. The person's side only.
CREATE FUNCTION memory.feed_item_states(p_items text[]) RETURNS TABLE (item text, state jsonb)
    LANGUAGE plpgsql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF public.lina_current_agent() IS NOT NULL THEN
        RAISE EXCEPTION 'an agent may not read the person''s feedback' USING ERRCODE = 'insufficient_privilege';
    END IF;
    RETURN QUERY
    SELECT asked.item, memory.feed_target_state('item', asked.item)
    FROM unnest(p_items) WITH ORDINALITY AS asked (item, nth)
    ORDER BY asked.nth;
END $$;

-- The follows the calling agent is to check now. A paused, removed or excluded one is left out.
CREATE FUNCTION memory.feed_checks()
    RETURNS TABLE (follow_id uuid, kind text, subject text, check_minutes integer, follow_revision bigint,
                   settings_revision bigint)
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT f.follow_id, f.kind, f.subject, coalesce(f.check_minutes, memory.feed_default_check_minutes()), f.revision,
        s.revision
    FROM memory.feed_follows AS f JOIN memory.feed_settings AS s USING (holder)
    WHERE f.holder = public.lina_current_person()
        AND public.lina_current_agent() = ANY (f.agents)
        AND f.removed_at IS NULL AND f.state = 'active'
        AND NOT memory.feed_excluded(CASE WHEN f.kind = 'topic' THEN ARRAY[f.subject_key] END,
                                     CASE WHEN f.kind = 'source' THEN ARRAY[f.subject_key] END)
    ORDER BY f.created_at, f.follow_id;
$$;

-- Re-reads the settings as an agent publishes what a check found, in the transaction that publishes. The shared lock
-- makes it wait for a change in progress and makes a later change wait for the publication. The verdict is allowed,
-- paused, removed, unassigned or excluded. A follow that does not name the agent answers unassigned, whether or not
-- it exists. A settings revision other than the one the check started with tells that the settings changed.
CREATE FUNCTION memory.feed_publish_check(p_follow uuid, p_topics text[], p_sources text[])
    RETURNS TABLE (verdict text, follow_revision bigint, settings_revision bigint)
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    v_agent text := public.lina_current_agent();
    v_person text := public.lina_current_person();
    v_row memory.feed_follows%ROWTYPE;
    v_revision bigint;
BEGIN
    IF v_agent IS NULL OR v_person IS NULL THEN
        RAISE EXCEPTION 'an agent publishes for a person' USING ERRCODE = 'insufficient_privilege';
    END IF;
    SELECT s.revision INTO v_revision FROM memory.feed_settings AS s WHERE s.holder = v_person FOR SHARE;
    -- A statement of its own, so it sees what the lock waited for.
    SELECT * INTO v_row FROM memory.feed_follows AS f
    WHERE f.follow_id = p_follow AND f.holder = v_person AND v_agent = ANY (f.agents);
    RETURN QUERY SELECT
        CASE WHEN v_row.follow_id IS NULL THEN 'unassigned'
             WHEN v_row.removed_at IS NOT NULL THEN 'removed'
             WHEN v_row.state = 'paused' THEN 'paused'
             WHEN memory.feed_excluded(
                     p_topics || CASE WHEN v_row.kind = 'topic' THEN ARRAY[v_row.subject_key] END,
                     p_sources || CASE WHEN v_row.kind = 'source' THEN ARRAY[v_row.subject_key] END) THEN 'excluded'
             ELSE 'allowed' END,
        v_row.revision, coalesce(v_revision, 0);
END $$;

-- Where a contribution comes from, as an exclusion compares it: the address read, the one a redirect led to and the
-- link. NULL until the core has parsed them.
ALTER TABLE memory.feed_contributions ADD COLUMN places text[];
CREATE INDEX feed_contributions_unplaced ON memory.feed_contributions (holder) WHERE places IS NULL;

-- The contributions of the caller whose addresses the core has yet to parse: an agent's own, or outside an agent scope
-- all the person may read. Rows from before this migration are among them. The core fills them in this order, so two
-- that fill at once do not wait for each other.
CREATE FUNCTION memory.feed_unplaced() RETURNS TABLE (contribution_id bigint, addresses text[])
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT f.contribution_id, array_remove(ARRAY[s.origin, r.landed, f.link], NULL)
    FROM memory.feed_contributions AS f
    JOIN memory.sources AS s USING (source_id)
    CROSS JOIN LATERAL talk.web_page_read(s.turn_id, s.message_id, s.source_id) AS r
    WHERE f.places IS NULL AND f.holder = ANY (public.lina_current_holders())
        AND (public.lina_current_agent() IS NULL OR f.agent_id = public.lina_current_agent())
    ORDER BY f.contribution_id;
$$;

CREATE FUNCTION memory.feed_place(p_contribution bigint, p_places text[]) RETURNS void
    LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    UPDATE memory.feed_contributions AS f
    SET places = p_places
    WHERE f.contribution_id = p_contribution AND f.places IS NULL AND f.holder = ANY (public.lina_current_holders())
        AND (public.lina_current_agent() IS NULL OR f.agent_id = public.lina_current_agent());
$$;

-- As in 0413, and it leaves out what a source the person excluded brought, whichever agent proposed it. The rows stay, so
-- undoing the exclusion shows them again. A contribution names no topic, so an excluded topic does not act here.
CREATE OR REPLACE FUNCTION memory.feed_owner_contributions(p_before bigint, p_limit integer)
    RETURNS TABLE (contribution_id bigint, agent_id text, holder text, turn_id uuid, source_id bigint, span_id bigint,
                   passage text, link text, title text, event text, change text, summary text, reason text,
                   event_on date, published_on date, read_at timestamptz, created_at timestamptz)
    LANGUAGE plpgsql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF public.lina_current_agent() IS NOT NULL THEN
        RAISE EXCEPTION 'an agent may not list the contributions of every agent' USING ERRCODE = 'insufficient_privilege';
    END IF;
    RETURN QUERY
    SELECT f.contribution_id, f.agent_id, f.holder, f.turn_id, f.source_id, f.span_id, checked.text, f.link, f.title,
        f.event, f.change, f.summary, f.reason, f.event_on, f.published_on, f.read_at, f.created_at
    FROM memory.feed_contributions AS f
    CROSS JOIN LATERAL memory.read_span(f.span_id) AS checked
    WHERE f.holder = ANY (public.lina_current_holders())
        AND f.withdrawn_at IS NULL
        AND (p_before IS NULL OR f.contribution_id < p_before)
        AND checked.state = 'ok'
        AND NOT memory.feed_excluded(NULL, f.places)
    ORDER BY f.contribution_id DESC
    LIMIT p_limit;
END $$;

REVOKE ALL ON FUNCTION memory.feed_key(text, text), memory.feed_default_check_minutes(), memory.feed_standing(text),
    memory.feed_covers(text, text, text), memory.feed_excluded(text[], text[]),
    memory.feed_covering(text, text, bigint), memory.feed_stopped(text, text, bigint),
    memory.feed_follow_json(memory.feed_follows), memory.feed_feedback_json(memory.feed_feedback, boolean, boolean),
    memory.feed_signal_json(memory.feed_feedback), memory.feed_target_state(text, text), memory.feed_lock(),
    memory.feed_replay(text, uuid, jsonb), memory.feed_finish(text, uuid, jsonb, jsonb, boolean),
    memory.feed_follow_add(uuid, text, text, text, text[], integer, text[]),
    memory.feed_follow_change(uuid, uuid, bigint, text, text[], boolean, integer, text[]),
    memory.feed_feedback_add(uuid, text, text, text, text), memory.feed_feedback_undo(uuid, bigint),
    memory.feed_settings_read(), memory.feed_item_states(text[]), memory.feed_checks(),
    memory.feed_publish_check(uuid, text[], text[]), memory.feed_unplaced(),
    memory.feed_place(bigint, text[]) FROM PUBLIC, lina_app;
GRANT EXECUTE ON FUNCTION memory.feed_excluded(text[], text[]),
    memory.feed_follow_add(uuid, text, text, text, text[], integer, text[]),
    memory.feed_follow_change(uuid, uuid, bigint, text, text[], boolean, integer, text[]),
    memory.feed_feedback_add(uuid, text, text, text, text), memory.feed_feedback_undo(uuid, bigint),
    memory.feed_settings_read(), memory.feed_item_states(text[]), memory.feed_checks(),
    memory.feed_publish_check(uuid, text[], text[]), memory.feed_unplaced(),
    memory.feed_place(bigint, text[]) TO lina_app;
