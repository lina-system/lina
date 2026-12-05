-- lina-app#511: the goal tests/goal-held.spec.ts reads, for the agent `mock` that scripts/mock-core.sh adds. Five open
-- judgement to-dos, shown to the person, reach the default ceiling: the core reads the new goal, with no task and no
-- wake, not_started.
INSERT INTO work.todos (todo_id, keeper, goal_id, what, why, recommend, material, options, judgement, opened_by, shown_at)
SELECT gen_random_uuid(), 'mock', NULL, what, '', '', '', '{}', true, 'agent', now()
FROM unnest(ARRAY['어느 은행 계좌로 받을까요?', '견적은 어느 쪽으로 할까요?', '발표 날짜를 정해 주세요', '사진은 몇 장 넣을까요?', '모임 장소를 골라 주세요']) AS what;

WITH c AS (
  INSERT INTO memory.conversations (conversation_id, agent_id, kind, system_prompt)
  VALUES (gen_random_uuid(), 'mock', 'goal', 'You are mock.')
  RETURNING conversation_id
)
INSERT INTO work.goals (goal_id, agent, conversation_id, title, direction, line, wake_tries)
SELECT '51100000-0000-4000-8000-000000000511', 'mock', conversation_id, '환불 문의 답장 정리', '밀린 환불 문의에 모두 답함', '', 0 FROM c;
