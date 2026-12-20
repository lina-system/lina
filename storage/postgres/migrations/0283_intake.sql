-- Unified intake receiving place for owner, agent, and outside items (lina#58).
-- Stores idempotent intake decisions, grounds for outside-opened goals, open-goal thread links,
-- ideas and routine proposals, and permits 'intake' calls in public.model_calls.
-- Rollback: DROP FUNCTION public.intake_sender_on_roster(text);
--   ALTER TABLE goals.goals DROP COLUMN pinned_node_id, DROP COLUMN placement,
--   DROP COLUMN work_size, DROP COLUMN work_kit;
--   DROP TABLE public.intake_ideas, public.intake_thread_links, public.intake_goal_grounds,
--   public.intake_decisions; and restore model_calls_purpose_check without 'intake'.

CREATE TABLE public.intake_decisions (
    decision_id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    request_key text NOT NULL UNIQUE CHECK (btrim(request_key) <> ''),
    agent text NOT NULL CHECK (btrim(agent) <> ''),
    source text NOT NULL CHECK (source IN ('owner', 'agent', 'outside')),
    speaker_kind text NOT NULL CHECK (speaker_kind IN ('owner', 'agent', 'outside')),
    sender text NOT NULL DEFAULT '',
    source_id text,
    thread_key text,
    route text NOT NULL CHECK (route IN (
        'new_goal', 'attach_goal', 'owner_todo', 'idea', 'aside', 'pass', 'observe', 'routine_proposal'
    )),
    decided_by text NOT NULL CHECK (btrim(decided_by) <> ''),
    target_kind text CHECK (target_kind IS NULL OR target_kind IN (
        'goal', 'todo', 'idea', 'routine_proposal', 'conversation'
    )),
    target_id uuid,
    linked_goal_id uuid REFERENCES goals.goals (goal_id) ON DELETE SET NULL,
    assigned_agent text REFERENCES world.agents (agent_id),
    work_kind text,
    work_size text CHECK (work_size IS NULL OR work_size IN ('S', 'M', 'L')),
    work_kit text,
    placement text,
    accept_mode text NOT NULL DEFAULT 'observe' CHECK (accept_mode IN ('off', 'observe', 'auto')),
    would_route text CHECK (would_route IS NULL OR would_route IN (
        'new_goal', 'attach_goal', 'owner_todo', 'idea', 'aside', 'pass', 'observe', 'routine_proposal'
    )),
    reason text NOT NULL DEFAULT '',
    timeline_line text NOT NULL CHECK (btrim(timeline_line) <> ''),
    pending_cross_agent jsonb,
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX intake_decisions_agent_created_idx
    ON public.intake_decisions (agent, created_at DESC);

CREATE INDEX intake_decisions_thread_idx
    ON public.intake_decisions (thread_key)
    WHERE thread_key IS NOT NULL;

CREATE INDEX intake_decisions_target_idx
    ON public.intake_decisions (target_id)
    WHERE target_id IS NOT NULL;

GRANT SELECT, INSERT, UPDATE ON public.intake_decisions TO lina_app;

-- Grounds recorded when an outside notice opens a goal, checked again when the goal resumes.
CREATE TABLE public.intake_goal_grounds (
    goal_id uuid PRIMARY KEY REFERENCES goals.goals (goal_id) ON DELETE CASCADE,
    source text NOT NULL CHECK (btrim(source) <> ''),
    sender text NOT NULL CHECK (btrim(sender) <> ''),
    matched_rule text NOT NULL CHECK (btrim(matched_rule) <> ''),
    strength text NOT NULL CHECK (strength IN ('explicit', 'inferred')),
    rule_version text NOT NULL CHECK (btrim(rule_version) <> ''),
    thread_key text,
    recorded_at timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX intake_goal_grounds_thread_idx
    ON public.intake_goal_grounds (thread_key)
    WHERE thread_key IS NOT NULL;

GRANT SELECT, INSERT, UPDATE ON public.intake_goal_grounds TO lina_app;

-- Maps a thread key to an open goal so follow-up messages go directly to that goal.
CREATE TABLE public.intake_thread_links (
    thread_key text PRIMARY KEY CHECK (btrim(thread_key) <> ''),
    goal_id uuid NOT NULL REFERENCES goals.goals (goal_id) ON DELETE CASCADE,
    agent text NOT NULL CHECK (btrim(agent) <> ''),
    created_at timestamptz NOT NULL DEFAULT now()
);

GRANT SELECT, INSERT, UPDATE ON public.intake_thread_links TO lina_app;

-- Stores captured ideas and routine proposals routed by intake.
CREATE TABLE public.intake_ideas (
    idea_id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    agent text NOT NULL CHECK (btrim(agent) <> ''),
    kind text NOT NULL CHECK (kind IN ('idea', 'routine_proposal')),
    title text NOT NULL CHECK (btrim(title) <> ''),
    body text NOT NULL DEFAULT '',
    source text NOT NULL CHECK (source IN ('owner', 'agent', 'outside')),
    request_key text NOT NULL UNIQUE CHECK (btrim(request_key) <> ''),
    state text NOT NULL DEFAULT 'open' CHECK (state IN ('open', 'accepted', 'dismissed')),
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX intake_ideas_agent_idx
    ON public.intake_ideas (agent, created_at DESC);

GRANT SELECT, INSERT, UPDATE ON public.intake_ideas TO lina_app;

-- Least-privilege roster existence check for outside intake pre-filter (exposes no row data).
CREATE FUNCTION public.intake_sender_on_roster(sender text) RETURNS boolean
    LANGUAGE sql STABLE SECURITY DEFINER
    SET search_path = pg_catalog, public
AS $$
    SELECT EXISTS (
        SELECT 1 FROM memory.channel_accounts
        WHERE key = sender OR name = sender
    ) OR EXISTS (
        SELECT 1 FROM memory.people
        WHERE name = sender
    );
$$;

REVOKE ALL ON FUNCTION public.intake_sender_on_roster(text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION public.intake_sender_on_roster(text) TO lina_app;

-- Allow intake one-shot classification calls in public.model_calls.
ALTER TABLE public.model_calls
    DROP CONSTRAINT model_calls_purpose_check,
    ADD CONSTRAINT model_calls_purpose_check CHECK (purpose IN (
        'turn', 'goal_turn', 'summary', 'extraction', 'promotion', 'consolidation', 'person', 'sentence',
        'subagent', 'comparison', 'index', 'search', 'probe', 'worker', 'judge', 'learning_review', 'intake'
    ));

-- Apply intake's selected work plan (kit, size, placement, and optional pinned node) to opened goals.
ALTER TABLE goals.goals
    ADD COLUMN work_kit text,
    ADD COLUMN work_size text CHECK (work_size IS NULL OR work_size IN ('S', 'M', 'L')),
    ADD COLUMN placement text,
    ADD COLUMN pinned_node_id uuid REFERENCES public.nodes (node_id) ON DELETE SET NULL;
