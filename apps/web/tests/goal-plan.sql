BEGIN;
INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
VALUES (gen_random_uuid(), 'mock', 'app', 'Test') ON CONFLICT (agent_id, holder) WHERE kind = 'app' DO NOTHING;

WITH sessions AS (
  INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
  SELECT gen_random_uuid(), 'mock', 'goal', 'Test' FROM generate_series(1, 2)
  RETURNING conversation_id
)
INSERT INTO goals.goals (goal_id, agent, conversation_id, title, direction, purpose, due)
SELECT gen_random_uuid(), 'mock', conversation_id, CASE row_number() OVER () WHEN 1 THEN 'Review records' ELSE 'New assignment' END,
       'Prepare notes', 'Background for this review', current_date + 1 FROM sessions;

INSERT INTO goals.tasks (task_id, goal_id, n, title, done_when, kind, brief, after, state)
SELECT gen_random_uuid(), goal_id, n, title_text, 'Evidence recorded', 'other', '', deps, task_state
FROM goals.goals CROSS JOIN (VALUES (1, 'Collect records', '{}'::int[], 'done'), (2, 'Review entries', '{1}', 'planned'),
  (3, 'Check dates', '{1}', 'planned'), (4, 'Choose format', '{1}', 'planned'), (5, 'Publish notes', '{2,3,4}', 'planned'),
  (6, 'Review draft', '{}', 'planned'), (7, 'Read archive', '{}', 'planned')) AS plan(n, title_text, deps, task_state)
WHERE title = 'Review records';

INSERT INTO goals.runs (run_id, task_id, attempt, brief, started_by, state, claim, lease_until)
SELECT gen_random_uuid(), task_id, 1, '', 'plan', 'running', gen_random_uuid(), now() + interval '1 hour'
FROM goals.tasks WHERE title IN ('Review entries', 'Check dates');

INSERT INTO goals.runs (run_id, task_id, attempt, brief, started_by, state, verified_by)
SELECT gen_random_uuid(), task_id, 1, '', 'plan', CASE WHEN n = 7 THEN 'accepted' ELSE 'rejected' END, CASE WHEN n = 6 THEN 'mock' ELSE 'core' END
FROM goals.tasks WHERE title IN ('Choose format', 'Review draft', 'Read archive');

INSERT INTO goals.todos (todo_id, keeper, goal_id, task_id, what, opened_by, shown_at)
SELECT gen_random_uuid(), 'mock', goal_id, task_id, 'Which format?', 'agent', now() FROM goals.tasks WHERE title = 'Choose format';

WITH session AS (
  INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
  VALUES (gen_random_uuid(), 'mock', 'goal', 'Test') RETURNING conversation_id
), finished AS (
  INSERT INTO goals.goals (goal_id, agent, conversation_id, title, direction, state, state_why)
  SELECT gen_random_uuid(), 'mock', conversation_id, 'Filed notes', 'File the notes', 'done', 'Filed' FROM session RETURNING goal_id
), archived AS (
  INSERT INTO goals.tasks (task_id, goal_id, n, title, done_when, kind, brief, state, state_why)
  SELECT gen_random_uuid(), goal_id, 1, 'Discarded draft', 'Draft reviewed', 'other', '', 'dropped', 'Replaced' FROM finished RETURNING task_id
)
INSERT INTO goals.runs (run_id, task_id, attempt, brief, started_by, state)
SELECT gen_random_uuid(), task_id, 1, '', 'plan', 'cancelled' FROM archived;

INSERT INTO goals.reports (report_id, agent_id, goal, title, summary)
SELECT 'rep_760000000001', 'mock', goal_id::text, 'Review plan', 'Proposed checks' FROM goals.goals WHERE title = 'Review records';
INSERT INTO goals.report_versions (report_id, version, agent_id, title, summary, body)
VALUES ('rep_760000000001', 1, 'mock', 'Review plan', 'Proposed checks', 'Review dates and entries separately.');

INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, role, scope, content, content_sha256, ts, native)
SELECT 'core:mock:' || replace(gen_random_uuid()::text, '-', ''), 'core', 'mock', c.conversation_id::text, c.conversation_id::text,
  'assistant', 'agent', '', encode(sha256(''::bytea), 'hex'), now(), jsonb_build_object('ref', jsonb_build_object('kind', 'item', 'id', g.goal_id))
FROM talk.conversations c CROSS JOIN goals.goals g
WHERE c.agent_id = 'mock' AND c.kind = 'app' AND g.title IN ('Review records', 'New assignment', 'Filed notes');
COMMIT;
