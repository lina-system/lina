ALTER TABLE public.nodes DROP CONSTRAINT IF EXISTS nodes_name_key;
CREATE UNIQUE INDEX IF NOT EXISTS nodes_name_key ON public.nodes (name) WHERE removed_at IS NULL;

UPDATE public.nodes
SET name = split_part(name, '~removed-', 1)
WHERE removed_at IS NOT NULL
  AND name LIKE '%~removed-%'
  AND split_part(name, '~removed-', 1) <> '';
