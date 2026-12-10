-- lina-app#505: the goal tests/goal-rename-origin.spec.ts reads, for the agent `mock` that scripts/mock-core.sh adds,
-- with one decision of each origin. Its open to-do keeps it waiting on the person, so the core never wakes it.
WITH c AS (
  INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
  VALUES (gen_random_uuid(), 'mock', 'goal', 'You are mock.')
  RETURNING conversation_id
)
INSERT INTO goals.goals (goal_id, agent, conversation_id, title, direction, line, wake_tries)
SELECT '50500000-0000-4000-8000-000000000505', 'mock', conversation_id, '저녁 모임 준비', '저녁 모임 자리가 잡힘', '', 0 FROM c;

INSERT INTO goals.decisions (goal_id, agent, sentence, origin)
VALUES
  ('50500000-0000-4000-8000-000000000505', 'mock', '모임은 금요일 저녁에 한다', 'person'),
  ('50500000-0000-4000-8000-000000000505', 'mock', '장소는 회사 근처에서 먼저 찾는다', 'agent'),
  ('50500000-0000-4000-8000-000000000505', 'mock', '예산은 한 사람에 삼만 원으로 잡는다', 'default');

INSERT INTO goals.todos (todo_id, keeper, goal_id, what, why, recommend, material, options, judgement, opened_by)
VALUES (gen_random_uuid(), 'mock', '50500000-0000-4000-8000-000000000505', '몇 시가 좋아요?', '', '', '', '{}', false, 'agent');
