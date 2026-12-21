-- Versioned rated lessons from goal retros and the lesson versions each run received (lina#2001).
-- Rollback: DROP TABLE goals.run_lessons, goals.lessons;
CREATE TABLE goals.lessons (
    lesson_id uuid NOT NULL,
    version integer NOT NULL CHECK (version > 0),
    agent text NOT NULL REFERENCES world.agents (agent_id),
    goal_id uuid REFERENCES goals.goals (goal_id),
    scope text NOT NULL CHECK (btrim(scope) <> ''),
    text text NOT NULL CHECK (btrim(text) <> ''),
    outcome text NOT NULL DEFAULT 'untested' CHECK (outcome IN ('helpful', 'unhelpful', 'untested')),
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (lesson_id, version)
);
CREATE INDEX lessons_agent_scope ON goals.lessons (agent, scope, lesson_id, version DESC);

CREATE TABLE goals.run_lessons (
    run_id uuid NOT NULL REFERENCES goals.runs (run_id),
    lesson_id uuid NOT NULL,
    version integer NOT NULL,
    received_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (run_id, lesson_id, version),
    FOREIGN KEY (lesson_id, version) REFERENCES goals.lessons (lesson_id, version)
);
CREATE INDEX run_lessons_lesson ON goals.run_lessons (lesson_id, version);

REVOKE ALL ON goals.lessons, goals.run_lessons FROM lina_app;
GRANT SELECT, INSERT ON goals.lessons, goals.run_lessons TO lina_app;
