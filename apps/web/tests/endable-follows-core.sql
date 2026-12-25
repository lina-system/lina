-- lina-app#509: the to-dos tests/endable-follows-core.spec.ts reads, for the agent `mock` that scripts/mock-core.sh adds.
-- One open row of each kind (the person's own, an agent's with nothing to decide, a question with choices, and the to-do
-- a finished goal left behind) and three ended ones: one the person ticked, two the agent ended on the person's word.
-- The open goal's question keeps it waiting on the person, so the core never wakes it.
WITH c AS (
  INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
  VALUES (gen_random_uuid(), 'mock', 'goal', 'You are mock.'), (gen_random_uuid(), 'mock', 'goal', 'You are mock.')
  RETURNING conversation_id
), numbered AS (
  SELECT conversation_id, row_number() OVER () AS n FROM c
)
INSERT INTO goals.goals (goal_id, agent, conversation_id, title, direction, line, wake_tries, state)
SELECT CASE n WHEN 1 THEN '50900000-0000-4000-8000-000000000001'::uuid ELSE '50900000-0000-4000-8000-000000000002'::uuid END,
       'mock', conversation_id,
       CASE n WHEN 1 THEN '저녁 모임 준비' ELSE '여름 사진 앨범' END,
       CASE n WHEN 1 THEN '저녁 모임 자리가 잡힘' ELSE '앨범이 공유됨' END,
       '', 0,
       CASE n WHEN 1 THEN 'open' ELSE 'done' END
FROM numbered;

INSERT INTO goals.todos (todo_id, keeper, goal_id, what, options, opened_by, state, ended_by, answer, answer_source, note, shown_at)
VALUES
  ('50900000-0000-4000-8000-000000000011', 'mock', NULL, '우표 사기', '{}', 'person', 'open', NULL, NULL, NULL, NULL, now()),
  ('50900000-0000-4000-8000-000000000012', 'mock', NULL, '서명한 신청서 보내기', '{}', 'agent', 'open', NULL, NULL, NULL, NULL, now()),
  ('50900000-0000-4000-8000-000000000013', 'mock', '50900000-0000-4000-8000-000000000001', '무슨 요일이 좋아요?', '{금요일,토요일}', 'agent', 'open', NULL, NULL, NULL, NULL, now()),
  ('50900000-0000-4000-8000-000000000014', 'mock', '50900000-0000-4000-8000-000000000002', '앨범 표지 사진 고르기', '{}', 'agent', 'open', NULL, NULL, NULL, NULL, now()),
  ('50900000-0000-4000-8000-000000000021', 'mock', NULL, '우유 사기', '{}', 'person', 'done', 'person', '', NULL, NULL, now()),
  ('50900000-0000-4000-8000-000000000022', 'mock', NULL, '꽃집 예약하기', '{}', 'agent', 'done', 'agent', '예약해 주세요', 'this_turn', '예약해 달라고 하셨어요.', now()),
  ('50900000-0000-4000-8000-000000000023', 'mock', NULL, '케이크 맛 정하기', '{}', 'agent', 'done', 'agent', '초코', 'earlier', '지난번에 초코로 하자고 하셨어요.', now());
