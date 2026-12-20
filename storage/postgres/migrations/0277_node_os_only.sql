-- Let a node accept only tasks whose joined needs explicitly require its OS (lina#1059).
-- Existing nodes default to false and keep taking generic tasks.
-- Rollback: ALTER TABLE public.nodes DROP COLUMN os_only;

ALTER TABLE public.nodes ADD COLUMN os_only boolean NOT NULL DEFAULT false;
