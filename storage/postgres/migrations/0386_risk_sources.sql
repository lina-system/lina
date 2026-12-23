-- What the core reads and keeps to tell the person of a confirmed failure once (lina#1589).
-- Rollback: DROP TABLE public.storage_results; DROP FUNCTION memory.channel_refusals();

-- Each channel source that ever failed. lina_app reads no row of memory.channel_passes itself. `good_at` is its last
-- good pass, null if it never worked: every refusal since then is one failure. `recovered`: a good pass came after the
-- last failed one. Lifting a hold alone is no recovery.
CREATE FUNCTION memory.channel_refusals()
    RETURNS TABLE (channel text, node text, good_at timestamptz, recovered boolean)
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT p.channel, p.node, p.good_at,
        p.held_at IS NULL AND p.good_at IS NOT NULL AND p.good_at > p.failed_at
    FROM memory.channel_passes AS p WHERE p.failed_at IS NOT NULL
$$;
REVOKE ALL ON FUNCTION memory.channel_refusals() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.channel_refusals() TO lina_app;

-- The last result of each storage backup and storage check, by the name the caller gives its target. `code` is why the
-- last one was not good, and null once it was. `failing_since` is the first failure after the last good result: it names
-- the incident, so it stays while the failures repeat.
CREATE TABLE public.storage_results (
    operation text NOT NULL CHECK (operation IN ('backup', 'check')),
    target text NOT NULL CHECK (target ~ '^[a-z0-9][a-z0-9-]{0,63}$'),
    good_at timestamptz,
    failed_at timestamptz,
    failing_since timestamptz,
    code text CHECK (code ~ '^[a-z_]{1,40}$'),
    PRIMARY KEY (operation, target),
    CHECK (good_at IS NOT NULL OR failed_at IS NOT NULL),
    CHECK (failing_since IS NULL OR code IS NOT NULL)
);
GRANT SELECT, INSERT, UPDATE ON public.storage_results TO lina_app;
