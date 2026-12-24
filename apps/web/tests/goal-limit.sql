WITH c AS (
  INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
  VALUES (gen_random_uuid(), 'mock', 'goal', 'You are mock.')
  RETURNING conversation_id
), g AS (
  INSERT INTO goals.goals (goal_id, agent, conversation_id, title, direction, wakes, state, state_why, state_at)
  SELECT gen_random_uuid(), 'mock', conversation_id, '가계부 자동 정리', '카드 내역이 매달 가계부에 들어감', 60, 'stopped', 'wakes', now() - interval '2 days'
  FROM c RETURNING goal_id
)
INSERT INTO goals.todos (todo_id, keeper, goal_id, what, why, recommend, material, once_key, options, judgement, opened_by)
SELECT '57700000-0000-4000-8000-000000000001', 'mock', goal_id, 'stopped', 'wakes', 'continue', '', 'limit:' || goal_id, '{continue,stop}', false, 'agent'
FROM g;

INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
VALUES (gen_random_uuid(), 'mock', 'app', 'You are mock.')
ON CONFLICT (agent_id, holder) WHERE kind = 'app' DO NOTHING;

INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, role, scope, content, content_sha256, ts, native)
SELECT 'core:mock:57700000000040008000000000000001', 'core', 'mock', conversation_id::text, conversation_id, 'assistant', 'agent', '',
       encode(sha256(convert_to('', 'UTF8')), 'hex'), now(),
       '{"ref": {"kind": "item", "id": "57700000-0000-4000-8000-000000000001"}}'::jsonb
FROM talk.conversations WHERE agent_id = 'mock' AND kind = 'app';
