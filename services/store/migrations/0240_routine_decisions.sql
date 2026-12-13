ALTER TABLE permissions.decisions
    DROP CONSTRAINT decisions_kind_check,
    ADD CONSTRAINT decisions_kind_check CHECK (kind IN ('kept', 'undone', 'removed', 'refused', 'withdrawn', 'routine'));

ALTER TABLE goals.goals
    ADD COLUMN limit_reason text CHECK (limit_reason IN ('runs', 'wakes', 'rounds')),
    ADD COLUMN final_turn uuid CHECK (final_turn IS NULL OR limit_reason IS NOT NULL);
