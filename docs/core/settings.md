# Work settings

Migration `0044_work_settings.sql` adds `work.settings` (lina#1102).

`work.settings` holds one row per revision of the work settings: its number `rev`, time, author `by`, the revision
`base` it was made on, the whole `settings` object, its `changes` and the revision a rollback restored. The newest
row is the settings now; a store with no row is r0, the empty start. `lina_app` may only select from it: the
settings writes of lina#1107 add the rows. `GET /api/lina/work/settings` and its history read it.
