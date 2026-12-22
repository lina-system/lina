-- Include task state, outward acts (and prior uncertain attempts), and open obligations in the goal
-- handoff review snapshot and fingerprint so an in-flight action turning outcome_unknown, a removed
-- task, or a changed obligation forces a recheck before acceptance (lina#1259, lina#165).
-- Free-form fields (state_why, act summary/result/refs, todo what/why/material/recommend) stay out.
-- Rollback: restore goals.handoff_work(uuid) from 0313_handoff_work.sql.
CREATE OR REPLACE FUNCTION goals.handoff_work(gid uuid) RETURNS jsonb
LANGUAGE sql STABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT jsonb_build_object(
        'outputs', coalesce((SELECT jsonb_agg(jsonb_build_object('task', t.title, 'run', r.attempt, 'status', r.state,
                'verified_by', r.verified_by, 'files', (SELECT coalesce(jsonb_agg(jsonb_build_object('name', a.name,
                    'sha256', encode(a.sha256, 'hex'), 'bytes', a.bytes,
                    'accepted', a.accepted_at IS NOT NULL) ORDER BY a.name), '[]')
                FROM goals.artifacts a WHERE a.run_id = r.run_id AND a.name <> 'RESULT.md')) ORDER BY t.n, r.attempt)
            FROM goals.tasks t JOIN goals.runs r USING (task_id) WHERE t.goal_id = gid), '[]'),
        'schedules', coalesce((SELECT jsonb_agg(jsonb_build_object('id', s.routine_id, 'name', s.name, 'cron', s.cron, 'zone', s.zone,
                'next_due', s.next_due, 'revision', s.routine_revision) ORDER BY s.name)
            FROM goals.goals g JOIN public.routines s ON s.keeper = g.agent AND s.conversation_id = g.conversation_id
            WHERE g.goal_id = gid AND s.state = 'on' AND s.job IS NULL), '[]'),
        'tasks', coalesce((SELECT jsonb_agg(jsonb_build_object('n', t.n, 'title', t.title, 'state', t.state) ORDER BY t.n)
            FROM goals.tasks t WHERE t.goal_id = gid), '[]'),
        'acts', coalesce((SELECT jsonb_agg(jsonb_build_object(
                'task', t.n, 'act', a.act_id, 'kind', a.kind, 'state', a.state, 'attempt', a.attempt,
                'floor', a.floor, 'outcome_source', a.outcome_source, 'read', a.read_at IS NOT NULL,
                'retried_after_unknown', a.state = 'failed' AND a.read_at IS NOT NULL
                    AND a.result = 'the person said to do it again',
                'prior_unknown', EXISTS (SELECT FROM goals.act_attempts h
                    WHERE h.act_id = a.act_id AND h.state = 'outcome_unknown'))
                ORDER BY t.n, a.created_at, a.act_id)
            FROM goals.tasks t JOIN goals.acts a USING (task_id) WHERE t.goal_id = gid), '[]'),
        'obligations', coalesce((SELECT jsonb_agg(jsonb_build_object(
                'todo', w.todo_id, 'task', t.n,
                'kind', CASE WHEN starts_with(coalesce(w.once_key, ''), 'act:') THEN 'act_outcome'
                             WHEN starts_with(coalesce(w.once_key, ''), 'outward:') THEN 'outward_approval'
                             WHEN w.judgement THEN 'decision'
                             ELSE 'todo' END,
                'judgement', w.judgement,
                'revision', encode(sha256(convert_to(jsonb_build_array(
                    w.state, w.state_at AT TIME ZONE 'UTC', w.what, w.why, w.recommend, w.material,
                    w.options, w.due, w.auto_at AT TIME ZONE 'UTC', w.approval, w.assigned_agent
                )::text, 'UTF8')), 'hex'))
                ORDER BY w.created_at, w.todo_id)
            FROM goals.todos w LEFT JOIN goals.tasks t ON t.task_id = w.task_id
            WHERE w.state = 'open' AND (w.goal_id = gid OR t.goal_id = gid)), '[]'))
$$;
REVOKE ALL ON FUNCTION goals.handoff_work(uuid) FROM PUBLIC, lina_app;
