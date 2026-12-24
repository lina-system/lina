-- lina-app#394: what tests/stored-title.spec.ts reads, for the agent `mock` that scripts/mock-core.sh adds. Three goals,
-- each with a task under the same stored title and the to-do the core raises when a goal is stuck, and the cards of all
-- three in the agent's chat. The task waits on a task that is not there (`after`), so the core starts no run, and the
-- open to-do leaves the goal waiting, so the core wakes no goal and asks the model nothing.
INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
VALUES (gen_random_uuid(), 'mock', 'app', 'You are mock.')
ON CONFLICT (agent_id, holder) WHERE kind = 'app' DO NOTHING;

CREATE TEMP TABLE seed (i int, title text);
INSERT INTO seed VALUES (1, 'ISRC/UPC 발급 방법 조사'), (2, 'API 문서 정리'), (3, 'Release notes draft');

-- The spec names each row by these ids: ...01<i> the goal, ...02<i> its task, ...03<i> its to-do.
WITH c AS (
  INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
  SELECT ('00000000-0000-4000-8000-00000000000' || i)::uuid, 'mock', 'goal', 'You are mock.' FROM seed
)
INSERT INTO goals.goals (goal_id, agent, conversation_id, title, direction)
SELECT ('00000000-0000-4000-8000-00000000001' || i)::uuid, 'mock', ('00000000-0000-4000-8000-00000000000' || i)::uuid,
  title, '정리한 내용이 한곳에 있음'
FROM seed;

INSERT INTO goals.tasks (task_id, goal_id, n, title, done_when, kind, brief, after)
SELECT ('00000000-0000-4000-8000-00000000002' || i)::uuid, ('00000000-0000-4000-8000-00000000001' || i)::uuid, 1,
  title, '정리한 내용이 적힘', 'other', '', '{99}'
FROM seed;

INSERT INTO goals.todos (todo_id, keeper, goal_id, what, why, recommend, material, options, once_key, opened_by)
SELECT ('00000000-0000-4000-8000-00000000003' || i)::uuid, 'mock', ('00000000-0000-4000-8000-00000000001' || i)::uuid,
  'stuck', 'no_progress', 'change', '', '{change,stop}', 'stuck:00000000-0000-4000-8000-00000000001' || i, 'agent'
FROM seed;

-- A card is an assistant message with no text that points at its item (the core's point.rs).
INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, role, scope, content, content_sha256, ts, native)
SELECT 'core:mock:' || replace(gen_random_uuid()::text, '-', ''), 'core', 'mock', c.conversation_id::text,
  c.conversation_id::text, 'assistant', 'agent', '', encode(sha256(''::bytea), 'hex'), now(),
  jsonb_build_object('ref', jsonb_build_object('kind', 'item', 'id', '00000000-0000-4000-8000-0000000000' || k || i))
FROM talk.conversations c, seed, generate_series(1, 3) AS k
WHERE c.agent_id = 'mock' AND c.kind = 'app'
ORDER BY i, k;
