-- A push carries only a random id of its row here, and the device reads the message itself from the core (lina#2146).
-- A row is made before its push is sent, so `message` is NULL until the push service accepts it.
-- A row from before this migration keeps its tag as its id: its device already shows a notification under that tag, and
-- only that tag replaces or closes it. No row is removed, so no open item is shown again.
-- Rollback:
--   DELETE FROM public.pushes WHERE message IS NULL;
--   ALTER TABLE public.pushes DROP COLUMN wake_id, ALTER COLUMN message SET NOT NULL;
--   A notification already shown under a random id then stays on its device until the person removes it.
ALTER TABLE public.pushes ADD COLUMN wake_id text;
UPDATE public.pushes SET wake_id = tag;
ALTER TABLE public.pushes
    ALTER COLUMN wake_id SET DEFAULT gen_random_uuid()::text,
    ALTER COLUMN wake_id SET NOT NULL,
    ALTER COLUMN message DROP NOT NULL;
