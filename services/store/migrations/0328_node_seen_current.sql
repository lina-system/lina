-- Existing joined nodes keep their last room poll across a core restart.
-- Rollback: ALTER TABLE public.nodes DROP COLUMN seen_current;
ALTER TABLE public.nodes ADD COLUMN seen_current boolean NOT NULL DEFAULT true;
