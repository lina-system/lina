-- Owner request ledger spanning direct answers and goals, per-goal request/change comparison
-- before goal end, distinct closure reasons, and run last_report_at for the lead's view (lina#2000).
-- Rollback:
--   DROP TABLE goals.goal_requests, goals.request_ledger_goals, goals.request_ledger;
--   ALTER TABLE goals.runs DROP COLUMN last_report_at;
--   ALTER TABLE goals.goals DROP COLUMN end_reason;

ALTER TABLE goals.goals
    ADD COLUMN end_reason text CHECK (
        end_reason IS NULL OR end_reason IN (
            'completed',
            'explicit_withdrawal',
            'loss_of_access',
            'task_deleted',
            'person_ended'
        )
    );

UPDATE goals.goals
SET end_reason = CASE
    WHEN state_why = 'person' THEN 'person_ended'
    ELSE 'completed'
END
WHERE state = 'done' AND end_reason IS NULL;

ALTER TABLE goals.runs
    ADD COLUMN last_report_at timestamptz;

UPDATE goals.runs r
SET last_report_at = greatest(
    r.activity_at,
    (
        SELECT max(e.registered_at)
        FROM goals.end_reports e
        WHERE e.run_id = r.run_id AND e.state IN ('pending', 'recorded')
    )
)
WHERE r.last_report_at IS NULL
  AND (
      r.activity_at IS NOT NULL
      OR EXISTS (
          SELECT 1 FROM goals.end_reports e
          WHERE e.run_id = r.run_id AND e.state IN ('pending', 'recorded')
      )
  );

-- One durable item per owner request spanning a direct answer and any goals it started.
CREATE TABLE goals.request_ledger (
    ledger_id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    request_key text NOT NULL UNIQUE CHECK (btrim(request_key) <> ''),
    agent text NOT NULL REFERENCES world.agents (agent_id),
    intake_decision_id uuid REFERENCES public.intake_decisions (decision_id),
    conversation_id uuid,
    turn_id uuid,
    owner_message_id bigint,
    summary text NOT NULL CHECK (btrim(summary) <> ''),
    answer_turn_id uuid,
    answer_text text,
    state text NOT NULL DEFAULT 'open' CHECK (
        state IN (
            'open', 'waiting', 'blocked',
            'done', 'withdrawn', 'access_lost', 'deleted', 'person_ended'
        )
    ),
    next_action text,
    result text,
    result_ref text,
    blocker_kind text CHECK (
        blocker_kind IS NULL OR blocker_kind IN (
            'no_progress', 'access_lost', 'permission', 'authentication',
            'missing_binary', 'waiting_owner', 'stalled', 'other'
        )
    ),
    blocker_reason text,
    end_reason text CHECK (
        end_reason IS NULL OR end_reason IN (
            'completed', 'explicit_withdrawal', 'loss_of_access', 'task_deleted', 'person_ended'
        )
    ),
    end_by text CHECK (end_by IS NULL OR end_by IN ('person', 'agent', 'core')),
    end_note text,
    version integer NOT NULL DEFAULT 1 CHECK (version >= 1),
    no_progress_count integer NOT NULL DEFAULT 0 CHECK (no_progress_count >= 0),
    last_failure_sig text,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    closed_at timestamptz,
    CHECK (
        (state IN ('done', 'withdrawn', 'access_lost', 'deleted', 'person_ended'))
        = (closed_at IS NOT NULL)
    ),
    CHECK (
        (state IN ('done', 'withdrawn', 'access_lost', 'deleted', 'person_ended'))
        = (end_reason IS NOT NULL)
    ),
    CHECK (state <> 'done' OR end_reason = 'completed'),
    CHECK (state <> 'done' OR (result IS NOT NULL AND btrim(result) <> '')),
    CHECK (state <> 'withdrawn' OR (end_reason = 'explicit_withdrawal' AND end_by = 'person')),
    CHECK (state <> 'access_lost' OR end_reason = 'loss_of_access'),
    CHECK (state <> 'deleted' OR end_reason = 'task_deleted'),
    CHECK (state <> 'person_ended' OR (end_reason = 'person_ended' AND end_by = 'person')),
    CHECK (
        state NOT IN ('open', 'waiting', 'blocked')
        OR (next_action IS NOT NULL AND btrim(next_action) <> '')
    ),
    CHECK (state <> 'blocked' OR (blocker_reason IS NOT NULL AND btrim(blocker_reason) <> ''))
);

