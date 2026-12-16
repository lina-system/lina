-- The recipient reviews the goal's current outputs and pending schedules, not only the requested conclusions.
-- The digest binds an acceptance to this state, so a file or schedule that changes during review voids it.
-- A removed name can be reused with revision 1, so the routine's ID tells a replacement apart.
CREATE FUNCTION goals.handoff_work(gid uuid) RETURNS jsonb
LANGUAGE sql STABLE SET search_path=pg_catalog,pg_temp AS $$
    SELECT jsonb_build_object(
        'outputs', coalesce((SELECT jsonb_agg(jsonb_build_object('task',t.title,'run',r.attempt,'status',r.state,
                'verified_by',r.verified_by,'files',(SELECT coalesce(jsonb_agg(jsonb_build_object('name',a.name,
                    'sha256',encode(a.sha256,'hex'),'bytes',a.bytes,
                    'accepted',a.accepted_at IS NOT NULL) ORDER BY a.name),'[]')
                FROM goals.artifacts a WHERE a.run_id=r.run_id AND a.name<>'RESULT.md')) ORDER BY t.n,r.attempt)
            FROM goals.tasks t JOIN goals.runs r USING(task_id) WHERE t.goal_id=gid),'[]'),
        'schedules', coalesce((SELECT jsonb_agg(jsonb_build_object('id',s.routine_id,'name',s.name,'cron',s.cron,'zone',s.zone,
                'next_due',s.next_due,'revision',s.routine_revision) ORDER BY s.name)
            FROM goals.goals g JOIN public.routines s ON s.keeper=g.agent AND s.conversation_id=g.conversation_id
            WHERE g.goal_id=gid AND s.state='on' AND s.job IS NULL),'[]'))
$$;
REVOKE ALL ON FUNCTION goals.handoff_work(uuid) FROM PUBLIC,lina_app;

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
        ELSE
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

CREATE OR REPLACE FUNCTION goals.bound_display(rid uuid, new_conv uuid DEFAULT NULL)
RETURNS jsonb LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
DECLARE p goals.handoff_requests; g goals.goals; answer bigint;
    view_now jsonb; pending text[]; versions_now text[]; digest bytea;
BEGIN
    SELECT * INTO p FROM goals.handoff_requests WHERE recipient_turn=rid AND recipient=public.lina_current_agent();
    IF NOT FOUND THEN RETURN NULL; END IF;
    SELECT a.* INTO g FROM goals.goals a JOIN goals.transfer_scopes s USING(goal_id)
      WHERE a.goal_id=p.goal_id AND s.scope=p.scope AND a.state='open' AND a.agent=p.sender FOR UPDATE OF a,s;
    IF NOT FOUND OR EXISTS(SELECT FROM goals.handoff_requests r WHERE r.goal_id=p.goal_id AND r.message_id>p.message_id)
      OR EXISTS(SELECT FROM goals.handoff_receipts WHERE recipient_turn=rid) THEN RETURN NULL; END IF;
    -- A correction can finish in the goal conversation without updating the goal row.
    IF EXISTS (SELECT FROM talk.messages m WHERE m.agent_id=p.sender AND m.message_id>p.message_id
        AND m.speaker='owner' AND m.role='user' AND (m.conversation_id=g.conversation_id::text
            OR m.native#>>'{ref,id}'=g.goal_id::text)) THEN RETURN NULL; END IF;
    PERFORM 1 FROM talk.turns t JOIN talk.messages m USING(turn_id,agent_id)
      WHERE t.turn_id=rid AND t.agent_id=p.recipient AND t.state=CASE WHEN new_conv IS NULL THEN 'running' ELSE 'complete' END
        AND m.speaker='gateway' AND m.native->'review'='true'::jsonb AND m.forgotten_at IS NULL FOR SHARE OF t,m;
    IF NOT FOUND THEN RETURN NULL; END IF;
    SELECT * INTO view_now,pending,versions_now,digest FROM goals.handoff_view(p);
    IF digest IS NULL THEN RETURN NULL; END IF;
    IF new_conv IS NULL THEN
        IF p.display IS NOT NULL THEN RETURN NULL; END IF;
        p.display:=gen_random_uuid();
        UPDATE goals.handoff_requests SET display=p.display,versions=versions_now,fingerprint=digest WHERE recipient_turn=rid;
        RETURN jsonb_build_object('items',view_now,'work',goals.handoff_work(p.goal_id),'accept','I accept responsibility for this scope and its outstanding conditions. '||p.display::text);
    END IF;
    IF p.display IS NULL OR p.versions IS DISTINCT FROM versions_now OR p.fingerprint IS DISTINCT FROM digest THEN RETURN NULL; END IF;
    SELECT m.message_id INTO answer FROM talk.messages m WHERE m.turn_id=rid AND m.agent_id=p.recipient AND m.role='assistant'
      AND m.source='agent' AND m.speaker='agent' AND m.forgotten_at IS NULL AND m.tool_calls IS NULL
      AND m.content='I accept responsibility for this scope and its outstanding conditions. '||p.display::text
      AND m.content_sha256=encode(sha256(convert_to(m.content,'UTF8')),'hex')
      AND NOT EXISTS(SELECT FROM talk.messages other WHERE other.turn_id=rid AND other.message_id<>m.message_id AND other.role='assistant') FOR SHARE;
    IF NOT FOUND OR NOT EXISTS(SELECT FROM talk.conversations WHERE conversation_id=new_conv AND agent_id=p.recipient AND kind='goal') THEN RETURN NULL; END IF;
    PERFORM 1 FROM talk.conversations WHERE conversation_id=g.conversation_id FOR UPDATE NOWAIT;
    IF NOT FOUND OR EXISTS(SELECT FROM talk.turns WHERE conversation_id=g.conversation_id AND state IN ('queued','running')) THEN RETURN NULL; END IF;
    UPDATE goals.goals SET agent=p.recipient,conversation_id=new_conv,changed_at=clock_timestamp(),wake_tries=0 WHERE goal_id=p.goal_id;
    INSERT INTO goals.handoff_receipts VALUES(p.goal_id,p.scope,rid,p.display,g.conversation_id,new_conv,answer,
        ARRAY(SELECT x FROM unnest(pending) u(x) ORDER BY x));
    INSERT INTO public.events(source,kind,id) VALUES('goals','goal',p.goal_id);
    RETURN 'true'::jsonb;
EXCEPTION WHEN lock_not_available THEN RETURN NULL;
END $$;
