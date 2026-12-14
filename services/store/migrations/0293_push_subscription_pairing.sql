-- Record which paired device registered each push subscription so removing the pairing deletes
-- its subscriptions and stops future push notices (lina#1201). Existing and app-token rows stay NULL.
ALTER TABLE public.push_subscriptions
    ADD COLUMN IF NOT EXISTS pairing_id uuid REFERENCES permissions.pairings (pairing_id);

CREATE INDEX IF NOT EXISTS push_subscriptions_pairing_id_idx
    ON public.push_subscriptions (pairing_id)
    WHERE pairing_id IS NOT NULL;
