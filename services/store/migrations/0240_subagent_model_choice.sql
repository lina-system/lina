-- Direct subagent requests keep the choice beside the gateway usage.
-- Earlier calls have no recorded choice. Leave both columns null for them.
ALTER TABLE public.model_calls
    ADD COLUMN reasoning_effort text,
    ADD COLUMN selection text;
