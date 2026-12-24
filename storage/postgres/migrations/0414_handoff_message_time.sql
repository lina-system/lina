-- A goal can be handed over again. Since lina#1588 the core stores with each message of the person when it arrived
-- (native.received_at, core/src/talk/input.rs). talk.handoff_origins refused any field it did not know, so it refused
-- every new message, and the request to hand over a goal ended without a review.
-- This restates the function from 0309_goal_handoff.sql with that one field allowed, only as the core writes it: a
-- UTC time in RFC 3339 form. Messages without it stay accepted, and any other field is still refused.
-- Rollback: restore talk.handoff_origins from 0309_goal_handoff.sql.

CREATE OR REPLACE FUNCTION talk.handoff_origins(sender text, mids bigint[])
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
      AND m.native->'owner_device'='true'::jsonb AND (m.native - 'input' - 'owner_device' - 'received_at')='{}'::jsonb
      AND (NOT m.native ? 'received_at' OR m.native->>'received_at'
          ~ '^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}([.]([0-9]{3}|[0-9]{6}|[0-9]{9}))?[+]00:00$')
      AND NOT EXISTS (SELECT FROM talk.messages other WHERE other.turn_id=t.turn_id
          AND other.agent_id=m.agent_id AND other.native ?| ARRAY['pasted','forwarded'])
      AND m.native#>'{input,parts}'=jsonb_build_array(jsonb_build_object('type','text','text',m.native#>>'{input,parts,0,text}'))
      AND strpos(m.content,E'\n\n')>0 AND substr(m.content,strpos(m.content,E'\n\n')+2)=m.native#>>'{input,parts,0,text}'
      AND m.content_sha256=encode(sha256(convert_to(m.content,'UTF8')),'hex');
END $$;
REVOKE ALL ON FUNCTION talk.handoff_origins(text,bigint[]) FROM PUBLIC,lina_app;
