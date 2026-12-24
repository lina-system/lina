-- lina-app#383: the goals tests/stuck-card.spec.ts reads, for the agent `mock` that scripts/mock-core.sh adds.
-- Two goals on their second wake, one with the agent's line and one with none, and a goal that waits on the person's
-- to-do. The core wakes each a third time, and a goal reads stuck while that turn runs: the replies of
-- tests/stuck-card.mock.json are slow.
WITH c AS (
  INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
  SELECT gen_random_uuid(), 'mock', 'goal', 'You are mock.' FROM generate_series(1, 3)
  RETURNING conversation_id
), n AS (
  SELECT conversation_id, row_number() OVER () AS i FROM c
)
INSERT INTO goals.goals (goal_id, agent, conversation_id, title, direction, line, wake_tries)
SELECT gen_random_uuid(), 'mock', conversation_id,
  (ARRAY['가계부 자동 정리', '이름 짓기', '모임 날짜 정하기'])[i],
  (ARRAY['카드 내역이 매달 가계부에 들어감', '가게 이름이 정해짐', '모임 날짜가 정해짐'])[i],
  (ARRAY['은행 파일이 안 열려 다른 내보내기를 찾는 중', '', ''])[i],
  (ARRAY[2, 2, 0])[i]
FROM n;

INSERT INTO goals.todos (todo_id, keeper, goal_id, what, why, recommend, material, options, judgement, opened_by)
SELECT gen_random_uuid(), 'mock', goal_id, '언제가 좋아요?', '', '', '', '{}', false, 'agent'
FROM goals.goals WHERE title = '모임 날짜 정하기';
