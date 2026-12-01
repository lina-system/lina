-- The one work record of the Rust core (lina#1147, build 3 design on lina#1306). Each row stores only its own fact:
-- a goal is open, stopped or done, a run's state is its state machine, a wait is open or done. Who has the next move
-- is read from the rows by work.goal_stand and stored nowhere. Only the core's work module writes these tables, and
-- each change appends one row to memory.events in the same transaction. The tables carry no agent_id on purpose:
-- every character reads the same work, so no row-level security applies. Rows are never deleted. Today's singular
-- tables (work.goal, work.run, ...) are not touched; they go with the Python work module.

-- A reviewer only gives verdicts. It owns no goal and does no task.
ALTER TABLE memory.agents ADD COLUMN reviewer boolean NOT NULL DEFAULT false;

-- A goal has its own conversation, so a character has many. One app conversation each stays.
ALTER TABLE memory.conversations
    DROP CONSTRAINT conversations_kind_check,
    ADD CONSTRAINT conversations_kind_check CHECK (kind IN ('app','goal','part')),
    DROP CONSTRAINT conversations_agent_id_kind_key;
CREATE UNIQUE INDEX conversations_one_app ON memory.conversations (agent_id) WHERE kind = 'app';

CREATE TABLE work.machines (
    machine_id uuid PRIMARY KEY,
    name text NOT NULL UNIQUE,
    keeper text NOT NULL REFERENCES memory.agents (agent_id),
    join_code_sha256 bytea,
    join_until timestamptz,
    token_sha256 bytea UNIQUE,
    room int NOT NULL DEFAULT 0 CHECK (room >= 0),
    tools jsonb NOT NULL DEFAULT '{}',
    seen_at timestamptz,
    removed_at timestamptz
);

CREATE TABLE work.goals (
    goal_id uuid PRIMARY KEY,
    owner text NOT NULL REFERENCES memory.agents (agent_id),
    conversation_id uuid NOT NULL UNIQUE REFERENCES memory.conversations (conversation_id),
    title text NOT NULL CHECK (title <> ''),
    direction text NOT NULL,
    decided text[] NOT NULL DEFAULT '{}',
    area text,
    state text NOT NULL DEFAULT 'open' CHECK (state IN ('open','stopped','done')),
    state_why text NOT NULL DEFAULT '',
    state_at timestamptz NOT NULL DEFAULT now(),
    wake_tries int NOT NULL DEFAULT 0,
    wakes int NOT NULL DEFAULT 0,
    changed_at timestamptz NOT NULL DEFAULT now(),
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE work.tasks (
    task_id uuid PRIMARY KEY,
    goal_id uuid NOT NULL REFERENCES work.goals (goal_id),
    n int NOT NULL,
    title text NOT NULL CHECK (title <> ''),
    done_when text NOT NULL CHECK (done_when <> ''),
    kind text NOT NULL CHECK (kind IN ('code','other')),
    repo text,
    base text,
    brief text NOT NULL,
    skills text[] NOT NULL DEFAULT '{}',
    tool text,
    doer text REFERENCES memory.agents (agent_id),
    reviewer text REFERENCES memory.agents (agent_id),
    after int[] NOT NULL DEFAULT '{}',
    state text NOT NULL DEFAULT 'planned' CHECK (state IN ('planned','done','dropped')),
    state_why text NOT NULL DEFAULT '',
    state_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (goal_id, n),
    CHECK ((kind = 'code') = (repo IS NOT NULL)),
    CHECK (state <> 'dropped' OR state_why <> ''),
    CHECK (doer IS NULL OR kind = 'other'),
    CHECK (reviewer IS NULL OR reviewer IS DISTINCT FROM doer)
);

-- A character that takes part in a goal it does not own works in its own conversation.
CREATE TABLE work.parts (
    goal_id uuid NOT NULL REFERENCES work.goals (goal_id),
    character text NOT NULL REFERENCES memory.agents (agent_id),
    conversation_id uuid NOT NULL UNIQUE REFERENCES memory.conversations (conversation_id),
    PRIMARY KEY (goal_id, character)
);

CREATE TABLE work.runs (
    run_id uuid PRIMARY KEY,
    task_id uuid NOT NULL REFERENCES work.tasks (task_id),
    attempt int NOT NULL,
    brief text NOT NULL,
    started_by text NOT NULL CHECK (started_by IN ('plan','rule','owner')),
    tool text,
    pin uuid REFERENCES work.machines (machine_id),
    not_before timestamptz NOT NULL DEFAULT now(),
    state text NOT NULL DEFAULT 'queued' CHECK (state IN
        ('queued','running','checking','reviewing','unjudged','proven','accepted','rejected','cancelled')),
    cause text NOT NULL DEFAULT '',
    state_at timestamptz NOT NULL DEFAULT now(),
    judged_by text,
    machine_id uuid REFERENCES work.machines (machine_id),
    turn_id uuid,
    claim uuid,
    lease_until timestamptz,
    check_at timestamptz,
    exit_code int,
    memo text,
    head text,
    pull_request text,
    UNIQUE (task_id, attempt),
    CHECK ((state = 'running') = (claim IS NOT NULL)),
    CHECK ((state IN ('proven','accepted','rejected')) = (judged_by IS NOT NULL))
);
-- One live run for each task: the store refuses a second one.
CREATE UNIQUE INDEX runs_one_live ON work.runs (task_id)
    WHERE state IN ('queued','running','checking','reviewing','unjudged');
CREATE INDEX runs_queue ON work.runs (state_at) WHERE state = 'queued';

CREATE TABLE work.artifacts (
    run_id uuid NOT NULL REFERENCES work.runs (run_id),
    name text NOT NULL,
    sha256 bytea NOT NULL,
    bytes bigint NOT NULL,
    PRIMARY KEY (run_id, name)
);

CREATE TABLE work.waits (
    wait_id uuid PRIMARY KEY,
    keeper text NOT NULL REFERENCES memory.agents (agent_id),
    goal_id uuid REFERENCES work.goals (goal_id),
    task_id uuid REFERENCES work.tasks (task_id),
    what text NOT NULL CHECK (what <> ''),
    why text NOT NULL DEFAULT '',
    recommend text NOT NULL DEFAULT '',
    material text NOT NULL DEFAULT '',
    awaited text NOT NULL DEFAULT 'person',
    list_id uuid,
    asked_at timestamptz,
    auto_at timestamptz,
    once_key text,
    state text NOT NULL DEFAULT 'open' CHECK (state IN ('open','done')),
    answer text,
    ended_by text CHECK (ended_by IN ('person','agent','core')),
    state_at timestamptz NOT NULL DEFAULT now(),
    created_at timestamptz NOT NULL DEFAULT now(),
    CHECK ((state = 'done') = (ended_by IS NOT NULL)),
    CHECK (auto_at IS NULL OR recommend <> '')
);
CREATE UNIQUE INDEX waits_once ON work.waits (once_key) WHERE state = 'open';
CREATE INDEX waits_open ON work.waits (keeper) WHERE state = 'open';

CREATE TABLE work.corrections (
    correction_id uuid PRIMARY KEY,
    character text NOT NULL REFERENCES memory.agents (agent_id),
    goal_id uuid REFERENCES work.goals (goal_id),
    task_id uuid REFERENCES work.tasks (task_id),
    said text NOT NULL,
    about text NOT NULL,
    message_uid text NOT NULL,
    at timestamptz NOT NULL DEFAULT now()
);
CREATE TABLE work.retros (
    goal_id uuid PRIMARY KEY REFERENCES work.goals (goal_id),
    worked text[] NOT NULL,
    failed text[] NOT NULL,
    at timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE work.schedules (
    schedule_id uuid PRIMARY KEY,
    keeper text NOT NULL REFERENCES memory.agents (agent_id),
    conversation_id uuid NOT NULL REFERENCES memory.conversations (conversation_id),
    name text NOT NULL,
    cron text NOT NULL,
    zone text NOT NULL,
    prompt text NOT NULL,
    state text NOT NULL DEFAULT 'on' CHECK (state IN ('on','off')),
    state_at timestamptz NOT NULL DEFAULT now(),
    next_due timestamptz NOT NULL,
    UNIQUE (keeper, name)
);
CREATE TABLE work.fires (
    schedule_id uuid NOT NULL REFERENCES work.schedules (schedule_id),
    slot timestamptz NOT NULL,
    missed int NOT NULL DEFAULT 0,
    turn_id uuid NOT NULL,
    fired_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (schedule_id, slot)
);

GRANT SELECT, INSERT, UPDATE ON work.machines, work.goals, work.tasks, work.runs, work.artifacts,
    work.waits, work.parts, work.corrections, work.retros, work.schedules, work.fires TO lina_app;

-- The reading of a goal (W6). The owner has the move when a run is unjudged or nothing is pending; pending are the
-- runs on their way (queued, running, checking, reviewing), the tasks ready to start and the open waits. A task is
-- ready when it is planned, never had a run, every task in its `after` list is done and no open wait names it.
-- `detail` is what the owner has to do when it has the move, else one line for each pending thing.
CREATE VIEW work.goal_stand WITH (security_invoker = true) AS
WITH ready AS (
    SELECT t.goal_id, t.n, t.title
    FROM work.tasks t
    WHERE t.state = 'planned'
      AND NOT EXISTS (SELECT FROM work.runs r WHERE r.task_id = t.task_id)
      AND t.after <@ ARRAY(SELECT d.n FROM work.tasks d WHERE d.goal_id = t.goal_id AND d.state = 'done')
      AND NOT EXISTS (SELECT FROM work.waits w WHERE w.task_id = t.task_id AND w.state = 'open')
), pending AS (
    SELECT t.goal_id, t.n, NULL::timestamptz AS at,
           CASE r.state WHEN 'running' THEN 'run on ' || m.name || ': '
                        WHEN 'queued' THEN 'queued: '
                        WHEN 'checking' THEN 'checks: '
                        ELSE 'review: ' END || t.title AS line
    FROM work.runs r JOIN work.tasks t USING (task_id) LEFT JOIN work.machines m USING (machine_id)
    WHERE r.state IN ('queued','running','checking','reviewing')
    UNION ALL
    SELECT goal_id, n, NULL, 'to start: ' || title FROM ready
    UNION ALL
    SELECT goal_id, NULL, created_at, awaited || ': ' || what FROM work.waits
    WHERE state = 'open' AND goal_id IS NOT NULL
), lines AS (
    SELECT g.goal_id, g.owner, g.state, g.state_why, g.wake_tries, g.changed_at,
           EXISTS (SELECT FROM work.tasks t WHERE t.goal_id = g.goal_id) AS planned,
           ARRAY(SELECT p.line FROM pending p WHERE p.goal_id = g.goal_id ORDER BY p.n NULLS LAST, p.at) AS pending,
           ARRAY(SELECT 'judge: ' || t.title FROM work.runs r JOIN work.tasks t USING (task_id)
                 WHERE t.goal_id = g.goal_id AND r.state = 'unjudged' ORDER BY t.n) AS judge
    FROM work.goals g
), moves AS (
    SELECT lines.*, judge <> '{}' OR pending = '{}' AS owner_moves FROM lines
)
SELECT goal_id, owner,
       CASE WHEN state IN ('done','stopped') THEN state
            WHEN owner_moves AND wake_tries >= 3 THEN 'stuck'
            WHEN owner_moves THEN 'running'
            ELSE 'waiting' END AS reading,
       CASE WHEN state = 'done' THEN '{}'
            WHEN state = 'stopped' THEN ARRAY[state_why]
            WHEN NOT owner_moves THEN pending
            WHEN NOT planned THEN ARRAY['plan']
            WHEN judge <> '{}' THEN judge
            ELSE ARRAY['decide what is next'] END AS detail,
       changed_at AS since
FROM moves;

-- The person's to-dos: every open wait, listed by the character that keeps it.
CREATE VIEW work.person_waits WITH (security_invoker = true) AS
SELECT wait_id, keeper, what, why, recommend, material, awaited, goal_id, task_id, created_at
FROM work.waits
WHERE state = 'open'
ORDER BY keeper, created_at;

-- The retro in one read: the owner's lines, the person's corrections, and each redo (a rejected run or a dropped task).
CREATE VIEW work.goal_retro WITH (security_invoker = true) AS
SELECT g.goal_id, r.worked, r.failed,
       coalesce((SELECT jsonb_agg(jsonb_build_object('said', c.said, 'about', c.about, 'at', c.at) ORDER BY c.at)
                 FROM work.corrections c WHERE c.goal_id = g.goal_id), '[]') AS corrections,
       coalesce((SELECT jsonb_agg(jsonb_build_object('task', x.title, 'what', x.what, 'cause', x.cause) ORDER BY x.at)
                 FROM (SELECT t.title, 'run rejected' AS what, u.cause, u.state_at AS at
                       FROM work.runs u JOIN work.tasks t USING (task_id)
                       WHERE t.goal_id = g.goal_id AND u.state = 'rejected'
                       UNION ALL
                       SELECT t.title, 'task dropped', t.state_why, t.state_at
                       FROM work.tasks t
                       WHERE t.goal_id = g.goal_id AND t.state = 'dropped') x), '[]') AS redos
FROM work.goals g LEFT JOIN work.retros r USING (goal_id);

GRANT SELECT ON work.goal_stand, work.person_waits, work.goal_retro TO lina_app;
