-- The spending limits live in the settings revisions (lina#1672). A store whose newest approved caps card set them keeps
-- them as one new revision; a store with no such card adds none and stays on the defaults. The amounts stop at the
-- largest whole number a JSON client reads exactly, which is what the settings accept.
-- Rollback: append a settings revision without the `spending` key. An older core then reads the newest approved caps card
-- again, which can allow more than limits saved here since: approve a card with the lower ones. A later upgrade does not run this
-- again, so save the limits in the settings then.
WITH caps AS (
    SELECT least(day_cap, 9007199254740991) AS day, least(month_cap, 9007199254740991) AS month, margin
    FROM goals.spend_cards WHERE kind = 'caps' AND approved ORDER BY answered_at DESC LIMIT 1
), newest AS (
    SELECT rev, settings FROM public.settings ORDER BY rev DESC LIMIT 1
)
INSERT INTO public.settings (rev, by, base, settings, changes)
SELECT coalesce(newest.rev, 0) + 1,
       '{"kind": "cli", "principal": "lina-core", "device": "migrate"}',
       coalesce(newest.rev, 0),
       coalesce(newest.settings, '{}') || jsonb_build_object('spending',
           jsonb_build_object('day', caps.day, 'month', caps.month, 'margin_percent', caps.margin)),
       jsonb_build_array(
           jsonb_build_object('path', 'spending.day', 'from', NULL, 'to', caps.day),
           jsonb_build_object('path', 'spending.month', 'from', NULL, 'to', caps.month),
           jsonb_build_object('path', 'spending.margin_percent', 'from', NULL, 'to', caps.margin))
FROM caps LEFT JOIN newest ON true;
