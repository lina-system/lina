-- The used percent of every account window, kept for 14 days so the quota read can say how fast each window fills
-- (lina#64). The core reads what the gateway last read about every 10 minutes, so samples come only as often as the
-- gateway reads. A new table only: no existing row is added, changed or removed.
-- Rollback: DROP TABLE public.quota_samples;

CREATE TABLE public.quota_samples (
    -- The account id the quota read serves: a hash, since what names an account may be an email address.
    account text NOT NULL CHECK (btrim(account) <> ''),
    window_key text NOT NULL CHECK (btrim(window_key) <> ''),
    -- When the gateway read it, or when the core did if the gateway names no time. A reading it still keeps has the same
    -- time, so the key holds it once.
    at timestamptz NOT NULL,
    percent double precision NOT NULL,
    -- When the gateway said the window resets next. NULL when it named no time.
    resets_at timestamptz,
    PRIMARY KEY (account, window_key, at)
);

-- For the time of the newest sample and the removal of the old ones.
CREATE INDEX quota_samples_at ON public.quota_samples (at);

GRANT SELECT, INSERT, DELETE ON public.quota_samples TO lina_app;
