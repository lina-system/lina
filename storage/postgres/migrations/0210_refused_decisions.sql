-- A call of an agent's tools that the rules refuse without asking, because it would change the engine's state, is a
-- decision row too (lina#692): `refused`, with the call as `what` and the reason the model read as `choice`.
-- Rollback: ALTER TABLE permissions.decisions DROP CONSTRAINT decisions_kind_check, ADD CONSTRAINT decisions_kind_check
--     CHECK (kind IN ('kept', 'undone', 'removed')); once no row is `refused`.

ALTER TABLE permissions.decisions
    DROP CONSTRAINT decisions_kind_check,
    ADD CONSTRAINT decisions_kind_check CHECK (kind IN ('kept', 'undone', 'removed', 'refused'));
