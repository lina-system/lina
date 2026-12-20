ALTER TABLE public.model_calls
    ADD COLUMN request_id uuid,
    ADD CONSTRAINT model_calls_run_request_key UNIQUE (run_id, request_id),
    ADD CONSTRAINT model_calls_request_run_check CHECK (request_id IS NULL OR run_id IS NOT NULL);

DO $$
DECLARE
    previous text;
BEGIN
    SELECT pg_get_expr(conbin, conrelid) INTO STRICT previous
    FROM pg_constraint
    WHERE conrelid = 'public.model_calls'::regclass AND conname = 'model_calls_purpose_check';
    EXECUTE format('ALTER TABLE public.model_calls
        DROP CONSTRAINT model_calls_purpose_check,
        ADD CONSTRAINT model_calls_purpose_check CHECK ((%s) OR purpose = %L)', previous, 'worker');
END $$;
