-- lina-app#508: the goal tests/decision-choice.spec.ts reads, for the agent `mock` that scripts/mock-core.sh adds. The
-- goal is done, and its end opened the to-do the way the core does (goal_set.rs ground): one to-do for the agent's
-- decision on the approval floor, once_key `decision:<id>`, options keep and change, a judgement, the decision's why as its reason, and
-- its card in the agent's app conversation.
WITH c AS (
  INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
  VALUES (gen_random_uuid(), 'mock', 'goal', 'You are mock.')
  RETURNING conversation_id
),
g AS (
  INSERT INTO goals.goals (goal_id, agent, conversation_id, title, direction, state, state_at)
  SELECT '50800000-0000-4000-8000-000000000508', 'mock', conversation_id, '가계부 자동 정리', '카드 내역이 매달 가계부에 들어감', 'done', now()
  FROM c
  RETURNING goal_id
),
d AS (
  INSERT INTO goals.decisions (goal_id, agent, sentence, origin, tier, why)
  SELECT goal_id, 'mock', '카드사 두 곳만 연결함', 'agent', 3, '나머지 카드사는 내역을 내려받는 길이 없었어요.' FROM g
  RETURNING decision_id, goal_id
)
INSERT INTO goals.todos (todo_id, keeper, goal_id, what, why, recommend, material, once_key, options, judgement, opened_by)
SELECT '50800000-0000-4000-8000-000000000509', 'mock', goal_id, '카드사 두 곳만 연결함', '나머지 카드사는 내역을 내려받는 길이 없었어요.', 'keep', '', 'decision:' || decision_id, '{keep,change}', true, 'agent'
FROM d;

INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
VALUES (gen_random_uuid(), 'mock', 'app', 'You are mock.')
ON CONFLICT (agent_id, holder) WHERE kind = 'app' DO NOTHING;

INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, role, scope, content, content_sha256, ts, native)
SELECT 'core:mock:50800000000040008000000000000509', 'core', 'mock', conversation_id::text, conversation_id, 'assistant', 'agent', '',
       encode(sha256(convert_to('', 'UTF8')), 'hex'), now(),
       '{"ref": {"kind": "item", "id": "50800000-0000-4000-8000-000000000509"}}'::jsonb
FROM talk.conversations WHERE agent_id = 'mock' AND kind = 'app';
