CREATE FUNCTION talk.handoff_origins(sender text, mids bigint[])
RETURNS TABLE(mid bigint, body_hash bytea, stamp bytea)
LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM m.message_id FROM talk.messages m JOIN talk.turns t USING(turn_id,agent_id)
        JOIN talk.conversations c ON c.conversation_id=t.conversation_id AND c.agent_id=t.agent_id
        WHERE m.message_id=ANY(mids) AND m.agent_id=$1
        ORDER BY m.message_id FOR SHARE OF m,t,c;
    RETURN QUERY
    SELECT m.message_id, sha256(convert_to(m.native#>>'{input,parts,0,text}','UTF8')),
           sha256(convert_to(jsonb_build_array(m.uid,m.message_id,t.turn_id,c.conversation_id,
                m.agent_id,m.content_sha256,m.native,m.speaker_ref)::text,'UTF8'))
    FROM talk.messages m JOIN talk.turns t USING(turn_id,agent_id)
    JOIN talk.conversations c ON c.conversation_id=t.conversation_id AND c.agent_id=t.agent_id
    WHERE m.message_id=ANY(mids) AND m.agent_id=$1 AND c.kind='app' AND t.state='complete'
      AND m.conversation_id=t.conversation_id::text AND m.forgotten_at IS NULL
      AND m.source='agent' AND m.role='user' AND m.speaker='owner' AND m.grade='owner'
      AND m.native->'owner_device'='true'::jsonb AND (m.native - 'input' - 'owner_device')='{}'::jsonb
      AND NOT EXISTS (SELECT FROM talk.messages other WHERE other.turn_id=t.turn_id
          AND other.agent_id=m.agent_id AND other.native ?| ARRAY['pasted','forwarded'])
      AND m.native#>'{input,parts}'=jsonb_build_array(jsonb_build_object('type','text','text',m.native#>>'{input,parts,0,text}'))
      AND strpos(m.content,E'\n\n')>0 AND substr(m.content,strpos(m.content,E'\n\n')+2)=m.native#>>'{input,parts,0,text}'
      AND m.content_sha256=encode(sha256(convert_to(m.content,'UTF8')),'hex');
END $$;
REVOKE ALL ON FUNCTION talk.handoff_origins(text,bigint[]) FROM PUBLIC,lina_app;

CREATE FUNCTION memory.handoff_conclusions(sender text, ids bigint[])
RETURNS TABLE(id bigint, words text, digest text)
LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $$
DECLARE mids bigint[]; origins bigint[]; bodies bytea[]; stamps bytea[];
BEGIN
    SELECT array_agg(DISTINCT s.message_id ORDER BY s.message_id) INTO mids
    FROM memory.lines l JOIN memory.line_sources s USING(line_id)
    WHERE l.line_id=ANY(ids) AND l.agent_id='*' AND l.state='current' AND s.span_id IS NULL;
    SELECT array_agg(mid ORDER BY mid),array_agg(body_hash ORDER BY mid),array_agg(stamp ORDER BY mid)
        INTO origins,bodies,stamps FROM talk.handoff_origins(sender,mids);
    -- The parent row lock also serializes new source and history links through their foreign keys.
    SELECT array_agg(locked.line_id) INTO ids FROM (
        SELECT l.line_id FROM memory.lines l WHERE l.line_id=ANY(ids) AND l.agent_id='*'
        ORDER BY l.line_id FOR UPDATE
    ) locked;
    PERFORM s.line_id FROM memory.line_sources s WHERE s.line_id=ANY(ids) ORDER BY s.line_id,s.message_id,s.span_id FOR SHARE;
    PERFORM s.line_id FROM memory.line_channel_sources s WHERE s.line_id=ANY(ids) ORDER BY s.line_id,s.message_id FOR SHARE;
    PERFORM e.line_id FROM memory.line_events e WHERE e.line_id=ANY(ids) ORDER BY e.line_id,e.event_id FOR SHARE;
    PERFORM p.slug FROM memory.pages p JOIN memory.lines l ON p.slug=l.page_slug
        WHERE l.line_id=ANY(ids) AND l.agent_id='*' ORDER BY p.slug FOR SHARE OF p;
    RETURN QUERY
    SELECT l.line_id,l.text,encode(sha256(convert_to(jsonb_build_array(sender,public.lina_current_agent(),
        l.line_id,l.page_slug,l.grade,l.at,l.text,l.subject_key,s.message_id,s.seen,e.event_id,
        encode(o.stamp,'hex'))::text,'UTF8')),'hex')
    FROM memory.lines l JOIN memory.pages p ON p.slug=l.page_slug
    JOIN memory.line_sources s ON s.line_id=l.line_id JOIN memory.line_events e ON e.line_id=l.line_id
    JOIN unnest(origins,bodies,stamps) o(mid,body_hash,stamp) ON o.mid=s.message_id
    WHERE l.line_id=ANY(ids) AND l.agent_id='*' AND p.agent_id='*' AND p.type='person' AND p.person='owner'
      AND l.state='current' AND l.grade='agent' AND l.confirmed_by IS NULL AND l.confirmed_by_channel IS NULL
      AND l.who IS NULL AND memory.line_readable(l.line_id) AND btrim(l.text)<>''
      AND s.agent_id='*' AND s.span_id IS NULL AND sha256(convert_to(l.text,'UTF8'))=o.body_hash
      AND e.kind='added' AND e.sources=ARRAY[s.message_id] AND e.channel_source IS NULL AND e.after=l.text
      AND (SELECT count(*) FROM memory.line_events h WHERE h.line_id=l.line_id)=1
      AND (SELECT count(*) FROM memory.line_sources x WHERE x.line_id=l.line_id)=1
      AND NOT EXISTS (SELECT FROM memory.line_channel_sources x WHERE x.line_id=l.line_id);
END $$;
REVOKE ALL ON FUNCTION memory.handoff_conclusions(text,bigint[]) FROM PUBLIC,lina_app;

-- The caller must still enforce the task's purpose, recipient boundary and any forwarding restrictions.
CREATE FUNCTION permissions.handoff_readable(sender text, ids bigint[], expected text[])
RETURNS TABLE(pos integer, wording text, version text)
LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $$
DECLARE wanted bigint[];
BEGIN
    IF current_setting('transaction_isolation')='read committed' AND sender<>public.lina_current_agent()
       AND (expected IS NULL OR array_dims(expected)=array_dims(ids)) AND array_lower(ids,1)=1 AND array_ndims(ids)=1 THEN
        SELECT array_agg(x ORDER BY x) INTO wanted FROM unnest(ids) WITH ORDINALITY u(x,i)
        WHERE x>0 AND (expected IS NULL OR expected[i] IS NOT NULL);
    END IF;
    RETURN QUERY
    SELECT u.i::integer,c.words,c.digest FROM unnest(ids) WITH ORDINALITY u(x,i)
    LEFT JOIN memory.handoff_conclusions(sender,wanted) c ON c.id=u.x AND (expected IS NULL OR c.digest=expected[u.i])
    ORDER BY u.i;
END $$;
REVOKE ALL ON FUNCTION permissions.handoff_readable(text,bigint[],text[]) FROM PUBLIC,lina_app;

CREATE TABLE goals.transfer_scopes (
    goal_id uuid PRIMARY KEY,
    scope uuid NOT NULL DEFAULT gen_random_uuid()
);
INSERT INTO goals.transfer_scopes(goal_id) SELECT goal_id FROM goals.goals;
CREATE FUNCTION goals.advance_scope() RETURNS trigger LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
BEGIN
    INSERT INTO goals.transfer_scopes(goal_id) VALUES(NEW.goal_id)
    ON CONFLICT(goal_id) DO UPDATE SET scope=excluded.scope;
    RETURN NEW;
END $$;
REVOKE ALL ON FUNCTION goals.advance_scope() FROM PUBLIC,lina_app;
CREATE TRIGGER transfer_scope AFTER INSERT OR UPDATE ON goals.goals FOR EACH ROW EXECUTE FUNCTION goals.advance_scope();
CREATE TABLE goals.handoff_requests (
    recipient_turn uuid PRIMARY KEY, goal_id uuid NOT NULL, scope uuid NOT NULL,
    sender text NOT NULL, recipient text NOT NULL, message_id bigint UNIQUE NOT NULL,
    instruction_hash bytea NOT NULL, display uuid, versions text[], fingerprint bytea,
    UNIQUE(goal_id,scope,message_id)
);
CREATE TABLE goals.handoff_receipts (
    goal_id uuid NOT NULL, scope uuid NOT NULL, recipient_turn uuid PRIMARY KEY,
    display uuid UNIQUE NOT NULL, old_conversation uuid NOT NULL, new_conversation uuid UNIQUE NOT NULL,
    response_id bigint UNIQUE NOT NULL, outstanding text[] NOT NULL, UNIQUE(goal_id,scope)
);
ALTER TABLE goals.handoff_requests ENABLE ROW LEVEL SECURITY;
ALTER TABLE goals.handoff_receipts ENABLE ROW LEVEL SECURITY;
ALTER TABLE goals.transfer_scopes ENABLE ROW LEVEL SECURITY;
REVOKE ALL ON goals.handoff_requests,goals.handoff_receipts,goals.transfer_scopes FROM PUBLIC,lina_app;

CREATE FUNCTION goals.request_change(mid bigint, gid uuid, recipient_id text, rid uuid, instruction text)
RETURNS boolean LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
DECLARE origin text:=public.lina_current_agent(); v uuid;
BEGIN
    IF origin=recipient_id OR NOT EXISTS(SELECT FROM world.agents WHERE agent_id=recipient_id AND model IS NOT NULL AND deleted_at IS NULL) THEN RETURN false; END IF;
    SELECT s.scope INTO v FROM goals.goals g JOIN goals.transfer_scopes s USING(goal_id)
    WHERE g.goal_id=gid AND g.agent=origin AND g.state='open' FOR UPDATE OF g,s;
    IF NOT FOUND THEN RETURN false; END IF;
    IF NOT EXISTS(SELECT FROM talk.handoff_origins(origin,ARRAY[mid]) o WHERE o.body_hash=sha256(convert_to(instruction,'UTF8'))) THEN RETURN false; END IF;
    INSERT INTO goals.handoff_requests(recipient_turn,goal_id,scope,sender,recipient,message_id,instruction_hash)
    VALUES(rid,gid,v,origin,recipient_id,mid,sha256(convert_to(instruction,'UTF8'))) ON CONFLICT DO NOTHING;
    RETURN FOUND;
END $$;

CREATE FUNCTION goals.handoff_view(p goals.handoff_requests,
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
    digest:=sha256(convert_to(jsonb_build_array(p.goal_id,p.scope,p.sender,p.recipient,p.message_id,p.recipient_turn,spec,rules,ids,versions_now,view_now)::text,'UTF8'));
END $$;
REVOKE ALL ON FUNCTION goals.handoff_view(goals.handoff_requests) FROM PUBLIC,lina_app;

CREATE FUNCTION goals.bound_display(rid uuid, new_conv uuid DEFAULT NULL)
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
        RETURN jsonb_build_object('items',view_now,'accept','I accept responsibility for this scope and its outstanding conditions. '||p.display::text);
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
REVOKE ALL ON FUNCTION goals.request_change(bigint,uuid,text,uuid,text),goals.bound_display(uuid,uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION goals.request_change(bigint,uuid,text,uuid,text),goals.bound_display(uuid,uuid) TO lina_app;

CREATE FUNCTION goals.current_handoff(conv uuid) RETURNS jsonb
LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
DECLARE p goals.handoff_requests; v record;
BEGIN
    SELECT req.* INTO p FROM goals.goals g JOIN goals.handoff_receipts r
        ON r.goal_id=g.goal_id AND r.new_conversation=g.conversation_id
        JOIN goals.handoff_requests req USING(recipient_turn)
    WHERE g.conversation_id=conv AND g.agent=public.lina_current_agent() AND g.agent=req.recipient;
    IF NOT FOUND THEN RETURN NULL; END IF;
    BEGIN
        SELECT * INTO v FROM goals.handoff_view(p);
        IF v.digest IS NOT NULL THEN
            RETURN jsonb_build_object('items',v.view_now,'pending',ARRAY(SELECT x FROM unnest(v.pending) u(x) ORDER BY x));
        END IF;
    EXCEPTION WHEN lock_not_available THEN
        RETURN jsonb_build_object('pending',ARRAY['handoff review']);
    END;
    RETURN jsonb_build_object('pending',ARRAY['handoff review']);
END $$;
REVOKE ALL ON FUNCTION goals.current_handoff(uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION goals.current_handoff(uuid) TO lina_app;

-- Only the current keeper receives the receipt. Prior turns contribute totals without exposing their IDs.
CREATE FUNCTION goals.goal_receipts(ids uuid[]) RETURNS TABLE(
    goal_id uuid, receipt json, report_tokens text, report_cost text, unknown_tokens bigint, unknown_cost bigint)
LANGUAGE sql STABLE SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
    WITH selected AS (
        SELECT g.goal_id, g.agent, g.conversation_id, g.final_turn FROM goals.goals g
        WHERE g.goal_id = ANY(ids) AND g.agent = public.lina_current_agent()
    ), sessions AS (
        SELECT goal_id, agent, conversation_id, true AS current_session FROM selected
        UNION ALL
        SELECT g.goal_id, p.sender, r.old_conversation, false
        FROM selected g JOIN goals.handoff_receipts r USING (goal_id)
        JOIN goals.handoff_requests p ON p.recipient_turn = r.recipient_turn AND p.goal_id = g.goal_id
        WHERE r.old_conversation <> g.conversation_id
    ), calls AS (
        SELECT g.goal_id, r.run_id AS session_id, c.call_id, c.usage, c.failed,
            false AS is_turn, NULL::jsonb AS turn_usage
        FROM selected g JOIN goals.tasks t USING (goal_id) JOIN goals.runs r USING (task_id)
        LEFT JOIN public.model_calls c ON c.run_id = r.run_id AND EXISTS (
            SELECT FROM sessions s WHERE s.goal_id = g.goal_id AND s.agent = c.agent_id)
        UNION ALL
        SELECT s.goal_id, CASE WHEN s.current_session THEN t.turn_id END, c.call_id, c.usage, c.failed,
            true, t.usage
        FROM sessions s JOIN talk.turns t ON t.conversation_id = s.conversation_id AND t.agent_id = s.agent
        LEFT JOIN public.model_calls c ON c.turn_id = t.turn_id AND c.agent_id = s.agent
    ), report_calls AS (
        -- Only the final report falls back to turn usage when no call was recorded.
        SELECT goal_id, CASE WHEN call_id IS NULL THEN turn_usage ELSE usage END AS usage
        FROM calls JOIN selected USING (goal_id)
        WHERE final_turn IS NOT NULL AND (is_turn OR call_id IS NOT NULL)
    ), amounts AS (
        SELECT goal_id,
            CASE WHEN jsonb_typeof(usage->'total_tokens') = 'number' THEN (usage->>'total_tokens')::numeric
                 WHEN jsonb_typeof(usage->'prompt_tokens') = 'number' AND jsonb_typeof(usage->'completion_tokens') = 'number'
                 THEN (usage->>'prompt_tokens')::numeric + (usage->>'completion_tokens')::numeric
                 WHEN jsonb_typeof(usage->'input_tokens') = 'number' AND jsonb_typeof(usage->'output_tokens') = 'number'
                 THEN (usage->>'input_tokens')::numeric + (usage->>'output_tokens')::numeric END AS tokens,
            CASE WHEN jsonb_typeof(usage->'cost') = 'number' THEN (usage->>'cost')::numeric END AS cost
        FROM report_calls
    ), totals AS (
        SELECT goal_id, sum(tokens)::text AS report_tokens, sum(cost)::text AS report_cost,
            count(*) - count(tokens) AS unknown_tokens, count(*) - count(cost) AS unknown_cost
        FROM amounts GROUP BY goal_id
    ), counts AS (
        SELECT goal_id, session_id, call_id, failed, usage -> 'missing_tokens' -> 0 AS missing,
            CASE WHEN jsonb_typeof(usage -> 'cost') = 'number' THEN (usage ->> 'cost')::numeric END AS cost,
            CASE WHEN jsonb_typeof(usage -> 'total_tokens') = 'number' THEN (usage ->> 'total_tokens')::numeric END AS total,
            CASE WHEN jsonb_typeof(usage -> 'prompt_tokens') = 'number' THEN (usage ->> 'prompt_tokens')::numeric END AS prompt,
            CASE WHEN jsonb_typeof(usage -> 'input_tokens') = 'number' THEN (usage ->> 'input_tokens')::numeric END AS input,
            CASE WHEN jsonb_typeof(usage -> 'completion_tokens') = 'number' THEN (usage ->> 'completion_tokens')::numeric
                 WHEN jsonb_typeof(usage -> 'output_tokens') = 'number' THEN (usage ->> 'output_tokens')::numeric END AS output,
            CASE WHEN jsonb_typeof(usage -> 'prompt_cache_hit_tokens') = 'number' THEN (usage ->> 'prompt_cache_hit_tokens')::numeric
                 WHEN jsonb_typeof(usage #> '{prompt_tokens_details,cached_tokens}') = 'number'
                     THEN (usage #>> '{prompt_tokens_details,cached_tokens}')::numeric END AS cache_read,
            CASE WHEN jsonb_typeof(usage #> '{prompt_tokens_details,cache_write_tokens}') = 'number'
                THEN (usage #>> '{prompt_tokens_details,cache_write_tokens}')::numeric END AS cache_write
        FROM calls
    ), measured AS (
        SELECT goal_id, session_id, call_id, failed, cost,
            missing IS NULL AND (total IS NOT NULL OR (coalesce(prompt, input) IS NOT NULL AND output IS NOT NULL)) AS complete,
            coalesce(total, (SELECT sum(n) FROM (VALUES
                (coalesce(prompt, input)), (output),
                (CASE WHEN prompt IS NULL THEN cache_read END),
                (CASE WHEN prompt IS NULL THEN cache_write END)
            ) AS parts(n))) AS tokens
        FROM counts
    ), receipts AS (
        SELECT goal_id, json_build_object(
            'tokens', sum(tokens), 'cost', sum(cost), 'failed_calls', count(*) FILTER (WHERE failed),
            'at_least', count(cost) > 0 AND count(cost) < count(*),
            'missing_price', coalesce(array_agg(DISTINCT session_id ORDER BY session_id)
                FILTER (WHERE session_id IS NOT NULL AND call_id IS NOT NULL AND cost IS NULL), '{}'),
            'missing_tokens', coalesce(array_agg(DISTINCT session_id ORDER BY session_id)
                FILTER (WHERE session_id IS NOT NULL AND NOT failed AND complete IS NOT TRUE), '{}'),
            'missing_sessions', coalesce(array_agg(session_id ORDER BY session_id)
                FILTER (WHERE session_id IS NOT NULL AND call_id IS NULL), '{}')) AS receipt
        FROM selected LEFT JOIN measured USING (goal_id) GROUP BY goal_id
    )
    SELECT goal_id, receipt, report_tokens, report_cost, unknown_tokens, unknown_cost
    FROM receipts LEFT JOIN totals USING (goal_id)
$$;
REVOKE ALL ON FUNCTION goals.goal_receipts(uuid[]) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION goals.goal_receipts(uuid[]) TO lina_app;
