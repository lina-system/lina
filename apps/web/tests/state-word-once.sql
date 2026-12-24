-- lina-app#395: a goal that waits on the person's decision, for the agent `mock` that scripts/mock-core.sh adds.
WITH c AS (
  INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
  VALUES (gen_random_uuid(), 'mock', 'goal', 'You are mock.')
  RETURNING conversation_id
)
INSERT INTO goals.goals (goal_id, agent, conversation_id, title, direction, line, wake_tries)
SELECT gen_random_uuid(), 'mock', conversation_id, '모임 날짜 정하기', '모임 날짜가 정해짐', '', 0 FROM c;

INSERT INTO goals.todos (todo_id, keeper, goal_id, what, why, recommend, material, options, judgement, opened_by)
SELECT gen_random_uuid(), 'mock', goal_id, '언제가 좋아요?', '초대장이 기다립니다', '금요일', '', '{금요일,토요일}', false, 'agent'
FROM goals.goals WHERE title = '모임 날짜 정하기';
