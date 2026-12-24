-- Scheduled backups and a restore that keeps newer withdrawals (lina#2225).
-- Rollback: DROP TABLE public.backup_runs, public.installation;
--     recreate memory.forget_check_order(bigint, text) as in 0321_forget_source.sql;
--     ALTER TABLE memory.forgotten ALTER COLUMN order_message_id SET NOT NULL, once no replayed row is left;
--     ALTER TABLE public.nodes DROP COLUMN withdrawn_tokens.

-- Which installation this store is. Ids in a withdrawal name rows of one installation only, so a restore never
-- replays another installation's.
CREATE TABLE public.installation (
    only_row boolean PRIMARY KEY DEFAULT true CHECK (only_row),
    installation_id uuid NOT NULL DEFAULT gen_random_uuid(),
    -- Which copy of it: a restored store gets another one, so it never writes over the original's backups by itself.
    copy_id uuid NOT NULL DEFAULT gen_random_uuid()
);
INSERT INTO public.installation DEFAULT VALUES;
GRANT SELECT ON public.installation TO lina_app;

-- One row for each backup the core started by itself. The last good one says when the next is due.
CREATE TABLE public.backup_runs (
    backup_id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    target text NOT NULL,
    started_at timestamptz NOT NULL,
    finished_at timestamptz,
    failure text,
    -- What the store named and nothing held when a good one was taken, one line each.
    lost text[] NOT NULL DEFAULT '{}',
    CHECK (failure IS NULL OR finished_at IS NOT NULL)
);
GRANT SELECT, INSERT, UPDATE ON public.backup_runs TO lina_app;

-- The digest of each token a removal or a renewal took back. The row itself forgets the old token, and a backup made
-- before still has it in force.
ALTER TABLE public.nodes ADD COLUMN withdrawn_tokens bytea[] NOT NULL DEFAULT '{}';

-- A withdrawal made after a backup is replayed into the restored store, which lacks the message that ordered it.
ALTER TABLE memory.forgotten ALTER COLUMN order_message_id DROP NOT NULL;
COMMENT ON COLUMN memory.forgotten.order_message_id IS
    'The message that ordered it. NULL for a withdrawal a restore replayed: that message is newer than the backup.';

-- No order is the store owner replaying one. session_user stays the login role inside SECURITY DEFINER functions, so
-- lina_app cannot reach that branch.
CREATE OR REPLACE FUNCTION memory.forget_check_order(order_message bigint, actor_person text) RETURNS boolean
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp
BEGIN ATOMIC
    SELECT CASE WHEN forget_check_order.order_message IS NULL
        THEN (SELECT r.rolsuper FROM pg_catalog.pg_roles AS r WHERE r.rolname = session_user)
        ELSE EXISTS (
            SELECT 1
            FROM talk.messages AS m
            JOIN talk.turns AS t ON t.turn_id = m.turn_id
            WHERE m.message_id = forget_check_order.order_message
                AND t.state = 'running'
                AND m.agent_id = public.lina_current_agent()
                AND t.agent_id = public.lina_current_agent()
                AND m.role = 'user'
                AND m.speaker = 'owner'
                AND m.forgotten_at IS NULL
                AND coalesce(nullif(btrim(m.speaker_ref), ''), m.speaker) = forget_check_order.actor_person
                AND (m.native -> 'input' IS NULL
                    OR jsonb_path_exists(m.native, '$.input.parts[*] ? (@.type == "text")'))
        )
    END;
END;
REVOKE ALL ON FUNCTION memory.forget_check_order(bigint, text) FROM PUBLIC;
