-- lina#175: the stored activity tests/core-activity.spec.ts reads, for the agent `mock`.
-- One goal holds three tasks. The finished task's run pushed a branch, the core opened its pull request and checked
-- the run's head, so the core adds the pull request's path to the run's end row. Each running task is stopped once,
-- by the 1280 and the 390 project in turn.
WITH session AS (
  INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
  VALUES (gen_random_uuid(), 'mock', 'goal', 'You are mock.') RETURNING conversation_id
)
INSERT INTO goals.goals (goal_id, agent, conversation_id, title, direction)
SELECT '51750000-0000-4000-8000-000000000001', 'mock', conversation_id, '릴리스 노트 정리', '바뀐 점이 릴리스 노트에 모두 실림' FROM session;

INSERT INTO goals.tasks (task_id, goal_id, n, title, done_when, kind, brief, after, state) VALUES
  ('51750000-0000-4000-8000-000000000011', '51750000-0000-4000-8000-000000000001', 1, '변경 목록 모으기', '목록이 저장됨', 'other', '', '{}', 'done'),
  ('51750000-0000-4000-8000-000000000012', '51750000-0000-4000-8000-000000000001', 2, '초안 쓰기 1280', '초안이 저장됨', 'other', '', '{1}', 'planned'),
  ('51750000-0000-4000-8000-000000000013', '51750000-0000-4000-8000-000000000001', 3, '초안 쓰기 390', '초안이 저장됨', 'other', '', '{1}', 'planned');

INSERT INTO goals.runs (run_id, task_id, attempt, brief, started_by, state, verified_by, head, pull_request) VALUES
  ('51750000-0000-4000-8000-000000000021', '51750000-0000-4000-8000-000000000011', 1, '', 'plan', 'accepted', 'core',
   '0123456789abcdef0123456789abcdef01234567', '/forge/pulls/51750000-0000-4000-8000-000000000031');
INSERT INTO goals.runs (run_id, task_id, attempt, brief, started_by, state, claim, lease_until)
SELECT run_id::uuid, task_id::uuid, 1, '', 'plan', 'running', gen_random_uuid(), now() + interval '1 hour'
FROM (VALUES ('51750000-0000-4000-8000-000000000022', '51750000-0000-4000-8000-000000000012'),
             ('51750000-0000-4000-8000-000000000023', '51750000-0000-4000-8000-000000000013')) AS r(run_id, task_id);

INSERT INTO goals.pull_requests (pull_request_id, task_id, repo, branch, base, head)
VALUES ('51750000-0000-4000-8000-000000000031', '51750000-0000-4000-8000-000000000011', 'inbox', 'notes/release', 'main',
        '0123456789abcdef0123456789abcdef01234567');
INSERT INTO goals.pull_request_checks (run_id, name, pull_request_id, head, passed, detail)
VALUES ('51750000-0000-4000-8000-000000000021', 'pushed', '51750000-0000-4000-8000-000000000031',
        '0123456789abcdef0123456789abcdef01234567', true, NULL);

INSERT INTO goals.run_activity (run_id, seq, kind, data, at) VALUES
  ('51750000-0000-4000-8000-000000000021', 1, 'step', '{"id": "s1", "name": "Collect", "phase": "start", "intent": "커밋 기록 읽기", "failed": null}', now() - interval '20 minutes'),
  ('51750000-0000-4000-8000-000000000021', 2, 'file', '{"path": "notes/changes.md", "added": 42, "removed": 3}', now() - interval '18 minutes'),
  ('51750000-0000-4000-8000-000000000021', 3, 'command', '{"command": "git log --oneline", "exit_code": 0, "tail": ["a1b2c3d 목록 정리"]}', now() - interval '17 minutes'),
  ('51750000-0000-4000-8000-000000000021', 4, 'step', '{"id": "s1", "name": "Collect", "phase": "end", "intent": "커밋 기록 읽기", "failed": false}', now() - interval '16 minutes'),
  ('51750000-0000-4000-8000-000000000021', 5, 'end', '{"branch": "notes/release", "files": ["notes/changes.md"], "pictures": [], "numbers": [{"value": "17", "source": "notes/changes.md"}]}', now() - interval '15 minutes');

INSERT INTO goals.run_activity (run_id, seq, kind, data, at)
SELECT run_id::uuid, seq, kind, data::jsonb, now() - interval '1 minute' * (10 - seq)
FROM (VALUES ('51750000-0000-4000-8000-000000000022'), ('51750000-0000-4000-8000-000000000023')) AS r(run_id)
CROSS JOIN (VALUES
  (1, 'step', '{"id": "s1", "name": "Draft", "phase": "start", "intent": "초안 문단 쓰기", "failed": null}'),
  (2, 'subagent', '{"id": "a1", "agent": "writer", "state": "start", "model": "mock", "tokens": 1200}'),
  (3, 'file', '{"path": "notes/draft.md", "added": 18, "removed": 0}'),
  (4, 'command', '{"command": "npm run check:notes", "exit_code": null, "tail": []}'),
  (5, 'usage', '{"model": "mock", "tokens": 3400}'),
  (6, 'text', '{"message": "m1", "text": "초안의 첫 문단을 쓰고 있어요."}')
) AS line(seq, kind, data);
