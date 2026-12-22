-- Agent-to-agent chat storage and delivery receipts (lina#30).
-- Adds the 'agent' conversation kind (one agent-to-agent chat per (agent_id, holder)) and
-- public.agent_deliveries to record idempotent delivery state, receiving-place provenance,
-- read/answer timestamps, and 3-round-trip thread loop holds.
-- Rollback: DROP TABLE public.agent_deliveries;
--   DROP INDEX talk.conversations_one_agent;
--   Restore talk.conversations.conversations_kind_check to CHECK (kind IN ('app', 'goal')).

ALTER TABLE talk.conversations
    DROP CONSTRAINT conversations_kind_check,
    ADD CONSTRAINT conversations_kind_check CHECK (kind IN ('app', 'goal', 'agent'));

CREATE UNIQUE INDEX conversations_one_agent
    ON talk.conversations (agent_id, holder) WHERE kind = 'agent';

CREATE TABLE public.agent_deliveries (
    delivery_id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    decision_id uuid NOT NULL UNIQUE REFERENCES public.intake_decisions (decision_id),
    target_agent text NOT NULL CHECK (btrim(target_agent) <> ''),
    sender_agent text NOT NULL CHECK (btrim(sender_agent) <> ''),
    message_id text NOT NULL CHECK (btrim(message_id) <> ''),
    sender_conversation uuid,
    agent_chat_conversation uuid NOT NULL,
    agent_chat_message_uid text NOT NULL CHECK (btrim(agent_chat_message_uid) <> ''),
    target_conversation uuid,
    target_turn_id uuid,
    reply_to_decision_id uuid REFERENCES public.intake_decisions (decision_id),
    reply_to_delivery_id uuid REFERENCES public.agent_deliveries (delivery_id),
    thread_root_decision_id uuid NOT NULL REFERENCES public.intake_decisions (decision_id),
    thread_key text,
    round_trip_count integer NOT NULL CHECK (round_trip_count >= 1),
    decision text NOT NULL CHECK (btrim(decision) <> ''),
    decided_by text NOT NULL CHECK (btrim(decided_by) <> ''),
    state text NOT NULL CHECK (state IN (
        'filed', 'delivered_mid_run', 'queued_next_turn', 'woke_session', 'held'
    )),
    filed_target_kind text CHECK (filed_target_kind IS NULL OR filed_target_kind IN (
        'goal', 'todo', 'idea', 'aside', 'routine_proposal'
    )),
    filed_target_id uuid,
    hold_reason text,
    target_timeline_line text NOT NULL CHECK (btrim(target_timeline_line) <> ''),
    sender_timeline_line text,
    delivered_at timestamptz,
    read_at timestamptz,
    answered_by_delivery_id uuid REFERENCES public.agent_deliveries (delivery_id),
    answered_by_decision_id uuid REFERENCES public.intake_decisions (decision_id),
    answered_at timestamptz,
    answer_text text,
    created_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (target_agent, message_id),
    CHECK ((state = 'held') = (delivered_at IS NULL)),
    CHECK (state <> 'held' OR (hold_reason IS NOT NULL AND btrim(hold_reason) <> '')),
    FOREIGN KEY (agent_chat_conversation, target_agent)
        REFERENCES talk.conversations (conversation_id, agent_id),
    FOREIGN KEY (target_turn_id, target_agent)
        REFERENCES talk.turns (turn_id, agent_id)
);

CREATE INDEX agent_deliveries_sender_created_idx
    ON public.agent_deliveries (sender_agent, created_at DESC);

CREATE INDEX agent_deliveries_target_turn_idx
    ON public.agent_deliveries (target_turn_id)
    WHERE target_turn_id IS NOT NULL;

CREATE INDEX agent_deliveries_thread_root_idx
    ON public.agent_deliveries (thread_root_decision_id, created_at DESC);

CREATE INDEX agent_deliveries_pair_thread_idx
    ON public.agent_deliveries (
        least(sender_agent, target_agent),
        greatest(sender_agent, target_agent),
        thread_key,
        created_at DESC
    )
    WHERE thread_key IS NOT NULL;

GRANT SELECT, INSERT, UPDATE ON public.agent_deliveries TO lina_app;
