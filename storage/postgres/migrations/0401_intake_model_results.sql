-- How each intake candidate did against the rules on a labelled sample, per source (lina#1247).
-- Live intake calls a model only when its row for the message's source shows a win. The owner records rows with
-- `lina-core intake record`; the serving role only reads them.
-- Rollback: DROP TABLE public.intake_model_results;

CREATE TABLE public.intake_model_results (
    source text NOT NULL CHECK (source IN ('owner', 'agent', 'outside')),
    model text NOT NULL CHECK (btrim(model) <> ''),
    reasoning_effort text NOT NULL CHECK (btrim(reasoning_effort) <> ''),
    model_correct bigint NOT NULL,
    rules_correct bigint NOT NULL,
    total bigint NOT NULL CHECK (total > 0),
    recorded_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (source, model, reasoning_effort),
    CHECK (model_correct BETWEEN 0 AND total),
    CHECK (rules_correct BETWEEN 0 AND total)
);
REVOKE ALL ON public.intake_model_results FROM PUBLIC, lina_app;
GRANT SELECT ON public.intake_model_results TO lina_app;
