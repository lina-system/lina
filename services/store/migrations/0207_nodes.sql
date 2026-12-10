-- ARCHITECTURE.md names the work machine and the program on it the node. The table of joined machines, the asks to
-- one, and the columns that point at one take that name. Rows, keys and privileges stay as they are.

ALTER INDEX goals.machines_pkey RENAME TO nodes_pkey;
ALTER INDEX goals.machines_name_key RENAME TO nodes_name_key;
ALTER INDEX goals.machines_token_sha256_key RENAME TO nodes_token_sha256_key;
ALTER INDEX goals.machine_asks_pkey RENAME TO node_asks_pkey;
ALTER INDEX goals.machine_asks_one_open RENAME TO node_asks_one_open;
ALTER TABLE goals.machines RENAME TO nodes;
ALTER TABLE goals.machine_asks RENAME TO node_asks;
ALTER TABLE goals.nodes RENAME COLUMN machine_id TO node_id;
ALTER TABLE goals.node_asks RENAME COLUMN machine_id TO node_id;
ALTER TABLE goals.runs RENAME COLUMN machine_id TO node_id;
ALTER TABLE memory.channel_passes RENAME COLUMN machine TO node;
ALTER FUNCTION goals.machine_has(jsonb, jsonb) RENAME TO node_has;

-- A body kept as text does not follow a renamed column: the same function, reading channel_passes.node.
CREATE OR REPLACE FUNCTION memory.channel_notices_due(now timestamp with time zone)
 RETURNS TABLE(kind text, data jsonb)
 LANGUAGE plpgsql
 SECURITY DEFINER
 SET search_path TO 'pg_catalog', 'pg_temp'
AS $function$
BEGIN
    RETURN QUERY
    WITH settings AS (SELECT s.settings FROM public.settings AS s ORDER BY s.rev DESC LIMIT 1),
    on_channels AS (
        SELECT c.key AS channel FROM settings, jsonb_each(coalesce(settings.settings -> 'channels', '{}')) AS c
        WHERE c.value = 'true'::jsonb
    ),
    marked AS (
        UPDATE memory.channel_passes AS p SET told = true
        FROM on_channels AS o
        WHERE p.channel = o.channel AND NOT p.told AND p.failed_at > coalesce(p.good_at, '-infinity')
        RETURNING p.channel, p.node, p.failed_code, p.held_at IS NOT NULL AS held
    )
    SELECT 'channel_failing'::text,
        jsonb_build_object('channel', m.channel, 'machine', m.node, 'code', m.failed_code, 'held', m.held)
    FROM marked AS m;

    RETURN QUERY
    WITH on_channels AS (
        SELECT c.key AS channel
        FROM (SELECT s.settings FROM public.settings AS s ORDER BY s.rev DESC LIMIT 1) AS newest,
            jsonb_each(coalesce(newest.settings -> 'channels', '{}')) AS c
        WHERE c.value = 'true'::jsonb
    ),
    silent AS (
        SELECT o.channel,
            greatest((SELECT max(p.good_at) FROM memory.channel_passes AS p WHERE p.channel = o.channel),
                (SELECT min(r.at) FROM public.settings AS r
                 WHERE r.rev > coalesce((SELECT max(q.rev) FROM public.settings AS q
                                         WHERE q.settings -> 'channels' -> o.channel IS DISTINCT FROM 'true'::jsonb),
                                        0))) AS since
        FROM on_channels AS o
        WHERE NOT EXISTS (SELECT 1 FROM memory.channel_passes AS h WHERE h.channel = o.channel AND h.held_at IS NOT NULL)
    ),
    due AS (
        SELECT s.channel, s.since FROM silent AS s
        WHERE s.since < channel_notices_due.now - interval '1 day'
            AND (SELECT sil.since FROM memory.channel_silences AS sil WHERE sil.channel = s.channel)
                IS DISTINCT FROM s.since
    ),
    told AS (
        INSERT INTO memory.channel_silences AS sil (channel, since) SELECT d.channel, d.since FROM due AS d
        ON CONFLICT (channel) DO UPDATE SET since = EXCLUDED.since
        RETURNING sil.channel, sil.since
    )
    SELECT 'channel_silent'::text,
        jsonb_build_object('channel', t.channel, 'since', extract(epoch FROM t.since)::bigint)
    FROM told AS t;
END $function$;

-- The settings key devices.workers becomes devices.nodes in every stored revision, and in each revision's list of
-- changes, since a rollback writes an earlier revision again as it is stored.
UPDATE public.settings SET
    settings = CASE WHEN settings #> '{devices,workers}' IS NULL THEN settings
        ELSE jsonb_set(settings #- '{devices,workers}', '{devices,nodes}', settings #> '{devices,workers}') END,
    changes = (
        SELECT coalesce(jsonb_agg(CASE
            WHEN c->>'path' = 'devices.workers' OR c->>'path' LIKE 'devices.workers.%'
                THEN jsonb_set(c, '{path}', to_jsonb('devices.nodes' || substr(c->>'path', 16)))
            WHEN c->>'path' = 'devices'
                THEN c || (SELECT coalesce(jsonb_object_agg(side.key, CASE
                        WHEN jsonb_typeof(side.value) = 'object' AND side.value ? 'workers'
                            THEN (side.value - 'workers') || jsonb_build_object('nodes', side.value->'workers')
                        ELSE side.value END), '{}')
                    FROM jsonb_each(c) AS side WHERE side.key IN ('from', 'to'))
            ELSE c END ORDER BY e.n), '[]')
        FROM jsonb_array_elements(changes) WITH ORDINALITY AS e(c, n))
WHERE settings #> '{devices,workers}' IS NOT NULL OR changes @? '$[*] ? (@.path starts with "devices")';
