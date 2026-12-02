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