CREATE UNIQUE INDEX request_ledger_intake_decision_idx
    ON goals.request_ledger (intake_decision_id)
    WHERE intake_decision_id IS NOT NULL;

CREATE INDEX request_ledger_open_idx
    ON goals.request_ledger (agent, updated_at, ledger_id)
    WHERE state IN ('open', 'waiting', 'blocked');

CREATE INDEX request_ledger_turn_idx
    ON goals.request_ledger (turn_id)
    WHERE turn_id IS NOT NULL;

REVOKE ALL ON goals.request_ledger FROM lina_app;
GRANT SELECT, INSERT, UPDATE ON goals.request_ledger TO lina_app;

-- Links one owner request item to the zero or more goals it started.
CREATE TABLE goals.request_ledger_goals (
    ledger_id uuid NOT NULL REFERENCES goals.request_ledger (ledger_id),
    goal_id uuid NOT NULL REFERENCES goals.goals (goal_id),
    linked_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (ledger_id, goal_id)
);

CREATE INDEX request_ledger_goals_goal_idx
    ON goals.request_ledger_goals (goal_id);

REVOKE ALL ON goals.request_ledger_goals FROM lina_app;
GRANT SELECT, INSERT ON goals.request_ledger_goals TO lina_app;

-- Per-goal ledger of initial requests, valid changes, and independent requests compared before end.
CREATE TABLE goals.goal_requests (
    request_id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    goal_id uuid NOT NULL REFERENCES goals.goals (goal_id),
    ledger_id uuid REFERENCES goals.request_ledger (ledger_id),
    req_key text NOT NULL CHECK (btrim(req_key) <> ''),
    version integer NOT NULL DEFAULT 1 CHECK (version >= 1),
    origin text NOT NULL CHECK (origin IN ('initial', 'change', 'independent')),
    summary text NOT NULL CHECK (btrim(summary) <> ''),
    status text NOT NULL DEFAULT 'open' CHECK (
        status IN (
            'open', 'planned', 'satisfied', 'withdrawn', 'replaced',
            'access_lost', 'deleted', 'person_ended'
        )
    ),
    end_reason text CHECK (
        end_reason IS NULL OR end_reason IN (
            'completed', 'explicit_withdrawal', 'loss_of_access', 'task_deleted', 'person_ended'
        )
    ),
    end_by text CHECK (end_by IS NULL OR end_by IN ('person', 'agent', 'core')),
    end_message_id bigint,
    end_note text,
    task_id uuid REFERENCES goals.tasks (task_id),
    replaced_by uuid REFERENCES goals.goal_requests (request_id) DEFERRABLE INITIALLY DEFERRED,
    evidence_run_id uuid REFERENCES goals.runs (run_id),
    evidence_ref text,
    evidence_valid boolean NOT NULL DEFAULT false,
    evidence_invalidated_at timestamptz,
    evidence_invalidated_by uuid REFERENCES goals.goal_requests (request_id) DEFERRABLE INITIALLY DEFERRED,
    owner_message_id bigint,
    next_action text,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (goal_id, req_key, version),
    CHECK (replaced_by IS NULL OR replaced_by <> request_id),
    CHECK (status <> 'replaced' OR (replaced_by IS NOT NULL AND NOT evidence_valid AND end_reason IS NULL)),
    CHECK (
        status <> 'satisfied'
        OR (evidence_valid AND evidence_ref IS NOT NULL AND btrim(evidence_ref) <> '' AND end_reason = 'completed')
    ),
    CHECK (NOT evidence_valid OR status = 'satisfied'),
    CHECK (status <> 'withdrawn' OR (end_reason = 'explicit_withdrawal' AND end_by = 'person')),
    CHECK (status <> 'access_lost' OR end_reason = 'loss_of_access'),
    CHECK (status <> 'deleted' OR end_reason = 'task_deleted'),
    CHECK (status <> 'person_ended' OR (end_reason = 'person_ended' AND end_by = 'person')),
    CHECK (status NOT IN ('open', 'planned') OR end_reason IS NULL)
);

CREATE UNIQUE INDEX goal_requests_current_idx
    ON goals.goal_requests (goal_id, req_key)
    WHERE status IN ('open', 'planned', 'satisfied', 'access_lost', 'deleted');

CREATE INDEX goal_requests_task_idx
    ON goals.goal_requests (task_id)
    WHERE task_id IS NOT NULL;

REVOKE ALL ON goals.goal_requests FROM lina_app;
GRANT SELECT, INSERT, UPDATE ON goals.goal_requests TO lina_app;
