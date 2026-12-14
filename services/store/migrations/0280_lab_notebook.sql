-- Rollback: remove the notebook views, tables, withdrawal function and memory.sources.reread_at.
ALTER TABLE memory.sources ADD COLUMN reread_at timestamptz;
GRANT UPDATE (reread_at) ON memory.sources TO lina_app;

CREATE TABLE memory.notebook (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    agent_id text NOT NULL,
    idea text NOT NULL CHECK (char_length(idea) BETWEEN 1 AND 300),
    expected text NOT NULL CHECK (char_length(expected) BETWEEN 1 AND 500),
    opened_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    verdict text NOT NULL DEFAULT 'open' CHECK (verdict IN ('open', 'kept', 'dropped')),
    verdict_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    dropped_at timestamptz,
    UNIQUE (id, agent_id)
);
CREATE UNIQUE INDEX notebook_idea ON memory.notebook (agent_id, memory.fold(idea));
REVOKE ALL ON memory.notebook FROM lina_app;
GRANT SELECT, INSERT, UPDATE (verdict, verdict_at, dropped_at) ON memory.notebook TO lina_app;

CREATE TABLE memory.notebook_tries (
    entry_id uuid NOT NULL,
    agent_id text NOT NULL,
    turn_id uuid NOT NULL,
    observed_at timestamptz NOT NULL,
    tried_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    method text,
    changed text,
    span_id bigint REFERENCES memory.spans (span_id) ON DELETE SET NULL,
    FOREIGN KEY (entry_id, agent_id) REFERENCES memory.notebook (id, agent_id),
    UNIQUE (entry_id, span_id, observed_at),
    CHECK ((span_id IS NULL) = (method IS NULL))
);
CREATE INDEX notebook_span ON memory.notebook_tries (span_id);
REVOKE ALL ON memory.notebook_tries FROM lina_app;
GRANT SELECT, INSERT ON memory.notebook_tries TO lina_app;

CREATE VIEW memory.notebook_evidence WITH (security_invoker = true) AS
    SELECT t.entry_id, t.turn_id, t.tried_at, t.method, t.changed, p.span_id, s.source_id,
           s.kind AS source_kind, r.text AS measured,
           r.text = n.expected AND t.observed_at > coalesce(n.dropped_at, n.opened_at) AS matches
    FROM memory.notebook_tries AS t
    JOIN memory.notebook AS n ON n.id = t.entry_id
    JOIN memory.spans AS p ON p.span_id = t.span_id AND p.agent_id = t.agent_id
    JOIN memory.sources AS s ON s.source_id = p.source_id AND s.agent_id = t.agent_id AND s.turn_id = t.turn_id
    CROSS JOIN LATERAL memory.read_span(p.span_id) AS r
    WHERE r.state = 'ok';
GRANT SELECT ON memory.notebook_evidence TO lina_app;

CREATE VIEW memory.notebook_entries WITH (security_invoker = true) AS
    SELECT n.id, n.agent_id AS agent, n.idea, n.expected, n.opened_at, n.verdict_at,
           CASE WHEN n.verdict = 'kept' AND NOT EXISTS (
               SELECT FROM memory.notebook_evidence AS e WHERE e.entry_id = n.id
                 AND e.matches)
               THEN 'open' ELSE n.verdict END AS verdict
    FROM memory.notebook AS n;
GRANT SELECT ON memory.notebook_entries TO lina_app;

CREATE FUNCTION memory.withdraw_notebook_try() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    NEW.method := NULL;
    NEW.changed := NULL;
    UPDATE memory.notebook AS n SET verdict = 'open', verdict_at = clock_timestamp()
    WHERE n.id = OLD.entry_id AND n.verdict = 'kept' AND NOT EXISTS (
        SELECT FROM memory.notebook_evidence AS e WHERE e.entry_id = n.id
          AND e.span_id <> OLD.span_id AND e.matches);
    RETURN NEW;
END $$;
REVOKE ALL ON FUNCTION memory.withdraw_notebook_try() FROM PUBLIC;
CREATE TRIGGER notebook_withdrawal BEFORE UPDATE OF span_id ON memory.notebook_tries
    FOR EACH ROW WHEN (NEW.span_id IS NULL) EXECUTE FUNCTION memory.withdraw_notebook_try();
