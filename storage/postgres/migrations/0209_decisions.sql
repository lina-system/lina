-- The decisions Permissions makes without asking the person, each written down so it can be traced and undone
-- (lina#607). The first kind is a copy kept before a command deletes or writes over files (lina#609): `kept` names
-- the copy in `undo`, `undone` is an undo of an earlier row, and `removed` is the removal of a kept copy after its
-- time or above the room the copies may take. `undo` is the handle that puts the earlier state back, NULL when the
-- row has none; `spent_by` is the row that used it up, by an undo or a removal. A row is never deleted. The event
-- trigger (0014) gives the table the agent policy; the core's own transactions, which name no agent, read and write
-- every row, as the removal pass and an undo from the client do.
-- Rollback: DROP TABLE permissions.decisions;

CREATE TABLE permissions.decisions (
    decision_id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    agent_id text NOT NULL,
    -- The conversation whose turn decided; NULL for the core's own rows.
    conversation_id uuid,
    kind text NOT NULL CHECK (kind IN ('kept', 'undone', 'removed')),
    -- What was decided about, such as the command.
    what text NOT NULL,
    -- What was done.
    choice text NOT NULL,
    -- What the decision rested on, such as the rules the command met.
    evidence jsonb NOT NULL DEFAULT '{}' CHECK (jsonb_typeof(evidence) = 'object'),
    undo jsonb CHECK (jsonb_typeof(undo) = 'object'),
    at timestamptz NOT NULL DEFAULT now(),
    spent_by bigint REFERENCES permissions.decisions (decision_id)
);
CREATE INDEX decisions_agent_time ON permissions.decisions (agent_id, at);
CREATE INDEX decisions_unspent ON permissions.decisions (at) WHERE undo IS NOT NULL AND spent_by IS NULL;

CREATE POLICY lina_core_rows ON permissions.decisions
    USING (public.lina_current_agent() IS NULL)
    WITH CHECK (public.lina_current_agent() IS NULL);

GRANT SELECT, INSERT, UPDATE ON permissions.decisions TO lina_app;
