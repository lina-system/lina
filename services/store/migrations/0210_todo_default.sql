-- A question nobody answers goes ahead with its recommendation at `auto_at`, except at the gate (lina#112): an
-- approval card (`approval` set, or a `question:<conversation>:approval:` key) and a matching of people's accounts
-- (`once_key` 'linking') wait for the person and are never answered by default, so neither carries a time. A
-- judgement is not at the gate: it goes ahead like any other question. 0039 already holds that a time needs a
-- recommendation.
-- Rollback: ALTER TABLE goals.todos DROP CONSTRAINT todos_gated_wait;

ALTER TABLE goals.todos ADD CONSTRAINT todos_gated_wait
    CHECK (auto_at IS NULL
        OR approval IS NULL AND once_key IS DISTINCT FROM 'linking' AND once_key NOT LIKE 'question:%:approval:%');
