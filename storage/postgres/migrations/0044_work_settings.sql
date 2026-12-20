-- The work settings and their revisions (lina#1102, build 5 contract design on lina#1099). One row per revision; the
-- newest row holds the settings now, and a store with no row is r0, the empty start. The core reads them for
-- GET /work/settings and its history; the settings writes of lina#1107 add the rows. `settings` is the contract's
-- `Settings` object, `by` its `By`, `changes` its list of `Change`, and `base` the revision the change was made on.
CREATE TABLE work.settings (
    rev int PRIMARY KEY CHECK (rev >= 1),
    at timestamptz NOT NULL DEFAULT now(),
    by jsonb NOT NULL,
    base int NOT NULL CHECK (base >= 0 AND base < rev),
    settings jsonb NOT NULL CHECK (jsonb_typeof(settings) = 'object'),
    changes jsonb NOT NULL DEFAULT '[]' CHECK (jsonb_typeof(changes) = 'array'),
    rollback_of int REFERENCES work.settings (rev)
);

GRANT SELECT ON work.settings TO lina_app;

-- The reports the core serves, one row per version of each report (lina#1102). reports.report and
-- reports.report_version force the agent's row-level security, and a report read names no agent, so it would see no
-- row of them. This view runs with the rights of the role that ran migrate, as work.agents does (0042): that role must
-- be a superuser or have BYPASSRLS, or the view shows no report and raises no error. A report registered on the Desk
-- and since gone or denied is not served. `item_id` is the item the report belongs to, held in the goal column.
CREATE VIEW work.reports AS
SELECT r.report_id, v.version, v.title, v.summary, v.body, v.created_at AS at,
       r.agent_id AS agent, r.goal AS item_id, r.private, r.version AS newest,
       r.created_at, r.updated_at
FROM reports.report r JOIN reports.report_version v USING (report_id)
WHERE r.desk_state IS NULL OR r.desk_state = 'active';
GRANT SELECT ON work.reports TO lina_app;
