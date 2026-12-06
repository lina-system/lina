-- lina-app#388: the goal tests/goal-limit.spec.ts reads, for the agent `mock` that scripts/mock-core.sh adds. It has
-- used its 60 wakes, so the next pass stops it and raises one to-do with its card in the agent's chat.
WITH c AS (
  INSERT INTO memory.conversations (conversation_id, agent_id, kind, system_prompt)
  VALUES (gen_random_uuid(), 'mock', 'goal', 'You are mock.')
  RETURNING conversation_id
)
INSERT INTO work.goals (goal_id, agent, conversation_id, title, direction, wakes)
SELECT gen_random_uuid(), 'mock', conversation_id, '가계부 자동 정리', '카드 내역이 매달 가계부에 들어감', 60
FROM c;
