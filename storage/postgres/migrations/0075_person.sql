CREATE TABLE work.person (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    front_agent text CHECK (front_agent IS NULL OR length(front_agent) > 0),
    name text CHECK (name IS NULL OR length(name) > 0)
);

GRANT SELECT ON work.person TO lina_app;
