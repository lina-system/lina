-- The machine roster (lina#1020): one document per installation that names every machine with its roles, add-ons,
-- identity, exceptions, data areas, capability proofs and lifecycle step. As with public.settings, each edit adds a
-- revision and none is rewritten. An undo is a new revision whose `restores` names the one it brought back. What a
-- machine reports (free capacity, pressure, last contact) is never written here.
-- Rollback: DROP TABLE public.machine_roster;
CREATE TABLE public.machine_roster (
    rev int PRIMARY KEY CHECK (rev >= 1),
    at timestamptz NOT NULL DEFAULT now(),
    by jsonb NOT NULL CHECK (jsonb_typeof(by) = 'object'),
    reason text NOT NULL CHECK (btrim(reason) <> ''),
    base int NOT NULL CHECK (base = rev - 1),
    machines jsonb NOT NULL CHECK (jsonb_typeof(machines) = 'array'),
    changes jsonb NOT NULL DEFAULT '[]' CHECK (jsonb_typeof(changes) = 'array'),
    restores int CHECK (restores >= 0 AND restores < rev)
);

REVOKE ALL ON public.machine_roster FROM PUBLIC, lina_app;
GRANT SELECT, INSERT ON public.machine_roster TO lina_app;

-- Every node of an upgraded installation gets its entry here, so none is left out of the roster. Its role follows
-- from what it reported. One that never reported an OS keeps `roles_assumed` until its first report settles it.
INSERT INTO public.machine_roster (rev, by, reason, base, machines)
SELECT 1, '{"kind": "migration"}', 'Derived on upgrade from what each node had reported', 0,
    jsonb_agg(jsonb_build_object(
            'name', n.name,
            'roles', CASE
                WHEN n.facts->>'os' = 'macos' THEN '["mac_build_machine"]'::jsonb
                WHEN n.facts->>'os' = 'linux' AND jsonb_typeof(n.facts->'gpus') = 'array'
                    AND n.facts->'gpus' <> '[]' THEN '["gpu_server", "linux_build_server"]'
                ELSE '["linux_build_server"]' END,
            'lifecycle', CASE WHEN n.token_sha256 IS NULL THEN 'preparing' ELSE 'joined' END)
        || CASE WHEN n.facts->>'os' IN ('linux', 'macos') THEN '{}'::jsonb ELSE '{"roles_assumed": true}' END
        ORDER BY n.name)
FROM public.nodes n
WHERE n.removed_at IS NULL
HAVING count(*) > 0;
