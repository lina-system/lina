-- lina#125: the finished goal tests/core-work.spec.ts reads, for the agent `mock` that scripts/mock-core.sh adds, and its
-- card in the chat. The core proved one task, the goal's agent accepted another and a third was dropped. One decision
-- answered a question the person was never shown. It ended two days ago, so the core tells the person nothing about it.
INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
VALUES (gen_random_uuid(), 'mock', 'app', 'You are mock.') ON CONFLICT (agent_id, holder) WHERE kind = 'app' DO NOTHING;

WITH session AS (
  INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
  VALUES (gen_random_uuid(), 'mock', 'goal', 'You are mock.') RETURNING conversation_id
)
INSERT INTO goals.goals (goal_id, agent, conversation_id, title, direction, purpose, expected, line, state, state_why, state_at)
SELECT '12500000-0000-4000-8000-000000000125', 'mock', conversation_id, '송년회 준비', '송년회 자리와 메뉴가 정해짐', '한 해를 같이 마무리하려고',
       '스무 명 자리가 금요일 저녁으로 잡히고 메뉴가 두 가지 있음', '금요일 저녁 스무 자리를 잡고 메뉴를 두 가지로 정함', 'done', 'agent', now() - interval '2 days'
FROM session;

INSERT INTO goals.tasks (task_id, goal_id, n, title, done_when, kind, brief, state, state_why) VALUES
  ('12500000-0000-4000-8000-000000000001', '12500000-0000-4000-8000-000000000125', 1, '식당 예약하기', '예약 확인서가 저장됨', 'other', '', 'done', ''),
  ('12500000-0000-4000-8000-000000000002', '12500000-0000-4000-8000-000000000125', 2, '메뉴 고르기', '메뉴 두 가지가 정해짐', 'other', '', 'done', ''),
  ('12500000-0000-4000-8000-000000000003', '12500000-0000-4000-8000-000000000125', 3, '사회자 찾기', '사회자가 정해짐', 'other', '', 'dropped', '사회자 없이 진행');

INSERT INTO goals.runs (run_id, task_id, attempt, brief, started_by, state, verified_by) VALUES
  (gen_random_uuid(), '12500000-0000-4000-8000-000000000001', 1, '', 'plan', 'proven', 'core'),
  (gen_random_uuid(), '12500000-0000-4000-8000-000000000002', 1, '', 'plan', 'accepted', 'mock');

INSERT INTO goals.todos (todo_id, keeper, goal_id, what, why, recommend, material, options, judgement, opened_by, state, ended_by, answer)
VALUES ('12500000-0000-4000-8000-000000000011', 'mock', '12500000-0000-4000-8000-000000000125', '건배사를 넣을까요?', '', '넣지 않기', '', '{넣기,넣지 않기}', true, 'agent', 'done', 'core', '넣지 않기');

INSERT INTO goals.decisions (goal_id, agent, sentence, origin, todo_id) VALUES
  ('12500000-0000-4000-8000-000000000125', 'mock', '송년회는 금요일 저녁에 한다', 'person', NULL),
  ('12500000-0000-4000-8000-000000000125', 'mock', '식당은 회사 근처에서 고른다', 'agent', NULL),
  ('12500000-0000-4000-8000-000000000125', 'mock', '음료는 따로 주문한다', 'default', NULL),
  ('12500000-0000-4000-8000-000000000125', 'mock', '건배사는 넣지 않는다', 'default', '12500000-0000-4000-8000-000000000011');

INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, role, scope, content, content_sha256, ts, native)
SELECT 'core:mock:12500000000040008000000000000125', 'core', 'mock', conversation_id::text, conversation_id, 'assistant', 'agent', '',
       encode(sha256(convert_to('', 'UTF8')), 'hex'), now(), '{"ref": {"kind": "item", "id": "12500000-0000-4000-8000-000000000125"}}'::jsonb
FROM talk.conversations WHERE agent_id = 'mock' AND kind = 'app';
