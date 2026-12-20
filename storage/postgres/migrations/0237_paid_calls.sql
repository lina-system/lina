CREATE TABLE goals.spend_cards (
    todo_id uuid PRIMARY KEY REFERENCES goals.todos,
    goal_id uuid NOT NULL REFERENCES goals.goals,
    kind text NOT NULL CHECK (kind IN ('budget', 'standing', 'caps', 'quote', 'call', 'review')),
    service text,
    call_id uuid,
    request bytea,
    amount bigint NOT NULL DEFAULT 0 CHECK (amount >= 0),
    day_cap bigint CHECK (day_cap >= 0),
    month_cap bigint CHECK (month_cap >= 0),
    margin integer CHECK (margin >= 0),
    approved boolean,
    answered_at timestamptz,
    CHECK ((approved IS NULL) = (answered_at IS NULL)),
    CHECK (kind <> 'quote' OR approved IS NOT TRUE)
);
CREATE UNIQUE INDEX spend_one_pending ON goals.spend_cards (goal_id, (kind = 'review')) WHERE approved IS NULL;
CREATE INDEX spend_card_call ON goals.spend_cards (call_id);
CREATE INDEX spend_card_goal ON goals.spend_cards (goal_id) WHERE approved;

CREATE TABLE goals.paid_calls (
    call_id uuid PRIMARY KEY,
    goal_id uuid NOT NULL REFERENCES goals.goals,
    run_id uuid NOT NULL,
    request bytea NOT NULL,
    service text NOT NULL,
    tool text NOT NULL,
    units bigint NOT NULL CHECK (units > 0),
    estimate bigint NOT NULL CHECK (estimate >= 0),
    standing boolean NOT NULL,
    started_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    deadline timestamptz NOT NULL,
    stop_requested_at timestamptz,
    stopped_at timestamptz,
    actual bigint CHECK (actual >= 0),
    balance_before bigint,
    balance_after bigint,
    results jsonb NOT NULL DEFAULT '[]' CHECK (jsonb_typeof(results) = 'array'),
    CHECK ((balance_before IS NULL) = (balance_after IS NULL)),
    CHECK (balance_before IS NULL OR (actual IS NOT NULL AND balance_before - balance_after = actual))
);
CREATE INDEX paid_calls_goal ON goals.paid_calls (goal_id);
CREATE INDEX paid_calls_time ON goals.paid_calls (started_at);
CREATE INDEX paid_calls_unsettled ON goals.paid_calls (deadline) WHERE actual IS NULL;

ALTER TABLE goals.spend_cards ENABLE ROW LEVEL SECURITY;
ALTER TABLE goals.spend_cards FORCE ROW LEVEL SECURITY;
ALTER TABLE goals.paid_calls ENABLE ROW LEVEL SECURITY;
ALTER TABLE goals.paid_calls FORCE ROW LEVEL SECURITY;
CREATE POLICY core_spend_cards ON goals.spend_cards USING (public.lina_current_agent() IS NULL);
CREATE POLICY core_paid_calls ON goals.paid_calls USING (public.lina_current_agent() IS NULL);
GRANT SELECT, INSERT, UPDATE ON goals.spend_cards, goals.paid_calls TO lina_app;

CREATE VIEW goals.goal_spend WITH (security_invoker = true) AS
WITH budgets AS (
    SELECT goal_id, sum(amount) AS budget FROM goals.spend_cards
    WHERE approved AND kind IN ('budget', 'call') GROUP BY goal_id
), charges AS (
    SELECT goal_id, coalesce(sum(actual), 0) AS used,
           coalesce(sum(estimate) FILTER (WHERE actual IS NULL), 0) AS reserved,
           coalesce(sum(coalesce(actual, estimate)) FILTER (WHERE standing), 0) AS covered,
           coalesce(jsonb_agg(results ORDER BY started_at) FILTER (WHERE results <> '[]'), '[]') AS links
    FROM goals.paid_calls GROUP BY goal_id
)
SELECT goal_id, coalesce(budget, 0) + coalesce(covered, 0) AS budget,
       coalesce(used, 0) AS used, coalesce(reserved, 0) AS reserved,
       coalesce(jsonb_path_query_array(links, '$[*][*]'), '[]') AS results
FROM budgets FULL JOIN charges USING (goal_id);
GRANT SELECT ON goals.goal_spend TO lina_app;
