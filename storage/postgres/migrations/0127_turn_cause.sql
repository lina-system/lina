-- Why a turn failed (lina#1720): the cause the client is told, and when a usage limit resets, if the model said. The
-- failure's own text stays in error. Null cause: the turn did not fail, or failed before this column.
ALTER TABLE memory.turns
    ADD COLUMN cause text CHECK (cause IN ('refused','unreachable','limit','ended_early','store')),
    ADD COLUMN resets_at timestamptz;
