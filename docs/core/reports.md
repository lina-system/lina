# Reports

Migration `0044_work_settings.sql` adds the view `work.reports` (lina#1102).

`work.reports` gives one row for each version of each report of `reports.report` and `reports.report_version`,
with the report's agent, `item_id` (the item it belongs to, held in the `goal` column), privacy, newest version
and times. A report on the Desk that is gone or denied is left out. Report rows force row-level security and a
report read names no agent, so the view runs with the rights of the role that ran migrate, as `work.agents` does.
`GET /api/lina/reports` and `GET /api/lina/reports/{id}` read it.
