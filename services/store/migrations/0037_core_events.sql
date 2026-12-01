-- Change events of the Rust core (lina#1109, build 1 design on lina#1033). The core appends one row in the
-- transaction that ends a turn as complete or failed, and the app's events socket sends each socket the rows after
-- its cursor, which is `seq`. The table has no agent_id on purpose: the owner's app reads every agent's changes, so
-- the store's event trigger gives it no row-level security. lina_app gets SELECT and INSERT from the schema's default
-- privileges; a change once written is never changed or removed.
CREATE TABLE memory.events (
    seq bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    source text NOT NULL,
    kind text NOT NULL,
    id text NOT NULL,
    at timestamptz NOT NULL DEFAULT now()
);
REVOKE UPDATE, DELETE ON memory.events FROM lina_app;
