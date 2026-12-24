-- One notification switch instead of do-not-disturb (lina#177). `notifications.enabled` in the settings is now the only
-- control, so the `dnd` key goes, and so do the rows do-not-disturb held for later.
-- public.settings_without_dnd is the one place that says what a stored do-not-disturb means: in force, or with a daily
-- quiet schedule, it becomes notifications off. The upgrade below applies it once. The core applies it again only to a
-- revision that still has the key: one it rolls back to, or one an older core wrote. Older revisions stay as written.
-- `held` and `dnd_summary` stay allowed in public.outgoing for an older core. No code writes them any more.
-- Rollback: DROP FUNCTION public.settings_without_dnd(jsonb, timestamptz); DROP FUNCTION world.agent_timezone(text);
-- ALTER TABLE public.outgoing DROP COLUMN seen_at;
-- An older core reads the new revision as do-not-disturb off, with the same notification switch.

SELECT pg_advisory_xact_lock(hashtextextended('public.events', 0));

CREATE FUNCTION public.settings_without_dnd(settings jsonb, moment timestamptz) RETURNS jsonb
LANGUAGE sql STABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT CASE
        WHEN NOT settings ? 'dnd' THEN settings
        -- An end time decides alone, as it did for do-not-disturb: past it, `enabled` no longer counted.
        WHEN CASE WHEN settings #>> '{dnd,until}' IS NULL THEN settings #> '{dnd,enabled}' = 'true'::jsonb
                  ELSE (settings #>> '{dnd,until}')::timestamptz > moment END
             OR settings #>> '{dnd,daily_start}' <> settings #>> '{dnd,daily_end}'
            THEN (settings - 'dnd') || jsonb_build_object('notifications',
                coalesce(settings -> 'notifications', '{}'::jsonb) || '{"enabled": false}'::jsonb)
        ELSE settings - 'dnd'
    END
$$;

WITH newest AS (
    SELECT rev, settings, public.settings_without_dnd(settings, now()) AS next
    FROM public.settings ORDER BY rev DESC LIMIT 1
), revised AS (
    INSERT INTO public.settings (rev, by, base, settings, changes)
    SELECT rev + 1, '{"kind": "cli", "principal": "lina-core migrate", "device": ""}', rev, next,
           (SELECT coalesce(jsonb_agg(jsonb_build_object('path', 'dnd.' || key, 'from', value, 'to', NULL) ORDER BY key), '[]')
            FROM jsonb_each(settings -> 'dnd'))
           || CASE WHEN next #> '{notifications,enabled}' IS DISTINCT FROM settings #> '{notifications,enabled}'
                THEN jsonb_build_array(jsonb_build_object('path', 'notifications.enabled',
                    'from', settings #> '{notifications,enabled}', 'to', next #> '{notifications,enabled}'))
                ELSE '[]' END
    FROM newest WHERE settings ? 'dnd'
    RETURNING rev
)
INSERT INTO public.events (source, kind, id) SELECT 'settings', 'revised', 'r' || rev FROM revised;

-- What do-not-disturb held, and what its summary already named, is not sent again. The items stay open: `resolved_at`
-- stays empty, so the icon still counts an urgent one and a question still rings once on its due day.
UPDATE public.outgoing
SET state = 'dropped', delivery_kind = 'single', delivery_tag = NULL, updated_at = now()
WHERE resolved_at IS NULL AND (state = 'held' OR (state = 'sent' AND delivery_kind = 'dnd_summary'));

-- Opening an item no longer ends its row: `resolved_at` now means answered, withdrawn or closed, and the icon counts an
-- urgent item until then. A to-do that was opened and still waits is open again, and stays seen, so it is not sent.
ALTER TABLE public.outgoing ADD COLUMN seen_at timestamptz;
UPDATE public.outgoing AS o
SET seen_at = o.resolved_at, resolved_at = NULL, updated_at = now()
FROM goals.todos AS w
WHERE o.item_kind = 'todo' AND o.item_id = w.todo_id::text AND w.state = 'open'
  AND o.kind IN ('question', 'approval', 'hand_over') AND o.resolved_at IS NOT NULL;

-- The due day of a to-do is a day where the person is, and a shared transaction cannot read an agent's row. It read the
-- zone kept with do-not-disturb instead.
CREATE FUNCTION world.agent_timezone(agent text) RETURNS text
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT a.timezone FROM world.agents AS a WHERE a.agent_id = agent
$$;
REVOKE ALL ON FUNCTION world.agent_timezone(text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION world.agent_timezone(text) TO lina_app;
