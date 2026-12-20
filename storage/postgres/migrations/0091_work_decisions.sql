-- Every decision of a goal is its own row that says who made it and, for a choice, its tier (lina#1536): as one list
-- of text on the goal, a goal session could read its own earlier assumption as the person's word. decision_id is the
-- order of the decisions. Origin 'default' has no writer yet (lina#1543). The lines of work.goals.decided move here as
-- the agent's, the to-dos the person ended as the person's, and the column goes.
CREATE TABLE work.decisions (
    decision_id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    goal_id uuid NOT NULL REFERENCES work.goals (goal_id),
    agent text NOT NULL REFERENCES memory.agents (agent_id),
    sentence text NOT NULL CHECK (sentence <> ''),
    origin text NOT NULL CHECK (origin IN ('person','agent','default')),
    tier smallint CHECK (tier BETWEEN 1 AND 3),
    todo_id uuid REFERENCES work.todos (todo_id),
    message_id bigint REFERENCES memory.messages (message_id) ON DELETE SET NULL,
    at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX decisions_goal ON work.decisions (goal_id);
GRANT SELECT, INSERT ON work.decisions TO lina_app;

-- A line has no time of its own, so it takes its goal's. plan never refused an empty line; such a line says nothing.
INSERT INTO work.decisions (goal_id, agent, sentence, origin, at)
SELECT g.goal_id, g.agent, d.sentence, 'agent', g.created_at
FROM work.goals g, unnest(g.decided) WITH ORDINALITY AS d(sentence, n)
WHERE d.sentence <> ''
ORDER BY g.goal_id, d.n;

INSERT INTO work.decisions (goal_id, agent, sentence, origin, todo_id, at)
SELECT g.goal_id, g.agent, t.what || ' -> ' || t.answer, 'person', t.todo_id, t.state_at
FROM work.todos t JOIN work.goals g USING (goal_id)
WHERE t.state = 'done' AND t.ended_by = 'person'
ORDER BY t.state_at, t.todo_id;

ALTER TABLE work.goals DROP COLUMN decided;
