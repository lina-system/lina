-- One record of what the person is told, with pacing, four required purposes, and one
-- do-not-disturb state every channel follows (lina#177).
-- Rollback: DROP TABLE public.outgoing;

CREATE TABLE public.outgoing (
    id uuid PRIMARY KEY,
    agent text NOT NULL,
    kind text NOT NULL CHECK (kind IN (
        'question', 'approval', 'hand_over', 'goal_end', 'monitor',
        'follow_up', 'report', 'notice', 'reach_out', 'risk'
    )),
    purpose text NOT NULL CHECK (purpose IN (
        'acknowledgement', 'answer', 'result', 'attention'
    )),
    item_kind text,
    item_id text,
    class text NOT NULL CHECK (class IN ('now', 'later', 'listed')),
    state text NOT NULL DEFAULT 'pending' CHECK (state IN ('pending', 'sent', 'held', 'dropped')),
    title text NOT NULL,
    body text NOT NULL DEFAULT '',
    attention jsonb,
    due_at timestamptz,
    deliver_after timestamptz,
    sent_at timestamptz,
    resolved_at timestamptz,
    delivery_kind text NOT NULL DEFAULT 'single' CHECK (delivery_kind IN ('single', 'dnd_summary', 'later_digest')),
    delivery_tag text,
    once_key text,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    CHECK (
        purpose <> 'attention'
        OR (
            attention IS NOT NULL
            AND jsonb_typeof(attention) = 'object'
            AND coalesce(btrim(attention ->> 'question'), '') <> ''
            AND jsonb_typeof(attention -> 'options') = 'array'
            AND jsonb_array_length(attention -> 'options') > 0
            AND coalesce(btrim(attention ->> 'recommended'), '') <> ''
        )
    )
);

CREATE UNIQUE INDEX outgoing_once_key_idx
    ON public.outgoing (once_key)
    WHERE once_key IS NOT NULL;

CREATE INDEX outgoing_state_class_idx
    ON public.outgoing (state, class, deliver_after, created_at)
    WHERE state IN ('pending', 'held');

CREATE INDEX outgoing_item_idx
    ON public.outgoing (item_kind, item_id)
    WHERE item_id IS NOT NULL;

CREATE INDEX outgoing_request_purpose_idx
    ON public.outgoing (item_kind, item_id, purpose)
    WHERE item_id IS NOT NULL;

CREATE INDEX outgoing_released_unresolved_idx
    ON public.outgoing (delivery_kind, sent_at, id)
    WHERE state = 'sent' AND resolved_at IS NULL;

GRANT SELECT, INSERT, UPDATE ON public.outgoing TO lina_app;
