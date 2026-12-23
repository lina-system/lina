-- A node's detail shows its last values with their time after a core restart (lina#1673). `contact_at` is the last contact
-- of the current token and `last_live` the capacity report of that contact, null from a node that reports none. The core
-- refreshes them at most every five minutes for a node that reports `live`. `seen_at` keeps its meaning.
ALTER TABLE public.nodes ADD COLUMN last_live jsonb, ADD COLUMN contact_at timestamptz;
UPDATE public.nodes SET contact_at = seen_at WHERE seen_current AND token_sha256 IS NOT NULL;
