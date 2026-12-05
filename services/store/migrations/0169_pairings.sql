-- The app's devices, each with its own token (lina#1424). The owner starts a pairing with a code; the device trades the
-- code for its token once, and the owner may take one device's token back without touching the others. As with
-- work.machines, the store holds only the sha256 of each code and token. A pending row has a code, a paired row a
-- token, a removed row neither; no row is deleted.
CREATE TABLE work.pairings (
    pairing_id uuid PRIMARY KEY,
    name text NOT NULL CHECK (name <> ''),
    code_sha256 bytea,
    code_until timestamptz,
    token_sha256 bytea UNIQUE,
    created_at timestamptz NOT NULL DEFAULT now(),
    paired_at timestamptz,
    removed_at timestamptz
);
GRANT SELECT, INSERT, UPDATE ON work.pairings TO lina_app;
