-- A goal turn starts from its digest, and nothing kept how large that digest was (lina#585). Each `goal_turn` row of
-- the usage ledger now keeps the sizes of the digest its request carried: the digest's bytes, and for the decisions,
-- the tasks with their runs, and the runs' results, the bytes sent, how many items went whole, were cut to one line
-- or were left out, and the bytes cut; `window_cut` is the bytes cut past the caps to fit the model's window.
-- NULL means the size is not known, never zero: a row of another purpose, a subagent's call inside a goal turn, and
-- every row written before this migration. No row is added and no existing row is changed.
-- Rollback: ALTER TABLE public.model_calls DROP CONSTRAINT model_calls_digest_check, DROP COLUMN digest;

ALTER TABLE public.model_calls
    ADD COLUMN digest jsonb,
    ADD CONSTRAINT model_calls_digest_check
        CHECK (digest IS NULL OR (purpose = 'goal_turn' AND jsonb_typeof(digest) = 'object'));
