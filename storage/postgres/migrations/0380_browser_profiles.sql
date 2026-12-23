-- Browser profiles LINA owns, one for each account of a site, and the lease one run at a time holds on each (lina#168).
-- The row never holds a path: only the node that holds the profile turns a lease into a folder. The state is read from
-- the holder and is not stored, so no way a run can end leaves it wrong: no holder is `available`, a holder whose run
-- still runs under the same claim generation is `held`, and any other holder is `flushing` until the node confirms that
-- the browser of this generation exited and its storage was saved.
-- Rollback: DROP TABLE goals.browser_profiles;

CREATE TABLE goals.browser_profiles (
    profile_id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    owner text NOT NULL DEFAULT public.lina_current_person()
        CHECK (public.lina_valid_holder(owner) AND owner NOT LIKE 'group:%'),
    -- For people to read. Nothing finds a profile by it.
    name text NOT NULL CHECK (btrim(name) <> ''),
    -- The origin the account signs in to, as `https://host` or `https://host:port`.
    site text NOT NULL CHECK (site ~ '^https?://[^/?#@]+$'),
    -- The title of the account's vault item.
    item text NOT NULL CHECK (btrim(item) <> ''),
    node_id uuid NOT NULL REFERENCES public.nodes (node_id),
    -- One more with each run that gets the profile. A tab, an element ref or a confirmation of an earlier one is void.
    generation bigint NOT NULL DEFAULT 0 CHECK (generation >= 0),
    run_id uuid REFERENCES goals.runs (run_id),
    claim_generation bigint,
    expires_at timestamptz,
    last_used_at timestamptz,
    created_at timestamptz NOT NULL DEFAULT now(),
    -- The node that held the folder was removed, and the folder with it.
    retired_at timestamptz,
    CHECK ((run_id IS NULL) = (claim_generation IS NULL) AND (run_id IS NULL) = (expires_at IS NULL)),
    CHECK (run_id IS NULL OR generation > 0)
);
CREATE UNIQUE INDEX browser_profiles_one_per_account ON goals.browser_profiles (owner, site, item)
    WHERE retired_at IS NULL;
CREATE UNIQUE INDEX browser_profiles_one_per_run ON goals.browser_profiles (run_id) WHERE run_id IS NOT NULL;
CREATE INDEX browser_profiles_node_holds ON goals.browser_profiles (node_id) WHERE run_id IS NOT NULL;

ALTER TABLE goals.browser_profiles ENABLE ROW LEVEL SECURITY;
ALTER TABLE goals.browser_profiles FORCE ROW LEVEL SECURITY;
-- The core grants and ends leases. An agent sees and makes only the profiles of the person it works for.
CREATE POLICY lina_core_rows ON goals.browser_profiles
    USING (public.lina_current_agent() IS NULL)
    WITH CHECK (public.lina_current_agent() IS NULL);
CREATE POLICY lina_person_rows ON goals.browser_profiles
    USING (public.lina_current_agent() IS NOT NULL AND owner = public.lina_current_person())
    WITH CHECK (public.lina_current_agent() IS NOT NULL AND owner = public.lina_current_person() AND run_id IS NULL);

GRANT SELECT, INSERT, UPDATE ON goals.browser_profiles TO lina_app;
