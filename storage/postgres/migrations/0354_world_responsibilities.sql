-- Standing per-area responsibility assignments separate from persona, voice, tastes, and grants (lina#1633).
-- Rollback: DROP TABLE world.responsibilities, world.responsibility_areas;

CREATE TABLE world.responsibility_areas (
    area text NOT NULL CHECK (btrim(area) <> '' AND area = lower(btrim(area))),
    scope text NOT NULL DEFAULT 'default' CHECK (btrim(scope) <> '' AND scope = lower(btrim(scope))),
    label text NOT NULL CHECK (btrim(label) <> ''),
    keywords text[] NOT NULL DEFAULT '{}'::text[],
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (area, scope)
);
REVOKE ALL ON world.responsibility_areas FROM PUBLIC, lina_app;
GRANT SELECT ON world.responsibility_areas TO lina_app;

CREATE TABLE world.responsibilities (
    area text NOT NULL,
    scope text NOT NULL DEFAULT 'default',
    agent_id text NOT NULL REFERENCES world.agents (agent_id) ON DELETE RESTRICT,
    is_default boolean NOT NULL DEFAULT false,
    assigned_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (area, scope, agent_id),
    FOREIGN KEY (area, scope) REFERENCES world.responsibility_areas (area, scope) ON DELETE RESTRICT
);
CREATE UNIQUE INDEX responsibilities_one_default
    ON world.responsibilities (area, scope)
    WHERE is_default;
CREATE INDEX responsibilities_agent
    ON world.responsibilities (agent_id, area, scope);

REVOKE ALL ON world.responsibilities FROM PUBLIC, lina_app;
GRANT SELECT ON world.responsibilities TO lina_app;
-- The DDL event trigger (0206) enables and forces RLS with lina_agent_rows on tables with agent_id.
ALTER POLICY lina_agent_rows ON world.responsibilities TO lina_app
    USING (agent_id = public.lina_current_agent())
    WITH CHECK (agent_id = public.lina_current_agent());
CREATE POLICY responsibilities_team_read ON world.responsibilities
    FOR SELECT TO lina_app
    USING (true);
