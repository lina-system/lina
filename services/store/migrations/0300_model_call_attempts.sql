-- Each model request of a worker run says what it can of its own attempt (lina#166): the model the gateway's response
-- named, and how a failed request failed, with the HTTP status the gateway itself gave: a status of
-- the core's own relay is never kept. `model` stays the model the engine asked; `response_model` is never filled from it.
-- NULL means not known: a response that named no model, a request that did not fail or whose failure came with no status of the gateway, a row of
-- a node that does not report these, every row of another caller, and every row written before this migration. No row
-- is added and no existing row is changed.
-- Rollback: ALTER TABLE public.model_calls DROP CONSTRAINT model_calls_attempt_check, DROP COLUMN status,
--     DROP COLUMN failure, DROP COLUMN response_model;

ALTER TABLE public.model_calls
    ADD COLUMN response_model text,
    ADD COLUMN failure text,
    ADD COLUMN status smallint,
    ADD CONSTRAINT model_calls_attempt_check CHECK (
        (response_model IS NULL AND failure IS NULL AND status IS NULL OR run_id IS NOT NULL)
        AND (response_model IS NULL OR length(response_model) BETWEEN 1 AND 128)
        AND (failure IS NULL OR failed AND failure IN ('not_served', 'transient', 'quota', 'sign_in',
            'refusal', 'malformed', 'too_long', 'unknown'))
        AND (status IS NULL OR failure IS NOT NULL AND status BETWEEN 100 AND 599));
