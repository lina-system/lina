-- What a store below 0461 holds of affection, friendships, tastes and whereabouts. All of it is invented.
SET lina.agent_id = 'alpha';
INSERT INTO world.agents (agent_id, model, display_name) VALUES ('alpha','test-model','Alpha'),('beta','test-model','Beta');
INSERT INTO talk.messages (agent_id, uid, source, role, speaker, content, content_sha256) VALUES
 ('alpha','alpha:said','agent','user','owner','You are often at the lantern cafe.','x'),
 ('alpha','alpha:cited','agent','assistant','agent','I like quiet jazz.','x'),
 ('alpha','alpha:gone','agent','user','owner','You sit at the old mill.','x'),
 ('alpha','alpha:thanks','agent','user','owner','Thank you, that helped.','x');
INSERT INTO talk.messages (agent_id, uid, source, content_sha256) VALUES ('alpha','j1','heart','x'),('alpha','j2','heart','x'),('alpha','t1','agent','x');
SELECT world.set_enabled(true,'2026-12-01T00:00:00Z');
INSERT INTO world.tastes (agent_id,target_kind,label,valence,strength,status,origin) VALUES ('alpha','method','grid sorting','like',0.4,'active','outcome'),('alpha','whereabouts','the pier','like',0.4,'active','outcome');
INSERT INTO world.taste_evidence (agent_id,taste_id,journal_uid,message_uids,observed_on,route,sign,weight,note) SELECT 'alpha',id,'j1',ARRAY['t1'],CURRENT_DATE,'outcome',1,0.15,'legacy' FROM world.tastes;
INSERT INTO world.taste_events (agent_id,taste_id,reason,changed_by,to_strength) SELECT 'alpha',id,'created','review',0.4 FROM world.tastes;
SELECT v.* FROM talk.messages m, (VALUES (date '2026-12-01'),('2026-12-02'),('2026-12-03')) s(day), LATERAL world.record_taste_evidence('taste','media','quiet jazz','like',1::smallint,'conversation:'||day,'conversation',day,'agent_reaction','line of '||day,m.message_id||':'||m.xmin,m.message_id,NULL,NULL,NULL,'real',false,'{}',NULL,'{}','I like quiet jazz.',NULL) v WHERE m.uid='alpha:cited';
SELECT v.* FROM (VALUES (date '2026-12-01'),('2026-12-02')) s(day), LATERAL world.record_taste_evidence('whereabouts','whereabouts','harbor library','like',1::smallint,'conversation:'||day,'conversation',day,'agent_reaction','lib '||day,'1',NULL,NULL,NULL,NULL,'real',false,'{taste:3}','mornings','{Monday}','Was there.',NULL) v;
SELECT world.state_whereabouts('lantern cafe','evenings','{Friday}','2026-12-04','msg:alpha:said',m.message_id||':'||m.xmin,m.message_id,'often at the lantern cafe',NULL) FROM talk.messages m WHERE uid='alpha:said';
SELECT world.state_whereabouts('old mill',NULL,'{}','2026-12-04','msg:alpha:gone',m.message_id||':'||m.xmin,m.message_id,'sits at the old mill',NULL) FROM talk.messages m WHERE uid='alpha:gone';
DELETE FROM world.taste_evidence e USING world.tastes t WHERE t.id=e.taste_id AND t.label='old mill';
DELETE FROM world.tastes WHERE label='old mill';
SELECT world.record_private_exchange(NULL,'00000000-0000-0000-0000-000000000003','2026-12-03T09:00:00Z',ARRAY['alpha','beta'],'tea',NULL,'Had tea.','{"summary":"Had tea."}','{}','external','{"alpha":"Tea with beta.","beta":"Tea with alpha."}','[{"agent_id":"alpha","peer_agent_id":"beta","effect":"closer","note":"Kind."},{"agent_id":"beta","peer_agent_id":"alpha","effect":"neutral","note":"Quiet."}]');
SELECT v.* FROM world.observations o, LATERAL world.record_taste_evidence('taste','place','tea house','like',1::smallint,'world:3','world_event','2026-12-03','agent_reaction','obs:3','1',NULL,NULL,o.event_id,o.observation_id,'world',false,'{}',NULL,'{}','Warm.',NULL,true,'company') v WHERE o.agent_id='alpha';
SELECT r.* FROM talk.messages m, (SELECT kind, source_origin FROM world.bond_kinds WHERE direction='up' AND initial_mood IS NOT NULL ORDER BY kind LIMIT 1) k, LATERAL world.bond_apply_event('owner',k.kind,k.source_origin,'ep1','2026-12-04','2026-12-04T10:00:00Z',m.message_id,m.message_id||':'||m.xmin,NULL,NULL,NULL,'Thank you, that helped',NULL,false,false,NULL) r WHERE m.uid='alpha:thanks';
INSERT INTO world.taste_voice_measurements (agent_id, turn_id, task_kind, length, steps) VALUES ('alpha','turn','editing',120,ARRAY['tests']);
SET lina.agent_id = 'beta';
SELECT * FROM world.record_taste_evidence('taste','topic','tide tables','like',1::smallint,'conversation:b','conversation','2026-12-01','agent_reaction','b1','1',NULL,NULL,NULL,NULL,'real',false,'{}',NULL,'{}',NULL,NULL);
RESET lina.agent_id;
