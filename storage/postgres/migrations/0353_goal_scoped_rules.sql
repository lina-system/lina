-- Goal-scoped standing rules (lina#1760):
-- - restrict visibility and receipt recording of `goal:<id>` rules to that goal's current keeper, turns, and runs
-- - end active goal rules when the goal ends and restore only those rules if the goal reopens
-- - let goal handoffs proceed when non-transfer conduct rules exist while keeping transfer/disclosure/unclear holds

ALTER TABLE memory.standing_rules
    ADD COLUMN ended_with_goal boolean NOT NULL DEFAULT false;

CREATE OR REPLACE FUNCTION memory.clear_rule_feedback() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    NEW.reason := '';
    NEW.correction_id := NULL;
    NEW.outcome := 'pending';
    NEW.evidence := '';
    NEW.ineffective := 0;
    NEW.ended_with_goal := false;
    RETURN NEW;
END $$;

-- Backfill rules belonging to goals that already ended before this migration.
UPDATE memory.standing_rules r
SET status = 'ended', ended_with_goal = true
FROM goals.goals g
WHERE r.status = 'active'
  AND r.scope = 'place'
  AND r.place_ref = 'goal:' || g.goal_id::text
  AND r.forgotten_at IS NULL
  AND g.state IN ('done', 'stopped');

CREATE FUNCTION goals.goal_rule_visible(p_place_ref text) RETURNS boolean
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp
BEGIN ATOMIC
    SELECT EXISTS (
        SELECT FROM goals.goals g
        WHERE 'goal:' || g.goal_id::text = p_place_ref
          AND g.agent = public.lina_current_agent()
    );
END;
REVOKE ALL ON FUNCTION goals.goal_rule_visible(text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION goals.goal_rule_visible(text) TO lina_app;

CREATE FUNCTION goals.goal_id_of_run(p_run_id uuid) RETURNS uuid
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp
BEGIN ATOMIC
    SELECT t.goal_id
    FROM goals.runs r
    JOIN goals.tasks t USING (task_id)
    JOIN goals.goals g USING (goal_id)
    WHERE r.run_id = p_run_id
      AND g.agent = public.lina_current_agent();
END;
REVOKE ALL ON FUNCTION goals.goal_id_of_run(uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION goals.goal_id_of_run(uuid) TO lina_app;

CREATE FUNCTION goals.goal_id_of_conversation(p_conversation_id uuid) RETURNS uuid
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp
BEGIN ATOMIC
    SELECT g.goal_id
    FROM goals.goals g
    WHERE g.conversation_id = p_conversation_id
      AND g.agent = public.lina_current_agent();
END;
REVOKE ALL ON FUNCTION goals.goal_id_of_conversation(uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION goals.goal_id_of_conversation(uuid) TO lina_app;

ALTER POLICY lina_agent_rows ON memory.standing_rules TO lina_app
    USING (
        ((scope <> 'place' OR place_ref IS NULL OR place_ref NOT LIKE 'goal:%')
            AND (agent_id = 'agent:' || public.lina_current_agent() OR agent_id = '*'))
        OR (scope = 'place' AND place_ref LIKE 'goal:%' AND goals.goal_rule_visible(place_ref))
    )
    WITH CHECK (false);

ALTER POLICY visible_read_items ON memory.reads TO lina_app WITH CHECK (
    (run_id IS NULL OR EXISTS (
        SELECT FROM goals.runs r JOIN goals.tasks t USING (task_id) JOIN goals.goals g USING (goal_id)
        WHERE r.run_id = reads.run_id AND g.agent = public.lina_current_agent()))
    AND (line_id IS NULL OR EXISTS (SELECT FROM memory.lines l WHERE l.line_id = reads.line_id))
    AND (span_id IS NULL OR EXISTS (SELECT FROM memory.spans s WHERE s.span_id = reads.span_id))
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

CREATE OR REPLACE FUNCTION memory.rule_readable(rule uuid, ver integer) RETURNS boolean
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp
BEGIN ATOMIC
    SELECT 'owner' = ANY (public.lina_current_holders())
      AND EXISTS (
        SELECT FROM memory.standing_rules s
        WHERE s.rule_id = rule_readable.rule
          AND s.version = rule_readable.ver
          AND s.kind = 'conduct'
          AND (
              s.scope IN ('all', 'agent')
              OR (s.scope = 'place' AND s.place_ref LIKE 'goal:%' AND goals.goal_rule_visible(s.place_ref))
          )
          AND s.status IN ('active', 'replaced', 'ended')
          AND s.forgotten_at IS NULL
          AND s.holder = 'owner'
          AND (s.agent_id = '*' OR s.agent_id = 'agent:' || public.lina_current_agent())
          AND NOT EXISTS (
              SELECT FROM talk.messages m
              WHERE m.uid = s.source_uid AND m.forgotten_at IS NOT NULL
          )
    );
END;
REVOKE ALL ON FUNCTION memory.rule_readable(uuid, integer) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.rule_readable(uuid, integer) TO lina_app;

CREATE OR REPLACE FUNCTION memory.forget_rule(target_rule uuid, order_message bigint, actor_person text)
    RETURNS text LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    latest record;
BEGIN
    IF NOT memory.forget_check_order(order_message, actor_person) THEN
        RETURN 'unauthorized';
    END IF;
    IF actor_person NOT IN ('owner', 'person:owner') THEN
        RETURN 'unauthorized';
    END IF;

    SELECT r.* INTO latest
    FROM memory.standing_rules AS r
    WHERE r.rule_id = target_rule
        AND (
            ((r.scope <> 'place' OR r.place_ref IS NULL OR r.place_ref NOT LIKE 'goal:%')
                AND (r.agent_id = '*' OR r.agent_id = 'agent:' || public.lina_current_agent()))
            OR (r.scope = 'place' AND r.place_ref LIKE 'goal:%' AND goals.goal_rule_visible(r.place_ref))
        )
    ORDER BY r.version DESC
    LIMIT 1
    FOR UPDATE;
    IF NOT FOUND THEN
        RETURN 'missing';
    END IF;
    IF latest.forgotten_at IS NOT NULL THEN
        RETURN 'already_forgotten';
    END IF;

    INSERT INTO memory.forgotten (kind, target_key, source_message_id, content_sha256, agent_id, person_ref, order_message_id)
    VALUES ('rule', target_rule::text, NULL, NULL, latest.agent_id, actor_person, order_message)
    ON CONFLICT DO NOTHING;

    UPDATE memory.standing_rules
    SET forgotten_at = now()
    WHERE rule_id = latest.rule_id AND version = latest.version;

    RETURN 'forgotten';
END $$;
REVOKE ALL ON FUNCTION memory.forget_rule(uuid, bigint, text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.forget_rule(uuid, bigint, text) TO lina_app;

CREATE FUNCTION memory.end_goal_rules(p_goal_id uuid) RETURNS void
    LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    UPDATE memory.standing_rules
    SET status = 'ended', ended_with_goal = true
    WHERE status = 'active'
      AND scope = 'place'
      AND place_ref = 'goal:' || p_goal_id::text
      AND forgotten_at IS NULL;
$$;
REVOKE ALL ON FUNCTION memory.end_goal_rules(uuid) FROM PUBLIC, lina_app;

CREATE FUNCTION memory.reopen_goal_rules(p_goal_id uuid) RETURNS void
    LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    UPDATE memory.standing_rules r
    SET status = 'active', ended_with_goal = false
    WHERE r.status = 'ended'
      AND r.ended_with_goal
      AND r.scope = 'place'
      AND r.place_ref = 'goal:' || p_goal_id::text
      AND r.forgotten_at IS NULL
      AND NOT EXISTS (
          SELECT FROM memory.standing_rules newer
          WHERE newer.rule_id = r.rule_id AND newer.version > r.version
      );
$$;
REVOKE ALL ON FUNCTION memory.reopen_goal_rules(uuid) FROM PUBLIC, lina_app;

CREATE FUNCTION goals.sync_goal_rules() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF NEW.state IN ('done', 'stopped') AND OLD.state = 'open' THEN
        PERFORM memory.end_goal_rules(NEW.goal_id);
    ELSIF NEW.state = 'open' AND OLD.state IN ('done', 'stopped') THEN
        PERFORM memory.reopen_goal_rules(NEW.goal_id);
    END IF;
    RETURN NEW;
END $$;
REVOKE ALL ON FUNCTION goals.sync_goal_rules() FROM PUBLIC, lina_app;
CREATE TRIGGER sync_goal_rules AFTER UPDATE OF state ON goals.goals
    FOR EACH ROW WHEN (OLD.state IS DISTINCT FROM NEW.state)
    EXECUTE FUNCTION goals.sync_goal_rules();

CREATE OR REPLACE FUNCTION goals.handoff_view(p goals.handoff_requests,
    OUT view_now jsonb, OUT pending text[], OUT versions_now text[], OUT digest bytea)
LANGUAGE plpgsql SET search_path=pg_catalog,pg_temp AS $$
DECLARE instruction text; spec jsonb; fields jsonb; part jsonb; ids bigint[];
    rules jsonb:='[]'; rule record; blocked bigint[]:='{}'; words text[];
    labels text[]:=ARRAY['scope','correction','facts','basis','conditions','next_step']; n integer; entry text;
BEGIN
    SELECT m.native#>>'{input,parts,0,text}' INTO instruction
    FROM talk.handoff_origins(p.sender,ARRAY[p.message_id]) o JOIN talk.messages m ON m.message_id=o.mid
    WHERE o.body_hash=p.instruction_hash;
    IF NOT FOUND OR NOT starts_with(instruction,'Transfer goal ') THEN RETURN; END IF;
    spec:=substr(instruction,length('Transfer goal ')+1)::jsonb;
    fields:=spec->'needs';
    IF (spec->>'goal') IS DISTINCT FROM p.goal_id::text OR (spec->>'to') IS DISTINCT FROM p.recipient
      OR jsonb_array_length(fields) IS DISTINCT FROM 6 OR spec->>'scope' IS DISTINCT FROM 'only listed conclusions' THEN RETURN; END IF;
    LOCK TABLE memory.standing_rules IN SHARE MODE NOWAIT;
    FOR rule IN SELECT r.* FROM memory.standing_rules r
        WHERE r.status='active' AND r.agent_id IN ('*','agent:'||p.sender,'agent:'||p.recipient)
          AND (r.scope IN ('all','agent') OR r.place_ref='goal:'||p.goal_id::text OR r.place_ref LIKE 'source:%')
        ORDER BY r.rule_id,r.version LOOP
        rules:=rules||jsonb_build_array(jsonb_build_array(rule.rule_id,rule.version,rule.statement,rule.scope,rule.place_ref));
        IF rule.statement ~ '^Do not forward line [0-9]{1,18}[.]$' THEN
            blocked:=array_append(blocked,substring(rule.statement from '[0-9]+')::bigint);
        ELSIF rule.kind <> 'conduct'
           OR rule.statement ~* '\m(transfer|handoff|reassign|forward|discuss|consult|confidential|secret|secrets|disclose|leak)\M'
           OR rule.statement ~* 'hand[- ]?(over|off)'
           OR rule.statement ~* 'under certain circumstances'
           OR rule.statement ~* '\m(do not|don''t|never)\s+share\M'
           OR rule.statement ~ '(전달|이관|넘기|논의|협의|상담|상황에 따라|비밀|비공개|기밀)' THEN
            RETURN;
        END IF;
    END LOOP;
    SELECT array_agg(DISTINCT x::bigint ORDER BY x::bigint) INTO ids FROM jsonb_array_elements(fields) f(data),
        LATERAL jsonb_array_elements_text(data) u(x) WHERE NOT x::bigint=ANY(blocked);
    IF ids IS NULL THEN RETURN; END IF;
    PERFORM 1 FROM world.agents WHERE agent_id=p.recipient AND model IS NOT NULL AND deleted_at IS NULL FOR SHARE;
    IF NOT FOUND THEN RETURN; END IF;
    SELECT array_agg(wording ORDER BY pos),array_agg(version ORDER BY pos) INTO words,versions_now
       FROM permissions.handoff_readable(p.sender,ids,p.versions);
    -- A finding needs its evidence. Apply that dependency before checking downstream steps.
    WITH RECURSIVE edges(child,parent) AS (
        SELECT (f.data->>0)::bigint, d.x::bigint FROM jsonb_array_elements(fields) f(data),
            LATERAL jsonb_array_elements_text(f.data) WITH ORDINALITY d(x,pos) WHERE d.pos>1
        UNION SELECT (fields#>>'{2,0}')::bigint,(fields#>>'{3,0}')::bigint
        UNION SELECT (fields#>>'{3,0}')::bigint,(fields#>>'{2,0}')::bigint
    ), hidden(id) AS (
        SELECT x::bigint FROM jsonb_array_elements(fields) f(data),LATERAL jsonb_array_elements_text(f.data) d(x)
            WHERE words[array_position(ids,x::bigint)] IS NULL
        UNION SELECT e.child FROM edges e JOIN hidden h ON h.id=e.parent
    ) SELECT coalesce(array_agg(id),'{}') INTO blocked FROM hidden;
    pending:='{}';
    view_now:='{}';
    FOR n IN 1..6 LOOP
        part:=fields->(n-1);
        IF (part->>0)::bigint=ANY(blocked) THEN
            pending:=array_append(pending,labels[n]);
            entry:='Unconfirmed';
        ELSE
            entry:=words[array_position(ids,(part->>0)::bigint)];
        END IF;
        view_now:=view_now||jsonb_build_object(labels[n],entry);
    END LOOP;
    IF 'scope'=ANY(pending) THEN RETURN; END IF;
    digest:=sha256(convert_to(jsonb_build_array(p.goal_id,p.scope,p.sender,p.recipient,p.message_id,p.recipient_turn,spec,rules,ids,versions_now,view_now,goals.handoff_work(p.goal_id))::text,'UTF8'));
END $$;
