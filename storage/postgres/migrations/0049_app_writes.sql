-- The app's non-work writes (lina#1107): settings revisions written by the core, the devices to push to with what
-- each was last shown, and what the owner asked of a work machine.
GRANT INSERT ON work.settings TO lina_app;

-- One device to push to. The id is the first 32 hex digits of the sha256 of its endpoint, so the same endpoint
-- again refreshes its row.
CREATE TABLE work.push_subscriptions (
    subscription_id text PRIMARY KEY CHECK (subscription_id ~ '^[0-9a-f]{32}$'),
    endpoint text NOT NULL UNIQUE,
    p256dh bytea NOT NULL CHECK (octet_length(p256dh) = 65),
    auth bytea NOT NULL CHECK (octet_length(auth) = 16),
    expires_at timestamptz,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now()
);

-- What a device shows now: the last `show` message its push service accepted for each tag. The sender sends the
-- difference between these rows and the open waits, so a restart neither repeats nor misses one.
CREATE TABLE work.pushes (
    subscription_id text NOT NULL REFERENCES work.push_subscriptions (subscription_id) ON DELETE CASCADE,
    tag text NOT NULL,
    message text NOT NULL,
    PRIMARY KEY (subscription_id, tag)
);

-- What the owner asked of a machine: a restart of one of its services, or a sign-in of one of its runners. The
-- machine's own runner carries it out and ends it; `state` is one word, so no address, code or token fits in it.
CREATE TABLE work.machine_asks (
    ask_id uuid PRIMARY KEY,
    machine_id uuid NOT NULL REFERENCES work.machines (machine_id),
    action text NOT NULL CHECK (action IN ('restart', 'sign-in')),
    target text NOT NULL,
    state text NOT NULL DEFAULT 'started' CHECK (state ~ '^[a-z_]{1,32}$'),
    asked_at timestamptz NOT NULL DEFAULT now(),
    ended_at timestamptz,
    CHECK ((state = 'started') = (ended_at IS NULL))
);
-- One open ask for each thing asked of a machine: the store refuses a second.
CREATE UNIQUE INDEX machine_asks_one_open ON work.machine_asks (machine_id, action, target) WHERE ended_at IS NULL;

GRANT SELECT, INSERT, UPDATE, DELETE ON work.push_subscriptions, work.pushes TO lina_app;
GRANT SELECT, INSERT, UPDATE ON work.machine_asks TO lina_app;
