-- Keep unblocked handoff conclusions aligned with saved version positions when
-- a single-line forwarding restriction is added after acceptance (lina#1560).
CREATE OR REPLACE FUNCTION goals.handoff_view(p goals.handoff_requests,
    OUT view_now jsonb, OUT pending text[], OUT versions_now text[], OUT digest bytea)
LANGUAGE plpgsql SET search_path=pg_catalog,pg_temp AS $$
DECLARE instruction text; spec jsonb; fields jsonb; part jsonb; all_ids bigint[]; ids bigint[];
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
        WHERE (r.status='active' OR (r.status='ended' AND r.ended_with_goal
                AND r.place_ref='goal:'||p.goal_id::text AND r.forgotten_at IS NULL
                AND NOT EXISTS (SELECT FROM memory.standing_rules newer
                    WHERE newer.rule_id=r.rule_id AND newer.version>r.version)))
          AND r.agent_id IN ('*','agent:'||p.sender,'agent:'||p.recipient)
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
    SELECT array_agg(DISTINCT x::bigint ORDER BY x::bigint) INTO all_ids FROM jsonb_array_elements(fields) f(data),
        LATERAL jsonb_array_elements_text(data) u(x);
    IF all_ids IS NULL THEN RETURN; END IF;
    IF p.versions IS NOT NULL AND array_dims(p.versions) IS DISTINCT FROM array_dims(all_ids) THEN
        -- Preserve requests accepted before 0369 whose saved versions omitted blocked lines.
        SELECT array_agg(x ORDER BY x) INTO ids FROM unnest(all_ids) u(x) WHERE NOT x=ANY(blocked);
    ELSE
        -- Keep blocked lines as zero placeholders so saved versions stay aligned by position.
        SELECT array_agg(CASE WHEN x=ANY(blocked) THEN 0::bigint ELSE x END ORDER BY x) INTO ids FROM unnest(all_ids) u(x);
    END IF;
    IF ids IS NULL OR NOT EXISTS (SELECT FROM unnest(ids) u(x) WHERE x>0) THEN RETURN; END IF;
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
