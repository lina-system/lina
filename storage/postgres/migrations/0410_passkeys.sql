-- The optional passkey check on approvals (lina#84). `passkeys` holds each passkey the owner registered: its credential
-- ID and its public key as an uncompressed P-256 point. A removed passkey keeps its row and is never accepted again.
-- `passkey_challenges` holds each challenge the core issued. It counts once, before it expires, for the purpose and the
-- device it was issued to, and for an approval also for the card and the content that card showed (`digest`). The core
-- deletes expired challenges when it issues a new one.
-- Rollback: DROP TABLE permissions.passkey_challenges, permissions.passkeys;
CREATE TABLE permissions.passkeys (
    credential_id bytea PRIMARY KEY CHECK (length(credential_id) BETWEEN 1 AND 1023),
    public_key bytea NOT NULL CHECK (length(public_key) = 65),
    sign_count bigint NOT NULL DEFAULT 0,
    name text NOT NULL CHECK (name <> ''),
    registered_by jsonb NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    last_used_at timestamptz,
    removed_at timestamptz
);

CREATE TABLE permissions.passkey_challenges (
    challenge bytea PRIMARY KEY CHECK (length(challenge) = 32),
    purpose text NOT NULL CHECK (purpose IN ('register', 'approve', 'switch')),
    todo_id uuid REFERENCES goals.todos (todo_id),
    digest text,
    device text NOT NULL,
    expires_at timestamptz NOT NULL,
    used_at timestamptz,
    CHECK ((purpose = 'approve') = (todo_id IS NOT NULL AND digest IS NOT NULL))
);

-- The app role changes no key, and nothing that a challenge is bound to.
GRANT SELECT, INSERT, UPDATE (sign_count, last_used_at, removed_at) ON permissions.passkeys TO lina_app;
GRANT SELECT, INSERT, UPDATE (used_at), DELETE ON permissions.passkey_challenges TO lina_app;
