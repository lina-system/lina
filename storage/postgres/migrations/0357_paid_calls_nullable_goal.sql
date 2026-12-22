-- Allow optional metered core judgments to share goals.paid_calls and the global day/month caps
-- with or without a goal, while keeping goals.goal_spend strictly for worker paid tools.
-- Rollback only when no rows have goal_id IS NULL:
--     CREATE OR REPLACE VIEW goals.goal_spend WITH (security_invoker = true) AS
--     WITH budgets AS (
--         SELECT goal_id, sum(amount) AS budget FROM goals.spend_cards
--         WHERE approved AND kind IN ('budget', 'call') GROUP BY goal_id
--     ), charges AS (
--         SELECT goal_id, coalesce(sum(actual), 0) AS used,
--                coalesce(sum(estimate) FILTER (WHERE actual IS NULL), 0) AS reserved,
--                coalesce(sum(coalesce(actual, estimate)) FILTER (WHERE standing), 0) AS covered,
--                coalesce(jsonb_agg(results ORDER BY started_at) FILTER (WHERE results <> '[]'), '[]') AS links
--         FROM goals.paid_calls GROUP BY goal_id
--     )
--     SELECT goal_id, coalesce(budget, 0) + coalesce(covered, 0) AS budget,
--            coalesce(used, 0) AS used, coalesce(reserved, 0) AS reserved,
--            coalesce(jsonb_path_query_array(links, '$[*][*]'), '[]') AS results
--     FROM budgets FULL JOIN charges USING (goal_id);
--     ALTER TABLE goals.paid_calls ALTER COLUMN goal_id SET NOT NULL;

ALTER TABLE goals.paid_calls
    ALTER COLUMN goal_id DROP NOT NULL;

CREATE OR REPLACE VIEW goals.goal_spend WITH (security_invoker = true) AS
WITH budgets AS (
    SELECT goal_id, sum(amount) AS budget FROM goals.spend_cards
    WHERE approved AND kind IN ('budget', 'call') GROUP BY goal_id
), charges AS (
    SELECT goal_id, coalesce(sum(actual), 0) AS used,
           coalesce(sum(estimate) FILTER (WHERE actual IS NULL), 0) AS reserved,
           coalesce(sum(coalesce(actual, estimate)) FILTER (WHERE standing), 0) AS covered,
           coalesce(jsonb_agg(results ORDER BY started_at) FILTER (WHERE results <> '[]'), '[]') AS links
    FROM goals.paid_calls
    WHERE goal_id IS NOT NULL AND left(service, 11) <> 'core.judge.'
    GROUP BY goal_id
)
SELECT goal_id, coalesce(budget, 0) + coalesce(covered, 0) AS budget,
       coalesce(used, 0) AS used, coalesce(reserved, 0) AS reserved,
       coalesce(jsonb_path_query_array(links, '$[*][*]'), '[]') AS results
FROM budgets FULL JOIN charges USING (goal_id);
