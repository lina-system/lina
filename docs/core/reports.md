# Reports

Migration `0044_work_settings.sql` adds the view `goals.report_items` (lina#1102).

`goals.report_items` gives one row for each version of each report of `goals.reports` and `goals.report_versions`,
with the report's agent, `item_id` (the item it belongs to, held in the `goal` column), privacy, newest version
and times. A report on the Desk that is gone or denied is left out. Report rows force row-level security and a
report read names no agent, so the view runs with the rights of the role that ran migrate, as `world.agent_list` does.
`GET /api/lina/reports` and `GET /api/lina/reports/{id}` read it.
