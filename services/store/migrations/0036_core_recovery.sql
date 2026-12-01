-- Recovery of the Rust core (lina#1118, build 1 design on lina#1033). A core that starts holds the store's one core
-- lock, so every turn still queued or running belongs to a core that died; this ends each of them as interrupted.
-- It runs with the rights of the role that ran migrate, because it must see every agent's turns. That role owns
-- memory.turns, and row-level security is forced on owners too, so it must be a superuser or have BYPASSRLS, as the
-- store's own superuser does; an owner without that right would recover no turn and raise no error.
CREATE FUNCTION memory.recover_turns() RETURNS void
    LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog AS $$
    UPDATE memory.turns SET state = 'interrupted', ended_at = now()
    WHERE state IN ('queued', 'running') $$;
REVOKE ALL ON FUNCTION memory.recover_turns() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION memory.recover_turns() TO lina_app;
