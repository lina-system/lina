-- Stored review deadline after a done report and separate verification vs cleanup outcomes (lina#1998).
-- Rollback: ALTER TABLE goals.runs
--     DROP CONSTRAINT runs_cleanup_outcome_coherent,
--     DROP CONSTRAINT runs_review_window_coherent,
--     DROP COLUMN cleanup_at, DROP COLUMN cleanup_error, DROP COLUMN cleanup_outcome,
--     DROP COLUMN verification_reason, DROP COLUMN verification_outcome,
--     DROP COLUMN review_objection, DROP COLUMN review_objected_by, DROP COLUMN review_objected_at,
--     DROP COLUMN review_deadline;
ALTER TABLE goals.runs
    ADD COLUMN review_deadline timestamptz,
    ADD COLUMN review_objected_at timestamptz,
    ADD COLUMN review_objected_by text,
    ADD COLUMN review_objection text,
    ADD COLUMN verification_outcome text
        CHECK (verification_outcome IN ('proven', 'accepted', 'rejected', 'unverified')),
    ADD COLUMN verification_reason text,
    ADD COLUMN cleanup_outcome text
        CHECK (cleanup_outcome IN ('pending', 'ok', 'failed')),
    ADD COLUMN cleanup_error text,
    ADD COLUMN cleanup_at timestamptz,
    ADD CONSTRAINT runs_review_window_coherent CHECK (
        (review_objected_at IS NULL) = (review_objected_by IS NULL)
        AND (review_objected_at IS NULL) = (review_objection IS NULL)
        AND (review_objected_at IS NULL OR review_deadline IS NOT NULL)
        AND (review_objection IS NULL OR btrim(review_objection) <> '')
    ),
    ADD CONSTRAINT runs_cleanup_outcome_coherent CHECK (
        (cleanup_outcome IS NULL) = (cleanup_at IS NULL)
        AND (cleanup_outcome = 'failed') = (cleanup_error IS NOT NULL)
        AND (cleanup_error IS NULL OR btrim(cleanup_error) <> '')
    );
