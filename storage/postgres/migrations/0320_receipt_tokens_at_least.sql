-- goals.goal_receipts (0309) also says when its tokens are a lower bound (lina#71): a call that did not fail, a run or a
-- turn has no complete count. Earlier sessions of a goal that changed hands count too, though their IDs stay unlisted.
CREATE OR REPLACE FUNCTION goals.goal_receipts(ids uuid[]) RETURNS TABLE(
    goal_id uuid, receipt json, report_tokens text, report_cost text, unknown_tokens bigint, unknown_cost bigint)
LANGUAGE sql STABLE SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
    WITH selected AS (
        SELECT g.goal_id, g.agent, g.conversation_id, g.final_turn FROM goals.goals g
        WHERE g.goal_id = ANY(ids) AND g.agent = public.lina_current_agent()
    ), sessions AS (
        SELECT goal_id, agent, conversation_id, true AS current_session FROM selected
        UNION ALL
        SELECT g.goal_id, p.sender, r.old_conversation, false
        FROM selected g JOIN goals.handoff_receipts r USING (goal_id)
        JOIN goals.handoff_requests p ON p.recipient_turn = r.recipient_turn AND p.goal_id = g.goal_id
        WHERE r.old_conversation <> g.conversation_id
    ), calls AS (
        SELECT g.goal_id, r.run_id AS session_id, c.call_id, c.usage, c.failed,
            false AS is_turn, NULL::jsonb AS turn_usage
        FROM selected g JOIN goals.tasks t USING (goal_id) JOIN goals.runs r USING (task_id)
        LEFT JOIN public.model_calls c ON c.run_id = r.run_id AND EXISTS (
            SELECT FROM sessions s WHERE s.goal_id = g.goal_id AND s.agent = c.agent_id)
        UNION ALL
        SELECT s.goal_id, CASE WHEN s.current_session THEN t.turn_id END, c.call_id, c.usage, c.failed,
            true, t.usage
        FROM sessions s JOIN talk.turns t ON t.conversation_id = s.conversation_id AND t.agent_id = s.agent
        LEFT JOIN public.model_calls c ON c.turn_id = t.turn_id AND c.agent_id = s.agent
    ), report_calls AS (
        -- Only the final report falls back to turn usage when no call was recorded.
        SELECT goal_id, CASE WHEN call_id IS NULL THEN turn_usage ELSE usage END AS usage
        FROM calls JOIN selected USING (goal_id)
        WHERE final_turn IS NOT NULL AND (is_turn OR call_id IS NOT NULL)
    ), amounts AS (
        SELECT goal_id,
            CASE WHEN jsonb_typeof(usage->'total_tokens') = 'number' THEN (usage->>'total_tokens')::numeric
                 WHEN jsonb_typeof(usage->'prompt_tokens') = 'number' AND jsonb_typeof(usage->'completion_tokens') = 'number'
                 THEN (usage->>'prompt_tokens')::numeric + (usage->>'completion_tokens')::numeric
                 WHEN jsonb_typeof(usage->'input_tokens') = 'number' AND jsonb_typeof(usage->'output_tokens') = 'number'
                 THEN (usage->>'input_tokens')::numeric + (usage->>'output_tokens')::numeric END AS tokens,
            CASE WHEN jsonb_typeof(usage->'cost') = 'number' THEN (usage->>'cost')::numeric END AS cost
        FROM report_calls
    ), totals AS (
        SELECT goal_id, sum(tokens)::text AS report_tokens, sum(cost)::text AS report_cost,
            count(*) - count(tokens) AS unknown_tokens, count(*) - count(cost) AS unknown_cost
        FROM amounts GROUP BY goal_id
    ), counts AS (
        SELECT goal_id, session_id, call_id, failed, usage -> 'missing_tokens' -> 0 AS missing,
            CASE WHEN jsonb_typeof(usage -> 'cost') = 'number' THEN (usage ->> 'cost')::numeric END AS cost,
            CASE WHEN jsonb_typeof(usage -> 'total_tokens') = 'number' THEN (usage ->> 'total_tokens')::numeric END AS total,
            CASE WHEN jsonb_typeof(usage -> 'prompt_tokens') = 'number' THEN (usage ->> 'prompt_tokens')::numeric END AS prompt,
            CASE WHEN jsonb_typeof(usage -> 'input_tokens') = 'number' THEN (usage ->> 'input_tokens')::numeric END AS input,
            CASE WHEN jsonb_typeof(usage -> 'completion_tokens') = 'number' THEN (usage ->> 'completion_tokens')::numeric
                 WHEN jsonb_typeof(usage -> 'output_tokens') = 'number' THEN (usage ->> 'output_tokens')::numeric END AS output,
            CASE WHEN jsonb_typeof(usage -> 'prompt_cache_hit_tokens') = 'number' THEN (usage ->> 'prompt_cache_hit_tokens')::numeric
                 WHEN jsonb_typeof(usage #> '{prompt_tokens_details,cached_tokens}') = 'number'
                     THEN (usage #>> '{prompt_tokens_details,cached_tokens}')::numeric END AS cache_read,
            CASE WHEN jsonb_typeof(usage #> '{prompt_tokens_details,cache_write_tokens}') = 'number'
                THEN (usage #>> '{prompt_tokens_details,cache_write_tokens}')::numeric END AS cache_write
        FROM calls
    ), measured AS (
        SELECT goal_id, session_id, call_id, failed, cost,
            missing IS NULL AND (total IS NOT NULL OR (coalesce(prompt, input) IS NOT NULL AND output IS NOT NULL)) AS complete,
            coalesce(total, (SELECT sum(n) FROM (VALUES
                (coalesce(prompt, input)), (output),
                (CASE WHEN prompt IS NULL THEN cache_read END),
                (CASE WHEN prompt IS NULL THEN cache_write END)
            ) AS parts(n))) AS tokens
        FROM counts
    ), receipts AS (
        SELECT goal_id, json_build_object(
            'tokens', sum(tokens),
            'tokens_at_least', sum(tokens) IS NOT NULL AND bool_or(failed IS NOT TRUE AND complete IS NOT TRUE),
            'cost', sum(cost), 'failed_calls', count(*) FILTER (WHERE failed),
            'at_least', count(cost) > 0 AND count(cost) < count(*),
            'missing_price', coalesce(array_agg(DISTINCT session_id ORDER BY session_id)
                FILTER (WHERE session_id IS NOT NULL AND call_id IS NOT NULL AND cost IS NULL), '{}'),
            'missing_tokens', coalesce(array_agg(DISTINCT session_id ORDER BY session_id)
                FILTER (WHERE session_id IS NOT NULL AND NOT failed AND complete IS NOT TRUE), '{}'),
            'missing_sessions', coalesce(array_agg(session_id ORDER BY session_id)
                FILTER (WHERE session_id IS NOT NULL AND call_id IS NULL), '{}')) AS receipt
        FROM selected LEFT JOIN measured USING (goal_id) GROUP BY goal_id
    )
    SELECT goal_id, receipt, report_tokens, report_cost, unknown_tokens, unknown_cost
    FROM receipts LEFT JOIN totals USING (goal_id)
$$;
