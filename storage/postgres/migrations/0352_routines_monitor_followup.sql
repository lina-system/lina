-- Structured monitors and one-time follow-ups on the shared scheduler tables (lina#148).
-- Existing recurring routines and legacy header-based condition monitors remain kind = 'routine'
-- with zero data change.
-- Rollback: remove monitor/follow_up rows, restore NOT NULL on cron, drop the added columns and
-- constraints on public.routines and public.fires, and drop talk.messages_one_monitor_card.

ALTER TABLE public.routines
    ALTER COLUMN cron DROP NOT NULL,
    ADD COLUMN kind text NOT NULL DEFAULT 'routine'
        CHECK (kind IN ('routine', 'monitor', 'follow_up')),
    ADD COLUMN monitor_reason text,
    ADD COLUMN monitor_measure text,
    ADD COLUMN monitor_direction text
        CHECK (monitor_direction IN ('above', 'below', 'at_least', 'at_most')),
    ADD COLUMN monitor_threshold double precision
        CHECK (
            monitor_threshold IS NULL
            OR (
                monitor_threshold <> 'NaN'::float8
                AND monitor_threshold <> 'Infinity'::float8
                AND monitor_threshold <> '-Infinity'::float8
            )
        ),
    ADD COLUMN monitor_unit text,
    ADD COLUMN monitor_deadline timestamptz,
    ADD COLUMN monitor_crossed_at timestamptz,
    ADD COLUMN monitor_crossed_value double precision
        CHECK (
            monitor_crossed_value IS NULL
            OR (
                monitor_crossed_value <> 'NaN'::float8
                AND monitor_crossed_value <> 'Infinity'::float8
                AND monitor_crossed_value <> '-Infinity'::float8
            )
        ),
    ADD COLUMN follow_up_target_kind text
        CHECK (follow_up_target_kind IN ('goal', 'todo')),
    ADD COLUMN follow_up_target_id uuid,
    ADD COLUMN follow_up_decision text
        CHECK (follow_up_decision IN ('fired', 'target_closed')),
    ADD COLUMN follow_up_target_closed_at timestamptz,
    DROP CONSTRAINT routines_state_check,
    ADD CONSTRAINT routines_state_check
        CHECK (state IN ('on', 'off', 'watching', 'crossed', 'ended', 'waiting', 'fired', 'dropped', 'removed')),
    ADD CONSTRAINT routines_kind_shape CHECK (
        CASE kind
            WHEN 'routine' THEN
                cron IS NOT NULL
                AND state IN ('on', 'off', 'removed')
                AND monitor_reason IS NULL
                AND monitor_measure IS NULL
                AND monitor_direction IS NULL
                AND monitor_threshold IS NULL
                AND monitor_unit IS NULL
                AND monitor_deadline IS NULL
                AND monitor_crossed_at IS NULL
                AND monitor_crossed_value IS NULL
                AND follow_up_target_kind IS NULL
                AND follow_up_target_id IS NULL
                AND follow_up_decision IS NULL
                AND follow_up_target_closed_at IS NULL
            WHEN 'monitor' THEN
                job IS NULL
                AND cron IS NOT NULL
                AND state IN ('watching', 'crossed', 'ended', 'removed')
                AND monitor_reason IS NOT NULL AND btrim(monitor_reason) <> ''
                AND monitor_measure IS NOT NULL AND btrim(monitor_measure) <> ''
                AND monitor_direction IS NOT NULL
                AND monitor_threshold IS NOT NULL
                AND monitor_unit IS NOT NULL AND btrim(monitor_unit) <> ''
                AND monitor_deadline IS NOT NULL
                AND (state <> 'crossed' OR monitor_crossed_at IS NOT NULL)
                AND (state NOT IN ('watching', 'ended') OR monitor_crossed_at IS NULL)
                AND (monitor_crossed_at IS NULL) = (monitor_crossed_value IS NULL)
                AND follow_up_target_kind IS NULL
                AND follow_up_target_id IS NULL
                AND follow_up_decision IS NULL
                AND follow_up_target_closed_at IS NULL
            WHEN 'follow_up' THEN
                job IS NULL
                AND cron IS NULL
                AND check_script IS NULL
                AND state IN ('waiting', 'fired', 'dropped', 'removed')
                AND monitor_reason IS NULL
                AND monitor_measure IS NULL
                AND monitor_direction IS NULL
                AND monitor_threshold IS NULL
                AND monitor_unit IS NULL
                AND monitor_deadline IS NULL
                AND monitor_crossed_at IS NULL
                AND monitor_crossed_value IS NULL
                AND (follow_up_target_kind IS NULL) = (follow_up_target_id IS NULL)
                AND (state <> 'waiting' OR follow_up_decision IS NULL)
                AND (state <> 'fired' OR follow_up_decision = 'fired')
                AND (state <> 'dropped' OR follow_up_decision = 'target_closed')
                AND (follow_up_decision IS DISTINCT FROM 'fired' OR follow_up_target_closed_at IS NULL)
            ELSE false
        END
    );

CREATE INDEX routines_monitor_deadline
    ON public.routines (monitor_deadline, routine_id)
    WHERE kind = 'monitor' AND state = 'watching';

CREATE INDEX routines_follow_up_due
    ON public.routines (next_due, routine_id)
    WHERE kind = 'follow_up' AND state = 'waiting';

ALTER TABLE public.fires
    ADD COLUMN gap_from timestamptz,
    ADD COLUMN gap_to timestamptz,
    ADD COLUMN reading_value double precision
        CHECK (
            reading_value IS NULL
            OR (
                reading_value <> 'NaN'::float8
                AND reading_value <> 'Infinity'::float8
                AND reading_value <> '-Infinity'::float8
            )
        ),
    ADD COLUMN reading_crossed boolean,
    ADD COLUMN reading_note text,
    ADD CONSTRAINT fires_gap CHECK (
        (gap_from IS NULL) = (gap_to IS NULL)
        AND (gap_from IS NULL OR (missed > 0 AND gap_from <= gap_to))
    ),
    ADD CONSTRAINT fires_reading CHECK (
        (reading_value IS NULL) = (reading_crossed IS NULL)
        AND (reading_value IS NOT NULL OR reading_note IS NULL)
    );

-- At most one monitor crossing card per monitor in a conversation.
CREATE UNIQUE INDEX messages_one_monitor_card
    ON talk.messages (conversation_id, (native #>> '{ref,id}'))
    WHERE role = 'assistant' AND native #>> '{ref,kind}' = 'monitor';
