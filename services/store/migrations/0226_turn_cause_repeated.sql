-- A turn the core ended because its tool calls kept repeating fails with its own cause (lina#259): `repeated`.
-- Rollback: ALTER TABLE talk.turns DROP CONSTRAINT turns_cause_check, ADD CONSTRAINT turns_cause_check
--     CHECK (cause IN ('refused','unreachable','limit','ended_early','store')); once no row is `repeated`.

ALTER TABLE talk.turns
    DROP CONSTRAINT turns_cause_check,
    ADD CONSTRAINT turns_cause_check CHECK (cause IN ('refused','unreachable','limit','ended_early','repeated','store'));
