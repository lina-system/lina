-- The large files that talk messages name (lina#646). A message keeps a file above 8 MiB as a pointer in
-- `native.input.parts`: an element of type `file` with a `sha256` and a `size` and no `data`. Row-level security hides
-- every agent's messages from the core's own passes, which name no agent, so the removal pass and `storage check`
-- could not tell that a message names an object. This function returns the distinct pointers of every agent's
-- messages and nothing else of a message: not its uid, which holds the agent's id, nor its content, its file name or
-- its agent. `lina_app` may call it from any agent's scope, so what it returns is what any agent may know of another's
-- files: the sha256 and the size. A part counts only when its sha256 is 64 lowercase hex digits and its size is a
-- whole number of at most 18 digits, so one malformed row cannot fail the call for every caller. It runs with the
-- rights of the role that ran migrate, as `talk.recover_turns` does (0036), and `lina_app` may only call it.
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
