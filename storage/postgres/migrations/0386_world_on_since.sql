-- When World was last switched on, and nothing while it is off (lina#568): an agent feels only what happened since then.
-- The rest of world.engine_state stays closed to lina_app.
-- Rollback: DROP FUNCTION world.on_since();

CREATE FUNCTION world.on_since() RETURNS timestamptz
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT s.toggled_at FROM world.engine_state AS s WHERE s.singleton = 1 AND s.enabled
$$;
REVOKE ALL ON FUNCTION world.on_since() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION world.on_since() TO lina_app;
