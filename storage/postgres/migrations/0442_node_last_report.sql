-- A node's detail shows its last values with their time after a core restart (lina#1673). `contact_at` is the time of the
-- stored report of the current token and `last_live` its capacity, null from a node that reports none. The core writes
-- both with every contact it stores, and at most every five minutes in between for a node that reports `live`. Whether a
-- node is silent is counted from `seen_at` alone (lina#2557).
-- Rollback: ALTER TABLE public.nodes DROP COLUMN last_live, DROP COLUMN contact_at;
ALTER TABLE public.nodes ADD COLUMN last_live jsonb, ADD COLUMN contact_at timestamptz;
UPDATE public.nodes SET contact_at = seen_at WHERE seen_current AND token_sha256 IS NOT NULL;
