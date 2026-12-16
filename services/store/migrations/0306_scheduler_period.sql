CREATE TABLE public.mail_period_origin (
    period_id bigint PRIMARY KEY REFERENCES memory.routine_periods,
    routine_id uuid NOT NULL,
    slot timestamptz NOT NULL,
    turn_id uuid NOT NULL,
    FOREIGN KEY (routine_id,slot) REFERENCES public.fires
);
REVOKE ALL ON public.mail_period_origin FROM PUBLIC, lina_app;

CREATE TABLE public.mail_period_declarations (
    binding_id bigint PRIMARY KEY REFERENCES memory.routine_bindings,
    principal bytea NOT NULL,
    first_due timestamptz NOT NULL,
    released_at timestamptz
);
REVOKE ALL ON public.mail_period_declarations FROM PUBLIC, lina_app;
