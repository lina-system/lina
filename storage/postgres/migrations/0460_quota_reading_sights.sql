-- When the core first saw each account quota reading dated ahead of its clock (lina#2795),
-- so a future-dated reading does not count as current once that date arrives, even after a restart.
-- A new table only: no existing row is added, changed or removed.
-- Rollback: DROP TABLE public.quota_reading_sights;

CREATE TABLE public.quota_reading_sights (
    -- The account id the quota read serves: a hash, since what names an account may be an email address.
    account text NOT NULL CHECK (btrim(account) <> ''),
    -- The reading timestamp the gateway reported (`readAt` or `asOf`).
    read_at timestamptz NOT NULL,
    -- When the core first saw this `(account, read_at)` pair.
    first_seen_at timestamptz NOT NULL,
    PRIMARY KEY (account, read_at)
);

CREATE INDEX quota_reading_sights_read_at ON public.quota_reading_sights (read_at);

GRANT SELECT, INSERT, DELETE ON public.quota_reading_sights TO lina_app;
