-- A question nobody answers goes ahead with its recommendation at `auto_at`, except at the gate (lina#112): a
-- judgement, an approval card and a matching of people's accounts (`once_key` 'linking') wait for the person and are
-- never answered by default, so none of them carries a time. 0039 already holds that a time needs a recommendation.
-- Rollback: ALTER TABLE goals.todos DROP CONSTRAINT todos_gated_wait;

ALTER TABLE goals.todos ADD CONSTRAINT todos_gated_wait
    CHECK (auto_at IS NULL OR NOT judgement AND approval IS NULL AND once_key IS DISTINCT FROM 'linking');
