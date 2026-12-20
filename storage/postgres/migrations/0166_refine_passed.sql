-- A row a refiner passed over, or read only in part, with the reason (lina#1839). The extract and person
-- refiners also move their mark. The embed refiner has no mark, so its due query leaves a passed row out until
-- the text changes and the digest no longer matches, or the embedding model changes. A row once written stays.
-- Rollback: DROP TABLE memory.refine_passed;

CREATE TABLE memory.refine_passed (
    refiner text NOT NULL,
    subject text NOT NULL,
    reason text NOT NULL,
    passed_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (refiner, subject)
);

REVOKE UPDATE, DELETE ON memory.refine_passed FROM lina_app;
