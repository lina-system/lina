-- lina#175: the stored activity tests/core-activity.spec.ts reads, for the agent `mock`.
-- The finished task's run pushed a branch, the core opened its pull request and checked the run's head, so the core
-- adds the pull request's path to the run's end row. The spec adds a new live task to this goal for each stop it tests.
WITH session AS (
  INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
  VALUES (gen_random_uuid(), 'mock', 'goal', 'You are mock.') RETURNING conversation_id
)
INSERT INTO goals.goals (goal_id, agent, conversation_id, title, direction)
SELECT '51750000-0000-4000-8000-000000000001', 'mock', conversation_id, '릴리스 노트 정리', '바뀐 점이 릴리스 노트에 모두 실림' FROM session;

INSERT INTO goals.tasks (task_id, goal_id, n, title, done_when, kind, brief, after, state) VALUES
  ('51750000-0000-4000-8000-000000000011', '51750000-0000-4000-8000-000000000001', 1, '변경 목록 모으기', '목록이 저장됨', 'other', '', '{}', 'done');

INSERT INTO goals.runs (run_id, task_id, attempt, brief, started_by, state, verified_by, head, pull_request) VALUES
  ('51750000-0000-4000-8000-000000000021', '51750000-0000-4000-8000-000000000011', 1, '', 'plan', 'accepted', 'core',
   '0123456789abcdef0123456789abcdef01234567', '/forge/pulls/51750000-0000-4000-8000-000000000031');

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
