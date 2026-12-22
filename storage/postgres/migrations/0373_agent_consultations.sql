-- Narrow, read-only agent consultations built on agent_deliveries and intake_decisions (lina#1258).
-- Stores consultation lifecycle state, current revision pointer, permitted source metadata,
-- optional response deadline, and captured origin goal owner so obsolete, cancelled, superseded,
-- exhausted, closed-goal, or post-transfer replies cannot wake the former owner or reopen work.
-- Rollback: DROP TABLE public.agent_consultations;

CREATE TABLE public.agent_consultations (
    consultation_id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    asker_agent text NOT NULL CHECK (btrim(asker_agent) <> ''),
    specialist_agent text NOT NULL CHECK (btrim(specialist_agent) <> ''),
    origin_conversation uuid NOT NULL,
    origin_goal_id uuid REFERENCES goals.goals (goal_id),
    origin_goal_owner text,
    thread_key text NOT NULL UNIQUE CHECK (btrim(thread_key) <> ''),
    root_decision_id uuid NOT NULL REFERENCES public.intake_decisions (decision_id),
    current_question_decision_id uuid NOT NULL UNIQUE REFERENCES public.intake_decisions (decision_id),
    revision integer NOT NULL DEFAULT 1 CHECK (revision >= 1),
    state text NOT NULL CHECK (state IN ('open', 'answered', 'cancelled', 'exhausted')),
    question text NOT NULL CHECK (btrim(question) <> ''),
    criterion text NOT NULL CHECK (btrim(criterion) <> ''),
    stop_boundary text NOT NULL CHECK (btrim(stop_boundary) <> ''),
    source_refs jsonb NOT NULL DEFAULT '[]'::jsonb CHECK (jsonb_typeof(source_refs) = 'array'),
    deadline_at timestamptz,
    answered_delivery_id uuid REFERENCES public.agent_deliveries (delivery_id),
    answered_decision_id uuid REFERENCES public.intake_decisions (decision_id),
    answered_at timestamptz,
    answer_outcome jsonb,
    closed_at timestamptz,
    close_reason text,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    CHECK (asker_agent <> specialist_agent),
    CHECK ((origin_goal_id IS NULL) = (origin_goal_owner IS NULL)),
    CHECK (origin_goal_owner IS NULL OR btrim(origin_goal_owner) <> ''),
    CHECK ((state = 'open') = (closed_at IS NULL)),
    CHECK (state <> 'answered' OR (answered_decision_id IS NOT NULL AND answered_at IS NOT NULL)),
    CHECK (answer_outcome IS NULL OR jsonb_typeof(answer_outcome) = 'object'),
    CHECK (answer_outcome IS NULL OR state = 'answered'),
    CHECK (state <> 'cancelled' OR (close_reason IS NOT NULL AND btrim(close_reason) <> '')),
    CHECK (state <> 'exhausted' OR (close_reason IS NOT NULL AND btrim(close_reason) <> '')),
    FOREIGN KEY (origin_conversation, asker_agent)
        REFERENCES talk.conversations (conversation_id, agent_id)
);

CREATE INDEX agent_consultations_asker_state_idx
    ON public.agent_consultations (asker_agent, state, created_at DESC);

CREATE INDEX agent_consultations_specialist_state_idx
    ON public.agent_consultations (specialist_agent, state, created_at DESC);

CREATE INDEX agent_consultations_goal_idx
    ON public.agent_consultations (origin_goal_id)
    WHERE origin_goal_id IS NOT NULL;

GRANT SELECT, INSERT, UPDATE ON public.agent_consultations TO lina_app;
