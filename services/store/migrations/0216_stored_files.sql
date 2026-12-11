-- Cross-agent large-file pointer lookup for removal and `storage check` (lina#646).
-- SECURITY DEFINER bypasses RLS because those core passes run without an agent scope (as in 0036).
-- Returns only (sha256, size) — never uid, content, name, or agent — because `lina_app` can call it from any agent's scope.
-- Regex filters prevent one malformed row from breaking the `::bigint` cast for every caller.
-- Rollback: DROP FUNCTION talk.stored_files();

CREATE FUNCTION talk.stored_files() RETURNS TABLE (sha256 text, size bigint)
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT DISTINCT p ->> 'sha256', (p ->> 'size')::bigint
    FROM talk.messages AS m
    CROSS JOIN LATERAL jsonb_array_elements(CASE WHEN jsonb_typeof(m.native #> '{input,parts}') = 'array'
                                                 THEN m.native #> '{input,parts}' ELSE '[]'::jsonb END) AS p
    WHERE jsonb_typeof(p) = 'object' AND p ->> 'type' = 'file' AND NOT p ? 'data'
        AND p ->> 'sha256' ~ '^[0-9a-f]{64}$' AND p ->> 'size' ~ '^[0-9]{1,18}$' $$;
REVOKE ALL ON FUNCTION talk.stored_files() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION talk.stored_files() TO lina_app;
